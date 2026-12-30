// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The driver that joins Wave DOM changes to Sand style resolution.

use std::borrow::Cow;
use std::sync::Arc;

#[cfg(test)]
use std::cell::Cell;

use markup5ever::local_name;
use rustc_hash::{FxHashMap, FxHashSet};
use sand::animation_set::AnimationSet;
use sand::cascade::changes::{Reach, Restyled};
use sand::cascade::{resolve_env, DocumentStyles};
use sand::computed::{StyleId, StylePool};
use sand::dom::{DefaultFontMetrics, ElementState as SandState, NodeId as SandNodeId};
use sand::limits::StyleLimits;
use sand::properties::property_meta;
use sand::selectors::invalidation::{Change as SandChange, DirtyMark};
use sand::selectors::{matches_selector_list, MatchContext, PseudoElement as SandPseudo, SelectorList};

use crate::linked_rules::SheetSource;
use crate::sand_dom::{collect_author_sheets, SandDom};
use crate::sand_sheets::rule_change::AppliedRuleChange;
use crate::sand_sheets::{SandSheets, SheetKey, SheetSpec, SheetTree};
use crate::{Document, NodeId as WaveNodeId, Viewport};

/// Styles of one document, driven by incremental DOM marks.
pub struct SandStyles {
    styles: DocumentStyles,
    sheets: SandSheets,
    marks: Vec<(SandNodeId, Reach)>,
    released: Vec<(SandNodeId, usize)>,
    unstyled: FxHashSet<SandNodeId>,
    hidden: FxHashSet<SandNodeId>,
    last_report: Vec<Restyled>,
    animations: AnimationSet,
    last_viewport: Option<Viewport>,
    full: bool,
    styled_once: bool,
}

impl SandStyles {
    /// Builds the driver and its sheets from the document's current style elements.
    pub fn new(doc: &Document) -> Self {
        let dom = SandDom::new(doc);
        let mut sheets = SandSheets::new();
        for owned in collect_author_sheets(doc) {
            let tree = owned
                .owner
                .and_then(|shadow| doc.shadow_root_data(shadow).map(|data| data.host))
                .map_or(SheetTree::Document, SheetTree::Shadow);
            let spec = SheetSpec {
                css: Arc::from(owned.css.as_str()),
                owner: owned.owner,
                tree,
                media: owned.media.as_deref(),
                disabled: false,
            };
            sheets.add_sheet(spec, &dom);
        }
        Self {
            sheets,
            styles: DocumentStyles::default(),
            marks: Vec::new(),
            released: Vec::new(),
            unstyled: FxHashSet::default(),
            hidden: FxHashSet::default(),
            last_report: Vec::new(),
            animations: AnimationSet::default(),
            last_viewport: Some(doc.viewport()),
            full: false,
            styled_once: false,
        }
    }

    /// Marks one element alone or its whole subtree for the next resolve.
    pub fn mark(&mut self, node: WaveNodeId, reach: Reach) {
        self.marks.push((SandNodeId(node.index()), reach));
    }

    /// Notes a class change, with the names before and after it.
    pub fn note_class_change(
        &mut self,
        doc: &Document,
        node: WaveNodeId,
        before: Option<&str>,
        after: Option<&str>,
    ) {
        if let Some(name) = before {
            self.note_change(doc, node, SandChange::Class(name));
        }
        if let Some(name) = after {
            self.note_change(doc, node, SandChange::Class(name));
        }
    }

    /// Notes an id change, with the names before and after it.
    pub fn note_id_change(
        &mut self,
        doc: &Document,
        node: WaveNodeId,
        before: Option<&str>,
        after: Option<&str>,
    ) {
        if let Some(name) = before {
            self.note_change(doc, node, SandChange::Id(name));
        }
        if let Some(name) = after {
            self.note_change(doc, node, SandChange::Id(name));
        }
    }

    /// Notes an attribute change on `node`.
    pub fn note_attr_change(&mut self, doc: &Document, node: WaveNodeId, name: &str) {
        self.note_change(doc, node, SandChange::Attr(name));
        let reads = self
            .sheets
            .index()
            .decl_attr_names
            .iter()
            .any(|declared| declared.eq_ignore_ascii_case(name));
        if reads {
            self.mark(node, Reach::SelfOnly);
        }
    }

    /// Notes an element state change on `node`.
    pub fn note_state_change(&mut self, doc: &Document, node: WaveNodeId, states: SandState) {
        self.note_change(doc, node, SandChange::State(states));
    }

