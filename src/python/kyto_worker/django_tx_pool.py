"""Low-overhead Django test transactions: cached `PytestDjangoTestCase`, lazy multi-DB `atomic`,
and worker-level outer transaction / savepoint pooling.

Always active whenever Django is configured in a kyto worker:

1. **Cached `PytestDjangoTestCase` variants:** avoids dynamically creating a new subclass and
   running `setUpClass` / `tearDownClass` / `doClassCleanups` / `mock.patch` / unused `Client()`
   allocation on every `@pytest.mark.django_db` or `db`-fixture test, while still validating
   database aliases and enforcing `DatabaseOperationForbidden` on disallowed aliases.
2. **Lazy multi-DB `atomic`:** defers `ensure_connection()` / `BEGIN` / `SAVEPOINT` on each DB
   alias until the first query, connection access, or nested savepoint actually runs on that
   alias (0 SQL roundtrips on unused aliases or mocked tests), while keeping `in_atomic_block`,
   `get_autocommit()`, `atomic(durable=True)`, `on_commit`, `captureOnCommitCallbacks`, and
   `assertNumQueries` 100% faithful to Django.
3. **Outer transaction & savepoint pooling:** keeps one outer transaction (`BEGIN` + active
   baseline `SAVEPOINT`) open per worker across consecutive `TestCase` and `@pytest.mark.django_db`
   tests, reuses a single per-class test savepoint across methods in `TestCase` classes with
   `setUpTestData()`, and pipelines `SET CONSTRAINTS ALL IMMEDIATE; ROLLBACK TO SAVEPOINT` into a
   single roundtrip on PostgreSQL. Recycles outer transactions before PostgreSQL's 64-subxid cache
   limit and drains cleanly on transactional tests, external `django_db_blocker.unblock()`,
   `setting_changed` (`TIME_ZONE`/`USE_TZ`/`DATABASES`), or session teardown.
"""

from __future__ import annotations

import contextlib
import threading
from typing import Any, Dict, Iterable, List, Optional, Sequence, Tuple

# Strictly below PostgreSQL's PGPROC_MAX_CACHED_SUBXIDS (64) so pooled outer transactions never
# overflow subtransaction XID caches or accumulate unbounded transaction/lock memory.
MAX_POOL_ROLLBACKS = 48

# libpq PQtransactionStatus enum values (shared by psycopg2 and psycopg3).
_PG_TX_IDLE = 0
_PG_TX_ACTIVE = 1
_PG_TX_INTRANS = 2
_PG_TX_INERROR = 3
_PG_TX_UNKNOWN = 4

_STATS: Dict[str, int] = {
    "cached_cls_hits": 0,
    "cached_cls_misses": 0,
    "lazy_skipped": 0,
    "clean_skipped": 0,
    "outer_created": 0,
    "savepoint_reused": 0,
    "pipelined_pg_rollbacks": 0,
    "pool_recycled": 0,
    "pool_drained": 0,
}


def get_tx_pool_stats() -> Dict[str, int]:
    """Return a snapshot of transaction-pool / lazy-atomic counters (for diagnostics & tests)."""
    return dict(_STATS)


def reset_tx_pool_stats() -> None:
    """Zero transaction-pool counters."""
    for key in _STATS:
        _STATS[key] = 0


def _pg_tx_status(conn: Any) -> Optional[int]:
    """Read libpq transaction status in memory (0 SQL roundtrips) for psycopg2 / psycopg3."""
    raw = conn.connection
    if raw is None:
        return None
    if getattr(raw, "closed", False):
        return _PG_TX_UNKNOWN
    info = getattr(raw, "info", None)
    if info is not None:
        status = getattr(info, "transaction_status", None)
        if status is not None:
            return int(status)
    getter = getattr(raw, "get_transaction_status", None)
    if getter is not None:
        try:
            return int(getter())
        except Exception:  # noqa: BLE001
            return _PG_TX_UNKNOWN
    return None


def _sqlite_total_changes(conn: Any) -> Optional[int]:
    if conn.vendor != "sqlite":
        return None
    raw = conn.connection
    if raw is None:
        return None
    return getattr(raw, "total_changes", None)


def _reset_django_tenants_search_path(conn: Any) -> None:
    # django-tenants caches `search_path_set` in Python; rolling back to a savepoint reverts
    # any `SET search_path` executed after that savepoint on PostgreSQL.
    if hasattr(conn, "search_path_set"):
        conn.search_path_set = False


class _PooledAtomicToken:
    """Lightweight entry pushed onto `conn.atomic_blocks` to satisfy `atomic(durable=True)`."""

    __slots__ = ("using", "savepoint", "durable", "_from_testcase")

    def __init__(self, using: str) -> None:
        self.using = using
        self.savepoint = True
        self.durable = False
        self._from_testcase = True


class _PooledOuterTx:
    """An open worker-level outer transaction (`BEGIN` + baseline `SAVEPOINT`) for one DB alias."""

    __slots__ = (
        "key",
        "alias",
        "conn",
        "token",
        "pool_sid",
        "dirty_rollbacks",
        "close_on_exit",
        "in_use",
    )

    def __init__(self, key: Tuple[int, str], alias: str, conn: Any, token: _PooledAtomicToken, pool_sid: str) -> None:
        self.key = key
        self.alias = alias
        self.conn = conn
        self.token = token
        self.pool_sid = pool_sid
        self.dirty_rollbacks = 0
        self.close_on_exit = False
        self.in_use = True


