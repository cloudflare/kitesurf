// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sheet ownership over one Sand `RuleIndex`. Sand keeps the parsed rules; this keeps the owner
//! node, tree, order key, media text and disabled flag. A sheet that is disabled or whose media
//! does not match holds no slot, so its text stays in one place for a later reparse.

use std::sync::Arc;

use sand::cascade::rule_index::{Origin, RuleIndex};
use sand::conditional::eval_media_query_list;
use sand::dom::MediaEnv;
use sand::limits::StyleLimits;
use sand::NodeId as SandNodeId;

use crate::NodeId;

/// Gap between order keys, so a sheet inserted between two others needs no renumber.
const ORDER_STEP: u64 = 1 << 32;

/// The tree a sheet belongs to: the document or a shadow root.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SheetTree {
    Document,
    Shadow(NodeId),
}

/// Stable handle to one sheet entry; other entries may come and go.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SheetKey(u32);

/// What the caller knows about a sheet when it arrives.
pub struct SheetSpec<'a> {
    pub css: Arc<str>,
    pub owner: Option<NodeId>,
    pub tree: SheetTree,
    pub media: Option<&'a str>,
    pub disabled: bool,
}

struct SheetEntry {
    key: u32,
    owner: Option<NodeId>,
    tree: SheetTree,
    order: u64,
    media: Option<String>,
    disabled: bool,
    css: Arc<str>,
    slot: Option<u16>,
    kept_rules: usize,
}

#[derive(Default)]
pub struct SandSheets {
    index: RuleIndex,
    entries: Vec<SheetEntry>,
    next_key: u32,
    next_order: u64,
    limits: StyleLimits,
    dirty: bool,
    full_restyle: bool,
}

impl SandSheets {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn index(&self) -> &RuleIndex {
        &self.index
    }

    pub fn add_sheet(&mut self, spec: SheetSpec<'_>, env: &dyn MediaEnv) -> SheetKey {
        let at = self.entries.iter().filter(|e| e.tree == spec.tree).count();
        self.insert_sheet(at, spec, env)
    }

    pub fn insert_sheet(&mut self, at: usize, spec: SheetSpec<'_>, env: &dyn MediaEnv) -> SheetKey {
        let order = self.order_for_insert(spec.tree, at);
        let key = self.next_key;
        self.next_key += 1;
        self.entries.push(SheetEntry {
            key,
            owner: spec.owner,
            tree: spec.tree,
            order,
            media: spec.media.map(str::to_owned),
            disabled: spec.disabled,
            css: spec.css,
            slot: None,
            kept_rules: 0,
        });
        self.activate(self.entries.len() - 1, env);
        self.note_change();
        SheetKey(key)
    }

    /// Append CSS to a sheet that is still loading, keeping its place and its text.
    pub fn append_css(&mut self, key: SheetKey, css: &str, env: &dyn MediaEnv) -> bool {
        let Some(idx) = self.index_of(key) else {
            return false;
        };
        let joined: Arc<str> = Arc::from(format!("{}{css}", self.entries[idx].css));
        self.entries[idx].css = joined;
        let Some(slot) = self.entries[idx].slot else {
            return true;
        };
        let before = self.index.rules.len();
        let ok = self.index.append_rules(slot, css, env, &self.limits);
        self.entries[idx].kept_rules += self.index.rules.len() - before;
        self.note_change();
        ok
    }

    pub fn replace_sheet(&mut self, key: SheetKey, css: Arc<str>, env: &dyn MediaEnv) -> bool {
        let Some(idx) = self.index_of(key) else {
            return false;
        };
        self.deactivate(idx);
        self.entries[idx].css = css;
        self.activate(idx, env);
        self.note_change();
        true
    }

    pub fn set_media(&mut self, key: SheetKey, media: Option<&str>, env: &dyn MediaEnv) -> bool {
        let Some(idx) = self.index_of(key) else {
            return false;
        };
        let text = media.map(str::to_owned);
        if self.entries[idx].media == text {
            return true;
        }
        self.entries[idx].media = text;
        self.sync_slot(idx, env);
        true
    }

    pub fn set_disabled(&mut self, key: SheetKey, disabled: bool, env: &dyn MediaEnv) -> bool {
        let Some(idx) = self.index_of(key) else {
            return false;
        };
        if self.entries[idx].disabled == disabled {
            return true;
        }
        self.entries[idx].disabled = disabled;
        self.sync_slot(idx, env);
        true
    }

    pub fn adopt_constructable(&mut self, spec: SheetSpec<'_>, env: &dyn MediaEnv) -> SheetKey {
        self.add_sheet(spec, env)
    }

