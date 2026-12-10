//! Built-in pytest-recording and pytest-vcr: `@pytest.mark.vcr` cassettes (VCR.py records and
//! replays), their fixtures, marks, flags and hook, network blocking, and `--verify` parity.
//!
//! Needs a Python with pytest and `vcrpy`, and the plugin importable: installed, or in
//! `$KYTO_TEST_VCR_PLUGINS_DIR/pytest-recording` / `.../pytest-vcr` (CI installs them there so
//! other suites don't run with them active). Tests skip otherwise. HTTP goes to a local server.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

use crate::common::{find_pytest_python, kyto_bin, temp_dir};

const PLUGINS_DIR_ENV: &str = "KYTO_TEST_VCR_PLUGINS_DIR";

const SERVER: &str = r#"import http.server
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = self.path.encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *args):
        pass
srv = http.server.HTTPServer(("127.0.0.1", 0), H)
print(srv.server_address[1], flush=True)
srv.serve_forever()
"#;

const HTTP_HELPER: &str = r#"import os
import urllib.request

URL = "http://127.0.0.1:" + os.environ["VCR_PORT"]


def get(path):
    with urllib.request.urlopen(URL + path, timeout=5) as resp:
        return resp.read()
"#;

const RECORDING_CONFTEST: &str = r#"import os

import pytest


@pytest.fixture
def vcr_config():
    return {"filter_headers": ["authorization"]}


def pytest_recording_configure(config, vcr):
    os.environ["RECORDING_CONFIGURED"] = type(vcr).__name__
"#;

const RECORDING_TESTS: &str = r#"import os

import pytest

from http_helper import get


@pytest.mark.vcr
def test_hello():
    assert get("/hello") == b"/hello"


@pytest.mark.vcr
def test_cassette_fixture(vcr, record_mode):
    assert get("/x") == b"/x"
    assert vcr.play_count == (1 if record_mode == "none" else 0)
    assert vcr._path.endswith("test_cassette_fixture.yaml")
    assert os.environ["RECORDING_CONFIGURED"] == "VCR"


class TestCls:
    @pytest.mark.vcr
    def test_in_class(self, default_cassette_name):
        assert default_cassette_name == "TestCls.test_in_class"
        assert get("/cls") == b"/cls"


@pytest.mark.vcr
@pytest.mark.default_cassette("custom_name")
def test_default_cassette(vcr):
    assert get("/custom") == b"/custom"
    assert vcr._path.endswith("custom_name.yaml")


@pytest.mark.vcr("test_hello.yaml", record_mode="none")
def test_extra_cassette():
    assert get("/hello") == b"/hello"


def test_unmarked(vcr, vcr_markers, vcr_cassette_dir):
    assert vcr is None
    assert vcr_markers == []
    assert vcr_cassette_dir.replace("\\", "/").endswith("/cassettes/test_rec")
"#;

const PYTEST_VCR_TESTS: &str = r#"import pytest

from http_helper import get

pytestmark = pytest.mark.vcr(match_on=["path"])


def test_hello(vcr_cassette):
    assert get("/hello") == b"/hello"


class TestCls:
    def test_in_class(self, vcr_cassette_name, vcr_cassette_dir):
        assert vcr_cassette_name == "TestCls.test_in_class"
        assert vcr_cassette_dir.replace("\\", "/").endswith("/cassettes")
        assert get("/cls") == b"/cls"
"#;

/// Python with pytest, vcrpy and `module` importable, plus the `PYTHONPATH` that makes it so.
fn vcr_python(module: &str, dist: &str) -> Option<(String, Option<PathBuf>)> {
    let py = find_pytest_python()?;
    let extra = std::env::var_os(PLUGINS_DIR_ENV).map(|d| PathBuf::from(d).join(dist));
    let mut probe = Command::new(&py);
    probe.args(["-c", &format!("import vcr, {module}")]);
    if let Some(dir) = &extra {
        probe.env("PYTHONPATH", dir);
    }
    if probe.output().map(|o| o.status.success()).unwrap_or(false) {
        return Some((py, extra));
    }
    eprintln!("skipping: vcrpy or {dist} not importable (set {PLUGINS_DIR_ENV})");
    None
}

struct HttpServer {
    child: Child,
    port: String,
}

