//! Full async parity: `pytest-asyncio` / `anyio` loop scopes, `asyncio_mode` / `anyio_mode`,
//! contextvars propagation, port fixtures, coexistence, and native plugin support.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use crate::common::{find_pytest_python, kyto_bin, temp_dir};

fn run_kyto(dir: &Path, args: &[&str]) -> (Output, String, String) {
    let out = Command::new(kyto_bin())
        .args(["--no-cache", "--color=no"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("failed to execute kyto");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    (out, stdout, stderr)
}

fn write(dir: &Path, rel: &str, body: &str) {
    let p = dir.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, body).unwrap();
}

#[test]
fn asyncio_mode_strict_auto_cli_override_and_contextvars() {
    let tmp = temp_dir();
    let d = tmp.path();

    // 1. `asyncio_mode = "strict"`:
    //    - `@pytest.mark.asyncio` runs
    //    - unmarked `async def` FAILS with pytest's exact message
    //    - plain `@pytest.fixture async def` ERRORS at setup
    //    - `@pytest.mark.asyncio` on sync test passes with warning
    //    - `@pytest.mark.asyncio` on async generator test xfails
    write(
        d,
        "pyproject.toml",
        "[tool.pytest.ini_options]\nasyncio_mode = \"strict\"\n",
    );
    write(
        d,
        "test_strict.py",
        r#"import asyncio
import pytest

async def test_unmarked_fails():
    await asyncio.sleep(0)

@pytest.mark.asyncio
async def test_marked_passes():
    await asyncio.sleep(0)
    assert asyncio.get_running_loop() is not None

@pytest.fixture
async def plain_async_fx():
    await asyncio.sleep(0)
    return 42

@pytest.mark.asyncio
async def test_plain_fx_errors(plain_async_fx):
    assert plain_async_fx == 42

@pytest.mark.asyncio
def test_sync_marked_warns():
    assert True

@pytest.mark.asyncio
async def test_async_gen_xfails():
    yield 1
"#,
    );

    let (out, so, se) = run_kyto(d, &["-v"]);
    assert_eq!(out.status.code(), Some(1), "STDOUT:\n{so}\nSTDERR:\n{se}");
    assert!(so.contains("kyto test session"), "must run natively:\n{so}");
    assert!(!se.contains("falling back to pytest"), "STDERR:\n{se}");
    assert!(
        so.contains("test_unmarked_fails FAILED")
            && so.contains("async def functions are not natively supported."),
        "STDOUT:\n{so}"
    );
    assert!(so.contains("test_marked_passes PASSED"), "STDOUT:\n{so}");
    assert!(
        so.contains("test_plain_fx_errors ERROR")
            && so.contains("requested an async fixture 'plain_async_fx'"),
        "STDOUT:\n{so}"
    );
    assert!(
        so.contains("test_sync_marked_warns PASSED"),
        "STDOUT:\n{so}"
    );
    assert!(so.contains("test_async_gen_xfails XFAIL"), "STDOUT:\n{so}");
    assert!(
        so.contains("1 failed, 1 error, 2 passed, 1 xfailed"),
        "STDOUT:\n{so}"
    );

    // 2. CLI `--asyncio-mode=auto` overrides config `asyncio_mode = "strict"`:
    //    unmarked async test + plain async fixture both pass, and `-m asyncio` selects unmarked async tests!
    let (out_auto, so_auto, se_auto) = run_kyto(d, &["--asyncio-mode=auto", "-v"]);
    assert_eq!(
        out_auto.status.code(),
        Some(0),
        "STDOUT:\n{so_auto}\nSTDERR:\n{se_auto}"
    );
    assert!(
        so_auto.contains("4 passed, 1 xfailed"),
        "STDOUT:\n{so_auto}"
    );

    // 3. `asyncio_mode = "auto"` + `-m asyncio` selects unmarked async tests and deselects sync tests,
    //    and async fixtures propagate + reset ContextVars cleanly.
    let tmp_auto = temp_dir();
    let da = tmp_auto.path();
    write(
        da,
        "pyproject.toml",
        "[tool.pytest.ini_options]\nasyncio_mode = \"auto\"\n",
    );
    write(
        da,
        "test_auto.py",
        r#"import asyncio
import contextvars
import pytest

CV = contextvars.ContextVar("cv", default="initial")
TEARDOWN_LOG = []

@pytest.fixture
async def cv_agen_fx():
    await asyncio.sleep(0)
    CV.set("from_fixture")
    yield "ready"
    assert CV.get() == "from_fixture"
    TEARDOWN_LOG.append("closed")

async def test_first_sees_cv(cv_agen_fx):
    assert cv_agen_fx == "ready"
    assert CV.get() == "from_fixture"
    CV.set("mutated_in_test")

async def test_second_sees_reset_cv():
    assert CV.get() == "initial"
    assert TEARDOWN_LOG == ["closed"]

def test_sync_not_selected_by_asyncio_mark():
    assert True
"#,
    );

    let (out_m, so_m, se_m) = run_kyto(da, &["-m", "asyncio", "-v"]);
    assert_eq!(
        out_m.status.code(),
        Some(0),
        "STDOUT:\n{so_m}\nSTDERR:\n{se_m}"
    );
    assert!(
        so_m.contains("2 passed, 1 deselected"),
        "expected -m asyncio to select both auto async tests:\n{so_m}"
    );

    // 4. CLI `--asyncio-mode=strict` overrides `pyproject.toml` `asyncio_mode = "auto"`
    let (out_ovr, so_ovr, _) = run_kyto(da, &["--asyncio-mode=strict", "-v"]);
    assert_eq!(out_ovr.status.code(), Some(1), "STDOUT:\n{so_ovr}");
    assert!(
        so_ovr.contains("test_first_sees_cv ERROR")
            && so_ovr.contains("test_second_sees_reset_cv FAILED")
            && so_ovr.contains("test_sync_not_selected_by_asyncio_mark PASSED"),
        "STDOUT:\n{so_ovr}"
    );
}

#[test]
fn asyncio_loop_scopes_debug_policy_ports_and_validation() {
    let tmp = temp_dir();
    let d = tmp.path();

    write(
        d,
        "pyproject.toml",
        r#"[tool.pytest.ini_options]
asyncio_mode = "auto"
asyncio_default_fixture_loop_scope = "fixture-scope"
asyncio_default_test_loop_scope = "module"
asyncio_debug = true
"#,
    );
    write(d, "pkg_a/__init__.py", "");
    write(d, "pkg_b/__init__.py", "");
    write(
        d,
        "conftest.py",
        r#"import asyncio
import pytest

STATE = {"pkg_loops": []}

@pytest.fixture(scope="session")
async def sess_loop():
    loop = asyncio.get_running_loop()
    yield loop

@pytest.fixture(scope="package")
async def pkg_loop():
    loop = asyncio.get_running_loop()
    STATE["pkg_loops"].append(loop)
    yield loop

@pytest.fixture(scope="module")
async def mod_loop():
    yield asyncio.get_running_loop()
"#,
    );
    write(
        d,
        "pkg_a/test_a1.py",
        r#"import asyncio
import pytest

FN_LOOPS = []
MOD_FN_CLS_LOOPS = []
CLS_A_LOOPS = []
CLS_B_LOOPS = []

async def test_default_module_1(mod_loop):
    loop = asyncio.get_running_loop()
    assert loop.get_debug() is True
    assert loop is mod_loop

async def test_default_module_2(mod_loop):
    assert asyncio.get_running_loop() is mod_loop

@pytest.mark.asyncio(loop_scope="function")
async def test_fn_1():
    FN_LOOPS.append(asyncio.get_running_loop())

@pytest.mark.asyncio(loop_scope="function")
async def test_fn_2():
    cur = asyncio.get_running_loop()
    assert cur is not FN_LOOPS[0]
    assert FN_LOOPS[0].is_closed()

@pytest.mark.asyncio(loop_scope="class")
async def test_mod_level_cls_scope_1():
    MOD_FN_CLS_LOOPS.append(asyncio.get_running_loop())

@pytest.mark.asyncio(loop_scope="class")
async def test_mod_level_cls_scope_2():
    cur = asyncio.get_running_loop()
    assert cur is not MOD_FN_CLS_LOOPS[0]
    assert MOD_FN_CLS_LOOPS[0].is_closed()

class TestClassA:
    @pytest.mark.asyncio(loop_scope="class")
    async def test_ca1(self):
        CLS_A_LOOPS.append(asyncio.get_running_loop())

    @pytest.mark.asyncio(loop_scope="class")
    async def test_ca2(self):
        assert asyncio.get_running_loop() is CLS_A_LOOPS[0]

    @staticmethod
    @pytest.mark.asyncio(loop_scope="class")
    async def test_ca3_static():
        assert asyncio.get_running_loop() is CLS_A_LOOPS[0]

class TestClassB:
    @pytest.mark.asyncio(loop_scope="class")
    async def test_cb1(self):
        cur = asyncio.get_running_loop()
        CLS_B_LOOPS.append(cur)
        assert cur is not CLS_A_LOOPS[0]
        assert CLS_A_LOOPS[0].is_closed()

@pytest.mark.asyncio(loop_scope="package")
async def test_pkg_a1(pkg_loop):
    assert asyncio.get_running_loop() is pkg_loop

@pytest.mark.asyncio(loop_scope="session")
async def test_sess_a1(sess_loop):
    assert asyncio.get_running_loop() is sess_loop

@pytest.mark.asyncio(scope="module")
async def test_deprecated_scope_alias(mod_loop):
    assert asyncio.get_running_loop() is mod_loop

async def test_unused_ports(unused_tcp_port, unused_udp_port, unused_tcp_port_factory, unused_udp_port_factory):
    assert unused_tcp_port > 0
    assert unused_udp_port > 0
    assert unused_tcp_port_factory() != unused_tcp_port_factory()
    assert unused_udp_port_factory() != unused_udp_port_factory()
"#,
    );
    write(
        d,
        "pkg_a/test_a2.py",
        r#"import asyncio
import pytest

@pytest.mark.asyncio(loop_scope="package")
async def test_pkg_a2(pkg_loop):
    assert asyncio.get_running_loop() is pkg_loop

@pytest.mark.asyncio(loop_scope="session")
async def test_sess_a2(sess_loop):
    assert asyncio.get_running_loop() is sess_loop
"#,
    );
    write(
        d,
        "pkg_b/test_b1.py",
        r#"import asyncio
import pytest
from conftest import STATE

@pytest.mark.asyncio(loop_scope="package")
async def test_pkg_b1(pkg_loop):
    assert asyncio.get_running_loop() is pkg_loop
    assert len(STATE["pkg_loops"]) == 2
    assert STATE["pkg_loops"][0] is not STATE["pkg_loops"][1]
    assert STATE["pkg_loops"][0].is_closed()

@pytest.mark.asyncio(loop_scope="session")
async def test_sess_b1(sess_loop):
    assert asyncio.get_running_loop() is sess_loop
"#,
    );

    let (out, so, se) = run_kyto(d, &["-v"]);
    assert_eq!(out.status.code(), Some(0), "STDOUT:\n{so}\nSTDERR:\n{se}");
    assert!(so.contains("18 passed"), "STDOUT:\n{so}");

    // ScopeMismatch: `asyncio_default_fixture_loop_scope = "function"` with a `scope="module"` async fixture!
    let tmp_sm = temp_dir();
    let dsm = tmp_sm.path();
    write(
        dsm,
        "pyproject.toml",
        "[tool.pytest.ini_options]\nasyncio_mode = \"auto\"\nasyncio_default_fixture_loop_scope = \"function\"\n",
    );
    write(
        dsm,
        "test_sm.py",
        r#"import asyncio, pytest

@pytest.fixture(scope="module")
async def mod_fx():
    await asyncio.sleep(0)
    return 1

async def test_mismatch(mod_fx):
    assert mod_fx == 1
"#,
    );
    let (out_sm, so_sm, _) = run_kyto(dsm, &["-v"]);
    assert_eq!(out_sm.status.code(), Some(1), "STDOUT:\n{so_sm}");
    assert!(
        so_sm.contains("ScopeMismatch") && so_sm.contains("1 error"),
        "STDOUT:\n{so_sm}"
    );

    // Parametrized custom `event_loop_policy` fixture
    let tmp_pol = temp_dir();
    let dpol = tmp_pol.path();
    write(
        dpol,
        "conftest.py",
        r#"import asyncio, warnings, pytest

class PolA(asyncio.DefaultEventLoopPolicy):
    tag = "A"

class PolB(asyncio.DefaultEventLoopPolicy):
    tag = "B"

@pytest.fixture(scope="session", params=[PolA(), PolB()], ids=["polA", "polB"])
def event_loop_policy(request):
    return request.param
"#,
    );
    write(
        dpol,
        "test_pol.py",
        r#"import asyncio, warnings, pytest

SEEN = []

@pytest.mark.asyncio
async def test_policy():
    with warnings.catch_warnings():
        warnings.simplefilter("ignore", DeprecationWarning)
        pol = asyncio.get_event_loop_policy()
    SEEN.append(pol.tag)
    assert pol.tag in ("A", "B")
"#,
    );
    let (out_pol, so_pol, se_pol) = run_kyto(dpol, &["-v"]);
    assert_eq!(
        out_pol.status.code(),
        Some(0),
        "STDOUT:\n{so_pol}\nSTDERR:\n{se_pol}"
    );
    assert!(
        so_pol.contains("test_policy[polA] PASSED") && so_pol.contains("test_policy[polB] PASSED"),
        "STDOUT:\n{so_pol}"
    );

    // Invalid CLI/config values return exit code 4 (USAGE_ERROR)
    let (out_bad_cli, _, se_bad_cli) = run_kyto(d, &["--asyncio-mode=bogus"]);
    assert_eq!(out_bad_cli.status.code(), Some(4), "STDERR:\n{se_bad_cli}");
    assert!(
        se_bad_cli.contains("not a valid asyncio_mode"),
        "STDERR:\n{se_bad_cli}"
    );

    let (out_bad_anyio, _, se_bad_anyio) = run_kyto(d, &["--anyio-mode=bogus"]);
    assert_eq!(
        out_bad_anyio.status.code(),
        Some(4),
        "STDERR:\n{se_bad_anyio}"
    );
    assert!(
        se_bad_anyio.contains("not a valid anyio_mode"),
        "STDERR:\n{se_bad_anyio}"
    );

    let tmp_bad_cfg = temp_dir();
    write(
        tmp_bad_cfg.path(),
        "pyproject.toml",
        "[tool.pytest.ini_options]\nasyncio_default_test_loop_scope = \"bogus\"\n",
    );
    write(tmp_bad_cfg.path(), "test_x.py", "def test_x(): pass\n");
    let (out_bad_cfg, _, se_bad_cfg) = run_kyto(tmp_bad_cfg.path(), &[]);
    assert_eq!(out_bad_cfg.status.code(), Some(4), "STDERR:\n{se_bad_cfg}");
    assert!(
        se_bad_cfg.contains("not a valid asyncio_default_test_loop_scope"),
        "STDERR:\n{se_bad_cfg}"
    );

    // Invalid `@pytest.mark.asyncio(loop_scope="bogus")` fails collection cleanly
    let tmp_bad_mk = temp_dir();
    write(
        tmp_bad_mk.path(),
        "test_bad_mk.py",
        "import pytest\n\n@pytest.mark.asyncio(loop_scope='bogus')\nasync def test_x():\n    pass\n",
    );
    let (out_bad_mk, so_bad_mk, _) = run_kyto(tmp_bad_mk.path(), &[]);
    assert_ne!(out_bad_mk.status.code(), Some(0));
    assert!(
        so_bad_mk.contains("unexpected loop scope value 'bogus'"),
        "STDOUT:\n{so_bad_mk}"
    );
}

#[test]
fn anyio_modes_leases_backends_ports_and_coexistence() {
    let tmp = temp_dir();
    let d = tmp.path();

    // 1. Standalone AnyIO tests (no external `anyio` package required!):
    //    - `@pytest.mark.anyio` parametrizes `anyio_backend`
    //    - module-scoped async fixture holds the runner lease across tests in module
    //    - function-scoped tests without a higher-scoped async fixture get fresh loops
    //    - `anyio_backend_name`, `anyio_backend_options`, `free_tcp_port`, `free_udp_port`
    //    - `pytestmark = pytest.mark.anyio` leaves sync tests untouched
    //    - re-entrant `request.getfixturevalue` on async fixture raises RuntimeError
    //    - unmarked `async def` FAILS in strict mode when anyio is active
    write(
        d,
        "test_anyio_default.py",
        r#"import asyncio
import pytest

@pytest.fixture(scope="module", params=["asyncio"])
def anyio_backend(request):
    return request.param

FN_LOOPS = []
MOD_LOOPS = []

@pytest.mark.anyio
async def test_func_isolated_1(anyio_backend_name, anyio_backend_options):
    assert anyio_backend_name == "asyncio"
    assert anyio_backend_options == {}
    FN_LOOPS.append(asyncio.get_running_loop())

@pytest.mark.anyio
async def test_func_isolated_2():
    cur = asyncio.get_running_loop()
    assert cur is not FN_LOOPS[0]
    assert FN_LOOPS[0].is_closed()

@pytest.fixture(scope="module")
async def mod_shared_loop():
    loop = asyncio.get_running_loop()
    yield loop

@pytest.mark.anyio
async def test_mod_lease_1(mod_shared_loop):
    loop = asyncio.get_running_loop()
    assert loop is mod_shared_loop
    MOD_LOOPS.append(loop)

@pytest.mark.anyio
async def test_mod_lease_2(mod_shared_loop):
    assert asyncio.get_running_loop() is mod_shared_loop
    assert asyncio.get_running_loop() is MOD_LOOPS[0]

@pytest.mark.anyio
@pytest.mark.parametrize("n", [1, 2])
async def test_anyio_param(n, anyio_backend_name):
    assert n in (1, 2)
    assert anyio_backend_name == "asyncio"

@pytest.fixture
async def inner_async_fx():
    await asyncio.sleep(0)
    return 1

@pytest.mark.anyio
async def test_reentrant_raises(request):
    with pytest.raises(RuntimeError, match="already running"):
        request.getfixturevalue("inner_async_fx")

@pytest.mark.anyio
async def test_free_ports(free_tcp_port, free_udp_port, free_tcp_port_factory, free_udp_port_factory):
    assert free_tcp_port > 0
    assert free_udp_port > 0
    assert free_tcp_port_factory() != free_tcp_port_factory()
    assert free_udp_port_factory() != free_udp_port_factory()

@pytest.mark.anyio
def test_sync_with_anyio_mark():
    assert True

async def test_unmarked_fails_when_anyio_active():
    await asyncio.sleep(0)
"#,
    );

    let (out, so, se) = run_kyto(d, &["--strict-markers", "-v"]);
    assert_eq!(out.status.code(), Some(1), "STDOUT:\n{so}\nSTDERR:\n{se}");
    assert!(
        so.contains("test_anyio_param[asyncio-1] PASSED"),
        "STDOUT:\n{so}"
    );
    assert!(
        so.contains("test_anyio_param[asyncio-2] PASSED"),
        "STDOUT:\n{so}"
    );
    assert!(
        so.contains("test_sync_with_anyio_mark PASSED"),
        "STDOUT:\n{so}"
    );
    assert!(
        so.contains("test_unmarked_fails_when_anyio_active FAILED")
            && so.contains("async def functions are not natively supported."),
        "STDOUT:\n{so}"
    );
    assert!(so.contains("1 failed, 9 passed"), "STDOUT:\n{so}");

    // `--collect-only -q` expands `[asyncio]` nodeids accurately!
    let (out_co, so_co, se_co) = run_kyto(d, &["--collect-only", "-q"]);
    assert_eq!(
        out_co.status.code(),
        Some(0),
        "STDOUT:\n{so_co}\nSTDERR:\n{se_co}"
    );
    assert!(
        so_co.contains("test_anyio_default.py::test_anyio_param[asyncio-1]")
            && so_co.contains("test_anyio_default.py::test_anyio_param[asyncio-2]")
            && so_co.contains("test_anyio_default.py::test_sync_with_anyio_mark\n"),
        "STDOUT:\n{so_co}"
    );

    // 2. Custom session-scoped `anyio_backend` returning `("asyncio", {"debug": True})` + `anyio_mode = "auto"`
    let tmp_auto = temp_dir();
    let da = tmp_auto.path();
    write(
        da,
        "pyproject.toml",
        "[tool.pytest.ini_options]\nanyio_mode = \"auto\"\n",
    );
    write(
        da,
        "conftest.py",
        r#"import asyncio
import pytest

@pytest.fixture(scope="session")
def anyio_backend():
    return ("asyncio", {"debug": True})

@pytest.fixture(scope="session")
async def sess_anyio_loop():
    yield asyncio.get_running_loop()
"#,
    );
    write(
        da,
        "test_m1.py",
        r#"import asyncio

async def test_m1(sess_anyio_loop, anyio_backend_name, anyio_backend_options):
    assert anyio_backend_name == "asyncio"
    assert anyio_backend_options == {"debug": True}
    loop = asyncio.get_running_loop()
    assert loop.get_debug() is True
    assert loop is sess_anyio_loop
"#,
    );
    write(
        da,
        "test_m2.py",
        r#"import asyncio

async def test_m2(sess_anyio_loop):
    assert asyncio.get_running_loop() is sess_anyio_loop
"#,
    );
    let (out_a, so_a, se_a) = run_kyto(da, &["-v"]);
    assert_eq!(
        out_a.status.code(),
        Some(0),
        "STDOUT:\n{so_a}\nSTDERR:\n{se_a}"
    );
    assert!(so_a.contains("2 passed"), "STDOUT:\n{so_a}");

    // 3. Coexistence + `-p no:asyncio` / `-p no:anyio` + dynamic `item.add_marker(pytest.mark.anyio)`
    let tmp_co = temp_dir();
    let dco = tmp_co.path();
    write(
        dco,
        "pyproject.toml",
        "[tool.pytest.ini_options]\nasyncio_mode = \"strict\"\n",
    );
    write(
        dco,
        "conftest.py",
        r#"import inspect, pytest

@pytest.fixture(scope="module", params=["asyncio"])
def anyio_backend(request):
    return request.param

def pytest_collection_modifyitems(items):
    for item in items:
        if inspect.iscoroutinefunction(item.function) and "dyn_anyio" in item.name:
            item.add_marker(pytest.mark.anyio)
"#,
    );
    write(
        dco,
        "test_coexist.py",
        r#"import asyncio, pytest

@pytest.mark.asyncio
async def test_asyncio_only():
    await asyncio.sleep(0)

async def test_dyn_anyio(anyio_backend_name):
    await asyncio.sleep(0)
    assert anyio_backend_name == "asyncio"
"#,
    );
    let (out_coex, so_coex, se_coex) = run_kyto(dco, &["--strict-markers", "-v"]);
    assert_eq!(
        out_coex.status.code(),
        Some(0),
        "STDOUT:\n{so_coex}\nSTDERR:\n{se_coex}"
    );
    assert!(
        so_coex.contains("test_asyncio_only PASSED")
            && so_coex.contains("test_dyn_anyio[asyncio] PASSED"),
        "STDOUT:\n{so_coex}"
    );

    // `-p no:asyncio` disables pytest-asyncio while leaving anyio active
    let (out_no_a, so_no_a, _) = run_kyto(dco, &["-p", "no:asyncio", "-v"]);
    assert_eq!(out_no_a.status.code(), Some(1), "STDOUT:\n{so_no_a}");
    assert!(
        so_no_a.contains("test_asyncio_only FAILED")
            && so_no_a.contains("test_dyn_anyio[asyncio] PASSED"),
        "STDOUT:\n{so_no_a}"
    );

    // 4. Built-in default `anyio_backend` (no user override) works across all available backends
    let tmp_def = temp_dir();
    write(
        tmp_def.path(),
        "test_default_backends.py",
        r#"import pytest

@pytest.mark.anyio
async def test_default_backend(anyio_backend_name, anyio_backend_options):
    assert anyio_backend_name in ("asyncio", "trio")
    assert anyio_backend_options == {}
"#,
    );
    let (out_def, so_def, se_def) = run_kyto(tmp_def.path(), &["-v"]);
    assert_eq!(
        out_def.status.code(),
        Some(0),
        "STDOUT:\n{so_def}\nSTDERR:\n{se_def}"
    );
    assert!(
        so_def.contains("test_default_backend[asyncio] PASSED"),
        "STDOUT:\n{so_def}"
    );
}

#[test]
fn async_plugins_are_native_in_doctor_fallback_and_parallel_runs() {
    let tmp = temp_dir();
    let site = tmp.path().join("fake_site");
    let proj = tmp.path().join("proj");
    fs::create_dir_all(&site).unwrap();
    fs::create_dir_all(&proj).unwrap();

    // Synthetic installed `pytest-asyncio` and `anyio` pytest11 entry points
    for (dist, ep, val) in [
        (
            "pytest_asyncio-1.5.0.dist-info",
            "asyncio",
            "pytest_asyncio.plugin",
        ),
        ("anyio-4.16.0.dist-info", "anyio", "anyio.pytest_plugin"),
    ] {
        let di = site.join(dist);
        fs::create_dir_all(&di).unwrap();
        fs::write(
            di.join("entry_points.txt"),
            format!("[pytest11]\n{ep} = {val}\n"),
        )
        .unwrap();
    }

    write(
        &proj,
        "pyproject.toml",
        r#"[tool.pytest.ini_options]
required_plugins = ["pytest-asyncio>=0.24", "anyio>=4.0"]
asyncio_mode = "auto"
asyncio_default_fixture_loop_scope = "module"
asyncio_default_test_loop_scope = "module"
"#,
    );
    write(
        &proj,
        "conftest.py",
        r#"import pytest

@pytest.fixture
def anyio_backend():
    return "asyncio"
"#,
    );
    for idx in 0..4 {
        write(
            &proj,
            &format!("test_mod_{idx}.py"),
            r#"import asyncio, pytest

@pytest.fixture(scope="module")
async def mloop():
    yield asyncio.get_running_loop()

async def test_a(mloop):
    assert asyncio.get_running_loop() is mloop

@pytest.mark.anyio
async def test_b(anyio_backend_name):
    assert anyio_backend_name == "asyncio"
"#,
        );
    }

    // `kyto doctor` reports native with both plugins built into kyto!
    let doc = Command::new(kyto_bin())
        .args([
            "doctor",
            "--no-cache",
            "--asyncio-mode=auto",
            "--anyio-mode=strict",
        ])
        .arg(&proj)
        .env("PYTHONPATH", &site)
        .env_remove("PYTEST_DISABLE_PLUGIN_AUTOLOAD")
        .output()
        .unwrap();
    let dso = String::from_utf8_lossy(&doc.stdout);
    let dse = String::from_utf8_lossy(&doc.stderr);
    assert_eq!(doc.status.code(), Some(0), "STDOUT:\n{dso}\nSTDERR:\n{dse}");
    assert!(dso.contains("runs natively with kyto"), "{dso}");
    assert!(
        dso.contains("built into kyto"),
        "expected pytest-asyncio & anyio to show as built into kyto:\n{dso}"
    );

    // Parallel `-n 2` run executes natively without fallback!
    let par = Command::new(kyto_bin())
        .args(["-n", "2", "--no-cache", "--color=no"])
        .arg(&proj)
        .env("PYTHONPATH", &site)
        .env_remove("PYTEST_DISABLE_PLUGIN_AUTOLOAD")
        .output()
        .unwrap();
    let pso = String::from_utf8_lossy(&par.stdout);
    let pse = String::from_utf8_lossy(&par.stderr);
    assert_eq!(par.status.code(), Some(0), "STDOUT:\n{pso}\nSTDERR:\n{pse}");
    assert!(pso.contains("kyto test session"), "STDOUT:\n{pso}");
    assert!(!pse.contains("falling back to pytest"), "STDERR:\n{pse}");
    assert!(pso.contains("8 passed"), "STDOUT:\n{pso}");
}

#[test]
fn async_verify_parity_with_installed_pytest_if_available() {
    let Some(py_exe) = find_pytest_python() else {
        return;
    };

    // Check which async plugins are installed in `py_exe`
    let has_anyio = Command::new(&py_exe)
        .args(["-c", "import anyio"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    let has_asyncio = Command::new(&py_exe)
        .args(["-c", "import pytest_asyncio"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);

    if has_anyio {
        let tmp = temp_dir();
        let d = tmp.path();
        write(
            d,
            "test_anyio_verify.py",
            r#"import asyncio, anyio, pytest

@pytest.fixture(scope="module")
async def mod_tg():
    async with anyio.create_task_group() as tg:
        yield tg

@pytest.mark.anyio
async def test_anyio_tg(mod_tg, anyio_backend_name):
    seen = []
    async def work():
        await anyio.sleep(0)
        seen.append(anyio_backend_name)
    mod_tg.start_soon(work)
    await anyio.sleep(0.01)
    assert seen == [anyio_backend_name]

@pytest.mark.anyio
@pytest.mark.parametrize("v", [10, 20])
async def test_anyio_param(v, anyio_backend_name):
    await anyio.sleep(0)
    assert v in (10, 20)

async def test_unmarked_fails_same_as_pytest():
    await asyncio.sleep(0)
"#,
        );
        let out = Command::new(kyto_bin())
            .args(["--verify", "--no-cache", "--python", &py_exe])
            .arg(d)
            .output()
            .unwrap();
        let so = String::from_utf8_lossy(&out.stdout);
        let se = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(0),
            "kyto --verify mismatch against installed pytest+anyio:\nSTDOUT:\n{so}\nSTDERR:\n{se}"
        );
        assert!(so.contains("test outcomes match"), "STDOUT:\n{so}");
    }

    if has_asyncio {
        let tmp = temp_dir();
        let d = tmp.path();
        write(
            d,
            "pyproject.toml",
            "[tool.pytest.ini_options]\nasyncio_mode = \"auto\"\nasyncio_default_test_loop_scope = \"module\"\n",
        );
        write(
            d,
            "test_asyncio_verify.py",
            r#"import asyncio, pytest

LOOPS = []

async def test_m1():
    LOOPS.append(asyncio.get_running_loop())

async def test_m2():
    assert asyncio.get_running_loop() is LOOPS[0]

@pytest.mark.asyncio(loop_scope="function")
async def test_f():
    assert asyncio.get_running_loop() is not LOOPS[0]
"#,
        );
        let out = Command::new(kyto_bin())
            .args(["--verify", "--no-cache", "--python", &py_exe])
            .arg(d)
            .output()
            .unwrap();
        let so = String::from_utf8_lossy(&out.stdout);
        let se = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(0),
            "kyto --verify mismatch against installed pytest+pytest-asyncio:\nSTDOUT:\n{so}\nSTDERR:\n{se}"
        );
        assert!(so.contains("all 3 test outcomes match"), "STDOUT:\n{so}");
    }
}
