"""Content-addressed schema-hash template DB pool + zero-wait teardown (`--fast-db`).

- Computes a deterministic per-(project, alias) `scope_id` (8 hex chars) and effective
  `schema_hash` (12 hex chars) combining Rust's `blake3` hash of migrations/models/settings
  with runtime Django DB/app settings.
- Coordinates parallel workers through the Rust host (`django_db_acquire` / `django_db_built`):
  - Cache miss: one worker builds the golden template `kyto_tpl_<scope>_<hash>` via Django's
    `create_test_db()` into a staging DB and atomically promotes it; sibling workers wake up
    and clone `kyto_gw_<scope>_<hash>_<worker_id>` via `CREATE DATABASE ... WITH TEMPLATE ...
    STRATEGY = FILE_COPY` (PostgreSQL) or atomic file copy (SQLite).
  - Cache hit: if `kyto_gw_<scope>_<hash>_<worker_id>` exists and exited cleanly on the prior
    run (and `django_db_setup` is not overridden), reuse it directly in ~0ms.
- Zero-wait teardown: keeps the current `schema_hash` DBs warm, writes clean markers, and
  drops stale-hash databases asynchronously in a detached background process (PostgreSQL) or
  unlinks stale files directly (SQLite).
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import warnings
from typing import Any, Dict, Iterable, List, Optional, Sequence, Set, Tuple

_SAFE_KYTO_DB_RE = re.compile(r"^kyto_(?:tpl|gw|tmp)_[0-9a-f]{8}_[0-9a-z_]+$")
_WORKER_ID_SANITIZE_RE = re.compile(r"[^a-z0-9_]+")
_SQLITE_SIDECARS = ("", "-wal", "-shm", "-journal")

# Standalone script executed in a detached background process to drop stale PostgreSQL DBs
# without blocking kyto exit. Credentials travel in a 0600 temp JSON file that is unlinked
# immediately upon read (never passed on argv).
_PG_BG_DROP_SCRIPT = r"""
import json, os, re, sys

DB_RE = re.compile(r"^kyto_(?:tpl|gw|tmp)_[0-9a-f]{8}_[0-9a-z_]+$")

def _connect(params):
    try:
        import psycopg
        conn = psycopg.connect(**params)
        conn.autocommit = True
        return conn
    except ImportError:
        import psycopg2
        conn = psycopg2.connect(**params)
        conn.autocommit = True
        return conn

def main():
    if len(sys.argv) < 2:
        return
    cfg_path = sys.argv[1]
    try:
        with open(cfg_path, "r", encoding="utf-8") as fh:
            data = json.load(fh)
    except OSError:
        return
    finally:
        try:
            os.unlink(cfg_path)
        except OSError:
            pass

    stale = [d for d in (data.get("stale_dbs") or []) if isinstance(d, str) and DB_RE.match(d)]
    if not stale:
        return
    params = dict(data.get("conn_params") or {})
    fallback_db = data.get("fallback_db")

    conn = None
    try:
        try:
            conn = _connect(params)
        except Exception:
            if fallback_db and params.get("dbname") != fallback_db:
                params["dbname"] = fallback_db
                conn = _connect(params)
            else:
                return
        with conn.cursor() as cur:
            pg_ver = 0
            try:
                cur.execute("SHOW server_version_num")
                row = cur.fetchone()
                if row:
                    pg_ver = int(row[0])
            except Exception:
                pg_ver = 0
            for db_name in stale:
                quoted = '"' + db_name.replace('"', '""') + '"'
                try:
                    if pg_ver >= 130000:
                        cur.execute(f"DROP DATABASE IF EXISTS {quoted} WITH (FORCE)")
                    else:
                        cur.execute(
                            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity "
                            "WHERE datname = %s AND pid <> pg_backend_pid()",
                            (db_name,),
                        )
                        cur.execute(f"DROP DATABASE IF EXISTS {quoted}")
                except Exception:
                    try:
                        cur.execute(
                            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity "
                            "WHERE datname = %s AND pid <> pg_backend_pid()",
                            (db_name,),
                        )
                        cur.execute(f"DROP DATABASE IF EXISTS {quoted}")
                    except Exception:
                        pass
    finally:
        if conn is not None:
            try:
                conn.close()
            except Exception:
                pass

