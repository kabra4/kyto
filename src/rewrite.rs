use ruff_python_ast::visitor::source_order::{SourceOrderVisitor, walk_expr, walk_stmt};
use ruff_python_ast::{CmpOp, Expr, Operator, Stmt, StmtAssert, UnaryOp};
use ruff_python_parser::parse_module;
use ruff_text_size::Ranged;

const MAX_SUBEXPR_DEPTH: usize = 6;

/// Rewrite all `assert` statements in Python source code into calls to `__kyto_rt__.*`,
/// capturing nested sub-expressions with zero double evaluation, short-circuit safety,
/// lazy assertion messages, and exact 1:1 line-number preservation.
pub fn rewrite_assertions(source: &str) -> String {
    let Ok(parsed) = parse_module(source) else {
        return source.to_string();
    };
    let module = parsed.into_syntax();

    let mut collector = AssertCollector {
        asserts: Vec::new(),
    };
    for stmt in &module.body {
        collector.visit_stmt(stmt);
    }

    if collector.asserts.is_empty() {
        return source.to_string();
    }

    // Build edits in source order (assert statement ranges are non-overlapping).
    let mut edits: Vec<(usize, usize, String)> = Vec::with_capacity(collector.asserts.len());
    for assert_stmt in collector.asserts {
        let start = assert_stmt.range().start().to_usize();
        let end = assert_stmt.range().end().to_usize();
        if let Some(replacement) = rewrite_single_assert(source, assert_stmt, start, end) {
            edits.push((start, end, replacement));
        }
    }

    if edits.is_empty() {
        return source.to_string();
    }

    edits.sort_by_key(|(s, _, _)| *s);

    let mut out = String::with_capacity(source.len() + edits.len() * 96);
    let mut cursor = 0usize;
    for (start, end, repl) in edits {
        if start < cursor {
            continue;
        }
        out.push_str(&source[cursor..start]);
        out.push_str(&repl);
        cursor = end;
    }
    out.push_str(&source[cursor..]);
    out
}

struct AssertCollector<'a> {
    asserts: Vec<&'a StmtAssert>,
}

impl<'a> SourceOrderVisitor<'a> for AssertCollector<'a> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        if let Stmt::Assert(a) = stmt {
            self.asserts.push(a);
            return;
        }
        walk_stmt(self, stmt);
    }
}

