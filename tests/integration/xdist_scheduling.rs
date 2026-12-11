//! Integration tests for pytest-xdist scheduling parity:
//! `--dist load|loadscope|loadfile|loadgroup|worksteal|each|no`, `@pytest.mark.xdist_group`,
//! `--maxprocesses`, `-n 0`/`-n 1`, `worker_id`/`testrun_uid`, `PYTEST_XDIST_*`, `workerinput`,
//! `addopts`, `-p no:xdist`, validation, and crash/timeout/coverage/hook resilience.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::process::Command;

use crate::common::{find_pytest_python, kyto_bin, temp_dir};

fn write(dir: &Path, rel: &str, content: &str) {
    let p = dir.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, content).unwrap();
}

#[derive(serde::Deserialize, Debug)]
struct TraceEntry {
    nodeid: String,
    worker_id: String,
    pid: u32,
    #[serde(default)]
    testrun_uid: String,
    #[serde(default)]
    extra: serde_json::Value,
}

/// Deletes the per-worker trace files read by `read_trace`.
fn clear_trace(path: &Path) {
    for f in trace_files(path) {
        let _ = fs::remove_file(f);
    }
}

/// Reads `<path>.<worker_id>` files. Each worker writes its own file: on Windows, `O_APPEND`
/// from several processes to one file is not atomic and can drop lines.
fn read_trace(path: &Path) -> Vec<TraceEntry> {
    let mut raw = String::new();
    for f in trace_files(path) {
        raw.push_str(&fs::read_to_string(f).unwrap_or_default());
    }
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("bad trace line {l:?}: {e}")))
        .collect()
}

#[test]
fn loadscope_groups_by_class_and_module_functions_within_single_file() {
    let tmp = temp_dir();
    let d = tmp.path();
    let trace_path = d.join("trace.jsonl");

    write(
        d,
        "test_scopes.py",
        &format!(
            r#"import json, os, time, pytest

TRACE = {trace:?}
_mod_setups = 0
_cls_setups = {{}}

def _log(nodeid, worker_id, extra):
    rec = {{"nodeid": nodeid, "worker_id": worker_id, "pid": os.getpid(), "extra": extra}}
    # Wait (max 5s) for a second worker: with a shared queue, a worker that starts
    # first can drain every unit before the others are up on a slow machine.
    _peers = TRACE + ".peers"
    os.makedirs(_peers, exist_ok=True)
    open(os.path.join(_peers, worker_id), "w").close()
    _end = time.time() + 5
    while len(os.listdir(_peers)) < 2 and time.time() < _end:
        time.sleep(0.01)
    fd = os.open(TRACE + "." + worker_id, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o644)
    try:
        os.write(fd, (json.dumps(rec) + "\n").encode("utf-8"))
    finally:
        os.close(fd)

@pytest.fixture(scope="module")
def mod_fx():
    global _mod_setups
    _mod_setups += 1
    return _mod_setups

@pytest.fixture(scope="class")
def cls_fx(request):
    name = request.cls.__name__
    _cls_setups[name] = _cls_setups.get(name, 0) + 1
    return _cls_setups[name]

def test_fn_before(request, worker_id, mod_fx):
    time.sleep(0.06)
    _log(request.node.nodeid, worker_id, {{"mod": mod_fx}})

class TestAlpha:
    def test_a1(self, request, worker_id, cls_fx):
        time.sleep(0.06)
        _log(request.node.nodeid, worker_id, {{"cls": cls_fx}})

    @pytest.mark.parametrize("v", [1, 2], ids=["a::b", "c::d"])
    def test_a2(self, v, request, worker_id, cls_fx):
        time.sleep(0.04)
        _log(request.node.nodeid, worker_id, {{"cls": cls_fx, "v": v}})

class TestBeta:
    def test_b1(self, request, worker_id, cls_fx):
        time.sleep(0.06)
        _log(request.node.nodeid, worker_id, {{"cls": cls_fx}})

    def test_b2(self, request, worker_id, cls_fx):
        time.sleep(0.06)
        _log(request.node.nodeid, worker_id, {{"cls": cls_fx}})

class TestGamma:
    def test_g1(self, request, worker_id, cls_fx):
        time.sleep(0.06)
        _log(request.node.nodeid, worker_id, {{"cls": cls_fx}})

    def test_g2(self, request, worker_id, cls_fx):
        time.sleep(0.06)
        _log(request.node.nodeid, worker_id, {{"cls": cls_fx}})

def test_fn_after(request, worker_id, mod_fx):
    time.sleep(0.06)
    _log(request.node.nodeid, worker_id, {{"mod": mod_fx}})
"#,
            trace = trace_path.to_string_lossy()
        ),
    );

    let out = Command::new(kyto_bin())
        .args(["-n", "4", "--dist=loadscope", "--no-cache", "--color=no"])
        .arg(d)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "loadscope failed:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
    assert!(stdout.contains("9 passed"), "STDOUT:\n{stdout}");
    assert!(stdout.contains("loadscope"), "STDOUT:\n{stdout}");

    let entries = read_trace(&trace_path);
    assert_eq!(entries.len(), 9, "entries: {entries:?}");

    let by_id: HashMap<&str, &TraceEntry> =
        entries.iter().map(|e| (e.nodeid.as_str(), e)).collect();

    // Standalone module functions (even interleaved before & after classes) share ONE worker + module fixture.
    let fn_before = by_id["test_scopes.py::test_fn_before"];
    let fn_after = by_id["test_scopes.py::test_fn_after"];
    assert_eq!(fn_before.worker_id, fn_after.worker_id);
    assert_eq!(fn_before.pid, fn_after.pid);
    assert_eq!(fn_before.extra["mod"], 1);
    assert_eq!(fn_after.extra["mod"], 1);

    // Every method of TestAlpha (including param IDs with `::`) shares ONE worker + ONE class fixture setup.
    let a1 = by_id["test_scopes.py::TestAlpha::test_a1"];
    let a2_ab = by_id["test_scopes.py::TestAlpha::test_a2[a::b]"];
    let a2_cd = by_id["test_scopes.py::TestAlpha::test_a2[c::d]"];
    assert_eq!(a1.worker_id, a2_ab.worker_id);
    assert_eq!(a1.worker_id, a2_cd.worker_id);
    assert_eq!(a1.pid, a2_ab.pid);
    assert_eq!(a1.extra["cls"], 1);
    assert_eq!(a2_ab.extra["cls"], 1);
    assert_eq!(a2_cd.extra["cls"], 1);

    // TestBeta methods share ONE worker + ONE class fixture setup.
    let b1 = by_id["test_scopes.py::TestBeta::test_b1"];
    let b2 = by_id["test_scopes.py::TestBeta::test_b2"];
    assert_eq!(b1.worker_id, b2.worker_id);
    assert_eq!(b1.pid, b2.pid);
    assert_eq!(b1.extra["cls"], 1);
    assert_eq!(b2.extra["cls"], 1);

    // TestGamma methods share ONE worker + ONE class fixture setup.
    let g1 = by_id["test_scopes.py::TestGamma::test_g1"];
    let g2 = by_id["test_scopes.py::TestGamma::test_g2"];
    assert_eq!(g1.worker_id, g2.worker_id);
    assert_eq!(g1.pid, g2.pid);
    assert_eq!(g1.extra["cls"], 1);
    assert_eq!(g2.extra["cls"], 1);

    // Single file with 4 scopes parallelized across multiple workers!
    let distinct_workers: HashSet<&str> = entries.iter().map(|e| e.worker_id.as_str()).collect();
    assert!(
        distinct_workers.len() >= 2,
        "expected >= 2 workers across 4 scopes in 1 file, got: {distinct_workers:?}"
    );
}

