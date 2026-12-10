"""Assertion explanation helpers and the `_E*` lazy expression tree used by rewritten asserts."""

from __future__ import annotations

from typing import Any, Callable, List, Optional, Tuple


def _safe_repr(obj: Any, max_len: int = 240) -> str:
    try:
        r = repr(obj)
    except Exception as exc:
        r = f"<unreprable {type(obj).__name__}: {exc}>"
    if len(r) > max_len:
        return r[: max_len - 3] + "..."
    return r


def _format_eq_diff(lhs: Any, rhs: Any) -> List[str]:
    lines: List[str] = []
    try:
        if isinstance(lhs, dict) and isinstance(rhs, dict):
            common_diff = [k for k in lhs if k in rhs and lhs[k] != rhs[k]]
            left_only = [k for k in lhs if k not in rhs]
            right_only = [k for k in rhs if k not in lhs]
            if common_diff:
                lines.append("Differing items:")
                for k in common_diff[:10]:
                    lines.append(f"  {k!r}: {_safe_repr(lhs[k], 120)} != {_safe_repr(rhs[k], 120)}")
            if left_only:
                lines.append("Left contains more items:")
                for k in left_only[:10]:
                    lines.append(f"  {k!r}: {_safe_repr(lhs[k], 120)}")
            if right_only:
                lines.append("Right contains more items:")
                for k in right_only[:10]:
                    lines.append(f"  {k!r}: {_safe_repr(rhs[k], 120)}")
        elif isinstance(lhs, (set, frozenset)) and isinstance(rhs, (set, frozenset)):
            extra_l = lhs - rhs
            extra_r = rhs - lhs
            if extra_l:
                lines.append("Extra items in the left set:")
                for item in list(extra_l)[:10]:
                    lines.append(f"  {_safe_repr(item, 120)}")
            if extra_r:
                lines.append("Extra items in the right set:")
                for item in list(extra_r)[:10]:
                    lines.append(f"  {_safe_repr(item, 120)}")
        elif isinstance(lhs, (list, tuple)) and isinstance(rhs, (list, tuple)) and type(lhs) is type(rhs):
            min_len = min(len(lhs), len(rhs))
            for i in range(min_len):
                if lhs[i] != rhs[i]:
                    lines.append(f"At index {i} diff: {_safe_repr(lhs[i], 120)} != {_safe_repr(rhs[i], 120)}")
                    break
            if len(lhs) > len(rhs):
                lines.append(f"Left contains {len(lhs) - len(rhs)} more item(s), first extra item: {_safe_repr(lhs[min_len], 120)}")
            elif len(rhs) > len(lhs):
                lines.append(f"Right contains {len(rhs) - len(lhs)} more item(s), first extra item: {_safe_repr(rhs[min_len], 120)}")
        elif isinstance(lhs, str) and isinstance(rhs, str):
            if "\n" in lhs or "\n" in rhs:
                import difflib

                diff = list(
                    difflib.unified_diff(
                        rhs.splitlines(keepends=False),
                        lhs.splitlines(keepends=False),
                        lineterm="",
                    )
                )
                for dl in diff[2:25]:
                    lines.append(dl)
            else:
                lines.append(f"- {rhs!r}")
                lines.append(f"+ {lhs!r}")
    except Exception:
        pass
    return lines


def _apply_cmp(lhs: Any, op: str, rhs: Any) -> bool:
    if op == "==":
        return bool(lhs == rhs)
    if op == "!=":
        return bool(lhs != rhs)
    if op == "<":
        return bool(lhs < rhs)
    if op == "<=":
        return bool(lhs <= rhs)
    if op == ">":
        return bool(lhs > rhs)
    if op == ">=":
        return bool(lhs >= rhs)
    if op == "is":
        return lhs is rhs
    if op == "is not":
        return lhs is not rhs
    if op == "in":
        return bool(lhs in rhs)
    if op == "not in":
        return bool(lhs not in rhs)
    raise ValueError(f"Unknown comparison operator: {op}")


def _apply_binop(lhs: Any, op: str, rhs: Any) -> Any:
    if op == "+":
        return lhs + rhs
    if op == "-":
        return lhs - rhs
    if op == "*":
        return lhs * rhs
    if op == "/":
        return lhs / rhs
    if op == "//":
        return lhs // rhs
    if op == "%":
        return lhs % rhs
    if op == "**":
        return lhs ** rhs
    if op == "<<":
        return lhs << rhs
    if op == ">>":
        return lhs >> rhs
    if op == "|":
        return lhs | rhs
    if op == "^":
        return lhs ^ rhs
    if op == "&":
        return lhs & rhs
    if op == "@":
        return lhs @ rhs
    raise ValueError(f"Unknown binary operator: {op}")


