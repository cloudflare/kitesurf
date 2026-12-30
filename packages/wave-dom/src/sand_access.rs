// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Document accessors over its Sand driver and the marks handed to it each pass.

use std::cell::{Ref, RefMut};

use rustc_hash::FxHashSet;
use sand::animation_set::AnimationSet;
use sand::cascade::changes::{Reach, Restyled};
use sand::cascade::rule_index::RuleIndex;
use sand::cascade::{DocumentStyles, ProbedPseudo};
use sand::computed::StyleId;
use sand::dom::{ElementState as SandState, NodeId as SandNodeId};
use sand::selectors::PseudoElement as SandPseudo;

use crate::sand_sheets::SandSheets;
use crate::{
    Document, ElementState, NODE_STYLE_DESCENDANT_DIRTY, NODE_STYLE_DIRTY,
    NODE_STYLE_SUBTREE_DIRTY, NodeId, NodeKind,
};

impl Document {
    /// The driver's pool and stored styles.
    pub fn styles(&self) -> Ref<'_, DocumentStyles> {
        Ref::map(self.styles.borrow(), |driver| driver.document_styles())
    }

    /// Sand's parsed sheets.
    pub fn sheets(&self) -> Ref<'_, SandSheets> {
        Ref::map(self.styles.borrow(), |driver| driver.sheets())
    }

    /// Sand's parsed sheets for changes; the next resolve re-publishes the rule index.
    pub fn sheets_mut(&self) -> RefMut<'_, SandSheets> {
        RefMut::map(self.styles.borrow_mut(), |driver| driver.sheets_mut())
    }

    /// Sand's rule index for read-only lookups.
    pub fn rule_index(&self) -> Ref<'_, RuleIndex> {
        Ref::map(self.styles.borrow(), |driver| driver.sheets().index())
    }

    /// Sand's animation set.
    pub fn sand_animations(&self) -> Ref<'_, AnimationSet> {
        Ref::map(self.styles.borrow(), |driver| driver.animations())
    }

    /// Sand's animation set for changes.
    pub fn sand_animations_mut(&self) -> RefMut<'_, AnimationSet> {
        RefMut::map(self.styles.borrow_mut(), |driver| driver.animations_mut())
    }

    /// The Sand style of `node`, `None` when it has none yet.
    pub fn style_id(&self, node: NodeId) -> Option<StyleId> {
        if self.element(node).is_none() {
            return None;
        }
        let style = self.styles.borrow().style_of(node);
        (style != StyleId::INITIAL).then_some(style)
    }

    /// The Sand style of `node`'s pseudo-element, resolving a lazy one on request.
    pub fn pseudo_id(&self, node: NodeId, pseudo: SandPseudo) -> Option<ProbedPseudo> {
        if self.element(node).is_none() {
            return None;
        }
        self.styles
            .borrow_mut()
            .probe_pseudo_style(self, node, pseudo)
    }

    /// The Sand style of `node`'s pseudo-element with `parent` as its inheritance parent.
    pub fn pseudo_id_with_parent(
        &self,
        node: NodeId,
        pseudo: SandPseudo,
        parent: StyleId,
    ) -> Option<StyleId> {
        if self.element(node).is_none() {
            return None;
        }
        self.styles
            .borrow_mut()
            .cascade_pseudo_style(self, node, pseudo, parent)
    }

    /// The Sand pseudo style, or the pseudo's initial style inheriting from its element.
    pub fn pseudo_id_or_initial(&self, node: NodeId, pseudo: SandPseudo) -> Option<ProbedPseudo> {
        if self.element(node).is_none() {
            return None;
        }
        let mut styles = self.styles.borrow_mut();
        if let Some(probed) = styles.probe_pseudo_style(self, node, pseudo) {
            return Some(probed);
        }
        let parent = styles.style_of(node);
        if parent == StyleId::INITIAL {
            return None;
        }
        let style = styles.document_styles_mut().initial_pseudo_style(parent);
        Some(ProbedPseudo {
            style,
            sets_background: false,
            sets_color: false,
        })
    }

    /// Resolve `node`'s style with `parent` as its inheritance parent.
    pub fn style_id_with_parent(&self, node: NodeId, parent: StyleId) -> Option<StyleId> {
        self.styles
            .borrow_mut()
            .style_with_parent(self, node, parent, None)
    }

    /// Whether any Sand sheet has a rule for `pseudo`.
    pub fn has_pseudo_rules(&self, pseudo: SandPseudo) -> bool {
        self.styles.borrow().has_pseudo_rules(pseudo)
    }

    /// The styles changed by the last resolve.
    pub fn take_restyled(&self) -> Vec<Restyled> {
        self.styles.borrow_mut().take_restyled()
    }

    /// Notes that the list or text of author sheets changed.
    pub(crate) fn note_sand_sheets_changed(&mut self) {
        self.styles.borrow_mut().note_sheets_changed();
    }

    /// Notes a style element's new text or media for Sand's sheet.
    pub(crate) fn note_sand_style_changed(&mut self, node: NodeId) {
        self.styles.borrow_mut().note_style_changed(self, node);
    }

    /// Hand the current Wave DOM style marks to the Sand driver before Stylo clears them.
    pub(crate) fn collect_sand_marks(&mut self) {
        if self.full_restyle_needed {
            self.styles.borrow_mut().request_full_restyle();
            return;
        }
        let marks = self.sand_marks_from_flags();
        let mut driver = self.styles.borrow_mut();
        for (node, reach) in marks {
            driver.mark(node, reach);
        }
    }

    fn sand_marks_from_flags(&self) -> Vec<(NodeId, Reach)> {
        let bits = NODE_STYLE_DIRTY | NODE_STYLE_DESCENDANT_DIRTY | NODE_STYLE_SUBTREE_DIRTY;
        let root = self.root();
        let mut marks = Vec::new();
        if !self
            .links(root)
            .is_some_and(|links| links.flags() & bits != 0)
        {
            return marks;
        }
        let mut stack = vec![(root, false)];
        let mut walked = self.has_shadow_roots().then(FxHashSet::default);
        while let Some((id, forced)) = stack.pop() {
            let Some(links) = self.links(id).cloned() else {
                continue;
            };
            let flags = links.flags();
            if !forced && flags & bits == 0 {
                continue;
            }
            let all = forced || flags & NODE_STYLE_SUBTREE_DIRTY != 0;
            if let Some(walked) = walked.as_mut() {
                if walked.contains(&(id, true)) || !walked.insert((id, all)) {
                    continue;
                }
            }
            let skipped = self.is_subtree_style_skipped(id);
            if links.kind == NodeKind::Element {
                if all && !skipped {
                    marks.push((id, Reach::Subtree));
                    continue;
                }
                if all || flags & NODE_STYLE_DIRTY != 0 {
                    marks.push((id, Reach::SelfOnly));
                }
                if skipped {
                    continue;
                }
                if flags & NODE_STYLE_DESCENDANT_DIRTY != 0 {
                    self.push_sand_dirty_children(id, bits, false, &mut stack);
                }
                continue;
            }
            if skipped {
                continue;
            }
            if all {
                self.push_sand_dirty_children(id, bits, true, &mut stack);
            } else if flags & NODE_STYLE_DESCENDANT_DIRTY != 0 {
                self.push_sand_dirty_children(id, bits, false, &mut stack);
            }
        }
        marks
    }

    fn push_sand_dirty_children(
        &self,
        id: NodeId,
        bits: u8,
        force: bool,
        stack: &mut Vec<(NodeId, bool)>,
    ) {
        let mut child = self.links(id).and_then(|links| links.first_child());
        while let Some(child_id) = child {
            child = self.links(child_id).and_then(|links| links.next_sibling);
            self.push_sand_child(child_id, bits, force, stack);
        }
        if let Some(shadow) = self.element(id).and_then(|el| el.shadow_root()) {
            self.push_sand_child(shadow, bits, force, stack);
        }
        if let Some(assigned) = self.slot_assignments.get(&id) {
            for &assigned_id in assigned {
                let is_element = self
                    .links(assigned_id)
                    .is_some_and(|links| links.kind == NodeKind::Element);
                if is_element {
                    self.push_sand_child(assigned_id, bits, force, stack);
                }
            }
        }
    }

    fn push_sand_child(
        &self,
        child: NodeId,
        bits: u8,
        force: bool,
        stack: &mut Vec<(NodeId, bool)>,
    ) {
        let dirty = self
            .links(child)
            .is_some_and(|links| links.flags() & bits != 0);
        if force || dirty {
            stack.push((child, force));
        }
    }
}

