//! `-k` / node-selector matching on statically expanded node ids.

use crate::discover;
use crate::expr::FilterExpr;

/// Fine-grained `-k` and explicit node selector check on a statically expanded node id.
pub(super) fn static_nodeid_selected(
    m: &discover::SelectedModule,
    item: &discover::DiscoveredTest,
    nid: &str,
    k_expr: Option<&FilterExpr>,
) -> bool {
    if let Some(ke) = k_expr {
        let ml: Vec<String> = item.markers.iter().map(|x| x.to_ascii_lowercase()).collect();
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