def _apply_unary(op: str, val: Any) -> Any:
    if op == "-":
        return -val
    if op == "+":
        return +val
    if op == "~":
        return ~val
    if op == "not":
        return not val
    raise ValueError(f"Unknown unary operator: {op}")


def _raise_assertion(detail: str, msg_fn: Optional[Callable[[], Any]]) -> None:
    __tracebackhide__ = True
    if msg_fn is not None:
        custom = msg_fn()
        raise AssertionError(f"{custom}\n{detail}")
    raise AssertionError(detail)


# ---- Lazy Sub-Expression Evaluation Tree (zero repr() cost on passing asserts!) ----

class _EBase:
    __slots__ = ("v",)
    compound: bool = True

    def __init__(self, v: Any) -> None:
        self.v = v

    def render_origin(self) -> Tuple[str, List[str]]:
        return _safe_repr(self.v), []


class _ELit(_EBase):
    __slots__ = ()
    compound: bool = False


class _EVal(_EBase):
    __slots__ = ("lbl",)
    compound: bool = False

    def __init__(self, v: Any, lbl: str) -> None:
        self.v = v
        self.lbl = lbl

    def render_origin(self) -> Tuple[str, List[str]]:
        return self.lbl, []


class _EAttr(_EBase):
    __slots__ = ("obj_e", "attr")

    def __init__(self, v: Any, obj_e: Any, attr: str) -> None:
        self.v = v
        self.obj_e = obj_e
        self.attr = attr

    def render_origin(self) -> Tuple[str, List[str]]:
        o = _unwrap_e(self.obj_e)
        o_r = _safe_repr(o.v, 80)
        sub_lines: List[str] = []
        if o.compound:
            orig, nested = o.render_origin()
            sub_lines.append(f"where {o_r} = {orig}")
            sub_lines.extend(f"  {ln}" for ln in nested)
        return f"{o_r}.{self.attr}", sub_lines


class _ESub(_EBase):
    __slots__ = ("obj_e", "key_e")

    def __init__(self, v: Any, obj_e: Any, key_e: Any) -> None:
        self.v = v
        self.obj_e = obj_e
        self.key_e = key_e

    def render_origin(self) -> Tuple[str, List[str]]:
        o = _unwrap_e(self.obj_e)
        k = _unwrap_e(self.key_e)
        o_r = _safe_repr(o.v, 80)
        k_r = _safe_repr(k.v, 60)
        sub_lines: List[str] = []
        for child, child_r in ((o, o_r), (k, k_r)):
            if child.compound:
                orig, nested = child.render_origin()
                sub_lines.append(f"where {child_r} = {orig}")
                sub_lines.extend(f"  {ln}" for ln in nested)
        return f"{o_r}[{k_r}]", sub_lines


class _ECall(_EBase):
    __slots__ = ("fn_e", "args_e", "kwargs_e", "fn_lbl")

    def __init__(
        self,
        v: Any,
        fn_e: Any,
        args_e: Tuple[Any, ...],
        kwargs_e: List[Tuple[str, Any]],
        fn_lbl: str,
    ) -> None:
        self.v = v
        self.fn_e = fn_e
        self.args_e = args_e
        self.kwargs_e = kwargs_e
        self.fn_lbl = fn_lbl

    def render_origin(self) -> Tuple[str, List[str]]:
        sub_lines: List[str] = []
        if isinstance(self.fn_e, _EAttr):
            fn_disp, fn_nested = self.fn_e.render_origin()
            sub_lines.extend(fn_nested)
        elif isinstance(self.fn_e, _EBase) and self.fn_e.compound:
            fn_disp, fn_nested = self.fn_e.render_origin()
            sub_lines.extend(fn_nested)
        else:
            fn_disp = self.fn_lbl

        rendered_args: List[str] = []
        for a in self.args_e:
            ae = _unwrap_e(a)
            ar = _safe_repr(ae.v, 80)
            rendered_args.append(ar)
            if ae.compound:
                orig, nested = ae.render_origin()
                sub_lines.append(f"where {ar} = {orig}")
                sub_lines.extend(f"  {ln}" for ln in nested)

        for k, v in self.kwargs_e:
            ve = _unwrap_e(v)
            vr = _safe_repr(ve.v, 80)
            rendered_args.append(f"{k}={vr}")
            if ve.compound:
                orig, nested = ve.render_origin()
                sub_lines.append(f"where {vr} = {orig}")
                sub_lines.extend(f"  {ln}" for ln in nested)

        return f"{fn_disp}({', '.join(rendered_args)})", sub_lines


