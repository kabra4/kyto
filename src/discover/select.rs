//! Matching explicit nodeid selectors (e.g. `TestCls::test_a`) against discovered items.

use super::model::DiscoveredTest;

pub(super) fn matches_node_selector(item: &DiscoveredTest, sel: &str) -> bool {
    // Strip any `[...]` parameter suffix from selector to compare base part first.
    let sel_base = sel.split('[').next().unwrap_or(sel);
    let item_suffix = item
        .base_nodeid
        .split_once("::")
        .map(|(_, r)| r)
        .unwrap_or(&item.func_name);

    if item_suffix == sel_base {
        return true;
    }
    // Selector could be just the class name `TestFoo` matching `TestFoo::test_bar`
    if let Some(ref cls) = item.class_name {
        if cls == sel_base {
            return true;
        }
    }
    false
}