fn rewrite_single_assert(
    source: &str,
    stmt: &StmtAssert,
    start: usize,
    end: usize,
) -> Option<String> {
    let orig_slice = &source[start..end];
    let orig_newlines = count_newlines(orig_slice);

    // Prepare lazy message argument.
    let msg_arg = match &stmt.msg {
        None => "None".to_string(),
        Some(msg_expr) => {
            if is_scope_sensitive(msg_expr) {
                // Keep original assert to preserve exact lazy evaluation + scope semantics.
                return None;
            }
            let ms = slice_expr(source, msg_expr);
            format!("lambda: ({ms})")
        }
    };

    let full_label = py_string_literal(&normalize_label(slice_expr(source, &stmt.test)));

    let body = match stmt.test.as_ref() {
        // Case 1: Single binary comparison `a == b`, `len(xs) == 3`, `foo(x) + bar(y) == 10`
        Expr::Compare(cmp) if cmp.ops.len() == 1 && cmp.comparators.len() == 1 => {
            let lhs_code = rewrite_subexpr(source, &cmp.left, 0);
            let rhs_code = rewrite_subexpr(source, &cmp.comparators[0], 0);
            let op_str = cmp_op_str(&cmp.ops[0]);
            let lhs_lbl = py_string_literal(&normalize_label(slice_expr(source, &cmp.left)));
            let rhs_lbl =
                py_string_literal(&normalize_label(slice_expr(source, &cmp.comparators[0])));
            format!(
                "__kyto_rt__.assert_cmp({lhs_code}, {op}, {rhs_code}, {lhs_lbl}, {rhs_lbl}, {full_label}, {msg_arg})",
                op = py_string_literal(op_str),
            )
        }

        // Case 2: Chained comparison `0 <= len(xs) < 10`
        Expr::Compare(cmp)
            if cmp.ops.len() > 1
                && cmp.ops.len() == cmp.comparators.len()
                && !cmp.comparators.iter().any(is_scope_sensitive) =>
        {
            let first_code = rewrite_subexpr(source, &cmp.left, 0);
            let first_lbl = py_string_literal(&normalize_label(slice_expr(source, &cmp.left)));
            let mut steps = Vec::with_capacity(cmp.ops.len());
            for (op, comp) in cmp.ops.iter().zip(cmp.comparators.iter()) {
                let c_code = rewrite_subexpr(source, comp, 0);
                let c_lbl = py_string_literal(&normalize_label(slice_expr(source, comp)));
                steps.push(format!(
                    "({}, lambda: ({}), {})",
                    py_string_literal(cmp_op_str(op)),
                    c_code,
                    c_lbl
                ));
            }
            format!(
                "__kyto_rt__.assert_chain({first_code}, [{}], {first_lbl}, {full_label}, {msg_arg})",
                steps.join(", ")
            )
        }

        // Case 3: Unary `not x` (including nested `not (a in b)` or `not fn(x)`)
        Expr::UnaryOp(u) if matches!(u.op, UnaryOp::Not) => {
            let op_code = rewrite_subexpr(source, &u.operand, 0);
            let op_lbl = py_string_literal(&normalize_label(slice_expr(source, &u.operand)));
            format!("__kyto_rt__.assert_not({op_code}, {op_lbl}, {full_label}, {msg_arg})")
        }

        // Case 4: Boolean op `a and b`, `a or b` (short-circuiting safe + nested comparisons!)
        Expr::BoolOp(b) if !b.values.iter().any(is_scope_sensitive) => {
            let mut thunks = Vec::with_capacity(b.values.len());
            let mut labels = Vec::with_capacity(b.values.len());
            for val in &b.values {
                let v_code = rewrite_subexpr(source, val, 0);
                thunks.push(format!("lambda: ({v_code})"));
                labels.push(py_string_literal(&normalize_label(slice_expr(source, val))));
            }
            format!(
                "__kyto_rt__.assert_boolop({}, [{}], [{}], {full_label}, {msg_arg})",
                py_string_literal(b.op.as_str()),
                thunks.join(", "),
                labels.join(", "),
            )
        }

        // Case 5: Simple call `fn(a, b, k=v)` (with nested sub-expression capture on callee & args)
        Expr::Call(call) if is_rewritable_call(call) => {
            let fn_code = rewrite_call_callee(source, &call.func, 0);
            let func_lbl = py_string_literal(&normalize_label(slice_expr(source, &call.func)));
            let (args_tuple, arg_labels) = rewrite_call_args(source, &call.arguments.args, 0);
            let kw_pairs = rewrite_call_kwargs(source, &call.arguments.keywords, 0);
            format!(
                "__kyto_rt__.assert_call({fn_code}, {args_tuple}, [{}], {func_lbl}, [{}], {full_label}, {msg_arg})",
                kw_pairs.join(", "),
                arg_labels.join(", "),
            )
        }

        // Case 6: General expression `assert expr` (still captures nested attrs/subscripts/binops!)
        other => {
            let expr_code = rewrite_subexpr(source, other, 0);
            format!("__kyto_rt__.assert_truthy({expr_code}, {full_label}, {msg_arg})")
        }
    };

    // Preserve exact line count so tracebacks match original file line numbers 1:1.
    let gen_newlines = count_newlines(&body);
    if gen_newlines > orig_newlines {
        return None;
    }
    if gen_newlines == orig_newlines {
        Some(body)
    } else {
        // Insert missing newlines right before the final `)` (valid inside Python parentheses!).
        let pad = "\n".repeat(orig_newlines - gen_newlines);
        let mut padded = String::with_capacity(body.len() + pad.len());
        padded.push_str(&body[..body.len() - 1]);
        padded.push_str(&pad);
        padded.push(')');
        Some(padded)
    }
}