class _EBin(_EBase):
    __slots__ = ("lhs_e", "op", "rhs_e")

    def __init__(self, v: Any, lhs_e: Any, op: str, rhs_e: Any) -> None:
        self.v = v
        self.lhs_e = lhs_e
        self.op = op
        self.rhs_e = rhs_e

    def render_origin(self) -> Tuple[str, List[str]]:
        l = _unwrap_e(self.lhs_e)
        r = _unwrap_e(self.rhs_e)
        l_r = _safe_repr(l.v, 80)
        r_r = _safe_repr(r.v, 80)
        sub_lines: List[str] = []
        for child, child_r in ((l, l_r), (r, r_r)):
            if child.compound:
                orig, nested = child.render_origin()
                sub_lines.append(f"where {child_r} = {orig}")
                sub_lines.extend(f"  {ln}" for ln in nested)
        return f"({l_r} {self.op} {r_r})", sub_lines


class _EUnary(_EBase):
    __slots__ = ("op", "op_e")

    def __init__(self, v: Any, op: str, op_e: Any) -> None:
        self.v = v
        self.op = op
        self.op_e = op_e

    def render_origin(self) -> Tuple[str, List[str]]:
        o = _unwrap_e(self.op_e)
        o_r = _safe_repr(o.v, 80)
        sub_lines: List[str] = []
        if o.compound:
            orig, nested = o.render_origin()
            sub_lines.append(f"where {o_r} = {orig}")
            sub_lines.extend(f"  {ln}" for ln in nested)
        disp = f"not {o_r}" if self.op == "not" else f"{self.op}{o_r}"
        return disp, sub_lines


class _ECmp(_EBase):
    __slots__ = ("lhs_e", "op", "rhs_e")

    def __init__(self, v: Any, lhs_e: Any, op: str, rhs_e: Any) -> None:
        self.v = v
        self.lhs_e = lhs_e
        self.op = op
        self.rhs_e = rhs_e

    def render_origin(self) -> Tuple[str, List[str]]:
        l = _unwrap_e(self.lhs_e)
        r = _unwrap_e(self.rhs_e)
        l_r = _safe_repr(l.v, 80)
        r_r = _safe_repr(r.v, 80)
        sub_lines: List[str] = []
        for child, child_r in ((l, l_r), (r, r_r)):
            if child.compound:
                orig, nested = child.render_origin()
                sub_lines.append(f"where {child_r} = {orig}")
                sub_lines.extend(f"  {ln}" for ln in nested)
        return f"({l_r} {self.op} {r_r})", sub_lines


class _EChain(_EBase):
    __slots__ = ("parts",)

    def __init__(self, v: Any, parts: List[Tuple[Any, str, Any]]) -> None:
        self.v = v
        self.parts = parts

    def render_origin(self) -> Tuple[str, List[str]]:
        if not self.parts:
            return _safe_repr(self.v), []
        lhs_e, op, rhs_e = self.parts[-1]
        return _ECmp(self.v, lhs_e, op, rhs_e).render_origin()


class _EBool(_EBase):
    __slots__ = ("op", "evaluated")

    def __init__(self, v: Any, op: str, evaluated: List[Any]) -> None:
        self.v = v
        self.op = op
        self.evaluated = evaluated

    def render_origin(self) -> Tuple[str, List[str]]:
        sub_lines: List[str] = []
        parts: List[str] = []
        for item in self.evaluated:
            e = _unwrap_e(item)
            er = _safe_repr(e.v, 80)
            parts.append(er)
            if e.compound:
                orig, nested = e.render_origin()
                sub_lines.append(f"where {er} = {orig}")
                sub_lines.extend(f"  {ln}" for ln in nested)
        return f"({f' {self.op} '.join(parts)})", sub_lines


def _unwrap_e(x: Any) -> _EBase:
    if isinstance(x, _EBase):
        return x
    return _ELit(x)


def _raw_val(x: Any) -> Any:
    return x.v if isinstance(x, _EBase) else x


def _append_operand_explanation(
    lines: List[str],
    operand: Any,
    fallback_lbl: str,
    prefix: str,
) -> None:
    if isinstance(operand, _EBase):
        val_r = _safe_repr(operand.v)
        if isinstance(operand, _ELit):
            return
        if isinstance(operand, _EVal):
            if operand.lbl != val_r:
                lines.append(f" +  {prefix} {val_r} = {operand.lbl}")
            return
        orig, nested = operand.render_origin()
        if orig != val_r:
            lines.append(f" +  {prefix} {val_r} = {orig}")
        for ln in nested:
            lines.append(f" +    {ln}")
    else:
        val_r = _safe_repr(operand)
        if fallback_lbl and fallback_lbl != val_r:
            lines.append(f" +  {prefix} {val_r} = {fallback_lbl}")
