import pytest

pytestmark = pytest.mark.unit


@pytest.mark.slow
def test_marked_slow():
    assert 2 * 2 == 4


@pytest.mark.db
def test_marked_db():
    assert True


@pytest.mark.skip(reason="feature disabled")
def test_static_skip():
    assert False


@pytest.mark.skipif("1 + 1 == 2", reason="string condition true")
def test_skipif_str():
    assert False


@pytest.mark.skipif(False, reason="should run")
def test_skipif_false():
    assert True


def test_runtime_skip():
    pytest.skip("decided at runtime")


@pytest.mark.xfail(reason="known bug", raises=ZeroDivisionError)
def test_xfail_expected():
    _ = 1 / 0


@pytest.mark.xfail(reason="not run", run=False)
def test_xfail_notrun():
    raise RuntimeError("must not execute")


@pytest.mark.xfail(reason="accidentally fixed")
def test_xpass_non_strict():
    assert 1 == 1


def test_runtime_xfail():
    pytest.xfail("runtime xfail")
