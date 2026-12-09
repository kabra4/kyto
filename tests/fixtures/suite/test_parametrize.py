import pytest


@pytest.mark.parametrize("a,b,expected", [
    (1, 2, 3),
    (10, 20, 30),
    pytest.param(-1, 1, 0, id="cancel_out"),
])
def test_add(a, b, expected):
    assert a + b == expected


@pytest.mark.parametrize("x", [1, 2])
@pytest.mark.parametrize("y", ["a", "b"])
def test_stacked(x, y):
    assert isinstance(x, int) and isinstance(y, str)


@pytest.mark.parametrize("n", list(range(3)))
def test_dynamic_range(n):
    assert 0 <= n < 3


@pytest.mark.parametrize("doubled_indirect", [3, 5], indirect=True)
def test_indirect_parametrize(doubled_indirect):
    assert doubled_indirect in (6, 10)


@pytest.mark.parametrize(
    "val",
    [
        pytest.param(10, id="ok"),
        pytest.param(0, id="known_bad", marks=pytest.mark.xfail(reason="zero fails")),
        pytest.param(-1, id="skip_neg", marks=pytest.mark.skip(reason="negative skipped")),
    ],
)
def test_param_marks(val):
    assert val > 0


def pytest_generate_tests(metafunc):
    if "generated_val" in metafunc.fixturenames:
        metafunc.parametrize("generated_val", [100, 200])


def test_hook_generated(generated_val):
    assert generated_val >= 100
