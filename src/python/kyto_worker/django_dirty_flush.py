"""Dirty-table transactional flush for `TransactionTestCase` / `django_db(transaction=True)`.

Active under `--fast-db` / `[tool.kyto] fast_db = true`.

Instead of running Django's full `flush` (which truncates/deletes every table in the schema and
re-emits `post_migrate` signals after every transactional test), this module tracks the exact
tables written during each transactional test across all threads (`LiveServerThread`,
`sync_to_async`, etc.) and flushes only the dirty tables:

- 0 dirty tables -> skip `flush` completely (0ms, 0 SQL roundtrips).
- `k` dirty tables -> `conn.ops.sql_flush(..., dirty_tables, reset_sequences=..., allow_cascade=True)`
  (`TRUNCATE ... CASCADE` on PostgreSQL, skipping `RESTART IDENTITY` unless `reset_sequences=True`;
  cascading `DELETE FROM` on SQLite).
- Any DDL (`CREATE`/`ALTER`/`DROP`), schema switch (`SET search_path`), unrecognized write
  (`CALL`/`DO`/`COPY`/data-modifying CTE/stored proc), unmanaged/unknown table, table with a
  user-defined trigger, table whose CASCADE closure intersects initially-populated/`post_migrate`
  tables, or `available_apps`/`serialized_rollback` -> fall back safely to Django's full `flush`.
"""

from __future__ import annotations

import re
import threading
from typing import Any, Dict, Iterable, List, Optional, Sequence, Set, Tuple

# ---------------------------------------------------------------------------------------------
# SQL classification & dirty-table extraction
# ---------------------------------------------------------------------------------------------

# (schema_or_none, table_name, table_was_quoted)
_TableRef = Tuple[Optional[str], str, bool]


class _SqlOutcome:
    __slots__ = ("tables", "fallback", "schema_changed")

    def __init__(
        self,
        tables: Tuple[_TableRef, ...] = (),
        *,
        fallback: bool = False,
        schema_changed: bool = False,
    ) -> None:
        self.tables = tables
        self.fallback = fallback
        self.schema_changed = schema_changed


_NOOP_OUTCOME = _SqlOutcome()
_FALLBACK_OUTCOME = _SqlOutcome(fallback=True)
_DDL_OUTCOME = _SqlOutcome(fallback=True, schema_changed=True)

_SELECT_UNSAFE_RE = re.compile(r"\b(?:INTO|SET_CONFIG|SEARCH_PATH)\b", re.IGNORECASE)
_SEARCH_PATH_RE = re.compile(r"\bSEARCH_PATH\b", re.IGNORECASE)
_WITH_MUTATING_RE = re.compile(
    r"\b(?:INSERT|UPDATE|DELETE|MERGE|TRUNCATE|CREATE|ALTER|DROP|CALL|DO|COPY|INTO)\b",
    re.IGNORECASE,
)
_EXPLAIN_MUTATING_RE = re.compile(
    r"\b(?:INSERT|UPDATE|DELETE|MERGE|TRUNCATE|CREATE|ALTER|DROP|CALL|DO|COPY)\b",
    re.IGNORECASE,
)
_LEADING_WORD_RE = re.compile(r"\s*([A-Za-z_][A-Za-z0-9_]*)")

# Fast-path patterns for the common single-statement ORM queries (no `;`, `--`, `/*`, `$`).
_IDENT_PART = r'(?:"(?:""|[^"])*"|`(?:``|[^`])*`|\[[^\]]*\]|[A-Za-z_][A-Za-z0-9_$]*)'
_QUAL_IDENT = rf"(?:({_IDENT_PART})\s*\.\s*)?({_IDENT_PART})"

_FAST_NOOP_PREFIX_RE = re.compile(
    r"^\s*(?:BEGIN|COMMIT|ROLLBACK|SAVEPOINT|RELEASE\s+SAVEPOINT|START\s+TRANSACTION|END|LOCK)\b",
    re.IGNORECASE,
)
_FAST_INSERT_RE = re.compile(
    rf"^\s*INSERT\s+(?:OR\s+[A-Za-z_]+\s+|IGNORE\s+|LOW_PRIORITY\s+|DELAYED\s+|HIGH_PRIORITY\s+)?INTO\s+{_QUAL_IDENT}(?=$|[\s(,;])",
    re.IGNORECASE,
)
_FAST_REPLACE_RE = re.compile(
    rf"^\s*REPLACE\s+(?:LOW_PRIORITY\s+|DELAYED\s+)?INTO\s+{_QUAL_IDENT}(?=$|[\s(,;])",
    re.IGNORECASE,
)
_FAST_DELETE_RE = re.compile(
    rf"^\s*DELETE\s+(?:LOW_PRIORITY\s+|QUICK\s+|IGNORE\s+)?FROM\s+(?:ONLY\s+)?{_QUAL_IDENT}(?=$|[\s(,;])",
    re.IGNORECASE,
)
_FAST_MERGE_RE = re.compile(
    rf"^\s*MERGE\s+INTO\s+(?:ONLY\s+)?{_QUAL_IDENT}(?=$|[\s(,;])",
    re.IGNORECASE,
)
_FAST_UPDATE_RE = re.compile(
    rf"^\s*UPDATE\s+(?:OR\s+[A-Za-z_]+\s+|LOW_PRIORITY\s+|IGNORE\s+)?(?:ONLY\s+)?{_QUAL_IDENT}"
    rf"(?:\s+(?:AS\s+)?{_IDENT_PART})?\s+SET\b",
    re.IGNORECASE,
)

