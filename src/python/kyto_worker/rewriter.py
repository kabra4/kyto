"""AST assert rewriter for `register_assert_rewrite` modules."""

from __future__ import annotations

import ast
import types
from typing import Dict, List


_AST_CMP_OPS: Dict[type, str] = {
    ast.Eq: "==",
    ast.NotEq: "!=",
    ast.Lt: "<",
    ast.LtE: "<=",
    ast.Gt: ">",
    ast.GtE: ">=",
    ast.Is: "is",
    ast.IsNot: "is not",
    ast.In: "in",
    ast.NotIn: "not in",
}

_AST_BIN_OPS: Dict[type, str] = {
    ast.Add: "+",
    ast.Sub: "-",
    ast.Mult: "*",
    ast.MatMult: "@",
    ast.Div: "/",
    ast.Mod: "%",
    ast.Pow: "**",
    ast.LShift: "<<",
    ast.RShift: ">>",
    ast.BitOr: "|",
    ast.BitXor: "^",
    ast.BitAnd: "&",
    ast.FloorDiv: "//",
}

_AST_UNARY_OPS: Dict[type, str] = {
    ast.Invert: "~",
    ast.Not: "not",
    ast.UAdd: "+",
    ast.USub: "-",
}


def _ast_is_scope_sensitive(node: ast.AST) -> bool:
    for sub in ast.walk(node):
        if isinstance(sub, (ast.Await, ast.Yield, ast.YieldFrom, ast.NamedExpr)):
            return True
    return False


def _ast_contains_slice(node: ast.AST) -> bool:
    if isinstance(node, ast.Slice):
        return True
    if isinstance(node, ast.Tuple):
        return any(_ast_contains_slice(e) for e in node.elts)
    return False


def _ast_is_rewritable_call(call: ast.Call) -> bool:
    if any(isinstance(a, ast.Starred) for a in call.args):
        return False
    if any(kw.arg is None for kw in call.keywords):
        return False
    if isinstance(call.func, ast.Name) and call.func.id in ("super", "locals", "vars", "eval", "exec"):
        return False
    if isinstance(call.func, ast.Attribute) and isinstance(call.func.value, ast.Call):
        if isinstance(call.func.value.func, ast.Name) and call.func.value.func.id == "super":
            return False
    return True


def _ast_unparse_label(node: ast.AST) -> str:
    try:
        return " ".join(ast.unparse(node).split())
    except Exception:
        return ""


