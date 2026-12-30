//! Style resolution passes and computed or pseudo style access.
use crate::Document;
use crate::flat_tree;
use crate::stylo_bridge;
use crate::{
    Damage, LiveInputValueGuard, NodeId, PseudoElement, ServoArc, has_pseudo_rules,
    input_type_matches,
};
use markup5ever::local_name;
use rustc_hash::FxHashSet;

impl Document {
    /// Request a full restyle on the next style resolution.
    pub fn request_full_restyle(&mut self) {
        self.full_restyle_needed = true;
        self.bump_style_epoch();
    }

    /// Run Stylo 0.25 cascade and style resolution on the document.
    pub fn resolve_styles(&mut self) {
        self.resolve_styles_at(0.0);
    }

    /// Style the subtrees layout just unlocked from `content-visibility: auto`, leaving the
    /// animation timeline where the last full style pass left it.
    pub fn resolve_unlocked_styles(&mut self) {
        self.prepare_style_pass();
        self.collect_sand_marks();
        stylo_bridge::resolve_unlocked_styles(self);
        self.styles.borrow_mut().resolve(self, 0.0);
    }

    fn prepare_style_pass(&mut self) {
        self.settle_child_lists();
        self.settle_style_elements();
        self.flush_dirty_controls();
        if self
            .rare_doc
            .as_deref()
            .is_some_and(|rare| rare.url_target_dirty)
        {
            self.sync_url_target();
        }
        if self.has_shadow_roots() {
            self.rebuild_dirty_shadow_styles();
            flat_tree::assign_all_dirty_slots(self);
        }
    }

    /// Run Stylo 0.25 cascade and style resolution at timeline time `now`.
    pub fn resolve_styles_at(&mut self, now: f64) {
        self.prepare_style_pass();
        self.collect_sand_marks();
        let mut animated_nodes: Vec<(NodeId, Option<ServoArc<style::properties::ComputedValues>>)> =
            self.active_animation_nodes()
                .into_iter()
                .map(|node| (node, self.computed_style(node)))
                .collect();
        let _live_value_guard = LiveInputValueGuard::enter();
        stylo_bridge::resolve_styles_at(self, now);
        self.styles.borrow_mut().resolve(self, now * 1000.0);
        // Animation-only restyles skip layout damage, so sync box styles here.
        let known: FxHashSet<NodeId> = animated_nodes.iter().map(|(node, _)| *node).collect();
        for node in self.active_animation_nodes() {
            if !known.contains(&node) {
                animated_nodes.push((node, None));
            }
        }
        for (node, old) in animated_nodes {
            if !self.is_in_document(node) {
                continue;
            }
            let new = self.computed_style(node);
            let unchanged = old.as_ref().is_some_and(|o| {
                new.as_ref().is_some_and(|n| {
                    std::ptr::eq(&**o, &**n)
                        || (o.get_box() == n.get_box()
                            && o.get_position() == n.get_position()
                            && o.get_margin() == n.get_margin()
                            && o.get_padding() == n.get_padding()
                            && o.get_border() == n.get_border())
                })
            });
            if !unchanged {
                self.mark_layout_dirty(node);
            }
        }
        self.stylist.remove_unique_author_data_cache_entries();
    }

    fn active_animation_nodes(&self) -> Vec<NodeId> {
        let sets = self.animations.sets.read();
        let mut nodes = Vec::new();
        let mut seen = FxHashSet::default();
        for (key, set) in sets.iter() {
            let active = set.needs_animation_ticks() || set.has_active_animation();
            if !active {
                continue;
            }
            let raw = key.node.id();
            let Some(node) = u32::try_from(raw).ok().and_then(NodeId::from_raw) else {
                continue;
            };
            if self.is_in_document(node) && seen.insert(node) {
                nodes.push(node);
            }
        }
        nodes
    }

    /// Return the computed styles for `node`, if resolved.
    #[inline]
    pub fn computed_style(
        &self,
        node: NodeId,
    ) -> Option<ServoArc<style::properties::ComputedValues>> {
        stylo_bridge::computed_style(self, node)
    }

    /// Inspect resolved computed styles for `node` without cloning its `Arc`.
    #[inline]
    pub fn with_computed_style<R>(
        &self,
        node: NodeId,
        f: impl FnOnce(&style::properties::ComputedValues) -> R,
    ) -> Option<R> {
        stylo_bridge::with_computed_style(self, node, f)
    }