# SQLite read/session pragmas that never mutate table data.
_SAFE_PRAGMAS = frozenset(
    {
        "foreign_keys",
        "foreign_key_check",
        "defer_foreign_keys",
        "table_info",
        "table_xinfo",
        "index_list",
        "index_info",
        "index_xinfo",
        "foreign_key_list",
        "database_list",
        "cache_size",
        "synchronous",
        "journal_mode",
        "busy_timeout",
        "temp_store",
        "legacy_alter_table",
        "user_version",
        "application_id",
        "page_size",
        "encoding",
        "compile_options",
        "recursive_triggers",
        "case_sensitive_like",
        "integrity_check",
        "quick_check",
    }
)

_SAFE_TRANSACTION_VERBS = frozenset(
    {
        "BEGIN",
        "COMMIT",
        "END",
        "ROLLBACK",
        "SAVEPOINT",
        "SHOW",
        "LISTEN",
        "UNLISTEN",
        "NOTIFY",
        "DEALLOCATE",
        "CLOSE",
        "FETCH",
        "MOVE",
        "DECLARE",
        "DISCARD",
        "LOCK",
    }
)

_DDL_VERBS = frozenset(
    {
        "CREATE",
        "ALTER",
        "DROP",
        "RENAME",
        "COMMENT",
        "GRANT",
        "REVOKE",
        "SECURITY",
    }
)

_TRUNCATE_TAIL_WORDS = frozenset({"RESTART", "CONTINUE", "IDENTITY", "CASCADE", "RESTRICT"})
_DOLLAR_TAG_RE = re.compile(r"\$(?:[A-Za-z_][A-Za-z0-9_]*)?\$")


def _unquote_ident(raw: str) -> Tuple[str, bool]:
    if len(raw) >= 2:
        ch = raw[0]
        if ch == '"' and raw[-1] == '"':
            return raw[1:-1].replace('""', '"'), True
        if ch == "`" and raw[-1] == "`":
            return raw[1:-1].replace("``", "`"), True
        if ch == "[" and raw[-1] == "]":
            return raw[1:-1], True
    return raw, False


def _make_table_ref(raw_schema: Optional[str], raw_table: str) -> _TableRef:
    schema: Optional[str] = None
    if raw_schema is not None:
        schema, _ = _unquote_ident(raw_schema)
    table, was_quoted = _unquote_ident(raw_table)
    return (schema, table, was_quoted)


def _split_and_strip_statements(sql: str) -> Optional[List[str]]:
    """Split `sql` into statements at top-level `;`, stripping comments and string literal bodies.

    Returns `None` if lexing hits an unclosed quote/comment (caller falls back safely).
    """
    n = len(sql)
    i = 0
    stmts: List[str] = []
    buf: List[str] = []
    last_was_ident_char = False

    while i < n:
        ch = sql[i]

        # Line comment: -- ... \n
        if ch == "-" and i + 1 < n and sql[i + 1] == "-":
            nl = sql.find("\n", i + 2)
            buf.append(" ")
            last_was_ident_char = False
            if nl == -1:
                break
            i = nl + 1
            continue

        # Block comment: /* ... */ (supports PostgreSQL nested block comments)
        if ch == "/" and i + 1 < n and sql[i + 1] == "*":
            depth = 1
            i += 2
            while i < n and depth > 0:
                if sql[i] == "/" and i + 1 < n and sql[i + 1] == "*":
                    depth += 1
                    i += 2
                elif sql[i] == "*" and i + 1 < n and sql[i + 1] == "/":
                    depth -= 1
                    i += 2
                else:
                    i += 1
            if depth != 0:
                return None
            buf.append(" ")
            last_was_ident_char = False
            continue

        # PostgreSQL escape string literal: E'...' / e'...'
        if ch in ("E", "e") and not last_was_ident_char and i + 1 < n and sql[i + 1] == "'":
            i += 2
            closed = False
            while i < n:
                c = sql[i]
                if c == "\\":
                    i += 2
                    continue
                if c == "'":
                    if i + 1 < n and sql[i + 1] == "'":
                        i += 2
                        continue
                    i += 1
                    closed = True
                    break
                i += 1
            if not closed:
                return None
            buf.append("''")
            last_was_ident_char = False
            continue

        # Standard single-quoted string literal: '...'
        if ch == "'":
            i += 1
            closed = False
            while i < n:
                if sql[i] == "'":
                    if i + 1 < n and sql[i + 1] == "'":
                        i += 2
                        continue
                    i += 1
                    closed = True
                    break
                i += 1
            if not closed:
                return None
            buf.append("''")
            last_was_ident_char = False
            continue

        # PostgreSQL dollar-quoted string literal: $tag$...$tag$
        if ch == "$":
            m = _DOLLAR_TAG_RE.match(sql, i)
            if m is not None:
                tag = m.group(0)
                end = sql.find(tag, m.end())
                if end == -1:
                    return None
                i = end + len(tag)
                buf.append("''")
                last_was_ident_char = False
                continue

        # Quoted identifiers: "...", `...`
        if ch in ('"', "`"):
            start = i
            i += 1
            closed = False
            while i < n:
                if sql[i] == ch:
                    if i + 1 < n and sql[i + 1] == ch:
                        i += 2
                        continue
                    i += 1
                    closed = True
                    break
                i += 1
            if not closed:
                return None
            buf.append(sql[start:i])
            last_was_ident_char = True
            continue

        # Statement separator
        if ch == ";":
            stmt = "".join(buf).strip()
            if stmt:
                stmts.append(stmt)
            buf.clear()
            i += 1
            last_was_ident_char = False
            continue

        buf.append(ch)
        last_was_ident_char = ch.isalnum() or ch == "_"
        i += 1

    tail = "".join(buf).strip()
    if tail:
        stmts.append(tail)
    return stmts


