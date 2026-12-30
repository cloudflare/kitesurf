// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sheet ownership over one Sand `RuleIndex`. Sand keeps the parsed rules; this keeps the owner
//! node, tree, order key, media text and disabled flag. A sheet that is disabled or whose media
//! does not match holds no slot, so its text stays in one place for a later reparse.

use std::cell::OnceCell;
use std::sync::Arc;

use sand::cascade::rule_index::{Origin, RuleIndex, UrlResolver};
use sand::conditional::{changed_media_selectors_in, eval_media_query_list, eval_supports_condition};
use sand::dom::MediaEnv;
use sand::limits::StyleLimits;
use sand::syntax::{parse_stylesheet, Rule};
use sand::NodeId as SandNodeId;

use crate::NodeId;
use crate::Url;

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
    /// Extra media conditions from the `@import` chain, all of which must match.
    pub media_conditions: &'a [String],
    /// The cascade layer that an `@import` condition puts every rule in.
    pub layer: Option<&'a str>,
    /// The `supports()` condition of the `@import` that brought the sheet.
    pub supports: Option<&'a str>,
    /// The importing sheet's entry key, `None` for a sheet of its own.
    pub import_parent: Option<u32>,
    pub disabled: bool,
    pub base: Option<&'a Url>,
}

struct SheetEntry {
    key: u32,
    owner: Option<NodeId>,
    tree: SheetTree,
    order: u64,
    media: Option<String>,
    media_conditions: Vec<String>,
    layer: Option<String>,
    supports: Option<String>,
    import_parent: Option<u32>,
    disabled: bool,
    css: Arc<str>,
    media_rules: OnceCell<Vec<Rule>>,
    base: Option<Url>,
    slot: Option<u16>,
    kept_rules: Vec<u64>,
}

#[derive(Default)]
pub struct SandSheets {
    index: RuleIndex,
    entries: Vec<SheetEntry>,
    next_key: u32,
    next_order: u64,
    limits: StyleLimits,
    quirks: bool,
    ua_sheets: usize,
    ua_slots: Vec<u16>,
    dirty: bool,
    full_restyle: bool,
}

impl SandSheets {
    pub fn new() -> Self {
        Self::default()
    }

    /// Set whether author sheets are parsed in quirks mode.
    pub fn set_quirks(&mut self, quirks: bool) {
        self.quirks = quirks;
    }

    pub fn index(&self) -> &RuleIndex {
        &self.index
    }

    /// Mark the rule index stale, as a change to the sheets does.
    pub fn note_changed(&mut self) {
        self.note_change();
    }

    /// Re-parse every active sheet, as after a quirks mode change.
    pub fn reparse(&mut self, env: &dyn MediaEnv) {
        for idx in 0..self.entries.len() {
            self.deactivate(idx);
        }
        for idx in 0..self.entries.len() {
            self.activate(idx, env);
        }
        self.note_change();
    }

    /// The disabled state of the sheet `node` owns, not one that an import brought.
    pub fn owner_disabled(&self, node: NodeId) -> Option<bool> {
        self.entries
            .iter()
            .find(|entry| entry.owner == Some(node) && entry.import_parent.is_none())
            .map(|entry| entry.disabled)
    }

    /// The document's author sheets in cascade order as their owner and disabled state.
    pub fn document_owners(&self) -> Vec<(Option<NodeId>, bool)> {
        let mut entries: Vec<_> = self
            .entries
            .iter()
            .filter(|entry| entry.tree == SheetTree::Document && entry.import_parent.is_none())
            .collect();
        entries.sort_by_key(|entry| entry.order);
        entries
            .into_iter()
            .map(|entry| (entry.owner, entry.disabled))
            .collect()
    }

    /// Set the disabled state of every sheet `node` owns, imports included.
    pub fn set_owner_disabled(&mut self, node: NodeId, disabled: bool, env: &dyn MediaEnv) -> bool {
        let mut found = false;
        for idx in 0..self.entries.len() {
            if self.entries[idx].owner != Some(node) {
                continue;
            }
            found = true;
            if self.entries[idx].disabled != disabled {
                self.entries[idx].disabled = disabled;
                self.sync_slot(idx, env);
            }
        }
        found
    }

    /// Insert a UA sheet in front of the author sheets; it holds no author entry.
    pub fn add_ua_sheet(&mut self, css: Arc<str>, env: &dyn MediaEnv) -> bool {
        let position = self.ua_sheets;
        let slot = self.index.insert_sheet(
            position,
            &css,
            Origin::UserAgent,
            None,
            env,
            &self.limits,
            false,
            None,
        );
        let Some(slot) = slot else {
            return false;
        };
        self.ua_slots.push(slot);
        self.ua_sheets += 1;
        self.note_change();
        true
    }