    /// Share a constructed sheet with another owner or tree, keeping one copy of its text.
    pub fn share_constructable(
        &mut self,
        source: SheetKey,
        at: usize,
        owner: Option<NodeId>,
        tree: SheetTree,
        env: &dyn MediaEnv,
    ) -> Option<SheetKey> {
        let idx = self.index_of(source)?;
        let css = self.entries[idx].css.clone();
        let spec = SheetSpec {
            css,
            owner,
            tree,
            media: None,
            disabled: false,
        };
        Some(self.insert_sheet(at, spec, env))
    }

    /// Remove every sheet owned by `node`, as when its element leaves the tree.
    pub fn remove_by_node(&mut self, node: NodeId) -> bool {
        let mut removed = false;
        while let Some(idx) = self
            .entries
            .iter()
            .position(|entry| entry.owner == Some(node))
        {
            self.deactivate(idx);
            self.entries.swap_remove(idx);
            removed = true;
        }
        if removed {
            self.note_change();
        }
        removed
    }

    /// Re-evaluate media for a new viewport; reports whether any sheet's result changed.
    pub fn viewport_changed(&mut self, env: &dyn MediaEnv) -> bool {
        let mut flipped = false;
        for idx in 0..self.entries.len() {
            let had = self.entries[idx].slot.is_some();
            if self.media_matches(idx, env) != had {
                self.sync_slot(idx, env);
                flipped = true;
                continue;
            }
            if !had {
                continue;
            }
            let old = self.entries[idx].kept_rules;
            self.deactivate(idx);
            self.activate(idx, env);
            if self.entries[idx].kept_rules != old {
                flipped = true;
            }
        }
        if flipped {
            self.note_change();
        }
        flipped
    }

    /// Publish the pending changes once per style pass. Returns whether a full restyle is needed.
    pub fn publish(&mut self) -> bool {
        if self.dirty {
            self.index.publish();
            self.dirty = false;
        }
        std::mem::take(&mut self.full_restyle)
    }

    fn note_change(&mut self) {
        self.dirty = true;
        self.full_restyle = true;
    }

    fn index_of(&self, key: SheetKey) -> Option<usize> {
        self.entries.iter().position(|entry| entry.key == key.0)
    }

    fn media_matches(&self, idx: usize, env: &dyn MediaEnv) -> bool {
        let entry = &self.entries[idx];
        !entry.disabled
            && entry
                .media
                .as_deref()
                .is_none_or(|text| eval_media_query_list(text, &env, &self.limits))
    }

    fn sync_slot(&mut self, idx: usize, env: &dyn MediaEnv) {
        if self.media_matches(idx, env) {
            self.activate(idx, env);
        } else {
            self.deactivate(idx);
        }
        self.note_change();
    }

    fn activate(&mut self, idx: usize, env: &dyn MediaEnv) -> bool {
        if self.entries[idx].slot.is_some() || !self.media_matches(idx, env) {
            return false;
        }
        let entry = &self.entries[idx];
        let (order, css) = (entry.order, entry.css.clone());
        let owner = entry.owner.map(|node| SandNodeId(node.index()));
        let position = self
            .entries
            .iter()
            .filter(|other| other.slot.is_some() && other.order < order)
            .count();
        let before = self.index.rules.len();
        let slot =
            self.index
                .insert_sheet(position, &css, Origin::Author, owner, env, &self.limits);
        let added = self.index.rules.len() - before;
        let entry = &mut self.entries[idx];
        entry.slot = slot;
        entry.kept_rules = if slot.is_some() { added } else { 0 };
        slot.is_some()
    }

    fn deactivate(&mut self, idx: usize) -> bool {
        let Some(slot) = self.entries[idx].slot.take() else {
            return false;
        };
        self.entries[idx].kept_rules = 0;
        let removed = self.index.remove_sheet(slot);
        self.dirty |= removed;
        removed
    }

    /// An order key between the `at - 1` and `at` sheets of `tree`.
    fn order_for_insert(&mut self, tree: SheetTree, at: usize) -> u64 {
        let mut orders: Vec<u64> = self
            .entries
            .iter()
            .filter(|entry| entry.tree == tree)
            .map(|entry| entry.order)
            .collect();
        orders.sort_unstable();
        let low = at.checked_sub(1).and_then(|i| orders.get(i).copied());
        let high = orders.get(at).copied();
        if let Some(high) = high {
            if let Some(low) = low {
                if high - low > 1 {
                    return low + (high - low) / 2;
                }
            } else if high > 1 {
                return high / 2;
            }
            self.renumber();
            return self.order_for_insert(tree, at);
        }
        if let Some(low) = low {
            self.next_order = self.next_order.max(low + ORDER_STEP);
        }
        let order = self.next_order;
        self.next_order += ORDER_STEP;
        order
    }

