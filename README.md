<div align="center">

# kyto

**A fast, pytest-compatible Python test runner powered by Rust.**

[![CI](https://github.com/kabra4/kyto/actions/workflows/ci.yml/badge.svg)](https://github.com/kabra4/kyto/actions/workflows/ci.yml)
[![PyPI](https://img.shields.io/pypi/v/kyto)](https://pypi.org/project/kyto/)
[![Python](https://img.shields.io/badge/python-3.9%2B-3776AB?logo=python&logoColor=white)](pyproject.toml)
[![Rust](https://img.shields.io/badge/rust-edition%202024-DEA584?logo=rust&logoColor=white)](Cargo.toml)
[![License: MIT](https://img.shields.io/badge/license-MIT-green)](LICENSE)

[Features](#features) · [Benchmarks](#benchmarks) · [Quick Start](#quick-start) · [Compatibility](#pytest-compatibility--built-in-plugins) · [Configuration](#configuration) · [Architecture](#architecture) · [Roadmap](#roadmap)

</div>

---

`kyto` runs your Python tests in Python while moving the slow machinery around them — AST discovery, `assert` rewriting, scheduling, coverage analysis, and reporting — into a single self-contained Rust binary.

No test rewrites. Works alongside installed `pytest` (7 / 8 / 9) or completely standalone via a built-in `pytest` shim.

---

## Features

- **Up to 40× faster test collection** — Parallel static AST discovery powered by Ruff's Python parser and Rayon, backed by a `blake3` content-hash cache (`.kyto_cache/`) that avoids importing files during collection.
- **Rust-side `assert` rewriting** — Zero-double-eval, short-circuit-safe, line-number-preserving rewrites with lazy nested sub-expression capture, `pytest.register_assert_rewrite(...)`, `pytest_assertrepr_compare`, and rich pytest-style diffs.
- **Warm Python worker pool** — Ships an embedded zero-dependency Python runtime over Unix sockets (and authenticated loopback TCP on Windows) completely isolated from `stdin`/`stdout`/`stderr`, enabling native `-n auto` work-stealing, per-test `--timeout` watchdogs, graceful `Ctrl+C` (`SIGINT`), and `--reruns`.
- **Deep pytest semantic parity** — Fixture shadowing (`def db(db):`), scoped parametrized fixture grouping, dynamic callable scopes, xunit module/class/function hooks, core `conftest.py` hooks, `--import-mode=importlib|prepend|append`, warnings control (`-W` / `filterwarnings`), `unittest.TestCase` & `IsolatedAsyncioTestCase`, and native `async def` tests/fixtures.
- **Batteries included** — Built-in parallel coverage (`--cov` via PEP 669 + shard merging, per-test `--cov-context=test`), affected-test selection (`--testmon`), `mocker`, `pytest-env`, `pytest-randomly`, `pytest-subtests`, JUnit XML, `--lf`/`--ff`, `-r` summary flags, `--log-cli-level`, `--show-capture`, and interactive `--pdb` / `--trace` / `breakpoint()` with TTY passthrough.
- **Automatic pytest fallback** — Fast pure-Rust detection of unsupported third-party `pytest11` plugins (`pytest-bdd`, custom `pluggy` plugins), `pytest_plugins`, unsupported `conftest.py` hooks, and unsupported flags/config, delegating cleanly to `pytest` with full TTY/exit-code passthrough (`--fallback=auto|always|never`, `--no-fallback`, `fallback_ignore_plugins`).

---

## Benchmarks

Measured on Apple Silicon against the **same Python 3.14.10 interpreter** (`pytest 9.0.3` vs release `kyto`, exact collection parity `2000 == 2000`):

| Scenario | pytest | kyto | Speedup |
|---|---:|---:|---:|
| Collect 2,000 tests (100 files, cold) | 290.5 ms | **9.5 ms** | **30.5×** |
| Collect 2,000 tests (100 files, warm cache) | 290.5 ms | **7.1 ms** | **40.9×** |
| Selective `-m needle` (2 of 2,000 tests) | 286.9 ms | **113.5 ms** | **2.5×** |
| Run 2,000 fast tests (sequential) | 647.8 ms | **304.7 ms** | **2.1×** |
| Run 2,000 fast tests (`-n auto`) | 647.8 ms | **260.8 ms** | **2.5×** |
| Run 160 I/O tests (8 ms each, `-n auto`) | 1,927.0 ms | **369.1 ms** | **5.2×** |

Reproduce locally:

```bash
cargo build --release
python3 benches/compare_pytest.py
```

---

## Quick Start

### Install

```bash
pip install kyto          # or: uv add --dev kyto
kyto -v tests/

uvx kyto tests/           # try it without installing
```

Prebuilt wheels for Linux (x86_64, arm64, musl), macOS (Intel, Apple Silicon) and Windows.

<details>
<summary>Build from source</summary>

```bash
cargo build --release
./target/release/kyto -v tests/
```

</details>

### Everyday Usage

**Running & filtering**

```bash
kyto tests/                                    # Sequential run (strict pytest parity)
kyto --collect-only tests/                     # Fast static AST test collection
kyto -m "not slow and (unit or db)" -k "auth"  # Marker & keyword boolean expressions
kyto -x --lf tests/                            # Fail fast / rerun last failures (--ff for failed-first)
kyto --ignore=tests/e2e --ignore-glob='*_slow.py' # Skip paths while collecting
kyto --deselect tests/test_api.py::test_flaky  # Drop tests by node id prefix
kyto --sw tests/                               # Stop at the first failure, resume from it next run
```

**Parallelism, timeouts & retries**

```bash
kyto -n auto tests/                            # Parallel execution across all CPU cores (--dist=load)
kyto -n auto --dist=loadscope --maxprocesses=4 # Group by class/module; also loadfile|loadgroup|worksteal|each|no
kyto --timeout 5 --reruns 2 tests/             # Kill/respawn hung tests & retry flakes
kyto --junitxml report.xml --durations 10      # JUnit XML & slowest test timings
kyto -o junit_family=legacy --junitxml out.xml # Override INI options & legacy/xunit1 JUnit XML
```

**Duration-balanced CI groups (`pytest-split`)**

```bash
kyto --store-durations tests/                 # Save setup + call + teardown timings in seconds
kyto --splits 3 --group 1 tests/               # Run group 1 of 3 (groups start at 1)
kyto --splits 3 --group 2 --splitting-algorithm least_duration -n auto tests/
kyto --store-durations --clean-durations --durations-path timings.json tests/
```

The default `duration_based_chunks` algorithm keeps contiguous runs of tests; `least_duration` balances the longest tests first and keeps their relative order within each group. Both read pytest-split's JSON duration files. Missing timings use the average of known tests in the current selection, or equal weights when none are known. The default `.test_durations` path is relative to the invocation directory. Duration storage merges previous entries unless `--clean-durations` is set. Splitting applies after collection hooks and filtering, including during `--collect-only` and parallel runs. These options also work in `addopts`; no extra plugin installation is required.

**Coverage & randomization**

```bash
kyto -n auto --cov=mypkg --cov-report=term-missing --cov-report=xml --cov-fail-under=80
kyto --cov=mypkg --cov-context=test --cov-report=html  # Which test ran each line (JSON/HTML contexts)
kyto --testmon                                 # Run only tests affected by your changes (pytest-testmon)
kyto --randomly tests/                         # Shuffle tests & reseed RNGs deterministically
kyto --randomly-seed=last tests/               # Replay the previous random order
kyto --random-order-bucket=package tests/      # pytest-random-order: shuffle within packages
```

**Debugging, logs, warnings, import modes & fallback**

```bash
kyto --pdb --show-capture=log tests/           # Interactive pdb with TTY passthrough & log capture
kyto --import-mode=importlib -W error -ra      # Modern src/ imports, strict warnings, full summary
kyto --log-cli-level=INFO tests/               # Stream live logs during execution
kyto -l --strict-markers tests/                # Show locals in tracebacks; unregistered marks are errors
kyto --fixtures tests/                         # List available fixtures (with -v: private ones too)
kyto --setup-show tests/                       # Show fixture setup and teardown per test
kyto --show-rewrite tests/test_example.py      # Inspect Rust-rewritten assertions
kyto --no-fallback tests/                      # Disable automatic pytest fallback (--fallback=auto|always|never)
kyto --ds=myproj.settings --reuse-db tests/   # Django tests (built-in pytest-django)
kyto -n auto --fast-db tests/                  # Django schema-hash template DB pool, zero-wait teardown, dirty-table flush & UNLOGGED tables
kyto -n auto --fast-db --fast-pg tests/        # Add managed ephemeral RAM/Unix-socket Postgres sidecar (fsync=off, jit=off, shared_buffers=512MB)
kyto -p no:django tests/unit/                  # Disable a built-in plugin for this run
kyto doctor                                    # Does this project run natively or fall back to pytest, and why?
kyto --verify tests/                           # Run with kyto, then with pytest, and compare every test outcome
```

`kyto doctor [ARGS]` takes the same arguments as a test run and runs no tests. Exit codes: `0` runs natively; `1` needs pytest (falls back, or would but fallback is off); `2` cannot run (no Python, or pytest missing for a fallback); `4` usage error; `5` no tests. A test directory named `doctor` must be passed as `./doctor`. kyto also checks `conftest.py` at import time, so a project reported native can still fall back at run time.

`kyto --verify [ARGS]` runs the tests with kyto, then with pytest (same arguments), and lists every test whose outcome (passed, failed, error, skipped, xfailed) differs or that only one runner ran. Exit codes: `0` all match; `1` outcomes differ (the logs and JUnit reports of both runs are kept and their path printed); `2` a run wrote no report. If kyto would hand the run to pytest anyway, there is nothing to compare; `--verify --no-fallback` compares kyto's native run anyway. The runs are sequential, so tests that share files or ports do not clash.

---

## Pytest Compatibility & Built-in Plugins

`kyto` replaces common plugin stacks out of the box with zero extra Python packages required:

| Capability | Pytest Equivalent | Status |
|---|---|---|
| Fixtures, scopes, shadowing, dynamic scopes, parametrized grouping | `pytest` core | Built-in |
| `conftest.py` hooks (`addoption`, `configure`, `collection_modifyitems`, `ignore_collect`, `generate_tests`, `runtest_setup`/`call`/`teardown`, `runtest_logreport`, `makereport`, `assertrepr_compare`, `report_header`, `terminal_summary`), incl. `hookwrapper`/`wrapper` | `pytest` / `pluggy` | Built-in |
| Built-in fixtures (`tmp_path`, `tmpdir`, `capsys`, `capfd`, `monkeypatch`, `caplog`, `recwarn`, `cache`, `request`) | `pytest` core | Built-in |
| Parallel execution & scheduling (`-n auto`/`N`/`0`, `--maxprocesses`, `--dist load|loadscope|loadfile|loadgroup|worksteal|each|no`, `@pytest.mark.xdist_group`, `worker_id`, `testrun_uid`) | `pytest-xdist` | Built-in |
| Coverage & shard merging (`--cov`, `term`/`xml`/`json`/`lcov`/`html`, `--cov-fail-under`); per-test contexts with `--cov-context=test` (`nodeid\|setup`/`run`/`teardown`, shown in the JSON report's `contexts` and the HTML report) | `pytest-cov` | Built-in |
| Affected-test selection: `--testmon` deselects tests whose code (function bodies and module-level code they ran) did not change, and reruns failures; `--testmon-noselect`, `--testmon-nocollect`, `--testmon-forceselect`, `--no-testmon`, `--testmon-env`, `environment_expression`, `testmon_ignore_dependencies`. Data in `.kyto_cache/testmon*.json` (not `.testmondata`); `--tmnet` falls back | `pytest-testmon` | Built-in |
| Mocking (`mocker` fixture) | `pytest-mock` | Built-in |
| Per-test timeouts (`--timeout`) | `pytest-timeout` | Built-in |
| Flaky retries (`--reruns`) | `pytest-rerunfailures` | Built-in |
| Fail slow tests (`--fail-slow`, `--fail-slow-setup`, `@pytest.mark.fail_slow` / `fail_slow_setup`) | `pytest-fail-slow` | Built-in |
| Test randomization (`--randomly`, `--randomly-seed`) | `pytest-randomly` | Built-in |
| Bucketed test order randomization (`--random-order`, `--random-order-bucket`, `--random-order-seed`, `@pytest.mark.random_order(disabled=True)`; same seed gives the plugin's order; runs after `--randomly` when both are on) | `pytest-random-order` | Built-in |
| Environment rules (`env` in `pyproject.toml` / `pytest.ini`) | `pytest-env` | Built-in |
| `.env` files (`env_files`, `env_override_existing_values`, `--envfile`) | `pytest-dotenv` | Built-in (when installed) |
| VCR.py cassettes (`@pytest.mark.vcr`, `vcr_config` / `vcr_cassette_dir` / `default_cassette_name` and the other fixtures, `--record-mode` incl. `rewrite`, extra cassettes, `default_cassette` mark, `pytest_recording_configure` hook) and network blocking (`--block-network`, `--allowed-hosts`, `--allow-private-ips`, `block_network` mark); pytest-vcr's `vcr` / `vcr_cassette` fixtures, `--vcr-record`, `--disable-vcr`. Needs `vcrpy` | `pytest-recording` / `pytest-vcr` | Built-in (when installed) |
| HTTP mocking: every test under `responses` unless marked `withoutresponses`, and the `responses` fixture; the `requests_mock` fixture with `requests_mock_case_sensitive`; the `respx_mock` fixture and `respx` mark. The mocking libraries do the work | `pytest-responses` / `requests-mock` / `respx` | Built-in (when installed) |
| Property-based testing: `@given` tests get the `hypothesis` mark; `--hypothesis-profile` / `-verbosity` / `-seed` / `-show-statistics` / `-explain`; the function-scoped fixture health check; the `Hypothesis` report section, statistics (also as JUnit suite properties) and the failing-examples patch. Hypothesis runs the examples; with several distinct bugs it reports one | `hypothesis` | Built-in (when installed) |
| Time mocking: the `time_machine` fixture and mark; the `freezer` fixture and `freeze_time` mark (freezegun; pytest-freezer wins when both freezegun plugins are installed). Test durations stay real | `time-machine` / `pytest-freezer` / `pytest-freezegun` | Built-in (when installed) |
| Network blocking: `--disable-socket`, `--force-enable-socket`, `--allow-hosts`, `--allow-unix-socket` (CLI and addopts), the `enable_socket` / `disable_socket` / `allow_hosts` marks and the `socket_enabled` / `socket_disabled` fixtures. The installed `pytest_socket` module does the blocking | `pytest-socket` | Built-in (when installed) |
| Subtests (`subtests` fixture & `unittest.TestCase.subTest`) | `pytest-subtests` | Built-in |
| GitHub Actions annotations (`::error` per failed test, `::warning` per warning, `--exclude-warning-annotations`) | `pytest-github-actions-annotate-failures` | Built-in (when installed) |
| Cosmetic terminal reporters (their flags are accepted; kyto keeps its own output; `--rich-capture` falls back) | `pytest-sugar` / `pytest-rich` | Native run |
| CI sharding (`--shard-id` / `--num-shards`, same split as the plugin) | `pytest-shard` | Built-in |
| Duration-balanced CI groups (`--splits` / `--group`, both `--splitting-algorithm` choices, `--store-durations`, `--durations-path`, `--clean-durations`) | `pytest-split` | Built-in |
| Async tests/fixtures (`pytest-asyncio` & `anyio` loop scopes, `asyncio_mode` / `anyio_mode`, Trio/asyncio backends, port fixtures) & `IsolatedAsyncioTestCase` | `pytest-asyncio` / `anyio` / `unittest` | Built-in |
| Django (`DJANGO_SETTINGS_MODULE` / `--ds` / `--dc`, test databases with `--reuse-db` / `--create-db` / `--nomigrations`, `--fast-db` / `[tool.kyto] fast_db = true` schema-hash template DB pool, zero-wait teardown, dirty-table transactional flush, external PG per-session tuning & `UNLOGGED` tables, `--fast-pg` / `[tool.kyto] fast_pg = true` managed ephemeral RAM/Unix-socket Postgres sidecar, DB access blocking, `django_db` / `urls` / `django_isolate_apps` / `ignore_template_errors` marks, `db` / `transactional_db` / `client` / `admin_client` / `rf` / `settings` / `live_server` / `mailoutbox` / `django_assert_num_queries` and the other fixtures, Django `TestCase` classes, `@tag` marks, per-worker DB names under `-n`, `pytest_django` imports) | `pytest-django` | Built-in (on when installed, configured, or `-p django`) |

---

## Configuration

`kyto` automatically reads your existing `[tool.pytest.ini_options]`, `pytest.ini`, `tox.ini`, `setup.cfg`, `.coveragerc`, and `[tool.kyto]` / `kyto.toml` — no config rewrite needed:

```toml
[tool.pytest.ini_options]
testpaths = ["tests"]
import_mode = "importlib"
addopts = "-ra --tb=short"
markers = [
    "slow: marks tests as slow",
    "integration: marks integration tests",
]
filterwarnings = [
    "error",
    "ignore::DeprecationWarning",
]
log_cli_level = "INFO"
env = [
    "APP_ENV=test",
    "D:DEBUG=0",
]
```

---

## Architecture

```mermaid
flowchart LR
    CLI["CLI & Config"] --> Disc["Parallel AST Discovery (Ruff + Rayon)"]
    Disc <--> Cache[(".kyto_cache/ (blake3)")]
    Disc --> Rew["Rust Assert Rewriter"]
    Rew --> Pool["Rust Coordinator & Scheduler"]
    Pool <-->|"Unix Socket / Loopback TCP"| Workers["Warm Python Worker Pool"]
    Workers --> Rep["Reporter (Terminal, JUnit, Coverage)"]
```

<details>
<summary><strong>Module map</strong> (click to expand)</summary>

| Module | Responsibility |
|---|---|
| `src/cli.rs` | Pytest-compatible CLI flags, nodeid parsing, and custom `pytest_addoption` passthrough |
| `src/config.rs` | Config discovery & parsing (`pyproject.toml`, `pytest.ini`, `tox.ini`, `setup.cfg`, `kyto.toml`, `.coveragerc`, `pytest-env`) |
| `src/discover.rs` | Parallel static AST test, fixture, mark, parametrize, and hook discovery via Ruff + Rayon |
| `src/fallback.rs` | Pure-Rust `pytest11` plugin scanner, 3-tier compatibility classifier, and clean `pytest` delegation |
| `src/rewrite.rs` | Rust source-to-source Python `assert` rewriter with exact line preservation & lazy nested sub-expressions |
| `src/expr.rs` | Pytest `-k` and `-m` boolean expression parser & evaluator |
| `src/cache.rs` | `.kyto_cache/` management (`blake3` discovery/rewrite caches, `timings.json`, `lastfailed.json`, `randomly_seed.txt`) |
| `src/coverage.rs` | Parallel Ruff AST executable-statement analysis, multi-worker shard merging, and `term`/`xml`/`json`/`lcov`/`html` reports |
| `src/testmon/` | Built-in pytest-testmon: Ruff-parsed block checksums, `.kyto_cache/testmon*.json`, affected-test selection |
| `src/protocol.rs` | Typed JSON-lines IPC protocol between the Rust coordinator and Python workers |
| `src/ipc.rs` | Cross-platform IPC transport (Unix domain sockets + authenticated loopback TCP for Windows) |
| `src/worker/` | Warm worker pool, session & work-stealing schedulers, timeout watchdog, TTY passthrough, and `SIGINT` handling |
| `src/reporter.rs` | Streaming colored terminal reporter (`-r`, warnings summary, live logs, subtests) and JUnit XML writer |
| `src/python/kyto_worker/` | Embedded Python runtime package, launched via `src/python/kyto_worker_entry.py` (fixtures, scopes, shadowing, xunit & `conftest.py` hooks, built-in plugins, PEP 669 coverage, warnings, `pdb`, fallback `pytest` shim) |

</details>

---

## Development & Testing

```bash
# Run all Rust unit, integration, and pytest parity tests (Unix sockets)
cargo test

# Run integration suite over authenticated loopback TCP IPC (Windows transport path)
KYTO_IPC=tcp cargo test --test integration

# Run benchmark comparison against installed pytest
python3 benches/compare_pytest.py
```

---

## Roadmap

### v1.0 — Safe, Fast Drop-in for pytest *(Next)*

The goal: switching from pytest never makes a suite fail, skip or pass differently — and delivers a clear wall-clock win out of the box (with and without `--cov`).

- [x] **Automatic pytest fallback** — detect unsupported plugins, flags and config (e.g. `pytest-bdd`, custom `pluggy` plugins) and hand the run to `pytest`; `--fallback=auto|always|never`
- [x] **`kyto doctor`** — tell whether a project runs natively or falls back, and why
- [x] **`kyto --verify`** — run kyto and pytest side by side and compare every test outcome
- [x] **Missing pytest flags** — `--ignore`, `--ignore-glob`, `--deselect`, `--strict-markers`, `-l`/`--showlocals`, `--sw`, `--fixtures`, `--setup-show`
- [x] **More `conftest.py` hooks** — `pytest_runtest_setup`/`call`/`teardown`, `pytest_runtest_logstart`/`logfinish`/`logreport`, hook wrappers, `pytest_ignore_collect`, `pytest_report_header`, `pytest_terminal_summary` (`pytest_collect_file` still falls back to pytest: kyto collects only Python test files)
- [x] **xdist scheduling parity** — `--dist load|loadscope|loadfile|loadgroup|worksteal|each|no`, `@pytest.mark.xdist_group`, `--maxprocesses`, `-n 0`/`-n 1`, `worker_id`/`testrun_uid`, `PYTEST_XDIST_*`, and `config.workerinput`
- [x] **Full async parity** — `pytest-asyncio` / `anyio` loop scopes (`function`/`class`/`module`/`package`/`session`), `asyncio_mode` / `anyio_mode` (`auto` | `strict`), `asyncio_default_{fixture,test}_loop_scope`, `--asyncio-debug`, `contextvars`, `event_loop_policy`, `anyio_backend` (asyncio & Trio), and port fixtures
- [x] **Doctests** — `--doctest-modules`, `--doctest-glob`, `--doctest-report`, `--doctest-ignore-import-errors`, `--doctest-continue-on-failure`, `doctest_optionflags`, `doctest_encoding`, `doctest_namespace`, and `getfixture`
- [x] **Cosmetic terminal reporters** — `pytest-sugar` and `pytest-rich` no longer force a fallback; GitHub Actions failure/warning annotations are native
- [x] **Django** — `pytest-django` is built in: settings setup, test databases, DB blocking, its marks and fixtures, and Django `TestCase` classes
- [x] **CI sharding** — `pytest-shard`'s `--shard-id` / `--num-shards` are built in, with the same split
- [x] **Duration-balanced CI groups** — `pytest-split`'s two algorithms and compatible `.test_durations` files, including duration storage across workers
- [x] **Fast worker boot & low-overhead hot loop** — lazy-import optional worker stdlib/plugins, reuse persistent capture and log handles, add a zero-hook fast path, batch passing IPC results, and cap `-n auto` workers adaptively on small suites
- [x] **Near-zero-overhead PEP 669 coverage** — switch `sys.monitoring` tracing to `PY_START` + per-code-object `LINE` events (skipping `site-packages`/stdlib line callbacks) and exclude `.kyto_cache` from `--cov=.`
- [x] **Duration-guided LPT scheduling** — persist per-test/file timings in `.kyto_cache/timings.json`, schedule longest work units first to eliminate parallel straggler tails, and align work-stealing partitions with pre-collected shards
- [ ] **Ecosystem parity matrix in CI** — run the test suites of 15–20 real projects (`click`, `httpx`, `rich`, `attrs`, `flask`, `jinja2`, `pydantic`, `fastapi`, etc.) under both runners on every change
- [ ] **Plugin support policy** — a table of the top ~20 pytest plugins: native, fallback, or planned
- [ ] **IDE setup guides** — VS Code and PyCharm; plus tox, nox, pre-commit and GitHub Actions recipes
- [ ] **Real-world benchmarks** — wall-clock times on the parity-matrix projects vs `pytest` and `pytest -n auto`, with and without `--cov`
- [ ] **Docs** — "Known differences from pytest" page, CHANGELOG, CONTRIBUTING

### v1.1 — Django & Postgres Turbo

Real PostgreSQL parity with zero stale-DB bugs, eliminating durability, DDL duplication, full-table flush, and redundant transaction overhead.

- [x] **Schema-hash template DB cloning & zero-wait teardown** — opt-in via `--fast-db` / `[tool.kyto] fast_db = true` (`--no-fast-db` overrides): hash migrations/models/settings with `blake3`, build the golden template once and clone across workers (`CREATE DATABASE ... WITH TEMPLATE ... STRATEGY = FILE_COPY` / SQLite file copy), auto-reuse clean worker DBs on unchanged schemas, and reap stale DBs asynchronously in the background
- [x] **Dirty-table transactional flush** — under `--fast-db`, track tables actually written during `TransactionTestCase` / `django_db(transaction=True)` tests (across threads, `live_server`, `sync_to_async`, and `loaddata`) and skip `flush` when 0 tables are dirty or `TRUNCATE ... CASCADE` / delete only dirty tables (falling back safely on DDL, `SET search_path`, unrecognized writes, triggers, seeded/`post_migrate` tables, `available_apps`, and `serialized_rollback`)
- [x] **Low-overhead Django test transactions** — cache `PytestDjangoTestCase` variants (skipping per-test dynamic class creation, `setUpClass`/`tearDownClass`/`doClassCleanups`, and unused `Client` setup), defer `BEGIN` / `SAVEPOINT` per DB alias until the first query executes (0 SQL on untouched aliases and mocked tests), reuse one outer transaction with pipelined `SET CONSTRAINTS ALL IMMEDIATE; ROLLBACK TO SAVEPOINT` across consecutive `TestCase` and `@pytest.mark.django_db` tests, and cache `django.contrib.sites` / empty `mail.outbox` checks in `_django_autouse`
- [ ] **Managed ephemeral Postgres (`--fast-pg`) & `UNLOGGED` tables (`--fast-db`)** — optional in-RAM / Unix-socket tuned Postgres sidecar (`fsync=off`, `synchronous_commit=off`, `full_page_writes=off`, `jit=off`, `autovacuum=off`), per-session `synchronous_commit=off` / `jit=off`, and `UNLOGGED` test tables to remove multi-worker WAL contention
- [ ] **Tighter static Django `@tag` discovery** — avoid forcing plain test classes without `SimpleTestCase` / `@tag` into Python runtime collection under `-m`

### v1.2 — Instant Dev Loop (`fork()` Zygote, `--affected`, `--watch`)

- [ ] **Warm `fork()` zygote pool (Unix)** — run `django.setup()` / heavy framework & `conftest.py` imports once in a single-threaded parent worker and `os.fork()` children in milliseconds with Copy-on-Write RAM
- [ ] **Persistent local zygote daemon (`--daemon`)** — keep framework imports warm across targeted runs with sub-millisecond Rust `stat()` invalidation and isolated `fork()`ed children for sub-150 ms local feedback loops
- [x] **Built-in pytest-testmon (`--testmon`) & per-test coverage contexts (`--cov-context=test`)** — PEP 669 `PY_START` per-test code-object dependencies mapped to Ruff-parsed function/module block checksums (comments and layout ignored), unaffected tests deselected statically (wholly stable files are never imported), failures rerun, package changes rerun all; per-test line contexts in JSON/HTML coverage reports
- [ ] **Hybrid affected-test runs (`--affected`) & result caching** — combine Rust static AST import graphs with near-zero-overhead PEP 669 `PY_START` executed-file dependency maps and `git diff` to run only impacted tests
- [ ] **Watch mode (`--watch`)** — sub-100ms edit → re-run loop backed by file watching, `--affected` filtering, and the warm zygote pool

<details>
<summary><strong>v0.5 — Usable Beta (Completed)</strong></summary>

- [x] **Distribution & cross-platform**
  - [x] Published on PyPI with prebuilt wheels (macOS, Linux `manylinux`/`musl`, Windows)
  - [x] Windows IPC transport (authenticated loopback TCP) alongside Unix domain sockets
  - [x] Graceful `Ctrl+C` (`SIGINT`) handling with clean worker shutdown, partial summary, and exit code `2`
- [x] **Core `conftest.py` hooks & built-in plugins**
  - [x] `pytest_addoption`, `pytest_configure`/`pytest_unconfigure`, `pytest_collection_modifyitems`, `pytest_sessionstart`/`pytest_sessionfinish`, `pytest_runtest_makereport`
  - [x] Coverage integration (`--cov`, `--cov-report`, `--cov-fail-under`) with parallel shard merging
  - [x] Built-in `mocker`, `pytest-env`, `pytest-randomly`, and `pytest-subtests`
- [x] **Pytest semantic parity**
  - [x] Fixture shadowing (`def db(db):` wrapping parent `conftest.py` fixtures)
  - [x] Scoped parametrized fixture grouping to avoid redundant setup/teardown cycles
  - [x] Dynamic fixture scopes (`scope=callable`), xunit module/class/function hooks, and `unittest.IsolatedAsyncioTestCase`
  - [x] Import modes (`--import-mode=importlib|prepend|append`) for `src/` layouts and PEP 420 namespace packages
  - [x] Warnings control (`filterwarnings` config, `-W`, `@pytest.mark.filterwarnings`, `--disable-warnings`, warnings summary)
  - [x] `pytest.register_assert_rewrite(...)`, lazy nested sub-expression capture, and `pytest_assertrepr_compare`
  - [x] Interactive debugging (`--pdb`, `--pdbcls`, `--trace`, `breakpoint()` with TTY passthrough), `-r` summary flags, `--log-cli-level`, and `--show-capture`

</details>

<details>
<summary><strong>v0.1 — Core (Completed)</strong></summary>

- [x] Parallel static AST discovery using Ruff's Python parser + `rayon` with `blake3` cache
- [x] Rust-side Python `assert` rewriting with exact line preservation and rich diffs
- [x] Pytest-compatible CLI flags (`-k`, `-m`, `-x`, `--maxfail`, `-v`/`-q`, `-s`, `-n`, `--collect-only`, `--lf`/`--ff`, `--tb`, `--junitxml`, `--durations`, `--timeout`, `--reruns`) and exit codes (`0`, `1`, `2`, `4`, `5`)
- [x] Config loading from `pyproject.toml`, `pytest.ini`, `tox.ini`, `setup.cfg`, and `kyto.toml`
- [x] Warm Python worker pool over Unix sockets with work-stealing parallelism, timeout kill/respawn, and flaky reruns
- [x] Core pytest semantics: fixtures & `conftest.py` scopes, built-in fixtures, stacked `@parametrize`, `pytest.param`, `pytest_generate_tests`, `skip`/`skipif`/`xfail`, `unittest.TestCase`, and native `async def` tests/fixtures
- [x] Standalone fallback `pytest` shim plus interop with installed `pytest` (7/8/9)

</details>

---

## License

MIT — see [LICENSE](LICENSE) for details.