#[test]
fn loadfile_keeps_all_classes_and_functions_of_each_file_on_same_worker() {
    let tmp = temp_dir();
    let d = tmp.path();
    let trace_path = d.join("trace.jsonl");

    for idx in 1..=3 {
        write(
            d,
            &format!("test_file_{idx}.py"),
            &format!(
                r#"import json, os, time, pytest

TRACE = {trace:?}
_mod_count = 0

def _log(nodeid, worker_id, mod_val):
    rec = {{"nodeid": nodeid, "worker_id": worker_id, "pid": os.getpid(), "extra": {{"mod": mod_val}}}}
    # Wait (max 5s) for a second worker: with a shared queue, a worker that starts
    # first can drain every unit before the others are up on a slow machine.
    _peers = TRACE + ".peers"
    os.makedirs(_peers, exist_ok=True)
    open(os.path.join(_peers, worker_id), "w").close()
    _end = time.time() + 5
    while len(os.listdir(_peers)) < 2 and time.time() < _end:
        time.sleep(0.01)
    fd = os.open(TRACE + "." + worker_id, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o644)
    try:
        os.write(fd, (json.dumps(rec) + "\n").encode("utf-8"))
    finally:
        os.close(fd)

@pytest.fixture(scope="module")
def mod_fx():
    global _mod_count
    _mod_count += 1
    return _mod_count

def test_fn1(request, worker_id, mod_fx):
    time.sleep(0.05)
    _log(request.node.nodeid, worker_id, mod_fx)

class TestOne:
    def test_m1(self, request, worker_id, mod_fx):
        time.sleep(0.05)
        _log(request.node.nodeid, worker_id, mod_fx)

class TestTwo:
    def test_m2(self, request, worker_id, mod_fx):
        time.sleep(0.05)
        _log(request.node.nodeid, worker_id, mod_fx)

def test_fn2(request, worker_id, mod_fx):
    time.sleep(0.05)
    _log(request.node.nodeid, worker_id, mod_fx)
"#,
                trace = trace_path.to_string_lossy()
            ),
        );
    }

    let out = Command::new(kyto_bin())
        .args(["-n", "3", "--dist=loadfile", "--no-cache", "--color=no"])
        .arg(d)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "loadfile failed:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
    assert!(stdout.contains("12 passed"), "STDOUT:\n{stdout}");

    let entries = read_trace(&trace_path);
    assert_eq!(entries.len(), 12);

    let mut by_file: HashMap<String, Vec<&TraceEntry>> = HashMap::new();
    for e in &entries {
        let file = e.nodeid.split("::").next().unwrap().to_string();
        by_file.entry(file).or_default().push(e);
    }
    assert_eq!(by_file.len(), 3);
    for (file, list) in &by_file {
        let workers: HashSet<&str> = list.iter().map(|e| e.worker_id.as_str()).collect();
        let pids: HashSet<u32> = list.iter().map(|e| e.pid).collect();
        assert_eq!(
            workers.len(),
            1,
            "file {file} split across multiple workers: {workers:?}"
        );
        assert_eq!(pids.len(), 1);
        for e in list {
            assert_eq!(e.extra["mod"], 1, "module fixture ran > 1 time for {file}");
        }
    }

    let all_workers: HashSet<&str> = entries.iter().map(|e| e.worker_id.as_str()).collect();
    assert!(
        all_workers.len() >= 2,
        "expected >= 2 workers across 3 files, got: {all_workers:?}"
    );
}

