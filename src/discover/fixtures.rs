//! `@pytest.fixture` detection and fixture metadata extraction.

use ruff_python_ast::{Decorator, Expr};
use ruff_text_size::Ranged;

use super::model::DiscoveredFixture;
use super::parse::{LineIndex, extract_func_param_names};

pub(super) fn is_fixture_decorator_list(decorators: &[Decorator]) -> bool {
    decorators.iter().any(is_fixture_decorator)
}

fn is_fixture_decorator(dec: &Decorator) -> bool {
    let target = match &dec.expression {
        Expr::Call(c) => c.func.as_ref(),
        other => other,
    };
    match target {
        Expr::Attribute(a) => a.attr.as_str() == "fixture",
        Expr::Name(n) => n.id.as_str() == "fixture",
        _ => false,
    }
}

pub(super) fn extract_fixture_def(
    f: &ruff_python_ast::StmtFunctionDef,
    line_index: &LineIndex,
) -> Option<DiscoveredFixture> {
    let dec = f.decorator_list.iter().find(|d| is_fixture_decorator(d))?;
    let mut scope = "function".to_string();
    let mut autouse = false;
    let mut has_params = false;
    let mut name = f.name.to_string();

    if let Expr::Call(call) = &dec.expression {
        if let Some(first_arg) = call.arguments.args.first() {
            if let Expr::StringLiteral(s) = first_arg {
                scope = s.value.to_str().to_string();
            } else {
                scope = "dynamic".to_string();
            }
        }
        for kw in &call.arguments.keywords {
            match kw.arg.as_deref() {
                Some("scope") => {
                    if let Expr::StringLiteral(s) = &kw.value {
                        scope = s.value.to_str().to_string();
                    } else {
                        scope = "dynamic".to_string();
                    }
                }
                Some("autouse") => {
                    if let Expr::BooleanLiteral(b) = &kw.value {
                        autouse = b.value;
                    }
                }
                Some("params") => {
                    if !matches!(kw.value, Expr::NoneLiteral(_)) {
                        has_params = true;
                    }
                }
                Some("name") => {
                    if let Expr::StringLiteral(s) = &kw.value {
                        name = s.value.to_str().to_string();
                    }
                }
                _ => {}
            }
        }
    }

    Some(DiscoveredFixture {
        name,
        scope,
        autouse,
        has_params,
        is_async: f.is_async,
        argnames: extract_func_param_names(&f.parameters, false),
        line: line_index.line_number(f.range().start().to_usize()),
    })
}

