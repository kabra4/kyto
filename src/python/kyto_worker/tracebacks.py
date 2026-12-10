"""Traceback formatting that hides worker frames."""

from __future__ import annotations

import linecache
import os
from typing import Any, List, Tuple

from kyto_worker.state import _WORKER_FILES

# `-l` / `--showlocals`: list each frame's local variables under it, as pytest does.
SHOW_LOCALS = False


def _format_traceback(exc_type: type, exc_val: BaseException, exc_tb: Any, style: str, rootdir: str) -> Tuple[str, str]:
    short_msg = f"{exc_type.__name__}: {exc_val}" if str(exc_val) else exc_type.__name__
    if style == "no":
        return short_msg, ""
    if getattr(exc_val, "pytrace", True) is False:
        # `pytest.fail(..., pytrace=False)` and kyto's own errors: the message alone.
        return short_msg, str(exc_val)

    # Filter out worker internal frames and frames marked `__tracebackhide__ = True`.
    frames = []
    any_user_hidden = False
    tb = exc_tb
    while tb is not None:
        frame = tb.tb_frame
        fname = os.path.realpath(frame.f_code.co_filename)
        hidden = frame.f_locals.get("__tracebackhide__", False)
        if fname not in _WORKER_FILES:
            if hidden:
                any_user_hidden = True
            else:
                frames.append((frame, tb.tb_lineno))
        tb = tb.tb_next

    if not frames and any_user_hidden and style in ("short", "long"):
        # Every frame outside kyto hides itself: pytest shows the exception alone.
        lines = _exception_lines(exc_type, exc_val)
        lines.append("All traceback entries are hidden. Pass `--full-trace` to see hidden and internal frames.")
        return short_msg, "\n".join(lines)

    if not frames and exc_tb is not None:
        # Fallback if everything was filtered
        tb = exc_tb
        while tb is not None:
            frames.append((tb.tb_frame, tb.tb_lineno))
            tb = tb.tb_next

    def rel_file(f: str) -> str:
        try:
            return os.path.relpath(f, rootdir)
        except ValueError:
            return f

    if style == "line":
        if frames:
            f, ln = frames[-1]
            first_line = str(exc_val).splitlines()[0] if str(exc_val) else ""
            detail = f"{exc_type.__name__}: {first_line}" if first_line else exc_type.__name__
            return short_msg, f"{rel_file(f.f_code.co_filename)}:{ln}: {detail}"
        return short_msg, short_msg

    lines: List[str] = []
    for idx, (frame, lineno) in enumerate(frames):
        raw_fn = frame.f_code.co_filename
        display_fn = rel_file(raw_fn)
        func_name = frame.f_code.co_name
        src_line = linecache.getline(raw_fn, lineno).rstrip("\n")

        if style == "long":
            lines.append(f"{display_fn}:{lineno}: in {func_name}")
            start_ln = max(1, lineno - 2)
            end_ln = lineno + 2
            for ln in range(start_ln, end_ln + 1):
                txt = linecache.getline(raw_fn, ln).rstrip("\n")
                if not txt and ln != lineno:
                    continue
                prefix = "> " if ln == lineno else "  "
                lines.append(f"{prefix}{txt}")
        else:
            # short style
            lines.append(f"{display_fn}:{lineno}: in {func_name}")
            if src_line.strip():
                lines.append(f"    {src_line.strip()}")

        if idx == len(frames) - 1:
            lines.extend(_exception_lines(exc_type, exc_val))

        if SHOW_LOCALS:
            local_lines = _format_locals(frame.f_locals)
            if style == "long":
                if local_lines:
                    lines.append("")
                lines.extend(local_lines)
            else:
                lines.extend(" " * 8 + ln for ln in local_lines)

    return short_msg, "\n".join(lines)


def _exception_lines(exc_type: type, exc_val: BaseException) -> List[str]:
    """The `E   ` lines: the exception, then its PEP 678 notes (`add_note`), as pytest shows."""
    exc_lines = str(exc_val).splitlines()
    if exc_lines:
        lines = [f"E   {exc_type.__name__}: {exc_lines[0]}"]
        lines.extend(f"E   {extra}" for extra in exc_lines[1:])
    else:
        lines = [f"E   {exc_type.__name__}"]
    notes = getattr(exc_val, "__notes__", None)
    if isinstance(notes, (list, tuple)):
        for note in notes:
            if isinstance(note, str):
                lines.extend(f"E   {ln}" for ln in note.splitlines())
    return lines


def _format_locals(f_locals: Any) -> List[str]:
    """pytest's `repr_locals`: sorted names, `@` helper names hidden, reprs cut to 240 chars."""
    out: List[str] = []
    for name in sorted(k for k in f_locals if not k.startswith("@")):
        if name == "__builtins__":
            out.append("__builtins__ = <builtins>")
        else:
            out.append(f"{name:<10} = {_saferepr(f_locals[name])}")
    return out


def _saferepr(obj: Any, maxsize: int = 240) -> str:
    try:
        s = repr(obj)
    except BaseException as exc:
        s = f"<[{type(exc).__name__}({exc!r}) raised in repr()] {type(obj).__name__} object at 0x{id(obj):x}>"
    if len(s) > maxsize:
        i = max(0, (maxsize - 3) // 2)
        j = max(0, maxsize - 3 - i)
        s = s[:i] + "..." + s[len(s) - j :]
    return s