#[test]
fn loadgroup_static_and_dynamic_xdist_group_across_files_params_and_hooks() {
    // Part 1: Full suite exercising ALL `@pytest.mark.xdist_group` forms (positional, name=,
    // bare/empty -> "default", stacked multi-group sorted `_` join, class-level, module pytestmark,
    // cross-file, pytest.param marks, dynamic variable, aliased decorator, conftest hook, + unmarked).
    let tmp = temp_dir();
    let d = tmp.path();
    let trace_path = d.join("trace_dyn.jsonl");
    let lock_path = d.join("db_group.lock");

    write(
        d,
        "conftest.py",
        &format!(
            r#"import json, os, time, pytest

TRACE = {trace:?}

def pytest_collection_modifyitems(config, items):
    for item in items:
        if "hook_target" in item.nodeid:
            item.add_marker(pytest.mark.xdist_group("hook_grp"))

@pytest.fixture
def log_trace(request, worker_id, testrun_uid):
    def _rec(extra=None):
        rec = {{
            "nodeid": request.node.nodeid,
            "worker_id": worker_id,
            "pid": os.getpid(),
            "testrun_uid": testrun_uid,
            "extra": extra or {{}},
        }}
        # Wait (max 5s) for a second worker: with a shared queue, a worker that starts
        # first can drain every unit before the others are up on a slow machine.
        _peers = TRACE + ".peers"
        os.makedirs(_peers, exist_ok=True)
        open(os.path.join(_peers, worker_id), "w").close()
        _end = time.time() + 5
        while len(os.listdir(_peers)) < 2 and time.time() < _end:
            time.sleep(0.01)
        fd = os.open(TRACE + "." + worker_id, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o644)
        try:
            os.write(fd, (json.dumps(rec) + "\n").encode("utf-8"))
        finally:
            os.close(fd)
    return _rec
"#,
            trace = trace_path.to_string_lossy()
        ),
    );

    write(
        d,
        "test_a.py",
        &format!(
            r#"import os, time, pytest

LOCK = {lock:?}
DYN_NAME = "dyn_grp"
alias_grp = pytest.mark.xdist_group("aliased")

def _exclusive_db_step():
    # Prove tests in group "db" never overlap concurrently across workers.
    fd = os.open(LOCK, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o644)
    os.close(fd)
    try:
        time.sleep(0.04)
    finally:
        os.unlink(LOCK)

@pytest.mark.xdist_group("db")
def test_db_1(log_trace):
    _exclusive_db_step()
    log_trace()

@pytest.mark.xdist_group(name="db")
def test_db_2(log_trace):
    _exclusive_db_step()
    log_trace()

@pytest.mark.xdist_group
def test_default_1(log_trace):
    time.sleep(0.03)
    log_trace()

@pytest.mark.xdist_group()
def test_default_2(log_trace):
    time.sleep(0.03)
    log_trace()

@pytest.mark.xdist_group("beta")
@pytest.mark.xdist_group("alpha")
def test_combo_1(log_trace):
    time.sleep(0.03)
    log_trace()

@pytest.mark.parametrize(
    "v",
    [
        pytest.param(1, marks=pytest.mark.xdist_group("pgrp")),
        pytest.param(2, marks=pytest.mark.xdist_group("db")),
        3,
    ],
)
def test_param(v, log_trace):
    if v == 2:
        _exclusive_db_step()
    else:
        time.sleep(0.03)
    log_trace({{"v": v}})

@pytest.mark.xdist_group(DYN_NAME)
def test_dyn_1(log_trace):
    time.sleep(0.03)
    log_trace()

@alias_grp
def test_alias_1(log_trace):
    time.sleep(0.03)
    log_trace()

def test_hook_target_1(log_trace):
    time.sleep(0.03)
    log_trace()

def test_free_1(log_trace):
    time.sleep(0.05)
    log_trace()

def test_free_2(log_trace):
    time.sleep(0.05)
    log_trace()
"#,
            lock = lock_path.to_string_lossy()
        ),
    );

    write(
        d,
        "test_b.py",
        &format!(
            r#"import os, time, pytest

LOCK = {lock:?}

def _exclusive_db_step():
    fd = os.open(LOCK, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o644)
    os.close(fd)
    try:
        time.sleep(0.04)
    finally:
        os.unlink(LOCK)

@pytest.mark.xdist_group("db")
def test_db_3(log_trace):
    _exclusive_db_step()
    log_trace()

@pytest.mark.xdist_group("alpha_beta")
def test_combo_2(log_trace):
    time.sleep(0.03)
    log_trace()

@pytest.mark.xdist_group("pgrp")
def test_pgrp_2(log_trace):
    time.sleep(0.03)
    log_trace()

@pytest.mark.xdist_group("dyn_grp")
def test_dyn_2(log_trace):
    time.sleep(0.03)
    log_trace()

@pytest.mark.xdist_group("aliased")
def test_alias_2(log_trace):
    time.sleep(0.03)
    log_trace()

@pytest.mark.xdist_group("cls_grp")
class TestClassGrp:
    def test_c1(self, log_trace):
        time.sleep(0.03)
        log_trace()

    def test_c2(self, log_trace):
        time.sleep(0.03)
        log_trace()

def test_hook_target_2(log_trace):
    time.sleep(0.03)
    log_trace()

def test_free_3(log_trace):
    time.sleep(0.05)
    log_trace()
"#,
            lock = lock_path.to_string_lossy()
        ),
    );

    write(
        d,
        "test_mod_grp.py",
        &format!(
            r#"import os, time, pytest

LOCK = {lock:?}
pytestmark = pytest.mark.xdist_group("db")

def test_mod_db_1(log_trace):
    fd = os.open(LOCK, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o644)
    os.close(fd)
    try:
        time.sleep(0.04)
    finally:
        os.unlink(LOCK)
    log_trace()

def test_mod_db_2(log_trace):
    fd = os.open(LOCK, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o644)
    os.close(fd)
    try:
        time.sleep(0.04)
    finally:
        os.unlink(LOCK)
    log_trace()
"#,
            lock = lock_path.to_string_lossy()
        ),
    );

    let out = Command::new(kyto_bin())
        .args([
            "-n",
            "4",
            "--dist=loadgroup",
            "--strict-markers",
            "--no-cache",
            "--color=no",
        ])
        .arg(d)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "loadgroup failed:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
    assert!(stdout.contains("24 passed"), "STDOUT:\n{stdout}");

    let entries = read_trace(&trace_path);
    assert_eq!(entries.len(), 24);
    let by_id: HashMap<&str, &TraceEntry> =
        entries.iter().map(|e| (e.nodeid.as_str(), e)).collect();

    let assert_same_worker = |label: &str, ids: &[&str]| {
        let workers: HashSet<&str> = ids.iter().map(|id| by_id[id].worker_id.as_str()).collect();
        let pids: HashSet<u32> = ids.iter().map(|id| by_id[id].pid).collect();
        assert_eq!(
            workers.len(),
            1,
            "group {label} split across workers: {workers:?}"
        );
        assert_eq!(pids.len(), 1, "group {label} split across PIDs: {pids:?}");
    };

    assert_same_worker(
        "db",
        &[
            "test_a.py::test_db_1",
            "test_a.py::test_db_2",
            "test_a.py::test_param[2]",
            "test_b.py::test_db_3",
            "test_mod_grp.py::test_mod_db_1",
            "test_mod_grp.py::test_mod_db_2",
        ],
    );
    assert_same_worker(
        "default",
        &["test_a.py::test_default_1", "test_a.py::test_default_2"],
    );
    assert_same_worker(
        "alpha_beta",
        &["test_a.py::test_combo_1", "test_b.py::test_combo_2"],
    );
    assert_same_worker(
        "pgrp",
        &["test_a.py::test_param[1]", "test_b.py::test_pgrp_2"],
    );
    assert_same_worker(
        "dyn_grp",
        &["test_a.py::test_dyn_1", "test_b.py::test_dyn_2"],
    );
    assert_same_worker(
        "aliased",
        &["test_a.py::test_alias_1", "test_b.py::test_alias_2"],
    );
    assert_same_worker(
        "cls_grp",
        &[
            "test_b.py::TestClassGrp::test_c1",
            "test_b.py::TestClassGrp::test_c2",
        ],
    );
    assert_same_worker(
        "hook_grp",
        &[
            "test_a.py::test_hook_target_1",
            "test_b.py::test_hook_target_2",
        ],
    );

    // Every worker shared the exact same testrun_uid.
    let uids: HashSet<&str> = entries.iter().map(|e| e.testrun_uid.as_str()).collect();
    assert_eq!(uids.len(), 1, "expected shared testrun_uid, got: {uids:?}");
    assert_eq!(uids.iter().next().unwrap().len(), 32);

    // Multiple workers participated!
    let workers: HashSet<&str> = entries.iter().map(|e| e.worker_id.as_str()).collect();
    assert!(
        workers.len() >= 2,
        "expected >= 2 workers in loadgroup, got: {workers:?}"
    );

    // Part 2: Pure-static AST planning path for `--dist=loadgroup` (no conftest, no dynamic marks).
    let tmp_static = temp_dir();
    let ds = tmp_static.path();
    let trace_static = ds.join("trace_static.jsonl");
    for (fname, grp_a, grp_b) in [
        ("test_s1.py", "shared_g", "only_1"),
        ("test_s2.py", "shared_g", "only_2"),
    ] {
        write(
            ds,
            fname,
            &format!(
                r#"import json, os, time, pytest

TRACE = {trace:?}

def _rec(request, worker_id):
    time.sleep(0.05)
    rec = {{"nodeid": request.node.nodeid, "worker_id": worker_id, "pid": os.getpid()}}
    # Wait (max 5s) for a second worker: with a shared queue, a worker that starts
    # first can drain every unit before the others are up on a slow machine.
    _peers = TRACE + ".peers"
    os.makedirs(_peers, exist_ok=True)
    open(os.path.join(_peers, worker_id), "w").close()
    _end = time.time() + 5
    while len(os.listdir(_peers)) < 2 and time.time() < _end:
        time.sleep(0.01)
    fd = os.open(TRACE + "." + worker_id, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o644)
    try:
        os.write(fd, (json.dumps(rec) + "\n").encode("utf-8"))
    finally:
        os.close(fd)

@pytest.mark.xdist_group({grp_a:?})
def test_shared(request, worker_id):
    _rec(request, worker_id)

@pytest.mark.xdist_group(name={grp_b:?})
def test_other(request, worker_id):
    _rec(request, worker_id)

def test_unmarked(request, worker_id):
    _rec(request, worker_id)
"#,
                trace = trace_static.to_string_lossy()
            ),
        );
    }

    let out_s = Command::new(kyto_bin())
        .args(["-n", "4", "--dist=loadgroup", "--no-cache", "--color=no"])
        .arg(ds)
        .output()
        .unwrap();
    let stdout_s = String::from_utf8_lossy(&out_s.stdout);
    let stderr_s = String::from_utf8_lossy(&out_s.stderr);
    assert!(
        out_s.status.success(),
        "static loadgroup failed:\nSTDOUT:\n{stdout_s}\nSTDERR:\n{stderr_s}"
    );
    assert!(stdout_s.contains("6 passed"), "STDOUT:\n{stdout_s}");

    let s_entries = read_trace(&trace_static);
    assert_eq!(s_entries.len(), 6);
    let s_by_id: HashMap<&str, &TraceEntry> =
        s_entries.iter().map(|e| (e.nodeid.as_str(), e)).collect();
    assert_eq!(
        s_by_id["test_s1.py::test_shared"].worker_id,
        s_by_id["test_s2.py::test_shared"].worker_id
    );
    let s_workers: HashSet<&str> = s_entries.iter().map(|e| e.worker_id.as_str()).collect();
    assert!(
        s_workers.len() >= 2,
        "expected >= 2 workers in static loadgroup, got: {s_workers:?}"
    );
}

