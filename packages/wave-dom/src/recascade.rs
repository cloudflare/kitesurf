//! Device, media and viewport rebuilds, style epochs and document style accessors.
use crate::Document;
use crate::stylo_bridge;
use crate::{
    Damage, DocumentStyleSheet, NODE_STYLE_DESCENDANT_DIRTY, NODE_STYLE_SUBTREE_DIRTY, NodeId,
    NodeKind, QuirksMode, ServoArc, Stylist, cached_ua_sheets, make_media_data, make_stylo_device,
    sheet_conditional_rules_need_epoch,
};
use style::computed_value_flags::ComputedValueFlags;
use style::data::ElementDataFlags;
use style::device::Device;
use style::invalidation::element::restyle_hints::RestyleHint;
use style::shared_lock::SharedRwLockReadGuard;

impl Document {
    pub(super) fn rebuild_device_and_dirty_styles(&mut self) {
        let had_settled_styles = self.has_settled_styles();
        let old_viewport_size = self.stylist.device().au_viewport_size();
        let old_color_scheme = self.stylist.device().color_scheme();
        let old_media_data = self.stylist.device().media_data().clone();
        let media_data = make_media_data(
            self.viewport,
            self.quirks_mode,
            self.is_print_media(),
            self.is_dark_color_scheme(),
            self.media_features(),
        );
        let new_color_scheme = media_data.prefers_color_scheme;
        self.stylist.device_mut().set_media_data(media_data);
        let viewport_size_changed = old_viewport_size != self.stylist.device().au_viewport_size();
        let viewport_units_changed =
            viewport_size_changed && self.stylist.device().used_viewport_size();
        let color_scheme_changed = old_color_scheme != new_color_scheme;
        let guard = self.shared_lock.read();
        let origins = {
            let guards = style::shared_lock::StylesheetGuards::same(&guard);
            let origins = self
                .stylist
                .media_features_change_changed_style(&guards, self.stylist.device());
            if !origins.is_empty() {
                self.stylist.force_stylesheet_origins_dirty(origins);
            }
            origins
        };
        let old_device = (!origins.is_empty() || self.has_shadow_roots()).then(|| {
            Device::new(
                self.stylist.device().default_computed_values_arc().clone(),
                Box::new(stylo_bridge::WaveFontMetricsProvider),
                Box::from("Submit"),
                (0x9e37_79b9_7f4a_7c15, 0xbf58_476d_1ce4_e5b9),
                old_media_data,
            )
        });
        let flipped_rules = old_device
            .as_ref()
            .filter(|_| had_settled_styles)
            .and_then(|old_device| self.flipped_rules(origins, &guard, old_device));
        let origins_need_epoch = flipped_rules.is_none()
            && !origins.is_empty()
            && self.origins_need_epoch(
                origins,
                &guard,
                old_device.as_ref().expect("old device for origins"),
                self.stylist.device(),
            );
        let mut shadow_rules_need_epoch = false;
        if self.has_shadow_roots() {
            let shadow_device = make_stylo_device(
                self.viewport,
                self.quirks_mode,
                self.is_print_media(),
                self.is_dark_color_scheme(),
                self.media_features(),
            );
            let quirks = self.quirks_mode;
            for index in 0..self.shadows.len() as u32 {
                let Some(data) = self.shadows.get_mut(index) else {
                    continue;
                };
                let media_changed = data.author_stylesheets.iter().any(|sheet| {
                    !data.cascade_data.media_feature_affected_matches(
                        sheet,
                        &guard,
                        &shadow_device,
                        quirks,
                    )
                });
                if media_changed {
                    shadow_rules_need_epoch |= old_device.as_ref().is_some_and(|old_device| {
                        data.author_stylesheets.iter().any(|sheet| {
                            sheet_conditional_rules_need_epoch(
                                &sheet.0,
                                &guard,
                                old_device,
                                &shadow_device,
                                quirks,
                            )
                        })
                    });
                    data.author_styles_dirty = true;
                    data.author_stylesheets.force_dirty();
                }
            }
        }
        drop(guard);
        let mut damage = Damage::STYLE | Damage::PAINT;
        if viewport_size_changed {
            damage.insert(Damage::LAYOUT);
        }
        if viewport_units_changed {
            if self
                .stylist
                .get_custom_property_initial_values_flags()
                .intersects(ComputedValueFlags::USES_VIEWPORT_UNITS)
            {
                self.stylist.rebuild_initial_values_for_custom_properties();
            }
            self.invalidate_viewport_unit_styles();
        }
        if let Some(rules) = &flipped_rules {
            self.restyle_flipped(rules);
        }
        if !origins.is_empty() && flipped_rules.is_none() {
            self.full_restyle_needed = true;
        } else if color_scheme_changed {
            self.recascade_styles();
        }
        if origins_need_epoch || shadow_rules_need_epoch {
            let page_wide = self.any_sheet_has_page_wide_rules();
            self.note_rules(page_wide);
        }
        self.damage.insert(damage);
    }