    /// Resolve the `::first-line` pseudo style of `node`, when a rule matches it.
    pub fn first_line_style(
        &self,
        node: NodeId,
    ) -> Option<ServoArc<style::properties::ComputedValues>> {
        self.probe_pseudo_style(node, PseudoElement::FirstLine)
    }

    /// Resolve `node` with a different inheritance parent for `::first-line` reparenting.
    pub fn style_with_parent(
        &self,
        node: NodeId,
        parent: &ServoArc<style::properties::ComputedValues>,
        layout_parent: Option<&ServoArc<style::properties::ComputedValues>>,
    ) -> Option<ServoArc<style::properties::ComputedValues>> {
        stylo_bridge::style_with_parent(self, node, parent, layout_parent)
    }

    /// Resolve a lazy pseudo-element style for `node` against current DOM state.
    pub fn pseudo_style(
        &self,
        node: NodeId,
        pseudo: PseudoElement,
    ) -> Option<ServoArc<style::properties::ComputedValues>> {
        self.lazy_pseudo_style(node, pseudo, false)
    }

    /// Like `pseudo_style`, but `None` when no rule matches the pseudo. A `::marker` comes from
    /// the last restyle of its list item, so that boxes and paint agree on it and cascade nothing.
    pub fn probe_pseudo_style(
        &self,
        node: NodeId,
        pseudo: PseudoElement,
    ) -> Option<ServoArc<style::properties::ComputedValues>> {
        if pseudo.is_eager() {
            let data = self.stylo_data(node)?.borrow();
            return data.styles.pseudos.get(&pseudo).cloned();
        }
        if pseudo.is_marker() {
            let rare = self.rare_doc.as_deref()?;
            return rare.marker_styles.get(&node).cloned();
        }
        if !self.may_have_pseudo_rules(&pseudo) {
            return None;
        }
        self.lazy_pseudo_style(node, pseudo, true)
    }

    /// Whether the size of `node` follows from a pseudo-element whose style is not stored: the
    /// button of a file input or the icon of a select.
    pub fn has_unstored_part(&self, node: NodeId) -> bool {
        let Some(el) = self.element(node).filter(|el| el.ns().is_html()) else {
            return false;
        };
        if *self.tag_name(el) == local_name!("select") {
            use style::values::computed::Appearance;
            let appearance = self.with_computed_style(node, |cv| cv.get_box().appearance);
            return matches!(appearance, Some(Appearance::Base | Appearance::BaseSelect));
        }
        *self.tag_name(el) == local_name!("input")
            && input_type_matches(self.attr(node, &local_name!("type")), "file")
            && input_type_matches(self.attr(node, &local_name!("type")), "file")
    }

    /// Whether any rule may target `pseudo`, so that a pass over the document can ask once and
    /// skip an unused pseudo-element. Shadow trees bring rules of their own, so they count.
    pub fn may_have_pseudo_rules(&self, pseudo: &PseudoElement) -> bool {
        let mut origins = self.stylist.iter_origins();
        origins.any(|(data, _)| has_pseudo_rules(data, pseudo))
            || (0..self.shadows.len() as u32)
                .filter_map(|index| self.shadows.get(index))
                .any(|shadow| has_pseudo_rules(&shadow.cascade_data, pseudo))
    }

    /// Whether any list item has a stored `::marker` style. A page that just lost its last rule
    /// still has some, and has to restyle those markers.
    pub(crate) fn has_marker_styles(&self) -> bool {
        self.rare_doc
            .as_deref()
            .is_some_and(|rare| !rare.marker_styles.is_empty())
    }

    /// Store the `::marker` style of a list item, `None` when no rule matches, and return the
    /// style that its boxes were built with.
    pub(crate) fn replace_marker_style(
        &mut self,
        item: NodeId,
        style: Option<ServoArc<style::properties::ComputedValues>>,
    ) -> Option<ServoArc<style::properties::ComputedValues>> {
        let styles = &mut self.rare_doc_mut().marker_styles;
        match style {
            Some(style) => styles.insert(item, style),
            None => styles.remove(&item),
        }
    }

    pub(crate) fn note_restyled_markers(&mut self, markers: Vec<(NodeId, Damage)>) {
        self.rare_doc_mut().restyled_markers = markers;
    }

    /// The list items whose `::marker` style changed in the last style resolution, with the
    /// damage of that change alone. Comparing the styles of the items does not show it.
    pub fn restyled_markers(&self) -> &[(NodeId, Damage)] {
        let Some(rare) = self.rare_doc.as_deref() else {
            return &[];
        };
        &rare.restyled_markers
    }