    /// Remove every UA sheet, as when the document mode or scripting changes.
    pub fn clear_ua_sheets(&mut self) {
        for slot in self.ua_slots.drain(..) {
            self.index.remove_sheet(slot);
        }
        self.ua_sheets = 0;
        self.note_change();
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
            media_conditions: spec.media_conditions.to_vec(),
            layer: spec.layer.map(str::to_owned),
            supports: spec.supports.map(str::to_owned),
            import_parent: spec.import_parent,
            disabled: spec.disabled,
            css: spec.css,
            media_rules: OnceCell::new(),
            base: spec.base.cloned(),
            slot: None,
            kept_rules: Vec::new(),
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
        self.entries[idx].media_rules = OnceCell::new();
        let Some(slot) = self.entries[idx].slot else {
            return true;
        };
        let before = self.index.rules.len();
        let ok = self.index.append_rules(slot, css, env, &self.limits);
        self.entries[idx]
            .kept_rules
            .extend(self.index.rule_fingerprints(before, self.index.rules.len()));
        self.note_change();
        ok
    }

    pub fn replace_sheet(&mut self, key: SheetKey, css: Arc<str>, env: &dyn MediaEnv) -> bool {
        let Some(idx) = self.index_of(key) else {
            return false;
        };
        self.deactivate(idx);
        self.entries[idx].media_rules = OnceCell::new();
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
        self.entries[idx].media_rules = OnceCell::new();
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
            media_conditions: &[],
            layer: None,
            supports: None,
            import_parent: None,
            disabled: false,
            base: None,
        };
        Some(self.insert_sheet(at, spec, env))
    }

    /// Remove every sheet owned by `node`, as when its element leaves the tree.
    pub fn remove_by_node(&mut self, node: NodeId) -> bool {
        self.remove_owned(node, false)
    }

    /// Remove the sheet `node` owns but keep the sheets its `@import` rules brought.
    pub fn remove_own_sheet_by_node(&mut self, node: NodeId) -> bool {
        self.remove_owned(node, true)
    }

    fn remove_owned(&mut self, node: NodeId, keep_imports: bool) -> bool {
        let mut removed = false;
        let mut idx = 0;
        while idx < self.entries.len() {
            let entry = &self.entries[idx];
            let drop_it =
                entry.owner == Some(node) && !(keep_imports && entry.import_parent.is_some());
            if drop_it {
                self.deactivate(idx);
                self.entries.remove(idx);
                removed = true;
            } else {
                idx += 1;
            }
        }
        if removed {
            self.note_change();
        }
        removed
    }

    /// The document's author sheets in cascade order, as their CSS text.
    pub fn author_stylesheets(&self) -> impl Iterator<Item = &str> {
        let mut entries: Vec<_> = self
            .entries
            .iter()
            .filter(|entry| entry.tree == SheetTree::Document)
            .collect();
        entries.sort_by_key(|entry| entry.order);
        entries.into_iter().map(|entry| entry.css.as_ref())
    }

    /// The selectors of the rules that a media change flips, or `None` if it needs a full restyle.
    pub fn changed_media_selectors(
        &self,
        old: &dyn MediaEnv,
        new: &dyn MediaEnv,
    ) -> Option<Vec<String>> {
        let mut out = Vec::new();
        for entry in &self.entries {
            if entry.disabled || entry.tree != SheetTree::Document {
                continue;
            }
            if entry
                .supports
                .as_deref()
                .is_some_and(|text| !eval_supports_condition(text, &self.limits))
            {
                continue;
            }
            let matches = |env: &dyn MediaEnv| {
                entry
                    .media
                    .as_deref()
                    .is_none_or(|text| eval_media_query_list(text, &env, &self.limits))
                    && entry
                        .media_conditions
                        .iter()
                        .all(|text| eval_media_query_list(text, &env, &self.limits))
            };
            let (was, is) = (matches(old), matches(new));
            let keep_all = entry.media.is_some() || !entry.media_conditions.is_empty();
            let rules = entry
                .media_rules
                .get_or_init(|| parse_media_rules(&entry.css, &self.limits, keep_all));
            let flipped =
                changed_media_selectors_in(rules, &entry.css, old, new, was, is, &self.limits)?;
            out.extend(flipped);
        }
        Some(out)
    }
    /// Re-evaluate media for a new environment; reports whether any sheet's rules changed.
    pub fn media_changed(&mut self, env: &dyn MediaEnv) -> bool {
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
            let old = std::mem::take(&mut self.entries[idx].kept_rules);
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

    /// Re-evaluate media for a new viewport; reports whether any sheet's result changed.
    pub fn viewport_changed(&mut self, env: &dyn MediaEnv) -> bool {
        self.media_changed(env)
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
                .supports
                .as_deref()
                .is_none_or(|text| eval_supports_condition(text, &self.limits))
            && entry
                .media
                .as_deref()
                .is_none_or(|text| eval_media_query_list(text, &env, &self.limits))
            && entry
                .media_conditions
                .iter()
                .all(|text| eval_media_query_list(text, &env, &self.limits))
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
        let (order, css, base, layer) = (
            entry.order,
            entry.css.clone(),
            entry.base.clone(),
            entry.layer.clone(),
        );
        let owner = entry.owner.map(|node| SandNodeId(node.index()));
        let position = self.ua_sheets
            + self
                .entries
                .iter()
                .filter(|other| other.slot.is_some() && other.order < order)
                .count();
        let before = self.index.rules.len();
        let resolve = |url: &str| base.as_ref()?.join(url).ok().map(String::from);
        let resolve_url: Option<UrlResolver<'_>> = if base.is_some() {
            let resolver: UrlResolver<'_> = &resolve;
            Some(resolver)
        } else {
            None
        };
        #[cfg(test)]
        crate::SAND_SHEET_PARSES.set(crate::SAND_SHEET_PARSES.get() + 1);
        let slot = self.index.insert_sheet_in_layer(
            position,
            &css,
            Origin::Author,
            owner,
            env,
            &self.limits,
            self.quirks,
            resolve_url,
            layer.as_deref(),
        );
        let fingerprints = self.index.rule_fingerprints(before, self.index.rules.len());
        let entry = &mut self.entries[idx];
        entry.slot = slot;
        entry.kept_rules = if slot.is_some() {
            fingerprints
        } else {
            Vec::new()
        };
        slot.is_some()
    }

    fn deactivate(&mut self, idx: usize) -> bool {
        let Some(slot) = self.entries[idx].slot.take() else {
            return false;
        };
        self.entries[idx].kept_rules.clear();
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

    /// Every entry as tree, owner, disabled, media and import parent, in tree order.
    #[cfg(test)]
    pub(crate) fn entry_views(
        &self,
    ) -> Vec<(SheetTree, Option<NodeId>, bool, Option<String>, Option<u32>)> {
        let mut entries: Vec<&SheetEntry> = self.entries.iter().collect();
        entries.sort_by_key(|entry| entry.order);
        entries
            .into_iter()
            .map(|entry| {
                let (owner, disabled, parent) = (entry.owner, entry.disabled, entry.import_parent);
                (entry.tree, owner, disabled, entry.media.clone(), parent)
            })
            .collect()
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

/// Parses a sheet's rules once for media flips; a flip never parses it again.
fn parse_media_rules(css: &str, limits: &StyleLimits, keep_all: bool) -> Vec<Rule> {
    #[cfg(test)]
    SHEET_PARSES.with(|count| count.set(count.get() + 1));
    let rules = parse_stylesheet(css, limits).rules;
    if keep_all {
        return rules;
    }
    keep_media_rules(rules, css, false)
}

/// Keeps the rules under `@media` with the at rules around them.
fn keep_media_rules(rules: Vec<Rule>, src: &str, inside: bool) -> Vec<Rule> {
    let mut out = Vec::new();
    for mut rule in rules {
        match &mut rule {
            Rule::Style(style) => {
                let nested = std::mem::take(&mut style.nested_rules);
                style.nested_rules = keep_media_rules(nested, src, inside);
                if inside || !style.nested_rules.is_empty() {
                    out.push(rule);
                }
            }
            Rule::At(at) => {
                let name = at.name_span.slice(src).trim().trim_start_matches('@');
                let is_media = name.eq_ignore_ascii_case("media");
                let nested = std::mem::take(&mut at.nested_rules);
                at.nested_rules = keep_media_rules(nested, src, inside || is_media);
                if inside || is_media || !at.nested_rules.is_empty() {
                    out.push(rule);
                }
            }
        }
    }
    out
}

#[cfg(test)]
thread_local! {
    static SHEET_PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn sheet_parse_count() -> usize {
    SHEET_PARSES.with(|count| count.get())
}

#[cfg(test)]
pub(crate) fn reset_sheet_parse_count() {
    SHEET_PARSES.with(|count| count.set(0));
}

pub(crate) mod rule_change;

#[cfg(test)]
mod tests;
pub(crate) mod at_rules;