    /// Notes a text change in the child list of `parent`.
    pub fn note_text_change(&mut self, doc: &Document, parent: WaveNodeId) {
        self.note_change(doc, parent, SandChange::Text);
    }

    /// Notes any DOM change and records the marks Sand's feature set gives for it.
    pub fn note_change(&mut self, doc: &Document, node: WaveNodeId, change: SandChange<'_>) {
        let dom = SandDom::new(doc);
        let features = self.sheets.index().feature_set();
        let marks = &mut self.marks;
        features.for_each_dirty(&dom, SandNodeId(node.index()), change, &mut |id, dirty| {
            let reach = match dirty {
                DirtyMark::SelfOnly => Reach::SelfOnly,
                DirtyMark::Subtree => Reach::Subtree,
            };
            marks.push((id, reach));
        });
    }

    /// Notes a child inserted under `parent`; the parent subtree covers siblings.
    pub fn note_child_inserted(&mut self, doc: &Document, parent: WaveNodeId, child: WaveNodeId) {
        self.note_change(doc, parent, SandChange::Children);
        self.mark(child, Reach::Subtree);
    }

    /// Notes a child removed from `parent` and releases the removed node's styles.
    pub fn note_child_removed(&mut self, doc: &Document, parent: WaveNodeId, child: WaveNodeId) {
        self.note_change(doc, parent, SandChange::Children);
        self.release_node(child);
    }

    /// Notes a child moved between parents.
    pub fn note_move(
        &mut self,
        doc: &Document,
        old_parent: WaveNodeId,
        new_parent: WaveNodeId,
        child: WaveNodeId,
    ) {
        self.note_change(doc, old_parent, SandChange::Children);
        self.note_change(doc, new_parent, SandChange::Children);
        self.mark(child, Reach::Subtree);
    }

    /// Notes a new style element and returns its sheet handle.
    pub fn note_style_element(&mut self, doc: &Document, node: WaveNodeId) -> SheetKey {
        let dom = SandDom::new(doc);
        let css = Arc::from(doc.text_content(node).as_str());
        let spec = sheet_spec(doc, node, css);
        let (key, outcome) = self.sheets.add_local_sheet(spec, &dom, |_| false);
        self.apply_style_outcome(doc, node, &outcome);
        key
    }

    /// Notes a change to the text or media of a style element.
    pub fn note_style_changed(&mut self, doc: &Document, node: WaveNodeId) {
        let dom = SandDom::new(doc);
        let source = SheetSource {
            css: Cow::Owned(doc.text_content(node)),
            media: media_attr(doc, node).map(str::to_owned),
            base: None,
        };
        let Some(change) = self.sheets.rule_change(node, &source) else {
            self.sheets.remove_by_node(node);
            let css = Arc::from(doc.text_content(node).as_str());
            let spec = sheet_spec(doc, node, css);
            self.sheets.add_sheet(spec, &dom);
            self.full = true;
            return;
        };
        let outcome = self.sheets.apply_rule_change(change, &dom, |_| false);
        self.apply_style_outcome(doc, node, &outcome);
    }

    fn apply_style_outcome(
        &mut self,
        doc: &Document,
        node: WaveNodeId,
        outcome: &AppliedRuleChange,
    ) {
        if outcome.is_local && !outcome.page_wide && outcome.changed {
            self.mark_selector_matches(doc, node, &outcome.changed_selectors);
        }
    }

    fn mark_selector_matches(
        &mut self,
        doc: &Document,
        style: WaveNodeId,
        selectors: &[SelectorList],
    ) {
        if selectors.is_empty() {
            return;
        }
        let dom = SandDom::new(doc);
        let scope = doc.containing_shadow_root_id(style).unwrap_or(doc.root());
        let ctx = MatchContext {
            document_sheet: doc.shadow_root_data(scope).is_none(),
            ..MatchContext::default()
        };
        let mut stack = vec![scope];
        while let Some(parent) = stack.pop() {
            for node in doc.children(parent) {
                let sand = SandNodeId(node.index());
                if doc.element(node).is_some()
                    && selectors
                        .iter()
                        .any(|list| matches_selector_list(&dom, sand, list, &ctx))
                {
                    self.marks.push((sand, Reach::SelfOnly));
                }
                stack.push(node);
            }
        }
    }

    /// Notes that layout measured new sizes for these query containers.
    pub fn note_container_sizes_changed(&mut self, changed: &[WaveNodeId]) {
        for &node in changed {
            self.marks.push((SandNodeId(node.index()), Reach::Subtree));
        }
    }

