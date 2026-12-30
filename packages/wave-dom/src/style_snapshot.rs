// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Element snapshots for precise style invalidation.

use std::sync::OnceLock;

use markup5ever::{local_name, ns, LocalName, Namespace};
use style::attr::{AttrIdentifier, AttrValue};
use style::dom::{OpaqueNode, TElement as _, TNode as _};
use style::invalidation::element::element_wrapper::{ElementSnapshot as _, Snapshots};
use style::invalidation::element::invalidator::SiblingTraversalMap;
use style::invalidation::element::relative_selector::RelativeSelectorInvalidator;
use style::selector_parser::SnapshotMap;
use style::servo::selector_parser::ServoElementSnapshot;
use style::values::AtomIdent;
use stylo_dom::ElementState;

use crate::stylo_bridge::with_doc;
use crate::{
    Document, NamespaceId, NodeId, NodeKind, EL_IS_LINK, NODE_HANDLED_SNAPSHOT, NODE_HAS_SNAPSHOT,
};

#[cfg(test)]
use std::cell::Cell;

#[cfg(test)]
thread_local! {
    static PRECISE_INVALIDATION_DISABLED: Cell<bool> = const { Cell::new(false) };
}

#[cfg(test)]
pub(crate) fn set_precise_invalidation_for_test(enabled: bool) {
    PRECISE_INVALIDATION_DISABLED.with(|flag| flag.set(!enabled));
}

#[cfg(test)]
fn precise_invalidation_enabled() -> bool {
    PRECISE_INVALIDATION_DISABLED.with(|flag| !flag.get())
}

