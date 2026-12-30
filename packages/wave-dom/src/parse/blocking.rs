// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Which style sheets still loading block a script or the first paint.

use html5ever::local_name;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{Document, NodeId};

/// Pending style sheet loads and the elements the parser created.
#[derive(Default)]
pub(crate) struct BlockingSheets {
    parser_inserted: FxHashSet<NodeId>,
    pending: FxHashMap<NodeId, PendingSheet>,
}

#[derive(Clone, Copy, Default)]
struct PendingSheet {
    loads: u32,
    parser_inserted: bool,
    render_blocking: bool,
    critical: bool,
}

impl Document {
    /// Remember that the parser created `node`, which the DOM did not.
    pub fn note_parser_inserted(&mut self, node: NodeId) {
        let sheets = &mut self.rare_doc_mut().blocking_sheets;
        sheets.parser_inserted.insert(node);
    }

    /// Record one in-flight style sheet load for `node`, a link or a style import.
    pub fn begin_pending_stylesheet(&mut self, node: NodeId) {
        if !self.is_in_document(node) || !self.wants_stylesheet(node) {
            return;
        }
        let critical = self.stylesheet_is_critical(node);
        let render_blocking = self.blocks_render(node);
        let parser_inserted = self
            .rare_doc
            .as_deref()
            .is_some_and(|rare| rare.blocking_sheets.parser_inserted.contains(&node));
        let entry = self
            .rare_doc_mut()
            .blocking_sheets
            .pending
            .entry(node)
            .or_default();
        entry.loads = entry.loads.saturating_add(1);
        entry.parser_inserted = parser_inserted;
        entry.render_blocking = render_blocking;
        entry.critical = critical;
    }

    /// Record that one style sheet load for `node` finished or failed.
    pub fn settle_pending_stylesheet(&mut self, node: NodeId) {
        let Some(rare) = self.rare_doc.as_mut() else {
            return;
        };
        let Some(entry) = rare.blocking_sheets.pending.get_mut(&node) else {
            return;
        };
        entry.loads = entry.loads.saturating_sub(1);
        if entry.loads == 0 {
            rare.blocking_sheets.pending.remove(&node);
        }
    }

    /// Whether the page may paint now: it has a body and no render-blocking sheet is pending.
    pub fn may_paint_now(&self) -> bool {
        if !self.has_body_element() {
            return false;
        }
        let Some(rare) = self.rare_doc.as_deref() else {
            return true;
        };
        !rare.blocking_sheets.pending.iter().any(|(&node, entry)| {
            entry.loads > 0
                && entry.critical
                && self.is_in_document(node)
                && self.blocks_paint(node, entry)
        })
    }

    /// Whether `script` waits for a render-blocking sheet that precedes it.
    pub fn is_script_blocked_by_pending_stylesheet(&self, script: NodeId) -> bool {
        if !self.is_html_tag(script, &local_name!("script")) || !self.is_in_document(script) {
            return false;
        }
        let Some(rare) = self.rare_doc.as_deref() else {
            return false;
        };
        rare.blocking_sheets.pending.iter().any(|(&node, entry)| {
            entry.loads > 0
                && entry.critical
                && entry.parser_inserted
                && self.is_in_document(node)
                && self.node_precedes(node, script)
        })
    }

    fn blocks_paint(&self, node: NodeId, entry: &PendingSheet) -> bool {
        let in_head = self.is_in_head(node);
        if entry.render_blocking {
            return in_head || entry.parser_inserted;
        }
        entry.parser_inserted && in_head
    }

    fn wants_stylesheet(&self, node: NodeId) -> bool {
        if self.is_html_tag(node, &local_name!("link")) {
            if self.attr(node, &local_name!("disabled")).is_some() {
                return false;
            }
            return self.attr(node, &local_name!("rel")).is_some_and(|rel| {
                rel.split_ascii_whitespace()
                    .any(|token| token.eq_ignore_ascii_case("stylesheet"))
            });
        }
        self.is_html_tag(node, &local_name!("style"))
            && self.attr(node, &local_name!("type")).is_none_or(|value| {
                let value = value.trim();
                value.is_empty() || value.eq_ignore_ascii_case("text/css")
            })
    }

    fn stylesheet_is_critical(&mut self, node: NodeId) -> bool {
        self.media_matches(self.attr(node, &local_name!("media"))) && !self.starts_disabled(node)
    }

    fn blocks_render(&self, node: NodeId) -> bool {
        let value = self.attr(node, &local_name!("blocking")).unwrap_or("");
        value
            .split_ascii_whitespace()
            .any(|token| token.eq_ignore_ascii_case("render"))
    }

    fn has_body_element(&self) -> bool {
        self.iter_nodes().any(|(node, _)| {
            self.is_html_tag(node, &local_name!("body")) && self.is_in_document(node)
        })
    }

    fn is_in_head(&self, node: NodeId) -> bool {
        let mut current = self.links(node).and_then(|links| links.parent);
        while let Some(id) = current {
            if self.is_html_tag(id, &local_name!("head")) {
                return true;
            }
            current = self.links(id).and_then(|links| links.parent);
        }
        false
    }
}

#[cfg(test)]
mod tests;
