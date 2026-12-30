// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Finds the rules that a new text of a `<style>` adds or removes. Scripts insert a rule whenever
//! a component first appears, and restyling the whole page for each costs a first layout.

use std::borrow::Cow;
use std::hash::BuildHasher;

use cssparser::{Delimiter, ParseError, Parser, SourceLocation, Token};
use rustc_hash::{FxHashMap, FxHashSet};
use selectors::parser::Selector;
use servo_arc::Arc as ServoArc;
use style::invalidation::stylesheets::RuleChangeKind;
use style::properties::ComputedValues;
use style::selector_parser::{PseudoElement, SelectorImpl};
use style::shared_lock::SharedRwLockReadGuard;
use style::stylesheets::{CssRule, DocumentStyleSheet, Stylesheet, StylesheetContents};
use style::Atom;
use url::Url;

use crate::attr_references::AttrReferences;
use crate::linked_rules::SheetSource;
use crate::selector_features::SelectorFeatures;
use crate::sheets::{has_page_wide_rules, rule_flags, sheet_rule_flags};
use crate::text_buf::{TextBuffer, TextSpan};
use crate::{AuthorSheetEntry, Document, NodeId, BOX_PSEUDOS};

/// What a later change of a `<style>` is compared with. The sheets of most pages never change, so
/// the hashes of those that came with the page are only made for the first change.
#[derive(Clone)]
pub(crate) enum KnownRules {
    Hashed(RuleTexts),
    /// Where the text was at the parse. The buffer only adds to its chunks, so it is still there
    /// after any change, until the buffer is compacted.
    Written(Vec<TextSpan>),
}

impl KnownRules {
    pub(crate) fn hashed(css: &str, sheet: &Stylesheet) -> Option<Self> {
        let guard = sheet.shared_lock.read();
        let contents = sheet.contents.read_with(&guard);
        RuleTexts::of(css, contents, &guard).map(Self::Hashed)
    }
}

/// What tells the rules of a `<style>` apart when its text changes: a hash of the text of each
/// rule, in their order. Keeping the text itself would double what a sheet needs.
#[derive(Clone)]
pub(crate) struct RuleTexts(Vec<u64>);

impl RuleTexts {
    /// Returns `None` when the rules do not line up with the text, as when a compat rule was added
    /// to them. Every change of such a sheet is then a new sheet.
    pub(crate) fn of(
        css: &str,
        contents: &StylesheetContents,
        guard: &SharedRwLockReadGuard,
    ) -> Option<Self> {
        let rules = contents.rules(guard);
        let mut rest = rules.iter().peekable();
        let mut hashes = Vec::new();
        for_each_rule_text(css, |text, at| {
            if rest
                .peek()
                .is_some_and(|rule| location(rule, guard) == Some(at))
            {
                rest.next();
                hashes.push(
                    RuleText {
                        css: text,
                        location: at,
                    }
                    .hash(),
                );
            }
        });
        rest.peek().is_none().then_some(Self(hashes))
    }
}

/// The rules that a changed `<style>` has now, and those of them that came and went. Rules with
/// the same text in the same order are the same objects as before.
pub(crate) struct RuleChange {
    index: usize,
    texts: RuleTexts,
    rules: Vec<CssRule>,
    added: Vec<CssRule>,
    removed: Vec<CssRule>,
    added_features: SelectorFeatures,
    attr_references: AttrReferences,
}

struct RuleText<'a> {
    css: &'a str,
    location: SourceLocation,
}

impl RuleText<'_> {
    /// `FxHasher` has only 32 bits on wasm, and a second seed adds none: texts that collide under
    /// one seed collide under all. Two rules of a large sheet would share such a hash often enough
    /// for some page to keep the wrong one.
    fn hash(&self) -> u64 {
        foldhash::quality::FixedState::default().hash_one(self.css)
    }
}

/// Split a sheet where Stylo's parser does, including the rules that Stylo then rejects. The
/// locations let callers check that both agree.
fn for_each_rule_text<'a>(css: &'a str, mut f: impl FnMut(&'a str, SourceLocation)) {
    #[cfg(test)]
    crate::RULE_SPLITS.set(crate::RULE_SPLITS.get() + 1);
    let mut input = Parser::new(css);
    loop {
        input.skip_whitespace();
        let start = input.state();
        let end = match input.next() {
            Ok(Token::CDO | Token::CDC) => continue,
            Ok(Token::AtKeyword(_)) => Delimiter::Semicolon | Delimiter::CurlyBracketBlock,
            Ok(_) => Delimiter::CurlyBracketBlock,
            Err(_) => return,
        };
        input.reset(&start);
        let _: Result<(), ParseError<()>> = input.parse_until_after(end, |_| Ok(()));
        f(input.slice_from(start.position()), start.source_location());
    }
}

