//! `innerHTML` parsing and serialization entry points.
use crate::Document;
use crate::flat_tree;
use crate::parse;
use crate::serialize;
use crate::{Damage, LocalName, NamespaceId, NodeId, NodeKind};
use markup5ever::local_name;

impl Document {
    /// Parse `html` into `node`, using the document's scripting flag.
    pub fn set_inner_html(&mut self, node: NodeId, html: &str) -> bool {
        let scripting = self.scripting();
        self.set_inner_html_with_scripting(node, html, scripting)
    }

    /// Parse `html` into `node` with an explicit scripting flag.
    pub fn set_inner_html_with_scripting(
        &mut self,
        node: NodeId,
        html: &str,
        scripting: bool,
    ) -> bool {
        let Some((context_local, context_ns, target)) = self.inner_html_context(node) else {
            return false;
        };
        while let Some(child) = self.links(target).and_then(|links| links.first_child()) {
            self.remove_node(child);
        }
        parse::parse_fragment_into(self, target, html, context_local, context_ns, scripting);
        self.mark_node_dirty(target, true, true);
        self.mark_style_change_at(target);
        if self.is_in_document(target) {
            self.mark_preserve_damage();
            self.damage.insert(Damage::ALL);
        } else {
            self.damage.insert(Damage::TEXT);
        }
        true
    }

    fn inner_html_context(&self, node: NodeId) -> Option<(LocalName, NamespaceId, NodeId)> {
        let links = self.links(node)?;
        match links.kind {
            NodeKind::Element => {
                let el = self.element(node)?;
                let local = self.tag_name(el).clone();
                let ns = el.ns();
                let target = if el.ns().is_html() && *self.tag_name(el) == local_name!("template") {
                    el.template_contents().unwrap_or(node)
                } else {
                    node
                };
                Some((local, ns, target))
            }
            NodeKind::ShadowRoot => {
                let host = self.shadow_root_data(node)?.host;
                let el = self.element(host)?;
                Some((self.tag_name(el).clone(), el.ns(), node))
            }
            NodeKind::Document => Some((LocalName::from("body"), NamespaceId::Html, node)),
            _ => None,
        }
    }

    /// Serialize `node` and its descendants as HTML.
    pub fn outer_html(&self, node: NodeId) -> String {
        serialize::serialize_outer_html(self, node)
    }

    /// Serialize `node`'s children as HTML.
    pub fn inner_html(&self, node: NodeId) -> String {
        serialize::serialize_inner_html(self, node)
    }

    /// Collect concatenated text content under `node`.
    pub fn text_content(&self, node: NodeId) -> String {
        flat_tree::text_content(self, node)
    }
}
