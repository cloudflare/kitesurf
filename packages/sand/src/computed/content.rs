// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Computed `content` property values and their CSS text.

#![forbid(unsafe_code)]

use std::hash::{Hash, Hasher};

use crate::computed::types::FieldOps;
use crate::properties::ext::value::{serialize_identifier, serialize_string};
use crate::values::calc::strip_prefix_ci;

/// One computed item of the `content` property.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum ContentItem {
    Text(String),
    Url(String),
    Counter {
        name: String,
        style: String,
    },
    Counters {
        name: String,
        separator: String,
        style: String,
    },
    OpenQuote,
    CloseQuote,
    NoOpenQuote,
    NoCloseQuote,
    Image(String),
}

/// Computed `content`: a keyword or an item list with optional alt text.
#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub enum Content {
    #[default]
    Normal,
    None,
    Items {
        items: Vec<ContentItem>,
        alt: Vec<String>,
    },
}

impl Content {
    /// A single text item, used for the empty string content.
    pub fn text(text: impl Into<String>) -> Self {
        Self::Items {
            items: vec![ContentItem::Text(text.into())],
            alt: Vec::new(),
        }
    }

    /// Computed CSS text of this value.
    pub fn to_css(&self) -> String {
        let mut out = String::new();
        self.write(&mut out);
        out
    }

    /// Write the computed CSS text of this value.
    pub fn write(&self, out: &mut String) {
        match self {
            Self::Normal | Self::None => out.push_str("normal"),
            Self::Items { items, alt } => {
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(' ');
                    }
                    write_item(item, out);
                }
                if !alt.is_empty() {
                    out.push_str(" /");
                    for text in alt {
                        out.push(' ');
                        serialize_string(text, out);
                    }
                }
            }
        }
    }
}

impl FieldOps for Content {
    fn canon_field(&self) -> Self {
        self.clone()
    }

    fn hash_field<H: Hasher>(&self, state: &mut H) -> bool {
        self.hash(state);
        true
    }
}

fn write_item(item: &ContentItem, out: &mut String) {
    match item {
        ContentItem::Text(text) => serialize_string(text, out),
        ContentItem::Url(url) => {
            out.push_str("url(");
            serialize_string(url, out);
            out.push(')');
        }
        ContentItem::Counter { name, style } => {
            out.push_str("counter(");
            serialize_identifier(name, out);
            write_counter_style(style, out);
            out.push(')');
        }
        ContentItem::Counters {
            name,
            separator,
            style,
        } => {
            out.push_str("counters(");
            serialize_identifier(name, out);
            out.push_str(", ");
            serialize_string(separator, out);
            write_counter_style(style, out);
            out.push(')');
        }
        ContentItem::OpenQuote => out.push_str("open-quote"),
        ContentItem::CloseQuote => out.push_str("close-quote"),
        ContentItem::NoOpenQuote => out.push_str("no-open-quote"),
        ContentItem::NoCloseQuote => out.push_str("no-close-quote"),
        ContentItem::Image(text) => out.push_str(text),
    }
}

fn write_counter_style(style: &str, out: &mut String) {
    if crate::ascii::eq_ci(style, "decimal") {
        return;
    }
    out.push_str(", ");
    if strip_prefix_ci(style, "symbols(").is_some() && style.ends_with(')') {
        out.push_str(style);
    } else {
        serialize_identifier(style, out);
    }
}
