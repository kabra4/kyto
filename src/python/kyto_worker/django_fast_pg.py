"""PostgreSQL fast-path helpers for `--fast-pg` and `--fast-db`.

1. `--fast-pg`: redirects every PostgreSQL alias in `django.conf.settings.DATABASES` (and live
   `django.db.connections`) to kyto's managed ephemeral Unix-socket Postgres sidecar, dropping
   TCP/SSL-only connection options that would break Unix-socket trust auth.
2. `--fast-db` (external Postgres): injects per-session
   `OPTIONS: {"options": "-c synchronous_commit=off -c jit=off"}` while preserving any existing
   libpq `options` flags configured by the project.
3. `--fast-db` (`UNLOGGED` tables): patches Django's `BaseDatabaseSchemaEditor` for PostgreSQL
   connections so `CREATE TABLE` emits `CREATE UNLOGGED TABLE` (eliminating WAL generation and
   multi-worker `WALInsertLock` contention), while leaving SQLite/other backends and PostgreSQL
   `PARTITION BY` tables untouched.
"""

from __future__ import annotations

import os
import re
import sys
from typing import Any, Dict, Optional

# Connection OPTIONS keys specific to TCP/SSL/pgpass/service that are incompatible with
# connecting to our local Unix-socket trust-auth sidecar.
_FAST_PG_STRIP_OPTIONS = (
    "sslmode",
    "sslcert",
    "sslkey",
    "sslrootcert",
    "sslcrl",
    "sslcrldir",
    "sslpassword",
    "sslnegotiation",
    "hostaddr",
    "service",
    "passfile",
    "channel_binding",
)

_SYNC_COMMIT_OPT_RE = re.compile(r"\bsynchronous_commit\s*=", re.IGNORECASE)
_JIT_OPT_RE = re.compile(r"\bjit\s*=", re.IGNORECASE)
_CREATE_TABLE_RE = re.compile(r"^(\s*CREATE\s+)TABLE\b", re.IGNORECASE)
_CREATE_UNLOGGED_TABLE_RE = re.compile(r"^(\s*CREATE\s+)UNLOGGED\s+TABLE\b", re.IGNORECASE)
_PARTITION_BY_RE = re.compile(r"\bPARTITION\s+BY\b", re.IGNORECASE)

_unlogged_patch_installed = False
_orig_schema_init: Any = None
_orig_schema_table_sql: Any = None
_orig_schema_execute: Any = None


def _engine_looks_postgresql(engine: str) -> bool:
    low = (engine or "").lower()
    if "cockroach" in low:
        return False
    return any(tok in low for tok in ("postgresql", "postgis", "postgres"))


def _alias_is_postgresql(alias: str, db_cfg: Dict[str, Any], *, after_setup: bool) -> bool:
    if after_setup:
        try:
            from django.db import connections

            conn = connections[alias]
            return getattr(conn, "vendor", None) == "postgresql"
        except Exception:  # noqa: BLE001
            pass
    return _engine_looks_postgresql(str(db_cfg.get("ENGINE") or ""))


def merge_pg_fast_session_options(existing: Optional[str]) -> str:
    """Append `-c synchronous_commit=off -c jit=off` unless already specified in `existing`."""
    base = (existing or "").strip()
    additions = []
    if not _SYNC_COMMIT_OPT_RE.search(base):
        additions.append("-c synchronous_commit=off")
    if not _JIT_OPT_RE.search(base):
        additions.append("-c jit=off")
    if not additions:
        return base
    if not base:
        return " ".join(additions)
    return base + " " + " ".join(additions)


def _sync_live_connection_settings(alias: str, updated_cfg: Dict[str, Any], *, after_setup: bool) -> None:
    """Keep `django.db.connections.databases` and any already-instantiated wrapper in sync."""
    if "django.db" not in sys.modules and not after_setup:
        return
    try:
        from django.db import connections
    except Exception:  # noqa: BLE001
        return

    try:
        raw_dbs = connections.__dict__.get("databases")
        if isinstance(raw_dbs, dict) and alias in raw_dbs:
            target = raw_dbs[alias]
            if isinstance(target, dict):
                for key in ("HOST", "PORT", "USER", "PASSWORD"):
                    if key in updated_cfg:
                        target[key] = updated_cfg[key]
                if "OPTIONS" in updated_cfg:
                    target["OPTIONS"] = dict(updated_cfg["OPTIONS"])
    except Exception:  # noqa: BLE001
        pass

    try:
        storage = getattr(connections, "_connections", None)
        conn = getattr(storage, alias, None) if storage is not None else None
        if conn is not None and isinstance(getattr(conn, "settings_dict", None), dict):
            sd = conn.settings_dict
            for key in ("HOST", "PORT", "USER", "PASSWORD"):
                if key in updated_cfg:
                    sd[key] = updated_cfg[key]
            if "OPTIONS" in updated_cfg:
                sd["OPTIONS"] = dict(updated_cfg["OPTIONS"])
    except Exception:  # noqa: BLE001
        pass