class _LazyAtomicLease:
    """Per-alias isolation lease for either level 1 (func test / TestCase class) or level 2 (TestCase method)."""

    __slots__ = (
        "pool",
        "alias",
        "conn",
        "level",
        "parent",
        "token",
        "outer",
        "sid",
        "reusable_child_sid",
        "shares_parent_sid",
        "materialized",
        "dirty",
        "materializing",
        "prev_autocommit",
        "prev_atomic_len",
        "prev_savepoint_len",
        "prev_on_commit_len",
        "sqlite_changes_start",
        "fallback_atomic",
    )

    def __init__(
        self,
        pool: "_DjangoTxPool",
        alias: str,
        conn: Any,
        *,
        level: int,
        parent: Optional["_LazyAtomicLease"] = None,
        token: Optional[_PooledAtomicToken] = None,
        outer: Optional[_PooledOuterTx] = None,
        sid: Optional[str] = None,
        shares_parent_sid: bool = False,
        materialized: bool = False,
        prev_autocommit: bool = True,
        prev_atomic_len: int = 0,
        prev_savepoint_len: int = 0,
        prev_on_commit_len: int = 0,
        fallback_atomic: Any = None,
    ) -> None:
        self.pool = pool
        self.alias = alias
        self.conn = conn
        self.level = level
        self.parent = parent
        self.token = token if token is not None else _PooledAtomicToken(alias)
        self.outer = outer
        self.sid = sid
        self.reusable_child_sid: Optional[str] = None
        self.shares_parent_sid = shares_parent_sid
        self.materialized = materialized
        self.dirty = False
        self.materializing = False
        self.prev_autocommit = prev_autocommit
        self.prev_atomic_len = prev_atomic_len
        self.prev_savepoint_len = prev_savepoint_len
        self.prev_on_commit_len = prev_on_commit_len
        self.sqlite_changes_start: Optional[int] = _sqlite_total_changes(conn) if materialized else None
        self.fallback_atomic = fallback_atomic

    def materialize(self) -> None:
        """Open the deferred transaction / savepoint on the DB right before the first real DB access."""
        if self.materialized or self.materializing:
            return
        if self.level == 2 and self.parent is not None:
            self._materialize_level2()
        else:
            self._materialize_level1()

    def _materialize_level1(self) -> None:
        conn = self.conn
        pool = self.pool
        if conn.closed_in_transaction:
            # Mirror Django: let orig_ensure_connection raise ProgrammingError.
            return
        self.materializing = True
        saved_debug = conn.force_debug_cursor
        saved_wrappers = conn.execute_wrappers
        prev_qlen = len(conn.queries_log)
        saved_in_atomic = conn.in_atomic_block
        saved_commit_on_exit = conn.commit_on_exit
        saved_needs_rollback = conn.needs_rollback
        saved_rollback_exc = getattr(conn, "rollback_exc", None)
        # Django's connect() empties these when it opens a closed connection; a lazy lease
        # may already hold atomic() blocks, savepoints and on_commit callbacks.
        saved_atomic_blocks = list(conn.atomic_blocks)
        saved_savepoint_ids = list(conn.savepoint_ids)
        saved_run_on_commit = list(conn.run_on_commit)
        try:
            conn.force_debug_cursor = False
            conn.execute_wrappers = []
            # Avoid SQLite file-lock conflicts if another idle pooled alias (e.g. a mirror)
            # points to the same SQLite database file.
            if conn.vendor == "sqlite":
                pool._drain_conflicting_idle_sqlite(conn)
            conn.in_atomic_block = False
            conn.autocommit = self.prev_autocommit
            _ORIG_ENSURE_CONNECTION(conn)
            _restore_tx_lists(conn, saved_atomic_blocks, saved_savepoint_ids, saved_run_on_commit)
            conn.set_autocommit(False, force_begin_transaction_with_broken_autocommit=True)
            # SQLite's `_savepoint_allowed()` requires `conn.in_atomic_block == True`.
            conn.in_atomic_block = saved_in_atomic
            conn.commit_on_exit = saved_commit_on_exit
            conn.needs_rollback = saved_needs_rollback
            if hasattr(conn, "rollback_exc"):
                conn.rollback_exc = saved_rollback_exc
            pool_sid = _ORIG_SAVEPOINT(conn)

            if pool_sid is not None:
                key = pool._key(conn)
                outer = _PooledOuterTx(key, self.alias, conn, self.token, pool_sid)
                pool._outer[key] = outer
                _STATS["outer_created"] += 1
                conn.savepoint_ids.insert(self.prev_savepoint_len, pool_sid)
                for idx in range(self.prev_on_commit_len, len(conn.run_on_commit)):
                    conn.run_on_commit[idx][0].add(pool_sid)
                self.outer = outer
                self.sid = pool_sid
            else:
                self.outer = None
                self.sid = None

            self.materialized = True
            self.dirty = True
            self.sqlite_changes_start = _sqlite_total_changes(conn)
        except BaseException:
            conn.in_atomic_block = saved_in_atomic
            conn.commit_on_exit = saved_commit_on_exit
            conn.needs_rollback = saved_needs_rollback
            if hasattr(conn, "rollback_exc"):
                conn.rollback_exc = saved_rollback_exc
            _restore_tx_lists(conn, saved_atomic_blocks, saved_savepoint_ids, saved_run_on_commit)
            if not self.materialized:
                conn.autocommit = False
            raise
        finally:
            while len(conn.queries_log) > prev_qlen:
                conn.queries_log.pop()
            conn.force_debug_cursor = saved_debug
            conn.execute_wrappers = saved_wrappers
            self.materializing = False

    def _materialize_level2(self) -> None:
        conn = self.conn
        parent = self.parent
        assert parent is not None
        if conn.closed_in_transaction:
            return
        self.materializing = True
        try:
            if self.shares_parent_sid:
                if not parent.materialized:
                    # Materialize the class-level outer tx + pool_sid on `parent`, then keep
                    # `parent.dirty = False` since `setUpTestData()` didn't modify this alias.
                    conn._kyto_tx_lease = parent
                    try:
                        parent.materialize()
                    finally:
                        conn._kyto_tx_lease = self
                    parent.dirty = False
                    if parent.sid is not None:
                        self.prev_savepoint_len += 1
                self.outer = parent.outer
                self.sid = parent.sid
                self.materialized = True
                self.dirty = True
                self.sqlite_changes_start = _sqlite_total_changes(conn)
                return

            # `parent` has `setUpTestData()` mutations on top of `pool_sid`: create ONE reusable
            # class-test savepoint after `setUpTestData()` for this and subsequent test methods.
            saved_debug = conn.force_debug_cursor
            saved_wrappers = conn.execute_wrappers
            prev_qlen = len(conn.queries_log)
            try:
                conn.force_debug_cursor = False
                conn.execute_wrappers = []
                child_sid = _ORIG_SAVEPOINT(conn)
            finally:
                while len(conn.queries_log) > prev_qlen:
                    conn.queries_log.pop()
                conn.force_debug_cursor = saved_debug
                conn.execute_wrappers = saved_wrappers

            parent.reusable_child_sid = child_sid
            if child_sid is not None:
                insert_at = min(self.prev_savepoint_len, len(conn.savepoint_ids))
                conn.savepoint_ids.insert(insert_at, child_sid)
                for idx in range(self.prev_on_commit_len, len(conn.run_on_commit)):
                    conn.run_on_commit[idx][0].add(child_sid)
            self.outer = parent.outer
            self.sid = child_sid
            self.materialized = True
            self.dirty = True
            self.sqlite_changes_start = _sqlite_total_changes(conn)
        finally:
            self.materializing = False


