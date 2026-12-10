//! Plugin and hook detection: `pytest_plugins`, hook implementations, and `@hookspec`.

use ruff_python_ast::{Decorator, Expr};

/// Extract statically known plugin module names from `pytest_plugins = ...`.
/// Returns `(static_plugins, is_dynamic)`. Empty lists/tuples/strings return `(vec![], false)`.
pub(super) fn extract_pytest_plugins_expr(expr: &Expr) -> (Vec<String>, bool) {
    match expr {
        Expr::StringLiteral(s) => {
            let text = s.value.to_str().trim();
            if text.is_empty() {
                (Vec::new(), false)
            } else {
                (vec![text.to_string()], false)
            }
        }
        Expr::List(l) => {
            let mut out = Vec::new();
            let mut is_dyn = false;
            for el in &l.elts {
                if let Expr::StringLiteral(s) = el {
                    let text = s.value.to_str().trim();
                    if !text.is_empty() {
                        out.push(text.to_string());
                    }
                } else {
                    is_dyn = true;
                }
            }
            (out, is_dyn)
        }
        Expr::Tuple(t) => {
            let mut out = Vec::new();
            let mut is_dyn = false;
            for el in &t.elts {
                if let Expr::StringLiteral(s) = el {
                    let text = s.value.to_str().trim();
                    if !text.is_empty() {
                        out.push(text.to_string());
                    }
                } else {
                    is_dyn = true;
                }
            }
            (out, is_dyn)
        }
        Expr::NoneLiteral(_) => (Vec::new(), false),
        _ => (Vec::new(), true),
    }
}

/// Returns the pytest hook name implemented by `f`, if any.
/// Inspects `@pytest.hookimpl(specname=...)` / `@hookimpl(...)` decorators anywhere,
/// and bare `def pytest_*` functions in `conftest.py` (or `pytest_generate_tests` anywhere).
pub(super) fn extract_hook_name(
    f: &ruff_python_ast::StmtFunctionDef,
    is_conftest: bool,
) -> Option<String> {
    let fname = f.name.as_str();
    for dec in &f.decorator_list {
        let (target, call_opt) = match &dec.expression {
            Expr::Call(c) => (c.func.as_ref(), Some(c)),
            other => (other, None),
        };
        let is_hookimpl = match target {
            Expr::Attribute(a) => a.attr.as_str() == "hookimpl",
            Expr::Name(n) => n.id.as_str() == "hookimpl",
            _ => false,
        };
        if is_hookimpl {
            if let Some(call) = call_opt {
                if let Some(kw) = call
                    .arguments
                    .keywords
                    .iter()
                    .find(|k| k.arg.as_deref() == Some("specname"))
                {
                    if let Expr::StringLiteral(s) = &kw.value {
                        let sn = s.value.to_str().trim();
                        if !sn.is_empty() {
                            return Some(sn.to_string());
                        }
                    }
                }
            }
            return Some(fname.to_string());
        }
    }

    if is_conftest && fname.starts_with("pytest_") {
        return Some(fname.to_string());
    }
    if fname == "pytest_generate_tests" {
        return Some(fname.to_string());
    }
    None
}

pub(super) fn has_hookspec_decorator(decorators: &[Decorator]) -> bool {
    decorators.iter().any(|dec| {
        let target = match &dec.expression {
            Expr::Call(c) => c.func.as_ref(),
            other => other,
        };
        match target {
            Expr::Attribute(a) => a.attr.as_str() == "hookspec",
            Expr::Name(n) => n.id.as_str() == "hookspec",
            _ => false,
        }
    })
}
