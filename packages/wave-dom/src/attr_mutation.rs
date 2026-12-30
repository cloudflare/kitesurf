//! Attribute writes, attribute classification and pending inline style flushes.
use crate::Document;
use crate::stylo_bridge;
use crate::element::AttrSpec;
use crate::text_buf::InternedStr;
use crate::{
    AttrOp, Damage, LocalName, NamespaceId, NodeId, Prefix, QualName, SetAttrOutcome, attr_damage,
    is_slot_attr, is_style_element,
};
use markup5ever::{local_name, Namespace};

impl Document {
    /// Set an attribute on an element, deduplicating its value in the document string pool.
    pub fn set_attr(
        &mut self,
        node: NodeId,
        local: LocalName,
        ns: NamespaceId,
        prefix: Option<Prefix>,
        value: &str,
    ) -> bool {
        self.set_attr_inner(node, local, ns, prefix, None, value) != SetAttrOutcome::Missing
    }

    /// Set an attribute with an exact custom XML namespace.
    pub fn set_attr_with_custom_ns(
        &mut self,
        node: NodeId,
        local: LocalName,
        ns: NamespaceId,
        prefix: Option<Prefix>,
        custom_ns: Option<&Namespace>,
        value: &str,
    ) -> bool {
        self.set_attr_inner(node, local, ns, prefix, custom_ns, value) != SetAttrOutcome::Missing
    }

    pub fn set_attr_outcome(
        &mut self,
        node: NodeId,
        local: LocalName,
        ns: NamespaceId,
        prefix: Option<Prefix>,
        custom_ns: Option<&Namespace>,
        value: &str,
    ) -> SetAttrOutcome {
        let is_style = ns == NamespaceId::None && local == local_name!("style");
        let outcome = self.set_attr_inner(node, local, ns, prefix, custom_ns, value);
        if outcome == SetAttrOutcome::Changed && is_style {
            self.flush_pending_inline_style(node);
        }
        outcome
    }

    pub fn set_attribute_by_qname_outcome(
        &mut self,
        node: NodeId,
        name: &QualName,
        value: &str,
    ) -> SetAttrOutcome {
        let ns = NamespaceId::from_markup5ever(&name.ns);
        let custom = (ns == NamespaceId::Custom).then_some(&name.ns);
        self.set_attr_outcome(
            node,
            name.local.clone(),
            ns,
            name.prefix.clone(),
            custom,
            value,
        )
    }

    /// Set an attribute from a qualified name and string value.
    pub fn set_attribute_by_qname(&mut self, node: NodeId, name: &QualName, value: &str) -> bool {
        self.set_attribute_by_qname_outcome(node, name, value) != SetAttrOutcome::Missing
    }

    /// Parse a pending inline `style` attribute on `node`, if any.
    pub(crate) fn flush_pending_inline_style(&mut self, node: NodeId) {
        stylo_bridge::flush_pending_inline_style(self, node);
    }

    /// Record that the style pass saw these elements as size containers.
    /// Consume whether any element's fixed background attachment presence changed.
    pub fn take_background_attachment_changed(&mut self) -> bool {
        self.rare_doc
            .as_deref_mut()
            .is_some_and(|rare| std::mem::take(&mut rare.background_attachment_changed))
    }

    pub(crate) fn set_background_attachment_changed(&mut self, changed: bool) {
        if changed {
            self.rare_doc_mut().background_attachment_changed = true;
        }
    }

    pub(crate) fn take_preserve_damage(&mut self) -> bool {
        self.rare_doc
            .as_deref_mut()
            .is_some_and(|rare| std::mem::take(&mut rare.preserve_damage))
    }

    /// When layout is deferred, the next cascade's style diff cannot tell which boxes
    /// were still waiting for construction or layout after the previous cascade.
    pub fn mark_preserve_damage(&mut self) {
        self.keep_damage();
        self.rare_doc_mut().has_unplaced_change = true;
    }

    /// The same for damage of a change that layout finds by itself, such as an edited text, and
    /// for damage that was there before.
    pub fn keep_damage(&mut self) {
        let rare = self.rare_doc_mut();
        rare.preserve_damage = true;
        rare.has_unstyled_change = true;
    }

    /// Take the damage of styles out, if a layout has nothing else to do but maybe to paint.
    /// Returns whether it did. New children and an emptied element count as something else.
    pub fn take_lone_style_damage(&mut self) -> bool {
        let mut others = self.damage();
        others.remove(Damage::PAINT);
        let is_alone = others == Damage::STYLE;
        if is_alone {
            self.damage.remove(Damage::STYLE);
        }
        is_alone
    }

