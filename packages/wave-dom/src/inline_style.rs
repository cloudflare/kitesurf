// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The declarations of a `style` attribute as a script changes them, and the text that follows. The
//! cascade reads only the declarations, so the text can wait until something asks.

use std::fmt;
use std::mem::size_of;
use std::sync::OnceLock;

use markup5ever::{local_name, LocalName};
use servo_arc::Arc as ServoArc;
use style::properties::PropertyDeclarationBlock;
use style::shared_lock::{Locked, SharedRwLock};
use style::stylesheets::UrlExtraData;

use crate::text_buf::TextSpan;
use crate::{attr_damage, AttrEntry, AttrPool, Document, NamespaceId, NodeId};

type Block = ServoArc<Locked<PropertyDeclarationBlock>>;

/// The value of a `style` attribute whose declarations a script changed. Scripts do that on every
/// frame, and hardly anything reads the text in between.
#[derive(Clone)]
pub(crate) struct DeferredText {
    block: Block,
    lock: SharedRwLock,
    text: OnceLock<String>,
}

impl DeferredText {
    fn new(block: Block, lock: SharedRwLock) -> Self {
        let text = OnceLock::new();
        Self { block, lock, text }
    }

    pub(crate) fn text(&self) -> &str {
        self.text.get_or_init(|| {
            let guard = self.lock.read();
            let mut text = String::new();
            let _ = self.block.read_with(&guard).to_css(&mut text);
            text
        })
    }
}

impl fmt::Debug for DeferredText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("DeferredText")
            .field(&self.text.get())
            .finish()
    }
}

fn is_style(pool: &AttrPool, attr: &AttrEntry) -> bool {
    attr.name.ns() == NamespaceId::None && pool.names.name(attr.name) == &local_name!("style")
}

impl Document {
    /// What `read` finds in the declarations of the `style` attribute, if `node` has one. A new
    /// text is parsed for it, which the next cascade then does not have to do.
    pub fn read_inline_style<R>(
        &mut self,
        node: NodeId,
        read: impl FnOnce(&PropertyDeclarationBlock) -> R,
    ) -> Option<R> {
        self.flush_pending_inline_style(node);
        let block = self.element(node)?.inline_style()?;
        let guard = self.shared_lock.read();
        Some(read(block.read_with(&guard)))
    }

    /// Replace the declarations of the `style` attribute by what `change` makes of them, or leave
    /// all as it is if that is nothing. `change` also gets the base for URLs in new values.
    pub fn change_inline_style(
        &mut self,
        node: NodeId,
        change: impl FnOnce(
            &PropertyDeclarationBlock,
            &UrlExtraData,
        ) -> Option<PropertyDeclarationBlock>,
    ) -> bool {
        if self.element(node).is_none() {
            return false;
        }
        self.flush_pending_inline_style(node);
        let changed = {
            let guard = self.shared_lock.read();
            let current = self.element(node).and_then(|el| el.inline_style());
            match current {
                Some(block) => change(block.read_with(&guard), &self.url_extra_data),
                None => {
                    let empty = PropertyDeclarationBlock::new();
                    change(&empty, &self.url_extra_data)
                }
            }
        };
        let Some(block) = changed else {
            return false;
        };
        self.write_inline_style(node, block);
        true
    }

    /// Does for a new block what `set_attr` does for a new text, without making the text. Of the
    /// steps there, only those that a `style` attribute can need are here.
    fn write_inline_style(&mut self, node: NodeId, block: PropertyDeclarationBlock) {
        let style = local_name!("style");
        let block = ServoArc::new(self.shared_lock.wrap(block));
        if self.has_attribute_selector(&style) {
            // Invalidation matches the selectors against the old text and the new one, so here
            // both are needed.
            let text = {
                let guard = self.shared_lock.read();
                let mut text = String::new();
                let _ = block.read_with(&guard).to_css(&mut text);
                text
            };
            self.set_attr(node, style, NamespaceId::None, None, &text);
            if let Some(el) = self.element_mut(node) {
                el.set_inline_style(Some(block));
            }
            return;
        }
        let text = DeferredText::new(block.clone(), self.shared_lock.clone());
        let is_precise = self
            .snapshot_fallback_reason(node, Some(&style), NamespaceId::None, None, None)
            .is_none();
        let affects_generated_content =
            self.attr_affects_generated_content(node, &style, NamespaceId::None);
        self.store_inline_style(node, block, text);
        self.mark_node_dirty(node, true, true);
        if !is_precise {
            self.mark_style_change_at(node);
        }
        if affects_generated_content {
            self.mark_preserve_damage();
        }
        self.damage
            .insert(attr_damage(false, affects_generated_content));
        self.compact_grown_attr_pools();
    }