impl HttpServer {
    fn start(py: &str) -> Self {
        let mut child = Command::new(py)
            .args(["-c", SERVER])
            .stdout(Stdio::piped())
            .spawn()
            .expect("failed to start the test HTTP server");
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let port = line.trim().to_string();
        assert!(!port.is_empty(), "test HTTP server printed no port");
        Self { child, port }
    }
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn run_kyto(
    dir: &Path,
    py: &str,
    pythonpath: Option<&Path>,
    port: &str,
    args: &[&str],
) -> (Output, String, String) {
    let mut cmd = Command::new(kyto_bin());
    cmd.args([
        "--no-cache",
        "--color=no",
        "--python",
        py,
        "-p",
        "no:randomly",
    ])
    .args(args)
    .current_dir(dir)
    .env("VCR_PORT", port)
    .env_remove("PYTEST_ADDOPTS");
    if let Some(p) = pythonpath {
        cmd.env("PYTHONPATH", p);
    }
    let out = cmd.output().expect("failed to execute kyto");
    let so = String::from_utf8_lossy(&out.stdout).to_string();
    let se = String::from_utf8_lossy(&out.stderr).to_string();
    (out, so, se)
}

fn write(dir: &Path, rel: &str, body: &str) {
    let p = dir.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, body).unwrap();
}

fn assert_native(out: &Output, so: &str, se: &str, code: i32) {
    assert_eq!(
        out.status.code(),
        Some(code),
        "STDOUT:\n{so}\nSTDERR:\n{se}"
    );
    assert!(
        so.contains("kyto test session"),
        "must run natively:\n{so}\n{se}"
    );
    assert!(!se.contains("falling back to pytest"), "STDERR:\n{se}");
}

#[test]
fn recording_records_then_replays_cassettes() {
    let Some((py, pp)) = vcr_python("pytest_recording", "pytest-recording") else {
        return;
    };
    let tmp = temp_dir();
    let d = tmp.path();
    write(d, "http_helper.py", HTTP_HELPER);
    write(d, "conftest.py", RECORDING_CONFTEST);
    write(d, "test_rec.py", RECORDING_TESTS);
    let pp = pp.as_deref();

    // `test_extra_cassette` replays `test_hello.yaml`, so record that one first.
    let server = HttpServer::start(&py);
    let port = server.port.clone();
    let (out, so, se) = run_kyto(
        d,
        &py,
        pp,
        &port,
        &["--record-mode=once", "-k", "not extra"],
    );
    assert_native(&out, &so, &se, 0);
    let cassettes = d.join("cassettes").join("test_rec");
    for name in [
        "test_hello.yaml",
        "test_cassette_fixture.yaml",
        "TestCls.test_in_class.yaml",
        "custom_name.yaml",
    ] {
        assert!(cassettes.join(name).is_file(), "missing cassette {name}");
    }
    assert!(!cassettes.join("test_unmarked.yaml").exists());
    drop(server);

    // Server gone: every marked test replays from its cassette (default record mode "none").
    let (out, so, se) = run_kyto(d, &py, pp, &port, &["-v", "-n", "2"]);
    assert_native(&out, &so, &se, 0);
    assert!(so.contains("6 passed"), "{so}");

    // `--block-network` still lets marked tests replay.
    let (out, so, se) = run_kyto(d, &py, pp, &port, &["--block-network"]);
    assert_native(&out, &so, &se, 0);

    // A new request in "none" mode fails, as the cassette cannot be extended.
    write(
        d,
        "test_new.py",
        "import pytest\nfrom http_helper import get\n\n\n@pytest.mark.vcr\ndef test_new():\n    get('/new')\n",
    );
    let (out, so, se) = run_kyto(d, &py, pp, &port, &["test_new.py"]);
    assert_native(&out, &so, &se, 1);
    assert!(
        so.contains("CannotOverwriteExistingCassetteException"),
        "{so}"
    );
    fs::remove_file(d.join("test_new.py")).unwrap();

    // Same outcomes as pytest with the real plugin.
    let (out, so, se) = run_kyto(d, &py, pp, &port, &["--verify"]);
    assert_eq!(out.status.code(), Some(0), "STDOUT:\n{so}\nSTDERR:\n{se}");
    assert!(
        so.contains("all 6 test outcomes match"),
        "kyto --verify mismatch against pytest-recording:\nSTDOUT:\n{so}\nSTDERR:\n{se}"
    );
}

