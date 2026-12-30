//! Document and base URL tracking, `<base href>` search and :target sync.
use crate::Document;
use crate::fragment_index::MAX_SCANNED_CARRIERS;
use crate::{Damage, ElementState, FragmentKey, NodeId, NodeKind, Url, UrlExtraData, fragment_names};
use markup5ever::local_name;

impl Document {
    /// Return the document base URL.
    #[inline]
    pub fn base_url(&self) -> &Url {
        self.base_url.as_ref()
    }

    /// Return the document's original URL (before any `<base href>`).
    #[inline]
    pub fn document_url(&self) -> &Url {
        self.document_url
            .as_deref()
            .unwrap_or(self.base_url.as_ref())
    }

    /// Update the document base URL and Stylo URL extra data.
    pub fn set_base_url(&mut self, url: Url) {
        self.settle_style_elements();
        if self.document_url.is_none() {
            self.document_url = Some(Box::new(self.base_url.as_ref().clone()));
        }
        self.url_extra_data = UrlExtraData::from(url.clone());
        self.clear_selector_cache();
        *self.base_url = url;
        self.full_restyle_needed = true;
        self.damage
            .insert(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        self.sync_url_target();
    }

    /// Navigate to `url` in this document, as a fragment navigation or a history traversal does:
    /// the document URL and the base URL follow it, and so does the element `:target` matches.
    pub fn set_url(&mut self, url: Url) {
        self.rare_doc_mut().url_fragment_names = fragment_names(&url);
        self.set_history_url(url);
        self.sync_url_target();
    }

    /// Take the URL of a pushed or replaced history entry, which is not a navigation: `:target`
    /// stays. Nothing restyles, because a style keeps the URLs it resolved when it was parsed.
    pub fn set_history_url(&mut self, url: Url) {
        self.document_url = Some(Box::new(url));
        self.update_base_url();
    }

    /// Point `:target` at the element named by the document URL fragment.
    pub fn sync_url_target(&mut self) {
        let new_target = self.fragment_target_node();
        let rare = self.rare_doc_mut();
        rare.url_target_dirty = false;
        let old_target = std::mem::replace(&mut rare.url_target_node_id, new_target);
        if old_target == new_target {
            let unchanged = match new_target {
                Some(id) => self
                    .element(id)
                    .is_some_and(|el| el.state().contains(ElementState::URLTARGET)),
                None => true,
            };
            if unchanged {
                return;
            }
        }
        if let Some(old) = old_target {
            self.set_element_state(old, ElementState::URLTARGET, false);
        }
        if let Some(new) = new_target {
            self.set_element_state(new, ElementState::URLTARGET, true);
        }
    }

    /// The fragment as written wins over its percent-decoded form, and in each an id over a name.
    /// `top` comes last and needs no code: it is the start of the page, which is not an element.
    fn fragment_target_node(&self) -> Option<NodeId> {
        let rare = self.rare_doc.as_deref()?;
        rare.url_fragment_names.iter().find_map(|name| {
            self.get_element_by_id(name)
                .or_else(|| self.first_connected_fragment(FragmentKey::AnchorName, name))
        })
    }

    /// A moved subtree changes the target only when it holds an element the fragment names. The
    /// indexes list those, usually none, so the page and the subtree are never searched.
    pub(crate) fn sync_url_target_after_move(&mut self, root: NodeId) {
        if self.holds_fragment_match(root) {
            self.rare_doc_mut().url_target_dirty = true;
        }
        self.sync_url_target_if_dirty();
    }

    fn holds_fragment_match(&self, root: NodeId) -> bool {
        let Some(rare) = self.rare_doc.as_deref() else {
            return false;
        };
        if self.element(root).is_none() {
            return false;
        }
        rare.url_fragment_names.iter().any(|name| {
            [FragmentKey::Id, FragmentKey::AnchorName]
                .into_iter()
                .any(|key| {
                    if rare.fragment_index(key).carriers_bound(name) > MAX_SCANNED_CARRIERS {
                        return true;
                    }
                    let mut found = false;
                    self.for_each_fragment_node(key, name, |node| {
                        found |= self.is_ancestor_or_self(root, node);
                    });
                    found
                })
        })
    }

    /// Recompute the document base URL from the first connected non-inert `<base href>`.
    pub fn refresh_base_url(&mut self) {
        if self.update_base_url() {
            self.full_restyle_needed = true;
            self.damage
                .insert(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        }
    }

    fn update_base_url(&mut self) -> bool {
        let original = self
            .document_url
            .as_deref()
            .cloned()
            .unwrap_or_else(|| self.base_url.as_ref().clone());
        let found = self.find_first_base_href_entry();
        let resolved = found
            .as_ref()
            .and_then(|(_, href)| original.join(href).ok())
            .filter(|url| !matches!(url.scheme(), "data" | "javascript"));
        let first_id = found.as_ref().map(|(id, _)| *id);
        let old_first = self.rare_doc.as_ref().and_then(|rare| rare.first_base_href);
        if let Some(rare) = self.rare_doc.as_mut() {
            rare.first_base_href = first_id;
        } else if first_id.is_some() {
            self.rare_doc_mut().first_base_href = first_id;
        }
        let target = resolved.unwrap_or_else(|| original.clone());
        if target == *self.base_url {
            if old_first != first_id {
                self.bump_base_epoch();
            }
            return false;
        }
        if self.document_url.is_none() {
            self.document_url = Some(Box::new(original));
        }
        self.settle_style_elements();
        self.url_extra_data = UrlExtraData::from(target.clone());
        self.clear_selector_cache();
        *self.base_url = target;
        self.bump_base_epoch();
        true
    }

    /// Find the first `<base href>` under `root` that is not in an inert subtree.
    fn find_base_href_inert(&self, root: NodeId, start_inert: bool) -> Option<NodeId> {
        let mut stack = vec![(root, start_inert)];
        while let Some((id, inert)) = stack.pop() {
            let Some(links) = self.links(id) else {
                continue;
            };
            let child_inert = match links.kind {
                NodeKind::Element => {
                    let Some(el) = self.element(id) else {
                        continue;
                    };
                    if !inert
                        && el.ns().is_html()
                        && *self.tag_name(el) == local_name!("base")
                        && el.has_attr(&self.attr_pool, &local_name!("href"))
                    {
                        return Some(id);
                    }
                    if el.ns().is_html() && *self.tag_name(el) == local_name!("template") {
                        continue;
                    }
                    if el.ns().is_svg() {
                        let local: &str = self.tag_name(el);
                        !local.eq_ignore_ascii_case("foreignObject")
                    } else {
                        inert
                    }
                }
                NodeKind::Document => inert,
                NodeKind::ShadowRoot => true,
                _ => continue,
            };
            let mut child = self.last_child(id);
            while let Some(child_id) = child {
                stack.push((child_id, child_inert));
                child = self.prev_sibling(child_id);
            }
        }
        None
    }

    fn find_first_base_href_entry(&self) -> Option<(NodeId, String)> {
        if !self.has_base_elements() {
            return None;
        }
        let id = self.find_base_href_inert(self.root, false)?;
        let href = self.attr(id, &local_name!("href")).unwrap_or_default();
        Some((id, href.to_owned()))
    }

    fn has_base_elements(&self) -> bool {
        self.rare_doc
            .as_ref()
            .is_some_and(|rare| rare.base_elements > 0)
    }

    fn base_context_is_inert(&self, node: NodeId) -> bool {
        let mut current = Some(node);
        let mut escaped_svg = false;
        while let Some(id) = current {
            let Some(links) = self.links(id) else {
                return true;
            };
            if links.kind == NodeKind::ShadowRoot {
                return true;
            }
            if links.kind == NodeKind::Document {
                return id != self.root;
            }
            if let Some(el) = self.element(id).filter(|el| el.ns().is_svg()) {
                let local: &str = self.tag_name(el);
                let foreign = local.eq_ignore_ascii_case("foreignObject");
                if !foreign && !escaped_svg {
                    return true;
                }
                escaped_svg |= foreign;
            }
            current = links.parent;
        }
        true
    }

    fn has_base_href_self(&self, node: NodeId) -> bool {
        self.element(node).is_some_and(|el| {
            el.ns().is_html()
                && *self.tag_name(el) == local_name!("base")
                && el.has_attr(&self.attr_pool, &local_name!("href"))
        })
    }

    fn subtree_has_base_href(&self, root: NodeId) -> bool {
        if !self.has_base_elements() {
            return false;
        }
        if !self.has_base_href_self(root)
            && self.links(root).is_some_and(|l| l.first_child().is_none())
        {
            return false;
        }
        let start_inert = self.base_context_is_inert(root);
        self.find_base_href_inert(root, start_inert).is_some()
    }

    fn is_ancestor_or_self(&self, ancestor: NodeId, node: NodeId) -> bool {
        let mut current = Some(node);
        while let Some(id) = current {
            if id == ancestor {
                return true;
            }
            current = self.next_ancestor_for_dirty(id);
        }
        false
    }

    fn appended_after_tracked(&self, tracked: NodeId, child: NodeId) -> bool {
        let Some(parent) = self.links(child).and_then(|links| links.parent) else {
            return false;
        };
        if let Some(tracked_parent) = self.links(tracked).and_then(|links| links.parent) {
            if parent == tracked_parent {
                return true;
            }
        }
        if self.is_ancestor_or_self(tracked, parent) || self.is_ancestor_or_self(parent, tracked) {
            return true;
        }
        self.node_precedes(tracked, child)
    }

    pub(super) fn maybe_refresh_base_after_insert(&mut self, child: NodeId, appended_tail: bool) {
        let leaf = self.element(child).is_none() && self.last_child(child).is_none();
        if !self.has_base_elements() || leaf {
            return;
        }
        if !self.subtree_has_base_href(child) {
            return;
        }
        let tracked = self.rare_doc.as_ref().and_then(|rare| rare.first_base_href);
        let Some(tracked) = tracked else {
            self.refresh_base_url();
            return;
        };
        let tracked_ok = self.links(tracked).is_some()
            && self.attr(tracked, &local_name!("href")).is_some()
            && self.is_node_connected(tracked);
        if !tracked_ok {
            self.refresh_base_url();
            return;
        }
        if child == tracked || self.is_ancestor_or_self(child, tracked) {
            self.refresh_base_url();
            return;
        }
        if appended_tail && self.appended_after_tracked(tracked, child) {
            return;
        }
        if self.node_precedes(child, tracked) {
            self.refresh_base_url();
        }
    }

    pub(super) fn maybe_refresh_base_after_removal(&mut self, node: NodeId) {
        if !self.has_base_elements() {
            return;
        }
        let tracked = self.rare_doc.as_ref().and_then(|rare| rare.first_base_href);
        if let Some(tracked) = tracked {
            if self.is_ancestor_or_self(node, tracked) {
                self.refresh_base_url();
            }
        }
    }

    pub(super) fn maybe_refresh_base_after_href_change(&mut self, node: NodeId) {
        if !self.has_base_elements() {
            return;
        }
        let tracked = self.rare_doc.as_ref().and_then(|rare| rare.first_base_href);
        match tracked {
            None => {
                let connected = self.is_node_connected(node);
                if connected
                    && !self.base_context_is_inert(node)
                    && self.attr(node, &local_name!("href")).is_some()
                {
                    self.refresh_base_url();
                }
            }
            Some(tracked) if tracked == node => {
                self.refresh_base_url();
                // The shim resolves href with the platform's URL parser, which keeps a file: host
                // that ours drops, so baseURI can change while our own base URL stays equal.
                self.bump_base_epoch();
            }
            Some(tracked) => {
                let connected = self.is_node_connected(node);
                if connected
                    && !self.base_context_is_inert(node)
                    && self.attr(node, &local_name!("href")).is_some()
                    && self.node_precedes(node, tracked)
                {
                    self.refresh_base_url();
                }
            }
        }
    }

    pub(super) fn sync_url_target_if_dirty(&mut self) {
        if !self
            .rare_doc
            .as_deref()
            .is_some_and(|rare| rare.url_target_dirty)
        {
            return;
        }
        if self.rare_doc.as_deref().is_some_and(|rare| {
            rare.url_fragment_names.iter().any(|name| {
                let bound = |key| rare.fragment_index(key).carriers_bound(name);
                bound(FragmentKey::Id) > MAX_SCANNED_CARRIERS
                    || bound(FragmentKey::AnchorName) > MAX_SCANNED_CARRIERS
            })
        }) {
            return;
        }
        self.sync_url_target();
    }
}
