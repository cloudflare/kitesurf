// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use markup5ever::{local_name, LocalName};

use crate::element::ElementData;
use crate::flat_tree::skip_light_subtree;
use crate::{Document, NodeId, NodeKind, TreeLinks, NO_PAYLOAD};

/// Whether a selector may use `ident` without parsing it. Only ASCII identifiers qualify: escapes,
/// non-ASCII and anything CSS might reject, such as a leading digit or `-`, still meet the parser.
pub(crate) fn is_plain_ident(ident: &str) -> bool {
    let Some((&first, rest)) = ident.as_bytes().split_first() else {
        return false;
    };
    let name = |&byte: &u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-');
    (first.is_ascii_alphabetic() || first == b'_') && rest.iter().all(name)
}

/// A `tag`, `.class` or `tag.class` query. These dominate page scripts and need one comparison per
/// element, less than Stylo's parsing, matching context and repeated node lookups cost.
pub(crate) enum SimpleQuery {
    Tag {
        html: LocalName,
        foreign: LocalName,
    },
    Class {
        class: String,
        fold_case: bool,
        tag: Option<(LocalName, LocalName)>,
    },
}

impl SimpleQuery {
    pub(crate) fn parse(doc: &Document, selector: &str) -> Option<Self> {
        let selector =
            selector.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c'));
        let Some((tag, class)) = selector.split_once('.') else {
            return is_plain_ident(selector).then(|| {
                let (html, foreign) = tag_names(doc, selector);
                Self::Tag { html, foreign }
            });
        };
        if !is_plain_ident(class) || !(tag.is_empty() || is_plain_ident(tag)) {
            return None;
        }
        Some(Self::Class {
            class: class.to_owned(),
            fold_case: doc.is_quirks_mode(),
            tag: (!tag.is_empty()).then(|| tag_names(doc, tag)),
        })
    }

    /// Calls `found` with each match in order until it returns true. The query's shape is settled
    /// here, once, because checking it again for every element shows up in tag queries.
    fn visit(
        &self,
        doc: &Document,
        scope: NodeId,
        mut found: impl FnMut(NodeId) -> bool,
    ) -> Option<NodeId> {
        match self {
            Self::Tag { html, foreign } => find_element(doc, scope, |id, el| {
                tag_matches(doc, el, html, foreign) && found(id)
            }),
            Self::Class {
                class,
                fold_case,
                tag,
            } => {
                let is_class = |name: &str| {
                    name == class.as_str() || (*fold_case && name.eq_ignore_ascii_case(class))
                };
                find_element(doc, scope, |id, el| {
                    tag.as_ref()
                        .is_none_or(|(html, foreign)| tag_matches(doc, el, html, foreign))
                        && el
                            .classes(doc.attr_pool())
                            .iter()
                            .any(|own| is_class(&own.0))
                        && found(id)
                })
            }
        }
    }

    pub(crate) fn first(&self, doc: &Document, scope: NodeId) -> Option<NodeId> {
        self.visit(doc, scope, |_| true)
    }

    pub(crate) fn all(&self, doc: &Document, scope: NodeId) -> Vec<NodeId> {
        let mut found = Vec::new();
        self.visit(doc, scope, |id| {
            found.push(id);
            false
        });
        found
    }
}

/// An HTML element matches `html`; every other element matches `foreign`, which also folds the
/// case of SVG and MathML names.
fn tag_matches(doc: &Document, el: &ElementData, html: &LocalName, foreign: &LocalName) -> bool {
    if el.ns().is_html() {
        *doc.tag_name(el) == *html
    } else {
        foreign_name_matches(doc, el, foreign)
    }
}

/// Foreign names fold case in an HTML document; HTML elements and XML documents compare exactly.
fn foreign_name_matches(doc: &Document, el: &ElementData, expected: &LocalName) -> bool {
    let stored = doc.tag_name(el);
    if stored == expected {
        return true;
    }
    if doc.is_xml() || el.ns().is_html() {
        return false;
    }
    let stored: &str = stored;
    let expected: &str = expected;
    stored.eq_ignore_ascii_case(expected)
}

/// The name an HTML element in an HTML document matches is lower case; every other element
/// matches the name as written.
fn tag_names(doc: &Document, tag: &str) -> (LocalName, LocalName) {
    let foreign = LocalName::from(tag);
    let folds = !doc.is_xml() && tag.bytes().any(|byte| byte.is_ascii_uppercase());
    let html = if folds {
        LocalName::from(tag.to_ascii_lowercase().as_str())
    } else {
        foreign.clone()
    };
    (html, foreign)
}

/// The element payload of `links`, whose generation the walk already checked.
#[inline]
fn element_of<'a>(doc: &'a Document, links: &TreeLinks) -> Option<&'a ElementData> {
    if links.kind != NodeKind::Element || links.payload_idx() == NO_PAYLOAD {
        return None;
    }
    doc.elements.get(links.payload_idx())
}

/// The contents fragment that Stylo's query traversal walks in place of a template's children,
/// which it does only with scripting on.
fn queried_template_contents(doc: &Document, el: &ElementData) -> Option<NodeId> {
    if !el.ns().is_html() || *doc.tag_name(el) != local_name!("template") || !doc.scripting() {
        return None;
    }
    el.template_contents()
}

/// The first element below `root` that `is_match` accepts, in the order of Stylo's query walk:
/// light tree only, so neither shadow roots nor slot assignments are followed.
#[inline]
fn find_element(
    doc: &Document,
    root: NodeId,
    mut is_match: impl FnMut(NodeId, &ElementData) -> bool,
) -> Option<NodeId> {
    let mut boundary = doc
        .element(root)
        .and_then(|el| queried_template_contents(doc, el))
        .unwrap_or(root);
    // Contents fragments sit outside their template's child list, so each template the walk
    // enters is kept with the boundary to restore once its contents end.
    let mut entered: Vec<(NodeId, NodeId)> = Vec::new();
    let mut next = doc.links(boundary).and_then(|links| links.first_child());
    loop {
        let Some(id) = next else {
            let (template, outer) = entered.pop()?;
            boundary = outer;
            next = doc
                .links(template)
                .and_then(|links| skip_light_subtree(doc, boundary, links));
            continue;
        };
        let links = doc.links(id)?;
        let el = element_of(doc, links);
        if el.is_some_and(|el| is_match(id, el)) {
            return Some(id);
        }
        next = match el.and_then(|el| queried_template_contents(doc, el)) {
            Some(contents) => {
                entered.push((id, boundary));
                boundary = contents;
                doc.links(contents).and_then(|links| links.first_child())
            }
            None => links
                .first_child()
                .or_else(|| skip_light_subtree(doc, boundary, links)),
        };
    }
}

#[cfg(test)]
mod tests;
