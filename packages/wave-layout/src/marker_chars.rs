// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The characters that list markers can show, known as soon as the markers have a style. Fonts
//! are requested from them before layout builds the boxes that hold the real text.

use rustc_hash::FxHashSet;
use sand::computed::StyleId;
use sand::properties::PropertyId;
use sand::selectors::PseudoElement as SandPseudo;
use style::properties::ComputedValues;
use style::values::computed::Quotes;
use wave_dom::{Document, NodeId};

use crate::counters::AuthorCounterStyles;
use crate::sand_style::counter_styles::parse_counter_style_ref;
use crate::sand_style::markers::{
    add_quotes as add_sand_quotes, list_style_type, marker_image_size, ListStyle,
};
use crate::style_extract::{BoxStyle, ContentPiece};

/// Reads the markers of one document. It keeps the counter styles it resolved, so that a long
/// list does not resolve the same `@counter-style` rule for every item.
pub struct MarkerChars<'a> {
    doc: &'a Document,
    counter_styles: AuthorCounterStyles<'a>,
}

impl<'a> MarkerChars<'a> {
    pub fn new(doc: &'a Document) -> Self {
        Self {
            doc,
            counter_styles: AuthorCounterStyles::new(doc),
        }
    }

    /// Add what the marker of list item `node` can show, which is nothing if it draws no text.
    /// `content` is the box style of `marker`, which the caller needs for the font anyway.
    pub fn add_sand(
        &mut self,
        node: NodeId,
        item: StyleId,
        marker: Option<StyleId>,
        content: &BoxStyle,
        chars: &mut FxHashSet<char>,
    ) {
        if content.content_none() {
            return;
        }
        if content.content_text().is_none() {
            self.add_list_style(node, item, chars);
            return;
        }
        let doc = self.doc;
        let scope =
            self.counter_styles
                .sand_scope(node, Some(SandPseudo::Marker), PropertyId::Content);
        let marker_style = marker.unwrap_or(item);
        let styles = doc.styles();
        let pool = &styles.pool;
        for piece in content.content_pieces() {
            match piece {
                ContentPiece::String(text) => chars.extend(text.chars()),
                ContentPiece::Image(_) => {}
                ContentPiece::Counter { style, .. } => {
                    self.counter_styles.add_symbols(style, scope, chars);
                }
                ContentPiece::Counters {
                    separator, style, ..
                } => {
                    chars.extend(separator.chars());
                    self.counter_styles.add_symbols(style, scope, chars);
                }
                ContentPiece::OpenQuote | ContentPiece::CloseQuote => {
                    add_sand_quotes(pool, marker_style, chars);
                }
                ContentPiece::NoOpenQuote | ContentPiece::NoCloseQuote => {}
            }
        }
    }

    /// The Stylo caller form: it reads the item and marker styles from Sand instead.
    pub fn add(
        &mut self,
        node: NodeId,
        _item: &ComputedValues,
        _marker: &ComputedValues,
        content: &BoxStyle,
        chars: &mut FxHashSet<char>,
    ) {
        let doc = self.doc;
        let Some(item) = doc.style_id(node) else {
            return;
        };
        let marker = {
            let styles = doc.styles();
            styles.pseudo_style_for(node.index() as usize, SandPseudo::Marker)
        };
        self.add_sand(node, item, marker, content, chars);
    }

    fn add_list_style(&mut self, node: NodeId, item: StyleId, chars: &mut FxHashSet<char>) {
        let doc = self.doc;
        let (has_image, style) = {
            let styles = doc.styles();
            let pool = &styles.pool;
            (
                marker_image_size(doc, pool, item).is_some(),
                list_style_type(pool, item),
            )
        };
        if has_image {
            return;
        }
        match style {
            ListStyle::None => {}
            ListStyle::Text(text) => {
                chars.extend(text.chars());
            }
            ListStyle::Counter(text) => {
                let scope = self
                    .counter_styles
                    .sand_scope(node, None, PropertyId::ListStyleType);
                let style = parse_counter_style_ref(&text);
                self.counter_styles.add_marker_symbols(&style, scope, chars);
            }
        }
    }
}

pub(crate) fn add_quotes(quotes: &Quotes, chars: &mut FxHashSet<char>) {
    match quotes {
        Quotes::QuoteList(list) => {
            for pair in list.0.iter() {
                chars.extend(pair.opening.chars().chain(pair.closing.chars()));
            }
        }
        Quotes::Auto => chars.extend("\u{201C}\u{201D}\u{2018}\u{2019}".chars()),
    }
}

#[cfg(test)]
mod tests;