    /// Put back damage that was taken or refined. It is no new change.
    pub fn restore_damage(&mut self, damage: Damage) {
        if damage
            .contains(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::COUNTERS | Damage::SLOTS)
        {
            self.keep_damage();
        }
        self.damage.insert(damage);
    }

    /// Remove an attribute identified by a qualified name.
    pub fn clear_attribute_by_qname(&mut self, node: NodeId, name: &QualName) -> bool {
        let ns = NamespaceId::from_markup5ever(&name.ns);
        let exact_custom = ns == NamespaceId::Custom;
        let custom_ns = exact_custom.then_some(&name.ns);
        self.mutate_attr(
            node,
            &name.local,
            ns,
            None,
            custom_ns,
            AttrOp::Remove { exact_custom },
        ) == SetAttrOutcome::Changed
    }

    fn set_attr_inner(
        &mut self,
        node: NodeId,
        local: LocalName,
        ns: NamespaceId,
        prefix: Option<Prefix>,
        custom_ns: Option<&Namespace>,
        value: &str,
    ) -> SetAttrOutcome {
        self.mutate_attr(node, &local, ns, prefix, custom_ns, AttrOp::Set(value))
    }

    /// True when `node`'s payload already carries this exact attribute value.
    fn attr_value_unchanged(
        &self,
        idx: u32,
        local: &LocalName,
        ns: NamespaceId,
        prefix: Option<&Prefix>,
        custom_ns: Option<&Namespace>,
        value: &str,
    ) -> bool {
        let Some(el) = self.elements.get(idx) else {
            return false;
        };
        let start = el.attr_start as usize;
        let len = el.attr_len() as usize;
        for rel in 0..len {
            let slot = (start + rel) as u32;
            let attr = &self.attr_pool.attrs[start + rel];
            if self.attr_pool.names.name(attr.name) != local || attr.name.ns() != ns {
                continue;
            }
            if ns == NamespaceId::Custom && self.attr_pool.custom_attr_ns(slot) != custom_ns {
                continue;
            }
            let same_prefix = if self.attr_pool.prefixes.is_empty() {
                prefix.is_none()
            } else {
                self.attr_pool.prefixes.get(&slot) == prefix
            };
            return same_prefix && self.strings.get(attr.value) == value;
        }
        false
    }

