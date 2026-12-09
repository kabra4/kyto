//! Detection of module-level skips (`importorskip`, `pytest.skip`, `raise SkipTest`).

use ruff_python_ast::{Expr, Stmt};

/// Detect top-level calls/raises that can skip a module at import time
/// (`pytest.importorskip(...)`, `pytest.skip(...)`, `raise unittest.SkipTest(...)`),
/// without descending into `def` or `class` bodies.
pub(super) fn stmt_has_module_level_skip(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::FunctionDef(_) | Stmt::ClassDef(_) => false,
        Stmt::Expr(e) => expr_has_module_level_skip(&e.value),
        Stmt::Assign(a) => expr_has_module_level_skip(&a.value),
        Stmt::AnnAssign(a) => a
            .value
            .as_deref()
            .is_some_and(expr_has_module_level_skip),
        Stmt::AugAssign(a) => expr_has_module_level_skip(&a.value),
        Stmt::Raise(r) => r.exc.as_deref().is_some_and(expr_is_skiptest_raise),
        Stmt::If(s) => {
            expr_has_module_level_skip(&s.test)
                || s.body.iter().any(stmt_has_module_level_skip)
                || s.elif_else_clauses.iter().any(|c| {
                    c.test.as_ref().is_some_and(expr_has_module_level_skip)
                        || c.body.iter().any(stmt_has_module_level_skip)
                })
        }
        Stmt::Try(s) => {
            s.body.iter().any(stmt_has_module_level_skip)
                || s.handlers.iter().any(|h| match h {
                    ruff_python_ast::ExceptHandler::ExceptHandler(eh) => {
                        eh.body.iter().any(stmt_has_module_level_skip)
                    }
                })
                || s.orelse.iter().any(stmt_has_module_level_skip)
                || s.finalbody.iter().any(stmt_has_module_level_skip)
        }
        Stmt::With(s) => {
            s.items
                .iter()
                .any(|i| expr_has_module_level_skip(&i.context_expr))
                || s.body.iter().any(stmt_has_module_level_skip)
        }
        Stmt::For(s) => {
            s.body.iter().any(stmt_has_module_level_skip)
                || s.orelse.iter().any(stmt_has_module_level_skip)
        }
        Stmt::While(s) => {
            s.body.iter().any(stmt_has_module_level_skip)
                || s.orelse.iter().any(stmt_has_module_level_skip)
        }
        Stmt::Match(s) => s
            .cases
            .iter()
            .any(|c| c.body.iter().any(stmt_has_module_level_skip)),
        _ => false,
    }
}

fn expr_has_module_level_skip(expr: &Expr) -> bool {
    match expr {
        Expr::Call(call) => {
            let is_skip_call = match call.func.as_ref() {
                Expr::Attribute(attr) => {
                    let method = attr.attr.as_str();
                    if method == "importorskip" {
                        true
                    } else if method == "skip" {
                        // Match `pytest.skip(...)` / `_pytest.outcomes.skip(...)`
                        matches!(attr.value.as_ref(), Expr::Name(n) if n.id.as_str() == "pytest")
                            || matches!(attr.value.as_ref(), Expr::Attribute(a) if a.attr.as_str() == "outcomes")
                    } else {
                        false
                    }
                }
                Expr::Name(n) => matches!(n.id.as_str(), "importorskip" | "skip"),
                _ => false,
            };
            is_skip_call
                || expr_has_module_level_skip(&call.func)
                || call
                    .arguments
                    .args
                    .iter()
                    .any(expr_has_module_level_skip)
                || call
                    .arguments
                    .keywords
                    .iter()
                    .any(|kw| expr_has_module_level_skip(&kw.value))
        }
        Expr::Named(n) => expr_has_module_level_skip(&n.value),
        Expr::If(i) => {
            expr_has_module_level_skip(&i.test)
                || expr_has_module_level_skip(&i.body)
                || expr_has_module_level_skip(&i.orelse)
        }
        Expr::BoolOp(b) => b.values.iter().any(expr_has_module_level_skip),
        _ => false,
    }
}

fn expr_is_skiptest_raise(expr: &Expr) -> bool {
    let target = match expr {
        Expr::Call(c) => c.func.as_ref(),
        other => other,
    };
    match target {
        Expr::Name(n) => matches!(n.id.as_str(), "SkipTest" | "Skipped"),
        Expr::Attribute(a) => matches!(a.attr.as_str(), "SkipTest" | "Skipped"),
        _ => false,
    }
}
