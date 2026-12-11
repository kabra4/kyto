//! Per-file AST parsing: turns one Python source file into a `FileDiscovery`.

use globset::GlobSet;
use ruff_python_ast::{Expr, ModModule, Stmt};
use ruff_python_parser::parse_module;
use ruff_text_size::Ranged;
use std::collections::BTreeSet;

use super::fixtures::{extract_fixture_def, is_fixture_decorator_list};
use super::hooks::{extract_hook_name, extract_pytest_plugins_expr, has_hookspec_decorator};
use super::marks::{extract_pytestmark_expr, inspect_decorators};
use super::model::{DiscoveredTest, FileDiscovery};
use super::parametrize::combine_param_id_layers;
use super::skip::stmt_has_module_level_skip;

/// Pure-Rust static AST analysis of a single Python test file using Ruff's parser.
pub fn parse_file_discovery(
    file_rel: &str,
    content_hash: &str,
    source: &str,
    class_globs: &GlobSet,
    func_globs: &GlobSet,
) -> FileDiscovery {
    let parsed = match parse_module(source) {
        Ok(p) => p,
        Err(e) => {
            return FileDiscovery {
                file_rel: file_rel.to_string(),
                content_hash: content_hash.to_string(),
                tests: Vec::new(),
                fixtures: Vec::new(),
                imports: Vec::new(),
                has_dynamic_pytestmark: false,
                has_generate_tests_hook: false,
                has_addoption_hook: false,
                has_configure_hook: false,
                has_collection_modifyitems_hook: false,
                has_session_hooks: false,
                has_makereport_hook: false,
                has_assertrepr_hook: false,
                has_ignore_collect_hook: false,
                has_logreport_hook: false,
                has_terminal_summary_hook: false,
                has_report_header_hook: false,
                pytest_plugins: Vec::new(),
                has_dynamic_pytest_plugins: false,
                unsupported_hooks: Vec::new(),
                module_usefixtures: Vec::new(),
                has_module_level_skip: false,
                has_dynamic_tests: false,
                parse_error: Some(format!("SyntaxError: {e}")),
            };
        }
    };

    let module: ModModule = parsed.into_syntax();
    let line_index = LineIndex::new(source);
    let is_conftest = file_rel == "conftest.py" || file_rel.ends_with("/conftest.py");

    let mut tests = Vec::new();
    let mut fixtures = Vec::new();
    let mut imports = Vec::new();
    let mut module_marks: Vec<String> = Vec::new();
    let mut module_usefixtures: Vec<String> = Vec::new();
    let mut module_xdist_groups: Vec<String> = Vec::new();
    let mut has_dynamic_module_xdist_group = false;
    let mut has_dynamic_pytestmark = false;
    let mut has_generate_tests_hook = false;
    let mut has_addoption_hook = false;
    let mut has_configure_hook = false;
    let mut has_collection_modifyitems_hook = false;
    let mut has_session_hooks = false;
    let mut has_makereport_hook = false;
    let mut has_assertrepr_hook = false;
    let mut has_ignore_collect_hook = false;
    let mut has_logreport_hook = false;
    let mut has_terminal_summary_hook = false;
    let mut has_report_header_hook = false;
    let mut pytest_plugins: Vec<String> = Vec::new();
    let mut has_dynamic_pytest_plugins = false;
    let mut unsupported_hooks: Vec<String> = Vec::new();
    let mut has_module_level_skip = false;
    let mut has_dynamic_tests = false;

    // First pass: gather module-level pytestmark, pytest_plugins, imports, fixtures, hooks.
    for stmt in &module.body {
        if !has_module_level_skip && stmt_has_module_level_skip(stmt) {
            has_module_level_skip = true;
        }
        if !is_conftest
            && !has_dynamic_tests
            && stmt_has_dynamic_tests(stmt, class_globs, func_globs, false)
        {
            has_dynamic_tests = true;
        }
        match stmt {
            Stmt::Import(imp) => {
                for alias in &imp.names {
                    imports.push(alias.name.to_string());
                }
            }
            Stmt::ImportFrom(imp) => {
                if let Some(ref m) = imp.module {
                    imports.push(m.to_string());
                }
                if is_conftest {
                    for alias in &imp.names {
                        let hname = alias
                            .asname
                            .as_ref()
                            .map(|a| a.as_str())
                            .unwrap_or(alias.name.as_str());
                        match hname {
                            "pytest_generate_tests" => has_generate_tests_hook = true,
                            "pytest_addoption" => has_addoption_hook = true,
                            "pytest_configure" | "pytest_unconfigure" => has_configure_hook = true,
                            "pytest_collection_modifyitems" => {
                                has_collection_modifyitems_hook = true
                            }
                            "pytest_sessionstart" | "pytest_sessionfinish" => {
                                has_session_hooks = true
                            }
                            "pytest_runtest_makereport" => has_makereport_hook = true,
                            "pytest_assertrepr_compare" => has_assertrepr_hook = true,
                            "pytest_ignore_collect" => has_ignore_collect_hook = true,
                            "pytest_runtest_logreport" => has_logreport_hook = true,
                            "pytest_terminal_summary" => has_terminal_summary_hook = true,
                            "pytest_report_header" => has_report_header_hook = true,
                            _ => {}
                        }
                    }
                }
            }
            Stmt::Assign(assign) => {
                for target in &assign.targets {
                    if let Expr::Name(n) = target {
                        if n.id.as_str() == "pytestmark" {
                            let pm = extract_pytestmark_expr(&assign.value);
                            module_marks.extend(pm.markers);
                            module_usefixtures.extend(pm.usefixtures);
                            module_xdist_groups.extend(pm.xdist_groups);
                            if pm.has_dynamic_xdist_group {
                                has_dynamic_module_xdist_group = true;
                            }
                            if pm.is_dynamic {
                                has_dynamic_pytestmark = true;
                            }
                        } else if n.id.as_str() == "pytest_plugins" {
                            let (ps, dyn_p) = extract_pytest_plugins_expr(&assign.value);
                            pytest_plugins.extend(ps);
                            if dyn_p {
                                has_dynamic_pytest_plugins = true;
                            }
                        }
                    }
                }
            }
            Stmt::AnnAssign(ann) => {
                if let Expr::Name(n) = ann.target.as_ref() {
                    if let Some(ref value) = ann.value {
                        if n.id.as_str() == "pytestmark" {
                            let pm = extract_pytestmark_expr(value);
                            module_marks.extend(pm.markers);
                            module_usefixtures.extend(pm.usefixtures);
                            module_xdist_groups.extend(pm.xdist_groups);
                            if pm.has_dynamic_xdist_group {
                                has_dynamic_module_xdist_group = true;
                            }
                            if pm.is_dynamic {
                                has_dynamic_pytestmark = true;
                            }
                        } else if n.id.as_str() == "pytest_plugins" {
                            let (ps, dyn_p) = extract_pytest_plugins_expr(value);
                            pytest_plugins.extend(ps);
                            if dyn_p {
                                has_dynamic_pytest_plugins = true;
                            }
                        }
                    }
                }
            }
            Stmt::AugAssign(aug) => {
                if let Expr::Name(n) = aug.target.as_ref() {
                    if n.id.as_str() == "pytest_plugins" {
                        let (ps, dyn_p) = extract_pytest_plugins_expr(&aug.value);
                        pytest_plugins.extend(ps);
                        if dyn_p {
                            has_dynamic_pytest_plugins = true;
                        }
                    }
                }
            }
            Stmt::FunctionDef(f) => {
                let is_fx = is_fixture_decorator_list(&f.decorator_list);
                if let Some(fx) = extract_fixture_def(f, &line_index) {
                    fixtures.push(fx);
                }
                if !is_fx {
                    let hook_name = extract_hook_name(f, is_conftest);
                    if let Some(ref hname) = hook_name {
                        match hname.as_str() {
                            "pytest_generate_tests" => has_generate_tests_hook = true,
                            "pytest_addoption" => has_addoption_hook = true,
                            "pytest_configure" | "pytest_unconfigure" => has_configure_hook = true,
                            "pytest_collection_modifyitems" => {
                                has_collection_modifyitems_hook = true
                            }
                            "pytest_sessionstart" | "pytest_sessionfinish" => {
                                has_session_hooks = true
                            }
                            "pytest_runtest_makereport" => has_makereport_hook = true,
                            "pytest_assertrepr_compare" => has_assertrepr_hook = true,
                            "pytest_ignore_collect" => has_ignore_collect_hook = true,
                            "pytest_runtest_logreport" => has_logreport_hook = true,
                            "pytest_terminal_summary" => has_terminal_summary_hook = true,
                            "pytest_report_header" => has_report_header_hook = true,
                            "pytest_deselected"
                            | "pytest_runtest_setup"
                            | "pytest_runtest_call"
                            | "pytest_runtest_teardown"
                            | "pytest_runtest_logstart"
                            | "pytest_runtest_logfinish"
                            | "pytest_recording_configure"
                            | "pytest_configure_node" => {}
                            _ => {
                                if !unsupported_hooks.contains(hname) {
                                    unsupported_hooks.push(hname.clone());
                                }
                            }
                        }
                    }
                    if has_hookspec_decorator(&f.decorator_list) {
                        let spec_label = format!("@hookspec {}", f.name.as_str());
                        if !unsupported_hooks.contains(&spec_label) {
                            unsupported_hooks.push(spec_label);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    dedup_preserve_order(&mut pytest_plugins);
    dedup_preserve_order(&mut module_usefixtures);

    // Transitive same-file unittest.TestCase detection (e.g. `class Sub(Base)` where `Base(APITestCase)`).
    let unittest_classes = collect_unittest_classes(&module.body);

    // Second pass: collect test functions and test classes.
    for stmt in &module.body {
        match stmt {
            Stmt::FunctionDef(f) => {
                if is_fixture_decorator_list(&f.decorator_list) {
                    continue;
                }
                let fname = f.name.as_str();
                if func_globs.is_match(fname) {
                    let dec_info = inspect_decorators(&f.decorator_list);
                    let mut markers = module_marks.clone();
                    markers.extend(dec_info.markers);
                    dedup_preserve_order(&mut markers);

                    let mut usefixtures = module_usefixtures.clone();
                    usefixtures.extend(dec_info.usefixtures);
                    dedup_preserve_order(&mut usefixtures);

                    let mut xdist_groups = module_xdist_groups.clone();
                    xdist_groups.extend(dec_info.xdist_groups);
                    dedup_preserve_order(&mut xdist_groups);
                    let has_dynamic_xdist_group = has_dynamic_module_xdist_group
                        || has_dynamic_pytestmark
                        || dec_info.has_dynamic_xdist_group
                        || dec_info.has_dynamic_marks;

                    let static_param_ids =
                        if dec_info.has_parametrize && !dec_info.has_dynamic_parametrize {
                            Some(combine_param_id_layers(&dec_info.param_id_layers))
                        } else {
                            None
                        };

                    tests.push(DiscoveredTest {
                        file_rel: file_rel.to_string(),
                        class_name: None,
                        func_name: fname.to_string(),
                        base_nodeid: format!("{file_rel}::{fname}"),
                        line: line_index.line_number(f.range().start().to_usize()),
                        is_async: f.is_async,
                        is_unittest: false,
                        argnames: extract_func_param_names(&f.parameters, false),
                        usefixtures,
                        markers,
                        xdist_groups,
                        has_dynamic_xdist_group,
                        has_parametrize: dec_info.has_parametrize,
                        has_dynamic_parametrize: dec_info.has_dynamic_parametrize,
                        has_dynamic_marks: dec_info.has_dynamic_marks,
                        static_param_ids,
                    });
                }
            }
            Stmt::ClassDef(cls) => {
                let cname = cls.name.as_str();
                let is_unittest_cls = unittest_classes.contains(cname);
                let name_matches = class_globs.is_match(cname);

                if class_has_test_false(cls) {
                    continue;
                }
                let has_local_test_method = cls.body.iter().any(|member| {
                    matches!(
                        member,
                        Stmt::FunctionDef(m)
                            if !is_fixture_decorator_list(&m.decorator_list)
                                && func_globs.is_match(m.name.as_str())
                    )
                });
                if !is_conftest
                    && !has_dynamic_tests
                    && (is_unittest_cls || name_matches || has_local_test_method)
                    && (is_unittest_cls || !class_defines_init(cls))
                    && class_has_non_framework_base(cls)
                {
                    has_dynamic_tests = true;
                }

                if !name_matches && !is_unittest_cls {
                    continue;
                }
                if !is_unittest_cls && class_defines_init(cls) {
                    // pytest skips plain Test* classes with __init__
                    continue;
                }

                let cls_dec = inspect_decorators(&cls.decorator_list);

                for member in &cls.body {
                    if let Stmt::FunctionDef(m) = member {
                        if is_fixture_decorator_list(&m.decorator_list) {
                            continue;
                        }
                        let mname = m.name.as_str();
                        if !func_globs.is_match(mname) {
                            continue;
                        }
                        let m_dec = inspect_decorators(&m.decorator_list);
                        let mut markers = module_marks.clone();
                        markers.extend(cls_dec.markers.iter().cloned());
                        markers.extend(m_dec.markers);
                        dedup_preserve_order(&mut markers);

                        let mut usefixtures = module_usefixtures.clone();
                        usefixtures.extend(cls_dec.usefixtures.iter().cloned());
                        usefixtures.extend(m_dec.usefixtures);
                        dedup_preserve_order(&mut usefixtures);

                        let mut xdist_groups = module_xdist_groups.clone();
                        xdist_groups.extend(cls_dec.xdist_groups.iter().cloned());
                        xdist_groups.extend(m_dec.xdist_groups);
                        dedup_preserve_order(&mut xdist_groups);
                        let has_dynamic_xdist_group = has_dynamic_module_xdist_group
                            || has_dynamic_pytestmark
                            || cls_dec.has_dynamic_xdist_group
                            || m_dec.has_dynamic_xdist_group
                            || cls_dec.has_dynamic_marks
                            || m_dec.has_dynamic_marks;

                        let has_parametrize = cls_dec.has_parametrize || m_dec.has_parametrize;
                        let has_dynamic_parametrize =
                            cls_dec.has_dynamic_parametrize || m_dec.has_dynamic_parametrize;
                        let has_dynamic_marks =
                            cls_dec.has_dynamic_marks || m_dec.has_dynamic_marks;

                        let mut layers = cls_dec.param_id_layers.clone();
                        layers.extend(m_dec.param_id_layers);
                        let static_param_ids = if has_parametrize && !has_dynamic_parametrize {
                            Some(combine_param_id_layers(&layers))
                        } else {
                            None
                        };

                        tests.push(DiscoveredTest {
                            file_rel: file_rel.to_string(),
                            class_name: Some(cname.to_string()),
                            func_name: mname.to_string(),
                            base_nodeid: format!("{file_rel}::{cname}::{mname}"),
                            line: line_index.line_number(m.range().start().to_usize()),
                            is_async: m.is_async,
                            is_unittest: is_unittest_cls,
                            argnames: extract_func_param_names(&m.parameters, true),
                            usefixtures,
                            markers,
                            xdist_groups,
                            has_dynamic_xdist_group,
                            has_parametrize,
                            has_dynamic_parametrize,
                            has_dynamic_marks,
                            static_param_ids,
                        });
                    }
                }
            }
            _ => {}
        }
    }

    FileDiscovery {
        file_rel: file_rel.to_string(),
        content_hash: content_hash.to_string(),
        tests,
        fixtures,
        imports,
        has_dynamic_pytestmark,
        has_generate_tests_hook,
        has_addoption_hook,
        has_configure_hook,
        has_collection_modifyitems_hook,
        has_session_hooks,
        has_makereport_hook,
        has_assertrepr_hook,
        has_ignore_collect_hook,
        has_logreport_hook,
        has_terminal_summary_hook,
        has_report_header_hook,
        pytest_plugins,
        has_dynamic_pytest_plugins,
        unsupported_hooks,
        module_usefixtures,
        has_module_level_skip,
        has_dynamic_tests,
        parse_error: None,
    }
}

pub(super) fn extract_func_param_names(
    params: &ruff_python_ast::Parameters,
    is_method: bool,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut first = true;
    for p in params
        .posonlyargs
        .iter()
        .chain(params.args.iter())
        .chain(params.kwonlyargs.iter())
    {
        let name = p.parameter.name.as_str();
        if is_method && first && (name == "self" || name == "cls") {
            first = false;
            continue;
        }
        first = false;
        out.push(name.to_string());
    }
    out
}

fn collect_unittest_classes(body: &[Stmt]) -> BTreeSet<&str> {
    let mut classes: Vec<(&str, Vec<&str>)> = Vec::new();
    let mut unittest_set: BTreeSet<&str> = BTreeSet::new();
    for stmt in body {
        if let Stmt::ClassDef(cls) = stmt {
            let cname = cls.name.as_str();
            if inherits_from_testcase(cls) {
                unittest_set.insert(cname);
            }
            let bases: Vec<&str> = cls
                .arguments
                .as_ref()
                .map(|args| args.args.iter().filter_map(expr_base_tail_name).collect())
                .unwrap_or_default();
            classes.push((cname, bases));
        }
    }
    loop {
        let mut changed = false;
        for (cname, bases) in &classes {
            if !unittest_set.contains(cname) && bases.iter().any(|b| unittest_set.contains(b)) {
                unittest_set.insert(cname);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    unittest_set
}

fn expr_base_tail_name(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::Name(n) => Some(n.id.as_str()),
        Expr::Attribute(a) => Some(a.attr.as_str()),
        _ => None,
    }
}

/// Framework base classes known not to define `test_*` methods of their own.
const KNOWN_FRAMEWORK_TEST_BASES: &[&str] = &[
    "object",
    "TestCase",
    "IsolatedAsyncioTestCase",
    "SimpleTestCase",
    "TransactionTestCase",
    "LiveServerTestCase",
    "StaticLiveServerTestCase",
    "APITestCase",
    "APISimpleTestCase",
    "APITransactionTestCase",
    "APILiveServerTestCase",
];

fn class_has_non_framework_base(cls: &ruff_python_ast::StmtClassDef) -> bool {
    let Some(ref args) = cls.arguments else {
        return false;
    };
    args.args
        .iter()
        .any(|base| match expr_base_tail_name(base) {
            Some(name) => !KNOWN_FRAMEWORK_TEST_BASES.contains(&name),
            None => true,
        })
}

fn stmt_has_dynamic_tests(
    stmt: &Stmt,
    class_globs: &GlobSet,
    func_globs: &GlobSet,
    nested: bool,
) -> bool {
    match stmt {
        Stmt::FunctionDef(f) => {
            nested
                && !is_fixture_decorator_list(&f.decorator_list)
                && func_globs.is_match(f.name.as_str())
        }
        Stmt::ClassDef(c) => {
            if nested
                && !class_has_test_false(c)
                && (class_globs.is_match(c.name.as_str()) || inherits_from_testcase(c))
            {
                return true;
            }
            c.body.iter().any(|member| match member {
                Stmt::FunctionDef(_) => false,
                other => stmt_has_dynamic_tests(other, class_globs, func_globs, true),
            })
        }
        // pytest also collects test classes/functions a module imports by name
        // (`from tests.x import TestFoo` runs TestFoo's tests again here).
        Stmt::ImportFrom(imp) if !nested => imp.names.iter().any(|alias| {
            let name = alias.asname.as_ref().unwrap_or(&alias.name).as_str();
            name != "*" && (class_globs.is_match(name) || func_globs.is_match(name))
        }),
        Stmt::Expr(e) => expr_has_dynamic_mutation(&e.value),
        Stmt::Assign(a) => {
            a.targets.iter().any(|t| match t {
                Expr::Subscript(sub) => expr_is_namespace_dict_call(&sub.value),
                Expr::Attribute(attr) => func_globs.is_match(attr.attr.as_str()),
                _ => false,
            }) || expr_has_dynamic_mutation(&a.value)
        }
        Stmt::AnnAssign(a) => a.value.as_deref().is_some_and(expr_has_dynamic_mutation),
        Stmt::If(s) => {
            expr_has_dynamic_mutation(&s.test)
                || s.body
                    .iter()
                    .any(|st| stmt_has_dynamic_tests(st, class_globs, func_globs, true))
                || s.elif_else_clauses.iter().any(|c| {
                    c.test.as_ref().is_some_and(expr_has_dynamic_mutation)
                        || c.body
                            .iter()
                            .any(|st| stmt_has_dynamic_tests(st, class_globs, func_globs, true))
                })
        }
        Stmt::For(s) => {
            s.body
                .iter()
                .any(|st| stmt_has_dynamic_tests(st, class_globs, func_globs, true))
                || s.orelse
                    .iter()
                    .any(|st| stmt_has_dynamic_tests(st, class_globs, func_globs, true))
        }
        Stmt::While(s) => {
            s.body
                .iter()
                .any(|st| stmt_has_dynamic_tests(st, class_globs, func_globs, true))
                || s.orelse
                    .iter()
                    .any(|st| stmt_has_dynamic_tests(st, class_globs, func_globs, true))
        }
        Stmt::With(s) => s
            .body
            .iter()
            .any(|st| stmt_has_dynamic_tests(st, class_globs, func_globs, true)),
        Stmt::Try(s) => {
            s.body
                .iter()
                .any(|st| stmt_has_dynamic_tests(st, class_globs, func_globs, true))
                || s.handlers.iter().any(|h| match h {
                    ruff_python_ast::ExceptHandler::ExceptHandler(eh) => eh
                        .body
                        .iter()
                        .any(|st| stmt_has_dynamic_tests(st, class_globs, func_globs, true)),
                })
                || s.orelse
                    .iter()
                    .any(|st| stmt_has_dynamic_tests(st, class_globs, func_globs, true))
                || s.finalbody
                    .iter()
                    .any(|st| stmt_has_dynamic_tests(st, class_globs, func_globs, true))
        }
        Stmt::Match(s) => s.cases.iter().any(|c| {
            c.body
                .iter()
                .any(|st| stmt_has_dynamic_tests(st, class_globs, func_globs, true))
        }),
        _ => false,
    }
}

fn expr_is_namespace_dict_call(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Call(c)
            if matches!(c.func.as_ref(), Expr::Name(n) if matches!(n.id.as_str(), "globals" | "locals" | "vars"))
    )
}

fn expr_has_dynamic_mutation(expr: &Expr) -> bool {
    match expr {
        Expr::Call(call) => {
            let is_mut_call = match call.func.as_ref() {
                Expr::Name(n) => matches!(n.id.as_str(), "setattr" | "exec"),
                Expr::Attribute(attr) => {
                    attr.attr.as_str() == "update" && expr_is_namespace_dict_call(&attr.value)
                }
                _ => false,
            };
            is_mut_call
                || expr_has_dynamic_mutation(&call.func)
                || call.arguments.args.iter().any(expr_has_dynamic_mutation)
                || call
                    .arguments
                    .keywords
                    .iter()
                    .any(|kw| expr_has_dynamic_mutation(&kw.value))
        }
        Expr::ListComp(c) => expr_has_dynamic_mutation(&c.elt),
        Expr::SetComp(c) => expr_has_dynamic_mutation(&c.elt),
        Expr::Generator(c) => expr_has_dynamic_mutation(&c.elt),
        Expr::DictComp(c) => {
            expr_has_dynamic_mutation(&c.key) || expr_has_dynamic_mutation(&c.value)
        }
        Expr::If(i) => {
            expr_has_dynamic_mutation(&i.test)
                || expr_has_dynamic_mutation(&i.body)
                || expr_has_dynamic_mutation(&i.orelse)
        }
        Expr::BoolOp(b) => b.values.iter().any(expr_has_dynamic_mutation),
        _ => false,
    }
}

fn inherits_from_testcase(cls: &ruff_python_ast::StmtClassDef) -> bool {
    let Some(ref args) = cls.arguments else {
        return false;
    };
    for base in &args.args {
        match base {
            Expr::Name(n) if n.id.as_str().ends_with("TestCase") => return true,
            Expr::Attribute(a) if a.attr.as_str().ends_with("TestCase") => return true,
            _ => {}
        }
    }
    false
}

fn class_defines_init(cls: &ruff_python_ast::StmtClassDef) -> bool {
    cls.body
        .iter()
        .any(|s| matches!(s, Stmt::FunctionDef(f) if f.name.as_str() == "__init__"))
}

fn class_has_test_false(cls: &ruff_python_ast::StmtClassDef) -> bool {
    for stmt in &cls.body {
        if let Stmt::Assign(a) = stmt {
            let is_test_attr = a
                .targets
                .iter()
                .any(|t| matches!(t, Expr::Name(n) if n.id.as_str() == "__test__"));
            if is_test_attr && matches!(a.value.as_ref(), Expr::BooleanLiteral(b) if !b.value) {
                return true;
            }
        }
    }
    false
}

fn dedup_preserve_order(items: &mut Vec<String>) {
    let mut seen = BTreeSet::new();
    items.retain(|x| seen.insert(x.clone()));
}

pub(super) struct LineIndex {
    line_starts: Vec<usize>,
}

impl LineIndex {
    fn new(source: &str) -> Self {
        let mut line_starts = vec![0];
        for (i, b) in source.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(i + 1);
            }
        }
        Self { line_starts }
    }

    pub(super) fn line_number(&self, offset: usize) -> usize {
        match self.line_starts.binary_search(&offset) {
            Ok(idx) => idx + 1,
            Err(idx) => idx,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::KytoConfig;

    #[test]
    fn parses_functions_classes_markers_and_parametrize() {
        let cfg = KytoConfig::default();
        let cg = cfg.build_class_globset().unwrap();
        let fg = cfg.build_function_globset().unwrap();

        let src = r#"
import pytest
import unittest

pytestmark = pytest.mark.unit

@pytest.fixture(scope="module")
def db():
    return "conn"

@pytest.mark.slow
def test_basic():
    assert 1 == 1

@pytest.mark.parametrize("a,b", [(1, 2), pytest.param(3, 4, id="three_four")])
def test_add(a, b):
    assert a + b > 0

class TestMath:
    def test_mul(self):
        assert 2 * 3 == 6

class TestWithInit:
    def __init__(self):
        pass
    def test_skipped(self):
        pass

class MyUnit(unittest.TestCase):
    def test_legacy(self):
        self.assertEqual(1, 1)
"#;

        let disc = parse_file_discovery("tests/test_sample.py", "abc", src, &cg, &fg);
        assert!(disc.parse_error.is_none());
        assert_eq!(disc.fixtures.len(), 1);
        assert_eq!(disc.fixtures[0].name, "db");
        assert_eq!(disc.fixtures[0].scope, "module");

        assert_eq!(disc.tests.len(), 4);
        assert_eq!(
            disc.tests[0].base_nodeid,
            "tests/test_sample.py::test_basic"
        );
        assert!(disc.tests[0].markers.contains(&"unit".to_string()));
        assert!(disc.tests[0].markers.contains(&"slow".to_string()));

        assert_eq!(disc.tests[1].base_nodeid, "tests/test_sample.py::test_add");
        assert!(!disc.tests[1].has_dynamic_parametrize);
        assert_eq!(
            disc.tests[1].static_nodeids(),
            vec![
                "tests/test_sample.py::test_add[1-2]",
                "tests/test_sample.py::test_add[three_four]",
            ]
        );

        assert_eq!(
            disc.tests[2].base_nodeid,
            "tests/test_sample.py::TestMath::test_mul"
        );
        assert_eq!(
            disc.tests[3].base_nodeid,
            "tests/test_sample.py::MyUnit::test_legacy"
        );
        assert!(disc.tests[3].is_unittest);
    }

    #[test]
    fn detects_pytest_plugins_unsupported_hooks_and_usefixtures() {
        let cfg = KytoConfig::default();
        let cg = cfg.build_class_globset().unwrap();
        let fg = cfg.build_function_globset().unwrap();

        let conftest_src = r#"
import pytest

pytest_plugins = ["my_pkg.plugin", "pytester"]

@pytest.fixture
def pytest_not_a_hook(anyio_backend):
    return anyio_backend

def pytest_configure(config):
    pass

def pytest_report_teststatus(report, config):
    pass

def pytest_terminal_summary(terminalreporter):
    pass

@pytest.hookimpl(specname="pytest_pycollect_makeitem")
def custom_makeitem(collector, name, obj):
    pass

@pytest.hookimpl(specname="pytest_ignore_collect")
def custom_ignore(collection_path):
    pass

@pytest.hookspec
def pytest_custom_hook(arg):
    pass
"#;
        let cf_disc = parse_file_discovery("tests/conftest.py", "h1", conftest_src, &cg, &fg);
        assert_eq!(cf_disc.pytest_plugins, vec!["my_pkg.plugin", "pytester"]);
        assert!(!cf_disc.has_dynamic_pytest_plugins);
        assert!(cf_disc.has_configure_hook);
        assert!(
            cf_disc
                .unsupported_hooks
                .contains(&"pytest_report_teststatus".to_string())
        );
        assert!(
            cf_disc
                .unsupported_hooks
                .contains(&"pytest_pycollect_makeitem".to_string())
        );
        assert!(
            !cf_disc
                .unsupported_hooks
                .contains(&"pytest_terminal_summary".to_string())
        );
        assert!(
            !cf_disc
                .unsupported_hooks
                .contains(&"pytest_ignore_collect".to_string())
        );
        assert!(cf_disc.has_ignore_collect_hook);
        assert!(
            cf_disc
                .unsupported_hooks
                .iter()
                .any(|h| h.contains("pytest_custom_hook"))
        );
        assert!(
            !cf_disc
                .unsupported_hooks
                .contains(&"pytest_not_a_hook".to_string())
        );
        assert_eq!(cf_disc.fixtures.len(), 1);
        assert_eq!(cf_disc.fixtures[0].argnames, vec!["anyio_backend"]);

        let test_src = r#"
import pytest

pytestmark = pytest.mark.usefixtures("httpserver")

@pytest.mark.usefixtures("faker")
def test_uses_fixtures():
    assert True
"#;
        let t_disc = parse_file_discovery("tests/test_x.py", "h2", test_src, &cg, &fg);
        assert!(t_disc.pytest_plugins.is_empty());
        assert!(t_disc.unsupported_hooks.is_empty());
        assert_eq!(t_disc.module_usefixtures, vec!["httpserver"]);
        assert_eq!(t_disc.tests[0].usefixtures, vec!["httpserver", "faker"]);

        // Empty pytest_plugins = [] should not trigger
        let empty_cf = parse_file_discovery("conftest.py", "h3", "pytest_plugins = []\n", &cg, &fg);
        assert!(empty_cf.pytest_plugins.is_empty());
        assert!(!empty_cf.has_dynamic_pytest_plugins);
    }

    #[test]
    fn extracts_static_and_dynamic_xdist_group_marks() {
        let cfg = KytoConfig::default();
        let cg = cfg.build_class_globset().unwrap();
        let fg = cfg.build_function_globset().unwrap();

        let src = r#"
import pytest

pytestmark = pytest.mark.xdist_group("mod_g")

@pytest.mark.xdist_group("alpha")
def test_pos():
    pass

@pytest.mark.xdist_group(name="beta")
def test_kw():
    pass

@pytest.mark.xdist_group
def test_bare():
    pass

@pytest.mark.xdist_group()
def test_empty_call():
    pass

DYN = "runtime_g"

@pytest.mark.xdist_group(DYN)
def test_dyn_arg():
    pass

@pytest.mark.xdist_group("cls_g")
class TestGrouped:
    @pytest.mark.xdist_group("a_first")
    def test_combined(self):
        pass
"#;
        let disc = parse_file_discovery("tests/test_grp.py", "h4", src, &cg, &fg);
        assert_eq!(disc.tests.len(), 6);
        assert_eq!(
            disc.tests[0].static_xdist_group().as_deref(),
            Some("alpha_mod_g")
        );
        assert!(!disc.tests[0].has_dynamic_xdist_group);
        assert_eq!(
            disc.tests[1].static_xdist_group().as_deref(),
            Some("beta_mod_g")
        );
        assert_eq!(
            disc.tests[2].static_xdist_group().as_deref(),
            Some("default_mod_g")
        );
        assert_eq!(
            disc.tests[3].static_xdist_group().as_deref(),
            Some("default_mod_g")
        );
        assert!(disc.tests[4].has_dynamic_xdist_group);
        assert_eq!(
            disc.tests[5].static_xdist_group().as_deref(),
            Some("a_first_cls_g_mod_g")
        );
        assert_eq!(
            disc.tests[5].loadscope_key(),
            "tests/test_grp.py::TestGrouped"
        );
        assert_eq!(disc.tests[0].loadscope_key(), "tests/test_grp.py");
    }

    #[test]
    fn detects_dynamic_tests_from_setattr_mixins_and_transitive_testcase() {
        let cfg = KytoConfig::default();
        let cg = cfg.build_class_globset().unwrap();
        let fg = cfg.build_function_globset().unwrap();

        // Plain framework TestCase + setattr inside test body must remain static.
        let static_src = r#"
import unittest

class PlainTests(unittest.TestCase):
    def test_one(self):
        setattr(self, "x", 1)

class Helper(CustomNonTestBase):
    def helper(self):
        pass
"#;
        let static_disc = parse_file_discovery("tests/test_static.py", "h1", static_src, &cg, &fg);
        assert!(!static_disc.has_dynamic_tests);
        assert_eq!(static_disc.tests.len(), 1);

        // Module-level setattr loop attaching tests to a class triggers dynamic collection.
        let setattr_src = r#"
class TestTable(APITestCase):
    pass

for name in ("a", "b"):
    setattr(TestTable, f"test_{name}", lambda self: None)
"#;
        let setattr_disc =
            parse_file_discovery("tests/test_setattr.py", "h2", setattr_src, &cg, &fg);
        assert!(setattr_disc.has_dynamic_tests);

        // Test class inheriting from an imported mixin with no local test_* defs triggers dynamic collection.
        let mixin_src = r#"
from tests.mixins import SharedCases

class TestBooking(SharedCases, APITestCase):
    def setUp(self):
        pass
"#;
        let mixin_disc = parse_file_discovery("tests/test_mixin.py", "h3", mixin_src, &cg, &fg);
        assert!(mixin_disc.has_dynamic_tests);

        // Transitive same-file unittest subclass not matching `Test*` is recognized and triggers dynamic collection.
        let transitive_src = r#"
class BaseWebhookTests(APITestCase):
    def test_base(self):
        pass

class QuoteWebhookTests(BaseWebhookTests):
    def test_child(self):
        pass
"#;
        let transitive_disc =
            parse_file_discovery("tests/test_transitive.py", "h4", transitive_src, &cg, &fg);
        assert!(transitive_disc.has_dynamic_tests);
        assert_eq!(transitive_disc.tests.len(), 2);
        assert!(transitive_disc.tests.iter().all(|t| t.is_unittest));
    }
}