macro_rules! map_states {
    ($s:expr, $($a:ident => $b:ident),* $(,)?) => {{
        let mut out = SandState::EMPTY;
        $(if $s.contains(ElementState::$a) { out = out.union(SandState::$b); })*
        out
    }};
}

/// The Sand bits for the Wave DOM element state bits.
pub(crate) fn sand_state(state: ElementState) -> SandState {
    map_states!(
        state,
        HOVER => HOVER, ACTIVE => ACTIVE, FOCUS => FOCUS, FOCUS_WITHIN => FOCUS_WITHIN,
        FOCUSRING => FOCUS_VISIBLE, CHECKED => CHECKED, INDETERMINATE => INDETERMINATE,
        DISABLED => DISABLED, ENABLED => ENABLED, REQUIRED => REQUIRED, OPTIONAL_ => OPTIONAL,
        READONLY => READ_ONLY, READWRITE => READ_WRITE, VALID => VALID, INVALID => INVALID,
        USER_VALID => USER_VALID, USER_INVALID => USER_INVALID, INRANGE => IN_RANGE,
        OUTOFRANGE => OUT_OF_RANGE, UNVISITED => LINK, VISITED => VISITED, URLTARGET => TARGET,
        DEFAULT => DEFAULT, DEFINED => DEFINED, FULLSCREEN => FULLSCREEN, MODAL => MODAL,
        POPOVER_OPEN => POPOVER_OPEN, OPEN => OPEN, PLACEHOLDER_SHOWN => PLACEHOLDER_SHOWN,
        AUTOFILL => AUTOFILL,
    )
}

#[cfg(test)]
mod tests;