    pub(crate) fn note_replaced_styles(
        &mut self,
        styles: Vec<(NodeId, style::data::ElementStyles)>,
        all_new: bool,
    ) {
        let rare = self.rare_doc_mut();
        if !rare.keeps_replaced_styles {
            return;
        }
        rare.replaced_all_new = all_new;
        if rare.replaced_styles.is_empty() {
            rare.replaced_styles = styles;
        } else {
            rare.replaced_styles.extend(styles);
        }
    }

    /// Whether a style pass has run, which the first one is not.
    pub(crate) fn styled_once(&self) -> bool {
        self.rare_doc
            .as_deref()
            .is_some_and(|rare| rare.styled_once)
    }

    pub(crate) fn set_styled_once(&mut self) {
        self.rare_doc_mut().styled_once = true;
    }

    /// Keep replaced styles for `take_replaced_styles`, which the caller then has to call after
    /// each style resolution. A document that nobody asks would pile them up.
    pub fn keep_replaced_styles(&mut self) {
        self.rare_doc_mut().keeps_replaced_styles = true;
    }

    /// Free rule nodes whose last user dropped them, once enough have piled up.
    pub fn maybe_gc_rule_tree(&self) {
        self.stylist.rule_tree().maybe_gc();
    }

    /// The elements that got new styles since the last call, each with the styles it had before.
    /// An element can be in it more than once, and its first entry is then the oldest. The second
    /// value says that every element had no style before the last pass, which lists none of them.
    pub fn take_replaced_styles(&mut self) -> (Vec<(NodeId, style::data::ElementStyles)>, bool) {
        let Some(rare) = self.rare_doc.as_deref_mut() else {
            return (Vec::new(), false);
        };
        let styles = std::mem::take(&mut rare.replaced_styles);
        let all_new = std::mem::take(&mut rare.replaced_all_new);
        (styles, all_new)
    }

    /// Like `probe_pseudo_style`, for an eager pseudo-element whose box is not directly inside
    /// that of `node`. Its rules stay those of `node`, but it inherits from `parent` instead.
    pub fn nested_pseudo_style(
        &self,
        node: NodeId,
        pseudo: PseudoElement,
        parent: &style::properties::ComputedValues,
    ) -> Option<ServoArc<style::properties::ComputedValues>> {
        let own = self.probe_pseudo_style(node, pseudo)?;
        let inputs = style::context::CascadeInputs::new_from_style(&own);
        Some(self.cascade_pseudo_style(node, &pseudo, inputs, parent))
    }

    /// The style of a `::marker` that no rule matches, when its item has the style `parent`. The
    /// marker boxes use the item's own style then, which has the same inherited values.
    pub(crate) fn unmatched_marker_style(
        &self,
        item: NodeId,
        parent: &style::properties::ComputedValues,
    ) -> ServoArc<style::properties::ComputedValues> {
        let inputs = style::context::CascadeInputs::default();
        self.cascade_pseudo_style(item, &PseudoElement::Marker, inputs, parent)
    }

    fn cascade_pseudo_style(
        &self,
        node: NodeId,
        pseudo: &PseudoElement,
        inputs: style::context::CascadeInputs,
        parent: &style::properties::ComputedValues,
    ) -> ServoArc<style::properties::ComputedValues> {
        let guard = self.shared_lock.read();
        let guards = style::shared_lock::StylesheetGuards::same(&guard);
        stylo_bridge::with_doc(self, |scope| {
            self.stylist.compute_pseudo_element_style_with_inputs(
                inputs,
                pseudo,
                &guards,
                Some(parent),
                Some(scope.node(node)),
            )
        })
    }

    pub(super) fn lazy_pseudo_style(
        &self,
        node: NodeId,
        pseudo: PseudoElement,
        is_probe: bool,
    ) -> Option<ServoArc<style::properties::ComputedValues>> {
        #[cfg(test)]
        if pseudo.is_marker() {
            stylo_bridge::MARKER_PROBES.with(|count| count.set(count.get() + 1));
        }
        let primary = stylo_bridge::computed_style(self, node)?;
        let guard = self.shared_lock.read();
        let guards = style::shared_lock::StylesheetGuards::same(&guard);
        stylo_bridge::with_doc(self, |scope| {
            self.stylist.lazily_compute_pseudo_element_style(
                &guards,
                scope.node(node),
                &pseudo,
                style::stylist::RuleInclusion::All,
                &primary,
                is_probe,
                None,
            )
        })
    }
}