    /// Set or remove one attribute and sync every piece of derived element state.
    fn mutate_attr(
        &mut self,
        node: NodeId,
        local: &LocalName,
        ns: NamespaceId,
        prefix: Option<Prefix>,
        custom_ns: Option<&Namespace>,
        op: AttrOp<'_>,
    ) -> SetAttrOutcome {
        let Some(idx) = self.element_payload_idx(node) else {
            return SetAttrOutcome::Missing;
        };
        if let AttrOp::Set(value) = op {
            let is_style = ns == NamespaceId::None && local == &local_name!("style");
            if !is_style
                && self.attr_value_unchanged(idx, local, ns, prefix.as_ref(), custom_ns, value)
            {
                return SetAttrOutcome::Unchanged;
            }
        }
        let added = matches!(op, AttrOp::Set(_));
        let new_value = match op {
            AttrOp::Set(value) => Some(value),
            AttrOp::Remove { .. } => None,
        };
        let old_named_attr = if ns == NamespaceId::None
            && (local == &local_name!("class") || local == &local_name!("id"))
        {
            self.attr(node, local).map(str::to_owned)
        } else {
            None
        };
        let exact_custom = match op {
            AttrOp::Set(_) => ns == NamespaceId::Custom,
            AttrOp::Remove { exact_custom } => exact_custom,
        };
        let fragment_key = self.fragment_key(node, local, ns);
        let old_name =
            fragment_key.and_then(|_| self.attr_value_id(idx, local, ns, custom_ns, exact_custom));
        let had_attr = self
            .elements
            .get(idx)
            .is_some_and(|el| el.has_attr(&self.attr_pool, local));
        let tag = self.html_tag(node);
        let is_html = tag.is_some();
        // A link that gets the value it has keeps its sheet: its load handler may set rel again.
        let is_link_attr = ns == NamespaceId::None
            && matches!(&**local, "href" | "rel" | "disabled")
            && tag == Some(&local_name!("link"));
        let changes_sheet = is_link_attr && self.attr(node, local) != new_value;
        let is_contenteditable =
            ns == NamespaceId::None && local == &local_name!("contenteditable");
        let is_dir = ns == NamespaceId::None && local == &local_name!("dir");
        let is_disabled_container = ns == NamespaceId::None
            && local == &local_name!("disabled")
            && (tag == Some(&local_name!("fieldset")) || tag == Some(&local_name!("optgroup")));
        let is_base_href = ns == NamespaceId::None
            && local == &local_name!("href")
            && tag == Some(&local_name!("base"));
        let is_option_selected = ns == NamespaceId::None
            && local == &local_name!("selected")
            && tag == Some(&local_name!("option"));
        let affects_slots = is_slot_attr(local, ns);
        let affects_generated_content = self.attr_affects_generated_content(node, local, ns);
        let updates_style_sheet = ns == NamespaceId::None
            && (local == &local_name!("media") || local == &local_name!("type"));
        let is_shown_text = self.attr_is_shown_text(node, local, ns);
        let style_only = Self::attr_only_reaches_layout_through_style(local, ns);
        let is_in_doc = self.is_in_document_fast(node);
        let is_only_shown = self.attr_is_only_shown(node, local, ns);
        let precise = is_only_shown
            || !is_in_doc
            || self.full_restyle_needed
            || self.snapshot_before_attribute_change(
                node,
                local,
                ns,
                custom_ns,
                exact_custom,
                new_value,
            );
        let is_style = ns == NamespaceId::None && local == &local_name!("style");
        if is_style {
            if added {
                self.rare_doc_mut().unparsed_styles.insert(node);
            } else if let Some(rare) = self.rare_doc.as_deref_mut() {
                rare.unparsed_styles.remove(&node);
            }
        }
        let removed_value = if added {
            None
        } else {
            self.attr_value_id(idx, local, ns, custom_ns, exact_custom)
        };
        let changed = {
            let Some(el) = self.elements.get_mut(idx) else {
                return SetAttrOutcome::Missing;
            };
            if is_style {
                el.set_inline_style(None);
            }
            match op {
                AttrOp::Set(value) => {
                    el.set_attr_with_spec(
                        &mut self.attr_pool,
                        &mut self.strings,
                        AttrSpec {
                            local: local.clone(),
                            ns,
                            prefix,
                            custom_ns,
                        },
                        value,
                    );
                    true
                }
                AttrOp::Remove { exact_custom } => {
                    if exact_custom {
                        el.remove_attr_with_custom_ns(&mut self.attr_pool, local, ns, custom_ns)
                    } else {
                        el.remove_attr(&mut self.attr_pool, local, ns)
                    }
                }
            }
        };
        if !changed {
            return SetAttrOutcome::Unchanged;
        }
        if let Some(value) = removed_value {
            // Forget the removed value's deferred text once nothing else holds it.
            let still_held = self
                .elements
                .get(idx)
                .is_some_and(|el| el.attrs(&self.attr_pool).iter().any(|a| a.value == value));
            if !still_held {
                self.strings.forget_deferred(value);
            }
        }
        self.note_form_validity_attr(node, local, ns);
        if is_only_shown {
            self.follow_attributes(node);
            self.note_field_change(node);
            self.compact_grown_attr_pools();
            return SetAttrOutcome::Changed;
        }
        if is_contenteditable && is_html && added != had_attr {
            let rare = self.rare_doc_mut();
            rare.contenteditable_attr_count = if added {
                rare.contenteditable_attr_count.saturating_add(1)
            } else {
                rare.contenteditable_attr_count.saturating_sub(1)
            };
        }
        if is_disabled_container && added != had_attr {
            let rare = self.rare_doc_mut();
            rare.disabled_container_attr_count = if added {
                rare.disabled_container_attr_count.saturating_add(1)
            } else {
                rare.disabled_container_attr_count.saturating_sub(1)
            };
        }
        if is_shown_text || local == &local_name!("type") {
            self.follow_attributes(node);
        }
        self.refresh_element_state(node);
        if ns == NamespaceId::None && local == &local_name!("class") {
            let before = old_named_attr.as_deref();
            self.styles
                .borrow_mut()
                .note_class_change(self, node, before, new_value);
        } else if ns == NamespaceId::None && local == &local_name!("id") {
            let before = old_named_attr.as_deref();
            self.styles
                .borrow_mut()
                .note_id_change(self, node, before, new_value);
        } else {
            let name: &str = &**local;
            self.styles.borrow_mut().note_attr_change(self, node, name);
        }
        self.mark_attr_dirty(
            node,
            is_in_doc,
            !is_shown_text && !style_only,
            precise,
            is_dir,
        );
        if is_option_selected {
            if added {
                if !had_attr {
                    self.select_on_option_selected_added(node);
                }
            } else {
                self.select_on_option_selected_removed(node);
            }
        } else {
            self.handle_attr_descendant_state_refresh(node, local, ns);
        }
        if affects_slots {
            self.mark_slots_dirty_for_attr(node);
        }
        if is_base_href {
            self.maybe_refresh_base_after_href_change(node);
        }
        if is_shown_text && !affects_generated_content {
            self.damage.insert(Damage::STYLE);
        } else if !is_in_doc {
            self.damage.insert(Damage::TEXT);
        } else {
            let changes_boxes =
                affects_generated_content || self.attr_changes_boxes(node, local, ns);
            let mut damage = attr_damage(affects_slots, affects_generated_content);
            if style_only && !affects_generated_content {
                damage.remove(Damage::CONSTRUCT_BOX | Damage::LAYOUT);
            }
            self.mark_attr_damage(node, damage, changes_boxes);
            self.note_layout_attr_change(node, local, ns);
        }
        if updates_style_sheet && is_style_element(self, node) {
            self.update_style_element(node);
        }
        if let Some(key) = fragment_key {
            if let Some(old) = old_name {
                self.index_remove_interned_name(key, node, old);
            }
            if let Some(value) = new_value {
                self.index_add_name(key, node, value);
            }
        }
        if changes_sheet {
            if let Some(rare) = self.rare_doc.as_mut() {
                rare.linked_stylesheet_urls.remove(&node);
            }
        }
        self.sync_url_target_if_dirty();
        self.compact_grown_attr_pools();
        SetAttrOutcome::Changed
    }