class _PythonAssertRewriter(ast.NodeTransformer):
    """Stdlib AST assertion rewriter for `pytest.register_assert_rewrite(...)` helper modules."""

    def _rt_call(self, method: str, args: List[ast.expr]) -> ast.Call:
        return ast.Call(
            func=ast.Attribute(
                value=ast.Name(id="__kyto_rt__", ctx=ast.Load()),
                attr=method,
                ctx=ast.Load(),
            ),
            args=args,
            keywords=[],
        )

    def _thunk(self, expr: ast.expr) -> ast.Lambda:
        return ast.Lambda(
            args=ast.arguments(posonlyargs=[], args=[], kwonlyargs=[], kw_defaults=[], defaults=[]),
            body=expr,
        )

    def _rewrite_subexpr(self, expr: ast.expr, depth: int = 0) -> ast.expr:
        if depth >= 6:
            return self._rt_call("e_val", [expr, ast.Constant(_ast_unparse_label(expr))])
        if isinstance(expr, ast.Constant):
            return expr
        if isinstance(expr, ast.Name):
            return self._rt_call("e_val", [expr, ast.Constant(expr.id)])
        if isinstance(expr, ast.Attribute):
            return self._rt_call("e_attr", [self._rewrite_subexpr(expr.value, depth + 1), ast.Constant(expr.attr)])
        if isinstance(expr, ast.Subscript) and not _ast_contains_slice(expr.slice):
            return self._rt_call(
                "e_sub",
                [self._rewrite_subexpr(expr.value, depth + 1), self._rewrite_subexpr(expr.slice, depth + 1)],
            )
        if isinstance(expr, ast.Call) and _ast_is_rewritable_call(expr):
            fn_node = expr.func if isinstance(expr.func, ast.Name) else self._rewrite_subexpr(expr.func, depth + 1)
            args_t = ast.Tuple(elts=[self._rewrite_subexpr(a, depth + 1) for a in expr.args], ctx=ast.Load())
            kws_l = ast.List(
                elts=[
                    ast.Tuple(elts=[ast.Constant(kw.arg or ""), self._rewrite_subexpr(kw.value, depth + 1)], ctx=ast.Load())
                    for kw in expr.keywords
                ],
                ctx=ast.Load(),
            )
            return self._rt_call("e_call", [fn_node, args_t, kws_l, ast.Constant(_ast_unparse_label(expr.func))])
        if isinstance(expr, ast.BinOp) and type(expr.op) in _AST_BIN_OPS:
            return self._rt_call(
                "e_bin",
                [
                    self._rewrite_subexpr(expr.left, depth + 1),
                    ast.Constant(_AST_BIN_OPS[type(expr.op)]),
                    self._rewrite_subexpr(expr.right, depth + 1),
                ],
            )
        if isinstance(expr, ast.UnaryOp) and type(expr.op) in _AST_UNARY_OPS:
            return self._rt_call(
                "e_unary",
                [ast.Constant(_AST_UNARY_OPS[type(expr.op)]), self._rewrite_subexpr(expr.operand, depth + 1)],
            )
        if isinstance(expr, ast.Compare) and len(expr.ops) == 1 and len(expr.comparators) == 1:
            op_s = _AST_CMP_OPS.get(type(expr.ops[0]))
            if op_s is not None:
                return self._rt_call(
                    "e_cmp",
                    [
                        self._rewrite_subexpr(expr.left, depth + 1),
                        ast.Constant(op_s),
                        self._rewrite_subexpr(expr.comparators[0], depth + 1),
                    ],
                )
        if isinstance(expr, ast.BoolOp) and not any(_ast_is_scope_sensitive(v) for v in expr.values):
            op_s = "and" if isinstance(expr.op, ast.And) else "or"
            thunks = ast.List(
                elts=[self._thunk(self._rewrite_subexpr(v, depth + 1)) for v in expr.values],
                ctx=ast.Load(),
            )
            return self._rt_call("e_boolop", [ast.Constant(op_s), thunks])
        return self._rt_call("e_val", [expr, ast.Constant(_ast_unparse_label(expr))])

    def visit_Assert(self, node: ast.Assert) -> ast.AST:
        if node.msg is not None and _ast_is_scope_sensitive(node.msg):
            return node
        msg_node: ast.expr = ast.Constant(None) if node.msg is None else self._thunk(node.msg)
        full_lbl = ast.Constant(_ast_unparse_label(node.test))
        test = node.test

        call_expr: ast.expr
        if isinstance(test, ast.Compare) and len(test.ops) == 1 and len(test.comparators) == 1:
            op_s = _AST_CMP_OPS.get(type(test.ops[0]), "==")
            call_expr = self._rt_call(
                "assert_cmp",
                [
                    self._rewrite_subexpr(test.left),
                    ast.Constant(op_s),
                    self._rewrite_subexpr(test.comparators[0]),
                    ast.Constant(_ast_unparse_label(test.left)),
                    ast.Constant(_ast_unparse_label(test.comparators[0])),
                    full_lbl,
                    msg_node,
                ],
            )
        elif (
            isinstance(test, ast.Compare)
            and len(test.ops) > 1
            and not any(_ast_is_scope_sensitive(c) for c in test.comparators)
        ):
            steps = ast.List(
                elts=[
                    ast.Tuple(
                        elts=[
                            ast.Constant(_AST_CMP_OPS.get(type(op), "==")),
                            self._thunk(self._rewrite_subexpr(c)),
                            ast.Constant(_ast_unparse_label(c)),
                        ],
                        ctx=ast.Load(),
                    )
                    for op, c in zip(test.ops, test.comparators)
                ],
                ctx=ast.Load(),
            )
            call_expr = self._rt_call(
                "assert_chain",
                [
                    self._rewrite_subexpr(test.left),
                    steps,
                    ast.Constant(_ast_unparse_label(test.left)),
                    full_lbl,
                    msg_node,
                ],
            )
        elif isinstance(test, ast.UnaryOp) and isinstance(test.op, ast.Not):
            call_expr = self._rt_call(
                "assert_not",
                [
                    self._rewrite_subexpr(test.operand),
                    ast.Constant(_ast_unparse_label(test.operand)),
                    full_lbl,
                    msg_node,
                ],
            )
        elif isinstance(test, ast.BoolOp) and not any(_ast_is_scope_sensitive(v) for v in test.values):
            op_s = "and" if isinstance(test.op, ast.And) else "or"
            thunks = ast.List(
                elts=[self._thunk(self._rewrite_subexpr(v)) for v in test.values],
                ctx=ast.Load(),
            )
            labels = ast.List(
                elts=[ast.Constant(_ast_unparse_label(v)) for v in test.values],
                ctx=ast.Load(),
            )
            call_expr = self._rt_call(
                "assert_boolop",
                [ast.Constant(op_s), thunks, labels, full_lbl, msg_node],
            )
        elif isinstance(test, ast.Call) and _ast_is_rewritable_call(test):
            fn_node = test.func if isinstance(test.func, ast.Name) else self._rewrite_subexpr(test.func)
            args_t = ast.Tuple(elts=[self._rewrite_subexpr(a) for a in test.args], ctx=ast.Load())
            kws_l = ast.List(
                elts=[
                    ast.Tuple(elts=[ast.Constant(kw.arg or ""), self._rewrite_subexpr(kw.value)], ctx=ast.Load())
                    for kw in test.keywords
                ],
                ctx=ast.Load(),
            )
            arg_lbls = ast.List(elts=[ast.Constant(_ast_unparse_label(a)) for a in test.args], ctx=ast.Load())
            call_expr = self._rt_call(
                "assert_call",
                [fn_node, args_t, kws_l, ast.Constant(_ast_unparse_label(test.func)), arg_lbls, full_lbl, msg_node],
            )
        else:
            call_expr = self._rt_call("assert_truthy", [self._rewrite_subexpr(test), full_lbl, msg_node])

        new_stmt = ast.Expr(value=call_expr)
        ast.copy_location(new_stmt, node)
        ast.fix_missing_locations(new_stmt)
        # Ensure all generated sub-nodes carry the original assert line number for exact tracebacks!
        for sub in ast.walk(new_stmt):
            if hasattr(sub, "lineno"):
                sub.lineno = node.lineno  # type: ignore[attr-defined]
        return new_stmt


def _rewrite_python_ast_asserts(source: str, filename: str) -> types.CodeType:
    tree = ast.parse(source, filename=filename)
    tree = _PythonAssertRewriter().visit(tree)
    ast.fix_missing_locations(tree)
    return compile(tree, filename, "exec", dont_inherit=True)
