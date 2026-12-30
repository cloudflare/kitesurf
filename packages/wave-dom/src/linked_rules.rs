// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The rules of a `<link>` or `<style>` sheet that a script edited, handed over on the first edit.

use std::borrow::Cow;

use markup5ever::local_name;
use url::Url;

use crate::style_elements::is_style_element;
use crate::{AuthorSheetEntry, Document, NodeId};

/// The rules that replaced a sheet's text; `text` is the `<style>` text when they arrived.
pub(crate) struct EditedRules {
    pub rules: Vec<String>,
    pub text: Option<String>,
}

/// What the sheet of a `<style>`, or of an edited `<link>`, is parsed from. The URLs of a linked
/// sheet are relative to its own address, so only that one has a base.
pub(crate) struct SheetSource<'a> {
    pub css: Cow<'a, str>,
    pub media: Option<String>,
    pub base: Option<Url>,
}

impl Document {
    pub(crate) fn linked_sheet(&self, node: NodeId) -> Option<&AuthorSheetEntry> {
        let mut entries = self.author_stylesheets.iter();
        entries.find(|entry| entry.owner == Some(node) && entry.load != 0)
    }

    /// The number of the load that the sheet of the link `node` came from, 0 while it has none.
    /// Rules that the page read from one load must not replace those of a later one.
    pub fn linked_sheet_load(&self, node: NodeId) -> u32 {
        self.linked_sheet(node).map_or(0, |entry| entry.load)
    }

    /// A number that changes whenever the sheet of `node` leaves the cascade and is built again.
    pub fn style_sheet_generation(&self, node: NodeId) -> u32 {
        self.rare_doc
            .as_ref()
            .and_then(|rare| rare.style_sheet_generations.get(&node))
            .copied()
            .unwrap_or(0)
    }

    /// Note that the page must build a new sheet object for `node`.
    pub(crate) fn bump_style_sheet_generation(&mut self, node: NodeId) {
        let rare = self.rare_doc_mut();
        let generation = rare.style_sheet_generations.entry(node).or_default();
        *generation = generation.wrapping_add(1);
    }

    /// Give the sheet of `node` other rules, one text for each; false if a link has no sheet.
    pub fn set_linked_rules(&mut self, node: NodeId, rules: Vec<String>) -> bool {
        let is_style = is_style_element(self, node);
        if self.linked_sheet(node).is_none() && !is_style {
            return false;
        }
        let text = is_style.then(|| self.collect_element_text(node).into_owned());
        self.rare_doc_mut()
            .edited_links
            .insert(node, EditedRules { rules, text });
        self.note_edited_link(node);
        true
    }

    /// Put `rule` in the place of `removed` rules from `index` on. Returns false before the first
    /// edit and after a load, when the rules are not here and the caller has to set them all.
    pub fn splice_linked_rule(
        &mut self,
        node: NodeId,
        index: usize,
        removed: usize,
        rule: Option<String>,
    ) -> bool {
        self.drop_stale_style_edits(node);
        let rare = self.rare_doc.as_mut();
        let Some(edited) = rare.and_then(|rare| rare.edited_links.get_mut(&node)) else {
            return false;
        };
        let end = index.saturating_add(removed);
        if end > edited.rules.len() {
            return false;
        }
        drop(edited.rules.splice(index..end, rule));
        self.note_edited_link(node);
        true
    }

    /// Drop the edited rules of a `<style>` element whose text the page changed since the edit.
    pub(crate) fn drop_stale_style_edits(&mut self, node: NodeId) {
        let stale = {
            let Some(text) = self
                .rare_doc
                .as_ref()
                .and_then(|rare| rare.edited_links.get(&node))
                .and_then(|edited| edited.text.as_deref())
            else {
                return;
            };
            self.collect_element_text(node).as_ref() != text
        };
        if stale {
            if let Some(rare) = self.rare_doc.as_mut() {
                rare.edited_links.remove(&node);
            }
        }
    }

    fn note_edited_link(&mut self, node: NodeId) {
        self.bump_style_text_epoch();
        self.queue_sheet(node);
    }

    pub(crate) fn sheet_source(&self, node: NodeId) -> SheetSource<'_> {
        self.edited_sheet_source(node)
            .unwrap_or_else(|| SheetSource {
                css: self.collect_element_text(node),
                media: self.attr(node, &local_name!("media")).map(str::to_owned),
                base: None,
            })
    }

    fn edited_sheet_source(&self, node: NodeId) -> Option<SheetSource<'_>> {
        let edited = self.rare_doc.as_ref()?.edited_links.get(&node)?;
        if let Some(text) = edited.text.as_deref() {
            if self.collect_element_text(node).as_ref() != text {
                return None;
            }
        }
        let rules = &edited.rules;
        let (media, base) = match self.linked_sheet(node) {
            Some(entry) => {
                let url = self
                    .linked_stylesheet_url(node)
                    .and_then(|url| Url::parse(url).ok());
                (entry.media.clone(), url)
            }
            None => (
                self.attr(node, &local_name!("media")).map(str::to_owned),
                None,
            ),
        };
        Some(SheetSource {
            css: Cow::Owned(rules.join("\n")),
            media,
            base,
        })
    }
}
