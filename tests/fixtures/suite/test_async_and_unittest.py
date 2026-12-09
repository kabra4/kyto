import asyncio
import unittest
import pytest


@pytest.fixture
async def async_resource():
    await asyncio.sleep(0.001)
    res = {"ready": True}
    yield res
    res["ready"] = False


async def test_async_fn(async_resource):
    await asyncio.sleep(0.001)
    assert async_resource["ready"] is True


class TestPlainClass:
    def setup_method(self, method):
        self.items = [1, 2]

    def teardown_method(self, method):
        self.items.clear()

    def test_one(self):
        assert self.items == [1, 2]

    def test_two(self, sample_list):
        assert len(self.items) + len(sample_list) == 5


class LegacyUnitTests(unittest.TestCase):
    log = []

    @classmethod
    def setUpClass(cls):
        cls.log.append("setup_class")

    @classmethod
    def tearDownClass(cls):
        cls.log.append("teardown_class")

    def setUp(self):
        self.value = 21

    def test_double(self):
        self.assertEqual(self.value * 2, 42)
        self.assertIn("setup_class", self.log)

    @unittest.skip("legacy skip")
    def test_ut_skip(self):
        self.fail("should not run")
