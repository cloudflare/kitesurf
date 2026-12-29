// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The characters that list markers can show, known as soon as the markers have a style. Fonts
//! are requested from them before layout builds the boxes that hold the real text.

use rustc_hash::FxHashSet;
use style::counter_style::CounterStyle;
use style::properties::{ComputedValues, LonghandId};
use style::selector_parser::PseudoElement;
use style::values::computed::{Image, Quotes};
use wave_dom::{Document, NodeId};

use crate::counters::AuthorCounterStyles;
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
    pub fn add(
        &mut self,
        node: NodeId,
        item: &ComputedValues,
        marker: &ComputedValues,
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
        let pseudo = Some(PseudoElement::Marker);
        let scope = self.counter_styles.scope(node, pseudo, LonghandId::Content);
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
                    add_quotes(marker.get_quotes(), chars);
                }
                ContentPiece::NoOpenQuote | ContentPiece::NoCloseQuote => {}
            }
        }
    }

    fn add_list_style(&mut self, node: NodeId, item: &ComputedValues, chars: &mut FxHashSet<char>) {
        let list = item.get_list();
        let has_image = match &list.list_style_image {
            Image::Url(url) => url
                .url()
                .is_some_and(|url| self.doc.marker_image_size(url.as_str()).is_some()),
            Image::Gradient(_) | Image::Image(_) => true,
            _ => false,
        };
        if has_image {
            return;
        }
        let style = &list.list_style_type.0;
        if matches!(style, CounterStyle::None) {
            return;
        }
        if let CounterStyle::String(text) = style {
            chars.extend(text.0.chars());
            return;
        }
        let scope = self
            .counter_styles
            .scope(node, None, LonghandId::ListStyleType);
        let style = crate::style_extract::counter_style_ref(style);
        self.counter_styles.add_marker_symbols(&style, scope, chars);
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
mod tests {
    use super::MarkerChars;
    use crate::sort::sort_keyed;
    use crate::style_extract::extract_box_style;
    use rustc_hash::FxHashSet;
    use style::selector_parser::PseudoElement;
    use wave_dom::Document;

    fn shown(css: &str) -> String {
        let mut doc = Document::from_html(&format!(
            "<!doctype html><html><head><style>li::marker{{color:red}}{css}</style></head>\
             <body><ul><li>item</li></ul></body></html>"
        ));
        doc.resolve_styles();
        let item = doc.query_selector(doc.root(), "li");
        let item = item.expect("valid selector").expect("list item");
        let style = doc.computed_style(item).expect("item style");
        let marker = doc.probe_pseudo_style(item, PseudoElement::Marker);
        let marker = marker.expect("marker style");
        let content = extract_box_style(&marker);
        let mut chars = FxHashSet::default();
        MarkerChars::new(&doc).add(item, &style, &marker, &content, &mut chars);
        let mut shown: Vec<char> = chars.into_iter().collect();
        sort_keyed(&mut shown, &mut |&c| (c as usize, 0));
        shown.into_iter().collect()
    }

    #[test]
    fn the_list_style_gives_the_symbols_and_affixes() {
        for (css, expected) in [
            ("", " \u{2022}"),
            ("li{list-style-type:square}", " \u{25AA}"),
            ("li{list-style-type:decimal}", " -.0123456789"),
            ("li{list-style-type:unknown}", " -.0123456789"),
            ("li{list-style-type:lower-roman}", " -.0123456789cdilmvx"),
            ("li{list-style-type:'>> '}", " >"),
            ("li{list-style-type:symbols(cyclic 'p' 'q')}", " pq"),
            ("li{list-style-type:none}", ""),
            ("li{list-style-image:linear-gradient(red,red)}", ""),
        ] {
            assert_eq!(shown(css), expected, "{css}");
        }
    }

    #[test]
    fn author_counter_styles_give_every_symbol_they_can_reach() {
        for (rule, expected) in [
            ("system:cyclic;symbols:p q;suffix:'/'", "/pq"),
            (
                "system:cyclic;symbols:p;range:1 2;suffix:''",
                "-0123456789p",
            ),
            (
                "system:extends decimal;pad:3 p;negative:'~';suffix:''",
                "0123456789p~",
            ),
            (
                "system:fixed;symbols:p;prefix:'(';suffix:')';fallback:other",
                "()-0123456789pqrs~",
            ),
        ] {
            let css = format!(
                "@counter-style mine{{{rule}}}@counter-style other{{system:additive;\
                 additive-symbols:5 q,1 r;pad:3 s;negative:'~';prefix:'X'}}\
                 li{{list-style-type:mine}}"
            );
            assert_eq!(shown(&css), expected, "{rule}");
        }
    }

    #[test]
    fn content_replaces_the_list_style() {
        for (content, expected) in [
            ("none", ""),
            ("''", ""),
            ("'ab' 'ba'", "ab"),
            ("counter(n)", "-0123456789"),
            ("counter(n,symbols(fixed 'p'))", "-0123456789p"),
            ("'a' counters(n,'/',square)", "/a\u{25AA}"),
            ("open-quote", "<>[]"),
            ("no-open-quote 'a'", "a"),
        ] {
            let css = format!(
                "li{{quotes:'<' '>' '[' ']';list-style-image:linear-gradient(red,red)}}\
                 li::marker{{content:{content}}}"
            );
            assert_eq!(shown(&css), expected, "{content}");
        }
    }
}