    /// Restyles the marked elements at timeline time `now`.
    pub fn resolve(&mut self, doc: &Document, now: f64) {
        let dom = SandDom::new(doc);
        let viewport = doc.viewport();
        let resized = self.last_viewport != Some(viewport);
        if resized {
            self.sheets.viewport_changed(&dom);
            self.last_viewport = Some(viewport);
        }
        let sheet_full = self.sheets.publish();
        if resized && self.styled_once {
            for node in crate::sand_media::invalidate_viewport_unit_styles(doc, &self.styles) {
                self.marks.push((SandNodeId(node.index()), Reach::SelfOnly));
            }
        }
        let full = !self.styled_once || sheet_full || self.full;
        let mut marked = self.take_marks();
        if full {
            marked.clear();
            if let Some(root) = doc.document_element() {
                marked.push((SandNodeId(root.index()), Reach::Subtree));
            }
        }
        let env = resolve_env(&dom, &DefaultFontMetrics);
        let limits = StyleLimits::default();
        let mut report = Vec::new();
        let prev_len = self.styles.node_styles.len();
        let reused: Vec<SandNodeId> = self
            .unstyled
            .iter()
            .copied()
            .filter(|&id| {
                doc.element(WaveNodeId::from_index(id.as_usize() as u32).unwrap_or(doc.root()))
                    .is_some()
            })
            .collect();
        self.styles.restyle_marked(
            &dom,
            self.sheets.index(),
            &marked,
            env,
            &limits,
            &mut report,
        );
        self.last_report = report;
        self.full = false;
        self.styled_once = true;
        self.update_animations(doc, now, prev_len);
        for id in reused {
            self.unstyled.remove(&id);
        }
        self.hidden = hidden_elements(doc, &self.styles);
    }

    fn update_animations(&mut self, doc: &Document, now: f64, prev_len: usize) {
        let styles = &self.styles;
        let pool = &styles.pool;
        let sheets = &self.sheets;
        let animations = &mut self.animations;
        let unstyled = &self.unstyled;
        let hidden = &self.hidden;
        let update_css = |animations: &mut AnimationSet,
                          key: (SandNodeId, Option<SandPseudo>),
                          values: &sand::computed::ExtStyle| {
            let scope =
                WaveNodeId::from_index(key.0.as_usize() as u32).unwrap_or_else(|| doc.root());
            animations.update_css_animations(
                key,
                values,
                pool,
                |name| sheets.keyframes_rule(doc, name, scope),
                now,
            );
        };
        for entry in &self.last_report {
            if entry.old == entry.new {
                continue;
            }
            let key = (entry.node, entry.pseudo);
            let values = pool.ext_style(pool.get(entry.new).ext);
            update_css(animations, key, values);
            let styled_before = entry.old != StyleId::INITIAL
                || (entry.node.as_usize() < prev_len && !unstyled.contains(&entry.node));
            if !styled_before {
                continue;
            }
            if hidden.contains(&entry.node) || crate::sand_damage::display_is_none(pool, entry.old)
            {
                continue;
            }
            let Some(targets) = animations.transition_update(key, values, pool, now) else {
                continue;
            };
            let mut old_values = Vec::new();
            let mut new_values = Vec::new();
            for id in targets {
                let name = property_meta(id).name();
                let (Some(old_text), Some(new_text)) = (
                    serialize_property(pool, entry.old, name),
                    serialize_property(pool, entry.new, name),
                ) else {
                    continue;
                };
                old_values.push((id, old_text));
                new_values.push((id, new_text));
            }
            let old_refs: Vec<_> = old_values
                .iter()
                .map(|(id, value)| (*id, value.as_str()))
                .collect();
            let new_refs: Vec<_> = new_values
                .iter()
                .map(|(id, value)| (*id, value.as_str()))
                .collect();
            animations.update_transitions(key, &old_refs, &new_refs, values, pool, now);
        }
        for key in animations
            .animations()
            .map(|(key, _)| key)
            .collect::<Vec<_>>()
        {
            let Some(style) = (match key.1 {
                None => Some(styles.style_for(key.0.as_usize())),
                Some(pseudo) => styles.pseudo_style_for(key.0.as_usize(), pseudo),
            }) else {
                continue;
            };
            let values = pool.ext_style(pool.get(style).ext);
            update_css(animations, key, values);
        }
    }

