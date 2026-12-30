// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The driver that joins Wave DOM changes to Sand style resolution.

use std::borrow::Cow;
use std::sync::Arc;

use markup5ever::local_name;
use sand::animation_set::AnimationSet;
use sand::cascade::changes::{Reach, Restyled};
use sand::cascade::{resolve_env, DocumentStyles};
use sand::computed::{StyleId, StylePool};
use sand::dom::{DefaultFontMetrics, ElementState as SandState, NodeId as SandNodeId};
use sand::limits::StyleLimits;
use sand::properties::{longhands, property_meta, PropertyId};
use sand::selectors::invalidation::{Change as SandChange, DirtyMark};
use sand::selectors::{
    matches_selector_list, MatchContext, PseudoElement as SandPseudo, SelectorList,
};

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
            styles: DocumentStyles::default(),
            sheets,
            marks: Vec::new(),
            last_report: Vec::new(),
            animations: AnimationSet::default(),
            last_viewport: Some(doc.viewport()),
            full: false,
            styled_once: false,
        }
    }

    /// Marks one element alone or its whole subtree for the next resolve.
    pub fn mark(&mut self, node: WaveNodeId, reach: Reach) {
        merge_mark(&mut self.marks, SandNodeId(node.index()), reach);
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
            merge_mark(marks, id, reach);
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
                    merge_mark(&mut self.marks, sand, Reach::SelfOnly);
                }
                stack.push(node);
            }
        }
    }

    /// Notes that layout measured new sizes for these query containers.
    pub fn note_container_sizes_changed(&mut self, changed: &[WaveNodeId]) {
        for &node in changed {
            merge_mark(&mut self.marks, SandNodeId(node.index()), Reach::Subtree);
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
                merge_mark(&mut self.marks, SandNodeId(node.index()), Reach::SelfOnly);
            }
        }
        let full = !self.styled_once || sheet_full || self.full;
        let mut marked = std::mem::take(&mut self.marks);
        if full {
            marked.clear();
            if let Some(root) = doc.document_element() {
                marked.push((SandNodeId(root.index()), Reach::Subtree));
            }
        }
        let env = resolve_env(&dom, &DefaultFontMetrics);
        let limits = StyleLimits::default();
        let mut report = Vec::new();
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
        self.update_animations(now);
    }

    fn update_animations(&mut self, now: f64) {
        let pool = &self.styles.pool;
        let animations = &mut self.animations;
        for entry in &self.last_report {
            let key = (entry.node, entry.pseudo);
            let values = pool.ext_style(pool.get(entry.new).ext);
            animations.update_css_animations(
                key,
                values,
                pool,
                |_| None::<&sand::cssom::animation::KeyframesRule>,
                now,
            );
            let old = property_values(pool, entry.old);
            let new = property_values(pool, entry.new);
            let old_refs: Vec<(PropertyId, &str)> =
                old.iter().map(|(id, value)| (*id, value.as_str())).collect();
            let new_refs: Vec<(PropertyId, &str)> =
                new.iter().map(|(id, value)| (*id, value.as_str())).collect();
            animations.update_transitions(key, &old_refs, &new_refs, values, pool, now);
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
        self.marks.retain(|&(marked, _)| marked != id);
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
    let (owner, tree) =
        match shadow.and_then(|id| doc.shadow_root_data(id).map(|d| (id, d.host))) {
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

fn property_values(pool: &StylePool, style: StyleId) -> Vec<(PropertyId, String)> {
    longhands()
        .filter_map(|id| {
            let value = pool.serialize_property(style, property_meta(id).name())?;
            Some((id, value))
        })
        .collect()
}

fn merge_mark(marks: &mut Vec<(SandNodeId, Reach)>, node: SandNodeId, reach: Reach) {
    if let Some((_, existing)) = marks.iter_mut().find(|(id, _)| *id == node) {
        if reach == Reach::Subtree {
            *existing = Reach::Subtree;
        }
        return;
    }
    marks.push((node, reach));
}

#[cfg(test)]
mod tests;