/// Recursively rewrite a sub-expression into lazy `__kyto_rt__.e_*` wrappers that evaluate
/// every sub-expression at most once while retaining rich nested failure explanations.
fn rewrite_subexpr(source: &str, expr: &Expr, depth: usize) -> String {
    if depth >= MAX_SUBEXPR_DEPTH {
        let src = slice_expr(source, expr);
        let lbl = py_string_literal(&normalize_label(src));
        return format!("__kyto_rt__.e_val(({src}), {lbl})");
    }

    match expr {
        // Literals need no wrapper (zero runtime overhead on passing asserts!).
        Expr::NumberLiteral(_)
        | Expr::StringLiteral(_)
        | Expr::BytesLiteral(_)
        | Expr::BooleanLiteral(_)
        | Expr::NoneLiteral(_)
        | Expr::EllipsisLiteral(_) => {
            format!("({})", slice_expr(source, expr))
        }

        // Variable reference
        Expr::Name(_) => {
            let src = slice_expr(source, expr);
            let lbl = py_string_literal(&normalize_label(src));
            format!("__kyto_rt__.e_val(({src}), {lbl})")
        }

        // Attribute access `obj.attr`
        Expr::Attribute(attr) => {
            let obj_code = rewrite_subexpr(source, &attr.value, depth + 1);
            let attr_lit = py_string_literal(attr.attr.as_str());
            format!("__kyto_rt__.e_attr({obj_code}, {attr_lit})")
        }

        // Subscript `obj[idx]` (skip slice syntax like `xs[1:3]` since `1:3` is invalid outside `[...]`)
        Expr::Subscript(sub) if !contains_slice(&sub.slice) => {
            let obj_code = rewrite_subexpr(source, &sub.value, depth + 1);
            let idx_code = rewrite_subexpr(source, &sub.slice, depth + 1);
            format!("__kyto_rt__.e_sub({obj_code}, {idx_code})")
        }

        // Function / method call `fn(a, b, k=v)`
        Expr::Call(call) if is_rewritable_call(call) => {
            let fn_code = rewrite_call_callee(source, &call.func, depth + 1);
            let fn_lbl = py_string_literal(&normalize_label(slice_expr(source, &call.func)));
            let (args_tuple, _) = rewrite_call_args(source, &call.arguments.args, depth + 1);
            let kw_pairs = rewrite_call_kwargs(source, &call.arguments.keywords, depth + 1);
            format!(
                "__kyto_rt__.e_call({fn_code}, {args_tuple}, [{}], {fn_lbl})",
                kw_pairs.join(", ")
            )
        }

        // Binary arithmetic / bitwise operator `a + b`
        Expr::BinOp(b) => {
            let lhs_code = rewrite_subexpr(source, &b.left, depth + 1);
            let rhs_code = rewrite_subexpr(source, &b.right, depth + 1);
            let op_lit = py_string_literal(bin_op_str(&b.op));
            format!("__kyto_rt__.e_bin({lhs_code}, {op_lit}, {rhs_code})")
        }

        // Unary operator `-x`, `+x`, `~x`, `not x`
        Expr::UnaryOp(u) => {
            let op_code = rewrite_subexpr(source, &u.operand, depth + 1);
            let op_lit = py_string_literal(unary_op_str(&u.op));
            format!("__kyto_rt__.e_unary({op_lit}, {op_code})")
        }

        // Nested single comparison inside `and` / `or` / `not` / call
        Expr::Compare(cmp) if cmp.ops.len() == 1 && cmp.comparators.len() == 1 => {
            let lhs_code = rewrite_subexpr(source, &cmp.left, depth + 1);
            let rhs_code = rewrite_subexpr(source, &cmp.comparators[0], depth + 1);
            let op_lit = py_string_literal(cmp_op_str(&cmp.ops[0]));
            format!("__kyto_rt__.e_cmp({lhs_code}, {op_lit}, {rhs_code})")
        }

        // Nested chained comparison (when short-circuit safe)
        Expr::Compare(cmp)
            if cmp.ops.len() > 1
                && cmp.ops.len() == cmp.comparators.len()
                && !cmp.comparators.iter().any(is_scope_sensitive) =>
        {
            let first_code = rewrite_subexpr(source, &cmp.left, depth + 1);
            let mut steps = Vec::with_capacity(cmp.ops.len());
            for (op, comp) in cmp.ops.iter().zip(cmp.comparators.iter()) {
                let c_code = rewrite_subexpr(source, comp, depth + 1);
                steps.push(format!(
                    "({}, lambda: ({}))",
                    py_string_literal(cmp_op_str(op)),
                    c_code
                ));
            }
            format!("__kyto_rt__.e_chain({first_code}, [{}])", steps.join(", "))
        }

        // Nested boolean op (when short-circuit safe)
        Expr::BoolOp(b) if !b.values.iter().any(is_scope_sensitive) => {
            let mut thunks = Vec::with_capacity(b.values.len());
            for val in &b.values {
                let v_code = rewrite_subexpr(source, val, depth + 1);
                thunks.push(format!("lambda: ({v_code})"));
            }
            format!(
                "__kyto_rt__.e_boolop({}, [{}])",
                py_string_literal(b.op.as_str()),
                thunks.join(", ")
            )
        }

        // All other expressions (await, walrus, comprehensions, slices, f-strings, containers, etc.)
        _ => {
            let src = slice_expr(source, expr);
            let lbl = py_string_literal(&normalize_label(src));
            format!("__kyto_rt__.e_val(({src}), {lbl})")
        }
    }
}

