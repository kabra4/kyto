# kyto

A fast, pytest-compatible Python test runner powered by Rust.

`kyto` keeps your Python tests in Python while moving the slow machinery around them into a single self-contained Rust binary:

- **Parallel static AST discovery (Rust + Ruff parser + Rayon)** — scans and parses Python test files and `conftest.py` files without importing them, with a `blake3` content-hash cache (`.kyto_cache/`).
- **Rust-side `assert` rewriting** — rewrites Python `assert` statements into zero-double-eval, short-circuit-safe, line-number-preserving checks with lazy nested sub-expression capture, `pytest.register_assert_rewrite(...)` for helper modules, `pytest_assertrepr_compare`, and rich pytest-style diffs (dicts, lists, sets, multiline strings, chained comparisons, calls).
- **Warm Python worker pool (Unix sockets + Windows loopback TCP)** — ships an embedded zero-dependency Python runtime (`worker.py`), separate from `stdin`/`stdout`/`stderr` so output capture and interactive `--pdb`/`--trace`/`breakpoint()` TTY passthrough never interfere with IPC, with authenticated loopback TCP on Windows (`KYTO_IPC=tcp` override on Unix), native `-n auto` parallel work-stealing, per-test `--timeout` watchdogs (kills & respawns hung workers cleanly, pausing automatically inside `pdb`), graceful `Ctrl+C` (`SIGINT`) handling, and `--reruns`.
- **Drop-in pytest interface** — reads `[tool.pytest.ini_options]`, `pytest.ini`, `tox.ini`, `setup.cfg`, and `[tool.kyto]`; matches pytest flags (`-k`, `-m`, `-x`, `--maxfail`, `-v`, `-q`, `-s`, `-r`, `--show-capture`, `--import-mode`, `-W`, `--disable-warnings`, `--pdb`, `--trace`, `--log-cli-level`, `-n`, `--collect-only`, `--lf`, `--ff`, `--tb`, `--junitxml`, `--durations`), exit codes (`0`, `1`, `2`, `4`, `5`), fixtures (including shadowing, dynamic scopes, and scoped parametrized grouping), `conftest.py` scopes, xunit hooks, `@pytest.mark.parametrize`, `skip`/`skipif`/`xfail`, warnings control, `unittest.TestCase`/`IsolatedAsyncioTestCase`, and native `async def` tests/fixtures. Works both alongside installed `pytest` (7/8/9) and standalone via a built-in fallback `pytest` shim.

## Build & Run

```bash
# Build native release binary
cargo build --release
./target/release/kyto -v path/to/tests

# Or build a Python wheel via Maturin and install with uv / pip
uvx maturin build --release --out dist
uv pip install dist/kyto-*.whl
kyto -v path/to/tests
```

### Common commands

```bash
# Run tests sequentially (default, strict pytest parity)
kyto tests/

# Run in parallel across all CPU cores
kyto -n auto tests/

# Fast static AST test collection
kyto --collect-only tests/

# Filter with pytest -k and -m boolean expressions
kyto -m "not slow and (unit or db)" -k "math" tests/

# Stop on first failure / rerun only last failures / failed-first
kyto -x tests/
kyto --lf tests/
kyto --ff tests/

# Built-in timeout watchdog & flaky test retries
kyto --timeout 5 --reruns 2 tests/

# Inspect Rust-rewritten Python assertions
kyto --show-rewrite tests/test_example.py

# JUnit XML & slowest durations
kyto --junitxml report.xml --durations 10 tests/

# Built-in parallel coverage with shard merging & reports
kyto -n auto --cov=mypkg --cov-report=term-missing --cov-report=xml --cov-fail-under=80 tests/

# Built-in pytest-randomly test shuffling & deterministic reseeding
kyto --randomly tests/
kyto --randomly-seed=last tests/

# Import modes, warnings control, summary flags, live logs, and interactive pdb
kyto --import-mode=importlib -W error -ra --log-cli-level=INFO tests/
kyto --pdb --show-capture=log tests/
```

## Architecture

| Module | Role |
|---|---|
| `src/cli.rs` | Pytest-compatible CLI flags, nodeid target parsing, and custom `pytest_addoption` flag passthrough |
| `src/config.rs` | Config discovery & parsing (`pyproject.toml`, `pytest.ini`, `tox.ini`, `setup.cfg`, `kyto.toml`, `.coveragerc`, `pytest-env`) |
| `src/discover.rs` | Parallel static AST test/fixture/mark/parametrize/hook discovery using Ruff's Python parser + Rayon |
| `src/coverage.rs` | Parallel Ruff AST executable-statement analysis, multi-worker shard merging, and `term`/`xml`/`json`/`lcov`/`html` reports |
| `src/expr.rs` | Pytest `-k` and `-m` boolean expression parser & evaluator |
| `src/rewrite.rs` | Rust source-to-source Python `assert` rewriter (exact line preservation) |
| `src/cache.rs` | `.kyto_cache/` management (`blake3` discovery/rewrite cache, `lastfailed.json`, `randomly_seed.txt`) |
| `src/protocol.rs` | Typed JSON-lines IPC protocol between Rust coordinator and Python workers |
| `src/ipc.rs` | Cross-platform IPC transport (Unix domain sockets + authenticated loopback TCP for Windows) |
| `src/worker.rs` | Warm worker pool, IPC server, session & work-stealing schedulers, timeout watchdog & graceful `SIGINT` shutdown |
| `src/reporter.rs` | Streaming colored terminal reporter (including subtests) and JUnit XML generator |
| `src/python/worker.py` | Embedded Python execution engine (fixtures, scopes, core `conftest.py` hooks, `mocker`, `subtests`, `pytest-env`, `pytest-randomly`, PEP 669 coverage tracer, parametrize, marks, async, unittest, assertion diffs, fallback `pytest` shim) |

