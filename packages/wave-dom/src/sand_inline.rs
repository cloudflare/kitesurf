// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The declarations of a `style` attribute as Sand keeps them for CSSOM. The attribute text
//! stays as it came until a script changes a declaration; then a block replaces it and its
//! text is made when something asks.

use std::borrow::Cow;
use std::sync::OnceLock;

use sand::cssom::DeclarationBlock;
use sand::limits::StyleLimits;

/// The `style` attribute of an element: its text before a script edit, or the edited block.
#[derive(Clone, Debug)]
pub enum InlineStyle {
    /// Attribute text that nothing has parsed yet.
    Text(String),
    /// Declarations that a script changed, with their text made on demand.
    Edited {
        block: DeclarationBlock,
        text: OnceLock<String>,
    },
}

impl InlineStyle {
    /// An element whose attribute text nothing has parsed yet.
    pub fn from_text(css: &str) -> Self {
        Self::Text(css.to_owned())
    }
    /// The attribute text, or the block's text once it was edited, without a copy.
    pub fn text(&self) -> &str {
        match self {
            Self::Text(text) => text,
            Self::Edited { block, text } => text.get_or_init(|| block.css_text()),
        }
    }
    /// The canonical cssText of the declarations.
    pub fn css_text(&self, limits: &StyleLimits) -> String {
        match self {
            Self::Text(text) => DeclarationBlock::parse(text, limits).css_text(),
            Self::Edited { .. } => self.text().to_owned(),
        }
    }

    /// The value of a longhand, custom property or serializable shorthand.
    pub fn value(&self, name: &str, limits: &StyleLimits) -> Option<String> {
        self.parsed(limits).value(name).map(Cow::into_owned)
    }

    /// Whether a longhand, custom property or shorthand is important.
    pub fn is_important(&self, name: &str, limits: &StyleLimits) -> bool {
        self.parsed(limits).is_important(name)
    }

    /// The property name at `index`, or nothing past the end.
    pub fn item(&self, index: usize, limits: &StyleLimits) -> Option<String> {
        self.parsed(limits).item(index).map(str::to_owned)
    }

    /// The number of declarations, with shorthands counted as their longhands.
    pub fn len(&self, limits: &StyleLimits) -> usize {
        self.parsed(limits).len()
    }

    /// Whether the block has no declarations.
    pub fn is_empty(&self, limits: &StyleLimits) -> bool {
        self.parsed(limits).is_empty()
    }

    /// Set one property; false when the value is invalid or changes nothing.
    pub fn set(&mut self, name: &str, value: &str, important: bool, limits: &StyleLimits) -> bool {
        let mut block = self.block(limits);
        let before = block.css_text();
        if !block.set(name, value, important, limits) || block.css_text() == before {
            return false;
        }
        self.replace(block);
        true
    }

    /// Remove a property, returning its old value, or nothing when it was absent.
    pub fn remove(&mut self, name: &str, limits: &StyleLimits) -> Option<String> {
        let mut block = self.block(limits);
        let old = block.value(name).map(Cow::into_owned).unwrap_or_default();
        if !block.remove(name) {
            return None;
        }
        self.replace(block);
        Some(old)
    }

    /// Replace all declarations; false when the text yields the same cssText.
    pub fn set_css_text(&mut self, css: &str, limits: &StyleLimits) -> bool {
        let block = DeclarationBlock::parse(css, limits);
        if block.css_text() == self.css_text(limits) {
            return false;
        }
        self.replace(block);
        true
    }

    fn replace(&mut self, block: DeclarationBlock) {
        *self = Self::Edited {
            block,
            text: OnceLock::new(),
        };
    }

    fn block(&self, limits: &StyleLimits) -> DeclarationBlock {
        match self {
            Self::Text(text) => DeclarationBlock::parse(text, limits),
            Self::Edited { block, .. } => block.clone(),
        }
    }

    fn parsed(&self, limits: &StyleLimits) -> Cow<'_, DeclarationBlock> {
        match self {
            Self::Text(text) => Cow::Owned(DeclarationBlock::parse(text, limits)),
            Self::Edited { block, .. } => Cow::Borrowed(block),
        }
    }
}

#[cfg(test)]
mod tests;