    /// The interned value of the attribute an update is about to remove, so its
    /// deferred text can be forgotten once no other attribute holds it.
    fn attr_value_id(
        &self,
        idx: u32,
        local: &LocalName,
        ns: NamespaceId,
        custom_ns: Option<&Namespace>,
        exact_custom: bool,
    ) -> Option<InternedStr> {
        let el = self.elements.get(idx)?;
        let start = el.attr_start as usize;
        let len = el.attr_len() as usize;
        (0..len).find_map(|rel| {
            let slot = (start + rel) as u32;
            let attr = &self.attr_pool.attrs[start + rel];
            if self.attr_pool.names.name(attr.name) != local || attr.name.ns() != ns {
                return None;
            }
            if exact_custom
                && ns == NamespaceId::Custom
                && self.attr_pool.custom_attr_ns(slot) != custom_ns
            {
                return None;
            }
            Some(attr.value)
        })
    }

    /// Remove an attribute from an element and sync derived element state.
    pub fn remove_attr(&mut self, node: NodeId, local: &LocalName, ns: NamespaceId) -> bool {
        self.mutate_attr(
            node,
            local,
            ns,
            None,
            None,
            AttrOp::Remove {
                exact_custom: false,
            },
        ) == SetAttrOutcome::Changed
    }

    /// Append a guaranteed-fresh attribute during HTML parsing without duplicate scanning.
    pub(crate) fn push_fresh_attr(
        &mut self,
        node: NodeId,
        local: LocalName,
        ns: NamespaceId,
        prefix: Option<Prefix>,
        value: &str,
    ) -> u32 {
        let Some(idx) = self.element_payload_idx(node) else {
            return 0;
        };
        let is_style = ns == NamespaceId::None && local == markup5ever::local_name!("style");
        let fragment_key = self.fragment_key(node, &local, ns);
        let is_contenteditable = ns == NamespaceId::None && local == local_name!("contenteditable");
        let tag = self.html_tag(node);
        let is_html = tag.is_some();
        let is_disabled_container = ns == NamespaceId::None
            && local == local_name!("disabled")
            && (tag == Some(&local_name!("fieldset")) || tag == Some(&local_name!("optgroup")));
        let is_base_href = ns == NamespaceId::None
            && local == local_name!("href")
            && tag == Some(&local_name!("base"));
        let affects_slots = is_slot_attr(&local, ns);
        let slot = {
            let Some(el) = self.elements.get_mut(idx) else {
                return 0;
            };
            el.push_fresh_attr(
                &mut self.attr_pool,
                &mut self.strings,
                local.clone(),
                ns,
                prefix,
                value,
            )
        };
        if is_contenteditable && is_html {
            let rare = self.rare_doc_mut();
            rare.contenteditable_attr_count = rare.contenteditable_attr_count.saturating_add(1);
        }
        if is_disabled_container {
            let rare = self.rare_doc_mut();
            rare.disabled_container_attr_count =
                rare.disabled_container_attr_count.saturating_add(1);
        }
        if is_style {
            self.rare_doc_mut().unparsed_styles.insert(node);
        }
        self.note_form_validity_attr(node, &local, ns);
        if is_contenteditable && is_html {
            self.handle_contenteditable_attr_change(node);
        }
        let detached = self.links(node).is_some_and(|links| links.parent.is_none());
        if !detached {
            self.refresh_element_state(node);
            self.handle_attr_descendant_state_refresh(node, &local, ns);
            if is_base_href {
                self.maybe_refresh_base_after_href_change(node);
            }
        }
        if affects_slots {
            self.mark_slots_dirty_for_attr(node);
        }
        if let Some(key) = fragment_key {
            self.index_add_name(key, node, value);
        }
        slot
    }
}
