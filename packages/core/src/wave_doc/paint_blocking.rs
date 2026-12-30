// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Whether a document that is still parsed may paint, and whether a script waits for a sheet.

use html5ever::local_name;
use wave_dom::{Document, NodeId};

use super::WaveDoc;

impl WaveDoc {
    /// Whether the page may be painted now: it has a body and no render-blocking head sheet is
    /// still loading.
    pub fn may_paint_now(&self) -> bool {
        if !self.has_body_element() {
            return false;
        }
        !self.pending_links_before(None)
    }

    /// Whether `script` waits for a render-blocking sheet that precedes it in the document.
    pub fn is_script_blocked_by_pending_stylesheet(&self, script: NodeId) -> bool {
        let is_script = self.dom.is_html_tag(script, &local_name!("script"));
        if !is_script || !self.dom.is_in_document(script) {
            return false;
        }
        self.pending_links_before(Some(script))
    }

    /// Whether a critical sheet is pending in the head, or before `script` when given.
    fn pending_links_before(&self, script: Option<NodeId>) -> bool {
        self.pending_link_stylesheets
            .iter()
            .any(|(&node, &(_, critical))| {
                if !critical || !self.dom.is_in_document(node) {
                    return false;
                }
                match script {
                    Some(script) => node_precedes(&self.dom, node, script),
                    None => self.is_in_head(node),
                }
            })
    }

    fn has_body_element(&self) -> bool {
        let dom = &self.dom;
        dom.iter_nodes().any(|(node, _)| {
            dom.is_html_tag(node, &local_name!("body")) && dom.is_in_document(node)
        })
    }

    fn is_in_head(&self, node: NodeId) -> bool {
        let mut current = self.dom.links(node).and_then(|links| links.parent);
        while let Some(id) = current {
            if self.dom.is_html_tag(id, &local_name!("head")) {
                return true;
            }
            current = self.dom.links(id).and_then(|links| links.parent);
        }
        false
    }
}

fn ancestor_path(doc: &Document, node: NodeId) -> Vec<NodeId> {
    let mut path = Vec::new();
    let mut current = Some(node);
    while let Some(id) = current {
        path.push(id);
        current = doc.links(id).and_then(|links| links.parent);
    }
    path.reverse();
    path
}

/// Whether `first` comes before `second` in tree order.
fn node_precedes(doc: &Document, first: NodeId, second: NodeId) -> bool {
    if first == second {
        return false;
    }
    let path_a = ancestor_path(doc, first);
    let path_b = ancestor_path(doc, second);
    let common = path_a
        .iter()
        .zip(path_b.iter())
        .take_while(|(a, b)| a == b)
        .count();
    if common == 0 {
        return false;
    }
    if common == path_a.len() || common == path_b.len() {
        return path_a.len() < path_b.len();
    }
    let parent = path_a[common - 1];
    let child_a = path_a[common];
    let child_b = path_b[common];
    let mut child = doc.links(parent).and_then(|links| links.first_child());
    while let Some(id) = child {
        if id == child_a {
            return true;
        }
        if id == child_b {
            return false;
        }
        child = doc.links(id).and_then(|links| links.next_sibling);
    }
    false
}