def apply_fast_pg_database_settings(opts: Dict[str, Any], *, after_setup: bool = False) -> None:
    """Apply `--fast-pg` Unix-socket redirection and/or `--fast-db` external PG session options."""
    socket_dir = opts.get("fast_pg_socket_dir") or ""
    fast_db = bool(opts.get("fast_db"))
    if not socket_dir and not fast_db:
        return

    if socket_dir:
        port_str = str(opts.get("fast_pg_port") or 5432)
        user_str = str(opts.get("fast_pg_user") or "postgres")
        os.environ["KYTO_FAST_PG_SOCKET"] = str(socket_dir)
        os.environ["KYTO_FAST_PG_PORT"] = port_str
        os.environ["KYTO_FAST_PG_USER"] = user_str

    if "django.conf" not in sys.modules:
        return
    import django.conf

    if not django.conf.settings.configured:
        return
    databases = getattr(django.conf.settings, "DATABASES", None)
    if not isinstance(databases, dict):
        return

    for alias, db_cfg in databases.items():
        if not isinstance(db_cfg, dict):
            continue
        if not _alias_is_postgresql(alias, db_cfg, after_setup=after_setup):
            continue

        if socket_dir:
            db_cfg["HOST"] = str(socket_dir)
            db_cfg["PORT"] = str(opts.get("fast_pg_port") or 5432)
            db_cfg["USER"] = str(opts.get("fast_pg_user") or "postgres")
            db_cfg["PASSWORD"] = ""
            raw_opts = db_cfg.get("OPTIONS")
            if isinstance(raw_opts, dict):
                cleaned_opts = dict(raw_opts)
                for key in _FAST_PG_STRIP_OPTIONS:
                    cleaned_opts.pop(key, None)
                db_cfg["OPTIONS"] = cleaned_opts
        elif fast_db:
            # External PostgreSQL under `--fast-db`: inject per-session fast GUC options.
            existing_opts = dict(db_cfg.get("OPTIONS") or {})
            existing_opts["options"] = merge_pg_fast_session_options(existing_opts.get("options"))
            db_cfg["OPTIONS"] = existing_opts

        _sync_live_connection_settings(alias, db_cfg, after_setup=after_setup)


def rewrite_create_table_unlogged(sql: str) -> str:
    """Rewrite a PostgreSQL `CREATE TABLE` statement/template to `CREATE UNLOGGED TABLE`.

    Leaves `CREATE UNLOGGED/TEMP/TEMPORARY/FOREIGN TABLE` and partitioned tables
    (`PARTITION BY`, which PostgreSQL forbids making UNLOGGED) untouched.
    """
    if not isinstance(sql, str):
        return sql
    if _PARTITION_BY_RE.search(sql):
        # If a custom subclass appended `PARTITION BY` after `sql_create_table` was already
        # rewritten to `CREATE UNLOGGED TABLE`, strip `UNLOGGED` back out.
        return _CREATE_UNLOGGED_TABLE_RE.sub(r"\1TABLE", sql, count=1)
    return _CREATE_TABLE_RE.sub(r"\1UNLOGGED TABLE", sql, count=1)


def install_unlogged_tables_patch() -> None:
    """Patch Django's `BaseDatabaseSchemaEditor` so PostgreSQL tables are created `UNLOGGED`."""
    global _unlogged_patch_installed, _orig_schema_init, _orig_schema_table_sql, _orig_schema_execute

    if _unlogged_patch_installed:
        return

    from django.db.backends.base.schema import BaseDatabaseSchemaEditor

    orig_init = BaseDatabaseSchemaEditor.__init__
    orig_table_sql = BaseDatabaseSchemaEditor.table_sql
    orig_execute = BaseDatabaseSchemaEditor.execute

    def _patched_init(self: Any, *args: Any, **kwargs: Any) -> None:
        orig_init(self, *args, **kwargs)
        conn = getattr(self, "connection", None)
        if getattr(conn, "vendor", None) == "postgresql":
            tpl = getattr(self, "sql_create_table", None)
            if isinstance(tpl, str):
                rewritten = rewrite_create_table_unlogged(tpl)
                if rewritten != tpl:
                    self.sql_create_table = rewritten

    def _patched_table_sql(self: Any, model: Any) -> Any:
        sql, params = orig_table_sql(self, model)
        conn = getattr(self, "connection", None)
        if getattr(conn, "vendor", None) == "postgresql" and isinstance(sql, str):
            sql = rewrite_create_table_unlogged(sql)
        return sql, params

    def _patched_execute(self: Any, sql: Any, params: Any = ()) -> Any:
        conn = getattr(self, "connection", None)
        if (
            getattr(conn, "vendor", None) == "postgresql"
            and isinstance(sql, str)
            and (_CREATE_TABLE_RE.match(sql) or _CREATE_UNLOGGED_TABLE_RE.match(sql))
            and ";" not in sql.rstrip().rstrip(";")
        ):
            sql = rewrite_create_table_unlogged(sql)
        return orig_execute(self, sql, params)

    _orig_schema_init = orig_init
    _orig_schema_table_sql = orig_table_sql
    _orig_schema_execute = orig_execute

    BaseDatabaseSchemaEditor.__init__ = _patched_init  # type: ignore[method-assign]
    BaseDatabaseSchemaEditor.table_sql = _patched_table_sql  # type: ignore[method-assign]
    BaseDatabaseSchemaEditor.execute = _patched_execute  # type: ignore[method-assign]
    _unlogged_patch_installed = True


def uninstall_unlogged_tables_patch() -> None:
    """Restore Django's `BaseDatabaseSchemaEditor` methods."""
    global _unlogged_patch_installed, _orig_schema_init, _orig_schema_table_sql, _orig_schema_execute

    if not _unlogged_patch_installed:
        return
    try:
        from django.db.backends.base.schema import BaseDatabaseSchemaEditor

        if _orig_schema_init is not None:
            BaseDatabaseSchemaEditor.__init__ = _orig_schema_init  # type: ignore[method-assign]
        if _orig_schema_table_sql is not None:
            BaseDatabaseSchemaEditor.table_sql = _orig_schema_table_sql  # type: ignore[method-assign]
        if _orig_schema_execute is not None:
            BaseDatabaseSchemaEditor.execute = _orig_schema_execute  # type: ignore[method-assign]
    finally:
        _orig_schema_init = None
        _orig_schema_table_sql = None
        _orig_schema_execute = None
        _unlogged_patch_installed = False
