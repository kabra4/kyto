use ruff_python_ast::visitor::source_order::{SourceOrderVisitor, walk_expr, walk_stmt};
use ruff_python_ast::{CmpOp, Expr, Stmt, StmtAssert, UnaryOp};
use ruff_python_parser::parse_module;
use ruff_text_size::Ranged;

/// Rewrite all `assert` statements in Python source code into calls to `__amerim_rt__.*`,
/// preserving exact line numbers, evaluation order, short-circuiting, and lazy assertion messages.
pub fn rewrite_assertions(source: &str) -> String {
    let Ok(parsed) = parse_module(source) else {
        return source.to_string();
    };
    let module = parsed.into_syntax();

    let mut collector = AssertCollector { asserts: Vec::new() };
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

    let mut out = String::with_capacity(source.len() + edits.len() * 64);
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
        // Case 1: Single binary comparison `a == b`, `a in b`, `a is not b`, etc.
        Expr::Compare(cmp) if cmp.ops.len() == 1 && cmp.comparators.len() == 1 => {
            let lhs_src = slice_expr(source, &cmp.left);
            let rhs_src = slice_expr(source, &cmp.comparators[0]);
            let op_str = cmp_op_str(&cmp.ops[0]);
            let lhs_lbl = py_string_literal(&normalize_label(lhs_src));
            let rhs_lbl = py_string_literal(&normalize_label(rhs_src));
            format!(
                "__amerim_rt__.assert_cmp(({lhs_src}), {op}, ({rhs_src}), {lhs_lbl}, {rhs_lbl}, {full_label}, {msg_arg})",
                op = py_string_literal(op_str),
            )
        }

        // Case 2: Chained comparison `0 <= x < 10`
        Expr::Compare(cmp)
            if cmp.ops.len() > 1
                && cmp.ops.len() == cmp.comparators.len()
                && !cmp.comparators.iter().any(is_scope_sensitive) =>
        {
            let first_src = slice_expr(source, &cmp.left);
            let first_lbl = py_string_literal(&normalize_label(first_src));
            let mut steps = Vec::with_capacity(cmp.ops.len());
            for (op, comp) in cmp.ops.iter().zip(cmp.comparators.iter()) {
                let c_src = slice_expr(source, comp);
                let c_lbl = py_string_literal(&normalize_label(c_src));
                steps.push(format!(
                    "({}, lambda: ({}), {})",
                    py_string_literal(cmp_op_str(op)),
                    c_src,
                    c_lbl
                ));
            }
            format!(
                "__amerim_rt__.assert_chain(({first_src}), [{}], {first_lbl}, {full_label}, {msg_arg})",
                steps.join(", ")
            )
        }

        // Case 3: Unary `not x`
        Expr::UnaryOp(u) if matches!(u.op, UnaryOp::Not) => {
            let op_src = slice_expr(source, &u.operand);
            let op_lbl = py_string_literal(&normalize_label(op_src));
            format!(
                "__amerim_rt__.assert_not(({op_src}), {op_lbl}, {full_label}, {msg_arg})"
            )
        }

        // Case 4: Boolean op `a and b`, `a or b` (short-circuiting safe when no scope-sensitive ops)
        Expr::BoolOp(b) if !b.values.iter().any(is_scope_sensitive) => {
            let mut thunks = Vec::with_capacity(b.values.len());
            let mut labels = Vec::with_capacity(b.values.len());
            for val in &b.values {
                let v_src = slice_expr(source, val);
                thunks.push(format!("lambda: ({v_src})"));
                labels.push(py_string_literal(&normalize_label(v_src)));
            }
            format!(
                "__amerim_rt__.assert_boolop({}, [{}], [{}], {full_label}, {msg_arg})",
                py_string_literal(b.op.as_str()),
                thunks.join(", "),
                labels.join(", "),
            )
        }

        // Case 5: Simple call `fn(a, b, k=v)` without *args/**kwargs or frame-sensitive builtins
        Expr::Call(call) if is_rewritable_call(call) => {
            let func_src = slice_expr(source, &call.func);
            let func_lbl = py_string_literal(&normalize_label(func_src));

            let mut arg_exprs = Vec::with_capacity(call.arguments.args.len());
            let mut arg_labels = Vec::with_capacity(call.arguments.args.len());
            for a in &call.arguments.args {
                let s = slice_expr(source, a);
                arg_exprs.push(format!("({s})"));
                arg_labels.push(py_string_literal(&normalize_label(s)));
            }
            let args_tuple = if arg_exprs.is_empty() {
                "()".to_string()
            } else if arg_exprs.len() == 1 {
                format!("({},)", arg_exprs[0])
            } else {
                format!("({})", arg_exprs.join(", "))
            };

            let mut kw_pairs = Vec::with_capacity(call.arguments.keywords.len());
            for kw in &call.arguments.keywords {
                let kname = kw.arg.as_deref().unwrap_or("");
                let v_src = slice_expr(source, &kw.value);
                kw_pairs.push(format!("({}, ({v_src}))", py_string_literal(kname)));
            }

            format!(
                "__amerim_rt__.assert_call(({func_src}), {args_tuple}, [{}], {func_lbl}, [{}], {full_label}, {msg_arg})",
                kw_pairs.join(", "),
                arg_labels.join(", "),
            )
        }

        // Case 6: General expression `assert expr`
        other => {
            let expr_src = slice_expr(source, other);
            format!("__amerim_rt__.assert_truthy(({expr_src}), {full_label}, {msg_arg})")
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
        assert!(rewritten.contains("__amerim_rt__.assert_cmp((x), \"==\", (3)"));
        assert!(rewritten.contains("__amerim_rt__.assert_boolop(\"and\""));
        assert!(rewritten.contains("__amerim_rt__.assert_not((False)"));
        assert!(rewritten.contains("__amerim_rt__.assert_call((isinstance)"));
        assert!(rewritten.contains("__amerim_rt__.assert_chain((0)"));
        assert!(rewritten.contains("__amerim_rt__.assert_truthy((y)"));

        // Verify the rewritten output parses cleanly as valid Python!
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
        assert!(rewritten.contains("__amerim_rt__.assert_cmp((await get_val()), \"==\", (42)"));
        assert!(parse_module(&rewritten).is_ok());
    }
}
