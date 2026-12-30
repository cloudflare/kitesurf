// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The rules of a loaded `<link>` sheet that a script edited. Nothing keeps the text of a sheet
//! that nobody edits, so the page hands its rules over with the first edit.

use std::borrow::Cow;

use markup5ever::local_name;
use url::Url;

use crate::{AuthorSheetEntry, Document, NodeId};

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
        entries.find(|entry| {
            entry.owner == Some(node) && entry.load != 0 && entry.import_parent.is_none()
        })
    }

    /// The number of the load that the sheet of the link `node` came from, 0 while it has none.
    /// Rules that the page read from one load must not replace those of a later one.
    pub fn linked_sheet_load(&self, node: NodeId) -> u32 {
        self.linked_sheet(node).map_or(0, |entry| entry.load)
    }

    /// Give the sheet of the link `node` other rules, one text for each. Returns false if the link
    /// has no sheet, as when it left the page.
    pub fn set_linked_rules(&mut self, node: NodeId, rules: Vec<String>) -> bool {
        if self.linked_sheet(node).is_none() {
            return false;
        }
        self.rare_doc_mut().edited_links.insert(node, rules);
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
        let rare = self.rare_doc.as_mut();
        let Some(rules) = rare.and_then(|rare| rare.edited_links.get_mut(&node)) else {
            return false;
        };
        let end = index.saturating_add(removed);
        if end > rules.len() {
            return false;
        }
        drop(rules.splice(index..end, rule));
        self.note_edited_link(node);
        true
    }

    fn note_edited_link(&mut self, node: NodeId) {
        self.bump_style_text_epoch();
        self.queue_sheet(node);
    }

    pub(crate) fn sheet_source(&self, node: NodeId) -> SheetSource<'_> {
        self.edited_link_source(node)
            .unwrap_or_else(|| SheetSource {
                css: self.collect_element_text(node),
                media: self.attr(node, &local_name!("media")).map(str::to_owned),
                base: None,
            })
    }

    fn edited_link_source(&self, node: NodeId) -> Option<SheetSource<'_>> {
        let rules = self.rare_doc.as_ref()?.edited_links.get(&node)?;
        let url = self.linked_stylesheet_url(node);
        Some(SheetSource {
            css: Cow::Owned(rules.join("\n")),
            media: self.linked_sheet(node)?.media.clone(),
            base: url.and_then(|url| Url::parse(url).ok()),
        })
    }
}
