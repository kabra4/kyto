//! Marker decorators and `pytestmark`: mark names, usefixtures, and parametrize flags.

use ruff_python_ast::{Decorator, Expr};

use super::parametrize::extract_static_parametrize_ids;

pub(super) struct DecoratorInfo {
    pub(super) markers: Vec<String>,
    pub(super) usefixtures: Vec<String>,
    pub(super) has_parametrize: bool,
    pub(super) has_dynamic_parametrize: bool,
    pub(super) has_dynamic_marks: bool,
    pub(super) param_id_layers: Vec<Vec<String>>,
}

pub(super) fn inspect_decorators(decorators: &[Decorator]) -> DecoratorInfo {
    let mut info = DecoratorInfo {
        markers: Vec::new(),
        usefixtures: Vec::new(),
        has_parametrize: false,
        has_dynamic_parametrize: false,
        has_dynamic_marks: false,
        param_id_layers: Vec::new(),
    };

    // Decorators in Python apply bottom-up; pytest's stacked parametrize
    // matches decorator application order (bottom decorator = outer loop).
    for dec in decorators.iter().rev() {
        if let Some((mark_name, call_opt)) = parse_mark_expr(&dec.expression) {
            if !info.markers.contains(&mark_name) {
                info.markers.push(mark_name.clone());
            }
            if mark_name == "usefixtures" {
                if let Some(call) = call_opt {
                    for arg in &call.arguments.args {
                        if let Expr::StringLiteral(s) = arg {
                            let v = s.value.to_str().to_string();
                            if !v.is_empty() && !info.usefixtures.contains(&v) {
                                info.usefixtures.push(v);
                            }
                        }
                    }
                }
            }
            if mark_name == "parametrize" {
                info.has_parametrize = true;
                if let Some(call) = call_opt {
                    match extract_static_parametrize_ids(call) {
                        Some((ids, has_marks)) => {
                            info.param_id_layers.push(ids);
                            if has_marks {
                                info.has_dynamic_marks = true;
                            }
                        }
                        None => {
                            info.has_dynamic_parametrize = true;
                            info.has_dynamic_marks = true;
                        }
                    }
                } else {
                    info.has_dynamic_parametrize = true;
                }
            }
        }
    }

    info
}

/// Extracts `(mark_name, Option<&ExprCall>)` from expressions like:
/// - `pytest.mark.slow`
/// - `pytest.mark.skip(reason="...")`
/// - `mark.parametrize(...)`
/// - `unittest.skip(...)` / `unittest.skipIf(...)`
fn parse_mark_expr<'a>(expr: &'a Expr) -> Option<(String, Option<&'a ruff_python_ast::ExprCall>)> {
    match expr {
        Expr::Call(call) => {
            let name = parse_mark_target(&call.func)?;
            Some((name, Some(call)))
        }
        other => {
            let name = parse_mark_target(other)?;
            Some((name, None))
        }
    }
}

fn parse_mark_target(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Attribute(attr) => {
            let attr_name = attr.attr.as_str();
            match attr.value.as_ref() {
                // pytest.mark.<name>
                Expr::Attribute(inner) if inner.attr.as_str() == "mark" => {
                    Some(attr_name.to_string())
                }
                // mark.<name>
                Expr::Name(n) if n.id.as_str() == "mark" => Some(attr_name.to_string()),
                // unittest.skip / skipIf / skipUnless / expectedFailure
                Expr::Name(n)
                    if n.id.as_str() == "unittest"
                        && matches!(
                            attr_name,
                            "skip" | "skipIf" | "skipUnless" | "expectedFailure"
                        ) =>
                {
                    Some(attr_name.to_string())
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn extract_usefixtures_from_call(call: &ruff_python_ast::ExprCall, out: &mut Vec<String>) {
    for arg in &call.arguments.args {
        if let Expr::StringLiteral(s) = arg {
            let v = s.value.to_str().to_string();
            if !v.is_empty() && !out.contains(&v) {
                out.push(v);
            }
        }
    }
}

pub(super) fn extract_pytestmark_expr(expr: &Expr) -> (Vec<String>, Vec<String>, bool) {
    match expr {
        Expr::List(l) => {
            let mut out = Vec::new();
            let mut ufs = Vec::new();
            let mut dyn_flag = false;
            for el in &l.elts {
                if let Some((m, call_opt)) = parse_mark_expr(el) {
                    if m == "usefixtures" {
                        if let Some(call) = call_opt {
                            extract_usefixtures_from_call(call, &mut ufs);
                        }
                    }
                    out.push(m);
                } else {
                    dyn_flag = true;
                }
            }
            (out, ufs, dyn_flag)
        }
        Expr::Tuple(t) => {
            let mut out = Vec::new();
            let mut ufs = Vec::new();
            let mut dyn_flag = false;
            for el in &t.elts {
                if let Some((m, call_opt)) = parse_mark_expr(el) {
                    if m == "usefixtures" {
                        if let Some(call) = call_opt {
                            extract_usefixtures_from_call(call, &mut ufs);
                        }
                    }
                    out.push(m);
                } else {
                    dyn_flag = true;
                }
            }
            (out, ufs, dyn_flag)
        }
        other => {
            if let Some((m, call_opt)) = parse_mark_expr(other) {
                let mut ufs = Vec::new();
                if m == "usefixtures" {
                    if let Some(call) = call_opt {
                        extract_usefixtures_from_call(call, &mut ufs);
                    }
                }
                (vec![m], ufs, false)
            } else {
                (Vec::new(), Vec::new(), true)
            }
        }
    }
}