    pub(super) fn document_element(&self) -> Option<NodeId> {
        let mut current = self
            .links(self.root())
            .and_then(|links| links.first_child());
        while let Some(id) = current {
            let links = self.links(id)?;
            if links.kind == NodeKind::Element {
                return Some(id);
            }
            current = links.next_sibling;
        }
        None
    }

    fn recascade_styles(&mut self) {
        let Some(root) = self.document_element() else {
            return;
        };
        if self
            .stylist
            .get_custom_property_initial_values_flags()
            .intersects(ComputedValueFlags::USES_COLOR_SCHEME)
        {
            self.stylist.rebuild_initial_values_for_custom_properties();
            if let Some(data) = self.stylo_data(root) {
                data.borrow_mut()
                    .hint
                    .insert(RestyleHint::recascade_subtree());
            }
            self.mark_node_dirty(root, true, false);
            return;
        }
        let uses_scheme = |id: NodeId| {
            self.stylo_data(id).is_some_and(|wrapper| {
                let data = wrapper.borrow();
                let style_uses = |style: &style::properties::ComputedValues| {
                    style
                        .flags
                        .intersects(ComputedValueFlags::USES_COLOR_SCHEME)
                };
                data.styles.primary.as_ref().is_some_and(|s| style_uses(s))
                    || data
                        .styles
                        .pseudos
                        .as_array()
                        .iter()
                        .flatten()
                        .any(|s| style_uses(s))
            })
        };
        let mut flagged = Vec::new();
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if uses_scheme(id) {
                flagged.push(id);
            }
            crate::flat_tree::for_each_flat_child(self, id, |child| stack.push(child));
        }
        for id in flagged {
            if let Some(data) = self.stylo_data(id) {
                data.borrow_mut().hint.insert(RestyleHint::RECASCADE_SELF);
            }
            self.mark_node_dirty(id, true, false);
        }
    }

    fn origins_need_epoch(
        &self,
        origins: style::stylesheets::OriginSet,
        guard: &SharedRwLockReadGuard,
        old_device: &Device,
        new_device: &Device,
    ) -> bool {
        use style::stylesheets::OriginSet;
        if origins.intersects(OriginSet::ORIGIN_AUTHOR | OriginSet::ORIGIN_USER) {
            for entry in &self.author_stylesheets {
                if !entry.disabled
                    && sheet_conditional_rules_need_epoch(
                        &entry.sheet,
                        guard,
                        old_device,
                        new_device,
                        self.quirks_mode,
                    )
                {
                    return true;
                }
            }
        }
        if origins.contains(OriginSet::ORIGIN_USER_AGENT) {
            let sheets = cached_ua_sheets();
            for sheet in [&sheets.base, &sheets.scripting, &sheets.quirks] {
                if sheet_conditional_rules_need_epoch(
                    sheet,
                    guard,
                    old_device,
                    new_device,
                    self.quirks_mode,
                ) {
                    return true;
                }
            }
        }
        false
    }

    fn invalidate_viewport_unit_styles(&mut self) {
        let Some(root) = self.document_element() else {
            return;
        };
        let uses_units = self.stylo_data(root).is_some_and(|data| {
            data.borrow()
                .flags
                .contains(ElementDataFlags::HAS_VIEWPORT_UNIT_DESCENDANT)
        });
        if !uses_units {
            return;
        }
        // Stylo recurses here once per level and has no limit.
        if stylo_bridge::is_too_deep_to_invalidate(self) {
            self.full_restyle_needed = true;
            return;
        }
        let invalidated = stylo_bridge::with_doc(self, |scope| {
            style::invalidation::viewport_units::invalidate(scope.node(root))
        });
        if !invalidated {
            return;
        }
        let marked = |id: NodeId| {
            let has_hint = self.stylo_data(id).is_some_and(|data| {
                data.borrow()
                    .hint
                    .intersects(RestyleHint::RESTYLE_SELF | RestyleHint::RECASCADE_SELF)
            });
            let has_dirty_descendants = self.links(id).is_some_and(|links| {
                links.flags() & (NODE_STYLE_DESCENDANT_DIRTY | NODE_STYLE_SUBTREE_DIRTY) != 0
            });
            (has_hint, has_hint || has_dirty_descendants)
        };
        let mut hinted = Vec::new();
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let (has_hint, descend) = marked(id);
            if has_hint {
                hinted.push(id);
            }
            if !descend {
                continue;
            }
            crate::flat_tree::for_each_flat_child(self, id, |child| {
                if marked(child).1 {
                    stack.push(child);
                }
            });
        }
        for id in hinted {
            self.mark_node_dirty(id, true, false);
        }
    }

    /// Counts the style changes that layout cannot learn from the styles of the elements.
    pub fn layout_style_epoch(&self) -> u32 {
        self.layout_style_epoch
    }

    /// Count a rule change that layout learns from the styles of the elements.
    pub(super) fn bump_style_epoch_ordinary(&mut self) {
        self.style_epoch = self.style_epoch.wrapping_add(1);
    }

    /// Return the monotonic epoch bumped on connected `<base href>` changes.
    #[inline]
    pub fn base_epoch(&self) -> u32 {
        self.rare_doc.as_deref().map_or(0, |rare| rare.base_epoch)
    }

    /// Return the monotonic epoch bumped on `<style>` text or child changes.
    #[inline]
    pub fn style_text_epoch(&self) -> u32 {
        self.rare_doc
            .as_deref()
            .map_or(0, |rare| rare.style_text_epoch)
    }

    pub(super) fn bump_base_epoch(&mut self) {
        let rare = self.rare_doc_mut();
        rare.base_epoch = rare.base_epoch.wrapping_add(1);
    }

    pub(super) fn bump_style_text_epoch(&mut self) {
        let rare = self.rare_doc_mut();
        rare.style_text_epoch = rare.style_text_epoch.wrapping_add(1);
    }

    /// Borrow the Stylo stylist.
    #[inline]
    pub fn stylist(&self) -> &Stylist {
        self.stylist.as_ref()
    }

    /// Return the stored primary computed style for `node`.
    #[inline]
    pub fn primary_styles(
        &self,
        node: NodeId,
    ) -> Option<ServoArc<style::properties::ComputedValues>> {
        stylo_bridge::computed_style(self, node)
    }

    /// Resolve and return the style of an undisplayed element without storing it.
    pub fn resolve_undisplayed_style(
        &self,
        node: NodeId,
    ) -> Option<ServoArc<style::properties::ComputedValues>> {
        stylo_bridge::resolve_undisplayed_style(self, node)
    }

    /// Add a restyle hint to `node` and mark it dirty.
    pub fn set_restyle_hint(
        &mut self,
        node: NodeId,
        hint: style::invalidation::element::restyle_hints::RestyleHint,
    ) {
        let Some(data) = self.stylo_data(node) else {
            return;
        };
        data.borrow_mut().hint.insert(hint);
        self.mark_node_dirty(node, true, true);
        self.mark_restyle_hint_path(node);
        self.damage.insert(Damage::STYLE | Damage::LAYOUT);
    }

    /// Mark `node` and the path to it dirty, through slots, for a hint that no selector can see.
    /// Stylo's traversal goes into the subtree from the hint alone (`traversal.rs`
    /// `element_needs_traversal` and `recalc_style_at` propagate `RESTYLE_DESCENDANTS`).
    fn mark_restyle_hint_path(&mut self, node: NodeId) {
        if self.links(node).is_none() || !self.is_in_document(node) {
            return;
        }
        if let Some(&slot) = self.assigned_slot.get(&node) {
            self.mark_slot_style_path_dirty(slot);
        }
        let mut ancestor = self.next_ancestor_for_dirty(node);
        while let Some(id) = ancestor {
            if let Some(&slot) = self.assigned_slot.get(&id) {
                self.mark_slot_style_path_dirty(slot);
            }
            self.mark_node_dirty(id, true, false);
            ancestor = self.next_ancestor_for_dirty(id);
        }
    }

    /// Update the document quirks mode and propagate to Stylo.
    pub fn set_quirks_mode(&mut self, mode: QuirksMode) {
        if self.quirks_mode != mode {
            self.settle_style_elements();
            self.quirks_mode = mode;
            self.stylist.set_quirks_mode(mode);
            // The device stays for the life of the document: it knows the size of a root `rem`,
            // which Stylo sets only when the font size of the root changes.
            let media_data = make_media_data(
                self.viewport,
                mode,
                self.is_print_media(),
                self.is_dark_color_scheme(),
                self.media_features(),
            );
            self.stylist.device_mut().set_media_data(media_data);
            let sheet = DocumentStyleSheet(cached_ua_sheets().quirks.clone());
            let guard = self.shared_lock.read();
            if mode == QuirksMode::Quirks {
                self.stylist.append_stylesheet(sheet, &guard);
            } else {
                self.stylist.remove_stylesheet(sheet, &guard);
            }
            drop(guard);
            self.rare_doc_mut().preserve_damage = true;
            self.full_restyle_needed = true;
            self.damage.insert(Damage::STYLE | Damage::LAYOUT);
        }
    }

    /// Whether the document was parsed in XML/XHTML mode.
    #[inline]
    pub fn is_xml(&self) -> bool {
        self.is_xml
    }

    /// Set XML/XHTML document flag.
    pub fn set_xml(&mut self, is_xml: bool) {
        self.is_xml = is_xml;
    }
}