_QUAL_IDENT_RE = re.compile(rf"\s*{_QUAL_IDENT}")
_WORD_AT_RE = re.compile(r"\s*([A-Za-z_][A-Za-z0-9_]*)")


def _parse_truncate(stmt: str) -> _SqlOutcome:
    pos = len("TRUNCATE")
    m = _WORD_AT_RE.match(stmt, pos)
    if m and m.group(1).upper() == "TABLE":
        pos = m.end()

    tables: List[_TableRef] = []
    while True:
        m_only = _WORD_AT_RE.match(stmt, pos)
        if m_only and m_only.group(1).upper() == "ONLY":
            pos = m_only.end()
        m_id = _QUAL_IDENT_RE.match(stmt, pos)
        if not m_id:
            return _FALLBACK_OUTCOME
        tables.append(_make_table_ref(m_id.group(1), m_id.group(2)))
        pos = m_id.end()
        while pos < len(stmt) and stmt[pos].isspace():
            pos += 1
        if pos < len(stmt) and stmt[pos] == ",":
            pos += 1
            continue
        break

    # Remaining tokens must be valid TRUNCATE options only.
    rest = stmt[pos:].strip()
    if rest:
        for tok in rest.split():
            if tok.upper() not in _TRUNCATE_TAIL_WORDS:
                return _FALLBACK_OUTCOME
    return _SqlOutcome(tables=tuple(tables))


def _classify_single_statement(stmt: str) -> _SqlOutcome:
    m = _LEADING_WORD_RE.match(stmt)
    if not m:
        return _FALLBACK_OUTCOME
    verb = m.group(1).upper()

    if verb in ("SELECT", "VALUES", "TABLE"):
        if _SELECT_UNSAFE_RE.search(stmt):
            return _FALLBACK_OUTCOME
        return _NOOP_OUTCOME

    if verb in _SAFE_TRANSACTION_VERBS:
        return _NOOP_OUTCOME

    if verb == "START":
        m2 = _WORD_AT_RE.match(stmt, m.end())
        if m2 and m2.group(1).upper() == "TRANSACTION":
            return _NOOP_OUTCOME
        return _FALLBACK_OUTCOME

    if verb == "RELEASE":
        m2 = _WORD_AT_RE.match(stmt, m.end())
        if m2 and m2.group(1).upper() == "SAVEPOINT":
            return _NOOP_OUTCOME
        return _FALLBACK_OUTCOME

    if verb == "RESET":
        rest = stmt[m.end() :].strip().upper()
        if rest in ("ALL", "SEARCH_PATH") or "SEARCH_PATH" in rest:
            return _FALLBACK_OUTCOME
        return _NOOP_OUTCOME

    if verb == "SET":
        if _SEARCH_PATH_RE.search(stmt):
            return _FALLBACK_OUTCOME
        return _NOOP_OUTCOME

    if verb == "PRAGMA":
        m_name = _QUAL_IDENT_RE.match(stmt, m.end())
        if m_name and m_name.group(1) is None:
            pname, _ = _unquote_ident(m_name.group(2))
            if pname.lower() in _SAFE_PRAGMAS:
                return _NOOP_OUTCOME
        return _FALLBACK_OUTCOME

    if verb == "EXPLAIN":
        if _EXPLAIN_MUTATING_RE.search(stmt):
            return _FALLBACK_OUTCOME
        return _NOOP_OUTCOME

    if verb == "WITH":
        if _WITH_MUTATING_RE.search(stmt):
            return _FALLBACK_OUTCOME
        return _NOOP_OUTCOME

    if verb == "INSERT":
        mi = _FAST_INSERT_RE.match(stmt)
        if mi:
            return _SqlOutcome(tables=(_make_table_ref(mi.group(1), mi.group(2)),))
        return _FALLBACK_OUTCOME

    if verb == "REPLACE":
        mr = _FAST_REPLACE_RE.match(stmt)
        if mr:
            return _SqlOutcome(tables=(_make_table_ref(mr.group(1), mr.group(2)),))
        return _FALLBACK_OUTCOME

    if verb == "UPDATE":
        mu = _FAST_UPDATE_RE.match(stmt)
        if mu:
            return _SqlOutcome(tables=(_make_table_ref(mu.group(1), mu.group(2)),))
        return _FALLBACK_OUTCOME

    if verb == "DELETE":
        md = _FAST_DELETE_RE.match(stmt)
        if md:
            return _SqlOutcome(tables=(_make_table_ref(md.group(1), md.group(2)),))
        return _FALLBACK_OUTCOME

    if verb == "MERGE":
        mm = _FAST_MERGE_RE.match(stmt)
        if mm:
            return _SqlOutcome(tables=(_make_table_ref(mm.group(1), mm.group(2)),))
        return _FALLBACK_OUTCOME

    if verb == "TRUNCATE":
        return _parse_truncate(stmt)

    if verb in _DDL_VERBS:
        return _DDL_OUTCOME

    return _FALLBACK_OUTCOME


def _coerce_sql_to_str(sql: Any, connection: Any = None) -> Optional[str]:
    if isinstance(sql, str):
        return sql
    if isinstance(sql, (bytes, bytearray)):
        try:
            return bytes(sql).decode("utf-8", errors="replace")
        except Exception:  # noqa: BLE001
            return None
    # psycopg / psycopg2 `sql.Composable`
    as_string = getattr(sql, "as_string", None)
    if callable(as_string) and connection is not None:
        raw_conn = getattr(connection, "connection", None)
        if raw_conn is not None:
            try:
                rendered = as_string(raw_conn)
                if isinstance(rendered, str):
                    return rendered
            except Exception:  # noqa: BLE001
                return None
    return None


