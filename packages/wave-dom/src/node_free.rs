//! Node and subtree release, and the payload predicates that go with it.
use crate::names::{TAG_FORM_CONTROL, TAG_PLAIN_STATE};
use crate::{
    AttrPool, Damage, Document, ElementData, ElementState, FormControlState, FragmentKey,
    FxHashSet, LocalName, NO_PAYLOAD, NamespaceId, NodeId, NodeKind, PseudoElement, TreeLinks,
};
use markup5ever::local_name;
use style::stylist::CascadeData;

impl Document {
    pub(super) fn detach_links(&mut self, node: NodeId) {
        let Some(links) = self.links(node).cloned() else {
            return;
        };
        if let Some(parent) = links.parent {
            let is_first = self
                .links(parent)
                .is_some_and(|parent_links| parent_links.first_child() == Some(node));
            if is_first {
                if let Some(parent_links) = self.links_mut(parent) {
                    parent_links.set_first_child(links.next_sibling);
                }
                if let Some(next) = links.next_sibling {
                    self.set_prev_sibling_raw(next, links.prev_sibling_raw);
                }
            } else if let Some(prev) = links.prev_sibling_raw {
                if let Some(prev_links) = self.links_mut(prev) {
                    prev_links.next_sibling = links.next_sibling;
                }
                if let Some(next) = links.next_sibling {
                    self.set_prev_sibling_raw(next, Some(prev));
                } else {
                    let first = self
                        .links(parent)
                        .and_then(|parent_links| parent_links.first_child());
                    if let Some(first) = first {
                        self.set_prev_sibling_raw(first, Some(prev));
                    }
                }
            }
        }
        if let Some(node_links) = self.links_mut(node) {
            node_links.parent = None;
            node_links.prev_sibling_raw = None;
            node_links.next_sibling = None;
        }
    }

    pub(super) fn free_subtree(&mut self, root: NodeId, on_drop: &mut dyn FnMut(NodeId)) {
        let mut stack = vec![root];
        let mut freed_raws: FxHashSet<usize> = FxHashSet::default();
        while let Some(node) = stack.pop() {
            let Some(links) = self.links(node).cloned() else {
                continue;
            };
            if links.kind == NodeKind::Element {
                self.remove_stylesheet_for_node(node);
                if let Some(rare) = self.rare_doc.as_mut() {
                    rare.edited_links.remove(&node);
                    rare.style_sheet_generations.remove(&node);
                }
            }
            if self
                .element(node)
                .is_some_and(ElementData::may_have_animations)
            {
                freed_raws.insert(node.raw() as usize);
            }
            self.purge_slot_maps_for_node(node);
            let owner = self
                .rare_doc
                .as_mut()
                .and_then(|rare| rare.template_owners.remove(&node));
            if let Some(owner) = owner {
                if self.element(owner).and_then(|el| el.template_contents()) == Some(node) {
                    if let Some(el) = self.element_mut(owner) {
                        el.ensure_rare().template_contents = None;
                    }
                }
            }
            self.push_children(node, &mut stack);
            self.drop_style_snapshot(node);
            let index = node.index();
            let Some(freed) = self.nodes.free(index) else {
                continue;
            };
            self.free_payload(node, freed, &mut stack);
            on_drop(node);
        }
        if !freed_raws.is_empty() {
            let sets = self.animations.sets.clone();
            let mut sets = sets.write();
            sets.retain(|key, _| !freed_raws.contains(&key.node.id()));
        }
    }

