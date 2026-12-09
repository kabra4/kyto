"""`mocker` fixture (pytest-mock compatible)."""

from __future__ import annotations

import inspect
import unittest.mock as _umock
from typing import Any, List, Optional, Tuple


async def _async_noop(*args: Any, **kwargs: Any) -> None:
    return None


class _MockerPatcher:
    """Callable `mocker.patch` with `.object`, `.dict`, `.multiple`, and `.stopall`."""

    def __init__(self, mocker: "_MockerFixture") -> None:
        self._mocker = mocker

    def _start_and_track(self, patcher: Any) -> Any:
        mocked = patcher.start()
        self._mocker._patches.append((patcher, mocked))
        return mocked

    def __call__(
        self,
        target: str,
        new: Any = _umock.DEFAULT,
        spec: Any = None,
        create: bool = False,
        spec_set: Any = None,
        autospec: Any = None,
        new_callable: Any = None,
        **kwargs: Any,
    ) -> Any:
        p = _umock.patch(
            target,
            new=new,
            spec=spec,
            create=create,
            spec_set=spec_set,
            autospec=autospec,
            new_callable=new_callable,
            **kwargs,
        )
        return self._start_and_track(p)

    def object(
        self,
        target: Any,
        attribute: str,
        new: Any = _umock.DEFAULT,
        spec: Any = None,
        create: bool = False,
        spec_set: Any = None,
        autospec: Any = None,
        new_callable: Any = None,
        **kwargs: Any,
    ) -> Any:
        p = _umock.patch.object(
            target,
            attribute,
            new=new,
            spec=spec,
            create=create,
            spec_set=spec_set,
            autospec=autospec,
            new_callable=new_callable,
            **kwargs,
        )
        return self._start_and_track(p)

    def dict(
        self,
        in_dict: Any,
        values: Any = (),
        clear: bool = False,
        **kwargs: Any,
    ) -> Any:
        p = _umock.patch.dict(in_dict, values=values, clear=clear, **kwargs)
        return self._start_and_track(p)

    def multiple(
        self,
        target: Any,
        spec: Any = None,
        create: bool = False,
        spec_set: Any = None,
        autospec: Any = None,
        new_callable: Any = None,
        **kwargs: Any,
    ) -> Any:
        p = _umock.patch.multiple(
            target,
            spec=spec,
            create=create,
            spec_set=spec_set,
            autospec=autospec,
            new_callable=new_callable,
            **kwargs,
        )
        return self._start_and_track(p)

    def stopall(self) -> None:
        self._mocker.stopall()


class _MockerFixture:
    """Built-in `pytest-mock` compatible `mocker` fixture backed by `unittest.mock`."""

    Mock = _umock.Mock
    MagicMock = _umock.MagicMock
    AsyncMock = _umock.AsyncMock
    NonCallableMock = _umock.NonCallableMock
    NonCallableMagicMock = _umock.NonCallableMagicMock
    PropertyMock = _umock.PropertyMock
    ANY = _umock.ANY
    DEFAULT = _umock.DEFAULT
    call = _umock.call
    sentinel = _umock.sentinel
    mock_open = staticmethod(_umock.mock_open)
    create_autospec = staticmethod(_umock.create_autospec)
    seal = staticmethod(_umock.seal)

    def __init__(self) -> None:
        self._patches: List[Tuple[Any, Any]] = []
        self._mocks: List[Any] = []
        self.patch = _MockerPatcher(self)

    def spy(self, obj: Any, name: str) -> Any:
        original = getattr(obj, name)
        raw = inspect.getattr_static(obj, name, None)
        is_unbound_class_method = (
            inspect.isclass(obj)
            and not isinstance(raw, (staticmethod, classmethod))
            and inspect.isfunction(raw)
        )
        is_async = inspect.iscoroutinefunction(original) or (
            is_unbound_class_method and inspect.iscoroutinefunction(raw)
        )

        if is_async:
            spy_mock: Any = _umock.AsyncMock()
            spy_mock.spy_return = None
            spy_mock.spy_return_list = []
            spy_mock.spy_exception = None

            async def _async_side_effect(*args: Any, **kwargs: Any) -> Any:
                try:
                    res = await original(*args, **kwargs)
                except BaseException as exc:
                    spy_mock.spy_exception = exc
                    raise
                spy_mock.spy_return = res
                spy_mock.spy_return_list.append(res)
                return res

            spy_mock.side_effect = _async_side_effect
            if is_unbound_class_method:
                async def _cls_async_proxy(*args: Any, **kwargs: Any) -> Any:
                    return await spy_mock(*args, **kwargs)

                self.patch.object(obj, name, new=_cls_async_proxy)
            else:
                self.patch.object(obj, name, new=spy_mock)
        else:
            spy_mock = _umock.MagicMock()
            spy_mock.spy_return = None
            spy_mock.spy_return_list = []
            spy_mock.spy_exception = None

            def _sync_side_effect(*args: Any, **kwargs: Any) -> Any:
                try:
                    res = original(*args, **kwargs)
                except BaseException as exc:
                    spy_mock.spy_exception = exc
                    raise
                spy_mock.spy_return = res
                spy_mock.spy_return_list.append(res)
                return res

            spy_mock.side_effect = _sync_side_effect
            if is_unbound_class_method:
                def _cls_sync_proxy(*args: Any, **kwargs: Any) -> Any:
                    return spy_mock(*args, **kwargs)

                self.patch.object(obj, name, new=_cls_sync_proxy)
            else:
                self.patch.object(obj, name, new=spy_mock)

        self._mocks.append(spy_mock)
        return spy_mock

    def stub(self, name: Optional[str] = None) -> Any:
        def _stub(*args: Any, **kwargs: Any) -> Any:
            return None

        m = _umock.MagicMock(spec=_stub, name=name)
        self._mocks.append(m)
        return m

    def async_stub(self, name: Optional[str] = None) -> Any:
        m = _umock.AsyncMock(spec=_async_noop, name=name)
        self._mocks.append(m)
        return m

    def resetall(self, *, return_value: bool = False, side_effect: bool = False) -> None:
        seen = set()
        for _, m in self._patches:
            if id(m) not in seen and hasattr(m, "reset_mock"):
                seen.add(id(m))
                m.reset_mock(return_value=return_value, side_effect=side_effect)
        for m in self._mocks:
            if id(m) not in seen and hasattr(m, "reset_mock"):
                seen.add(id(m))
                m.reset_mock(return_value=return_value, side_effect=side_effect)

    def stop(self, mock: Any) -> None:
        for idx in range(len(self._patches) - 1, -1, -1):
            patcher, mocked = self._patches[idx]
            if mocked is mock:
                patcher.stop()
                self._patches.pop(idx)
                return
        raise ValueError(f"stop() argument is not a mock created by this mocker: {mock!r}")

    def stopall(self) -> None:
        for patcher, _ in reversed(self._patches):
            try:
                patcher.stop()
            except RuntimeError:
                pass
        self._patches.clear()
        self._mocks.clear()
