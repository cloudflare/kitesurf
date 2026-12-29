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
mod tests {
    use super::InlineStyle;
    use sand::limits::StyleLimits;
    use style::context::QuirksMode;
    use style::properties::declaration_block::{parse_style_attribute, Importance};
    use style::properties::PropertyId;
    use style::stylesheets::{CssRuleType, UrlExtraData};
    use url::Url;
    #[derive(Clone, Copy, Debug)]
    enum Edit {
        Set(&'static str, &'static str, bool),
        Remove(&'static str),
        Text(&'static str),
    }
    fn parse(css: &str, url: &UrlExtraData) -> style::properties::PropertyDeclarationBlock {
        parse_style_attribute(css, url, None, QuirksMode::NoQuirks, CssRuleType::Style)
    }
    fn stylo_css(css: &str, edit: Edit, url: &UrlExtraData) -> String {
        let mut block = parse(css, url);
        match edit {
            Edit::Text(css) => block = parse(css, url),
            Edit::Set(name, value, important) => {
                let parsed = parse(&format!("{name}: {value}"), url);
                let importance = if important {
                    Importance::Important
                } else {
                    Importance::Normal
                };
                for declaration in parsed.declarations() {
                    block.push(declaration.clone(), importance);
                }
            }
            Edit::Remove(name) => match PropertyId::parse_enabled_for_all_content(name) {
                Ok(id) => {
                    if let Some(first) = block.first_declaration_to_remove(&id) {
                        block.remove_property(&id, first);
                    }
                }
                Err(()) => {}
            },
        }
        let mut text = String::new();
        let _ = block.to_css(&mut text);
        text
    }
    #[test]
    fn edits_match_the_stylo_path() {
        crate::init_style_prefs();
        let limits = StyleLimits::default();
        let url = UrlExtraData::from(Url::parse("about:blank").expect("url"));
        use Edit::*;
        let cases: &[(&str, Edit)] = &[
            ("width:10px", Set("height", "20px", false)),
            ("height:20px;width:10px", Set("width", "30px", false)),
            ("width:10px;height:20px", Remove("width")),
            ("height:20px;width:10px", Set("width", "10px", false)),
            ("width:10px", Set("width", "nope", false)),
            ("display:block", Set("display", "none", false)),
            ("display:block;position:relative", Remove("display")),
            ("opacity:0.5", Set("opacity", "1", false)),
            ("opacity:0.5", Set("opacity", "0.5", true)),
            ("opacity:0.5 !important", Remove("opacity")),
            ("--x:1", Set("--x", "2", false)),
            ("width:10px", Set("--x", "2", false)),
            ("--x:1", Remove("--x")),
            ("--x:1", Set("--X", "2", false)),
            ("margin:1px 2px", Set("margin-left", "3px", false)),
            ("margin:1px 2px", Remove("margin-left")),
            ("margin:1px 2px", Set("margin", "3px 4px", false)),
            ("padding:1px 2px", Set("padding", "1px 2px", false)),
            ("padding:1px 2px", Remove("padding-right")),
            ("padding:1px", Set("padding-left", "2px", false)),
            ("inset:1px 2px", Set("left", "3px", false)),
            ("gap:1px 2px", Set("column-gap", "3px", false)),
            ("border-radius:5px", Set("border-radius", "6px", false)),
            ("gap:1px", Remove("row-gap")),
            ("overflow:hidden auto", Set("overflow-y", "scroll", false)),
            ("flex:1", Set("flex-basis", "10px", false)),
            ("flex:1 1 10px", Remove("flex-basis")),
            ("margin-inline-start:1px", Remove("margin-inline-start")),
            ("margin-inline:1px", Remove("margin-inline-end")),
            ("width:10px", Text("height:20px;display:block")),
            ("width:1px;height:2px", Text("width:1px;height:2px")),
            ("width:10px", Text("bogus:1;width:20px")),
            ("width:10px", Text("")),
            ("width:10px", Remove("height")),
            ("width:10px", Set("not-a-property", "1px", false)),
            ("width:10px", Set("width", "10px", true)),
            ("width:10px !important", Set("width", "10px", true)),
            ("position:absolute;top:1px", Remove("position")),
        ];
        for &(css, edit) in cases {
            let mut style = InlineStyle::from_text(css);
            match edit {
                Set(name, value, important) => {
                    let _ = style.set(name, value, important, &limits);
                }
                Remove(name) => {
                    let _ = style.remove(name, &limits);
                }
                Text(css) => {
                    let _ = style.set_css_text(css, &limits);
                }
            }
            assert_eq!(
                style.css_text(&limits),
                stylo_css(css, edit, &url),
                "{css} {edit:?}"
            );
        }
    }
    #[test]
    fn no_change_keeps_text() {
        let limits = StyleLimits::default();
        let mut style = InlineStyle::from_text("width:10px");
        assert!(!style.set("width", "nope", false, &limits));
        assert!(!style.set("width", "10px", false, &limits));
        assert!(matches!(style, InlineStyle::Text(_)));
        assert!(style.set("width", "20px", false, &limits));
        assert_eq!(style.text(), "width: 20px;");
    }
}
