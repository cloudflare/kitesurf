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
mod tests;
