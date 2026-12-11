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

    Some((make_unique_ids(out_ids), has_param_marks))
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

/// pytest's id for a literal: strings `ascii_escaped`, numbers as Python's `str()`.
/// `None` when kyto can't match pytest statically (runtime collection decides).
fn expr_to_literal_id(expr: &Expr) -> Option<String> {
    match expr {
        Expr::StringLiteral(s) => {
            let text = s.value.to_str();
            // A lone surrogate (`"\ud800"`) can't live in a Rust string; ruff swaps in U+FFFD.
            if text.contains('\u{FFFD}') {
                return None;
            }
            Some(ascii_escaped(text))
        }
        Expr::NumberLiteral(n) => match &n.value {
            Number::Int(i) => {
                let s = i.to_string();
                s.bytes().all(|b| b.is_ascii_digit()).then_some(s)
            }
            Number::Float(f) => Some(python_float_str(*f)),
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
    // pytest 9.2+ turns auto ids of strings over 100 chars into `<argname><idx>`; older
    // pytest keeps them. Only the worker knows the pytest version.
    if let Expr::StringLiteral(s) = expr
        && s.value.to_str().chars().count() > LONG_STR_ID_LIMIT
    {
        return None;
    }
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

const LONG_STR_ID_LIMIT: usize = 100;

/// pytest `make_unique_parameterset_ids`: suffix duplicates (`a0`, `a1`; `7_0`, `7_1`).
fn make_unique_ids(ids: Vec<String>) -> Vec<String> {
    use std::collections::{HashMap, HashSet};
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for id in &ids {
        *counts.entry(id.as_str()).or_default() += 1;
    }
    if counts.len() == ids.len() {
        return ids;
    }
    let taken: HashSet<&str> = ids.iter().map(String::as_str).collect();
    let mut next: HashMap<&str, usize> = HashMap::new();
    let mut out = ids.clone();
    for (index, id) in ids.iter().enumerate() {
        if counts[id.as_str()] <= 1 {
            continue;
        }
        let sep = if id.ends_with(|c: char| c.is_ascii_digit()) {
            "_"
        } else {
            ""
        };
        let mut n = next.get(id.as_str()).copied().unwrap_or(0);
        let mut new = format!("{id}{sep}{n}");
        while taken.contains(new.as_str()) {
            n += 1;
            new = format!("{id}{sep}{n}");
        }
        out[index] = new;
        next.insert(id.as_str(), n + 1);
    }
    out
}

/// pytest `ascii_escaped` for `str`: Python's `unicode_escape` codec.
fn ascii_escaped(s: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            ' '..='~' => out.push(c),
            c if (c as u32) < 0x100 => write!(out, "\\x{:02x}", c as u32).unwrap(),
            c if (c as u32) < 0x10000 => write!(out, "\\u{:04x}", c as u32).unwrap(),
            c => write!(out, "\\U{:08x}", c as u32).unwrap(),
        }
    }
    out
}

/// Python's `str(float)` (`repr`): shortest round-trip digits, scientific below 1e-4 and
/// from 1e16 (`1e+16`, `1e-05`), else positional with at least one decimal (`1.0`).
fn python_float_str(f: f64) -> String {
    if f.is_nan() {
        return "nan".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "inf".into() } else { "-inf".into() };
    }
    // Rust `{:e}` gives the shortest round-trip digits: "1.5e-5", "1e20", "0e0".
    let sci = format!("{f:e}");
    let (mantissa, exp) = sci.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap();
    let (sign, mantissa) = match mantissa.strip_prefix('-') {
        Some(m) => ("-", m),
        None => ("", mantissa),
    };
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    if f == 0.0 {
        return format!("{sign}0.0");
    }
    if (-4..16).contains(&exp) {
        let point = exp + 1; // digits before the decimal point
        let body = if point <= 0 {
            format!("0.{}{}", "0".repeat((-point) as usize), digits)
        } else if point as usize >= digits.len() {
            format!("{}{}.0", digits, "0".repeat(point as usize - digits.len()))
        } else {
            let (a, b) = digits.split_at(point as usize);
            format!("{a}.{b}")
        };
        return format!("{sign}{body}");
    }
    let mant = if digits.len() > 1 {
        format!("{}.{}", &digits[..1], &digits[1..])
    } else {
        digits
    };
    let esign = if exp < 0 { '-' } else { '+' };
    format!("{sign}{mant}e{esign}{:02}", exp.abs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float_ids_match_python_str() {
        for (f, want) in [
            (1.0, "1.0"),
            (0.1, "0.1"),
            (2300.5, "2300.5"),
            (1e16, "1e+16"),
            (1e15, "1000000000000000.0"),
            (1.5e-5, "1.5e-05"),
            (0.0001, "0.0001"),
            (1.25e300, "1.25e+300"),
            (-2.5, "-2.5"),
            (0.0, "0.0"),
            (f64::INFINITY, "inf"),
            (f64::NAN, "nan"),
        ] {
            assert_eq!(python_float_str(f), want, "{f}");
        }
    }

    #[test]
    fn strings_are_ascii_escaped_like_pytest() {
        assert_eq!(ascii_escaped("plain-id"), "plain-id");
        assert_eq!(ascii_escaped("²"), "\\xb2");
        assert_eq!(ascii_escaped("Kapa\u{2018}a"), "Kapa\\u2018a");
        assert_eq!(ascii_escaped("a\nb\tc"), "a\\nb\\tc");
        assert_eq!(ascii_escaped("maps\\.com"), "maps\\\\.com");
        assert_eq!(ascii_escaped("\u{1F600}"), "\\U0001f600");
        assert_eq!(ascii_escaped("\u{7f}"), "\\x7f");
    }

    #[test]
    fn duplicate_ids_get_pytest_suffixes() {
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(make_unique_ids(ids(&["a", "b"])), ids(&["a", "b"]));
        assert_eq!(make_unique_ids(ids(&["f", "f"])), ids(&["f0", "f1"]));
        assert_eq!(
            make_unique_ids(ids(&["7", "7", "x"])),
            ids(&["7_0", "7_1", "x"])
        );
        // A suffixed id that already exists is skipped.
        assert_eq!(
            make_unique_ids(ids(&["a", "a", "a0"])),
            ids(&["a1", "a2", "a0"])
        );
    }
}