#[test]
fn load_and_worksteal_parallelize_single_file_and_steal_around_slow_test() {
    // 1. `--dist=load` splits a single file across multiple workers!
    let tmp_load = temp_dir();
    let dl = tmp_load.path();
    let trace_load = dl.join("trace_load.jsonl");
    let mut code = format!(
        r#"import json, os, time

TRACE = {:?}

def _rec(request, worker_id):
    time.sleep(0.06)
    rec = {{"nodeid": request.node.nodeid, "worker_id": worker_id, "pid": os.getpid()}}
    # Wait (max 5s) for a second worker: with a shared queue, a worker that starts
    # first can drain every unit before the others are up on a slow machine.
    _peers = TRACE + ".peers"
    os.makedirs(_peers, exist_ok=True)
    open(os.path.join(_peers, worker_id), "w").close()
    _end = time.time() + 5
    while len(os.listdir(_peers)) < 2 and time.time() < _end:
        time.sleep(0.01)
    fd = os.open(TRACE + "." + worker_id, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o644)
    try:
        os.write(fd, (json.dumps(rec) + "\n").encode("utf-8"))
    finally:
        os.close(fd)
"#,
        trace_load.to_string_lossy()
    );
    for i in 0..8 {
        code.push_str(&format!(
            "\ndef test_item_{i}(request, worker_id):\n    _rec(request, worker_id)\n"
        ));
    }
    write(dl, "test_single.py", &code);

    let out_l = Command::new(kyto_bin())
        .args(["-n", "4", "--dist=load", "--no-cache", "--color=no"])
        .arg(dl)
        .output()
        .unwrap();
    let stdout_l = String::from_utf8_lossy(&out_l.stdout);
    assert!(out_l.status.success(), "STDOUT:\n{stdout_l}");
    assert!(stdout_l.contains("8 passed"), "STDOUT:\n{stdout_l}");
    let l_entries = read_trace(&trace_load);
    assert_eq!(l_entries.len(), 8);
    let l_workers: HashSet<&str> = l_entries.iter().map(|e| e.worker_id.as_str()).collect();
    assert!(
        l_workers.len() >= 2,
        "expected --dist=load to spread 1-file suite across >= 2 workers, got: {l_workers:?}"
    );

    // 2. `--dist=worksteal`: gw0 stalls on test_0 (initially owns 0..4), gw1 finishes 4..8 fast
    //    and steals from the back of gw0's queue!
    let tmp_ws = temp_dir();
    let dw = tmp_ws.path();
    let trace_ws = dw.join("trace_ws.jsonl");
    let mut ws_code = format!(
        r#"import json, os, time

TRACE = {:?}

def _rec(request, worker_id, delay):
    # Wait (max 5s) for both workers, so a late gw0 can't leave gw1 to steal everything.
    _peers = TRACE + ".peers"
    os.makedirs(_peers, exist_ok=True)
    open(os.path.join(_peers, worker_id), "w").close()
    _end = time.time() + 5
    while len(os.listdir(_peers)) < 2 and time.time() < _end:
        time.sleep(0.01)
    time.sleep(delay)
    rec = {{"nodeid": request.node.nodeid, "worker_id": worker_id, "pid": os.getpid()}}
    fd = os.open(TRACE + "." + worker_id, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o644)
    try:
        os.write(fd, (json.dumps(rec) + "\n").encode("utf-8"))
    finally:
        os.close(fd)
"#,
        trace_ws.to_string_lossy()
    );
    for i in 0..8 {
        let delay = if i == 0 { "1.0" } else { "0.01" };
        ws_code.push_str(&format!(
            "\ndef test_ws_{i}(request, worker_id):\n    _rec(request, worker_id, {delay})\n"
        ));
    }
    write(dw, "test_steal.py", &ws_code);

    let out_ws = Command::new(kyto_bin())
        .args(["-n", "2", "--dist=worksteal", "--no-cache", "--color=no"])
        .arg(dw)
        .output()
        .unwrap();
    let stdout_ws = String::from_utf8_lossy(&out_ws.stdout);
    assert!(out_ws.status.success(), "STDOUT:\n{stdout_ws}");
    assert!(stdout_ws.contains("8 passed"), "STDOUT:\n{stdout_ws}");

    let ws_entries = read_trace(&trace_ws);
    assert_eq!(ws_entries.len(), 8);
    let ws_by_id: HashMap<&str, &TraceEntry> =
        ws_entries.iter().map(|e| (e.nodeid.as_str(), e)).collect();
    assert_eq!(ws_by_id["test_steal.py::test_ws_0"].worker_id, "gw0");
    // gw1 finished [4,5,6,7] and stole at least [2,3] from gw0's back while gw0 was sleeping on test_ws_0!
    assert_eq!(
        ws_by_id["test_steal.py::test_ws_3"].worker_id, "gw1",
        "expected gw1 to steal test_ws_3 from gw0; entries={ws_entries:?}"
    );
    assert_eq!(
        ws_by_id["test_steal.py::test_ws_2"].worker_id, "gw1",
        "expected gw1 to steal test_ws_2 from gw0; entries={ws_entries:?}"
    );
}

#[test]
fn each_no_n0_n1_maxprocesses_env_fixtures_addopts_and_validation() {
    let tmp = temp_dir();
    let d = tmp.path();
    let trace_each = d.join("trace_each.jsonl");

    write(
        d,
        "test_env.py",
        &format!(
            r#"import json, os

TRACE = {:?}

def test_xdist_env_1(request, worker_id, testrun_uid):
    rec = {{
        "nodeid": request.node.nodeid,
        "worker_id": worker_id,
        "pid": os.getpid(),
        "testrun_uid": testrun_uid,
        "extra": {{
            "env_worker": os.environ.get("PYTEST_XDIST_WORKER"),
            "env_count": os.environ.get("PYTEST_XDIST_WORKER_COUNT"),
            "env_uid": os.environ.get("PYTEST_XDIST_TESTRUNUID"),
            "has_workerinput": hasattr(request.config, "workerinput"),
            "workerinput": getattr(request.config, "workerinput", None),
            "opt_dist": request.config.getoption("dist"),
            "opt_numprocesses": request.config.getoption("numprocesses"),
            "opt_maxprocesses": request.config.getoption("maxprocesses"),
        }},
    }}
    fd = os.open(TRACE + "." + worker_id, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o644)
    try:
        os.write(fd, (json.dumps(rec) + "\n").encode("utf-8"))
    finally:
        os.close(fd)

def test_xdist_env_2(worker_id, testrun_uid):
    assert isinstance(worker_id, str) and len(worker_id) > 0
    assert isinstance(testrun_uid, str) and len(testrun_uid) == 32
"#,
            trace_each.to_string_lossy()
        ),
    );

    // 1. `--dist=each -n 3`: every worker runs every test (3 * 2 = 6 passed).
    let out_each = Command::new(kyto_bin())
        .args(["-n", "3", "--dist=each", "--no-cache", "--color=no"])
        .arg(d)
        .output()
        .unwrap();
    let stdout_each = String::from_utf8_lossy(&out_each.stdout);
    assert!(out_each.status.success(), "STDOUT:\n{stdout_each}");
    assert!(stdout_each.contains("6 passed"), "STDOUT:\n{stdout_each}");
    let entries = read_trace(&trace_each);
    assert_eq!(entries.len(), 3);
    let workers: HashSet<&str> = entries.iter().map(|e| e.worker_id.as_str()).collect();
    assert_eq!(workers, HashSet::from(["gw0", "gw1", "gw2"]));
    let uids: HashSet<&str> = entries.iter().map(|e| e.testrun_uid.as_str()).collect();
    assert_eq!(uids.len(), 1);
    for e in &entries {
        assert_eq!(e.extra["env_worker"], e.worker_id);
        assert_eq!(e.extra["env_count"], "3");
        assert_eq!(e.extra["env_uid"], e.testrun_uid);
        assert_eq!(e.extra["has_workerinput"], true);
        assert_eq!(e.extra["workerinput"]["workerid"], e.worker_id);
        assert_eq!(e.extra["workerinput"]["workercount"], 3);
        assert_eq!(e.extra["workerinput"]["testrunuid"], e.testrun_uid);
        assert_eq!(e.extra["opt_dist"], "each");
        assert_eq!(e.extra["opt_numprocesses"], 3);
    }

    // 2. `-n 1`: distributed with single worker gw0
    clear_trace(&trace_each);
    let out_n1 = Command::new(kyto_bin())
        .args(["-n", "1", "--no-cache", "--color=no"])
        .arg(d)
        .output()
        .unwrap();
    assert!(out_n1.status.success());
    let e_n1 = read_trace(&trace_each);
    assert_eq!(e_n1.len(), 1);
    assert_eq!(e_n1[0].worker_id, "gw0");
    assert_eq!(e_n1[0].extra["env_worker"], "gw0");
    assert_eq!(e_n1[0].extra["env_count"], "1");
    assert_eq!(e_n1[0].extra["has_workerinput"], true);
    assert_eq!(e_n1[0].extra["opt_dist"], "load");
    assert_eq!(e_n1[0].extra["opt_numprocesses"], 1);

    // 3. `-n 8 --maxprocesses=2`: capped to 2
    clear_trace(&trace_each);
    let out_cap = Command::new(kyto_bin())
        .args(["-n", "8", "--maxprocesses=2", "--no-cache", "--color=no"])
        .arg(d)
        .output()
        .unwrap();
    assert!(out_cap.status.success());
    let e_cap = read_trace(&trace_each);
    assert_eq!(e_cap[0].extra["env_count"], "2");
    assert_eq!(e_cap[0].extra["opt_numprocesses"], 2);
    assert_eq!(e_cap[0].extra["opt_maxprocesses"], 2);

    // 4. Sequential modes: no `-n`, `-n 0`, `--dist=no -n 4`, and `--dist=loadscope` without `-n`
    for args in [
        vec!["--no-cache", "--color=no"],
        vec!["-n", "0", "--no-cache", "--color=no"],
        vec!["-n", "4", "--dist=no", "--no-cache", "--color=no"],
        vec!["--dist=loadscope", "--no-cache", "--color=no"],
    ] {
        clear_trace(&trace_each);
        let out_seq = Command::new(kyto_bin())
            .args(&args)
            .arg(d)
            .env_remove("PYTEST_XDIST_WORKER")
            .env_remove("PYTEST_XDIST_WORKER_COUNT")
            .env_remove("PYTEST_XDIST_TESTRUNUID")
            .output()
            .unwrap();
        let so = String::from_utf8_lossy(&out_seq.stdout);
        assert!(out_seq.status.success(), "args={args:?}\nSTDOUT:\n{so}");
        let e_seq = read_trace(&trace_each);
        assert_eq!(e_seq.len(), 1, "args={args:?}");
        assert_eq!(e_seq[0].worker_id, "master", "args={args:?}");
        assert_eq!(e_seq[0].extra["env_worker"], serde_json::Value::Null);
        assert_eq!(e_seq[0].extra["has_workerinput"], false);
        assert_eq!(e_seq[0].extra["opt_dist"], "no");
    }

    // 5. `addopts = "-n 2 --dist=loadscope"` in pyproject.toml + CLI override `-n 0`
    write(
        d,
        "pyproject.toml",
        "[tool.pytest.ini_options]\naddopts = \"-n 2 --dist=loadscope\"\n",
    );
    clear_trace(&trace_each);
    let out_add = Command::new(kyto_bin())
        .args(["--no-cache", "--color=no"])
        .arg(d)
        .output()
        .unwrap();
    assert!(out_add.status.success());
    let e_add = read_trace(&trace_each);
    assert_eq!(e_add[0].extra["opt_dist"], "loadscope");
    assert_eq!(e_add[0].extra["opt_numprocesses"], 2);
    assert_eq!(e_add[0].extra["has_workerinput"], true);

    clear_trace(&trace_each);
    let out_ovr = Command::new(kyto_bin())
        .args(["-n", "0", "--no-cache", "--color=no"])
        .arg(d)
        .output()
        .unwrap();
    assert!(out_ovr.status.success());
    let e_ovr = read_trace(&trace_each);
    assert_eq!(e_ovr[0].worker_id, "master");
    assert_eq!(e_ovr[0].extra["has_workerinput"], false);

    // 6. `--fixtures` shows `worker_id` & `testrun_uid`, and `-p no:xdist` hides them.
    let fx_on = Command::new(kyto_bin())
        .args(["--fixtures", "--no-cache", "--color=no"])
        .arg(d)
        .output()
        .unwrap();
    let fx_on_s = String::from_utf8_lossy(&fx_on.stdout);
    assert!(fx_on.status.success(), "STDOUT:\n{fx_on_s}");
    assert!(fx_on_s.contains("worker_id"), "STDOUT:\n{fx_on_s}");
    assert!(fx_on_s.contains("testrun_uid"), "STDOUT:\n{fx_on_s}");

    let fx_off = Command::new(kyto_bin())
        .args(["--fixtures", "-p", "no:xdist", "--no-cache", "--color=no"])
        .arg(d)
        .output()
        .unwrap();
    let fx_off_s = String::from_utf8_lossy(&fx_off.stdout);
    assert!(fx_off.status.success(), "STDOUT:\n{fx_off_s}");
    assert!(!fx_off_s.contains("worker_id"), "STDOUT:\n{fx_off_s}");
    assert!(!fx_off_s.contains("testrun_uid"), "STDOUT:\n{fx_off_s}");

    // 7. Validation errors return exit code 4 (USAGE_ERROR).
    for bad_args in [
        vec!["-n", "2", "--dist=bogus"],
        vec!["-n", "bogus"],
        vec!["-n", "2", "--maxprocesses=0"],
    ] {
        let bad = Command::new(kyto_bin())
            .args(&bad_args)
            .args(["--no-cache", "--color=no"])
            .arg(d)
            .output()
            .unwrap();
        assert_eq!(
            bad.status.code(),
            Some(4),
            "expected exit 4 for {bad_args:?}, got {:?}\nSTDERR:\n{}",
            bad.status.code(),
            String::from_utf8_lossy(&bad.stderr)
        );
    }

    // 8. `kyto doctor` reports native for `--dist=loadscope`, fallback for `--tx=popen`.
    let doc_ok = Command::new(kyto_bin())
        .args(["doctor", "-n", "2", "--dist=loadscope", "--no-cache"])
        .arg(d)
        .output()
        .unwrap();
    let doc_ok_s = String::from_utf8_lossy(&doc_ok.stdout);
    assert_eq!(doc_ok.status.code(), Some(0), "STDOUT:\n{doc_ok_s}");
    assert!(doc_ok_s.contains("runs natively with kyto"), "{doc_ok_s}");

    let doc_tx = Command::new(kyto_bin())
        .args(["doctor", "--tx=popen", "--no-cache"])
        .arg(d)
        .output()
        .unwrap();
    let doc_tx_s = String::from_utf8_lossy(&doc_tx.stdout);
    assert_ne!(doc_tx.status.code(), Some(0), "STDOUT:\n{doc_tx_s}");
    assert!(doc_tx_s.contains("--tx=popen"), "{doc_tx_s}");
}