def classify_sql(sql: Any, connection: Any = None) -> _SqlOutcome:
    """Conservatively classify `sql` into dirty table references, fallback, and DDL flags."""
    text = _coerce_sql_to_str(sql, connection)
    if text is None:
        return _FALLBACK_OUTCOME

    # Ultra-fast path for single-statement ORM queries without semicolons, comments, or `$`.
    if (
        ";" not in text
        and "--" not in text
        and "/*" not in text
        and "$" not in text
        and "\\'" not in text
        and (text.count("'") & 1) == 0
    ):
        stripped = text.lstrip()
        if not stripped:
            return _NOOP_OUTCOME
        head6 = stripped[:6].upper()
        if head6 == "SELECT" and (len(stripped) == 6 or not (stripped[6].isalnum() or stripped[6] == "_")):
            if not _SELECT_UNSAFE_RE.search(stripped):
                return _NOOP_OUTCOME
        elif head6 == "INSERT" and (len(stripped) == 6 or stripped[6].isspace()):
            mi = _FAST_INSERT_RE.match(stripped)
            if mi:
                return _SqlOutcome(tables=(_make_table_ref(mi.group(1), mi.group(2)),))
        elif head6 == "UPDATE" and (len(stripped) == 6 or stripped[6].isspace()):
            mu = _FAST_UPDATE_RE.match(stripped)
            if mu:
                return _SqlOutcome(tables=(_make_table_ref(mu.group(1), mu.group(2)),))
        elif head6 == "DELETE" and (len(stripped) == 6 or stripped[6].isspace()):
            md = _FAST_DELETE_RE.match(stripped)
            if md:
                return _SqlOutcome(tables=(_make_table_ref(md.group(1), md.group(2)),))
        elif _FAST_NOOP_PREFIX_RE.match(stripped):
            return _NOOP_OUTCOME

    # Full lexed path (handles comments, string literals, multi-statement batches, CTEs, DDL, etc.)
    stmts = _split_and_strip_statements(text)
    if stmts is None:
        return _FALLBACK_OUTCOME
    if not stmts:
        return _NOOP_OUTCOME
    if len(stmts) == 1:
        return _classify_single_statement(stmts[0])

    tables: List[_TableRef] = []
    fallback = False
    schema_changed = False
    for stmt in stmts:
        res = _classify_single_statement(stmt)
        if res.tables:
            tables.extend(res.tables)
        if res.fallback:
            fallback = True
        if res.schema_changed:
            schema_changed = True
    if not tables and not fallback and not schema_changed:
        return _NOOP_OUTCOME
    return _SqlOutcome(tables=tuple(tables), fallback=fallback, schema_changed=schema_changed)


# ---------------------------------------------------------------------------------------------
# Per-alias metadata cache (tables, FK graph, triggers, seeded/post_migrate tables)
# ---------------------------------------------------------------------------------------------


class _AliasMetadata:
    __slots__ = (
        "cache_key",
        "vendor",
        "current_schema",
        "django_tables",
        "fk_dependents",
        "cross_schema_fk_tables",
        "user_trigger_tables",
        "seeded_tables",
    )

    def __init__(
        self,
        *,
        cache_key: Tuple[Any, ...],
        vendor: str,
        current_schema: str,
        django_tables: Dict[str, str],
        fk_dependents: Dict[str, Set[str]],
        cross_schema_fk_tables: Set[str],
        user_trigger_tables: Set[str],
        seeded_tables: Set[str],
    ) -> None:
        self.cache_key = cache_key
        self.vendor = vendor
        self.current_schema = current_schema
        self.django_tables = django_tables
        self.fk_dependents = fk_dependents
        self.cross_schema_fk_tables = cross_schema_fk_tables
        self.user_trigger_tables = user_trigger_tables
        self.seeded_tables = seeded_tables

    def resolve_table(self, schema: Optional[str], table: str, was_quoted: bool) -> Optional[str]:
        if schema is not None:
            if schema.lower() != self.current_schema.lower():
                return None
        if self.vendor == "sqlite":
            return self.django_tables.get(table.lower())
        if self.vendor == "postgresql":
            key = table if was_quoted else table.lower()
            return self.django_tables.get(key)
        return self.django_tables.get(table) or self.django_tables.get(table.lower())

    def cascade_closure(self, start_tables: Iterable[str]) -> Set[str]:
        visited: Set[str] = set(start_tables)
        stack: List[str] = list(visited)
        deps = self.fk_dependents
        while stack:
            cur = stack.pop()
            children = deps.get(cur)
            if not children:
                continue
            for child in children:
                if child not in visited:
                    visited.add(child)
                    stack.append(child)
        return visited


def _conn_cache_key(alias: str, conn: Any) -> Tuple[Any, ...]:
    db_name = str(conn.settings_dict.get("NAME") or "")
    if conn.vendor == "sqlite":
        try:
            if conn.is_in_memory_db():
                return (alias, conn.vendor, db_name, id(conn.connection))
        except Exception:  # noqa: BLE001
            pass
    schema_name = getattr(conn, "schema_name", None)
    return (alias, conn.vendor, db_name, schema_name)


def _find_nonempty_tables(conn: Any, tables: Sequence[str]) -> Set[str]:
    """Return the subset of `tables` that currently contain at least one row."""
    if not tables:
        return set()
    nonempty: Set[str] = set()
    quote = conn.ops.quote_name
    # Chunk by 50 to stay well under SQLite's compound-SELECT limit (500) and keep SQL tiny.
    chunk_size = 50
    with conn.cursor() as cursor:
        for start in range(0, len(tables), chunk_size):
            chunk = tables[start : start + chunk_size]
            sql = " UNION ALL ".join(
                f"SELECT {idx} WHERE EXISTS (SELECT 1 FROM {quote(tbl)})"
                for idx, tbl in enumerate(chunk)
            )
            cursor.execute(sql)
            for row in cursor.fetchall():
                nonempty.add(chunk[int(row[0])])
    return nonempty


