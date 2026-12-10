//! Static `@pytest.mark.parametrize` expansion into pytest-style parameter IDs.

use ruff_python_ast::{Expr, Number, UnaryOp};

/// Attempts to statically extract parameter IDs from `@pytest.mark.parametrize(argnames, argvalues, ids=...)`.
/// Returns `Some((ids, has_per_param_marks))` if completely static, or `None` if dynamic.
pub(super) fn extract_static_parametrize_ids(
    call: &ruff_python_ast::ExprCall,
) -> Option<(Vec<String>, bool)> {
    let args = &call.arguments.args;
    let kwargs = &call.arguments.keywords;

    let argnames_expr = args.first().or_else(|| {
        kwargs
            .iter()
            .find(|k| k.arg.as_deref() == Some("argnames"))
            .map(|k| &k.value)
    })?;
    let argvalues_expr = args.get(1).or_else(|| {
        kwargs
            .iter()
            .find(|k| k.arg.as_deref() == Some("argvalues"))
            .map(|k| &k.value)
    })?;

    let argnames = extract_argnames(argnames_expr)?;
    let elements = match argvalues_expr {
        Expr::List(l) => &l.elts,
        Expr::Tuple(t) => &t.elts,
        _ => return None,
    };

    // Check optional `ids=` keyword
    let explicit_ids: Option<Vec<String>> =
        if let Some(ids_kw) = kwargs.iter().find(|k| k.arg.as_deref() == Some("ids")) {
            match &ids_kw.value {
                Expr::NoneLiteral(_) => None,
                Expr::List(l) => {
                    let mut out = Vec::with_capacity(l.elts.len());
                    for el in &l.elts {
                        out.push(expr_to_literal_id(el)?);
                    }
                    Some(out)
                }
                Expr::Tuple(t) => {
                    let mut out = Vec::with_capacity(t.elts.len());
                    for el in &t.elts {
                        out.push(expr_to_literal_id(el)?);
                    }
                    Some(out)
                }
                // Callable ids=... -> dynamic!
                _ => return None,
            }
        } else {
            None
        };

    let mut out_ids = Vec::with_capacity(elements.len());
    let mut has_param_marks = false;

    for (idx, el) in elements.iter().enumerate() {
        // Check if element is `pytest.param(*values, id=..., marks=...)`
        if let Expr::Call(pcall) = el {
            if is_pytest_param_call(pcall) {
                if pcall
                    .arguments
                    .keywords
                    .iter()
                    .any(|k| k.arg.as_deref() == Some("marks"))
                {
                    has_param_marks = true;
                }
                if let Some(id_kw) = pcall
                    .arguments
                    .keywords
                    .iter()
                    .find(|k| k.arg.as_deref() == Some("id"))
                {
                    if let Some(id_str) = expr_to_literal_id(&id_kw.value) {
                        out_ids.push(id_str);
                        continue;
                    }
                    return None;
                }
                // Build ID from param args
                let parts: Option<Vec<String>> = pcall
                    .arguments
                    .args
                    .iter()
                    .enumerate()
                    .map(|(ai, a)| {
                        let fallback_name = argnames.get(ai).map(|s| s.as_str()).unwrap_or("val");
                        expr_to_pytest_id(a, fallback_name, idx)
                    })
                    .collect();
                out_ids.push(parts?.join("-"));
                continue;
            }
        }

        if let Some(ref eids) = explicit_ids {
            if let Some(id) = eids.get(idx) {
                out_ids.push(id.clone());
                continue;
            }
        }

        if argnames.len() > 1 {
            let tuple_elts = match el {
                Expr::Tuple(t) => &t.elts,
                Expr::List(l) => &l.elts,
                _ => return None,
            };
            let parts: Option<Vec<String>> = tuple_elts
                .iter()
                .enumerate()
                .map(|(ai, a)| {
                    let fallback_name = argnames.get(ai).map(|s| s.as_str()).unwrap_or("val");
                    expr_to_pytest_id(a, fallback_name, idx)
                })
                .collect();
            out_ids.push(parts?.join("-"));
        } else {
            let fallback_name = argnames.first().map(|s| s.as_str()).unwrap_or("val");
            out_ids.push(expr_to_pytest_id(el, fallback_name, idx)?);
        }
    }

    Some((out_ids, has_param_marks))
}

fn is_pytest_param_call(call: &ruff_python_ast::ExprCall) -> bool {
    match call.func.as_ref() {
        Expr::Attribute(a) => a.attr.as_str() == "param",
        Expr::Name(n) => n.id.as_str() == "param",
        _ => false,
    }
}

fn extract_argnames(expr: &Expr) -> Option<Vec<String>> {
    match expr {
        Expr::StringLiteral(s) => {
            let text = s.value.to_str();
            let names: Vec<String> = text
                .split(',')
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect();
            Some(names)
        }
        Expr::List(l) => l
            .elts
            .iter()
            .map(|e| match e {
                Expr::StringLiteral(s) => Some(s.value.to_str().to_string()),
                _ => None,
            })
            .collect(),
        Expr::Tuple(t) => t
            .elts
            .iter()
            .map(|e| match e {
                Expr::StringLiteral(s) => Some(s.value.to_str().to_string()),
                _ => None,
            })
            .collect(),
        _ => None,
    }
}

fn expr_to_literal_id(expr: &Expr) -> Option<String> {
    match expr {
        Expr::StringLiteral(s) => Some(s.value.to_str().to_string()),
        Expr::NumberLiteral(n) => match &n.value {
            Number::Int(i) => Some(i.to_string()),
            Number::Float(f) => Some(format!("{f}")),
            Number::Complex { .. } => None,
        },
        Expr::BooleanLiteral(b) => Some(if b.value {
            "True".into()
        } else {
            "False".into()
        }),
        Expr::NoneLiteral(_) => Some("None".into()),
        Expr::UnaryOp(u) if matches!(u.op, UnaryOp::USub) => {
            let inner = expr_to_literal_id(&u.operand)?;
            Some(format!("-{inner}"))
        }
        _ => None,
    }
}

fn expr_to_pytest_id(expr: &Expr, argname: &str, idx: usize) -> Option<String> {
    if let Some(lit) = expr_to_literal_id(expr) {
        return Some(lit);
    }
    // For compound literals (lists, dicts, sets, tuples), pytest formats as `<argname><idx>`.
    match expr {
        Expr::List(_) | Expr::Dict(_) | Expr::Set(_) | Expr::Tuple(_) => {
            Some(format!("{argname}{idx}"))
        }
        _ => None,
    }
}

pub(super) fn combine_param_id_layers(layers: &[Vec<String>]) -> Vec<String> {
    if layers.is_empty() {
        return Vec::new();
    }
    let mut acc = layers[0].clone();
    for layer in &layers[1..] {
        let mut next = Vec::with_capacity(acc.len() * layer.len());
        for a in &acc {
            for b in layer {
                next.push(format!("{a}-{b}"));
            }
        }
        acc = next;
    }
    acc
}