#[test]
fn scheduled_resilience_timeout_import_error_coverage_and_terminal_summary() {
    // 1. Timeout inside a `loadgroup` unit respawns the SAME worker_id and finishes the group.
    let tmp_to = temp_dir();
    let dt = tmp_to.path();
    let trace_to = dt.join("trace_to.jsonl");
    write(
        dt,
        "test_timeout_grp.py",
        &format!(
            r#"import json, os, time, pytest

TRACE = {:?}

def _rec(request, worker_id):
    rec = {{"nodeid": request.node.nodeid, "worker_id": worker_id, "pid": os.getpid()}}
    fd = os.open(TRACE + "." + worker_id, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o644)
    try:
        os.write(fd, (json.dumps(rec) + "\n").encode("utf-8"))
    finally:
        os.close(fd)

@pytest.mark.xdist_group("resilient")
def test_1_before(request, worker_id):
    _rec(request, worker_id)

@pytest.mark.xdist_group("resilient")
def test_2_hangs():
    time.sleep(10)

@pytest.mark.xdist_group("resilient")
def test_3_after(request, worker_id):
    _rec(request, worker_id)

def test_other_ok():
    assert 1 + 1 == 2
"#,
            trace_to.to_string_lossy()
        ),
    );

    let out_to = Command::new(kyto_bin())
        .args([
            "-n",
            "2",
            "--dist=loadgroup",
            "--timeout",
            "0.8",
            "-v",
            "--no-cache",
            "--color=no",
        ])
        .arg(dt)
        .output()
        .unwrap();
    let stdout_to = String::from_utf8_lossy(&out_to.stdout);
    assert_eq!(out_to.status.code(), Some(1), "STDOUT:\n{stdout_to}");
    assert!(
        stdout_to.contains("1 failed, 3 passed"),
        "STDOUT:\n{stdout_to}"
    );
    assert!(
        stdout_to.contains("test_2_hangs FAILED"),
        "STDOUT:\n{stdout_to}"
    );
    assert!(
        stdout_to.contains("test_3_after PASSED"),
        "STDOUT:\n{stdout_to}"
    );
    let to_entries = read_trace(&trace_to);
    assert_eq!(to_entries.len(), 2);
    assert_eq!(to_entries[0].worker_id, to_entries[1].worker_id);
    assert_ne!(
        to_entries[0].pid, to_entries[1].pid,
        "expected fresh respawned PID"
    );

    // 2. Import error in a multi-class file under `--dist=loadscope` is reported ONCE (not duplicated).
    let tmp_imp = temp_dir();
    let di = tmp_imp.path();
    write(
        di,
        "test_broken.py",
        r#"import nonexistent_module_kyto_xyz_999

class TestBrokenA:
    def test_a(self):
        pass

class TestBrokenB:
    def test_b(self):
        pass
"#,
    );
    write(di, "test_healthy.py", "def test_ok():\n    assert True\n");
    let out_imp = Command::new(kyto_bin())
        .args([
            "-n",
            "2",
            "--dist=loadscope",
            "-v",
            "--no-cache",
            "--color=no",
        ])
        .arg(di)
        .output()
        .unwrap();
    let stdout_imp = String::from_utf8_lossy(&out_imp.stdout);
    assert_eq!(out_imp.status.code(), Some(1), "STDOUT:\n{stdout_imp}");
    assert!(
        stdout_imp.contains("1 error, 1 passed"),
        "expected exactly 1 collect error (no duplicate across classes):\n{stdout_imp}"
    );

    // 3. `--cov` shard merging + `pytest_terminal_summary` / `pytest_report_header` under `--dist=loadgroup`.
    let tmp_cov = temp_dir();
    let dc = tmp_cov.path();
    write(
        dc,
        "mypkg/__init__.py",
        "def f1():\n    return 1\n\ndef f2():\n    return 2\n",
    );
    write(
        dc,
        "conftest.py",
        r#"def pytest_report_header(config):
    return "XDIST_HEADER_MARKER"

def pytest_terminal_summary(terminalreporter, exitstatus):
    passed = len(terminalreporter.stats.get("passed", []))
    terminalreporter.write_line(f"XDIST_SUMMARY_PASSED={passed} EXIT={exitstatus}")
"#,
    );
    write(
        dc,
        "test_cov_a.py",
        "import pytest\nfrom mypkg import f1\n\n@pytest.mark.xdist_group('g1')\ndef test_f1():\n    assert f1() == 1\n",
    );
    write(
        dc,
        "test_cov_b.py",
        "import pytest\nfrom mypkg import f2\n\n@pytest.mark.xdist_group('g2')\ndef test_f2():\n    assert f2() == 2\n",
    );
    let out_cov = Command::new(kyto_bin())
        .args([
            "-n",
            "2",
            "--dist=loadgroup",
            "--cov=mypkg",
            "--cov-fail-under=100",
            "--no-cache",
            "--color=no",
        ])
        .arg(dc)
        .output()
        .unwrap();
    let stdout_cov = String::from_utf8_lossy(&out_cov.stdout);
    let stderr_cov = String::from_utf8_lossy(&out_cov.stderr);
    assert!(
        out_cov.status.success(),
        "cov+hooks loadgroup failed:\nSTDOUT:\n{stdout_cov}\nSTDERR:\n{stderr_cov}"
    );
    assert_eq!(
        stdout_cov.matches("XDIST_HEADER_MARKER").count(),
        1,
        "{stdout_cov}"
    );
    assert_eq!(
        stdout_cov.matches("XDIST_SUMMARY_PASSED=2 EXIT=0").count(),
        1,
        "{stdout_cov}"
    );
    assert!(stdout_cov.contains("100.00%"), "STDOUT:\n{stdout_cov}");

    // 4. `pytest_terminal_summary` + `pytest_report_header` under `--dist=each -n 2` also print once
    //    with aggregated results from both workers (2 workers * 2 tests = 4 passed).
    let out_each_sum = Command::new(kyto_bin())
        .args(["-n", "2", "--dist=each", "--no-cache", "--color=no"])
        .arg(dc)
        .output()
        .unwrap();
    let stdout_es = String::from_utf8_lossy(&out_each_sum.stdout);
    assert!(out_each_sum.status.success(), "STDOUT:\n{stdout_es}");
    assert_eq!(
        stdout_es.matches("XDIST_HEADER_MARKER").count(),
        1,
        "{stdout_es}"
    );
    assert_eq!(
        stdout_es.matches("XDIST_SUMMARY_PASSED=4 EXIT=0").count(),
        1,
        "{stdout_es}"
    );
}