    /// Whether a selector reads the attribute. Those of a shadow tree also match its host and what
    /// its slots take, so all trees count.
    pub(crate) fn has_attribute_selector(&self, local: &LocalName) -> bool {
        let local = style::LocalName::cast(local);
        let mut origins = self.stylist.iter_origins();
        let shadows = 0..self.shadows.len() as u32;
        let mut shadows = shadows.filter_map(|index| self.shadows.get(index));
        origins.any(|(data, _)| data.might_have_attribute_dependency(local))
            || shadows.any(|data| data.cascade_data.might_have_attribute_dependency(local))
    }

    fn store_inline_style(&mut self, node: NodeId, block: Block, text: DeferredText) {
        let Some(index) = self.element_payload_idx(node) else {
            return;
        };
        let position = self.elements.get(index).and_then(|el| {
            let start = el.attr_start as usize;
            let end = start + el.attr_len() as usize;
            self.attr_pool
                .attrs
                .get(start..end)?
                .iter()
                .position(|attr| is_style(&self.attr_pool, attr))
        });
        let position = match position {
            Some(position) => position,
            None => {
                let style = local_name!("style");
                let (pool, strings) = (&mut self.attr_pool, &mut self.strings);
                let Some(el) = self.elements.get_mut(index) else {
                    return;
                };
                el.set_attr(pool, strings, style, NamespaceId::None, None, "");
                let start = el.attr_start as usize;
                let end = start + el.attr_len() as usize;
                let pool_ref: &AttrPool = pool;
                let Some(position) = pool_ref
                    .attrs
                    .get(start..end)
                    .and_then(|attrs| attrs.iter().position(|attr| is_style(pool_ref, attr)))
                else {
                    return;
                };
                position
            }
        };
        let Some(el) = self.elements.get_mut(index) else {
            return;
        };
        el.set_inline_style(Some(block));
        let start = el.attr_start as usize;
        let end = start + el.attr_len() as usize;
        let stored = self.strings.len();
        let Some(attr) = self
            .attr_pool
            .attrs
            .get_mut(start..end)
            .and_then(|attrs| attrs.get_mut(position))
        else {
            return;
        };
        attr.value = self.strings.defer(attr.value, text);
        if self.strings.len() > stored {
            self.attr_pool.added_bytes += size_of::<TextSpan>();
        }
    }
}

#[cfg(test)]
mod tests {
    use markup5ever::LocalName;
    use style::properties::{PropertyDeclarationBlock, PropertyId};
    use style::stylesheets::UrlExtraData;

    use crate::{Document, NamespaceId, NodeId, ShadowRootMode};

    fn page(html: &str) -> (Document, NodeId) {
        let doc = Document::from_html(html);
        let p = doc
            .query_selector(doc.root(), "p")
            .ok()
            .flatten()
            .expect("p");
        (doc, p)
    }

    /// Takes one property out. A new value would need a parser context, and how values are parsed
    /// is for the tests of the core.
    fn remove(doc: &mut Document, node: NodeId, name: &str) -> bool {
        let id = PropertyId::parse_enabled_for_all_content(name).expect("a property");
        doc.change_inline_style(node, |block, _| {
            let first = block.first_declaration_to_remove(&id)?;
            let mut changed = block.clone();
            changed.remove_property(&id, first);
            Some(changed)
        })
    }

    fn style_text(doc: &Document, node: NodeId) -> Option<&str> {
        doc.attr(node, &LocalName::from("style"))
    }

    fn color(doc: &mut Document, node: NodeId) -> String {
        doc.resolve_styles();
        let style = doc.computed_style(node).expect("style");
        format!("{:?}", style.get_color())
    }

