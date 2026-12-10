"""`pytest_django.asserts`: Django's `TestCase` assertion methods as plain functions."""

from __future__ import annotations

from functools import wraps
from typing import Any, Callable, List

from django.contrib.messages.test import MessagesTestMixin
from django.test import LiveServerTestCase, SimpleTestCase, TestCase, TransactionTestCase


class MessagesTestCase(MessagesTestMixin, TestCase):
    pass


test_case = MessagesTestCase("run")


def _wrapper(name: str) -> Callable[..., Any]:
    func = getattr(test_case, name)

    @wraps(func)
    def assertion_func(*args: Any, **kwargs: Any) -> Any:
        return func(*args, **kwargs)

    return assertion_func


__all__: List[str] = []
assertions_names = set()
for _cls in (TestCase, SimpleTestCase, LiveServerTestCase, TransactionTestCase, MessagesTestMixin):
    assertions_names.update(attr for attr in vars(_cls) if attr.startswith("assert"))

for assert_func in sorted(assertions_names):
    globals()[assert_func] = _wrapper(assert_func)
    __all__.append(assert_func)
