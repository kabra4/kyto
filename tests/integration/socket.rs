//! Built-in pytest-socket: its flags, marks, fixtures and hooks run natively, with `--verify`
//! parity against pytest.
//!
//! Needs a Python with pytest, and `$KYTO_TEST_MOCK_PLUGINS_DIR/pytest-socket` (CI installs it
//! there so other suites don't run with it active). Tests skip otherwise. Only loopback
//! connections are made; blocked connects fail before reaching the network.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use crate::common::{find_pytest_python, kyto_bin, temp_dir};

const PLUGINS_DIR_ENV: &str = "KYTO_TEST_MOCK_PLUGINS_DIR";

const SOCKET_TESTS: &str = r#"import socket

import pytest
from pytest_socket import SocketBlockedError, SocketConnectBlockedError


def test_blocked_by_default():
    with pytest.raises(SocketBlockedError):
        socket.socket(socket.AF_INET, socket.SOCK_STREAM)


def test_getaddrinfo_blocked():
    with pytest.raises(SocketBlockedError):
        socket.getaddrinfo("localhost", 80)


@pytest.mark.enable_socket
def test_enable_mark():
    socket.socket().close()


def test_enable_fixture(socket_enabled):
    socket.socket().close()


@pytest.fixture
def needs_net(socket_enabled):
    return 1


def test_enable_fixture_through_another_fixture(needs_net):
    socket.socket().close()


@pytest.mark.allow_hosts(["127.0.0.1"])
def test_allow_hosts_mark():
    srv = socket.create_server(("127.0.0.1", 0))
    c = socket.socket()
    c.connect(srv.getsockname())
    c.close()
    srv.close()
    with pytest.raises(SocketConnectBlockedError):
        socket.socket().connect(("10.255.255.1", 9))


@pytest.mark.disable_socket
def test_disable_mark():
    with pytest.raises(SocketBlockedError):
        socket.socket()


def test_disabled_fixture(socket_disabled):
    with pytest.raises(SocketBlockedError):
        socket.socket()


def test_option(pytestconfig):
    assert pytestconfig.getoption("--disable-socket") is True
    assert pytestconfig.getoption("force_enable_socket") is False


def test_fails_on_network():
    socket.socket()
"#;

const ALLOW_HOSTS_TESTS: &str = r#"import socket

import pytest
from pytest_socket import SocketConnectBlockedError


def test_loopback_allowed():
    srv = socket.create_server(("127.0.0.1", 0))
    c = socket.socket()
    c.connect(srv.getsockname())
    c.close()
    srv.close()


def test_other_host_blocked():
    with pytest.raises(SocketConnectBlockedError):
        socket.socket().connect(("10.255.255.1", 9))
"#;

/// Python with pytest, plus `PYTHONPATH` with the pytest-socket dir.
fn socket_python() -> Option<(String, OsString)> {
    let py = find_pytest_python()?;
    let Some(root) = std::env::var_os(PLUGINS_DIR_ENV).map(PathBuf::from) else {
        eprintln!("skipping: {PLUGINS_DIR_ENV} not set");
        return None;
    };
    let dir = root.join("pytest-socket");
    if !dir.is_dir() {
        eprintln!("skipping: {} missing", dir.display());
        return None;
    }
    Some((py, std::env::join_paths([dir]).unwrap()))
}