    #[test]
    fn the_text_follows_the_declarations() {
        let (mut doc, p) = page("<p style='color:red;TOP:0;left:0'>x</p>");
        let red = color(&mut doc, p);
        assert!(!remove(&mut doc, p, "width"));
        assert_eq!(style_text(&doc, p), Some("color:red;TOP:0;left:0"));
        assert!(remove(&mut doc, p, "top"));
        assert_eq!(style_text(&doc, p), Some("color: red; left: 0px;"));
        assert_eq!(color(&mut doc, p), red);
        assert!(remove(&mut doc, p, "color"));
        assert_ne!(color(&mut doc, p), red);
        assert!(remove(&mut doc, p, "left"));
        assert_eq!(style_text(&doc, p), Some(""));
    }

    #[test]
    fn repeated_changes_store_one_string_and_a_new_text_forgets_it() {
        let (mut doc, p) = page("<p style='color:red'>x</p>");
        let empty =
            |_: &PropertyDeclarationBlock, _: &UrlExtraData| Some(PropertyDeclarationBlock::new());
        assert!(doc.change_inline_style(p, empty));
        let strings = doc.strings.len();
        for _ in 0..100 {
            assert!(doc.change_inline_style(p, empty));
        }
        assert_eq!(doc.strings.len(), strings);
        assert_eq!(doc.strings.deferred_count(), 1);

        doc.compact_attr_and_string_pools();
        assert_eq!(doc.strings.deferred_count(), 1);
        assert_eq!(style_text(&doc, p), Some(""));

        doc.set_attr(
            p,
            LocalName::from("style"),
            NamespaceId::None,
            None,
            "top:0",
        );
        assert_eq!(doc.strings.deferred_count(), 0);
        assert_eq!(style_text(&doc, p), Some("top:0"));
        assert!(doc.change_inline_style(p, empty));
        doc.remove_attr(p, &LocalName::from("style"), NamespaceId::None);
        assert_eq!(doc.strings.deferred_count(), 0);
        assert!(doc.change_inline_style(p, empty));
        doc.remove_node(p);
        assert_eq!(doc.strings.deferred_count(), 0);
    }

    #[test]
    fn a_selector_that_reads_the_attribute_sees_the_change() {
        let css = "<style>p{color:green}p[style*=left]{color:red!important}</style>";
        let (mut doc, p) = page(&format!("{css}<p style='top:0;left:0'>x</p>"));
        let red = color(&mut doc, p);
        assert!(remove(&mut doc, p, "left"));
        assert_ne!(color(&mut doc, p), red);
        assert_eq!(style_text(&doc, p), Some("top: 0px;"));
    }

    #[test]
    fn a_selector_in_a_shadow_tree_sees_the_change() {
        for rule in [
            ":host([style*=left]) b{color:red}",
            "::slotted([style*=left]){color:red}",
            "b[style*=left]{color:red}",
        ] {
            let mut doc = Document::from_html("<div style='top:0;left:0'><p>x</p></div>");
            let found = ["div", "p"].map(|name| doc.query_selector(doc.root(), name));
            let [host, p] = found.map(|node| node.expect("a selector").expect("an element"));
            let shadow = doc.attach_shadow(host, ShadowRootMode::Open);
            let shadow = shadow.expect("a shadow root");
            doc.add_shadow_stylesheet(shadow, rule);
            let [b, slot] = ["b", "slot"]
                .map(|name| doc.create_element(LocalName::from(name), NamespaceId::Html, None));
            for node in [b, slot] {
                assert!(doc.append_child(shadow, node));
            }
            for node in [p, b] {
                let style = LocalName::from("style");
                assert!(doc.set_attr(node, style, NamespaceId::None, None, "top:0;left:0"));
            }
            let colors = |doc: &mut Document| [b, p].map(|node| color(doc, node));
            let before = colors(&mut doc);
            assert_ne!(before[0], before[1], "{rule}");
            for node in [host, p, b] {
                assert!(remove(&mut doc, node, "left"));
            }
            let after = colors(&mut doc);
            assert_eq!(after[0], after[1], "{rule}");
        }
    }

    #[test]
    fn a_copy_has_its_own_text() {
        let (mut doc, p) = page("<p style='top:0;left:0'>x</p>");
        assert!(remove(&mut doc, p, "left"));
        let copy = doc.deep_clone_node(p);
        assert!(remove(&mut doc, p, "top"));
        assert_eq!(style_text(&doc, copy), Some("top: 0px;"));
        assert_eq!(style_text(&doc, p), Some(""));
    }
}