## Testing & Benchmarks

```bash
# Run Rust unit, integration, and pytest parity tests
cargo test

# Run apples-to-apples benchmark against installed pytest
python3 benches/compare_pytest.py
```

### Measured results (Apple Silicon, Python 3.14.10, pytest 9.0.3 vs release `kyto`)

Both runners executed against the exact same Python 3.14.10 interpreter (collected count parity: `2000 == 2000`):

| Scenario | pytest | kyto | Speedup |
|---|---:|---:|---:|
| Collect 2,000 tests (100 files, cold) | 290.5 ms | 9.5 ms | **30.5x** |
| Collect 2,000 tests (100 files, warm cache) | 290.5 ms | 7.1 ms | **40.9x** |
| Selective `-m needle` (2 of 2,000 tests) | 286.9 ms | 113.5 ms | **2.5x** |
| Run 2,000 fast tests (sequential) | 647.8 ms | 304.7 ms | **2.1x** |
| Run 2,000 fast tests (`kyto -n auto`) | 647.8 ms | 260.8 ms | **2.5x** |
| Run 160 I/O tests (8ms each, `-n auto`) | 1927.0 ms | 369.1 ms | **5.2x** |

## Roadmap

### v0.1 — Core (Done)
- [x] Parallel static AST discovery using Ruff's Python parser + `rayon` with `blake3` cache
- [x] Rust-side Python `assert` rewriting with exact line preservation and rich diffs
- [x] Pytest-compatible CLI flags (`-k`, `-m`, `-x`, `--maxfail`, `-v`/`-q`, `-s`, `-n`, `--collect-only`, `--lf`/`--ff`, `--tb`, `--junitxml`, `--durations`, `--timeout`, `--reruns`) and exit codes (`0`, `1`, `2`, `4`, `5`)
- [x] Config loading from `pyproject.toml`, `pytest.ini`, `tox.ini`, `setup.cfg`, and `kyto.toml`
- [x] Warm Python worker pool over Unix sockets with work-stealing parallelism, timeout kill/respawn, and flaky reruns
- [x] Core pytest semantics: fixtures & `conftest.py` scopes, built-in fixtures (`tmp_path`, `tmpdir`, `capsys`, `capfd`, `monkeypatch`, `caplog`, `recwarn`, `cache`), stacked `@parametrize`, `pytest.param`, `pytest_generate_tests`, `skip`/`skipif`/`xfail`, `unittest.TestCase`, and native `async def` tests/fixtures
- [x] Standalone fallback `pytest` shim plus full interop with installed `pytest` (7/8/9)

### v0.5 — Usable Beta (Done)
- [x] **Distribution & cross-platform**
  - [x] Package prebuilt PyPI wheels via `maturin` (macOS, Linux `manylinux`/`musl`, Windows) for `pip install kyto` / `uv add --dev kyto`
  - [x] Windows IPC transport (authenticated loopback TCP) alongside Unix domain sockets
  - [x] Graceful `Ctrl+C` (`SIGINT`) handling with clean worker shutdown, zero orphaned workers, partial summary output, and exit code `2`
- [x] **Core `conftest.py` hooks & built-in plugins**
  - [x] Support `pytest_addoption`, `pytest_configure`/`pytest_unconfigure`, `pytest_collection_modifyitems`, `pytest_sessionstart`/`pytest_sessionfinish`, and `pytest_runtest_makereport`
  - [x] Coverage integration (`--cov`, `--cov-report`) with shard merging across `-n` parallel workers
  - [x] Built-in `mocker` fixture (`pytest-mock` compatibility), `pytest-env`, `pytest-randomly`, and `pytest-subtests`
- [x] **Pytest semantic parity**
  - [x] Fixture shadowing (`def db(db):` wrapping parent `conftest.py` fixtures)
  - [x] Scoped parametrized fixture grouping to avoid redundant setup/teardown cycles
  - [x] Dynamic fixture scopes (`scope=callable`), xunit module/class hooks, and `unittest.IsolatedAsyncioTestCase`
  - [x] Import modes (`--import-mode=importlib|prepend|append`) for `src/` layouts and namespace packages
  - [x] Warnings control (`filterwarnings` config, `-W error`, `@pytest.mark.filterwarnings`)
  - [x] `pytest.register_assert_rewrite(...)` for helper modules, nested sub-expression capture, and `pytest_assertrepr_compare`
  - [x] Interactive debugging (`--pdb` / `breakpoint()` with TTY passthrough), `-r` summary flags, `--log-cli-level`, and `--show-capture`

### v1.0 — Production Release
- [ ] **Ecosystem parity matrix in CI** — continuous parity testing against 15–20 real open-source Python packages (e.g. `click`, `httpx`, `rich`, `attrs`, `flask`, `jinja2`, `pydantic`, `fastapi`)
- [ ] **Automatic pytest fallback** — detect unsupported third-party plugins (e.g. `pytest-django`, custom `pluggy` plugins) and delegate cleanly to `pytest`
- [ ] **Full async parity** — `pytest-asyncio` / `anyio` loop scopes (`session`/`module`/`class`/`function`) and `asyncio_mode = "auto" | "strict"`
- [ ] **Doctests** — `--doctest-modules` and `--doctest-glob`
- [ ] **Warm `fork()` pre-import pool (Unix)** — import heavy frameworks once in a parent worker and fork children to eliminate N× startup cost under `-n auto`
- [ ] **Incremental affected-test runs (`--affected`)** — combine static import graphs with `git diff` to run only impacted tests
- [ ] **Watch mode (`--watch`)** — sub-100ms edit → re-run loop backed by file watching, import graph filtering, and warm workers