    /// Free the payload of `node`. Its shadow root and template contents go on `stack`: freeing
    /// them here would recurse once per nested host or template, as deep as a page makes them.
    fn free_payload(&mut self, node: NodeId, links: TreeLinks, stack: &mut Vec<NodeId>) {
        if links.payload_idx() == NO_PAYLOAD
            && !matches!(links.kind, NodeKind::Text | NodeKind::Comment)
        {
            return;
        }
        if let Some(rare) = self.rare_doc.as_mut() {
            rare.child_list_changes.remove(&node);
            rare.last_indexes.remove(&node);
        }
        match links.kind {
            NodeKind::Element => {
                if let Some(el) = self.elements.free(links.payload_idx()) {
                    let _ = self.element_styles.free(links.payload_idx());
                    for attr in el.attrs(&self.attr_pool) {
                        self.strings.forget_deferred(attr.value);
                    }
                    let html = el.ns().is_html();
                    let id_value = el.id_value(&self.attr_pool);
                    let anchor_name = (html && &**self.tag_name(&el) == "a")
                        .then(|| {
                            el.attr_interned(
                                &self.attr_pool,
                                &local_name!("name"),
                                NamespaceId::None,
                            )
                        })
                        .flatten();
                    let had_contenteditable =
                        html && el.has_attr(&self.attr_pool, &local_name!("contenteditable"));
                    let was_base = html && &**self.tag_name(&el) == "base";
                    let was_style = html && &**self.tag_name(&el) == "style";
                    let was_selectedcontent = html && &**self.tag_name(&el) == "selectedcontent";
                    let was_disabled_container = html
                        && matches!(&**self.tag_name(&el), "fieldset" | "optgroup")
                        && el.has_attr(&self.attr_pool, &local_name!("disabled"));
                    if let Some(rare) = self.rare_doc.as_mut() {
                        rare.dynamic_state.remove(&node);
                        rare.dirty_controls.remove(&node);
                        rare.form_invalid.remove(&node);
                        rare.invalid_controls.remove(&node);
                        rare.linked_stylesheet_urls.remove(&node);
                        rare.enabled_links.remove(&node);
                        rare.style_skipped.remove(&node);
                        rare.marker_styles.remove(&node);
                        if rare.focus_node == Some(node) {
                            rare.focus_node = None;
                        }
                        if rare.hover_node == Some(node) {
                            rare.hover_node = None;
                        }
                        if rare.active_node == Some(node) {
                            rare.active_node = None;
                        }
                        if rare.url_target_node_id == Some(node) {
                            rare.url_target_node_id = None;
                        }
                        if rare.text_selection.is_some_and(|selection| {
                            selection.anchor == node || selection.focus == node
                        }) {
                            rare.text_selection = None;
                        }
                        if had_contenteditable {
                            rare.contenteditable_attr_count =
                                rare.contenteditable_attr_count.saturating_sub(1);
                        }
                        if was_disabled_container {
                            rare.disabled_container_attr_count =
                                rare.disabled_container_attr_count.saturating_sub(1);
                        }
                        if was_base {
                            rare.base_elements = rare.base_elements.saturating_sub(1);
                            rare.first_base_href = rare.first_base_href.filter(|&id| id != node);
                        }
                        if was_style {
                            rare.style_elements = rare.style_elements.saturating_sub(1);
                        }
                        if was_selectedcontent {
                            rare.selectedcontent_elements =
                                rare.selectedcontent_elements.saturating_sub(1);
                        }
                    }
                    if let Some(id) = id_value {
                        self.index_remove_interned_name(FragmentKey::Id, node, id);
                    }
                    if let Some(name) = anchor_name {
                        self.index_remove_interned_name(FragmentKey::AnchorName, node, name);
                    }
                    if was_style {
                        self.bump_style_text_epoch();
                    }
                    if let Some(shadow) = el.shadow_root() {
                        stack.push(shadow);
                    }
                    if let Some(tpl) = el.template_contents() {
                        if let Some(rare) = self.rare_doc.as_mut() {
                            rare.template_owners.remove(&tpl);
                        }
                        stack.push(tpl);
                    }
                }
            }
            NodeKind::Text | NodeKind::Comment => {}
            NodeKind::ShadowRoot => {
                let host = self.shadows.get(links.payload_idx()).map(|data| data.host);
                let _ = self.shadows.free(links.payload_idx());
                if let Some(rare) = self.rare_doc.as_mut() {
                    rare.shadow_sheet_features
                        .retain(|&(shadow, _, _, _)| shadow != node);
                }
                self.recompute_selector_features();
                if let Some(host) = host {
                    if let Some(el) = self.element_mut(host) {
                        if el.shadow_root() == Some(node) {
                            el.ensure_rare().shadow_root = None;
                        }
                    }
                }
            }
            NodeKind::DocumentType => {
                if let Some(rare) = self.rare_doc.as_mut() {
                    rare.doctypes.remove(&links.payload_idx());
                }
            }
            NodeKind::ProcessingInstruction => {
                if let Some(rare) = self.rare_doc.as_mut() {
                    rare.pis.remove(&links.payload_idx());
                }
            }
            NodeKind::Document => {}
        }
    }
}

pub(super) fn is_slot_attr(local: &LocalName, ns: NamespaceId) -> bool {
    ns == NamespaceId::None && (local == &local_name!("slot") || local == &local_name!("name"))
}

/// Whether any rule in `data` ends in `pseudo`. Rules for hosts, slotted nodes and parts are kept
/// apart from the others, and can style the list items or letters of another tree.
pub(super) fn has_pseudo_rules(data: &CascadeData, pseudo: &PseudoElement) -> bool {
    let pseudo = std::slice::from_ref(pseudo);
    data.normal_rules(pseudo).is_some()
        || data.featureless_host_rules(pseudo).is_some()
        || data.slotted_rules(pseudo).is_some()
        || data.part_rules(pseudo).is_some()
}