class _CachedPytestTestCaseEntry:
    """Cached `PytestDjangoTestCase` subclass + reusable instance + database-guard metadata."""

    __slots__ = (
        "cls",
        "instance",
        "transactional",
        "allowed_aliases",
        "disallowed_aliases",
        "all_db_names",
        "non_mirror_names",
        "supports_transactions",
    )

    def __init__(
        self,
        cls: type,
        instance: Any,
        *,
        transactional: bool,
        allowed_aliases: frozenset,
        disallowed_aliases: Tuple[str, ...],
        all_db_names: Tuple[str, ...],
        non_mirror_names: Tuple[str, ...],
        supports_transactions: bool,
    ) -> None:
        self.cls = cls
        self.instance = instance
        self.transactional = transactional
        self.allowed_aliases = allowed_aliases
        self.disallowed_aliases = disallowed_aliases
        self.all_db_names = all_db_names
        self.non_mirror_names = non_mirror_names
        self.supports_transactions = supports_transactions

    @contextlib.contextmanager
    def guard_disallowed_databases(self):
        """Enforce Django's `DatabaseOperationForbidden` on disallowed aliases without `mock.patch`."""
        if not self.disallowed_aliases:
            yield
            return
        from django.db import connections
        from django.db.backends.base.base import NO_DB_ALIAS, BaseDatabaseWrapper
        from django.test.testcases import _DatabaseFailure

        cls = self.cls
        allowed = self.allowed_aliases
        wrapped: List[Tuple[Any, str, Any]] = []
        for alias in self.disallowed_aliases:
            conn = connections[alias]
            disallowed_methods = getattr(
                conn.features,
                "disallowed_simple_test_case_connection_methods",
                getattr(cls, "_disallowed_connection_methods", ()),
            )
            for name, operation in disallowed_methods:
                message = cls._disallowed_database_msg % {
                    "test": f"{cls.__module__}.{cls.__qualname__}",
                    "alias": alias,
                    "operation": operation,
                }
                orig_method = getattr(conn, name)
                setattr(conn, name, _DatabaseFailure(orig_method, message))
                wrapped.append((conn, name, orig_method))

        prev_ensure = BaseDatabaseWrapper.ensure_connection

        def _guarded_ensure(conn_self: Any, *args: Any, **kwargs: Any) -> Any:
            if (
                conn_self.connection is None
                and conn_self.alias not in allowed
                and conn_self.alias != NO_DB_ALIAS
                and conn_self.alias in connections
            ):
                message = cls._disallowed_database_msg % {
                    "test": f"{cls.__module__}.{cls.__qualname__}",
                    "alias": conn_self.alias,
                    "operation": "threaded connections",
                }
                return _DatabaseFailure(conn_self.ensure_connection, message)()
            return prev_ensure(conn_self, *args, **kwargs)

        BaseDatabaseWrapper.ensure_connection = _guarded_ensure  # type: ignore[method-assign]
        try:
            yield
        finally:
            BaseDatabaseWrapper.ensure_connection = prev_ensure  # type: ignore[method-assign]
            for conn, name, orig_method in wrapped:
                setattr(conn, name, orig_method)


def _normalize_databases_key(databases: Any) -> Any:
    if databases is None:
        return None
    if databases == "__all__":
        return "__all__"
    if isinstance(databases, str):
        return (databases,)
    return frozenset(databases)


def _normalize_available_apps_key(available_apps: Any) -> Any:
    if available_apps is None:
        return None
    return tuple(available_apps)


def _lease_was_dirty(lease: _LazyAtomicLease) -> bool:
    if lease.dirty:
        return True
    conn = lease.conn
    if conn.needs_rollback or conn.closed_in_transaction:
        return True
    if lease.materialized and lease.sqlite_changes_start is not None:
        cur = _sqlite_total_changes(conn)
        if cur is not None and cur != lease.sqlite_changes_start:
            return True
    return False


def _should_check_constraints(conn: Any, test_case: Any) -> bool:
    if not conn.features.can_defer_constraint_checks or conn.needs_rollback:
        return False
    if test_case is not None and _ORIG_SHOULD_CHECK_CONSTRAINTS is not None:
        custom = getattr(type(test_case), "_should_check_constraints", None)
        if custom is not None and custom is not _ORIG_SHOULD_CHECK_CONSTRAINTS:
            return bool(test_case._should_check_constraints(conn))
    return True


def _run_hidden_sql(conn: Any, sql: str) -> None:
    """Execute internal rollback/constraint SQL without polluting `queries_log` or `execute_wrappers`."""
    saved_debug = conn.force_debug_cursor
    saved_wrappers = conn.execute_wrappers
    prev_qlen = len(conn.queries_log)
    conn.force_debug_cursor = False
    conn.execute_wrappers = []
    try:
        with conn.cursor() as cursor:
            cursor.execute(sql)
    finally:
        while len(conn.queries_log) > prev_qlen:
            conn.queries_log.pop()
        conn.force_debug_cursor = saved_debug
        conn.execute_wrappers = saved_wrappers


