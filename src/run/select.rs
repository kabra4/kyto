//! `-k`, `--deselect` and node-selector matching on statically expanded node ids.

use crate::discover;
use crate::expr::FilterExpr;
use crate::protocol::ModuleKind;

/// Fine-grained `-k`, `--deselect` and explicit node selector check on a statically expanded
/// node id.
pub(super) fn static_nodeid_selected(
    m: &discover::SelectedModule,
    item: &discover::DiscoveredTest,
    nid: &str,
    k_expr: Option<&FilterExpr>,
    deselect: &[String],
) -> bool {
    if is_deselected(nid, deselect) {
        return false;
    }
    if let Some(ke) = k_expr {
        let ml: Vec<String> = item
            .markers
            .iter()
            .map(|x| x.to_ascii_lowercase())
            .collect();
        if !ke.eval_keywords(&nid.to_ascii_lowercase(), &ml) {
            return false;
        }
    }
    if m.node_selectors.is_empty() {
        return true;
    }
    let tail = nid.split_once("::").map(|(_, r)| r).unwrap_or(nid);
    m.node_selectors.iter().any(|sel| {
        tail == sel
            || tail.starts_with(&format!("{sel}["))
            || item.class_name.as_deref() == Some(sel.as_str())
    })
}

/// `--deselect`: pytest drops every item whose node id starts with one of the prefixes.
pub(super) fn is_deselected(nid: &str, prefixes: &[String]) -> bool {
    prefixes.iter().any(|p| nid.starts_with(p.as_str()))
}

/// Drop items whose base node id matches a `--deselect` prefix, since all their expansions
/// match too. Items matched only in part (one parameter) are left to the worker.
pub(super) fn apply_static_deselect(
    discovery: &mut discover::DiscoverySummary,
    prefixes: &[String],
) {
    if prefixes.is_empty() {
        return;
    }
    let mut emptied = Vec::new();
    for (idx, m) in discovery.modules.iter_mut().enumerate() {
        let before = m.items.len();
        m.items.retain(|it| {
            if !is_deselected(&it.base_nodeid, prefixes) {
                return true;
            }
            let n = it.static_nodeids().len();
            discovery.static_deselected_count += n;
            discovery.static_selected_count = discovery.static_selected_count.saturating_sub(n);
            false
        });
        // An empty item list tells the worker to collect the whole module, so drop it
        // (or downgrade to `DoctestModule` if the file also collects doctests).
        if before > 0 && m.items.is_empty() && m.parse_error.is_none() {
            if m.kind == ModuleKind::PythonTestAndDoctest {
                m.kind = ModuleKind::DoctestModule;
            } else {
                emptied.push(idx);
            }
        }
    }
    for idx in emptied.into_iter().rev() {
        discovery.modules.remove(idx);
    }
}
