// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The declarations of a `style` attribute as a script changes them, and the text that follows.
//! Sand's declarations are the stored value; the attribute text and Stylo's block wait.

use std::fmt;
use std::mem::size_of;

use markup5ever::{local_name, LocalName};
use servo_arc::{Arc as ServoArc, ArcBorrow};
use style::properties::declaration_block::parse_style_attribute;
use style::properties::PropertyDeclarationBlock;
use style::shared_lock::Locked;
use style::stylesheets::CssRuleType;

use crate::element::EL_HAS_STYLE_ATTR;
use crate::sand_inline::{needs_eager_parse, InlineStyle};
use crate::text_buf::{InternedStr, TextSpan};
use crate::{attr_damage, AttrEntry, AttrPool, Document, NamespaceId, NodeId, Url};

/// The text of a `style` attribute whose declarations a script changed. Scripts do that on every
/// frame, and hardly anything reads the text in between.
#[derive(Clone)]
pub(crate) struct DeferredText(Option<InlineStyle>);

impl DeferredText {
    fn new(style: InlineStyle) -> Self {
        Self(Some(style))
    }

    /// A slot whose element still holds the declarations; reads while a change runs see nothing.
    pub(crate) fn pending() -> Self {
        Self(None)
    }

    pub(crate) fn text(&self) -> &str {
        self.0.as_ref().map_or("", InlineStyle::text)
    }
}

impl fmt::Debug for DeferredText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("DeferredText").field(&self.0).finish()
    }
}

fn is_style(pool: &AttrPool, attr: &AttrEntry) -> bool {
    attr.name.ns() == NamespaceId::None && pool.names.name(attr.name) == &local_name!("style")
}

impl Document {
    /// Make Sand's declarations for a pending inline `style` attribute, if any.
    pub(crate) fn flush_pending_inline_style(&mut self, node: NodeId) {
        let Some(el) = self.element(node) else {
            return;
        };
        if el.flags & EL_HAS_STYLE_ATTR == 0 || el.inline_style().is_some() {
            return;
        }
        let pool = self.attr_pool();
        let css = el
            .attrs(pool)
            .iter()
            .find(|attr| is_style(pool, attr))
            .map(|attr| self.strings.get(attr.value));
        let Some(css) = css else {
            return;
        };
        let style = InlineStyle::from_text(css);
        let eager = needs_eager_parse(css);
        if let Some(el) = self.element_mut(node) {
            el.set_inline_style(Some(style));
        }
        self.fix_inline_base(node, eager);
        if eager {
            let _ = self.stylo_inline_block(node);
        }
    }

    /// What `read` finds in the declarations of the `style` attribute, if `node` has one.
    pub fn read_inline_style<R>(
        &mut self,
        node: NodeId,
        read: impl FnOnce(&InlineStyle) -> R,
    ) -> Option<R> {
        self.flush_pending_inline_style(node);
        let style = self.element(node)?.inline_style()?;
        Some(read(style))
    }

    /// Apply `change` to the declarations of the `style` attribute; false when it changed nothing.
    pub fn change_inline_style(
        &mut self,
        node: NodeId,
        change: impl FnOnce(&mut InlineStyle) -> bool,
    ) -> bool {
        if self.element(node).is_none() {
            return false;
        }
        self.flush_pending_inline_style(node);
        let suspended = self.suspend_inline_deferred(node);
        let changed = match self.element_mut(node) {
            Some(el) if el.inline_style().is_some() => el.change_inline_style(change),
            Some(el) => {
                let mut style = InlineStyle::from_text("");
                if !change(&mut style) {
                    false
                } else {
                    el.set_inline_style(Some(style));
                    true
                }
            }
            None => false,
        };
        if !changed {
            if let Some(id) = suspended {
                if let Some(style) = self.element(node).and_then(|el| el.inline_style()).cloned() {
                    self.strings.restore_deferred(id, DeferredText::new(style));
                }
            }
            return false;
        }
        let Some(style) = self.element(node).and_then(|el| el.inline_style()).cloned() else {
            return false;
        };
        self.write_inline_style(node, style);
        true
    }

    /// Drop the deferred text's hold on the declarations before a change, so it mutates them
    /// in place; a selector that reads the attribute still needs the text.
    fn suspend_inline_deferred(&mut self, node: NodeId) -> Option<InternedStr> {
        if self.has_attribute_selector(&local_name!("style")) {
            return None;
        }
        let id = self.style_attr_value(node)?;
        self.strings.suspend_deferred(id).then_some(id)
    }

    fn style_attr_value(&self, node: NodeId) -> Option<InternedStr> {
        let el = self.element(node)?;
        let pool = self.attr_pool();
        el.attrs(pool)
            .iter()
            .find(|attr| is_style(pool, attr))
            .map(|attr| attr.value)
    }

    /// Remember the base URL for a style that resolves a `url()`, or forget it otherwise.
    fn fix_inline_base(&mut self, node: NodeId, has_url: bool) {
        let base = has_url.then(|| Box::new(self.base_url().clone()));
        let Some(rare) = self.rare_doc.as_mut() else {
            return;
        };
        match base {
            Some(base) => {
                rare.inline_style_bases.insert(node, base);
            }
            None => {
                rare.inline_style_bases.remove(&node);
            }
        }
    }

    /// The base URL fixed when `node`'s inline style with a `url()` was written.
    pub(crate) fn inline_style_base(&self, node: NodeId) -> Option<&Url> {
        self.rare_doc
            .as_deref()?
            .inline_style_bases
            .get(&node)
            .map(|base| &**base)
    }

    /// Record a new value of the `style` attribute: its text waits, and the node is marked dirty.
    fn write_inline_style(&mut self, node: NodeId, style: InlineStyle) {
        let name = local_name!("style");
        let eager = style.needs_url_base();
        if self.has_attribute_selector(&name) {
            // Invalidation matches the selectors against the old text and the new one, so here
            // both are needed.
            let text = style.text().to_owned();
            self.set_attr(node, name, NamespaceId::None, None, &text);
            if let Some(el) = self.element_mut(node) {
                el.set_inline_style(Some(style));
            }
            self.fix_inline_base(node, eager);
            if eager {
                let _ = self.stylo_inline_block(node);
            }
            return;
        }
        let is_precise = self
            .snapshot_fallback_reason(node, Some(&name), NamespaceId::None, None, None)
            .is_none();
        let affects_generated_content =
            self.attr_affects_generated_content(node, &name, NamespaceId::None);
        self.store_inline_style(node, DeferredText::new(style));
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
        self.fix_inline_base(node, eager);
        if eager {
            let _ = self.stylo_inline_block(node);
        }
    }

    /// The block Stylo reads for an element's `style` attribute, parsed from Sand's text once;
    /// cut with Stylo.
    pub(crate) fn stylo_inline_block(
        &self,
        node: NodeId,
    ) -> Option<ArcBorrow<'_, Locked<PropertyDeclarationBlock>>> {
        let el = self.element(node)?;
        let style = el.inline_style()?;
        let cache = &el.rare()?.stylo_inline;
        let block = cache.get_or_init(|| {
            let block = parse_style_attribute(
                style.text(),
                &self.url_extra_data,
                None,
                self.quirks_mode(),
                CssRuleType::Style,
            );
            ServoArc::new(self.shared_lock.wrap(block))
        });
        Some(block.borrow_arc())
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

    fn store_inline_style(&mut self, node: NodeId, text: DeferredText) {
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
mod tests;
