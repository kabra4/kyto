//! Marker decorators and `pytestmark`: mark names, usefixtures, and parametrize flags.

use ruff_python_ast::{Decorator, Expr};

use super::parametrize::extract_static_parametrize_ids;

pub(super) struct DecoratorInfo {
    pub(super) markers: Vec<String>,
    pub(super) usefixtures: Vec<String>,
    pub(super) xdist_groups: Vec<String>,
    pub(super) has_dynamic_xdist_group: bool,
    pub(super) has_parametrize: bool,
    pub(super) has_dynamic_parametrize: bool,
    pub(super) has_dynamic_marks: bool,
    pub(super) param_id_layers: Vec<Vec<String>>,
}

pub(super) fn inspect_decorators(decorators: &[Decorator]) -> DecoratorInfo {
    let mut info = DecoratorInfo {
        markers: Vec::new(),
        usefixtures: Vec::new(),
        xdist_groups: Vec::new(),
        has_dynamic_xdist_group: false,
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
            if mark_name == "xdist_group" {
                match extract_xdist_group_arg(call_opt) {
                    Some(g) => {
                        if !info.xdist_groups.contains(&g) {
                            info.xdist_groups.push(g);
                        }
                    }
                    None => {
                        info.has_dynamic_xdist_group = true;
                    }
                }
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
        } else if !is_known_non_mark_decorator(&dec.expression) {
            // Custom decorator alias (e.g. `db = pytest.mark.xdist_group("db"); @db`)
            // may attach `xdist_group` at import time.
            info.has_dynamic_xdist_group = true;
        }
    }

    info
}

fn is_known_non_mark_decorator(expr: &Expr) -> bool {
    let target = match expr {
        Expr::Call(c) => c.func.as_ref(),
        other => other,
    };
    match target {
        Expr::Name(n) => matches!(
            n.id.as_str(),
            "staticmethod" | "classmethod" | "property" | "abstractmethod" | "override" | "patch"
        ),
        Expr::Attribute(a) => matches!(a.attr.as_str(), "patch" | "object" | "dict"),
        _ => false,
    }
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

/// Extract static string group name from `@pytest.mark.xdist_group(...)` (or bare mark).
/// Returns `Some(name)` when statically known (defaulting to `"default"` for no args),
/// or `None` when a non-literal expression requires runtime evaluation.
fn extract_xdist_group_arg(call_opt: Option<&ruff_python_ast::ExprCall>) -> Option<String> {
    let Some(call) = call_opt else {
        return Some("default".to_string());
    };
    if let Some(first) = call.arguments.args.first() {
        return match first {
            Expr::StringLiteral(s) => Some(s.value.to_str().to_string()),
            _ => None,
        };
    }
    let mut has_splat = false;
    for kw in &call.arguments.keywords {
        match kw.arg.as_deref() {
            Some("name") => {
                return match &kw.value {
                    Expr::StringLiteral(s) => Some(s.value.to_str().to_string()),
                    _ => None,
                };
            }
            None => has_splat = true,
            _ => {}
        }
    }
    if has_splat {
        None
    } else {
        Some("default".to_string())
    }
}

pub(super) struct PytestmarkInfo {
    pub(super) markers: Vec<String>,
    pub(super) usefixtures: Vec<String>,
    pub(super) xdist_groups: Vec<String>,
    pub(super) has_dynamic_xdist_group: bool,
    pub(super) is_dynamic: bool,
}

fn collect_pytestmark_item(expr: &Expr, out: &mut PytestmarkInfo) {
    if let Some((m, call_opt)) = parse_mark_expr(expr) {
        if m == "usefixtures" {
            if let Some(call) = call_opt {
                extract_usefixtures_from_call(call, &mut out.usefixtures);
            }
        }
        if m == "xdist_group" {
            match extract_xdist_group_arg(call_opt) {
                Some(g) => {
                    if !out.xdist_groups.contains(&g) {
                        out.xdist_groups.push(g);
                    }
                }
                None => out.has_dynamic_xdist_group = true,
            }
        }
        out.markers.push(m);
    } else {
        out.is_dynamic = true;
    }
}

pub(super) fn extract_pytestmark_expr(expr: &Expr) -> PytestmarkInfo {
    let mut info = PytestmarkInfo {
        markers: Vec::new(),
        usefixtures: Vec::new(),
        xdist_groups: Vec::new(),
        has_dynamic_xdist_group: false,
        is_dynamic: false,
    };
    match expr {
        Expr::List(l) => {
            for el in &l.elts {
                collect_pytestmark_item(el, &mut info);
            }
        }
        Expr::Tuple(t) => {
            for el in &t.elts {
                collect_pytestmark_item(el, &mut info);
            }
        }
        other => {
            collect_pytestmark_item(other, &mut info);
        }
    }
    info
}