def _build_alias_metadata(alias: str, conn: Any) -> Optional[_AliasMetadata]:
    vendor = conn.vendor
    if vendor not in ("postgresql", "sqlite"):
        return None

    # Ensure connection is open before inspecting (also gives stable `id(conn.connection)` for :memory:).
    conn.ensure_connection()
    cache_key = _conn_cache_key(alias, conn)

    raw_tables = conn.introspection.django_table_names(only_existing=True, include_views=False)
    django_tables: Dict[str, str] = {}
    for tbl in raw_tables:
        if vendor == "sqlite":
            django_tables[tbl.lower()] = tbl
        else:
            django_tables[conn.introspection.identifier_converter(tbl)] = tbl

    fk_dependents: Dict[str, Set[str]] = {}
    cross_schema_fk_tables: Set[str] = set()
    user_trigger_tables: Set[str] = set()
    current_schema = "main" if vendor == "sqlite" else "public"

    with conn.cursor() as cursor:
        if vendor == "postgresql":
            cursor.execute("SELECT current_schema()")
            row = cursor.fetchone()
            if row and row[0]:
                current_schema = str(row[0])

            # Foreign-key dependents (parent -> child) in current schema + cross-schema refs.
            cursor.execute(
                """
                SELECT ref_cls.relname, child_cls.relname, (child_ns.nspname = current_schema())
                FROM pg_constraint con
                JOIN pg_class child_cls ON child_cls.oid = con.conrelid
                JOIN pg_namespace child_ns ON child_ns.oid = child_cls.relnamespace
                JOIN pg_class ref_cls ON ref_cls.oid = con.confrelid
                JOIN pg_namespace ref_ns ON ref_ns.oid = ref_cls.relnamespace
                WHERE con.contype = 'f'
                  AND ref_ns.nspname = current_schema()
                """
            )
            for parent_raw, child_raw, same_schema in cursor.fetchall():
                parent = django_tables.get(parent_raw, parent_raw)
                if not same_schema:
                    cross_schema_fk_tables.add(parent)
                else:
                    child = django_tables.get(child_raw, child_raw)
                    fk_dependents.setdefault(parent, set()).add(child)

            # Non-internal triggers (excludes PostgreSQL internal FK constraint triggers).
            cursor.execute(
                """
                SELECT DISTINCT c.relname
                FROM pg_trigger t
                JOIN pg_class c ON c.oid = t.tgrelid
                JOIN pg_namespace n ON n.oid = c.relnamespace
                WHERE NOT t.tgisinternal
                  AND n.nspname = current_schema()
                """
            )
            for (relname,) in cursor.fetchall():
                user_trigger_tables.add(django_tables.get(relname, relname))
        else:
            # SQLite FK dependents via PRAGMA foreign_key_list
            quote = conn.ops.quote_name
            for child_tbl in raw_tables:
                cursor.execute(f"PRAGMA foreign_key_list({quote(child_tbl)})")
                for fk_row in cursor.fetchall():
                    parent_raw = str(fk_row[2])
                    parent = django_tables.get(parent_raw.lower(), parent_raw)
                    fk_dependents.setdefault(parent, set()).add(child_tbl)

            # SQLite user triggers
            cursor.execute("SELECT DISTINCT tbl_name FROM sqlite_master WHERE type = 'trigger'")
            for (tbl_name,) in cursor.fetchall():
                if tbl_name:
                    user_trigger_tables.add(django_tables.get(str(tbl_name).lower(), str(tbl_name)))

    seeded_tables = _find_nonempty_tables(conn, raw_tables)

    return _AliasMetadata(
        cache_key=cache_key,
        vendor=vendor,
        current_schema=current_schema,
        django_tables=django_tables,
        fk_dependents=fk_dependents,
        cross_schema_fk_tables=cross_schema_fk_tables,
        user_trigger_tables=user_trigger_tables,
        seeded_tables=seeded_tables,
    )


# ---------------------------------------------------------------------------------------------
# Per-test tracker & global instrumentation state
# ---------------------------------------------------------------------------------------------


def _canonical_alias(conn: Any) -> str:
    alias = getattr(conn, "alias", "default")
    mirror = (getattr(conn, "settings_dict", None) or {}).get("TEST", {}).get("MIRROR")
    return str(mirror) if mirror else str(alias)


class _DirtyTableTracker:
    __slots__ = ("_lock", "dirty_tables", "fallback_aliases", "schema_changed_aliases")

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self.dirty_tables: Dict[str, Set[_TableRef]] = {}
        self.fallback_aliases: Set[str] = set()
        self.schema_changed_aliases: Set[str] = set()

    def observe_sql(self, conn: Any, sql: Any) -> None:
        alias = _canonical_alias(conn)
        if alias in self.fallback_aliases and alias in self.schema_changed_aliases:
            return
        outcome = classify_sql(sql, conn)
        if not outcome.tables and not outcome.fallback and not outcome.schema_changed:
            return
        with self._lock:
            if outcome.tables:
                bucket = self.dirty_tables.get(alias)
                if bucket is None:
                    bucket = set()
                    self.dirty_tables[alias] = bucket
                bucket.update(outcome.tables)
            if outcome.fallback:
                self.fallback_aliases.add(alias)
            if outcome.schema_changed:
                self.schema_changed_aliases.add(alias)

    def mark_fallback(self, conn: Any, *, schema_changed: bool = False) -> None:
        alias = _canonical_alias(conn)
        with self._lock:
            self.fallback_aliases.add(alias)
            if schema_changed:
                self.schema_changed_aliases.add(alias)