fn split_rules(css: &str) -> Vec<RuleText<'_>> {
    let mut texts = Vec::new();
    for_each_rule_text(css, |css, location| {
        texts.push(RuleText { css, location });
    });
    texts
}

/// Whether the rules of `contents` line up with the texts of `css`, as `RuleTexts::of` needs.
fn rules_line_up(css: &str, contents: &StylesheetContents, guard: &SharedRwLockReadGuard) -> bool {
    let rules = contents.rules(guard);
    let mut rest = rules.iter().peekable();
    for_each_rule_text(css, |_, at| {
        if rest
            .peek()
            .is_some_and(|rule| location(rule, guard) == Some(at))
        {
            rest.next();
        }
    });
    rest.peek().is_none()
}

/// The index in `rules` of the rule that Stylo made of each text, `None` for a text it rejected.
/// The result is `None` if a rule is left over, because then nothing says which text any rule
/// came from.
fn rules_by_text(
    texts: &[RuleText<'_>],
    rules: &[CssRule],
    guard: &SharedRwLockReadGuard,
) -> Option<Vec<Option<usize>>> {
    let mut rest = rules.iter().enumerate().peekable();
    let made = texts
        .iter()
        .map(|text| {
            let own = rest.next_if(|(_, rule)| location(rule, guard) == Some(text.location));
            own.map(|(at, _)| at)
        })
        .collect();
    rest.peek().is_none().then_some(made)
}

fn location(rule: &CssRule, guard: &SharedRwLockReadGuard) -> Option<SourceLocation> {
    Some(match rule {
        CssRule::Style(rule) => rule.read_with(guard).source_location,
        CssRule::Keyframes(rule) => rule.read_with(guard).source_location,
        CssRule::FontFace(rule) => rule.read_with(guard).source_location,
        CssRule::CounterStyle(rule) => rule.read_with(guard).source_location,
        CssRule::Page(rule) => rule.read_with(guard).source_location,
        CssRule::Media(rule) => rule.source_location,
        CssRule::Supports(rule) => rule.source_location,
        CssRule::Container(rule) => rule.source_location,
        CssRule::LayerBlock(rule) => rule.source_location,
        CssRule::LayerStatement(rule) => rule.source_location,
        _ => return None,
    })
}

/// For each new text the old rule with that text, as long as both keep their order. A rule that
/// moved counts as removed and added, since its place in the cascade changed.
fn align(old: &[u64], new: &[u64]) -> Vec<Option<usize>> {
    if old.is_empty() {
        return vec![None; new.len()];
    }
    if new.is_empty() {
        return Vec::new();
    }
    if old == new {
        return (0..new.len()).map(Some).collect();
    }
    let mut positions: FxHashMap<u64, Vec<usize>> = FxHashMap::default();
    for (index, hash) in old.iter().enumerate() {
        positions.entry(*hash).or_default().push(index);
    }
    let mut cursor: FxHashMap<u64, usize> = FxHashMap::default();
    let mut next = 0;
    let mut kept = Vec::with_capacity(new.len());
    for hash in new {
        let found = positions.get(hash).and_then(|indexes| {
            let at = cursor.entry(*hash).or_insert(0);
            while *at < indexes.len() && indexes[*at] < next {
                *at += 1;
            }
            indexes.get(*at).copied()
        });
        next = found.map_or(next, |found| found + 1);
        kept.push(found);
    }
    kept
}

/// Whether Stylo finds every element that `rule` can affect. It has no answer for the other kinds
/// of rules, or one that leaves out what they do to layout.
pub(crate) fn is_judged(rule: &CssRule, guard: &SharedRwLockReadGuard) -> bool {
    is_judged_at(rule, guard, 0)
}

/// Rules nested past this depth are not judged, so a deep tree cannot exhaust the stack.
const MAX_JUDGED_DEPTH: usize = 64;

fn is_judged_at(rule: &CssRule, guard: &SharedRwLockReadGuard, depth: usize) -> bool {
    if depth > MAX_JUDGED_DEPTH {
        return false;
    }
    let is_known = match rule {
        CssRule::Style(rule) => {
            let selectors = &rule.read_with(guard).selectors;
            selectors.slice().iter().all(has_tracked_pseudo)
        }
        CssRule::Media(_)
        | CssRule::Supports(_)
        | CssRule::LayerBlock(_)
        | CssRule::LayerStatement(_)
        | CssRule::NestedDeclarations(_) => true,
        _ => false,
    };
    let children = rule.children(guard);
    is_known
        && children
            .iter()
            .all(|child| is_judged_at(child, guard, depth + 1))
}

/// A restyle compares these pseudo-elements. Boxes and paint look the others up when they need
/// them, or ask once per page whether any rule names them, so a restyle does not reach them.
pub(crate) fn has_tracked_pseudo(selector: &Selector<SelectorImpl>) -> bool {
    match selector.pseudo_elements().as_slice() {
        [] => true,
        [pseudo] => matches!(
            pseudo,
            PseudoElement::Before | PseudoElement::After | PseudoElement::Marker
        ),
        _ => false,
    }
}

impl Document {
    /// The text of a sheet's spans, borrowed when it is a single span.
    fn spans_css<'a>(&'a self, spans: &[TextSpan]) -> Cow<'a, str> {
        match spans {
            [] => Cow::Borrowed(""),
            [span] => Cow::Borrowed(self.text_buf.get(*span)),
            spans => {
                let mut css = String::new();
                for &span in spans {
                    css.push_str(self.text_buf.get(span));
                }
                Cow::Owned(css)
            }
        }
    }

    fn rule_texts<'a>(
        &self,
        entry: &'a AuthorSheetEntry,
        guard: &SharedRwLockReadGuard,
    ) -> Option<Cow<'a, RuleTexts>> {
        let spans = match entry.rule_texts.as_ref()? {
            KnownRules::Hashed(texts) => return Some(Cow::Borrowed(texts)),
            KnownRules::Written(spans) => spans,
        };
        let css = self.spans_css(spans);
        RuleTexts::of(&css, entry.sheet.contents.read_with(guard), guard).map(Cow::Owned)
    }

    /// Move the spans of `KnownRules::Written` to their place in the compacted text buffer. A
    /// sheet whose text is no longer in the document gets its rule hashes instead.
    pub(crate) fn remap_written_rules(
        &mut self,
        old_text: &TextBuffer,
        moved: &FxHashMap<TextSpan, TextSpan>,
        new_text: &mut TextBuffer,
    ) {
        let guard = self.shared_lock.read();
        for index in 0..self.author_stylesheets.len() {
            let spans = match self.author_stylesheets[index].rule_texts.as_ref() {
                Some(KnownRules::Written(spans)) => spans.clone(),
                _ => continue,
            };
            let new_spans: Option<Vec<TextSpan>> =
                spans.iter().map(|span| moved.get(span).copied()).collect();
            if let Some(new_spans) = new_spans {
                for &span in &new_spans {
                    new_text.mark_shared(span);
                }
                self.author_stylesheets[index].rule_texts = Some(KnownRules::Written(new_spans));
                continue;
            }
            let css: String = spans.iter().map(|&span| old_text.get(span)).collect();
            let contents = self.author_stylesheets[index]
                .sheet
                .contents
                .read_with(&guard);
            let texts = RuleTexts::of(&css, contents, &guard);
            self.author_stylesheets[index].rule_texts = texts.map(KnownRules::Hashed);
        }
    }

    /// How `source` changes the rules of the sheet that `node` has. `None` asks for a new
    /// sheet: there is none yet, or its rules would not be read today as they were then.
    pub(crate) fn rule_change(&self, node: NodeId, source: &SheetSource) -> Option<RuleChange> {
        let mut entries = self.author_stylesheets.iter();
        let index = entries.position(|entry| entry.owner == Some(node))?;
        let entry = &self.author_stylesheets[index];
        let base = source.base.as_ref();
        let (old_hashes, old_rules) = {
            let guard = self.shared_lock.read();
            let contents = entry.sheet.contents.read_with(&guard);
            let is_current = !entry.disabled && entry.media == source.media;
            if !is_current || !self.parses_like(contents, base) {
                return None;
            }
            let old = self.rule_texts(entry, &guard)?;
            (old.0.clone(), contents.rules(&guard).to_vec())
        };
        let texts = split_rules(&source.css);
        let hashes: Vec<u64> = texts.iter().map(RuleText::hash).collect();
        let kept = align(&old_hashes, &hashes);
        let unknown = texts.iter().zip(&kept).filter(|(_, kept)| kept.is_none());
        let unknown: Vec<&str> = unknown.map(|(text, _)| text.css).collect();
        let new_css = unknown.join("\n");
        let (made, added_features, attr_references) =
            self.parse_rules(&new_css, unknown.len(), base)?;

        let added = made.iter().flatten().cloned().collect();
        let removed = removed_rules(&old_rules, &kept);
        let mut made = made.into_iter();
        let rules = kept.iter().map(|kept| match kept {
            Some(at) => Some(old_rules[*at].clone()),
            None => made.next().flatten(),
        });
        let valid = hashes.into_iter().zip(rules);
        let (hashes, rules) = valid.filter_map(|(hash, rule)| Some((hash, rule?))).unzip();
        Some(RuleChange {
            index,
            texts: RuleTexts(hashes),
            rules,
            added,
            removed,
            added_features,
            attr_references,
        })
    }

    /// The rule that Stylo makes of each of the `count` rules in `css`, `None` for a rejected one,
    /// what their selectors need and the attributes they read. A namespace would change how the
    /// rest of the sheet is read.
    fn parse_rules(
        &self,
        css: &str,
        count: usize,
        base: Option<&Url>,
    ) -> Option<(Vec<Option<CssRule>>, SelectorFeatures, AttrReferences)> {
        let (sheet, attr_references) = self.build_stylesheet(css, None, base);
        let guard = self.shared_lock.read();
        let contents = sheet.contents.read_with(&guard);
        let made = rules_by_text(&split_rules(css), contents.rules(&guard), &guard)?;
        let is_usable = made.len() == count && self.parses_like(contents, base);
        let rules = contents.rules(&guard);
        let made = made.iter().map(|at| at.map(|at| rules[at].clone()));
        is_usable.then(|| {
            (
                made.collect(),
                self.selector_features(&sheet),
                attr_references,
            )
        })
    }

    fn parses_like(&self, contents: &StylesheetContents, base: Option<&Url>) -> bool {
        let namespaces = &contents.namespaces;
        contents.url_data == self.sheet_url_data(base)
            && contents.quirks_mode == self.quirks_mode
            && namespaces.default.is_none()
            && namespaces.prefixes.is_empty()
    }

    /// Give a sheet its new rules and tell Stylo which ones changed. Nothing happens to the styles
    /// of elements that match kept rules, as those are the same objects.
    pub(crate) fn apply_rule_change(&mut self, change: RuleChange) {
        let is_local = self.is_local_change(&change);
        self.note_attr_references(change.attr_references);
        let has_changed = !change.added.is_empty() || !change.removed.is_empty();
        let added_font_face = {
            let guard = self.shared_lock.read();
            rule_flags(&change.added, &guard).font_face
        };
        let entry = &mut self.author_stylesheets[change.index];
        entry.rule_texts = Some(KnownRules::Hashed(change.texts));
        let sheet = DocumentStyleSheet(entry.sheet.clone());
        if !has_changed {
            return;
        }
        let guard = self.shared_lock.read();
        let has_page_wide = has_page_wide_rules(&change.added, &guard)
            || has_page_wide_rules(&change.removed, &guard);
        let rules = sheet.0.contents.read_with(&guard).rules.clone();
        drop(guard);
        self.clear_inline_style_cache();
        let mut guard = self.shared_lock.write();
        rules.write_with(&mut guard).0 = change.rules;
        drop(guard);
        self.update_selector_features(change.index, change.added_features, &change.removed);
        if change.removed.is_empty() {
            self.author_stylesheets[change.index].has_font_face |= added_font_face;
        } else {
            let flags = sheet_rule_flags(&self.author_stylesheets[change.index].sheet);
            self.author_stylesheets[change.index].has_font_face = flags.font_face;
        }
        self.report_changed_rules(&sheet, &change.added, &change.removed, is_local);
        self.restyle_for_rules(is_local);
        if has_page_wide {
            self.note_rules(true);
        }
    }

    /// Added rules can only turn the flags of a sheet on, and need no look at the other rules. A
    /// removed rule may have been the only one that needed a flag.
    fn update_selector_features(
        &mut self,
        index: usize,
        added: SelectorFeatures,
        removed: &[CssRule],
    ) {
        self.note_end_reach(added);
        let entry = &self.author_stylesheets[index];
        let features = if removed.is_empty() {
            SelectorFeatures {
                has_relative: entry.has_has_selector || added.has_relative,
                has_sibling: entry.has_sibling_selector || added.has_sibling,
                ..added
            }
        } else {
            self.selector_features(&entry.sheet)
        };
        let entry = &mut self.author_stylesheets[index];
        entry.has_has_selector = features.has_relative;
        entry.has_sibling_selector = features.has_sibling;
        self.recompute_selector_features();
    }

    /// Stylo restyles the whole page for any `@keyframes`. Those of a local change animate nothing
    /// yet, so another rule can stand in for them: any one makes Stylo read the sheet again.
    fn report_changed_rules(
        &mut self,
        sheet: &DocumentStyleSheet,
        added: &[CssRule],
        removed: &[CssRule],
        is_local: bool,
    ) {
        let is_keyframes = |rule: &CssRule| matches!(rule, CssRule::Keyframes(_));
        let mut all = added.iter().chain(removed);
        let skips_keyframes = is_local && all.any(|rule| !is_keyframes(rule));
        let guard = self.shared_lock.read();
        for (rules, kind) in [
            (removed, RuleChangeKind::Removal),
            (added, RuleChangeKind::Insertion),
        ] {
            for rule in rules {
                if skips_keyframes && is_keyframes(rule) {
                    continue;
                }
                self.stylist.rule_changed(sheet, rule, &guard, kind, &[]);
            }
        }
    }

    fn is_local_change(&self, change: &RuleChange) -> bool {
        let guard = self.shared_lock.read();
        let rules = change.added.iter().chain(&change.removed);
        self.are_local(rules, &guard)
    }

    /// Whether all that a sheet does when it comes or goes is to restyle the elements that Stylo
    /// finds for its rules.
    pub(crate) fn is_local_sheet(&self, entry: &AuthorSheetEntry) -> bool {
        let guard = self.shared_lock.read();
        let contents = entry.sheet.contents.read_with(&guard);
        if !self.are_local(contents.rules(&guard).iter(), &guard) {
            return false;
        }
        match entry.rule_texts.as_ref() {
            Some(KnownRules::Hashed(_)) => true,
            Some(KnownRules::Written(spans)) => {
                let css = self.spans_css(spans);
                rules_line_up(&css, contents, &guard)
            }
            None => false,
        }
    }

    /// Whether these rules change nothing but the styles of elements that Stylo finds for them.
    /// Layout then learns all it needs from those styles, as after a change of a class.
    fn are_local<'r>(
        &self,
        rules: impl Iterator<Item = &'r CssRule>,
        guard: &SharedRwLockReadGuard,
    ) -> bool {
        if self.full_restyle_needed {
            return false;
        }
        let mut keyframes = FxHashSet::default();
        for rule in rules {
            if let CssRule::Keyframes(rule) = rule {
                keyframes.insert(rule.read_with(guard).name.as_atom().clone());
            } else if !is_judged(rule, guard) {
                return false;
            }
        }
        keyframes.is_empty() || !self.is_any_animated_by(&keyframes)
    }

    /// Whether an element names one of these keyframes. It keeps its style when they change, so
    /// nothing but a restyle of all elements starts or stops the animation.
    fn is_any_animated_by(&self, keyframes: &FxHashSet<Atom>) -> bool {
        let names_them = |style: &ServoArc<ComputedValues>| {
            let mut names = style.get_ui().animation_name_iter();
            names.any(|name| name.as_atom().is_some_and(|name| keyframes.contains(name)))
        };
        let mut elements = self.iter_nodes().filter_map(|(id, _)| self.stylo_data(id));
        elements.any(|wrapper| {
            let data = wrapper.borrow();
            let pseudos = BOX_PSEUDOS
                .iter()
                .filter_map(|pseudo| data.styles.pseudos.get(pseudo));
            let mut styles = data.styles.get_primary().into_iter().chain(pseudos);
            styles.any(names_them)
        })
    }
}

/// `kept` is strictly increasing, so one pass over `old` finds the rules that no text kept.
fn removed_rules(old: &[CssRule], kept: &[Option<usize>]) -> Vec<CssRule> {
    let mut kept = kept.iter().flatten().copied().peekable();
    let removed = old
        .iter()
        .enumerate()
        .filter(|(at, _)| kept.next_if_eq(at).is_none());
    removed.map(|(_, rule)| rule.clone()).collect()
}

#[cfg(test)]
mod tests;