fn rewrite_call_callee(source: &str, func: &Expr, depth: usize) -> String {
    match func {
        // Simple function name like `len` or `foo`: pass raw function directly (label is passed separately)
        Expr::Name(_) => format!("({})", slice_expr(source, func)),
        // Method call `obj.method` or chained `a.b.method`: decompose so `<Obj>.method` is captured!
        other => rewrite_subexpr(source, other, depth),
    }
}

fn rewrite_call_args(source: &str, args: &[Expr], depth: usize) -> (String, Vec<String>) {
    let mut arg_exprs = Vec::with_capacity(args.len());
    let mut arg_labels = Vec::with_capacity(args.len());
    for a in args {
        arg_exprs.push(rewrite_subexpr(source, a, depth));
        arg_labels.push(py_string_literal(&normalize_label(slice_expr(source, a))));
    }
    let args_tuple = if arg_exprs.is_empty() {
        "()".to_string()
    } else if arg_exprs.len() == 1 {
        format!("({},)", arg_exprs[0])
    } else {
        format!("({})", arg_exprs.join(", "))
    };
    (args_tuple, arg_labels)
}

fn rewrite_call_kwargs(
    source: &str,
    keywords: &[ruff_python_ast::Keyword],
    depth: usize,
) -> Vec<String> {
    let mut kw_pairs = Vec::with_capacity(keywords.len());
    for kw in keywords {
        let kname = kw.arg.as_deref().unwrap_or("");
        let v_code = rewrite_subexpr(source, &kw.value, depth);
        kw_pairs.push(format!("({}, {v_code})", py_string_literal(kname)));
    }
    kw_pairs
}

fn contains_slice(expr: &Expr) -> bool {
    match expr {
        Expr::Slice(_) => true,
        Expr::Tuple(t) => t.elts.iter().any(contains_slice),
        _ => false,
    }
}

fn is_rewritable_call(call: &ruff_python_ast::ExprCall) -> bool {
    // Reject *args or **kwargs
    if call
        .arguments
        .args
        .iter()
        .any(|a| matches!(a, Expr::Starred(_)))
    {
        return false;
    }
    if call.arguments.keywords.iter().any(|k| k.arg.is_none()) {
        return false;
    }
    // Reject frame-sensitive builtins like super(), locals(), vars(), eval(), exec()
    if let Expr::Name(n) = call.func.as_ref() {
        if matches!(n.id.as_str(), "super" | "locals" | "vars" | "eval" | "exec") {
            return false;
        }
    }
    // Also reject super().method() calls where super() is the receiver
    if let Expr::Attribute(attr) = call.func.as_ref() {
        if let Expr::Call(inner) = attr.value.as_ref() {
            if let Expr::Name(n) = inner.func.as_ref() {
                if n.id.as_str() == "super" {
                    return false;
                }
            }
        }
    }
    true
}

/// Returns true if `expr` contains constructs that cannot safely be moved inside a `lambda:`
/// without altering runtime semantics (`await`, `yield`, `yield from`, walrus `:=`).
fn is_scope_sensitive(expr: &Expr) -> bool {
    struct Checker {
        found: bool,
    }
    impl<'a> SourceOrderVisitor<'a> for Checker {
        fn visit_expr(&mut self, expr: &'a Expr) {
            if self.found {
                return;
            }
            match expr {
                Expr::Await(_) | Expr::Yield(_) | Expr::YieldFrom(_) | Expr::Named(_) => {
                    self.found = true;
                }
                _ => walk_expr(self, expr),
            }
        }
    }
    let mut c = Checker { found: false };
    c.visit_expr(expr);
    c.found
}

fn slice_expr<'a>(source: &'a str, expr: &Expr) -> &'a str {
    let r = expr.range();
    &source[r.start().to_usize()..r.end().to_usize()]
}

fn count_newlines(s: &str) -> usize {
    s.bytes().filter(|&b| b == b'\n').count()
}