class _DjangoTxPool:
    """Worker-wide manager for cached `PytestDjangoTestCase` classes, lazy atomics, and savepoint pooling."""

    def __init__(self) -> None:
        self._outer: Dict[Tuple[int, str], _PooledOuterTx] = {}
        self._cls_cache: Dict[Tuple[Any, ...], _CachedPytestTestCaseEntry] = {}

    @staticmethod
    def _key(conn: Any) -> Tuple[int, str]:
        return (threading.get_ident(), conn.alias)

    def clear_class_cache(self) -> None:
        self._cls_cache.clear()

    def is_pooled_conn(self, conn: Any) -> bool:
        outer = self._outer.get(self._key(conn))
        return outer is not None and outer.conn is conn

    def _has_idle_outer(self, conn: Any) -> bool:
        if not self._outer:
            return False
        outer = self._outer.get(self._key(conn))
        return outer is not None and not outer.in_use and outer.conn is conn

    def get_cached_pytest_test_case(
        self,
        *,
        transactional: bool,
        reset_sequences: bool,
        serialized_rollback: bool,
        databases: Any,
        available_apps: Any,
    ) -> _CachedPytestTestCaseEntry:
        from django.db import connections
        from django.test import TestCase, TransactionTestCase

        conn_aliases = tuple(connections)
        norm_dbs = _normalize_databases_key(databases)
        norm_apps = _normalize_available_apps_key(available_apps)
        cache_key = (
            bool(transactional),
            bool(reset_sequences),
            bool(serialized_rollback),
            norm_dbs,
            norm_apps,
            conn_aliases,
        )
        cached = self._cls_cache.get(cache_key)
        if cached is not None:
            _STATS["cached_cls_hits"] += 1
            return cached

        _STATS["cached_cls_misses"] += 1
        base_cls = TransactionTestCase if transactional else TestCase
        _reset_sequences = reset_sequences
        _serialized_rollback = serialized_rollback
        _databases = databases
        _available_apps = available_apps

        class PytestDjangoTestCase(base_cls):  # type: ignore[misc,valid-type]
            reset_sequences = _reset_sequences
            serialized_rollback = _serialized_rollback
            if _databases is not None:
                databases = _databases
            if _available_apps is not None:
                available_apps = _available_apps

            if not transactional:

                @classmethod
                def setUpClass(cls) -> None:
                    super(TestCase, cls).setUpClass()

                @classmethod
                def tearDownClass(cls) -> None:
                    super(TestCase, cls).tearDownClass()

        # Validate aliases against `settings.DATABASES` identically to `SimpleTestCase.setUpClass`.
        # Raises `ImproperlyConfigured` on invalid aliases and is never cached on failure.
        validated = PytestDjangoTestCase._validate_databases()
        PytestDjangoTestCase.databases = validated
        disallowed = tuple(alias for alias in conn_aliases if alias not in validated)
        all_db_names = tuple(PytestDjangoTestCase._databases_names(include_mirrors=True))
        non_mirror_names = tuple(PytestDjangoTestCase._databases_names(include_mirrors=False))
        supports_tx = all(connections[alias].features.supports_transactions for alias in all_db_names)
        instance = PytestDjangoTestCase(methodName="__init__")

        entry = _CachedPytestTestCaseEntry(
            PytestDjangoTestCase,
            instance,
            transactional=bool(transactional),
            allowed_aliases=validated,
            disallowed_aliases=disallowed,
            all_db_names=all_db_names,
            non_mirror_names=non_mirror_names,
            supports_transactions=supports_tx,
        )
        self._cls_cache[cache_key] = entry
        return entry

    # ---- Entering / rolling back lazy & pooled atomics ----

    def enter_atomics(self, aliases: Sequence[str]) -> Dict[str, Any]:
        from django.db import connections, transaction

        atomics: Dict[str, Any] = {}
        for alias in aliases:
            conn = connections[alias]
            features = conn.features
            if not (features.supports_transactions and features.uses_savepoints):
                # Non-savepoint backend fallback: use Django's exact standard Atomic.
                atomic = transaction.atomic(using=alias)
                atomic._from_testcase = True
                atomic.__enter__()
                atomics[alias] = atomic
                continue

            existing = conn.__dict__.get("_kyto_tx_lease")
            if existing is not None:
                atomics[alias] = self._enter_level2(conn, alias, existing)
            else:
                atomics[alias] = self._enter_level1(conn, alias)
        return atomics

    def _enter_level1(self, conn: Any, alias: str) -> _LazyAtomicLease:
        key = self._key(conn)
        outer = self._outer.get(key)
        if outer is not None:
            if (
                outer.conn is not conn
                or outer.in_use
                or conn.closed_in_transaction
                or conn.connection is None
                or (conn.vendor == "postgresql" and _pg_tx_status(conn) != _PG_TX_INTRANS)
            ):
                self._evict_outer(outer, close_conn=False)
                outer = None

        prev_atomic_len = len(conn.atomic_blocks)
        prev_savepoint_len = len(conn.savepoint_ids)
        prev_on_commit_len = len(conn.run_on_commit)

        if outer is not None:
            # Fast path: re-attach idle pooled outer transaction in pure Python (0 SQL!).
            outer.in_use = True
            conn.in_atomic_block = True
            conn.commit_on_exit = True
            conn.needs_rollback = False
            if hasattr(conn, "rollback_exc"):
                conn.rollback_exc = None
            conn.atomic_blocks.append(outer.token)
            conn.savepoint_ids.append(outer.pool_sid)
            lease = _LazyAtomicLease(
                self,
                alias,
                conn,
                level=1,
                token=outer.token,
                outer=outer,
                sid=outer.pool_sid,
                materialized=True,
                prev_autocommit=bool(conn.settings_dict.get("AUTOCOMMIT", True)),
                prev_atomic_len=prev_atomic_len,
                prev_savepoint_len=prev_savepoint_len,
                prev_on_commit_len=prev_on_commit_len,
            )
            conn._kyto_tx_lease = lease
            return lease

        # Cold path: lazy lease (0 SQL, 0 socket connects until first DB access on this alias).
        token = _PooledAtomicToken(alias)
        prev_autocommit = conn.autocommit
        conn.in_atomic_block = True
        conn.commit_on_exit = True
        conn.needs_rollback = False
        if hasattr(conn, "rollback_exc"):
            conn.rollback_exc = None
        conn.autocommit = False
        conn.atomic_blocks.append(token)
        lease = _LazyAtomicLease(
            self,
            alias,
            conn,
            level=1,
            token=token,
            outer=None,
            sid=None,
            materialized=False,
            prev_autocommit=prev_autocommit,
            prev_atomic_len=prev_atomic_len,
            prev_savepoint_len=prev_savepoint_len,
            prev_on_commit_len=prev_on_commit_len,
        )
        conn._kyto_tx_lease = lease
        return lease

    def _enter_level2(self, conn: Any, alias: str, parent: _LazyAtomicLease) -> _LazyAtomicLease:
        # Refresh parent's dirty state (catches SQLite raw changes in `setUpTestData`).
        if _lease_was_dirty(parent):
            parent.dirty = True

        prev_atomic_len = len(conn.atomic_blocks)
        prev_savepoint_len = len(conn.savepoint_ids)
        prev_on_commit_len = len(conn.run_on_commit)
        token = _PooledAtomicToken(alias)
        conn.atomic_blocks.append(token)

        if not parent.dirty:
            # `setUpTestData()` did not touch this alias -> share `parent.sid` directly (no 2nd savepoint!).
            lease = _LazyAtomicLease(
                self,
                alias,
                conn,
                level=2,
                parent=parent,
                token=token,
                outer=parent.outer,
                sid=parent.sid,
                shares_parent_sid=True,
                materialized=parent.materialized,
                prev_autocommit=parent.prev_autocommit,
                prev_atomic_len=prev_atomic_len,
                prev_savepoint_len=prev_savepoint_len,
                prev_on_commit_len=prev_on_commit_len,
            )
            conn._kyto_tx_lease = lease
            return lease

        # `setUpTestData()` wrote to this alias: reuse `parent.reusable_child_sid` if already created,
        # otherwise defer creating it until this test method actually accesses `alias`.
        child_sid = parent.reusable_child_sid
        if child_sid is not None and not conn.closed_in_transaction and conn.connection is not None:
            conn.savepoint_ids.append(child_sid)
            lease = _LazyAtomicLease(
                self,
                alias,
                conn,
                level=2,
                parent=parent,
                token=token,
                outer=parent.outer,
                sid=child_sid,
                shares_parent_sid=False,
                materialized=True,
                prev_autocommit=parent.prev_autocommit,
                prev_atomic_len=prev_atomic_len,
                prev_savepoint_len=prev_savepoint_len,
                prev_on_commit_len=prev_on_commit_len,
            )
            conn._kyto_tx_lease = lease
            return lease

        lease = _LazyAtomicLease(
            self,
            alias,
            conn,
            level=2,
            parent=parent,
            token=token,
            outer=parent.outer,
            sid=None,
            shares_parent_sid=False,
            materialized=False,
            prev_autocommit=parent.prev_autocommit,
            prev_atomic_len=prev_atomic_len,
            prev_savepoint_len=prev_savepoint_len,
            prev_on_commit_len=prev_on_commit_len,
        )
        conn._kyto_tx_lease = lease
        return lease

    def rollback_atomics(
        self,
        aliases: Sequence[str],
        atomics: Dict[str, Any],
        *,
        check_constraints: bool,
        test_case: Any = None,
    ) -> None:
        from django.db import connections, transaction

        first_exc: Optional[BaseException] = None
        for alias in reversed(aliases):
            entry = atomics.get(alias)
            if entry is None:
                continue
            if not isinstance(entry, _LazyAtomicLease):
                # Standard Django Atomic fallback (non-savepoint backend).
                conn = connections[alias]
                try:
                    if check_constraints and _should_check_constraints(conn, test_case) and conn.is_usable():
                        try:
                            conn.check_constraints()
                        except BaseException as exc:  # noqa: BLE001
                            if first_exc is None:
                                first_exc = exc
                finally:
                    transaction.set_rollback(True, using=alias)
                    entry.__exit__(None, None, None)
                continue

            exc = self._exit_lease(entry, check_constraints=check_constraints, test_case=test_case)
            if exc is not None and first_exc is None:
                first_exc = exc

        if first_exc is not None:
            raise first_exc

    def _exit_lease(
        self,
        lease: _LazyAtomicLease,
        *,
        check_constraints: bool,
        test_case: Any,
    ) -> Optional[BaseException]:
        conn = lease.conn
        was_dirty = _lease_was_dirty(lease)
        captured_exc: Optional[BaseException] = None

        # Fast path 1: never materialized and connection wasn't closed (0 SQL, never connected!).
        if not lease.materialized and not conn.closed_in_transaction:
            _STATS["lazy_skipped"] += 1
            self._detach_unmaterialized(lease)
            return None

        # Fast path 2: already materialized (e.g. pooled outer tx or reusable child savepoint),
        # but ZERO queries/changes happened during this lease -> 0 SQL on teardown!
        if not was_dirty:
            _STATS["clean_skipped"] += 1
            self._detach_clean_materialized(lease)
            return None

        # Dirty materialized lease: check constraints (if requested) and roll back to savepoint.
        sid = lease.sid
        outer = lease.outer
        broken = (
            conn.closed_in_transaction
            or conn.connection is None
            or sid is None
            or outer is None
        )

        if not broken:
            captured_exc, ok = self._rollback_to_savepoint(
                lease,
                sid,  # type: ignore[arg-type]
                check_constraints=check_constraints,
                test_case=test_case,
            )
            if not ok:
                broken = True

        if broken:
            self._handle_broken_lease(lease)
            return captured_exc

        assert outer is not None
        outer.dirty_rollbacks += 1
        _reset_django_tenants_search_path(conn)

        if lease.level == 2 and lease.parent is not None:
            self._finish_level2_exit(lease)
        else:
            self._finish_level1_exit(lease, outer)

        return captured_exc

    def _rollback_to_savepoint(
        self,
        lease: _LazyAtomicLease,
        sid: str,
        *,
        check_constraints: bool,
        test_case: Any,
    ) -> Tuple[Optional[BaseException], bool]:
        """Run optional deferred constraint check + `ROLLBACK TO SAVEPOINT <sid>`.

        Returns `(constraint_exc_or_none, savepoint_still_healthy)`.
        """
        from django.db import Error

        conn = lease.conn
        rollback_sql = conn.ops.savepoint_rollback_sql(sid)
        should_check = check_constraints and _should_check_constraints(conn, test_case)
        captured_exc: Optional[BaseException] = None

        lease.materializing = True
        try:
            if conn.vendor == "postgresql":
                tx_status = _pg_tx_status(conn)
                if tx_status in (_PG_TX_UNKNOWN, _PG_TX_IDLE, None):
                    return None, False
                if should_check and tx_status == _PG_TX_INTRANS:
                    # Single network roundtrip: check deferred constraints AND roll back to savepoint.
                    # ROLLBACK TO SAVEPOINT reverts `SET CONSTRAINTS ALL IMMEDIATE` back to DEFERRED.
                    try:
                        _run_hidden_sql(conn, f"SET CONSTRAINTS ALL IMMEDIATE; {rollback_sql}")
                        _STATS["pipelined_pg_rollbacks"] += 1
                        return None, True
                    except BaseException as exc:  # noqa: BLE001
                        captured_exc = exc
                        # Constraint violation aborted the subtransaction; recover cleanly to `sid`.
                        try:
                            _run_hidden_sql(conn, rollback_sql)
                            return captured_exc, True
                        except Error:
                            return captured_exc, False
                # Either no constraint check requested, or tx is in INERROR (aborted subxact).
                try:
                    _run_hidden_sql(conn, rollback_sql)
                    return None, True
                except Error:
                    return None, False

            # SQLite and other backends.
            if should_check:
                try:
                    if conn.is_usable():
                        conn.check_constraints()
                except BaseException as exc:  # noqa: BLE001
                    captured_exc = exc
            try:
                _run_hidden_sql(conn, rollback_sql)
                return captured_exc, True
            except Error:
                return captured_exc, False
        finally:
            lease.materializing = False

    def _detach_unmaterialized(self, lease: _LazyAtomicLease) -> None:
        conn = lease.conn
        del conn.run_on_commit[lease.prev_on_commit_len :]
        del conn.atomic_blocks[lease.prev_atomic_len :]
        del conn.savepoint_ids[lease.prev_savepoint_len :]
        if lease.level == 2 and lease.parent is not None:
            if conn.closed_in_transaction:
                # Propagate broken state to parent so `tearDownClass` evicts cleanly.
                lease.parent.dirty = True
            conn._kyto_tx_lease = lease.parent
            return
        conn.in_atomic_block = False
        conn.needs_rollback = False
        if hasattr(conn, "rollback_exc"):
            conn.rollback_exc = None
        if conn.closed_in_transaction:
            conn.closed_in_transaction = False
            conn.connection = None
        conn.autocommit = lease.prev_autocommit
        conn._kyto_tx_lease = None

    def _detach_clean_materialized(self, lease: _LazyAtomicLease) -> None:
        conn = lease.conn
        del conn.run_on_commit[lease.prev_on_commit_len :]
        del conn.atomic_blocks[lease.prev_atomic_len :]
        if lease.level == 2 and lease.parent is not None:
            del conn.savepoint_ids[lease.prev_savepoint_len :]
            conn._kyto_tx_lease = lease.parent
            return
        outer = lease.outer
        conn.atomic_blocks.clear()
        conn.savepoint_ids.clear()
        conn.in_atomic_block = False
        conn.needs_rollback = False
        if hasattr(conn, "rollback_exc"):
            conn.rollback_exc = None
        conn.run_on_commit = []
        conn._kyto_tx_lease = None
        if outer is not None:
            if outer.close_on_exit or outer.dirty_rollbacks >= MAX_POOL_ROLLBACKS:
                outer.in_use = False
                self._drain_outer(outer, close_conn=outer.close_on_exit)
                _STATS["pool_recycled"] += 1
            else:
                outer.in_use = False

    def _finish_level2_exit(self, lease: _LazyAtomicLease) -> None:
        conn = lease.conn
        parent = lease.parent
        assert parent is not None
        del conn.run_on_commit[lease.prev_on_commit_len :]
        del conn.atomic_blocks[lease.prev_atomic_len :]
        if parent.sid is not None:
            conn.savepoint_ids[:] = [parent.sid]
        else:
            conn.savepoint_ids.clear()
        conn.needs_rollback = False
        if hasattr(conn, "rollback_exc"):
            conn.rollback_exc = None
        if lease.shares_parent_sid and not parent.dirty:
            # SQLite `total_changes` is monotonic across rollbacks; refresh parent's baseline.
            parent.sqlite_changes_start = _sqlite_total_changes(conn)
        conn._kyto_tx_lease = parent
        _STATS["savepoint_reused"] += 1

    def _finish_level1_exit(self, lease: _LazyAtomicLease, outer: _PooledOuterTx) -> None:
        conn = lease.conn
        conn.atomic_blocks.clear()
        conn.savepoint_ids.clear()
        conn.in_atomic_block = False
        conn.needs_rollback = False
        if hasattr(conn, "rollback_exc"):
            conn.rollback_exc = None
        conn.run_on_commit = []
        conn._kyto_tx_lease = None
        outer.in_use = False
        if outer.close_on_exit or outer.dirty_rollbacks >= MAX_POOL_ROLLBACKS:
            self._drain_outer(outer, close_conn=outer.close_on_exit)
            _STATS["pool_recycled"] += 1
        else:
            _STATS["savepoint_reused"] += 1

    def _handle_broken_lease(self, lease: _LazyAtomicLease) -> None:
        conn = lease.conn
        outer = lease.outer
        if outer is not None:
            self._evict_outer(outer, close_conn=not conn.closed_in_transaction)
        else:
            # Non-pooled materialized fallback (savepoints returned None): roll back outer tx.
            conn.atomic_blocks.clear()
            conn.savepoint_ids.clear()
            conn.in_atomic_block = False
            conn.needs_rollback = False
            if hasattr(conn, "rollback_exc"):
                conn.rollback_exc = None
            conn.run_on_commit = []
            if conn.closed_in_transaction:
                conn.closed_in_transaction = False
                conn.connection = None
            else:
                try:
                    conn.rollback()
                except Exception:  # noqa: BLE001
                    try:
                        conn.close()
                    except Exception:  # noqa: BLE001
                        conn.connection = None
                else:
                    try:
                        conn.set_autocommit(True)
                    except Exception:  # noqa: BLE001
                        conn.autocommit = True

        if lease.level == 2 and lease.parent is not None:
            parent = lease.parent
            parent.reusable_child_sid = None
            parent.outer = None
            parent.sid = None
            parent.materialized = False
            parent.dirty = False
            # Keep parent logically active in Python so `tearDownClass` cleans up smoothly.
            conn.in_atomic_block = True
            conn.commit_on_exit = True
            conn.needs_rollback = False
            conn.autocommit = False
            conn.atomic_blocks[:] = [parent.token]
            conn.savepoint_ids.clear()
            conn._kyto_tx_lease = parent
        else:
            conn._kyto_tx_lease = None

    # ---- Draining / recycling pooled outer transactions ----

    def _drain_outer(self, outer: _PooledOuterTx, *, close_conn: bool = False) -> None:
        self._outer.pop(outer.key, None)
        conn = outer.conn
        saved_lease = conn.__dict__.get("_kyto_tx_lease")
        conn._kyto_tx_lease = None
        try:
            conn.atomic_blocks.clear()
            conn.savepoint_ids.clear()
            conn.in_atomic_block = False
            conn.needs_rollback = False
            if hasattr(conn, "rollback_exc"):
                conn.rollback_exc = None
            conn.run_on_commit = []
            if conn.closed_in_transaction:
                conn.closed_in_transaction = False
                conn.connection = None
                conn.autocommit = bool(conn.settings_dict.get("AUTOCOMMIT", True))
            elif conn.connection is not None:
                saved_debug = conn.force_debug_cursor
                saved_wrappers = conn.execute_wrappers
                prev_qlen = len(conn.queries_log)
                conn.force_debug_cursor = False
                conn.execute_wrappers = []
                try:
                    default_ac = bool(conn.settings_dict.get("AUTOCOMMIT", True))
                    conn.rollback()
                    # Set driver autocommit directly without calling `ensure_connection()` so
                    # draining succeeds even when `DjangoDbBlocker` is currently active.
                    conn._set_autocommit(default_ac)
                    conn.autocommit = default_ac
                except Exception:  # noqa: BLE001
                    try:
                        _ORIG_CLOSE(conn)
                    except Exception:  # noqa: BLE001
                        conn.connection = None
                    conn.autocommit = bool(conn.settings_dict.get("AUTOCOMMIT", True))
                finally:
                    while len(conn.queries_log) > prev_qlen:
                        conn.queries_log.pop()
                    conn.force_debug_cursor = saved_debug
                    conn.execute_wrappers = saved_wrappers
                if close_conn and conn.connection is not None:
                    try:
                        conn.close()
                    except Exception:  # noqa: BLE001
                        conn.connection = None
            _reset_django_tenants_search_path(conn)
            _STATS["pool_drained"] += 1
        finally:
            if saved_lease is not None and conn.__dict__.get("_kyto_tx_lease") is None:
                # Only happens if draining unexpectedly during an active lease; leave detached.
                pass

    def _evict_outer(self, outer: _PooledOuterTx, *, close_conn: bool = False) -> None:
        outer.in_use = False
        self._drain_outer(outer, close_conn=close_conn)

    def drain_connection(self, conn: Any, *, close_conn: bool = False) -> None:
        outer = self._outer.get(self._key(conn))
        if outer is not None and not outer.in_use and outer.conn is conn:
            self._drain_outer(outer, close_conn=close_conn)

    def _drain_conflicting_idle_sqlite(self, target_conn: Any) -> None:
        if not self._outer:
            return
        target_name = str(target_conn.settings_dict.get("NAME") or "")
        for outer in list(self._outer.values()):
            if outer.in_use or outer.conn is target_conn:
                continue
            if outer.conn.vendor == "sqlite":
                other_name = str(outer.conn.settings_dict.get("NAME") or "")
                if other_name == target_name:
                    self._drain_outer(outer, close_conn=False)

    def drain_idle(self, *, close_conn: bool = False) -> None:
        """Drain all idle pooled outer transactions (leaving any currently-active lease untouched)."""
        if not self._outer:
            return
        for outer in list(self._outer.values()):
            if not outer.in_use:
                self._drain_outer(outer, close_conn=close_conn)

    def drain_all(self, *, close_conn: bool = False) -> None:
        """Drain all pooled outer transactions (call before transactional tests or DB teardown)."""
        if not self._outer:
            return
        for outer in list(self._outer.values()):
            outer.in_use = False
            self._drain_outer(outer, close_conn=close_conn)

    def on_setting_changed(self, setting: str) -> None:
        if setting == "DATABASES":
            self.clear_class_cache()
        if setting in ("TIME_ZONE", "USE_TZ", "DATABASES"):
            for outer in list(self._outer.values()):
                if outer.in_use:
                    outer.close_on_exit = True
                else:
                    self._drain_outer(outer, close_conn=True)


