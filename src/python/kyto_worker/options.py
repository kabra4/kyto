"""`pytest_addoption` parser shims."""

from __future__ import annotations

from typing import TYPE_CHECKING, Any, Dict, List, Optional, Sequence, Tuple

from kyto_worker.outcomes import _KytoUsageError

if TYPE_CHECKING:
    import argparse
    import pathlib


_OPTION_NOTSET = object()


def _make_silent_arg_parser() -> Any:
    import argparse

    class _SilentArgParser(argparse.ArgumentParser):
        def error(self, message: str) -> None:  # type: ignore[override]
            raise _KytoUsageError(message)

        def exit(self, status: int = 0, message: Optional[str] = None) -> None:  # type: ignore[override]
            raise _KytoUsageError(message or f"argument parsing failed (status {status})")

    return _SilentArgParser(prog="kyto", add_help=False, conflict_handler="resolve")


class _OptionGroup:
    def __init__(self, parser: "_Parser", name: str, description: str = "") -> None:
        self._parser = parser
        self.name = name
        self.description = description

    def addoption(self, *opts: str, **attrs: Any) -> None:
        self._parser.addoption(*opts, **attrs)


class _Parser:
    """Pytest-compatible `Parser` passed to `pytest_addoption(parser)`."""

    _TYPE_ALIASES: Dict[str, Any] = {
        "string": str,
        "str": str,
        "int": int,
        "float": float,
        "bool": lambda s: str(s).strip().lower() in ("1", "true", "yes", "on"),
    }

    def __init__(self) -> None:
        self._ap: Any = None
        self._groups: Dict[str, _OptionGroup] = {}
        self._opt_to_dest: Dict[str, str] = {}
        self._registered_opts: List[Tuple[Tuple[str, ...], Dict[str, Any]]] = []
        self._ini_specs: Dict[str, Tuple[str, Any]] = {}

    def getgroup(self, name: str, description: str = "", after: Optional[str] = None) -> _OptionGroup:
        if name not in self._groups:
            self._groups[name] = _OptionGroup(self, name, description)
        return self._groups[name]

    def addoption(self, *opts: str, **attrs: Any) -> None:
        if self._ap is None:
            self._ap = _make_silent_arg_parser()
        kw = dict(attrs)
        t = kw.get("type")
        if isinstance(t, str) and t in self._TYPE_ALIASES:
            kw["type"] = self._TYPE_ALIASES[t]
        action = self._ap.add_argument(*opts, **kw)
        dest = action.dest
        self._registered_opts.append((opts, kw))
        self._opt_to_dest[dest] = dest
        self._opt_to_dest[dest.replace("_", "-")] = dest
        for opt in opts:
            self._opt_to_dest[opt] = dest
            stripped = opt.lstrip("-")
            if stripped:
                self._opt_to_dest[stripped] = dest
                self._opt_to_dest[stripped.replace("-", "_")] = dest

    def addini(
        self,
        name: str,
        help: str = "",
        type: Optional[str] = None,
        default: Any = _OPTION_NOTSET,
    ) -> None:
        ini_type = type or "string"
        if default is _OPTION_NOTSET:
            if ini_type in ("linelist", "args", "paths", "pathlist"):
                default = []
            elif ini_type == "bool":
                default = False
            elif ini_type == "int":
                default = 0
            elif ini_type == "float":
                default = 0.0
            else:
                default = ""
        self._ini_specs[name] = (ini_type, default)

    def parse_options(self, tokens: Sequence[str], strict_unknown: bool = True) -> Tuple[Any, List[str]]:
        """Parse CLI tokens using registered options, returning `(namespace, remaining_positionals)`."""
        ap = _make_silent_arg_parser()
        for opts, kw in self._registered_opts:
            ap.add_argument(*opts, **kw)
        ap.add_argument("__kyto_targets__", nargs="*")

        try:
            ns, unknown = ap.parse_known_intermixed_args(list(tokens))
        except TypeError:
            # Fallback if a custom option uses nargs='*'/'+' which intermixed doesn't allow
            ns, unknown = ap.parse_known_args(list(tokens))

        if strict_unknown and unknown:
            raise _KytoUsageError(f"unrecognized arguments: {' '.join(unknown)}")

        targets = list(getattr(ns, "__kyto_targets__", []))
        if hasattr(ns, "__kyto_targets__"):
            delattr(ns, "__kyto_targets__")
        return ns, targets


class _InvocationParams:
    def __init__(self, args: Sequence[str], rootdir: str) -> None:
        self.args = tuple(args)
        self._rootdir = rootdir
        self._dir: Optional[pathlib.Path] = None

    @property
    def dir(self) -> pathlib.Path:
        if self._dir is None:
            import pathlib

            self._dir = pathlib.Path(self._rootdir)
        return self._dir