    /// The styles changed by the last resolve; old ids stay valid until the next one.
    pub fn take_restyled(&mut self) -> Vec<Restyled> {
        std::mem::take(&mut self.last_report)
    }

    pub fn style_of(&self, node: WaveNodeId) -> StyleId {
        self.styles.style_for(node.index() as usize)
    }

    /// The style of a pseudo-element, resolving a lazy one on demand.
    pub fn pseudo_style_of(
        &mut self,
        doc: &Document,
        node: WaveNodeId,
        pseudo: SandPseudo,
    ) -> Option<StyleId> {
        if pseudo.is_eager() {
            return self.styles.pseudo_style_for(node.index() as usize, pseudo);
        }
        let dom = SandDom::new(doc);
        let env = resolve_env(&dom, &DefaultFontMetrics);
        let limits = StyleLimits::default();
        let index = self.sheets.index();
        self.styles
            .probe_pseudo(&dom, index, SandNodeId(node.index()), pseudo, env, &limits)
            .map(|probed| probed.style)
    }

    pub fn release_node(&mut self, node: WaveNodeId) {
        let id = SandNodeId(node.index());
        self.styles.release_node(node.index() as usize);
        self.animations.remove_node(id);
        self.unstyled.insert(id);
        self.released.push((id, self.marks.len()));
    }

    fn take_marks(&mut self) -> Vec<(SandNodeId, Reach)> {
        let marks = std::mem::take(&mut self.marks);
        let released = std::mem::take(&mut self.released);
        let mut latest: FxHashMap<SandNodeId, usize> = FxHashMap::default();
        for (id, at) in released {
            note(1);
            latest.insert(id, at);
        }
        let mut merged: FxHashMap<SandNodeId, Reach> = FxHashMap::default();
        for (index, (id, reach)) in marks.into_iter().enumerate() {
            note(1);
            if latest.get(&id).is_some_and(|&at| index < at) {
                continue;
            }
            let slot = merged.entry(id).or_insert(reach);
            if reach == Reach::Subtree {
                *slot = Reach::Subtree;
            }
        }
        merged.into_iter().collect()
    }

    /// The pending marks, for tests and callers that inspect the set.
    pub fn pending_marks(&self) -> &[(SandNodeId, Reach)] {
        &self.marks
    }

    /// Requests a full resolve on the next pass.
    pub fn request_full_restyle(&mut self) {
        self.full = true;
    }
}

fn sheet_spec<'a>(doc: &'a Document, node: WaveNodeId, css: Arc<str>) -> SheetSpec<'a> {
    let shadow = doc.containing_shadow_root_id(node);
    let (owner, tree) = match shadow.and_then(|id| doc.shadow_root_data(id).map(|d| (id, d.host))) {
        Some((shadow_root, host)) => (Some(shadow_root), SheetTree::Shadow(host)),
        None => (None, SheetTree::Document),
    };
    let spec = SheetSpec {
        css,
        owner,
        tree,
        media: media_attr(doc, node),
        disabled: false,
    };
    spec
}

fn media_attr(doc: &Document, node: WaveNodeId) -> Option<&str> {
    doc.attr(node, &local_name!("media"))
        .filter(|text| !text.trim().is_empty())
}

fn serialize_property(pool: &StylePool, style: StyleId, name: &str) -> Option<String> {
    note(0);
    pool.serialize_property(style, name)
}

#[cfg(test)]
thread_local! {
    static COUNTERS: [Cell<usize>; 2] = const { [Cell::new(0), Cell::new(0)] };
}

fn note(_counter: usize) {
    #[cfg(test)]
    COUNTERS.with(|counts| counts[_counter].set(counts[_counter].get() + 1));
}

fn hidden_elements(doc: &Document, styles: &DocumentStyles) -> FxHashSet<SandNodeId> {
    let mut hidden = FxHashSet::default();
    let mut stack = vec![(doc.root(), false)];
    while let Some((parent, parent_hidden)) = stack.pop() {
        for node in doc.children(parent) {
            let mut child_hidden = parent_hidden;
            if doc.element(node).is_some() {
                let style = styles.style_for(node.index() as usize);
                if crate::sand_damage::display_is_none(&styles.pool, style) {
                    child_hidden = true;
                }
                if child_hidden {
                    hidden.insert(SandNodeId(node.index()));
                }
            }
            if let Some(shadow) = doc.attached_shadow_root_id(node) {
                stack.push((shadow, child_hidden));
            }
            stack.push((node, child_hidden));
        }
    }
    hidden
}

mod special_styles;

#[cfg(test)]
mod tests;
