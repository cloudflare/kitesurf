// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The declarations of a `style` attribute as Sand keeps them for CSSOM. The attribute text
//! stays as it came until a script changes a declaration; then a block replaces it and its
//! text is made when something asks.

use std::borrow::Cow;
use std::sync::{Arc, OnceLock};

use sand::cssom::DeclarationBlock;
use sand::limits::StyleLimits;

/// One edited declaration list and the text made from it when something asks.
#[derive(Debug)]
pub struct EditedStyle {
    block: DeclarationBlock,
    text: OnceLock<String>,
}

/// Counts copies of an edited list, so a test can show a write copies none of it.
#[cfg(test)]
pub(crate) static BLOCK_CLONES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

impl Clone for EditedStyle {
    fn clone(&self) -> Self {
        #[cfg(test)]
        BLOCK_CLONES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self {
            block: self.block.clone(),
            text: OnceLock::new(),
        }
    }
}

/// The `style` attribute of an element: its text before a script edit, or the edited block.
#[derive(Clone, Debug)]
pub enum InlineStyle {
    /// Attribute text that nothing has parsed yet.
    Text(Arc<str>),
    /// Declarations that a script changed, with their text made on demand.
    Edited(Arc<EditedStyle>),
}

impl InlineStyle {
    /// An element whose attribute text nothing has parsed yet.
    pub fn from_text(css: &str) -> Self {
        Self::Text(Arc::from(css))
    }
    /// The attribute text, or the block's text once it was edited, without a copy.
    pub fn text(&self) -> &str {
        match self {
            Self::Text(text) => text,
            Self::Edited(edited) => edited.text.get_or_init(|| edited.block.css_text()),
        }
    }
    /// The canonical cssText of the declarations.
    pub fn css_text(&self, limits: &StyleLimits) -> String {
        match self {
            Self::Text(text) => DeclarationBlock::parse(text, limits).css_text(),
            Self::Edited(_) => self.text().to_owned(),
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
        match self {
            Self::Edited(edited) => {
                let edited = Arc::make_mut(edited);
                if !edited.block.set(name, value, important, limits) {
                    return false;
                }
                edited.text = OnceLock::new();
                true
            }
            Self::Text(source) => {
                let mut block = DeclarationBlock::parse(source, limits);
                if !block.set(name, value, important, limits) {
                    return false;
                }
                self.replace(block);
                true
            }
        }
    }

    /// Remove a property, returning its old value, or nothing when it was absent.
    pub fn remove(&mut self, name: &str, limits: &StyleLimits) -> Option<String> {
        match self {
            Self::Edited(edited) => {
                let edited = Arc::make_mut(edited);
                let old = edited
                    .block
                    .value(name)
                    .map(Cow::into_owned)
                    .unwrap_or_default();
                if !edited.block.remove(name) {
                    return None;
                }
                edited.text = OnceLock::new();
                Some(old)
            }
            Self::Text(source) => {
                let mut block = DeclarationBlock::parse(source, limits);
                let old = block.value(name).map(Cow::into_owned).unwrap_or_default();
                if !block.remove(name) {
                    return None;
                }
                self.replace(block);
                Some(old)
            }
        }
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
        *self = Self::Edited(Arc::new(EditedStyle {
            block,
            text: OnceLock::new(),
        }));
    }

    /// Whether the declarations may resolve a `url()`, whose base is fixed when written.
    pub(crate) fn needs_url_base(&self) -> bool {
        match self {
            Self::Text(text) => needs_eager_parse(text),
            Self::Edited(edited) => (0..edited.block.len()).any(|index| {
                edited.block.item(index).is_some_and(|name| {
                    edited
                        .block
                        .value(name)
                        .is_some_and(|value| needs_eager_parse(&value))
                })
            }),
        }
    }

    fn parsed(&self, limits: &StyleLimits) -> Cow<'_, DeclarationBlock> {
        match self {
            Self::Text(text) => Cow::Owned(DeclarationBlock::parse(text, limits)),
            Self::Edited(edited) => Cow::Borrowed(&edited.block),
        }
    }
}

/// Whether the text may hold a `url()` whose base must be fixed when it is written.
pub(crate) fn needs_eager_parse(style: &str) -> bool {
    let bytes = style.as_bytes();
    if bytes.contains(&b'\\') {
        return true;
    }
    for (i, &b) in bytes.iter().enumerate() {
        let lo = b | 0x20;
        if lo == b'u'
            && bytes
                .get(i + 1..i + 3)
                .is_some_and(|rest| rest.eq_ignore_ascii_case(b"rl"))
        {
            return true;
        }
        if lo == b'i'
            && bytes
                .get(i + 1..i + 5)
                .is_some_and(|rest| rest.eq_ignore_ascii_case(b"mage"))
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests;