#[test]
fn xdist_verify_parity_with_installed_pytest_xdist_if_available() {
    let Some(py_exe) = find_pytest_python() else {
        return;
    };
    let has_xdist = Command::new(&py_exe)
        .args(["-c", "import xdist"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !has_xdist {
        return;
    }

    let tmp = temp_dir();
    let d = tmp.path();
    write(
        d,
        "test_xdist_parity.py",
        r#"import os, pytest

@pytest.mark.xdist_group("g1")
def test_g1_a(worker_id, testrun_uid):
    assert worker_id.startswith("gw")
    assert len(testrun_uid) > 0
    assert os.environ["PYTEST_XDIST_WORKER"] == worker_id

@pytest.mark.xdist_group(name="g1")
def test_g1_b(request, worker_id):
    assert request.config.workerinput["workerid"] == worker_id

class TestScope:
    def test_m1(self):
        assert 1 + 1 == 2

    def test_m2(self):
        assert 2 + 2 == 4
"#,
    );

    for dist in ["load", "loadscope", "loadfile", "loadgroup", "worksteal"] {
        let out = Command::new(kyto_bin())
            .args([
                "--verify",
                "--python",
                &py_exe,
                "-n",
                "2",
                &format!("--dist={dist}"),
                "--no-cache",
                "--color=no",
            ])
            .arg(d)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "--verify --dist={dist} failed:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
        );
        assert!(
            stdout.contains("all 4 test outcomes match"),
            "STDOUT:\n{stdout}"
        );
    }
}

#[test]
fn parallel_dynamic_precollect_and_batched_worksteal_resilience() {
    // 1. Sharded parallel dynamic pre-collection across 4 workers: 6 dynamic files + 2 static files
    //    + 1 dynamic file with a collection error. Every valid test runs once; error reported once.
    let tmp = temp_dir();
    let d = tmp.path();
    for i in 0..6 {
        write(
            d,
            &format!("test_dyn_{i}.py"),
            &format!(
                r#"import pytest
CASES = list(range(8))

@pytest.mark.parametrize("n", CASES)
def test_dyn_{i}(n):
    assert n >= 0
"#
            ),
        );
    }
    for i in 0..2 {
        write(
            d,
            &format!("test_static_{i}.py"),
            &format!(
                r#"def test_static_{i}_a():
    assert True

def test_static_{i}_b():
    assert True
"#
            ),
        );
    }
    write(
        d,
        "test_dyn_broken.py",
        r#"import nonexistent_pkg_for_parallel_precollect_test
import pytest

@pytest.mark.parametrize("n", list(range(2)))
def test_broken(n):
    assert True
"#,
    );

    let out = Command::new(kyto_bin())
        .args(["-n", "4", "--dist=worksteal", "--no-cache", "--color=no"])
        .arg(d)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "expected collection error:\n{stdout}"
    );
    assert!(
        stdout.contains("52 passed") && stdout.contains("1 error"),
        "expected 52 passed + 1 error:\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}"
    );
    assert_eq!(
        stdout.matches("ERROR test_dyn_broken.py").count(),
        1,
        "collection error must be reported once:\n{stdout}"
    );

    // 2. Excess pre-spawned workers shut down cleanly when `-k` leaves only 1 item out of 6 dynamic files.
    let out_narrow = Command::new(kyto_bin())
        .args([
            "-n",
            "4",
            "--dist=worksteal",
            "-k",
            "test_dyn_3[5]",
            "--ignore",
            &d.join("test_dyn_broken.py").to_string_lossy(),
            "--no-cache",
            "--color=no",
        ])
        .arg(d)
        .output()
        .unwrap();
    let stdout_n = String::from_utf8_lossy(&out_narrow.stdout);
    assert!(
        out_narrow.status.success(),
        "narrow -k run failed:\nSTDOUT:\n{stdout_n}\nSTDERR:\n{}",
        String::from_utf8_lossy(&out_narrow.stderr)
    );
    assert!(
        stdout_n.contains("1 passed") && stdout_n.contains("51 deselected"),
        "STDOUT:\n{stdout_n}"
    );

    // 3. Batched `--dist=worksteal` with `--timeout` recovers mid-batch and finishes remaining tests.
    let tmp_to = temp_dir();
    let dt = tmp_to.path();
    let mut body = String::from("import time\n");
    for i in 0..24 {
        if i == 5 {
            body.push_str("def test_05_hang():\n    time.sleep(10)\n\n");
        } else {
            body.push_str(&format!(
                "def test_{i:02}_fast():\n    assert {i} == {i}\n\n"
            ));
        }
    }
    write(dt, "test_batch_timeout.py", &body);

    let out_to = Command::new(kyto_bin())
        .args([
            "-n",
            "2",
            "--dist=worksteal",
            "--timeout=0.5",
            "--no-cache",
            "--color=no",
        ])
        .arg(dt)
        .output()
        .unwrap();
    let stdout_to = String::from_utf8_lossy(&out_to.stdout);
    assert!(
        !out_to.status.success(),
        "expected timeout failure:\n{stdout_to}"
    );
    assert!(
        stdout_to.contains("1 failed") && stdout_to.contains("23 passed"),
        "batched worksteal timeout must complete all remaining 23 tests:\nSTDOUT:\n{stdout_to}\nSTDERR:\n{}",
        String::from_utf8_lossy(&out_to.stderr)
    );

    // 4. Batched `--dist=worksteal` with `--maxfail=1` aborts mid-batch regardless of worker scheduling.
    let tmp_mf = temp_dir();
    let dm = tmp_mf.path();
    let mut mf_body = String::new();
    for i in 0..40 {
        mf_body.push_str(&format!("def test_{i:02}_fail():\n    assert False\n\n"));
    }
    write(dm, "test_batch_maxfail.py", &mf_body);

    let out_mf = Command::new(kyto_bin())
        .args([
            "-n",
            "2",
            "--dist=worksteal",
            "--maxfail=1",
            "--no-cache",
            "--color=no",
        ])
        .arg(dm)
        .output()
        .unwrap();
    let stdout_mf = String::from_utf8_lossy(&out_mf.stdout);
    assert!(!out_mf.status.success(), "STDOUT:\n{stdout_mf}");
    assert!(
        (stdout_mf.contains("1 failed") || stdout_mf.contains("2 failed"))
            && stdout_mf.contains("stopped early"),
        "expected mid-batch early stop on maxfail=1 (<=2 failures across 2 workers):\nSTDOUT:\n{stdout_mf}"
    );
}

