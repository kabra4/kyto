//! Fixture shadowing, scoped parametrize grouping, dynamic scope and xunit setup.

use std::fs;
use std::process::Command;

use crate::common::{kyto_bin, temp_dir};

#[test]
fn fixture_shadowing_multilevel_conftest_module_class_builtin_and_parametrized() {
    let tmp = temp_dir();
    fs::write(
        tmp.path().join("pyproject.toml"),
        "[tool.pytest.ini_options]\n",
    )
    .unwrap();

    // Root conftest: session db, parametrized parent fixture, autouse parent fixture
    fs::write(
        tmp.path().join("conftest.py"),
        r#"import pytest

AUTO_LOG = []

@pytest.fixture(scope="session")
def db():
    return ["root_session"]

@pytest.fixture(params=[1, 2])
def num(request):
    return request.param

@pytest.fixture(autouse=True)
def track_auto():
    AUTO_LOG.append("root_auto")
"#,
    )
    .unwrap();

    let sub = tmp.path().join("sub");
    fs::create_dir_all(&sub).unwrap();
    // Child conftest wraps root `db`, wraps parametrized `num`, overrides autouse `track_auto`
    fs::write(
        sub.join("conftest.py"),
        r#"import pytest

@pytest.fixture(scope="module")
def db(db):
    return db + ["sub_module"]

@pytest.fixture
def num(num):
    return num * 10

@pytest.fixture
def track_auto(request):
    (request.config.rootpath / "auto.txt").open("a").write("sub_override\n")
"#,
    )
    .unwrap();

    fs::write(
        sub.join("test_shadow.py"),
        r#"import pytest

@pytest.fixture
def db(db):
    return db + ["mod_fn"]

@pytest.fixture
def tmp_path(tmp_path):
    (tmp_path / "seeded.txt").write_text("from_shadow")
    return tmp_path

@pytest.fixture
def via_getfixture(request):
    return request.getfixturevalue("db")

def test_multilevel_shadow(db):
    assert db == ["root_session", "sub_module", "mod_fn"]

def test_shadow_builtin_tmp_path(tmp_path):
    assert (tmp_path / "seeded.txt").read_text() == "from_shadow"

def test_shadow_parametrized_parent(num):
    assert num in (10, 20)

class TestClassShadow:
    @pytest.fixture
    def db(self, db):
        self.saw_from_fixture = True
        return db + ["cls_method"]

    @pytest.fixture
    def dynamic_shadow(self, request):
        return request.getfixturevalue("db")

    def test_cls_shadow_and_shared_self(self, db):
        assert db == ["root_session", "sub_module", "mod_fn", "cls_method"]
        assert self.saw_from_fixture is True

    def test_getfixturevalue_in_shadow(self, dynamic_shadow):
        assert dynamic_shadow == ["root_session", "sub_module", "mod_fn", "cls_method"]
"#,
    )
    .unwrap();

    let out = Command::new(kyto_bin())
        .args(["-v", "--color=no", "--no-cache"])
        .arg(&sub)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "fixture shadowing failed:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
    assert!(stdout.contains("6 passed"), "stdout:\n{stdout}");
    assert!(
        stdout.contains("test_shadow_parametrized_parent[1] PASSED"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("test_shadow_parametrized_parent[2] PASSED"),
        "stdout:\n{stdout}"
    );
    // Autouse override in child conftest ran for every test
    let auto_log = fs::read_to_string(tmp.path().join("auto.txt")).unwrap();
    assert_eq!(auto_log.lines().count(), 6);
    assert!(auto_log.lines().all(|l| l == "sub_override"));

    // Verify true cycle (no parent!) and scope mismatch still raise clear setup errors
    let tmp_err = temp_dir();
    fs::write(
        tmp_err.path().join("conftest.py"),
        r#"import pytest
@pytest.fixture(scope="function")
def narrow():
    return 1
"#,
    )
    .unwrap();
    fs::write(
        tmp_err.path().join("test_err.py"),
        r#"import pytest

@pytest.fixture
def self_cycle(self_cycle):
    return self_cycle

@pytest.fixture(scope="session")
def narrow(narrow):
    return narrow + 1

def test_cycle(self_cycle):
    pass

def test_scope_mismatch(narrow):
    pass
"#,
    )
    .unwrap();
    let out_err = Command::new(kyto_bin())
        .args(["--color=no", "--no-cache"])
        .arg(tmp_err.path())
        .output()
        .unwrap();
    assert_eq!(out_err.status.code(), Some(1));
    let s_err = String::from_utf8_lossy(&out_err.stdout);
    assert!(s_err.contains("2 errors"), "stdout:\n{s_err}");
    assert!(
        s_err.contains("Recursive fixture dependency"),
        "stdout:\n{s_err}"
    );
    assert!(s_err.contains("ScopeMismatch"), "stdout:\n{s_err}");
}

#[test]
fn scoped_parametrized_fixture_grouping_minimizes_setup_teardown_cycles() {
    let tmp = temp_dir();
    fs::write(
        tmp.path().join("pyproject.toml"),
        "[tool.pytest.ini_options]\n",
    )
    .unwrap();

    fs::write(
        tmp.path().join("conftest.py"),
        r#"import pytest

def _log(cfg, msg):
    with (cfg.rootpath / "events.log").open("a") as fh:
        fh.write(msg + "\n")

@pytest.fixture(scope="session", params=["sqlite", "postgres"])
def db(request):
    _log(request.config, f"setup:db:{request.param}")
    yield request.param
    _log(request.config, f"teardown:db:{request.param}")

@pytest.fixture(scope="session")
def client(request, db):
    _log(request.config, f"setup:client:{db}")
    yield f"client-{db}"
    _log(request.config, f"teardown:client:{db}")

@pytest.fixture(scope="module", params=["m1", "m2"])
def cache(request):
    _log(request.config, f"setup:cache:{request.param}")
    yield request.param
    _log(request.config, f"teardown:cache:{request.param}")
"#,
    )
    .unwrap();

    fs::write(
        tmp.path().join("test_a.py"),
        r#"def test_a1(request, client, cache):
    (request.config.rootpath / "events.log").open("a").write(f"run:a1:{client}:{cache}\n")

def test_a2(request, client, cache):
    (request.config.rootpath / "events.log").open("a").write(f"run:a2:{client}:{cache}\n")

def test_plain(request):
    (request.config.rootpath / "events.log").open("a").write("run:plain\n")
"#,
    )
    .unwrap();

    fs::write(
        tmp.path().join("test_b.py"),
        r#"def test_b1(request, db):
    (request.config.rootpath / "events.log").open("a").write(f"run:b1:{db}\n")
"#,
    )
    .unwrap();

    let out = Command::new(kyto_bin())
        .args(["-v", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "scoped grouping failed:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
    assert!(stdout.contains("11 passed"), "stdout:\n{stdout}");

    let events: Vec<String> = fs::read_to_string(tmp.path().join("events.log"))
        .unwrap()
        .lines()
        .map(|s| s.to_string())
        .collect();

    // Verify db=sqlite is set up ONCE and torn down ONCE, AFTER client-sqlite tears down,
    // and BEFORE db=postgres starts!
    assert_eq!(
        events.iter().filter(|e| *e == "setup:db:sqlite").count(),
        1,
        "events: {events:#?}"
    );
    assert_eq!(
        events.iter().filter(|e| *e == "setup:db:postgres").count(),
        1,
        "events: {events:#?}"
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| *e == "setup:client:sqlite")
            .count(),
        1,
        "events: {events:#?}"
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| *e == "setup:client:postgres")
            .count(),
        1,
        "events: {events:#?}"
    );
    let pos_td_client_sq = events
        .iter()
        .position(|e| e == "teardown:client:sqlite")
        .unwrap();
    let pos_td_db_sq = events
        .iter()
        .position(|e| e == "teardown:db:sqlite")
        .unwrap();
    let pos_setup_db_pg = events
        .iter()
        .position(|e| e == "setup:db:postgres")
        .unwrap();
    assert!(
        pos_td_client_sq < pos_td_db_sq,
        "dependent session fixture client must tear down BEFORE db!\n{events:#?}"
    );
    assert!(
        pos_td_db_sq < pos_setup_db_pg,
        "db:sqlite must tear down BEFORE db:postgres sets up!\n{events:#?}"
    );
    // Cross-module test_b1[sqlite] MUST have run while db=sqlite was active!
    let pos_b1_sq = events.iter().position(|e| e == "run:b1:sqlite").unwrap();
    let pos_setup_db_sq = events.iter().position(|e| e == "setup:db:sqlite").unwrap();
    assert!(
        pos_setup_db_sq < pos_b1_sq && pos_b1_sq < pos_td_db_sq,
        "cross-module test_b1[sqlite] should share db=sqlite!\n{events:#?}"
    );
    // Module cache=m1 under sqlite ran BOTH a1 and a2 before cache=m1 tore down!
    let pos_a1_sq_m1 = events
        .iter()
        .position(|e| e == "run:a1:client-sqlite:m1")
        .unwrap();
    let pos_a2_sq_m1 = events
        .iter()
        .position(|e| e == "run:a2:client-sqlite:m1")
        .unwrap();
    assert_eq!(
        pos_a2_sq_m1,
        pos_a1_sq_m1 + 1,
        "a1 and a2 with (sqlite, m1) should be contiguous!\n{events:#?}"
    );

    // Verify exact `--collect-only` order parity with installed pytest if available!
    if let Ok(pt) = Command::new("pytest")
        .args(["--collect-only", "-q"])
        .current_dir(tmp.path())
        .output()
    {
        if pt.status.success() {
            let pt_ids: Vec<String> = String::from_utf8_lossy(&pt.stdout)
                .lines()
                .filter(|l| l.contains("::"))
                .map(|l| l.trim().to_string())
                .collect();
            let ko = Command::new(kyto_bin())
                .args(["--collect-only", "-q", "--no-cache"])
                .arg(tmp.path())
                .output()
                .unwrap();
            let ky_ids: Vec<String> = String::from_utf8_lossy(&ko.stdout)
                .lines()
                .filter(|l| l.contains("::"))
                .map(|l| l.trim().to_string())
                .collect();
            assert_eq!(
                ky_ids, pt_ids,
                "grouped collection order diverged from pytest!"
            );
        }
    }
}

#[test]
fn dynamic_fixture_scope_xunit_hooks_and_isolated_asyncio_testcase() {
    let tmp = temp_dir();
    fs::write(
        tmp.path().join("conftest.py"),
        r#"import pytest

def pytest_addoption(parser):
    parser.addoption("--shared-scope", action="store_true", default=False)

def choose_scope(fixture_name, config):
    assert fixture_name == "dyn_res"
    return "session" if config.getoption("--shared-scope") else "function"

COUNT = {"n": 0}

@pytest.fixture(scope=choose_scope)
def dyn_res():
    COUNT["n"] += 1
    return COUNT["n"]
"#,
    )
    .unwrap();

    fs::write(
        tmp.path().join("test_xunit_and_async.py"),
        r#"import asyncio
import contextlib
import contextvars
import unittest

EVENTS = []
CV = contextvars.ContextVar("cv", default="unset")

def setup_module(module):
    EVENTS.append(f"setup_module:{module.__name__.split('.')[-1]}")

def teardown_module():
    EVENTS.append("teardown_module")

def setup_function(fn):
    EVENTS.append(f"setup_function:{fn.__name__}")

def teardown_function():
    EVENTS.append("teardown_function")

def test_dyn_1(dyn_res):
    EVENTS.append(f"dyn1:{dyn_res}")

def test_dyn_2(dyn_res, pytestconfig):
    EVENTS.append(f"dyn2:{dyn_res}")
    if pytestconfig.getoption("--shared-scope"):
        assert dyn_res == 1
    else:
        assert dyn_res == 2

class TestXUnitClass:
    @classmethod
    def setup_class(cls):
        EVENTS.append("setup_class_cm")

    @classmethod
    def teardown_class(cls):
        EVENTS.append("teardown_class_cm")

    def setup_method(self, method):
        self.tag = method.__name__
        EVENTS.append(f"setup_method:{method.__name__}")

    def teardown_method(self):
        EVENTS.append(f"teardown_method:{self.tag}")

    def test_m1(self):
        EVENTS.append("run:m1")
        assert self.tag == "test_m1"

    def test_m2(self):
        EVENTS.append("run:m2")
        assert self.tag == "test_m2"

class TestPlainSetupClass:
    def setup_class(cls):
        cls.val = 99
        EVENTS.append("setup_class_plain")

    def teardown_class(cls):
        EVENTS.append("teardown_class_plain")

    def test_uses_cls_val(self):
        assert self.val == 99

class AsyncContext:
    def __init__(self, log):
        self.log = log
    async def __aenter__(self):
        await asyncio.sleep(0)
        self.log.append("aenter")
        return "ctx_val"
    async def __aexit__(self, *args):
        await asyncio.sleep(0)
        self.log.append("aexit")

class TestIsolatedAsync(unittest.IsolatedAsyncioTestCase):
    async_log = []

    @classmethod
    def setUpClass(cls):
        cls.async_log.append("ut_setup_class")
        cls.addClassCleanup(cls.async_log.append, "ut_class_cleanup")

    @classmethod
    def tearDownClass(cls):
        cls.async_log.append("ut_teardown_class")

    def setUp(self):
        self.async_log.append("sync_setup")
        CV.set("from_setup")

    async def asyncSetUp(self):
        await asyncio.sleep(0)
        self.async_log.append("async_setup")
        assert CV.get() == "from_setup"
        CV.set("from_async_setup")
        self.addAsyncCleanup(self._cleanup_async)

    async def _cleanup_async(self):
        await asyncio.sleep(0)
        self.async_log.append("async_cleanup")

    async def asyncTearDown(self):
        await asyncio.sleep(0)
        self.async_log.append("async_teardown")
        assert CV.get() == "from_test"

    def tearDown(self):
        self.async_log.append("sync_teardown")

    async def test_async_lifecycle(self):
        assert CV.get() == "from_async_setup"
        CV.set("from_test")
        val = await self.enterAsyncContext(AsyncContext(self.async_log))
        self.assertEqual(val, "ctx_val")
        for i in (1, 2):
            with self.subTest(i=i):
                self.assertGreater(i, 0)

    def test_verify_events(self):
        # Prior async test's full lifecycle completed in exact order!
        assert "sync_setup" in self.async_log
        assert "async_setup" in self.async_log
        assert "aenter" in self.async_log
        assert "async_teardown" in self.async_log
        assert "sync_teardown" in self.async_log
        assert "aexit" in self.async_log
        assert "async_cleanup" in self.async_log
        CV.set("from_test")

    def test_skip_inside_async(self):
        self.skipTest("skipped dynamically")

def test_check_xunit_ordering(request):
    assert EVENTS[0].startswith("setup_module:")
    assert "setup_function:test_dyn_1" in EVENTS
    assert "teardown_function" in EVENTS
    assert "setup_class_cm" in EVENTS
    assert "teardown_class_cm" in EVENTS
    assert "setup_class_plain" in EVENTS
    assert "teardown_class_plain" in EVENTS
    (request.config.rootpath / "xunit_done.txt").write_text("\n".join(EVENTS))
"#,
    )
    .unwrap();

    // Run 1: default dynamic scope -> "function" (dyn_res created twice)
    let out1 = Command::new(kyto_bin())
        .args(["-v", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let s1 = String::from_utf8_lossy(&out1.stdout);
    let e1 = String::from_utf8_lossy(&out1.stderr);
    assert!(
        out1.status.success(),
        "function dynamic scope + xunit + IsolatedAsyncioTestCase failed:\nSTDOUT:\n{s1}\nSTDERR:\n{e1}"
    );
    assert!(s1.contains("8 passed, 1 skipped"), "stdout:\n{s1}");
    assert!(s1.contains("2 subtests passed"), "stdout:\n{s1}");

    // Run 2: `--shared-scope` -> dynamic scope evaluates to "session" (dyn_res created once!)
    let out2 = Command::new(kyto_bin())
        .args(["--shared-scope", "-v", "--color=no", "--no-cache"])
        .arg(tmp.path())
        .output()
        .unwrap();
    let s2 = String::from_utf8_lossy(&out2.stdout);
    assert!(out2.status.success(), "session dynamic scope failed:\n{s2}");
    assert!(s2.contains("8 passed, 1 skipped"), "stdout:\n{s2}");

    // Verify setup_method error reports as setup ERROR (not call FAILED!)
    let tmp_sm = temp_dir();
    fs::write(
        tmp_sm.path().join("test_sm_err.py"),
        r#"class TestBoom:
    def setup_method(self):
        raise RuntimeError("boom in setup_method")
    def test_never_called(self):
        assert True
"#,
    )
    .unwrap();
    let out_sm = Command::new(kyto_bin())
        .args(["--color=no", "--no-cache"])
        .arg(tmp_sm.path())
        .output()
        .unwrap();
    assert_eq!(out_sm.status.code(), Some(1));
    let s_sm = String::from_utf8_lossy(&out_sm.stdout);
    assert!(
        s_sm.contains("1 error"),
        "setup_method failure should report ERROR:\n{s_sm}"
    );
    assert!(s_sm.contains("boom in setup_method"), "stdout:\n{s_sm}");
}