# ---------------------------------------------------------------------------------------------
# Module singleton & Django monkeypatch install / uninstall
# ---------------------------------------------------------------------------------------------

_POOL = _DjangoTxPool()
_INSTALLED = False
_PLUGIN_REF: Any = None
_ORIGINALS: Dict[str, Any] = {}
_ORIG_ENSURE_CONNECTION: Any = None
_ORIG_GET_AUTOCOMMIT: Any = None
_ORIG_SAVEPOINT: Any = None
_ORIG_CLOSE: Any = None
_ORIG_SHOULD_CHECK_CONSTRAINTS: Any = None
_WRAPPED_ENSURE_CONNECTION: Any = None


def get_tx_pool() -> _DjangoTxPool:
    return _POOL


def _setting_changed_receiver(*, setting: str, **kwargs: Any) -> None:
    if setting == "INSTALLED_APPS" and _PLUGIN_REF is not None:
        _PLUGIN_REF._refresh_sites_cache()
    _POOL.on_setting_changed(setting)


def install_django_tx_pool(plugin: Any) -> None:
    """Install lazy multi-DB atomic and savepoint pooling hooks onto Django."""
    global _INSTALLED, _PLUGIN_REF
    global _ORIG_ENSURE_CONNECTION, _ORIG_GET_AUTOCOMMIT, _ORIG_SAVEPOINT, _ORIG_CLOSE
    global _ORIG_SHOULD_CHECK_CONSTRAINTS, _WRAPPED_ENSURE_CONNECTION

    _PLUGIN_REF = plugin
    if _INSTALLED:
        return

    from django.db import connections
    from django.db.backends.base.base import BaseDatabaseWrapper
    from django.test import TestCase
    from django.test.signals import setting_changed

    # If DjangoDbBlocker already captured `_real_ensure_connection`, wrap THAT real method
    # rather than wrapping `_blocking_wrapper`.
    blocker = getattr(plugin, "blocker", None)
    if blocker is not None and getattr(blocker, "_real_ensure_connection", None) is not None:
        orig_ensure = blocker._real_ensure_connection
    else:
        orig_ensure = BaseDatabaseWrapper.ensure_connection

    orig_get_autocommit = BaseDatabaseWrapper.get_autocommit
    orig_savepoint = BaseDatabaseWrapper.savepoint
    orig_close = BaseDatabaseWrapper.close
    orig_enter_atomics = TestCase.__dict__["_enter_atomics"]
    orig_rollback_atomics = TestCase.__dict__["_rollback_atomics"]
    orig_tc_fixture_teardown = TestCase.__dict__["_fixture_teardown"]
    orig_tc_teardown_class = TestCase.__dict__["tearDownClass"]
    orig_should_check = TestCase.__dict__.get("_should_check_constraints")

    _ORIG_ENSURE_CONNECTION = orig_ensure
    _ORIG_GET_AUTOCOMMIT = orig_get_autocommit
    _ORIG_SAVEPOINT = orig_savepoint
    _ORIG_CLOSE = orig_close
    _ORIG_SHOULD_CHECK_CONSTRAINTS = orig_should_check

    _ORIGINALS.clear()
    _ORIGINALS.update(
        {
            "BaseDatabaseWrapper.ensure_connection": orig_ensure,
            "BaseDatabaseWrapper.get_autocommit": orig_get_autocommit,
            "BaseDatabaseWrapper.savepoint": orig_savepoint,
            "BaseDatabaseWrapper.close": orig_close,
            "TestCase._enter_atomics": orig_enter_atomics,
            "TestCase._rollback_atomics": orig_rollback_atomics,
            "TestCase._fixture_teardown": orig_tc_fixture_teardown,
            "TestCase.tearDownClass": orig_tc_teardown_class,
        }
    )

    def _kyto_ensure_connection(self: Any) -> Any:
        lease = self.__dict__.get("_kyto_tx_lease")
        if lease is not None:
            if not lease.materializing:
                if not lease.materialized:
                    lease.materialize()
                else:
                    lease.dirty = True
            return orig_ensure(self)
        if _POOL._has_idle_outer(self):
            _POOL.drain_connection(self)
        return orig_ensure(self)

    def _kyto_get_autocommit(self: Any) -> bool:
        lease = self.__dict__.get("_kyto_tx_lease")
        if lease is not None and not lease.materialized and not lease.materializing:
            return False
        return orig_get_autocommit(self)

    def _kyto_savepoint(self: Any) -> Any:
        lease = self.__dict__.get("_kyto_tx_lease")
        if lease is not None and not lease.materializing:
            if not lease.materialized:
                lease.materialize()
            else:
                lease.dirty = True
        return orig_savepoint(self)

    def _kyto_close(self: Any) -> Any:
        lease = self.__dict__.get("_kyto_tx_lease")
        if lease is not None and not lease.materializing and not lease.materialized and self.connection is None:
            self.validate_thread_sharing()
            self.run_on_commit = []
            self.closed_in_transaction = True
            self.needs_rollback = True
            return None
        if lease is None and _POOL._has_idle_outer(self):
            _POOL.drain_connection(self)
        return orig_close(self)

    @classmethod  # type: ignore[misc]
    def _kyto_enter_atomics(cls: type) -> Dict[str, Any]:
        return _POOL.enter_atomics(cls._databases_names())

    @classmethod  # type: ignore[misc]
    def _kyto_rollback_atomics(cls: type, atomics: Dict[str, Any]) -> None:
        _POOL.rollback_atomics(cls._databases_names(), atomics, check_constraints=False)

    def _kyto_tc_fixture_teardown(self: Any) -> None:
        if not self._databases_support_transactions():
            return orig_tc_fixture_teardown(self)
        _POOL.rollback_atomics(
            self._databases_names(),
            self.atomics,
            check_constraints=True,
            test_case=self,
        )

    @classmethod  # type: ignore[misc]
    def _kyto_tc_teardown_class(cls: type) -> None:
        if cls._databases_support_transactions() and cls._databases_support_savepoints():
            cls._rollback_atomics(cls.cls_atomics)
            for conn in connections.all(initialized_only=True):
                if not _POOL.is_pooled_conn(conn):
                    conn.close()
        super(TestCase, cls).tearDownClass()

    _WRAPPED_ENSURE_CONNECTION = _kyto_ensure_connection

    if blocker is not None and getattr(blocker, "_real_ensure_connection", None) is orig_ensure:
        blocker._real_ensure_connection = _kyto_ensure_connection
        if BaseDatabaseWrapper.ensure_connection is orig_ensure:
            BaseDatabaseWrapper.ensure_connection = _kyto_ensure_connection  # type: ignore[method-assign]
    else:
        BaseDatabaseWrapper.ensure_connection = _kyto_ensure_connection  # type: ignore[method-assign]

    BaseDatabaseWrapper.get_autocommit = _kyto_get_autocommit  # type: ignore[method-assign]
    BaseDatabaseWrapper.savepoint = _kyto_savepoint  # type: ignore[method-assign]
    BaseDatabaseWrapper.close = _kyto_close  # type: ignore[method-assign]

    TestCase._enter_atomics = _kyto_enter_atomics  # type: ignore[method-assign]
    TestCase._rollback_atomics = _kyto_rollback_atomics  # type: ignore[method-assign]
    TestCase._fixture_teardown = _kyto_tc_fixture_teardown  # type: ignore[method-assign]
    TestCase.tearDownClass = _kyto_tc_teardown_class  # type: ignore[method-assign]

    setting_changed.connect(_setting_changed_receiver, dispatch_uid="kyto_django_tx_pool")
    _INSTALLED = True