impl Document {
    pub(crate) fn snapshot_fallback_reason(
        &self,
        node: NodeId,
        changed: Option<&LocalName>,
        ns: NamespaceId,
        old: Option<&str>,
        new: Option<&str>,
    ) -> Option<&'static str> {
        if self.element(node).is_none() {
            return Some("not an element");
        }
        if !self.is_in_document_fast(node) {
            return Some("not in document");
        }
        if !self.has_computed_style(node) {
            return Some("no computed style yet");
        }
        if self.has_far_shadow_rules() {
            return Some("a shadow tree reads other elements than those it matches");
        }
        if self.has_auto_dir_scope_above(node) {
            return Some("auto-dir scope above node");
        }
        let Some(local) = changed else {
            if self.may_have_nth_of_selector() && self.has_any_nth_of_state_dependency() {
                return Some("nth-of state dependency");
            }
            return None;
        };
        if local == &local_name!("lang") {
            return Some("lang or xml:lang changes inherited matching");
        }
        if local == &local_name!("dir") {
            return Some("dir changes inherited matching");
        }
        if local == &local_name!("contenteditable") {
            return Some("contenteditable changes descendant state");
        }
        if local == &local_name!("exportparts") {
            return Some("exportparts changes what is a part");
        }
        if local == &local_name!("disabled")
            && (self.is_html_tag(node, &local_name!("fieldset"))
                || self.is_html_tag(node, &local_name!("optgroup")))
        {
            return Some("disabled container changes descendant state");
        }
        if local == &local_name!("cellpadding") && self.is_html_tag(node, &local_name!("table")) {
            return Some("cells take their padding from the table");
        }
        if self.is_html_tag(node, &local_name!("select"))
            && (local == &local_name!("multiple")
                || local == &local_name!("disabled")
                || local == &local_name!("required"))
        {
            return Some("select state changes options");
        }
        if (self.is_html_tag(node, &local_name!("optgroup"))
            || self.is_html_tag(node, &local_name!("option")))
            && (local == &local_name!("selected") || local == &local_name!("disabled"))
        {
            return Some("option state changes select");
        }
        if self.attr_change_hits_nth_of(local, ns, old, new) {
            return Some("nth-of selector reads the attribute");
        }
        None
    }

    pub(crate) fn has_computed_style(&self, node: NodeId) -> bool {
        self.stylo_data(node)
            .is_some_and(|data| data.borrow().styles.get_primary().is_some())
    }

    /// Whether a sheet anywhere can have a `:nth-child(… of …)`. A sibling combinator sets the
    /// same flag, so only a false answer saves the lookups. A terminal UA sheet is caller CSS.
    fn may_have_nth_of_selector(&self) -> bool {
        let rare = self.rare_doc.as_deref();
        rare.is_some_and(|rare| {
            rare.has_sibling_selector || rare.has_far_shadow_rules || rare.terminal_ua
        })
    }

    /// The same answer as `is_auto_dir_scope` in `lib`, with one element lookup.
    fn is_auto_dir_element(&self, node: NodeId) -> bool {
        let Some(el) = self.element(node) else {
            return false;
        };
        if !el.ns().is_html() {
            return false;
        }
        if *self.tag_name(el) == local_name!("bdi") {
            return true;
        }
        let dir = local_name!("dir");
        let pool = &self.attr_pool;
        el.attrs(pool).iter().any(|attr| {
            attr.name.ns() == NamespaceId::None
                && pool.names.name(attr.name) == &dir
                && self.strings.get(attr.value).eq_ignore_ascii_case("auto")
        })
    }

    pub(crate) fn has_auto_dir_scope_above(&self, node: NodeId) -> bool {
        let names = &self.attr_pool.names;
        if names.find(&local_name!("bdi"), NamespaceId::Html).is_none()
            && names.find(&local_name!("dir"), NamespaceId::None).is_none()
        {
            return false;
        }
        let mut current = Some(node);
        while let Some(id) = current {
            if self.is_auto_dir_element(id) {
                return true;
            }
            if !self.assigned_slot.is_empty() {
                for slot in self.slots_around(id) {
                    if self.is_auto_dir_element(slot) {
                        return true;
                    }
                }
            }
            current = self.links(id).and_then(|links| links.parent);
        }
        false
    }

    fn any_origin(&self, check: impl Fn(&style::stylist::CascadeData) -> bool) -> bool {
        self.stylist.iter_origins().any(|(data, _)| check(data))
    }

    fn has_nth_of_attribute_dependency(&self, local: &LocalName) -> bool {
        let local = style::LocalName::cast(local);
        self.any_origin(|data| data.might_have_nth_of_attribute_dependency(local))
    }

    fn has_nth_of_class_dependency(&self, class: &str) -> bool {
        let atom = style::Atom::from(class);
        self.any_origin(|data| data.might_have_nth_of_class_dependency(&atom))
    }

    fn has_nth_of_id_dependency(&self, id: &str) -> bool {
        let atom = style::Atom::from(id);
        self.any_origin(|data| data.might_have_nth_of_id_dependency(&atom))
    }

    fn has_nth_of_state_dependency(&self, state: ElementState) -> bool {
        self.any_origin(|data| data.has_nth_of_state_dependency(state))
    }

    fn has_any_nth_of_state_dependency(&self) -> bool {
        self.has_nth_of_state_dependency(ElementState::all())
    }

    fn attr_change_hits_nth_of(
        &self,
        local: &LocalName,
        ns: NamespaceId,
        old: Option<&str>,
        new: Option<&str>,
    ) -> bool {
        if !self.may_have_nth_of_selector() {
            return false;
        }
        if self.has_nth_of_attribute_dependency(local) {
            return true;
        }
        if ns != NamespaceId::None {
            return false;
        }
        if local == &local_name!("class") {
            let old = old.unwrap_or("");
            let new = new.unwrap_or("");
            return old
                .split_ascii_whitespace()
                .chain(new.split_ascii_whitespace())
                .any(|token| self.has_nth_of_class_dependency(token));
        }
        if local == &local_name!("id") {
            return old
                .is_some_and(|value| !value.is_empty() && self.has_nth_of_id_dependency(value))
                || new.is_some_and(|value| {
                    !value.is_empty() && self.has_nth_of_id_dependency(value)
                });
        }
        false
    }

    /// Snapshot `node` before an attribute or state mutation. Returns false when
    /// precise invalidation must fall back to the coarse marking path.
    pub(crate) fn snapshot_before_change(
        &mut self,
        node: NodeId,
        changed: Option<&LocalName>,
    ) -> bool {
        #[cfg(test)]
        if !precise_invalidation_enabled() {
            return false;
        }
        if self
            .snapshot_fallback_reason(node, changed, NamespaceId::None, None, None)
            .is_some()
        {
            return false;
        }
        self.record_snapshot(node, changed, changed.is_some())
    }

    fn attribute_snapshot_needs_attrs(&self, local: &LocalName, ns: NamespaceId) -> bool {
        if ns != NamespaceId::None {
            return true;
        }
        if matches!(&**local, "id" | "class" | "style" | "part" | "slot") {
            return true;
        }
        self.has_attribute_selector(local)
    }

    /// Whether a changed attribute can change an element state bit that selectors read.
    fn attribute_may_change_state(&self, node: NodeId, local: &LocalName, ns: NamespaceId) -> bool {
        if ns != NamespaceId::None {
            return false;
        }
        let Some(el) = self.element(node) else {
            return false;
        };
        if local == &local_name!("contenteditable") {
            return true;
        }
        if local == &local_name!("href") {
            let is_link = (el.ns().is_html()
                && matches!(&**self.tag_name(el), "a" | "area" | "link"))
                || (el.ns().is_svg() && &**self.tag_name(el) == "a");
            if is_link || el.flags & EL_IS_LINK != 0 {
                return true;
            }
        }
        crate::tag_has_state_work(&self.attr_pool, el)
    }

    /// Snapshot `node` before an attribute write. Unchanged writes record nothing.
    pub(crate) fn snapshot_before_attribute_change(
        &mut self,
        node: NodeId,
        local: &LocalName,
        ns: NamespaceId,
        custom_ns: Option<&Namespace>,
        exact_custom: bool,
        new_value: Option<&str>,
    ) -> bool {
        #[cfg(test)]
        if !precise_invalidation_enabled() {
            return false;
        }
        let fallback = {
            let old = self.attr_value_exact(node, local, ns, custom_ns, exact_custom);
            if old == new_value {
                return true;
            }
            self.snapshot_fallback_reason(node, Some(local), ns, old, new_value)
        };
        if fallback.is_some() {
            return false;
        }
        if self.attribute_snapshot_needs_attrs(local, ns) {
            return self.record_snapshot(node, Some(local), true);
        }
        if self.attribute_may_change_state(node, local, ns) {
            return self.record_snapshot(node, None, false);
        }
        true
    }

    fn record_snapshot(
        &mut self,
        node: NodeId,
        changed: Option<&LocalName>,
        capture_attrs: bool,
    ) -> bool {
        let Some(element) = self.element(node) else {
            return false;
        };
        let state = element.state();
        let opaque = OpaqueNode(node.raw() as usize);
        let existing_attrs = self
            .style_snapshots
            .as_ref()
            .and_then(|map| (***map).get(&opaque))
            .map(|snap| snap.attrs.is_some());
        let needs_attrs = capture_attrs && changed.is_some() && existing_attrs != Some(true);
        let attrs = needs_attrs.then(|| self.capture_attrs(node));
        let changed_local = changed.map(|local| style::LocalName::cast(local).clone());

        let map = self
            .style_snapshots
            .get_or_insert_with(|| Box::new(SnapshotMap::new()));
        let snapshot = map.entry(opaque).or_insert_with(|| ServoElementSnapshot {
            state: Some(state),
            attrs: None,
            changed_attrs: Vec::new(),
            class_changed: false,
            id_changed: false,
            other_attributes_changed: false,
        });
        if snapshot.state.is_none() {
            snapshot.state = Some(state);
        }
        if let Some(attrs) = attrs {
            snapshot.attrs = Some(attrs);
        }
        if let (Some(local), Some(style_local)) = (changed, changed_local) {
            if !snapshot.changed_attrs.contains(&style_local) {
                snapshot.changed_attrs.push(style_local);
            }
            if local == &local_name!("class") {
                snapshot.class_changed = true;
            } else if local == &local_name!("id") {
                snapshot.id_changed = true;
            } else {
                snapshot.other_attributes_changed = true;
            }
        }
        if let Some(links) = self.links_mut(node) {
            links.or_flags(NODE_HAS_SNAPSHOT);
            links.clear_flags(NODE_HANDLED_SNAPSHOT);
        }
        true
    }

    #[inline(never)]
    fn capture_attrs(&self, node: NodeId) -> Vec<(AttrIdentifier, AttrValue)> {
        let Some(element) = self.element(node) else {
            return Vec::new();
        };
        let start = element.attr_start as usize;
        let len = element.attr_len() as usize;
        let mut attrs = Vec::with_capacity(len);
        for index in 0..len {
            let slot = (start + index) as u32;
            let attr = &self.attr_pool.attrs[start + index];
            let name = self.attr_pool.names.name(attr.name);
            let attr_ns = attr.name.ns();
            let namespace = if attr_ns == NamespaceId::Custom {
                self.attr_pool
                    .custom_attr_ns(slot)
                    .cloned()
                    .unwrap_or(ns!())
            } else {
                attr_ns.to_markup5ever()
            };
            let local = style::LocalName::cast(name).clone();
            let ident = AttrIdentifier {
                local_name: local.clone(),
                name: local,
                namespace: style::Namespace::cast(&namespace).clone(),
                prefix: None,
            };
            let text = self.strings.get(attr.value);
            let value = if attr_ns == NamespaceId::None && *name == local_name!("id") {
                AttrValue::Atom(style::Atom::from(text))
            } else if attr_ns == NamespaceId::None && *name == local_name!("class") {
                let classes = text
                    .split_ascii_whitespace()
                    .map(style::Atom::from)
                    .collect();
                AttrValue::TokenList(OnceLock::from(text.to_string()), classes)
            } else {
                AttrValue::String(text.to_string())
            };
            attrs.push((ident, value));
        }
        attrs
    }

    /// Read an attribute's value using the same identity rules as set/remove.
    fn attr_value_exact<'a>(
        &'a self,
        node: NodeId,
        local: &LocalName,
        ns: NamespaceId,
        custom_ns: Option<&Namespace>,
        exact_custom: bool,
    ) -> Option<&'a str> {
        let element = self.element(node)?;
        let start = element.attr_start as usize;
        let len = element.attr_len() as usize;
        for index in 0..len {
            let slot = (start + index) as u32;
            let attr = &self.attr_pool.attrs[start + index];
            if self.attr_pool.names.name(attr.name) != local || attr.name.ns() != ns {
                continue;
            }
            if exact_custom
                && ns == NamespaceId::Custom
                && self.attr_pool.custom_attr_ns(slot) != custom_ns
            {
                continue;
            }
            return Some(self.strings.get(attr.value));
        }
        None
    }

    pub(crate) fn take_style_snapshots(&mut self) -> Option<Box<SnapshotMap>> {
        self.style_snapshots.take()
    }

    pub(crate) fn finish_style_snapshots(&mut self, snapshots: Option<Box<SnapshotMap>>) {
        if let Some(mut map) = snapshots {
            self.clear_snapshot_flags(&map);
            map.clear();
        }
    }

    fn clear_snapshot_flags(&mut self, map: &SnapshotMap) {
        for opaque in map.keys() {
            let Some(node) = u32::try_from(opaque.id()).ok().and_then(NodeId::from_raw) else {
                continue;
            };
            if let Some(links) = self.links_mut(node) {
                links.clear_flags(NODE_HAS_SNAPSHOT | NODE_HANDLED_SNAPSHOT);
            }
        }
    }

    /// Drop every pending style snapshot in the document.
    pub(crate) fn clear_style_snapshots(&mut self) {
        let snapshots = self.style_snapshots.take();
        self.finish_style_snapshots(snapshots);
    }

    /// Make the next pass restyle everything after a cascade that panicked. The snapshots it had
    /// taken are gone, so the flags that promise Stylo one are cleared on every node.
    pub fn recover_from_style_panic(&mut self) {
        self.style_snapshots = None;
        let nodes: Vec<NodeId> = self.iter_nodes().map(|(node, _)| node).collect();
        for node in nodes {
            if let Some(links) = self.links_mut(node) {
                links.clear_flags(NODE_HAS_SNAPSHOT | NODE_HANDLED_SNAPSHOT);
            }
        }
        self.full_restyle_needed = true;
    }

    pub(crate) fn drop_style_snapshot(&mut self, node: NodeId) {
        let had = self
            .links_mut(node)
            .map(|links| {
                let had = links.flags() & (NODE_HAS_SNAPSHOT | NODE_HANDLED_SNAPSHOT) != 0;
                links.clear_flags(NODE_HAS_SNAPSHOT | NODE_HANDLED_SNAPSHOT);
                had
            })
            .unwrap_or(false);
        if had {
            if let Some(map) = self.style_snapshots.as_mut() {
                map.remove(&OpaqueNode(node.raw() as usize));
            }
        }
    }

    pub(crate) fn drop_style_snapshots_in_subtree(&mut self, root: NodeId) {
        if self.style_snapshots.is_none() {
            return;
        }
        let mut stack = Vec::new();
        let mut next = Some(root);
        while let Some(node) = next {
            let Some(links) = self.links(node).cloned() else {
                next = stack.pop();
                continue;
            };
            self.drop_style_snapshot(node);
            let mut child = links.first_child();
            while let Some(id) = child {
                child = self.links(id).and_then(|item| item.next_sibling);
                stack.push(id);
            }
            if links.kind == NodeKind::Element {
                if let Some(element) = self.element(node) {
                    if let Some(shadow) = element.shadow_root() {
                        stack.push(shadow);
                    }
                    if let Some(contents) = element.template_contents() {
                        stack.push(contents);
                    }
                }
            }
            next = stack.pop();
        }
    }

    /// Invalidate `:has()` anchors from this pass's snapshots.
    pub(crate) fn invalidate_relative_selectors(&self, snapshot_map: &SnapshotMap) {
        if snapshot_map.is_empty() || !self.has_relative_selectors() {
            return;
        }
        with_doc(self, |scope| {
            let quirks_mode = self.stylist.quirks_mode();
            let snapshots = Snapshots::new(snapshot_map);
            for (opaque, snapshot) in snapshot_map.iter() {
                let Some(node) = u32::try_from(opaque.id()).ok().and_then(NodeId::from_raw) else {
                    continue;
                };
                if self.links(node).is_none() {
                    continue;
                }
                let Some(element) = scope.node(node).as_element() else {
                    continue;
                };
                let state_changes = snapshot
                    .state
                    .map_or_else(ElementState::empty, |state| state ^ element.state());
                let has_attrs = snapshot.has_attrs();
                let snapshot_id = if has_attrs { snapshot.id_attr() } else { None };
                RelativeSelectorInvalidator {
                    element,
                    quirks_mode,
                    snapshots: Some(&snapshots),
                    invalidated: |anchor, result| {
                        if result.has_invalidated_self()
                            || result.has_invalidated_descendants()
                            || result.has_invalidated_siblings()
                        {
                            anchor.mark_ancestors_dirty();
                        }
                    },
                    sibling_traversal_map: SiblingTraversalMap::default(),
                }
                .invalidate_relative_selectors_for_this(
                    &self.stylist,
                    |element, scope, data, quirks_mode, collector| {
                        let map = data.relative_selector_invalidation_map();
                        if let Some(id) = element.id_str() {
                            for dep in map
                                .id_to_selector
                                .get_str(id, quirks_mode)
                                .into_iter()
                                .flatten()
                            {
                                collector.add_dependency(dep, *element, scope);
                            }
                        }
                        if let Some(id) = snapshot_id {
                            for dep in map
                                .id_to_selector
                                .get(id, quirks_mode)
                                .into_iter()
                                .flatten()
                            {
                                collector.add_dependency(dep, *element, scope);
                            }
                        }
                        let mut each_class = |class: &AtomIdent| {
                            for dep in map
                                .class_to_selector
                                .get(class, quirks_mode)
                                .into_iter()
                                .flatten()
                            {
                                collector.add_dependency(dep, *element, scope);
                            }
                        };
                        element.each_class(&mut each_class);
                        if has_attrs {
                            snapshot.each_class(&mut each_class);
                        }
                        let mut each_attr = |name: &style::LocalName| {
                            for dep in map
                                .other_attribute_affecting_selectors
                                .get(name)
                                .into_iter()
                                .flatten()
                            {
                                collector.add_dependency(dep, *element, scope);
                            }
                        };
                        element.each_attr_name(&mut each_attr);
                        snapshot.each_attr_changed(&mut each_attr);
                        if state_changes.is_empty() {
                            return;
                        }
                        map.state_affecting_selectors.lookup_with_additional(
                            *element,
                            quirks_mode,
                            None,
                            &[],
                            state_changes,
                            |dep| {
                                if dep.state.intersects(state_changes) {
                                    collector.add_dependency(&dep.dep, *element, scope);
                                }
                                true
                            },
                        );
                    },
                );
            }
        });
    }
}

#[cfg(test)]
mod tests;
