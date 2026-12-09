import pytest


def test_comparisons():
    x = 10
    assert x == 10
    assert x != 5
    assert 0 <= x < 20
    assert "a" in "abc"
    assert "z" not in "abc"
    assert None is None
    assert x is not None


def test_boolean_short_circuit():
    called = []

    def side_effect():
        called.append(1)
        return True

    assert True or side_effect()
    assert called == []

    assert not (False and side_effect())
    assert called == []


def test_walrus_and_multiline_assert():
    assert (n := len([10, 20, 30])) == 3
    assert n == 3
    assert (
        n + 1
        == 4
    )


def test_call_and_approx():
    assert isinstance(42, int)
    assert 0.1 + 0.2 == pytest.approx(0.3)
    assert {"a": 1.0000001} == pytest.approx({"a": 1.0})


def test_raises_and_warns():
    with pytest.raises(ValueError, match=r"bad \d+"):
        raise ValueError("bad 42")

    import warnings

    with pytest.warns(UserWarning, match="deprecated"):
        warnings.warn("this API is deprecated", UserWarning)