fn normalize_label(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for ch in s.trim().chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

fn cmp_op_str(op: &CmpOp) -> &'static str {
    match op {
        CmpOp::Eq => "==",
        CmpOp::NotEq => "!=",
        CmpOp::Lt => "<",
        CmpOp::LtE => "<=",
        CmpOp::Gt => ">",
        CmpOp::GtE => ">=",
        CmpOp::Is => "is",
        CmpOp::IsNot => "is not",
        CmpOp::In => "in",
        CmpOp::NotIn => "not in",
    }
}

fn bin_op_str(op: &Operator) -> &'static str {
    match op {
        Operator::Add => "+",
        Operator::Sub => "-",
        Operator::Mult => "*",
        Operator::MatMult => "@",
        Operator::Div => "/",
        Operator::Mod => "%",
        Operator::Pow => "**",
        Operator::LShift => "<<",
        Operator::RShift => ">>",
        Operator::BitOr => "|",
        Operator::BitXor => "^",
        Operator::BitAnd => "&",
        Operator::FloorDiv => "//",
    }
}

fn unary_op_str(op: &UnaryOp) -> &'static str {
    match op {
        UnaryOp::Invert => "~",
        UnaryOp::Not => "not",
        UnaryOp::UAdd => "+",
        UnaryOp::USub => "-",
    }
}

fn py_string_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_common_asserts_and_preserves_line_numbers() {
        let src = "\
def test_example():
    x = 1 + 1
    assert x == 3
    assert (
        x
        > 0
    )
    assert x > 0 and x < 10
    assert not False
    assert isinstance(x, int), 'must be int'
    assert 0 <= x < 5
    y = 42
    assert y
";
        let rewritten = rewrite_assertions(src);
        assert_eq!(
            src.lines().count(),
            rewritten.lines().count(),
            "line count must be preserved!\nRewritten:\n{rewritten}"
        );
        assert!(rewritten.contains("__kyto_rt__.assert_cmp("));
        assert!(rewritten.contains("__kyto_rt__.assert_boolop(\"and\""));
        assert!(rewritten.contains("__kyto_rt__.assert_not((False)"));
        assert!(rewritten.contains("__kyto_rt__.assert_call((isinstance)"));
        assert!(rewritten.contains("__kyto_rt__.assert_chain((0)"));
        assert!(rewritten.contains("__kyto_rt__.assert_truthy("));

        // Verify the rewritten output parses cleanly as valid Python!
        assert!(
            parse_module(&rewritten).is_ok(),
            "rewritten Python failed to parse:\n{rewritten}"
        );
    }

    #[test]
    fn rewrites_nested_subexpressions_and_handles_slices_and_generators() {
        let src = "\
def test_nested(obj, items, data):
    assert len(items) == 3
    assert foo(1) + bar(2) == 10
    assert obj.profile.age == 21
    assert data[get_key()] == 99
    assert items[1:3] == [2, 3]
    assert sum(x for x in items) == 6
    assert (len(items) == 1) or (obj.flag is True)
";
        let rewritten = rewrite_assertions(src);
        assert_eq!(src.lines().count(), rewritten.lines().count());
        assert!(rewritten.contains("__kyto_rt__.e_call((len)"));
        assert!(rewritten.contains("__kyto_rt__.e_bin("));
        assert!(rewritten.contains("__kyto_rt__.e_attr("));
        assert!(rewritten.contains("__kyto_rt__.e_sub("));
        assert!(rewritten.contains("__kyto_rt__.e_cmp("));
        // Slice syntax `1:3` must NOT be split into an invalid argument!
        assert!(!rewritten.contains("e_sub((items), (1:3))"));
        assert!(
            parse_module(&rewritten).is_ok(),
            "rewritten Python failed to parse:\n{rewritten}"
        );
    }

    #[test]
    fn preserves_walrus_and_await_semantics() {
        let src = "\
async def test_async():
    assert await get_val() == 42
    assert (n := len([1, 2])) and n == 2
    assert n == 2
";
        let rewritten = rewrite_assertions(src);
        assert_eq!(src.lines().count(), rewritten.lines().count());
        // Walrus inside boolop must NOT be moved into a lambda!
        assert!(!rewritten.contains("lambda: ((n :="));
        assert!(rewritten.contains("await get_val()"));
        assert!(parse_module(&rewritten).is_ok());
    }
}