fn run_kyto(
    dir: &Path,
    py: &str,
    pythonpath: &OsString,
    args: &[&str],
) -> (Output, String, String) {
    let out = Command::new(kyto_bin())
        .args([
            "--no-cache",
            "--color=no",
            "--python",
            py,
            "-p",
            "no:randomly",
        ])
        .args(args)
        .current_dir(dir)
        .env("PYTHONPATH", pythonpath)
        .env_remove("PYTEST_ADDOPTS")
        .output()
        .expect("failed to execute kyto");
    let so = String::from_utf8_lossy(&out.stdout).to_string();
    let se = String::from_utf8_lossy(&out.stderr).to_string();
    (out, so, se)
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
fn pytest_socket_runs_natively_and_matches_pytest() {
    let Some((py, pp)) = socket_python() else {
        return;
    };
    let tmp = temp_dir();
    let d = tmp.path();
    fs::write(d.join("test_socket.py"), SOCKET_TESTS).unwrap();

    let args = ["--fallback=never", "--strict-markers", "--disable-socket"];
    let (out, so, se) = run_kyto(d, &py, &pp, &args);
    assert_native(&out, &so, &se, 1);
    assert!(so.contains("1 failed, 9 passed"), "{so}");
    // Every blocked call warns, once per test, as in pytest.
    assert!(so.contains("6 warnings"), "{so}");

    let (out, so, se) = run_kyto(
        d,
        &py,
        &pp,
        &["--fallback=never", "--disable-socket", "-n", "2"],
    );
    assert_native(&out, &so, &se, 1);
    assert!(so.contains("1 failed, 9 passed"), "{so}");

    let (out, so, se) = run_kyto(d, &py, &pp, &["--verify", "--disable-socket"]);
    assert_eq!(out.status.code(), Some(0), "STDOUT:\n{so}\nSTDERR:\n{se}");
    assert!(
        so.contains("all 10 test outcomes match"),
        "kyto --verify mismatch against the real plugin:\nSTDOUT:\n{so}\nSTDERR:\n{se}"
    );

    // Without `--disable-socket` nothing is blocked.
    let (out, so, se) = run_kyto(d, &py, &pp, &["--fallback=never", "-k", "fails_on_network"]);
    assert_native(&out, &so, &se, 0);
}

#[test]
fn pytest_socket_flags_from_addopts_and_conftest_calls() {
    let Some((py, pp)) = socket_python() else {
        return;
    };
    let tmp = temp_dir();
    let d = tmp.path();
    fs::write(
        d.join("pytest.ini"),
        "[pytest]\naddopts = --disable-socket --allow-hosts=127.0.0.1\n",
    )
    .unwrap();
    fs::write(d.join("test_hosts.py"), ALLOW_HOSTS_TESTS).unwrap();
    let (out, so, se) = run_kyto(d, &py, &pp, &["--fallback=never"]);
    assert_native(&out, &so, &se, 0);
    assert!(so.contains("2 passed"), "{so}");
    let (out, so, se) = run_kyto(d, &py, &pp, &["--verify"]);
    assert_eq!(out.status.code(), Some(0), "STDOUT:\n{so}\nSTDERR:\n{se}");
    assert!(so.contains("all 2 test outcomes match"), "{so}");

    // A conftest hook calling pytest_socket directly (as Home Assistant does) keeps its rules.
    let sub = d.join("sub");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("pytest.ini"), "[pytest]\n").unwrap();
    fs::write(
        sub.join("conftest.py"),
        "import pytest_socket\n\n\ndef pytest_runtest_setup():\n    \
         pytest_socket.disable_socket()\n",
    )
    .unwrap();
    fs::write(
        sub.join("test_conftest.py"),
        "import socket\n\nimport pytest\nfrom pytest_socket import SocketBlockedError\n\n\n\
         def test_blocked():\n    with pytest.raises(SocketBlockedError):\n        \
         socket.socket()\n\n\n@pytest.mark.enable_socket\ndef test_mark_wins():\n    \
         socket.socket().close()\n",
    )
    .unwrap();
    let (out, so, se) = run_kyto(&sub, &py, &pp, &["--verify"]);
    assert_eq!(out.status.code(), Some(0), "STDOUT:\n{so}\nSTDERR:\n{se}");
    assert!(so.contains("all 2 test outcomes match"), "{so}");
}

#[test]
fn pytest_socket_flags_need_the_plugin() {
    let Some((py, pp)) = socket_python() else {
        return;
    };
    let tmp = temp_dir();
    let d = tmp.path();
    fs::write(
        d.join("test_x.py"),
        "import pytest\n\n\n@pytest.mark.enable_socket\ndef test_x():\n    pass\n",
    )
    .unwrap();

    // `-p no:socket`: the flags don't exist, as in pytest.
    let (out, so, se) = run_kyto(
        d,
        &py,
        &pp,
        &["--fallback=never", "-p", "no:socket", "--disable-socket"],
    );
    assert_eq!(out.status.code(), Some(4), "STDOUT:\n{so}\nSTDERR:\n{se}");
    assert!(
        se.contains("unrecognized arguments: --disable-socket"),
        "{se}"
    );

    // Not installed: same, and its marks are unknown under `--strict-markers`.
    let empty = OsString::new();
    let (out, so, se) = run_kyto(d, &py, &empty, &["--fallback=never", "--allow-unix-socket"]);
    assert_eq!(out.status.code(), Some(4), "STDOUT:\n{so}\nSTDERR:\n{se}");
    let (out, so, se) = run_kyto(
        d,
        &py,
        &pp,
        &["--fallback=never", "-p", "no:socket", "--strict-markers"],
    );
    assert_native(&out, &so, &se, 2);
    assert!(
        so.contains("'enable_socket' not found in `markers` configuration option"),
        "{so}"
    );
}
