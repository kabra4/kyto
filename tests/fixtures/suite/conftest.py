import pytest

EVENTS = []


@pytest.fixture(scope="session")
def session_db():
    EVENTS.append("session_setup")
    conn = {"opened": True, "queries": 0}
    yield conn
    conn["opened"] = False
    EVENTS.append("session_teardown")


@pytest.fixture(scope="module")
def module_counter():
    state = {"count": 0}
    yield state


@pytest.fixture
def sample_list():
    return [1, 2, 3]


@pytest.fixture(params=["alpha", "beta"])
def env_name(request):
    return request.param


@pytest.fixture
def doubled_indirect(request):
    return request.param * 2


@pytest.fixture(autouse=True)
def track_autouse(request):
    EVENTS.append(f"autouse:{request.node.name}")
    yield
