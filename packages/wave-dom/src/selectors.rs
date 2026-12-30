//! Document selector feature flags and the selector query wrappers.
use crate::Document;
use crate::stylo_bridge;
use crate::{NodeId, SelectorList};

impl Document {
    pub(super) fn recompute_selector_features(&mut self) {
        let mut has_has = self
            .author_stylesheets
            .iter()
            .any(|entry| entry.has_has_selector);
        let has_sibling = self
            .author_stylesheets
            .iter()
            .any(|entry| entry.has_sibling_selector);
        if let Some(rare) = self.rare_doc.as_mut() {
            rare.shadow_sibling_roots.clear();
            for &(shadow, _, sheet_has, sheet_sibling) in &rare.shadow_sheet_features {
                has_has |= sheet_has;
                if sheet_sibling {
                    rare.shadow_sibling_roots.insert(shadow);
                }
            }
            rare.has_has_selector = has_has;
            rare.has_sibling_selector = has_sibling;
        } else if has_has || has_sibling {
            let rare = self.rare_doc_mut();
            rare.has_has_selector = has_has;
            rare.has_sibling_selector = has_sibling;
        }
    }

    /// Whether a sheet of a tree has a `+` or a `~`. Those of a shadow tree match only in it.
    pub(super) fn tree_has_sibling_selector(&self, tree: Option<NodeId>) -> bool {
        let Some(root) = tree else {
            return self.has_sibling_selector();
        };
        let rare = self.rare_doc.as_deref();
        rare.is_some_and(|rare| rare.shadow_sibling_roots.contains(&root))
    }

    #[inline]
    pub(super) fn has_has_selector(&self) -> bool {
        self.rare_doc
            .as_ref()
            .is_some_and(|rare| rare.has_has_selector)
    }

    #[inline]
    pub(super) fn has_sibling_selector(&self) -> bool {
        self.rare_doc
            .as_ref()
            .is_some_and(|rare| rare.has_sibling_selector)
    }
    /// Parse a selector list for DOM queries.
    pub fn try_parse_selector_list(&self, selector: &str) -> Result<SelectorList, String> {
        stylo_bridge::try_parse_selector_list(self, selector)
    }

    /// Parse a selector list against an explicit namespace map.
    pub fn try_parse_selector_list_with_namespaces(
        &self,
        selector: &str,
        default_ns: Option<&str>,
        prefixes: &[(String, String)],
    ) -> Result<SelectorList, String> {
        stylo_bridge::try_parse_selector_list_with_namespaces(self, selector, default_ns, prefixes)
    }

    /// Query the first descendant of `scope` matching a parsed selector list.
    pub fn query_selector_in_raw(
        &self,
        scope: NodeId,
        selector_list: &SelectorList,
    ) -> Option<NodeId> {
        stylo_bridge::query_selector_in_raw(self, scope, selector_list)
    }

    /// Query every descendant of `scope` matching a parsed selector list.
    pub fn query_selector_all_in_raw(
        &self,
        scope: NodeId,
        selector_list: &SelectorList,
    ) -> Vec<NodeId> {
        stylo_bridge::query_selector_all_in_raw(self, scope, selector_list)
    }

    /// Whether `node` matches a parsed selector list.
    pub fn matches_selector_raw(&self, node: NodeId, selector_list: &SelectorList) -> bool {
        stylo_bridge::matches_selector_raw(self, node, selector_list)
    }

    /// Find the closest matching element at or above `node`.
    pub fn closest_raw(&self, node: NodeId, selector_list: &SelectorList) -> Option<NodeId> {
        stylo_bridge::closest_raw(self, node, selector_list)
    }

    /// Find the first element matching a CSS selector list under `scope`.
    pub fn query_selector(&self, scope: NodeId, selector: &str) -> Result<Option<NodeId>, String> {
        stylo_bridge::query_selector(self, scope, selector)
    }

    /// Find all elements matching a CSS selector list under `scope`.
    pub fn query_selector_all(&self, scope: NodeId, selector: &str) -> Result<Vec<NodeId>, String> {
        stylo_bridge::query_selector_all(self, scope, selector)
    }
}