/// What a set or removed attribute can change, before the restyle narrows it down.
pub(super) fn attr_damage(affects_slots: bool, affects_generated_content: bool) -> Damage {
    let mut damage = Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT;
    if affects_slots {
        damage.insert(Damage::SLOTS);
    }
    if affects_generated_content {
        damage.insert(Damage::COUNTERS);
    }
    damage
}

pub(super) fn is_valid_shadow_host(pool: &AttrPool, el: &ElementData) -> bool {
    if !el.ns().is_html() {
        return false;
    }
    let name: &str = pool.tag_name(el);
    if name.contains('-') {
        return true;
    }
    matches!(
        name,
        "article"
            | "aside"
            | "blockquote"
            | "body"
            | "div"
            | "footer"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "main"
            | "nav"
            | "p"
            | "section"
            | "span"
    )
}

/// HTML tags whose state depends on the children they get.
pub(super) fn has_state_from_children(name: &LocalName) -> bool {
    *name == local_name!("select")
        || *name == local_name!("textarea")
        || *name == local_name!("optgroup")
        || *name == local_name!("datalist")
}

pub(super) fn is_form_control_tag(name: &LocalName) -> bool {
    matches!(
        &**name,
        "button" | "input" | "select" | "textarea" | "optgroup" | "option" | "fieldset"
    )
}

pub(super) fn is_form_control_element(pool: &AttrPool, el: &ElementData) -> bool {
    el.ns().is_html() && pool.names.has(el.name, TAG_FORM_CONTROL)
}

/// Whether an element's name can give it any state beyond defined, readonly and link.
#[inline]
pub(super) fn tag_has_state_work(pool: &AttrPool, el: &ElementData) -> bool {
    el.ns().is_html() && !pool.names.has(el.name, TAG_PLAIN_STATE)
}

#[rustfmt::skip]
pub(super) fn is_plain_state_tag(name: &LocalName) -> bool {
    matches!(
        *name,
        local_name!("div") | local_name!("span") | local_name!("a") | local_name!("p")
            | local_name!("td") | local_name!("th") | local_name!("tr") | local_name!("li")
            | local_name!("ul") | local_name!("ol") | local_name!("table") | local_name!("tbody")
            | local_name!("thead") | local_name!("img") | local_name!("br") | local_name!("b")
            | local_name!("i") | local_name!("em") | local_name!("strong") | local_name!("h1")
            | local_name!("h2") | local_name!("h3") | local_name!("h4") | local_name!("h5")
            | local_name!("h6") | local_name!("section") | local_name!("article")
            | local_name!("header") | local_name!("footer") | local_name!("nav")
            | local_name!("main") | local_name!("aside") | local_name!("label")
            | local_name!("script") | local_name!("meta") | local_name!("link")
            | local_name!("head") | local_name!("body") | local_name!("html")
            | local_name!("pre") | local_name!("code") | local_name!("blockquote")
            | local_name!("figure") | local_name!("figcaption") | local_name!("source")
            | local_name!("picture") | local_name!("iframe") | local_name!("canvas")
            | local_name!("video") | local_name!("audio") | local_name!("noscript")
    )
}

pub(super) fn managed_static_state() -> ElementState {
    ElementState::DEFINED
        | ElementState::ENABLED
        | ElementState::DISABLED
        | ElementState::REQUIRED
        | ElementState::OPTIONAL_
        | ElementState::CHECKED
        | ElementState::INDETERMINATE
        | ElementState::READWRITE
        | ElementState::READONLY
        | ElementState::PLACEHOLDER_SHOWN
        | ElementState::VALID
        | ElementState::INVALID
        | ElementState::OPEN
        | ElementState::UNVISITED
}

pub(super) fn is_text_field(state: &FormControlState) -> bool {
    matches!(
        state,
        FormControlState::TextInput { .. } | FormControlState::TextArea { .. }
    )
}

/// Take the value over from the old state of a text field if it was edited, and the selection as
/// far as it fits. An input that was no text field before has neither.
pub(super) fn keep_edits(old: &mut FormControlState, new: &mut FormControlState) {
    use FormControlState::{TextArea, TextInput};
    let (TextInput {
        value: old_value,
        selection: old_selection,
        value_dirty: is_edited,
        ..
    }
    | TextArea {
        value: old_value,
        selection: old_selection,
        value_dirty: is_edited,
        ..
    }) = old
    else {
        return;
    };
    let (TextInput {
        value,
        selection,
        value_dirty,
        ..
    }
    | TextArea {
        value,
        selection,
        value_dirty,
        ..
    }) = new
    else {
        return;
    };
    if *is_edited {
        *value = std::mem::take(old_value);
        *value_dirty = true;
    }
    let fit = |end: usize| {
        if value.is_char_boundary(end) {
            end
        } else {
            value.len()
        }
    };
    *selection = (fit(old_selection.0), fit(old_selection.1));
}
