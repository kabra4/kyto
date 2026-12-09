import logging
import os
import warnings
import pytest


def test_session_and_module_scope_one(session_db, module_counter):
    assert session_db["opened"] is True
    session_db["queries"] += 1
    module_counter["count"] += 1
    assert module_counter["count"] == 1


def test_session_and_module_scope_two(session_db, module_counter):
    assert session_db["queries"] >= 1
    module_counter["count"] += 1
    assert module_counter["count"] == 2


def test_tmp_path_and_tmpdir(tmp_path, tmpdir):
    p = tmp_path / "hello.txt"
    p.write_text("amerim")
    assert p.read_text() == "amerim"

    d = tmpdir.join("sub.txt")
    d.write("legacy")
    assert d.read() == "legacy"


def test_capsys(capsys):
    print("stdout line")
    import sys

    print("stderr line", file=sys.stderr)
    captured = capsys.readouterr()
    assert captured.out == "stdout line\n"
    assert captured.err == "stderr line\n"


def test_monkeypatch(monkeypatch):
    monkeypatch.setenv("AMERIM_TEST_VAR", "rust_fast")
    assert os.environ["AMERIM_TEST_VAR"] == "rust_fast"

    d = {"k": 1}
    monkeypatch.setitem(d, "k", 99)
    assert d["k"] == 99


def test_monkeypatch_undone():
    assert "AMERIM_TEST_VAR" not in os.environ


def test_caplog(caplog):
    logger = logging.getLogger("amerim.demo")
    with caplog.at_level(logging.INFO, logger="amerim.demo"):
        logger.info("hello log")
    assert "hello log" in caplog.messages


def test_recwarn(recwarn):
    warnings.warn("watch out", UserWarning)
    w = recwarn.pop(UserWarning)
    assert "watch out" in str(w.message)


def test_request_dynamic_and_finalizer(request):
    cleaned = []
    request.addfinalizer(lambda: cleaned.append("done"))
    val = request.getfixturevalue("sample_list")
    assert val == [1, 2, 3]
    assert request.node.name == "test_request_dynamic_and_finalizer"


@pytest.fixture
def prep_marker(request):
    request.node._prepped = True


@pytest.mark.usefixtures("prep_marker")
def test_usefixtures(request):
    assert getattr(request.node, "_prepped", False) is True


def test_parametrized_fixture(env_name):
    assert env_name in ("alpha", "beta")