    fn renumber(&mut self) {
        let mut sorted: Vec<usize> = (0..self.entries.len()).collect();
        sorted.sort_by_key(|&idx| self.entries[idx].order);
        for (rank, idx) in sorted.into_iter().enumerate() {
            self.entries[idx].order = (rank as u64 + 1) * ORDER_STEP;
        }
        self.next_order = (self.entries.len() as u64 + 1) * ORDER_STEP;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sand::dom::DefaultMediaEnv;

    fn env(width: f32) -> DefaultMediaEnv {
        DefaultMediaEnv {
            width,
            ..Default::default()
        }
    }

    fn spec(css: &str) -> SheetSpec<'_> {
        SheetSpec {
            css: Arc::from(css),
            owner: None,
            tree: SheetTree::Document,
            media: None,
            disabled: false,
        }
    }

    fn slot_of(sheets: &SandSheets, key: SheetKey) -> u16 {
        let idx = sheets.index_of(key).expect("sheet");
        sheets.entries[idx].slot.expect("slot")
    }

    #[test]
    fn insert_lands_between_two_sheets_in_tree_order() {
        let media = env(800.0);
        let mut sheets = SandSheets::new();
        let first = sheets.add_sheet(spec("p { color: red }"), &media);
        let last = sheets.add_sheet(spec("p { color: blue }"), &media);
        let mid = sheets.insert_sheet(1, spec("p { color: green }"), &media);
        assert!(sheets.publish());
        let rank = |key| sheets.index.sheet_rank(slot_of(&sheets, key));
        assert!(rank(first) < rank(mid) && rank(mid) < rank(last));
    }

    #[test]
    fn append_and_replace_update_the_index() {
        let media = env(800.0);
        let mut sheets = SandSheets::new();
        let key = sheets.add_sheet(spec("p { color: red }"), &media);
        sheets.publish();
        assert_eq!(sheets.index.rules_for_tag("p").len(), 1);
        assert!(sheets.append_css(key, " div { color: blue }", &media));
        sheets.publish();
        assert_eq!(sheets.index.rules_for_tag("div").len(), 1);
        assert!(sheets.replace_sheet(key, Arc::from("span { color: green }"), &media));
        sheets.publish();
        assert_eq!(sheets.index.rules_for_tag("span").len(), 1);
        assert!(sheets.index.rules_for_tag("p").is_empty());
        assert!(sheets.index.rules_for_tag("div").is_empty());
    }

    #[test]
    fn media_text_disables_and_re_enables() {
        let narrow = env(400.0);
        let mut sheets = SandSheets::new();
        let media = SheetSpec {
            media: Some("(min-width: 600px)"),
            ..spec("p { color: red }")
        };
        let key = sheets.add_sheet(media, &narrow);
        assert_eq!(sheets.index.rules.len(), 0);
        assert!(sheets.set_media(key, None, &narrow));
        sheets.publish();
        assert_eq!(sheets.index.rules.len(), 1);
        assert!(sheets.set_disabled(key, true, &narrow));
        sheets.publish();
        assert_eq!(sheets.index.rules.len(), 0);
        assert!(sheets.set_disabled(key, false, &narrow));
        sheets.publish();
        assert_eq!(sheets.index.rules.len(), 1);
    }

    #[test]
    fn viewport_change_reparses_media_rules() {
        let narrow = env(400.0);
        let wide = env(900.0);
        let mut sheets = SandSheets::new();
        let css = "@media (min-width: 600px) { p { color: red } }";
        sheets.add_sheet(spec(css), &narrow);
        sheets.publish();
        assert_eq!(sheets.index.rules.len(), 0);
        assert!(sheets.viewport_changed(&wide));
        sheets.publish();
        assert_eq!(sheets.index.rules.len(), 1);
        assert!(!sheets.viewport_changed(&wide));
    }

    #[test]
    fn shadow_sheets_share_text_and_go_with_their_owner() {
        let media = env(800.0);
        let host = NodeId::from_index(1).expect("node");
        let shadow = SheetTree::Shadow(host);
        let mut sheets = SandSheets::new();
        let doc = sheets.adopt_constructable(spec("p { color: red }"), &media);
        let owned = SheetSpec {
            owner: Some(host),
            tree: shadow,
            ..spec("p { color: blue }")
        };
        let inner = sheets.add_sheet(owned, &media);
        let shared = sheets
            .share_constructable(doc, 0, Some(host), shadow, &media)
            .expect("shared");
        let idx = |key| sheets.index_of(key).expect("sheet");
        let css = |key| sheets.entries[idx(key)].css.clone();
        assert!(Arc::ptr_eq(&css(doc), &css(shared)));
        assert_eq!(sheets.entries[idx(inner)].tree, shadow);
        assert!(sheets.remove_by_node(host));
        assert!(sheets.index_of(inner).is_none() && sheets.index_of(shared).is_none());
        assert!(sheets.index_of(doc).is_some());
    }
}
