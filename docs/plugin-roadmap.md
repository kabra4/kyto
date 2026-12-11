# Plugin Roadmap

Audit of test plugins (`pytest` built-in and third-party `pytest11` entry points) used by 10 of the largest Python repositories that `kyto` does not natively support yet.

> **Currently supported natively** (see `src/fallback/plugins.rs`): `pytest-xdist`, `pytest-cov`, `pytest-mock`, `pytest-timeout`, `pytest-rerunfailures`, `pytest-randomly`, `pytest-random-order`, `pytest-env`, `pytest-dotenv`, `pytest-subtests`, `pytest-asyncio`, `anyio`, `pytest-django`, `pytest-sugar`, `pytest-rich`, `pytest-github-actions-annotate-failures`, `pytest-shard`, `pytest-fail-slow`, `pytest-recording`, `pytest-vcr`, `pytest-responses`, `requests-mock`, `respx`, `time-machine`, `pytest-freezer`, `pytest-freezegun`, `pytest-socket`, `pytest-testmon`, and `hypothesis`.

---

## 1. Audited Projects (10 Major Python Repos)

| Project | Unsupported `pytest` / `pytest11` Plugins Used |
|---|---|
| **huggingface/transformers** | `doctest` (built-in, `--doctest-glob`), `pytest-order`, `pytest-random-order`, `pytest-rich` |
| **langchain-ai/langchain** | `syrupy`, `pytest-socket`, `pytest-codspeed`, `pytest-benchmark`, `responses`, `requests-mock`, `pytest-dotenv` |
| **pytorch/pytorch** | `hypothesis`, `pytest-flakefinder`, `pytest-cpp`, `xdoctest` *(also references `pytest-shard` via `-p no:pytest-shard`)* |
| **fastapi/fastapi** | `inline-snapshot`, `pytest-codspeed`, `pytest-sugar` |
| **home-assistant/core** | `syrupy`, `pytest-socket`, `pytest-codspeed`, `pytest-sugar`, `pytest-aiohttp`, `pytest-freezer`, `pytest-unordered`, `pytest-picked`, `pytest-github-actions-annotate-failures`, `requests-mock`, `respx` |
| **scikit-learn/scikit-learn** | `doctest` (built-in, `--doctest-modules`), `scipy-doctest`, `pytest-run-parallel` |
| **scrapy/scrapy** | `pytest-twisted`, `pytest-codspeed`, `pytest-mypy-testing` |
| **vllm-project/vllm** | `hypothesis`, `pytest-forked`, `pytest-shard`, `responses` |
| **pandas-dev/pandas** | `doctest` (built-in, `--doctest-modules` / `doctest_namespace`), `pytest-cython`, `pytest-localserver`, `pytest-qt` |
| **getsentry/sentry** | `pytest-django`, `time-machine`, `responses`, `pytest-json-report`, `pytest-fail-slow`, `pytest-sentry` |

*Note: Regular test helper libraries that do not register `pytest11` entry points (e.g., `dirty-equals`, standalone `freezegun`, `vcrpy`, `blockbuster`, `expecttest`, `pytest-watcher`) are omitted.*

---

## 2. Prioritized Roadmap

### High Priority — Highest ROI & Quick Native Wins

- [x] **Built-in `doctest`** (`transformers`, `scikit-learn`, `pandas`) — `--doctest-modules`, `--doctest-glob`, `--doctest-report`, `--doctest-ignore-import-errors`, `--doctest-continue-on-failure`, `doctest_optionflags`, `doctest_encoding`, `doctest_namespace`, `getfixture`.
- [x] **Cosmetic terminal reporters** (`fastapi`, `home-assistant`, `transformers`) — `pytest-sugar` and `pytest-rich` run natively with kyto's own reporter (their flags are accepted; `--rich-capture` falls back). `pytest-github-actions-annotate-failures` is native: `::error` / `::warning` workflow commands, `PYTEST_RUN_PATH`, `GITHUB_WORKSPACE`, `--exclude-warning-annotations`.
- [x] **`pytest-socket`** (`langchain`, `home-assistant`) — Built in: `--disable-socket`, `--force-enable-socket`, `--allow-hosts` (hosts, IPs and CIDR ranges), `--allow-unix-socket`, the `enable_socket` / `disable_socket` / `allow_hosts` marks, the `socket_enabled` / `socket_disabled` fixtures, and conftest calls into `pytest_socket`. The installed plugin's functions do the blocking.
- [ ] **Rust scheduler / runner / reporter plugins**:
  - [x] **`pytest-shard`** (`vllm`, `pytorch`) — `--shard-id` / `--num-shards` CI splitting. Built in, from the CLI and `addopts`, with the plugin's sha256 split, applied before `-k` / `-m` / `--deselect` as in pytest.
  - [x] **`pytest-split`** — Duration-balanced CI groups with `--splits` / `--group`, `duration_based_chunks` and `least_duration`, compatible duration files, and `--store-durations` / `--clean-durations` (including parallel runs).
  - [ ] **`pytest-order`** (`transformers`) — `@pytest.mark.order(...)` item ordering.
  - [x] **`pytest-random-order`** (`transformers`) — Built in: `--random-order`, `--random-order-bucket` (all 7 buckets), `--random-order-seed`, `@pytest.mark.random_order(disabled=True)`, header lines; the same seed gives the plugin's order. With `--randomly` on too, random-order shuffles after it (as in pytest).
  - [x] **`pytest-dotenv`** (`langchain`) — `.env` loading alongside `pytest-env`: `env_files` (searched upward from the cwd), `env_override_existing_values`, `--envfile`, python-dotenv parsing and `${VAR:-default}` interpolation.
  - [x] **`pytest-fail-slow`** (`sentry`) — Fail tests exceeding a duration threshold: `--fail-slow`, `--fail-slow-setup`, `@pytest.mark.fail_slow` / `fail_slow_setup`.
  - [ ] **`pytest-json-report`** (`sentry`) — Structured JSON test report output.
  - [ ] **`pytest-flakefinder`** (`pytorch`) — Repeat tests N times to detect flakes.
  - [ ] **`pytest-picked`** (`home-assistant`) — Run tests for git-modified files (aligns with planned `--affected`).
  - [ ] **`pytest-forked`** (`vllm`) — Per-test subprocess isolation (`--forked`).
