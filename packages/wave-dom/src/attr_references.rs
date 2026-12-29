// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The attributes that style sheets read with `attr()`.

use markup5ever::LocalName;
use rustc_hash::FxHashSet;

/// The most names kept; past this any attribute may be read, so every change rebuilds.
const MAX_ATTR_NAMES: usize = 256;

/// Attribute names found in `attr()`, so that changing any other attribute keeps the boxes.
/// Names are never removed: a sheet that is gone only costs an extra rebuild.
#[derive(Clone, Debug, Default)]
pub struct AttrReferences {
    /// Lower case, as HTML attribute names are compared.
    names: FxHashSet<Box<str>>,
    /// Some reference is not a plain name, so it may read any attribute.
    any: bool,
}

impl AttrReferences {
    /// Find the references in the text of a style sheet. Comments and strings are not skipped,
    /// so this can find too many, never too few.
    #[cfg(test)]
    pub(crate) fn in_css(css: &str) -> Self {
        crate::css_compat::SheetScan::of(css).attr_references
    }

    /// Add the name at the start of `arguments`, the text after `attr(`.
    pub(crate) fn add(&mut self, arguments: &str) {
        if self.any {
            return;
        }
        let arguments = arguments.trim_start();
        // A placeholder such as `attr(<name>)` names no attribute.
        if arguments.starts_with('<') {
            return;
        }
        let is_name =
            |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') || !ch.is_ascii();
        let (name, rest) = match arguments.as_bytes().first().copied() {
            Some(quote @ (b'"' | b'\'')) => {
                let Some(end) = arguments[1..].find(char::from(quote)).map(|end| end + 1) else {
                    self.any = true;
                    return;
                };
                let name = &arguments[1..end];
                if name.is_empty() || !name.chars().all(is_name) {
                    self.any = true;
                    return;
                }
                (name, &arguments[end + 1..])
            }
            _ => {
                let end = arguments.find(|ch| !is_name(ch)).unwrap_or(arguments.len());
                (&arguments[..end], &arguments[end..])
            }
        };
        // An escape, a namespace, a comment or a function such as `var()` follows no plain name.
        let is_plain = rest
            .as_bytes()
            .first()
            .copied()
            .is_none_or(|byte| byte.is_ascii_whitespace() || matches!(byte, b')' | b','));
        if name.is_empty() || !is_plain {
            self.any = true;
            return;
        }
        if self.names.len() >= MAX_ATTR_NAMES {
            self.any = true;
            self.names.clear();
            return;
        }
        self.names
            .insert(name.to_ascii_lowercase().into_boxed_str());
    }

    pub(crate) fn extend(&mut self, other: Self) {
        self.any |= other.any;
        if self.any {
            return;
        }
        self.names.extend(other.names);
    }

    pub(crate) fn is_empty(&self) -> bool {
        !self.any && self.names.is_empty()
    }

    pub(crate) fn may_name(&self, attr: &LocalName) -> bool {
        if self.any || self.names.contains(&**attr) {
            return true;
        }
        self.names.contains(attr.to_ascii_lowercase().as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::element::NamespaceId;
    use crate::{Damage, Document};

    #[test]
    fn plain_names_are_told_apart_and_anything_else_may_name_every_attribute() {
        let names =
            |css: &str, attr: &str| AttrReferences::in_css(css).may_name(&LocalName::from(attr));
        for css in [
            "a::after{content:attr(data-tip)}",
            "a::after{content:ATTR( Data-Tip )}",
            "a::after{content:attr(data-tip, 'none')}",
            "a::after{content:attr(data-tip type(<length>))}",
            "a::after{content:'x' attr(title) attr(data-tip",
        ] {
            assert!(names(css, "data-tip"), "{css}");
            assert!(!names(css, "class"), "{css}");
        }
        for css in [
            "a::after{content:attr(\\64 ata-tip)}",
            "a::after{content:attr(data\\-tip)}",
            "a::after{content:attr(svg|href)}",
            "a::after{content:attr(/**/data-tip)}",
            "a::after{content:attr(data-/**/tip)}",
            "a::after{content:attr(var(--name))}",
            "a::after{content:attr(",
        ] {
            assert!(names(css, "class"), "{css}");
        }
        for css in [
            "",
            "a{color:red}",
            "a[attr]{color:red}",
            "a{width:calc(1px)}",
        ] {
            assert!(AttrReferences::in_css(css).is_empty(), "{css}");
        }
    }

    #[test]
    fn many_attr_names_fall_back_to_may_name_every_attribute() {
        let css: String = (0..300)
            .map(|i| format!("a::after{{content:attr(a{i})}}"))
            .collect();
        let references = AttrReferences::in_css(&css);
        assert!(!references.is_empty() && references.any && references.names.is_empty());
        assert!(references.may_name(&LocalName::from("x")));
    }

    #[test]
    fn only_a_referenced_attribute_rebuilds_generated_content() {
        let mut doc = Document::from_html(
            "<!doctype html><style>p::after{content:attr(data-tip)}</style><p data-tip=a>x</p>",
        );
        doc.resolve_styles();
        let p = doc
            .query_selector(doc.root(), "p")
            .ok()
            .flatten()
            .expect("p");
        for (attr, expected) in [("title", false), ("data-tip", true)] {
            let _ = doc.take_damage();
            doc.set_attr(p, LocalName::from(attr), NamespaceId::None, None, "b");
            assert_eq!(
                doc.damage().contains(Damage::COUNTERS),
                expected,
                "set {attr}"
            );
            let _ = doc.take_damage();
            doc.remove_attr(p, &LocalName::from(attr), NamespaceId::None);
            assert_eq!(
                doc.damage().contains(Damage::COUNTERS),
                expected,
                "remove {attr}"
            );
        }
    }

    #[test]
    fn extended_names_stay_found_and_deduplicated() {
        let mut refs = AttrReferences::in_css("a::after{content:attr(beta) attr(alpha)}");
        refs.extend(AttrReferences::in_css(
            "a::after{content:attr(gamma) attr(ALPHA)}",
        ));
        assert_eq!(refs.names.len(), 3);
        assert!(refs.may_name(&LocalName::from("alpha")));
        assert!(refs.may_name(&LocalName::from("BETA")));
        assert!(!refs.may_name(&LocalName::from("delta")));
        let mut wild = AttrReferences::in_css("a::after{content:attr(alpha)}");
        wild.extend(AttrReferences::in_css("a::after{content:attr(var(--x))}"));
        assert!(wild.any && wild.may_name(&LocalName::from("delta")));
    }
}