_ACTIVE_TRACKER: Optional[_DirtyTableTracker] = None
_METADATA_CACHE: Dict[str, _AliasMetadata] = {}
_INSTALLED: bool = False
_PLUGIN_REF: Any = None
_ORIGINALS: Dict[str, Any] = {}
_STATS: Dict[str, int] = {"skipped": 0, "dirty_flushed": 0, "full_flushed": 0}


def get_dirty_flush_stats() -> Dict[str, int]:
    """Return telemetry counts (`skipped`, `dirty_flushed`, `full_flushed`) for this worker."""
    return dict(_STATS)


def reset_dirty_flush_stats() -> None:
    _STATS["skipped"] = 0
    _STATS["dirty_flushed"] = 0
    _STATS["full_flushed"] = 0


def invalidate_metadata_cache(alias: Optional[str] = None) -> None:
    if alias is None:
        _METADATA_CACHE.clear()
    else:
        _METADATA_CACHE.pop(alias, None)


def _is_transactional_only_cls(cls: type) -> bool:
    from django.test import TestCase, TransactionTestCase

    if not issubclass(cls, TransactionTestCase):
        return False
    if issubclass(cls, TestCase):
        # TestCase uses atomic rollback unless the DB backend doesn't support transactions.
        try:
            return not cls._databases_support_transactions()
        except Exception:  # noqa: BLE001
            return False
    return True


def _ensure_metadata_for_class(cls: type) -> None:
    """Snapshot clean-DB metadata for all non-mirror aliases BEFORE any test writes run."""
    global _ACTIVE_TRACKER

    if getattr(cls, "available_apps", None) is not None or getattr(cls, "serialized_rollback", False):
        return

    from django.db import connections

    try:
        db_names = cls._databases_names(include_mirrors=False)
    except Exception:  # noqa: BLE001
        return

    saved = _ACTIVE_TRACKER
    _ACTIVE_TRACKER = None
    try:
        for db_name in db_names:
            conn = connections[db_name]
            if conn.vendor not in ("postgresql", "sqlite"):
                continue
            cached = _METADATA_CACHE.get(db_name)
            if cached is not None and cached.cache_key == _conn_cache_key(db_name, conn):
                continue
            try:
                meta = _build_alias_metadata(db_name, conn)
            except Exception:  # noqa: BLE001
                meta = None
            if meta is not None:
                _METADATA_CACHE[db_name] = meta
    finally:
        _ACTIVE_TRACKER = saved


def _record_ddl_dirty_alias(alias: str) -> None:
    plugin = _PLUGIN_REF
    if plugin is None:
        return
    state = getattr(plugin, "db_state", None)
    if state is not None and hasattr(state, "ddl_dirty_aliases"):
        state.ddl_dirty_aliases.add(alias)


def _full_flush_alias(test_case: Any, db_name: str) -> None:
    from django.core.management import call_command
    from django.db import connections

    _STATS["full_flushed"] += 1
    inhibit_post_migrate = test_case.available_apps is not None or (
        test_case.serialized_rollback
        and hasattr(connections[db_name], "_test_serialized_contents")
    )
    call_command(
        "flush",
        verbosity=0,
        interactive=False,
        database=db_name,
        reset_sequences=False,
        allow_cascade=test_case.available_apps is not None,
        inhibit_post_migrate=inhibit_post_migrate,
    )
    # Full flush may wipe data-migration rows or follow DDL; refresh metadata lazily next time.
    invalidate_metadata_cache(db_name)


def _resync_seeded_sequences_pg(conn: Any, meta: _AliasMetadata) -> None:
    """Restore PostgreSQL sequences on untouched seeded/`post_migrate` tables after `reset_sequences=True`.

    Django's `TransactionTestCase._reset_sequences()` resets *every* sequence to 1 (including
    `django_content_type` and `auth_permission`). Full `flush` re-populates those tables via
    `emit_post_migrate_signal`, advancing their sequences again; dirty-table flush keeps those
    tables intact, so we resync their sequences to `COALESCE(MAX(col), 1)`.
    """
    if conn.vendor != "postgresql" or not meta.seeded_tables:
        return
    qn = conn.ops.quote_name
    sqls: List[str] = []
    for seq_info in conn.introspection.sequence_list():
        tbl = seq_info.get("table")
        if tbl not in meta.seeded_tables:
            continue
        col = seq_info.get("column") or "id"
        q_tbl = qn(tbl)
        q_col = qn(col)
        sqls.append(
            f"SELECT setval(pg_get_serial_sequence('{q_tbl}', '{col}'), "
            f"COALESCE(MAX({q_col}), 1), MAX({q_col}) IS NOT NULL) FROM {q_tbl};"
        )
    if not sqls:
        return
    with conn.cursor() as cursor:
        for sql in sqls:
            cursor.execute(sql)