- [x] **HTTP & time mocking plugins**:
  - [x] **`pytest-recording`** / **`pytest-vcr`** — VCR.py cassettes from `@pytest.mark.vcr` (vcrpy records and replays), their fixtures, flags and marks, `pytest_recording_configure`, and `--block-network` / `block_network` socket and pycurl blocking.
  - [x] **`responses`** (`langchain`, `vllm`, `sentry`) — pytest-responses: every test runs under `responses` unless marked `withoutresponses`; `responses` fixture.
  - [x] **`requests-mock`** (`langchain`, `home-assistant`) — `requests_mock` fixture, `requests_mock_case_sensitive` ini.
  - [x] **`respx`** (`home-assistant`) — `respx_mock` fixture configured by the `respx` mark.
  - [x] **`time-machine`** (`sentry`) — `time_machine` fixture and mark.
  - [x] **`pytest-freezer`** (`home-assistant`) — `freezer` fixture and `freeze_time` mark; `pytest-freezegun` too. Frozen clocks don't reach kyto's test timing.

### Medium Priority — High Ecosystem Demand, Larger Effort

- [ ] **Snapshot testing**: **`syrupy`** (`langchain`, `home-assistant`) and **`inline-snapshot`** (`fastapi`) — Custom snapshot storage/assertion hooks and `--snapshot-update` / `--inline-snapshot`.
- [ ] **Benchmarking**: **`pytest-codspeed`** (`langchain`, `fastapi`, `home-assistant`, `scrapy`) and **`pytest-benchmark`** (`langchain`) — Even supporting disabled/non-benchmark runs (`--benchmark-disable` / no `--codspeed`) avoids unnecessary fallback during normal test runs.
- [x] **`hypothesis`** (`pytorch`, `vllm`) — Property-based testing: `@given` tests and their `hypothesis` mark, `--hypothesis-*` flags (CLI and addopts), the function-scoped fixture health check, per-parametrization database keys, the `Hypothesis` report section, statistics (terminal summary and JUnit) and the failing-examples patch. Several distinct bugs show as one failure (kyto doesn't render exception groups).
- [x] **`pytest-django`** (`sentry`) — Built in: settings setup (`--ds`, `--dc`, ini keys, `django_find_project`), test DB lifecycle (`--reuse-db`, `--create-db`, `--nomigrations`, per-worker names under `-n`), DB access blocking, `django_db` / `urls` / `django_isolate_apps` / `ignore_template_errors` marks, all fixtures, Django `TestCase` classes and `@tag` marks, and the `pytest_django` import API.
- [ ] **`pytest-run-parallel`** (`scikit-learn`) — Free-threaded Python concurrency testing (`--parallel-threads`, `thread_unsafe_fixtures`).
- [ ] **`pytest-unordered`** (`home-assistant`) — Order-insensitive collection assertions (`pytest_assertrepr_compare`).

### Low Priority — Specialized / Keep on Automatic Pytest Fallback

- [ ] **`pytest-twisted`** (`scrapy`) — Twisted reactor lifecycle
- [ ] **`pytest-aiohttp`** (`home-assistant`) — `aiohttp` client/server fixtures
- [ ] **`pytest-localserver`** (`pandas`) — Local HTTP/SMTP test server fixtures
- [ ] **`pytest-qt`** (`pandas`) — Qt event loop / GUI testing
- [ ] **`pytest-cpp`** (`pytorch`) — C++ test collection
- [ ] **`pytest-cython`** (`pandas`), **`scipy-doctest`** (`scikit-learn`), **`xdoctest`** (`pytorch`) — Specialized doctest runners
- [ ] **`pytest-mypy-testing`** (`scrapy`) — Mypy assertion testing
- [ ] **`pytest-sentry`** (`sentry`) — Sentry APM telemetry for test runs

---

## 3. Interim `DORMANT_PLUGINS` Quick Wins

Before implementing these natively, adding them to `DORMANT_PLUGINS` in `src/fallback/plugins.rs` prevents unnecessary fallback when they are installed in a test environment but unused during a given run:

- [x] **`pytest-freezer`** — now built in (see above).
- [x] **`requests-mock`** — now built in, with `responses` and `respx` (see above).
- [ ] **`pytest-codspeed`** (dormant unless `--codspeed` or `benchmark` fixture is used)