if __name__ == "__main__":
    main()
"""


class _FastDbEntry:
    """One alias managed by `--fast-db` during the current worker session."""

    __slots__ = (
        "alias",
        "conn",
        "old_name",
        "vendor",
        "scope_id",
        "schema_hash",
        "worker_db_name",
        "clean_marker_path",
        "cache_dir",
        "prune_stale",
    )

    def __init__(
        self,
        *,
        alias: str,
        conn: Any,
        old_name: Any,
        vendor: str,
        scope_id: str,
        schema_hash: str,
        worker_db_name: str,
        clean_marker_path: str,
        cache_dir: str,
        prune_stale: bool,
    ) -> None:
        self.alias = alias
        self.conn = conn
        self.old_name = old_name
        self.vendor = vendor
        self.scope_id = scope_id
        self.schema_hash = schema_hash
        self.worker_db_name = worker_db_name
        self.clean_marker_path = clean_marker_path
        self.cache_dir = cache_dir
        self.prune_stale = prune_stale


def _sanitize_worker_id(worker_id: str) -> str:
    cleaned = _WORKER_ID_SANITIZE_RE.sub("_", (worker_id or "master").lower()).strip("_")
    return (cleaned or "master")[:12]


def _cache_dir(rootdir: str) -> str:
    return os.path.join(rootdir, ".kyto_cache", "django_db")


def _compute_scope_id(rootdir: str, alias: str, conn: Any, base_name: str) -> str:
    canon_root = os.path.realpath(rootdir)
    sd = conn.settings_dict
    host = str(sd.get("HOST") or "")
    port = str(sd.get("PORT") or "")
    payload = f"{canon_root}\0{alias}\0{conn.vendor}\0{base_name}\0{host}\0{port}".encode("utf-8")
    return hashlib.blake2b(payload, digest_size=16).hexdigest()[:8]


def _compute_effective_schema_hash(
    alias: str,
    conn: Any,
    rust_schema_hash: str,
    nomigrations: bool,
) -> str:
    import django
    from django.conf import settings as dj_settings

    sd = conn.settings_dict
    test_cfg = sd.get("TEST") or {}
    mig_modules = getattr(dj_settings, "MIGRATION_MODULES", None)
    if isinstance(mig_modules, dict):
        mig_sig: Any = sorted((str(k), None if v is None else str(v)) for k, v in mig_modules.items())
    elif mig_modules is not None:
        mig_sig = f"custom:{type(mig_modules).__name__}"
    else:
        mig_sig = None

    parts = {
        "v": 1,
        "rust": rust_schema_hash or "",
        "django": django.get_version(),
        "alias": alias,
        "vendor": conn.vendor,
        "engine": str(sd.get("ENGINE") or ""),
        "ds": os.environ.get("DJANGO_SETTINGS_MODULE", ""),
        "dc": os.environ.get("DJANGO_CONFIGURATION", ""),
        "apps": [str(a) for a in getattr(dj_settings, "INSTALLED_APPS", ())],
        "routers": [str(r) for r in getattr(dj_settings, "DATABASE_ROUTERS", ())],
        "mig_modules": mig_sig,
        "nomigrations": bool(nomigrations),
        "test_migrate": bool(test_cfg.get("MIGRATE", True)),
        "test_charset": test_cfg.get("CHARSET"),
        "test_template": test_cfg.get("TEMPLATE"),
        "test_collation": test_cfg.get("COLLATION"),
        "tenant_model": str(getattr(dj_settings, "TENANT_MODEL", "")),
        "tenant_domain_model": str(getattr(dj_settings, "TENANT_DOMAIN_MODEL", "")),
        "public_schema": str(getattr(dj_settings, "PUBLIC_SCHEMA_NAME", "")),
        "shared_apps": [str(a) for a in getattr(dj_settings, "SHARED_APPS", ())],
        "tenant_apps": [str(a) for a in getattr(dj_settings, "TENANT_APPS", ())],
        "unlogged": conn.vendor == "postgresql",
    }
    blob = json.dumps(parts, sort_keys=True, separators=(",", ":")).encode("utf-8")
    return hashlib.blake2b(blob, digest_size=16).hexdigest()[:12]


def _order_aliases(aliases: Iterable[str]) -> List[str]:
    """Order aliases respecting `TEST.DEPENDENCIES` (with `default` first when present)."""
    from django.db import connections

    remaining = sorted(set(aliases))
    if not remaining:
        return []
    ordered: List[str] = []
    placed: Set[str] = set()
    alias_set = set(remaining)

    def deps_of(alias: str) -> List[str]:
        test_cfg = connections[alias].settings_dict.get("TEST") or {}
        deps = test_cfg.get("DEPENDENCIES")
        if deps is None:
            return ["default"] if alias != "default" and "default" in alias_set else []
        return [d for d in deps if d in alias_set and d != alias]

    while remaining:
        progressed = False
        for alias in list(remaining):
            if all(d in placed for d in deps_of(alias)):
                ordered.append(alias)
                placed.add(alias)
                remaining.remove(alias)
                progressed = True
        if not progressed:
            # Dependency cycle: fall back to deterministic alphabetical order.
            ordered.extend(remaining)
            break
    return ordered


def _close_conn(conn: Any) -> None:
    try:
        conn.close()
    except Exception:
        pass
    close_pool = getattr(conn, "close_pool", None)
    if callable(close_pool):
        try:
            close_pool()
        except Exception:
            pass


def _switch_connection_to_db(conn: Any, alias: str, db_name: str) -> None:
    from django.conf import settings as dj_settings

    _close_conn(conn)
    dj_settings.DATABASES[alias]["NAME"] = db_name
    conn.settings_dict["NAME"] = db_name


def _unlink_quiet(path: str) -> None:
    try:
        os.unlink(path)
    except OSError:
        pass


def _remove_sqlite_with_sidecars(path: str) -> None:
    for suffix in _SQLITE_SIDECARS:
        _unlink_quiet(path + suffix)


def _pid_alive(pid: int) -> bool:
    if pid <= 0:
        return False
    if os.name == "nt":
        # Conservatively treat recent tmp DBs on Windows as possibly active.
        return False
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    except OSError:
        return False


# ---------------------------------------------------------------------------------------------
# PostgreSQL helpers
# ---------------------------------------------------------------------------------------------


def _pg_quote_ident(name: str) -> str:
    return '"' + name.replace('"', '""') + '"'


def _pg_server_version(cursor: Any) -> int:
    try:
        cursor.execute("SHOW server_version_num")
        row = cursor.fetchone()
        return int(row[0]) if row else 0
    except Exception:
        return 0


def _pg_probe_server_and_db(cursor: Any, db_name: str) -> Tuple[int, str, bool]:
    """Fetch PG version, postmaster start time, and whether `db_name` exists in one roundtrip."""
    try:
        cursor.execute(
            "SELECT current_setting('server_version_num')::int, "
            "pg_postmaster_start_time()::text, "
            "EXISTS(SELECT 1 FROM pg_catalog.pg_database WHERE datname = %s)",
            [db_name],
        )
        row = cursor.fetchone()
        if row:
            return int(row[0] or 0), str(row[1] or ""), bool(row[2])
    except Exception:
        pass
    return _pg_server_version(cursor), "", _pg_db_exists(cursor, db_name)


def _pg_boot_marker_path(cache_dir: str, scope_id: str) -> str:
    return os.path.join(cache_dir, f"kyto_pg_boot_{scope_id}.txt")


def _read_text_quiet(path: str) -> Optional[str]:
    try:
        with open(path, "r", encoding="utf-8") as fh:
            return fh.read().strip()
    except OSError:
        return None


def _write_text_atomic(path: str, content: str) -> None:
    try:
        os.makedirs(os.path.dirname(path), exist_ok=True)
        tmp = f"{path}.{os.getpid()}.tmp"
        with open(tmp, "w", encoding="utf-8") as fh:
            fh.write(content)
        os.replace(tmp, path)
    except OSError:
        pass


def _invalidate_scope_clean_markers(cache_dir: str, scope_id: str) -> None:
    prefix = f"kyto_clean_{scope_id}_"
    try:
        entries = list(os.scandir(cache_dir))
    except OSError:
        return
    for entry in entries:
        if entry.name.startswith(prefix):
            _unlink_quiet(entry.path)


def _pg_db_exists(cursor: Any, db_name: str) -> bool:
    cursor.execute("SELECT 1 FROM pg_catalog.pg_database WHERE datname = %s", [db_name])
    return cursor.fetchone() is not None


def _pg_terminate_backends(cursor: Any, db_name: str) -> None:
    try:
        cursor.execute(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity "
            "WHERE datname = %s AND pid <> pg_backend_pid()",
            [db_name],
        )
    except Exception:
        pass


def _pg_drop_db(cursor: Any, db_name: str, pg_ver: int) -> None:
    quoted = _pg_quote_ident(db_name)
    if pg_ver >= 130000:
        try:
            cursor.execute(f"DROP DATABASE IF EXISTS {quoted} WITH (FORCE)")
            return
        except Exception:
            pass
    _pg_terminate_backends(cursor, db_name)
    cursor.execute(f"DROP DATABASE IF EXISTS {quoted}")


def _pg_is_duplicate_db_error(exc: BaseException) -> bool:
    for err in (exc, getattr(exc, "__cause__", None), getattr(exc, "__context__", None)):
        if err is None:
            continue
        code = getattr(err, "pgcode", None) or getattr(err, "sqlstate", None)
        if code == "42P04":
            return True
        if type(err).__name__ == "DuplicateDatabase":
            return True
    return False


def _pg_is_in_use_error(exc: BaseException) -> bool:
    for err in (exc, getattr(exc, "__cause__", None), getattr(exc, "__context__", None)):
        if err is None:
            continue
        code = getattr(err, "pgcode", None) or getattr(err, "sqlstate", None)
        if code in ("55006", "55P03"):
            return True
        if "being accessed by other users" in str(err):
            return True
    return False


def _pg_promote_staging_to_template(conn: Any, staging_name: str, tpl_name: str) -> None:
    _close_conn(conn)
    with conn.creation._nodb_cursor() as cursor:
        pg_ver = _pg_server_version(cursor)
        _pg_terminate_backends(cursor, staging_name)
        q_stage = _pg_quote_ident(staging_name)
        q_tpl = _pg_quote_ident(tpl_name)
        for attempt in range(6):
            try:
                cursor.execute(f"ALTER DATABASE {q_stage} RENAME TO {q_tpl}")
                return
            except Exception as exc:
                if _pg_is_duplicate_db_error(exc):
                    # Another concurrent kyto process won the race to build the identical schema.
                    _pg_drop_db(cursor, staging_name, pg_ver)
                    return
                if _pg_is_in_use_error(exc) and attempt < 5:
                    _pg_terminate_backends(cursor, staging_name)
                    time.sleep(0.05 * (attempt + 1))
                    continue
                try:
                    _pg_drop_db(cursor, staging_name, pg_ver)
                except Exception:
                    pass
                raise


def _pg_clone_from_template(conn: Any, tpl_name: str, worker_db_name: str) -> None:
    _close_conn(conn)
    with conn.creation._nodb_cursor() as cursor:
        pg_ver = _pg_server_version(cursor)
        _pg_drop_db(cursor, worker_db_name, pg_ver)
        q_target = _pg_quote_ident(worker_db_name)
        q_tpl = _pg_quote_ident(tpl_name)
        use_file_copy = pg_ver >= 150000
        for attempt in range(6):
            sql = (
                f"CREATE DATABASE {q_target} WITH TEMPLATE {q_tpl} STRATEGY = FILE_COPY"
                if use_file_copy
                else f"CREATE DATABASE {q_target} WITH TEMPLATE {q_tpl}"
            )
            try:
                cursor.execute(sql)
                return
            except Exception as exc:
                if use_file_copy and "STRATEGY" in str(exc).upper():
                    use_file_copy = False
                    continue
                if _pg_is_duplicate_db_error(exc) and attempt < 5:
                    _pg_drop_db(cursor, worker_db_name, pg_ver)
                    continue
                if _pg_is_in_use_error(exc) and attempt < 5:
                    _pg_terminate_backends(cursor, tpl_name)
                    time.sleep(0.05 * (attempt + 1))
                    continue
                raise


def _pg_connection_params_for_bg(conn: Any, fallback_db: Any) -> Dict[str, Any]:
    sd = conn.settings_dict
    params: Dict[str, Any] = {"dbname": "postgres"}
    if sd.get("HOST"):
        params["host"] = str(sd["HOST"])
    if sd.get("PORT"):
        params["port"] = str(sd["PORT"])
    if sd.get("USER"):
        params["user"] = str(sd["USER"])
    if sd.get("PASSWORD"):
        params["password"] = str(sd["PASSWORD"])
    opts = sd.get("OPTIONS")
    if isinstance(opts, dict):
        for key in ("sslmode", "sslcert", "sslkey", "sslrootcert", "connect_timeout", "service"):
            if opts.get(key) is not None:
                params[key] = opts[key]
    return {
        "conn_params": params,
        "fallback_db": str(fallback_db) if fallback_db else None,
    }


def _pg_find_stale_dbs(conn: Any, scope_id: str, keep_hash: str) -> List[str]:
    tpl_prefix = f"kyto_tpl_{scope_id}_"
    gw_prefix = f"kyto_gw_{scope_id}_"
    tmp_prefix = f"kyto_tmp_{scope_id}_"
    keep_tpl = f"{tpl_prefix}{keep_hash}"
    keep_gw_prefix = f"{gw_prefix}{keep_hash}_"

    with conn.creation._nodb_cursor() as cursor:
        cursor.execute(
            "SELECT datname FROM pg_catalog.pg_database "
            "WHERE datname LIKE %s OR datname LIKE %s OR datname LIKE %s",
            [f"{tpl_prefix}%", f"{gw_prefix}%", f"{tmp_prefix}%"],
        )
        rows = [row[0] for row in cursor.fetchall()]

    stale: List[str] = []
    for name in rows:
        if not _SAFE_KYTO_DB_RE.match(name):
            continue
        if name == keep_tpl or name.startswith(keep_gw_prefix):
            continue
        if name.startswith(tmp_prefix):
            # Only reap staging DBs whose creator PID is no longer alive.
            tail = name.rsplit("_", 1)[-1]
            if tail.isdigit() and _pid_alive(int(tail)):
                continue
        stale.append(name)
    return stale


def _spawn_pg_background_drop(conn: Any, fallback_db: Any, stale_dbs: List[str]) -> None:
    if not stale_dbs:
        return
    payload = _pg_connection_params_for_bg(conn, fallback_db)
    payload["stale_dbs"] = stale_dbs

    fd, cfg_path = tempfile.mkstemp(prefix="kyto_pg_drop_", suffix=".json")
    try:
        if os.name != "nt":
            try:
                os.chmod(cfg_path, 0o600)
            except OSError:
                pass
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            json.dump(payload, fh)
    except Exception:
        _unlink_quiet(cfg_path)
        return

    popen_kwargs: Dict[str, Any] = {
        "stdin": subprocess.DEVNULL,
        "stdout": subprocess.DEVNULL,
        "stderr": subprocess.DEVNULL,
        "close_fds": True,
    }
    if os.name == "nt":
        popen_kwargs["creationflags"] = (
            getattr(subprocess, "DETACHED_PROCESS", 0)
            | getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0)
        )
    else:
        popen_kwargs["start_new_session"] = True

    try:
        subprocess.Popen([sys.executable, "-c", _PG_BG_DROP_SCRIPT, cfg_path], **popen_kwargs)
    except Exception:
        _unlink_quiet(cfg_path)


# ---------------------------------------------------------------------------------------------
# SQLite helpers
# ---------------------------------------------------------------------------------------------


def _sqlite_flush_and_promote(conn: Any, staging_path: str, tpl_path: str) -> None:
    _close_conn(conn)
    # If the staging DB was opened in WAL mode, checkpoint it into the main file before promotion.
    wal_path = staging_path + "-wal"
    if os.path.exists(wal_path):
        try:
            raw = sqlite3.connect(staging_path)
            raw.execute("PRAGMA wal_checkpoint(TRUNCATE)")
            raw.close()
        except Exception:
            pass
    for suffix in ("-wal", "-shm", "-journal"):
        _unlink_quiet(staging_path + suffix)
    os.replace(staging_path, tpl_path)


def _sqlite_clone_from_template(tpl_path: str, worker_path: str) -> None:
    tmp_path = f"{worker_path}.tmp.{os.getpid()}"
    try:
        shutil.copy2(tpl_path, tmp_path)
        for suffix in ("-wal", "-shm", "-journal"):
            _unlink_quiet(worker_path + suffix)
        os.replace(tmp_path, worker_path)
    except Exception:
        _unlink_quiet(tmp_path)
        raise


def _prune_local_cache_files(cache_dir: str, scope_id: str, keep_hash: str) -> None:
    if not os.path.isdir(cache_dir):
        return
    tpl_prefix = f"kyto_tpl_{scope_id}_"
    gw_prefix = f"kyto_gw_{scope_id}_"
    tmp_prefix = f"kyto_tmp_{scope_id}_"
    clean_prefix = f"kyto_clean_{scope_id}_"

    keep_tpl_base = f"{tpl_prefix}{keep_hash}.sqlite3"
    keep_gw_prefix = f"{gw_prefix}{keep_hash}_"
    keep_clean_prefix = f"{clean_prefix}{keep_hash}_"

    try:
        entries = list(os.scandir(cache_dir))
    except OSError:
        return

    for entry in entries:
        name = entry.name
        if name.startswith(tpl_prefix):
            if name == keep_tpl_base or name.startswith(keep_tpl_base + "-"):
                continue
            _unlink_quiet(entry.path)
        elif name.startswith(gw_prefix):
            if name.startswith(keep_gw_prefix):
                continue
            _unlink_quiet(entry.path)
        elif name.startswith(clean_prefix):
            if name.startswith(keep_clean_prefix):
                continue
            _unlink_quiet(entry.path)
        elif name.startswith(tmp_prefix):
            # Reap orphaned staging files from dead PIDs.
            stem = name.split(".", 1)[0]
            tail = stem.rsplit("_", 1)[-1]
            if tail.isdigit() and _pid_alive(int(tail)):
                continue
            _unlink_quiet(entry.path)


# ---------------------------------------------------------------------------------------------
# Public integration API used by `django_plugin.py`
# ---------------------------------------------------------------------------------------------


def _build_template_via_django(
    conn: Any,
    alias: str,
    staging_name: str,
    verbosity: int,
) -> None:
    """Run Django's `create_test_db` into `staging_name` so migrations, signals, cache tables,
    and custom backends (e.g. django-tenants) execute identically to standard Django."""
    from django.conf import settings as dj_settings

    orig_test = dict(conn.settings_dict.get("TEST") or {})
    orig_dj_test = dict(dj_settings.DATABASES[alias].get("TEST") or {})
    try:
        conn.settings_dict.setdefault("TEST", {})["NAME"] = staging_name
        dj_settings.DATABASES[alias].setdefault("TEST", {})["NAME"] = staging_name
        conn.creation.create_test_db(
            verbosity=verbosity,
            autoclobber=True,
            keepdb=False,
        )
    finally:
        conn.settings_dict["TEST"] = orig_test
        dj_settings.DATABASES[alias]["TEST"] = orig_dj_test


def prepare_fast_db_aliases(
    plugin: Any,
    state: Any,
    aliases: Iterable[str],
    serialized_aliases: Iterable[str],
    *,
    verbosity: int,
    force_rebuild: bool,
    has_custom_setup: bool,
) -> None:
    """Prepare all requested Django DB aliases using the content-addressed template DB pool."""
    from django.db import connections

    needed = set(aliases)
    missing = needed - state.aliases
    to_serialize = set(serialized_aliases) - state.serialized
    if not missing and not to_serialize:
        return

    ordered_missing = _order_aliases(missing)
    rootdir = plugin.runner.rootdir
    worker_id = _sanitize_worker_id(getattr(plugin.runner, "worker_id", "master"))
    rust_schema_hash = str(plugin.opts.get("schema_hash") or "")
    nomigrations = bool(state.setup_kwargs.get("nomigrations", False))
    cache_dir = _cache_dir(rootdir)
    os.makedirs(cache_dir, exist_ok=True)

    mirrors: List[Tuple[str, str]] = []

    for alias in ordered_missing:
        conn = connections[alias]
        mirror = (conn.settings_dict.get("TEST") or {}).get("MIRROR")
        if mirror:
            mirrors.append((alias, mirror))
            continue

        old_name = conn.settings_dict["NAME"]
        if conn.vendor not in ("postgresql", "sqlite"):
            conn.creation.create_test_db(
                verbosity=verbosity,
                autoclobber=True,
                keepdb=bool(state.setup_kwargs.get("keepdb")),
            )
            state.configs.append((conn, old_name, True))
            state.aliases.add(alias)
            continue

        base_name = plugin.base_db_name(alias, conn)
        scope_id = _compute_scope_id(rootdir, alias, conn, base_name)
        schema_hash = _compute_effective_schema_hash(alias, conn, rust_schema_hash, nomigrations)
        tpl_key = f"{scope_id}:{schema_hash}"
        clean_marker_path = os.path.join(
            cache_dir, f"kyto_clean_{scope_id}_{schema_hash}_{worker_id}.ok"
        )

        if conn.vendor == "postgresql":
            tpl_name = f"kyto_tpl_{scope_id}_{schema_hash}"
            staging_name = f"kyto_tmp_{scope_id}_{schema_hash}_{os.getpid()}"
            worker_db_name = f"kyto_gw_{scope_id}_{schema_hash}_{worker_id}"
        else:
            tpl_name = os.path.join(cache_dir, f"kyto_tpl_{scope_id}_{schema_hash}.sqlite3")
            staging_name = os.path.join(
                cache_dir, f"kyto_tmp_{scope_id}_{schema_hash}_{os.getpid()}.sqlite3"
            )
            worker_db_name = os.path.join(
                cache_dir, f"kyto_gw_{scope_id}_{schema_hash}_{worker_id}.sqlite3"
            )

        # Coordinate with the Rust host so only one worker builds a missing template DB.
        grant = plugin.runner.rpc(
            {
                "event": "django_db_acquire",
                "key": tpl_key,
                "scope_id": scope_id,
            }
        )
        role = str(grant.get("role") or "fallback")
        prune_stale = bool(grant.get("prune_stale", False))

        if role == "fallback":
            conn.creation.create_test_db(
                verbosity=verbosity,
                autoclobber=True,
                keepdb=bool(state.setup_kwargs.get("keepdb")),
            )
            state.configs.append((conn, old_name, True))
            state.aliases.add(alias)
            continue

        if role == "build":
            build_ok = False
            try:
                if conn.vendor == "postgresql":
                    boot_path = _pg_boot_marker_path(cache_dir, scope_id)
                    saved_boot = _read_text_quiet(boot_path)
                    with conn.creation._nodb_cursor() as cursor:
                        pg_ver, current_boot, tpl_exists = _pg_probe_server_and_db(cursor, tpl_name)
                        # If the PostgreSQL server restarted since UNLOGGED templates were built,
                        # an unclean restart may have truncated UNLOGGED tables (e.g. django_migrations).
                        # Rebuild cleanly and invalidate clean worker markers for this scope.
                        restarted = bool(current_boot and saved_boot and current_boot != saved_boot)
                        if restarted:
                            _invalidate_scope_clean_markers(cache_dir, scope_id)
                        if (force_rebuild or restarted) and tpl_exists:
                            _pg_drop_db(cursor, tpl_name, pg_ver)
                            tpl_exists = False
                    if not tpl_exists:
                        _build_template_via_django(conn, alias, staging_name, verbosity)
                        _pg_promote_staging_to_template(conn, staging_name, tpl_name)
                    if current_boot:
                        _write_text_atomic(boot_path, current_boot)
                else:
                    tpl_exists = os.path.isfile(tpl_name) and os.path.getsize(tpl_name) > 0
                    if force_rebuild and tpl_exists:
                        _remove_sqlite_with_sidecars(tpl_name)
                        tpl_exists = False
                    if not tpl_exists:
                        _remove_sqlite_with_sidecars(staging_name)
                        _build_template_via_django(conn, alias, staging_name, verbosity)
                        _sqlite_flush_and_promote(conn, staging_name, tpl_name)
                build_ok = True
            finally:
                plugin.runner.send({"event": "django_db_built", "key": tpl_key, "ok": build_ok})

        # Template is now guaranteed to exist. Reuse warm clean worker DB (0ms) or clone fast.
        can_reuse = (not force_rebuild) and (not has_custom_setup) and os.path.isfile(clean_marker_path)
        if can_reuse:
            if conn.vendor == "postgresql":
                with conn.creation._nodb_cursor() as cursor:
                    can_reuse = _pg_db_exists(cursor, worker_db_name)
            else:
                can_reuse = os.path.isfile(worker_db_name) and os.path.getsize(worker_db_name) > 0

        # Mark worker slot in-use (dirty) until clean session teardown writes the marker back.
        _unlink_quiet(clean_marker_path)

        if not can_reuse:
            if conn.vendor == "postgresql":
                _pg_clone_from_template(conn, tpl_name, worker_db_name)
            else:
                _sqlite_clone_from_template(tpl_name, worker_db_name)

        _switch_connection_to_db(conn, alias, worker_db_name)
        state.fast_entries.append(
            _FastDbEntry(
                alias=alias,
                conn=conn,
                old_name=old_name,
                vendor=conn.vendor,
                scope_id=scope_id,
                schema_hash=schema_hash,
                worker_db_name=worker_db_name,
                clean_marker_path=clean_marker_path,
                cache_dir=cache_dir,
                prune_stale=prune_stale,
            )
        )
        state.aliases.add(alias)

    for alias, mirror in mirrors:
        if mirror not in state.aliases:
            prepare_fast_db_aliases(
                plugin,
                state,
                [mirror],
                (),
                verbosity=verbosity,
                force_rebuild=force_rebuild,
                has_custom_setup=has_custom_setup,
            )
        connections[alias].creation.set_as_test_mirror(connections[mirror].settings_dict)
        state.aliases.add(alias)

    for alias in sorted(to_serialize - state.serialized):
        conn = connections[alias]
        conn._test_serialized_contents = conn.creation.serialize_db_to_string()
        state.serialized.add(alias)


def teardown_fast_dbs(state: Any) -> None:
    """Zero-wait teardown: keep current schema-hash DBs warm, mark clean, and drop stale hashes
    asynchronously in the background."""
    entries: Sequence[_FastDbEntry] = getattr(state, "fast_entries", ())
    ddl_dirty: Set[str] = set(getattr(state, "ddl_dirty_aliases", ()))
    for entry in entries:
        _switch_connection_to_db(entry.conn, entry.alias, entry.old_name)
        if entry.alias not in ddl_dirty:
            try:
                os.makedirs(entry.cache_dir, exist_ok=True)
                tmp_marker = f"{entry.clean_marker_path}.{os.getpid()}.tmp"
                with open(tmp_marker, "w", encoding="utf-8") as fh:
                    fh.write(entry.schema_hash)
                os.replace(tmp_marker, entry.clean_marker_path)
            except OSError:
                pass

        if entry.prune_stale:
            _prune_local_cache_files(entry.cache_dir, entry.scope_id, entry.schema_hash)
            if entry.vendor == "postgresql":
                try:
                    stale_dbs = _pg_find_stale_dbs(entry.conn, entry.scope_id, entry.schema_hash)
                    if stale_dbs:
                        _spawn_pg_background_drop(entry.conn, entry.old_name, stale_dbs)
                except Exception as exc:
                    warnings.warn(
                        f"kyto --fast-db: failed to schedule stale DB cleanup: {exc!r}",
                        stacklevel=1,
                    )