#[test]
fn duration_guided_lpt_persists_timings_and_schedules_slowest_units_first() {
    let tmp = temp_dir();
    let d = tmp.path();
    let trace_path = d.join("lpt_trace.jsonl");

    // 4 fast files alphabetically first, 1 slow file alphabetically last.
    for idx in 1..=4 {
        write(
            d,
            &format!("test_0{idx}_fast.py"),
            &format!(
                r#"import json, os

TRACE = {trace:?}

def test_fast_{idx}(request, worker_id):
    rec = {{"nodeid": request.node.nodeid, "worker_id": worker_id, "pid": os.getpid()}}
    fd = os.open(TRACE + "." + worker_id, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o644)
    try:
        os.write(fd, (json.dumps(rec) + "\n").encode("utf-8"))
    finally:
        os.close(fd)
"#,
                trace = trace_path.to_string_lossy()
            ),
        );
    }
    write(
        d,
        "test_99_slow.py",
        &format!(
            r#"import json, os, time

TRACE = {trace:?}

def test_slow(request, worker_id):
    rec = {{"nodeid": request.node.nodeid, "worker_id": worker_id, "pid": os.getpid()}}
    fd = os.open(TRACE + "." + worker_id, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o644)
    try:
        os.write(fd, (json.dumps(rec) + "\n").encode("utf-8"))
    finally:
        os.close(fd)
    time.sleep(0.25)
"#,
            trace = trace_path.to_string_lossy()
        ),
    );

    // 0. `--no-cache` must not create `.kyto_cache/timings.json`.
    let out_nc = Command::new(kyto_bin())
        .args(["-n", "2", "--dist=loadfile", "--no-cache", "--color=no"])
        .arg(d)
        .output()
        .unwrap();
    assert!(
        out_nc.status.success(),
        "no-cache run failed:\nSTDOUT:\n{}\nSTDERR:\n{}",
        String::from_utf8_lossy(&out_nc.stdout),
        String::from_utf8_lossy(&out_nc.stderr)
    );
    let timings_path = d.join(".kyto_cache").join("timings.json");
    assert!(
        !timings_path.exists(),
        "--no-cache must not persist timings.json"
    );

    // 1. Cold run persists per-test and per-file timings into `.kyto_cache/timings.json`.
    clear_trace(&trace_path);
    let out1 = Command::new(kyto_bin())
        .args(["-n", "2", "--dist=loadfile", "--color=no"])
        .arg(d)
        .output()
        .unwrap();
    let stdout1 = String::from_utf8_lossy(&out1.stdout);
    assert!(
        out1.status.success(),
        "cold run failed:\nSTDOUT:\n{stdout1}\nSTDERR:\n{}",
        String::from_utf8_lossy(&out1.stderr)
    );
    assert!(stdout1.contains("5 passed"), "STDOUT:\n{stdout1}");
    assert!(
        timings_path.exists(),
        "expected .kyto_cache/timings.json to be created"
    );
    let timings_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&timings_path).unwrap()).unwrap();
    assert_eq!(timings_json["version"], 1);
    let slow_test_ms = timings_json["tests"]["test_99_slow.py::test_slow"]
        .as_f64()
        .expect("missing slow test timing");
    let slow_file_ms = timings_json["files"]["test_99_slow.py"]
        .as_f64()
        .expect("missing slow file timing");
    assert!(
        slow_test_ms >= 150.0 && slow_file_ms >= 150.0,
        "expected slow timing >= 150ms, got test={slow_test_ms} file={slow_file_ms}: {timings_json}"
    );
    assert_eq!(
        timings_json["files"].as_object().unwrap().len(),
        5,
        "expected all 5 files recorded: {timings_json}"
    );

    // Helper: read the FIRST nodeid executed by each worker from its individual trace file.
    let first_per_worker = |path: &Path| -> Vec<String> {
        trace_files(path)
            .into_iter()
            .filter_map(|f| {
                let text = fs::read_to_string(f).ok()?;
                let first_line = text.lines().find(|l| !l.trim().is_empty())?;
                let entry: TraceEntry = serde_json::from_str(first_line).ok()?;
                Some(entry.nodeid)
            })
            .collect()
    };

    // 2. Warm `--dist=loadfile` dispatches `test_99_slow.py` at index 0 -> first test on a worker!
    clear_trace(&trace_path);
    let out_lf = Command::new(kyto_bin())
        .args(["-n", "2", "--dist=loadfile", "--color=no"])
        .arg(d)
        .output()
        .unwrap();
    assert!(
        out_lf.status.success(),
        "warm loadfile failed:\n{}",
        String::from_utf8_lossy(&out_lf.stdout)
    );
    let lf_firsts = first_per_worker(&trace_path);
    assert!(
        lf_firsts.iter().any(|n| n == "test_99_slow.py::test_slow"),
        "expected test_99_slow.py to be first dispatched unit under --dist=loadfile, firsts={lf_firsts:?}"
    );

    // 3. Warm `--dist=load` also dispatches `test_99_slow.py` first!
    clear_trace(&trace_path);
    let out_load = Command::new(kyto_bin())
        .args(["-n", "2", "--dist=load", "--color=no"])
        .arg(d)
        .output()
        .unwrap();
    assert!(
        out_load.status.success(),
        "warm load failed:\n{}",
        String::from_utf8_lossy(&out_load.stdout)
    );
    let load_firsts = first_per_worker(&trace_path);
    assert!(
        load_firsts
            .iter()
            .any(|n| n == "test_99_slow.py::test_slow"),
        "expected test_99_slow.py to be first dispatched unit under --dist=load, firsts={load_firsts:?}"
    );

    // 4. Sequential run (no `-n`) preserves original alphabetical order even with warm timings.
    clear_trace(&trace_path);
    let out_seq = Command::new(kyto_bin())
        .args(["--color=no"])
        .arg(d)
        .output()
        .unwrap();
    assert!(
        out_seq.status.success(),
        "sequential run failed:\n{}",
        String::from_utf8_lossy(&out_seq.stdout)
    );
    let seq_entries = read_trace(&trace_path);
    let seq_order: Vec<&str> = seq_entries.iter().map(|e| e.nodeid.as_str()).collect();
    assert_eq!(
        seq_order,
        vec![
            "test_01_fast.py::test_fast_1",
            "test_02_fast.py::test_fast_2",
            "test_03_fast.py::test_fast_3",
            "test_04_fast.py::test_fast_4",
            "test_99_slow.py::test_slow",
        ],
        "sequential run must keep deterministic collection order"
    );

    // 5. Warm `--dist=loadscope` dispatches the slowest class scope first within a single file.
    let tmp_scope = temp_dir();
    let ds = tmp_scope.path();
    let scope_trace = ds.join("scope_trace.jsonl");
    write(
        ds,
        "test_scopes_lpt.py",
        &format!(
            r#"import json, os, time

TRACE = {trace:?}

def _log(request, worker_id):
    rec = {{"nodeid": request.node.nodeid, "worker_id": worker_id, "pid": os.getpid()}}
    fd = os.open(TRACE + "." + worker_id, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o644)
    try:
        os.write(fd, (json.dumps(rec) + "\n").encode("utf-8"))
    finally:
        os.close(fd)

class TestAFast:
    def test_1(self, request, worker_id):
        _log(request, worker_id)

class TestBFast:
    def test_1(self, request, worker_id):
        _log(request, worker_id)

class TestZSlow:
    def test_1(self, request, worker_id):
        _log(request, worker_id)
        time.sleep(0.20)
"#,
            trace = scope_trace.to_string_lossy()
        ),
    );
    let s1 = Command::new(kyto_bin())
        .args(["-n", "2", "--dist=loadscope", "--color=no"])
        .arg(ds)
        .output()
        .unwrap();
    assert!(s1.status.success());

    clear_trace(&scope_trace);
    let s2 = Command::new(kyto_bin())
        .args(["-n", "2", "--dist=loadscope", "--color=no"])
        .arg(ds)
        .output()
        .unwrap();
    assert!(s2.status.success());
    let scope_firsts = first_per_worker(&scope_trace);
    assert!(
        scope_firsts
            .iter()
            .any(|n| n == "test_scopes_lpt.py::TestZSlow::test_1"),
        "expected slowest class scope TestZSlow to run first under --dist=loadscope, firsts={scope_firsts:?}"
    );
}