def _dirty_flush_alias(test_case: Any, db_name: str, tracker: _DirtyTableTracker) -> None:
    from django.core.management.color import no_style
    from django.db import connections

    if db_name in tracker.schema_changed_aliases:
        _record_ddl_dirty_alias(db_name)
        invalidate_metadata_cache(db_name)

    if db_name in tracker.fallback_aliases:
        _full_flush_alias(test_case, db_name)
        return

    conn = connections[db_name]
    reset_seq_test = bool(getattr(test_case, "reset_sequences", False))
    meta = _METADATA_CACHE.get(db_name)
    raw_dirty = tracker.dirty_tables.get(db_name)
    if not raw_dirty:
        if reset_seq_test and conn.vendor == "postgresql":
            if meta is None or meta.cache_key != _conn_cache_key(db_name, conn):
                _full_flush_alias(test_case, db_name)
                return
            try:
                _resync_seeded_sequences_pg(conn, meta)
            except Exception:  # noqa: BLE001
                invalidate_metadata_cache(db_name)
                _full_flush_alias(test_case, db_name)
                return
        _STATS["skipped"] += 1
        return

    if meta is None or meta.cache_key != _conn_cache_key(db_name, conn):
        _full_flush_alias(test_case, db_name)
        return

    resolved_dirty: Set[str] = set()
    for schema, table, was_quoted in raw_dirty:
        # Ignore SQLite's internal `sqlite_sequence` bookkeeping (touched by `_reset_sequences`).
        if conn.vendor == "sqlite" and table.lower() == "sqlite_sequence" and schema is None:
            continue
        canonical = meta.resolve_table(schema, table, was_quoted)
        if canonical is None:
            # Unknown table, unmanaged model/view, or cross-schema write -> safe full flush.
            _full_flush_alias(test_case, db_name)
            return
        resolved_dirty.add(canonical)

    if not resolved_dirty:
        if reset_seq_test and conn.vendor == "postgresql":
            try:
                _resync_seeded_sequences_pg(conn, meta)
            except Exception:  # noqa: BLE001
                invalidate_metadata_cache(db_name)
                _full_flush_alias(test_case, db_name)
                return
        _STATS["skipped"] += 1
        return

    if conn.vendor not in ("postgresql", "sqlite"):
        _full_flush_alias(test_case, db_name)
        return

    affected = meta.cascade_closure(resolved_dirty)
    if (
        (affected & meta.seeded_tables)
        or (affected & meta.user_trigger_tables)
        or (affected & meta.cross_schema_fk_tables)
    ):
        _full_flush_alias(test_case, db_name)
        return

    dirty_list = sorted(resolved_dirty)
    reset_seq = reset_seq_test and conn.vendor == "postgresql"
    try:
        sql_list = conn.ops.sql_flush(
            no_style(),
            dirty_list,
            reset_sequences=reset_seq,
            allow_cascade=True,
        )
        if sql_list:
            conn.ops.execute_sql_flush(sql_list)
        if reset_seq:
            _resync_seeded_sequences_pg(conn, meta)
        _STATS["dirty_flushed"] += 1
    except Exception:  # noqa: BLE001
        invalidate_metadata_cache(db_name)
        _full_flush_alias(test_case, db_name)


# ---------------------------------------------------------------------------------------------
# Install / uninstall hooks
# ---------------------------------------------------------------------------------------------

_DANGEROUS_CURSOR_ATTRS = frozenset({"copy", "copy_from", "copy_expert", "executescript"})