def uninstall_django_tx_pool() -> None:
    """Drain pooled transactions, disconnect signal receivers, and restore Django methods."""
    global _INSTALLED, _PLUGIN_REF, _WRAPPED_ENSURE_CONNECTION

    _POOL.drain_all()
    _POOL.clear_class_cache()
    plugin = _PLUGIN_REF
    _PLUGIN_REF = None

    if not _INSTALLED:
        return

    try:
        from django.db.backends.base.base import BaseDatabaseWrapper
        from django.test import TestCase
        from django.test.signals import setting_changed

        setting_changed.disconnect(dispatch_uid="kyto_django_tx_pool")

        orig_ensure = _ORIGINALS["BaseDatabaseWrapper.ensure_connection"]
        blocker = getattr(plugin, "blocker", None) if plugin is not None else None
        if blocker is not None and getattr(blocker, "_real_ensure_connection", None) is _WRAPPED_ENSURE_CONNECTION:
            blocker._real_ensure_connection = orig_ensure
        if BaseDatabaseWrapper.ensure_connection is _WRAPPED_ENSURE_CONNECTION:
            BaseDatabaseWrapper.ensure_connection = orig_ensure

        BaseDatabaseWrapper.get_autocommit = _ORIGINALS["BaseDatabaseWrapper.get_autocommit"]
        BaseDatabaseWrapper.savepoint = _ORIGINALS["BaseDatabaseWrapper.savepoint"]
        BaseDatabaseWrapper.close = _ORIGINALS["BaseDatabaseWrapper.close"]

        TestCase._enter_atomics = _ORIGINALS["TestCase._enter_atomics"]
        TestCase._rollback_atomics = _ORIGINALS["TestCase._rollback_atomics"]
        TestCase._fixture_teardown = _ORIGINALS["TestCase._fixture_teardown"]
        TestCase.tearDownClass = _ORIGINALS["TestCase.tearDownClass"]
    finally:
        _ORIGINALS.clear()
        _WRAPPED_ENSURE_CONNECTION = None
        _INSTALLED = False


def _restore_tx_lists(conn: Any, atomic_blocks: list, savepoint_ids: list, run_on_commit: list) -> None:
    """Put back the transaction bookkeeping lists Django's connect() resets."""
    conn.atomic_blocks[:] = atomic_blocks
    conn.savepoint_ids[:] = savepoint_ids
    conn.run_on_commit[:] = run_on_commit