#[test]
fn worksteal_aligns_partitions_with_precollected_dynamic_shards() {
    let tmp = temp_dir();
    let d = tmp.path();
    let trace_path = d.join("ws_shard_trace.jsonl");
    let peers_dir = d.join("ws_peers");

    // 4 dynamic modules: dyn_0 and dyn_1 are slow (2 x 120ms = 240ms each),
    // dyn_2 and dyn_3 are fast (2 x 5ms = 10ms each).
    for i in 0..4 {
        let sleep_s = if i < 2 { "0.12" } else { "0.005" };
        write(
            d,
            &format!("test_dyn_{i}.py"),
            &format!(
                r#"import json, os, time, pytest

TRACE = {trace:?}
PEERS = {peers:?}
FILE_NAME = "test_dyn_{i}.py"
CASES = list(range(2))

def _emit(kind, nodeid):
    wid = os.environ.get("PYTEST_XDIST_WORKER", "master")
    rec = {{"nodeid": nodeid, "worker_id": wid, "pid": os.getpid(), "extra": {{"kind": kind, "file": FILE_NAME}}}}
    fd = os.open(TRACE + "." + wid, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o644)
    try:
        os.write(fd, (json.dumps(rec) + "\n").encode("utf-8"))
    finally:
        os.close(fd)

_emit("import", FILE_NAME)

@pytest.mark.parametrize("n", CASES)
def test_dyn_{i}(n, request):
    _emit("run", request.node.nodeid)
    # Wait briefly for all peer workers to pop their first local item so a fast worker
    # cannot steal another worker's deque before its OS thread starts on a loaded host.
    expected = int(os.environ.get("KYTO_TEST_EXPECTED_PEERS", "0"))
    if expected > 1:
        wid = os.environ.get("PYTEST_XDIST_WORKER", "master")
        os.makedirs(PEERS, exist_ok=True)
        open(os.path.join(PEERS, wid), "w").close()
        deadline = time.time() + 5.0
        while len(os.listdir(PEERS)) < expected and time.time() < deadline:
            time.sleep(0.005)
    time.sleep({sleep_s})
    assert n >= 0
"#,
                trace = trace_path.to_string_lossy(),
                peers = peers_dir.to_string_lossy(),
            ),
        );
    }

    // Helper: per worker, return (precollected_imported_files, first_executed_file).
    let inspect_worker_affinity = |path: &Path| -> HashMap<String, (Vec<String>, Option<String>)> {
        let mut out = HashMap::new();
        for f in trace_files(path) {
            let text = fs::read_to_string(&f).unwrap_or_default();
            let mut imports_before_run = Vec::new();
            let mut first_run_file = None;
            let mut wid = String::new();
            for line in text.lines().filter(|l| !l.trim().is_empty()) {
                let entry: TraceEntry = serde_json::from_str(line).unwrap();
                wid = entry.worker_id.clone();
                let kind = entry.extra["kind"].as_str().unwrap_or("");
                let file = entry.extra["file"].as_str().unwrap_or("").to_string();
                if kind == "import" && first_run_file.is_none() {
                    imports_before_run.push(file);
                } else if kind == "run" && first_run_file.is_none() {
                    first_run_file = Some(file);
                }
            }
            if !wid.is_empty() {
                out.insert(wid, (imports_before_run, first_run_file));
            }
        }
        out
    };

    // 1. Cold run with `-n 4 --dist=worksteal`: each worker pre-collects 1 dynamic file and
    //    executes its OWN pre-collected file first (zero mismatch on shard alignment), while
    //    persisting timings to `.kyto_cache/timings.json`.
    let out1 = Command::new(kyto_bin())
        .env("KYTO_TEST_EXPECTED_PEERS", "4")
        .args(["-n", "4", "--dist=worksteal", "--color=no"])
        .arg(d)
        .output()
        .unwrap();
    let stdout1 = String::from_utf8_lossy(&out1.stdout);
    assert!(
        out1.status.success(),
        "cold worksteal failed:\nSTDOUT:\n{stdout1}\nSTDERR:\n{}",
        String::from_utf8_lossy(&out1.stderr)
    );
    assert!(stdout1.contains("8 passed"), "STDOUT:\n{stdout1}");
    let aff1 = inspect_worker_affinity(&trace_path);
    assert_eq!(aff1.len(), 4, "expected 4 workers in trace: {aff1:?}");
    for (wid, (imports, first_run)) in &aff1 {
        assert_eq!(
            imports.len(),
            1,
            "{wid} should pre-collect 1 dynamic file before execution: {aff1:?}"
        );
        assert_eq!(
            first_run.as_deref(),
            Some(imports[0].as_str()),
            "{wid} should execute its own pre-collected shard first: {aff1:?}"
        );
    }

    // 2. Warm run with `-n 2 --dist=worksteal`: LPT dynamic pre-collection balances the two slow
    //    files (`test_dyn_0.py` and `test_dyn_1.py`) onto DIFFERENT workers (gw0 vs gw1), and
    //    each worker starts by executing its own slow pre-collected file first!
    clear_trace(&trace_path);
    let _ = fs::remove_dir_all(&peers_dir);
    let out2 = Command::new(kyto_bin())
        .env("KYTO_TEST_EXPECTED_PEERS", "2")
        .args(["-n", "2", "--dist=worksteal", "--color=no"])
        .arg(d)
        .output()
        .unwrap();
    let stdout2 = String::from_utf8_lossy(&out2.stdout);
    assert!(
        out2.status.success(),
        "warm worksteal failed:\nSTDOUT:\n{stdout2}\nSTDERR:\n{}",
        String::from_utf8_lossy(&out2.stderr)
    );
    assert!(stdout2.contains("8 passed"), "STDOUT:\n{stdout2}");

    let aff2 = inspect_worker_affinity(&trace_path);
    assert_eq!(aff2.len(), 2, "expected 2 workers in trace: {aff2:?}");
    let total_precollected: usize = aff2.values().map(|(imports, _)| imports.len()).sum();
    assert_eq!(
        total_precollected, 4,
        "each of the 4 dynamic files must be pre-collected exactly once across the 2 workers: {aff2:?}"
    );
    let mut slow_owners: HashMap<String, String> = HashMap::new();
    for (wid, (imports, first_run)) in &aff2 {
        assert!(
            !imports.is_empty(),
            "{wid} should pre-collect at least 1 dynamic file: {aff2:?}"
        );
        let first_file = first_run.as_deref().expect("worker must run tests");
        assert!(
            imports.iter().any(|f| f == first_file),
            "{wid} must start with one of its own pre-collected files: {aff2:?}"
        );
        // Because LPT orders longest chunks at the front of each worker's deque,
        // each worker starts with its slow file (`test_dyn_0.py` or `test_dyn_1.py`)!
        assert!(
            first_file == "test_dyn_0.py" || first_file == "test_dyn_1.py",
            "{wid} should start with a slow file at deque front, got {first_file}: {aff2:?}"
        );
        slow_owners.insert(first_file.to_string(), wid.clone());
    }
    assert_eq!(
        slow_owners.len(),
        2,
        "both slow dynamic files must be pre-collected & started on distinct workers: {aff2:?}"
    );
}

fn trace_files(path: &Path) -> Vec<std::path::PathBuf> {
    let prefix = format!("{}.", path.file_name().unwrap().to_string_lossy());
    fs::read_dir(path.parent().unwrap())
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.file_name()
                            .is_some_and(|n| n.to_string_lossy().starts_with(&prefix))
                })
                .collect()
        })
        .unwrap_or_default()
}