#[test]
fn recording_blocks_network_from_addopts_and_marks() {
    let Some((py, pp)) = vcr_python("pytest_recording", "pytest-recording") else {
        return;
    };
    let tmp = temp_dir();
    let d = tmp.path();
    write(d, "http_helper.py", HTTP_HELPER);
    write(
        d,
        "pytest.ini",
        "[pytest]\naddopts = --block-network --allowed-hosts=10.0.0.1,localhost\n",
    );
    write(
        d,
        "test_block.py",
        r#"import pytest

from http_helper import get


def test_blocked_by_flag(allowed_hosts, record_mode):
    assert allowed_hosts == ["10.0.0.1", "localhost"]
    assert record_mode == "none"
    with pytest.raises(RuntimeError, match=r"Network is disabled for host '127\.0\.0\.1' \(allowed hosts: "):
        get("/blocked")


@pytest.mark.block_network(allowed_hosts=["127.0.0.1"])
def test_mark_allows_host(allowed_hosts):
    assert allowed_hosts == ["127.0.0.1"]
    assert get("/ok") == b"/ok"


@pytest.mark.block_network(allow_private_ips=True)
def test_private_ips(allow_private_ips):
    assert allow_private_ips
    assert get("/private") == b"/private"


@pytest.mark.block_network("bad")
def test_bad_mark():
    pass
"#,
    );
    let server = HttpServer::start(&py);
    let (out, so, se) = run_kyto(d, &py, pp.as_deref(), &server.port, &["-rA"]);
    assert_native(&out, &so, &se, 1);
    assert!(so.contains("3 passed") && so.contains("1 error"), "{so}");
    assert!(so.contains("Invalid arguments to `block_network`"), "{so}");

    let (out, so, se) = run_kyto(d, &py, pp.as_deref(), &server.port, &["--verify"]);
    assert_eq!(out.status.code(), Some(0), "STDOUT:\n{so}\nSTDERR:\n{se}");
    assert!(so.contains("all 4 test outcomes match"), "{so}\n{se}");
}

#[test]
fn pytest_vcr_records_then_replays_cassettes() {
    let Some((py, pp)) = vcr_python("pytest_vcr", "pytest-vcr") else {
        return;
    };
    let tmp = temp_dir();
    let d = tmp.path();
    write(d, "http_helper.py", HTTP_HELPER);
    write(d, "test_pv.py", PYTEST_VCR_TESTS);
    let pp = pp.as_deref();

    let server = HttpServer::start(&py);
    let port = server.port.clone();
    let (out, so, se) = run_kyto(d, &py, pp, &port, &[]);
    assert_native(&out, &so, &se, 0);
    assert!(d.join("cassettes/test_hello.yaml").is_file());
    assert!(d.join("cassettes/TestCls.test_in_class.yaml").is_file());
    drop(server);

    let (out, so, se) = run_kyto(d, &py, pp, &port, &["--vcr-record=none"]);
    assert_native(&out, &so, &se, 0);
    assert!(so.contains("2 passed"), "{so}");

    // `--disable-vcr` skips playback, so the requests hit the stopped server.
    let (out, so, se) = run_kyto(d, &py, pp, &port, &["--disable-vcr"]);
    assert_native(&out, &so, &se, 1);
    assert!(so.contains("2 failed"), "{so}");

    // pytest-recording's flags don't exist next to pytest-vcr.
    let (out, so, se) = run_kyto(
        d,
        &py,
        pp,
        &port,
        &["--fallback=never", "--record-mode=none"],
    );
    assert_eq!(out.status.code(), Some(4), "STDOUT:\n{so}\nSTDERR:\n{se}");
    assert!(se.contains("unrecognized arguments: --record-mode"), "{se}");

    let (out, so, se) = run_kyto(d, &py, pp, &port, &["--verify", "--vcr-record=none"]);
    assert_eq!(out.status.code(), Some(0), "STDOUT:\n{so}\nSTDERR:\n{se}");
    assert!(so.contains("all 2 test outcomes match"), "{so}\n{se}");
}

#[test]
fn disabled_recording_plugin_drops_flags_and_marks() {
    let Some((py, pp)) = vcr_python("pytest_recording", "pytest-recording") else {
        return;
    };
    let tmp = temp_dir();
    let d = tmp.path();
    write(
        d,
        "test_m.py",
        "import pytest\n\n\n@pytest.mark.vcr\ndef test_marked():\n    pass\n",
    );
    let pp = pp.as_deref();

    let (out, so, se) = run_kyto(
        d,
        &py,
        pp,
        "0",
        &["-p", "no:recording", "--fallback=never", "--block-network"],
    );
    assert_eq!(out.status.code(), Some(4), "STDOUT:\n{so}\nSTDERR:\n{se}");
    assert!(
        se.contains("unrecognized arguments: --block-network"),
        "{se}"
    );

    let (out, so, se) = run_kyto(d, &py, pp, "0", &["-p", "no:recording", "--strict-markers"]);
    assert_native(&out, &so, &se, 2);
    assert!(
        so.contains("'vcr' not found in `markers` configuration option"),
        "{so}"
    );

    let (out, so, se) = run_kyto(d, &py, pp, "0", &["--strict-markers"]);
    assert_native(&out, &so, &se, 0);
}