def install_dirty_table_flush(plugin: Any) -> None:
    """Instrument Django's `CursorWrapper` and `TransactionTestCase` for dirty-table flushing."""
    global _INSTALLED, _PLUGIN_REF

    _PLUGIN_REF = plugin
    if _INSTALLED:
        return

    from django.db.backends.utils import CursorWrapper
    from django.test import TransactionTestCase

    orig_execute = CursorWrapper._execute
    orig_executemany = CursorWrapper._executemany
    orig_callproc = CursorWrapper.callproc
    orig_getattr = CursorWrapper.__getattr__

    orig_setup_class = TransactionTestCase.__dict__.get("setUpClass")
    orig_pre_setup = TransactionTestCase.__dict__["_pre_setup"]
    orig_fixture_teardown = TransactionTestCase.__dict__["_fixture_teardown"]
    orig_post_teardown = TransactionTestCase.__dict__.get("_post_teardown")
    orig_teardown_class = TransactionTestCase.__dict__.get("tearDownClass")

    _ORIGINALS.clear()
    _ORIGINALS.update(
        {
            "CursorWrapper._execute": orig_execute,
            "CursorWrapper._executemany": orig_executemany,
            "CursorWrapper.callproc": orig_callproc,
            "CursorWrapper.__getattr__": orig_getattr,
            "TransactionTestCase.setUpClass": orig_setup_class,
            "TransactionTestCase._pre_setup": orig_pre_setup,
            "TransactionTestCase._fixture_teardown": orig_fixture_teardown,
            "TransactionTestCase._post_teardown": orig_post_teardown,
            "TransactionTestCase.tearDownClass": orig_teardown_class,
        }
    )

    def _kyto_execute(self: Any, sql: Any, params: Any, *ignored_wrapper_args: Any) -> Any:
        tracker = _ACTIVE_TRACKER
        if tracker is not None:
            tracker.observe_sql(self.db, sql)
        return orig_execute(self, sql, params, *ignored_wrapper_args)

    def _kyto_executemany(self: Any, sql: Any, param_list: Any, *ignored_wrapper_args: Any) -> Any:
        tracker = _ACTIVE_TRACKER
        if tracker is not None:
            tracker.observe_sql(self.db, sql)
        return orig_executemany(self, sql, param_list, *ignored_wrapper_args)

    def _kyto_callproc(self: Any, procname: Any, params: Any = None, kparams: Any = None) -> Any:
        tracker = _ACTIVE_TRACKER
        if tracker is not None:
            tracker.mark_fallback(self.db)
        return orig_callproc(self, procname, params, kparams)

    def _kyto_getattr(self: Any, attr: str) -> Any:
        tracker = _ACTIVE_TRACKER
        if tracker is not None and attr in _DANGEROUS_CURSOR_ATTRS:
            tracker.mark_fallback(self.db)
        return orig_getattr(self, attr)

    @classmethod  # type: ignore[misc]
    def _kyto_setup_class(cls: type) -> None:
        global _ACTIVE_TRACKER
        if _is_transactional_only_cls(cls):
            _ensure_metadata_for_class(cls)
            if _ACTIVE_TRACKER is None:
                _ACTIVE_TRACKER = _DirtyTableTracker()
        try:
            if orig_setup_class is not None:
                orig_setup_class.__func__(cls)
            else:
                super(TransactionTestCase, cls).setUpClass()
        except BaseException:
            if _is_transactional_only_cls(cls):
                _ACTIVE_TRACKER = None
            raise

    if isinstance(orig_pre_setup, classmethod):
        orig_pre_setup_fn = orig_pre_setup.__func__

        @classmethod  # type: ignore[misc]
        def _kyto_pre_setup(cls: type, *args: Any, **kwargs: Any) -> Any:
            global _ACTIVE_TRACKER
            if _is_transactional_only_cls(cls):
                if _ACTIVE_TRACKER is None:
                    _ensure_metadata_for_class(cls)
                    _ACTIVE_TRACKER = _DirtyTableTracker()
            try:
                return orig_pre_setup_fn(cls, *args, **kwargs)
            except BaseException:
                if _is_transactional_only_cls(cls):
                    _ACTIVE_TRACKER = None
                raise
    else:

        def _kyto_pre_setup(self: Any, *args: Any, **kwargs: Any) -> Any:  # type: ignore[misc]
            global _ACTIVE_TRACKER
            cls = type(self)
            if _is_transactional_only_cls(cls):
                if _ACTIVE_TRACKER is None:
                    _ensure_metadata_for_class(cls)
                    _ACTIVE_TRACKER = _DirtyTableTracker()
            try:
                return orig_pre_setup(self, *args, **kwargs)
            except BaseException:
                if _is_transactional_only_cls(cls):
                    _ACTIVE_TRACKER = None
                raise

    def _kyto_fixture_teardown(self: Any) -> None:
        global _ACTIVE_TRACKER
        tracker = _ACTIVE_TRACKER
        _ACTIVE_TRACKER = None

        if (
            tracker is None
            or self.available_apps is not None
            or self.serialized_rollback
        ):
            if tracker is not None:
                for alias in tracker.schema_changed_aliases:
                    _record_ddl_dirty_alias(alias)
            _STATS["full_flushed"] += len(self._databases_names(include_mirrors=False))
            try:
                orig_fixture_teardown(self)
            finally:
                for db_name in self._databases_names(include_mirrors=False):
                    invalidate_metadata_cache(db_name)
            return

        for db_name in self._databases_names(include_mirrors=False):
            _dirty_flush_alias(self, db_name, tracker)

    def _kyto_post_teardown(self: Any) -> None:
        global _ACTIVE_TRACKER
        try:
            if orig_post_teardown is not None:
                orig_post_teardown(self)
            else:
                super(TransactionTestCase, self)._post_teardown()
        finally:
            if _is_transactional_only_cls(type(self)):
                _ACTIVE_TRACKER = None

    @classmethod  # type: ignore[misc]
    def _kyto_teardown_class(cls: type) -> None:
        global _ACTIVE_TRACKER
        try:
            if orig_teardown_class is not None:
                orig_teardown_class.__func__(cls)
            else:
                super(TransactionTestCase, cls).tearDownClass()
        finally:
            if _is_transactional_only_cls(cls):
                _ACTIVE_TRACKER = None

    CursorWrapper._execute = _kyto_execute  # type: ignore[method-assign]
    CursorWrapper._executemany = _kyto_executemany  # type: ignore[method-assign]
    CursorWrapper.callproc = _kyto_callproc  # type: ignore[method-assign]
    CursorWrapper.__getattr__ = _kyto_getattr  # type: ignore[method-assign]

    TransactionTestCase.setUpClass = _kyto_setup_class  # type: ignore[method-assign]
    TransactionTestCase._pre_setup = _kyto_pre_setup  # type: ignore[method-assign]
    TransactionTestCase._fixture_teardown = _kyto_fixture_teardown  # type: ignore[method-assign]
    TransactionTestCase._post_teardown = _kyto_post_teardown  # type: ignore[method-assign]
    TransactionTestCase.tearDownClass = _kyto_teardown_class  # type: ignore[method-assign]

    _INSTALLED = True


def uninstall_dirty_table_flush() -> None:
    """Restore original Django methods and clear cached state."""
    global _INSTALLED, _ACTIVE_TRACKER, _PLUGIN_REF

    _ACTIVE_TRACKER = None
    _METADATA_CACHE.clear()
    _PLUGIN_REF = None

    if not _INSTALLED:
        return

    try:
        from django.db.backends.utils import CursorWrapper
        from django.test import TransactionTestCase

        CursorWrapper._execute = _ORIGINALS["CursorWrapper._execute"]
        CursorWrapper._executemany = _ORIGINALS["CursorWrapper._executemany"]
        CursorWrapper.callproc = _ORIGINALS["CursorWrapper.callproc"]
        CursorWrapper.__getattr__ = _ORIGINALS["CursorWrapper.__getattr__"]

        for attr in ("setUpClass", "_pre_setup", "_fixture_teardown", "_post_teardown", "tearDownClass"):
            orig = _ORIGINALS.get(f"TransactionTestCase.{attr}")
            if orig is not None:
                setattr(TransactionTestCase, attr, orig)
            elif attr in TransactionTestCase.__dict__:
                delattr(TransactionTestCase, attr)
    finally:
        _ORIGINALS.clear()
        _INSTALLED = False
