// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Style sheets with a title form sets, of which a page uses one. The first set that has a sheet
//! is the preferred one, and alternate sheets are for a script or the user to switch on.

use markup5ever::local_name;
use style::stylesheets::DocumentStyleSheet;

use crate::{Damage, Document, NodeId};

/// What gives the preferred set its name. An alternate sheet never does, nor does a link that is
/// disabled, as it has no sheet.
const NAMES_A_SET: &str =
    "style[title], link[title][href][rel~=stylesheet i]:not([rel~=alternate i], [disabled])";

impl Document {
    /// Whether a new sheet of `node` waits for a script to enable it.
    /// https://drafts.csswg.org/cssom/#add-a-css-style-sheet
    pub fn starts_disabled(&mut self, node: NodeId) -> bool {
        let title = self.sheet_title(node).map(str::to_owned);
        if title.is_none() && !self.is_alternate_link(node) {
            return false;
        }
        // Titles mean nothing in a shadow tree, and a script that enabled a link wants its sheet
        // whatever its set is.
        if self.containing_shadow_root_for(node).is_some() || self.is_enabled_link(node) {
            return false;
        }
        title.is_none() || self.preferred_sheet_set() != title.as_deref()
    }

    /// Note that a link lost its `disabled` attribute. Only that tells a link which a script
    /// enabled from one that nobody touched.
    pub fn note_enabled_link(&mut self, node: NodeId) {
        if self.is_html_tag(node, "link") {
            self.rare_doc_mut().enabled_links.insert(node);
        }
    }

    fn is_enabled_link(&self, node: NodeId) -> bool {
        let rare = self.rare_doc.as_deref();
        rare.is_some_and(|rare| rare.enabled_links.contains(&node))
    }

    fn sheet_title(&self, node: NodeId) -> Option<&str> {
        let title = self.attr(node, &local_name!("title"));
        title.filter(|title| !title.is_empty())
    }

    fn is_alternate_link(&self, node: NodeId) -> bool {
        let rel = self.attr(node, &local_name!("rel")).unwrap_or("");
        let mut tokens = rel.split_ascii_whitespace();
        self.is_html_tag(node, "link")
            && tokens.any(|token| token.eq_ignore_ascii_case("alternate"))
    }

    /// The name of the preferred set. The first sheet with a title decides it for good, so later
    /// ones do not take the page over, wherever they are inserted.
    fn preferred_sheet_set(&mut self) -> Option<&str> {
        let rare = self.rare_doc.as_deref();
        if rare.is_none_or(|rare| rare.preferred_sheet_set.is_none()) {
            let first = self.first_sheet_title();
            self.rare_doc_mut().preferred_sheet_set = first;
        }
        self.rare_doc.as_deref()?.preferred_sheet_set.as_deref()
    }

    fn first_sheet_title(&self) -> Option<String> {
        let nodes = self.query_selector_all(self.root(), NAMES_A_SET).ok()?;
        let title = nodes.into_iter().find_map(|node| self.sheet_title(node))?;
        Some(title.to_owned())
    }

    /// Enable or disable the sheet that `node` has in a shadow tree. Returns false if it has none.
    /// The document does not list these sheets, so each tree is told that its own changed.
    pub(crate) fn set_shadow_sheet_disabled(&mut self, node: NodeId, disabled: bool) -> bool {
        let Some((payload, sheet)) = self.shadow_sheet(node) else {
            return false;
        };
        if !sheet.0.set_disabled(disabled) {
            return true;
        }
        if let Some(data) = self.shadows.get_mut(payload) {
            data.author_styles_dirty = true;
            data.author_stylesheets.force_dirty();
        }
        self.full_restyle_needed = true;
        self.damage
            .insert(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        self.bump_style_epoch();
        true
    }

    pub(crate) fn shadow_sheet(&self, node: NodeId) -> Option<(u32, DocumentStyleSheet)> {
        let shadow = self.containing_shadow_root_for(node)?;
        let payload = self.shadow_payload_idx(shadow)?;
        let mut owners = self.shadows.get(payload)?.sheet_owners.iter();
        let (_, sheet) = owners.find(|(owner, _)| *owner == Some(node))?;
        Some((payload, sheet.clone()))
    }
}
