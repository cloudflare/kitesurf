// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use markup5ever::{local_name, LocalName};
use style::values::AtomIdent;

use crate::element::ElementData;
use crate::flat_tree::skip_light_subtree;
use crate::stylo_bridge::local_name_matches;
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
        class: AtomIdent,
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
            class: AtomIdent::from(class),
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
                let is_class = |own: &AtomIdent| {
                    own == class || (*fold_case && own.0.eq_ignore_ascii_case(&class.0))
                };
                find_element(doc, scope, |id, el| {
                    tag.as_ref()
                        .is_none_or(|(html, foreign)| tag_matches(doc, el, html, foreign))
                        && el.classes(doc.attr_pool()).iter().any(is_class)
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
        local_name_matches(doc, el, foreign)
    }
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
mod tests {
    use markup5ever::{local_name, LocalName};
    use style::context::QuirksMode;
    use url::Url;

    use super::SimpleQuery;
    use crate::parse::parse_xml;
    use crate::{Document, NamespaceId, NodeId, ShadowRootMode, Viewport};

    fn page(body: &str) -> Document {
        Document::from_html(&format!("<!doctype html><body>{body}</body>"))
    }

    fn by_id(doc: &Document, id: &str) -> NodeId {
        doc.get_element_by_id(id).expect(id)
    }

    fn create(doc: &mut Document, tag: &str, attrs: &[(&str, &str)]) -> NodeId {
        let node = doc.create_element(LocalName::from(tag), NamespaceId::Html, None);
        for (name, value) in attrs {
            doc.set_attr(node, LocalName::from(*name), NamespaceId::None, None, value);
        }
        node
    }

    /// The ids `selector` matches below `scope`, once the direct walk, the public entry points
    /// and Stylo's own walk over the parsed selector have all agreed on them.
    fn matched_in<'a>(doc: &'a Document, scope: NodeId, selector: &str) -> Vec<&'a str> {
        let list = doc.try_parse_selector_list(selector).expect(selector);
        let stylo = doc.query_selector_all_in_raw(scope, &list);
        let stylo_first = doc.query_selector_in_raw(scope, &list);
        let query = SimpleQuery::parse(doc, selector).expect(selector);
        assert_eq!(query.all(doc, scope), stylo, "all {selector:?}");
        assert_eq!(query.first(doc, scope), stylo_first, "first {selector:?}");
        assert_eq!(stylo.first().copied(), stylo_first, "order {selector:?}");
        assert_eq!(doc.query_selector_all(scope, selector), Ok(stylo.clone()));
        assert_eq!(doc.query_selector(scope, selector), Ok(stylo_first));
        stylo
            .into_iter()
            .map(|node| doc.attr(node, &local_name!("id")).unwrap_or(""))
            .collect()
    }

    fn matched<'a>(doc: &'a Document, selector: &str) -> Vec<&'a str> {
        matched_in(doc, doc.root(), selector)
    }

    #[test]
    fn class_tokens_split_on_ascii_whitespace_only() {
        let doc = page(concat!(
            "<a id=one class=foo></a><b id=two class='foo foo'></b>",
            "<a id=tab class='x\tfoo'></a><a id=newline class='foo\ny'></a>",
            "<a id=feed class='x\x0cfoo\x0cy'></a><a id=padded class='  foo  '></a>",
            "<a id=none></a><a id=empty class=''></a><a id=blank class=' \t'></a>",
            "<a id=prefix class='foobar foo-bar'></a><a id=upper class=FOO></a>",
            "<a id=nbsp class='foo\u{a0}x'></a><a id=vt class='foo\x0bx'></a>",
        ));
        let all = ["one", "two", "tab", "newline", "feed", "padded"];
        assert_eq!(matched(&doc, ".foo"), all);
        assert_eq!(matched(&doc, " \t.foo\n\x0c"), all);
        let links = ["one", "tab", "newline", "feed", "padded"];
        assert_eq!(matched(&doc, "a.foo"), links);
        assert_eq!(matched(&doc, "A.foo"), links);
        assert_eq!(matched(&doc, "b.foo"), ["two"]);
        assert_eq!(matched(&doc, ".FOO"), ["upper"]);
        assert_eq!(matched(&doc, ".foo-bar"), ["prefix"]);
        assert!(matched(&doc, ".missing").is_empty());
        assert!(matched(&doc, "i.foo").is_empty());
    }

    #[test]
    fn class_queries_see_later_attribute_changes() {
        let mut doc = page("<p id=a class='foo a-long-class-name'></p><p id=b></p>");
        let (a, b) = (by_id(&doc, "a"), by_id(&doc, "b"));
        assert_eq!(matched(&doc, "p.a-long-class-name"), ["a"]);
        let class = local_name!("class");
        doc.set_attr(b, class.clone(), NamespaceId::None, None, "foo");
        assert_eq!(matched(&doc, ".foo"), ["a", "b"]);
        doc.remove_attr(a, &class, NamespaceId::None);
        assert_eq!(matched(&doc, ".foo"), ["b"]);
        assert!(matched(&doc, ".a-long-class-name").is_empty());
    }

    #[test]
    fn only_quirks_mode_folds_class_case() {
        let mut doc = page("<p id=a class=Foo></p><p id=b class=foo></p><i id=c class=FOO></i>");
        for mode in [QuirksMode::NoQuirks, QuirksMode::LimitedQuirks] {
            doc.set_quirks_mode(mode);
            assert_eq!(matched(&doc, ".foo"), ["b"]);
            assert_eq!(matched(&doc, "P.Foo"), ["a"]);
        }
        doc.set_quirks_mode(QuirksMode::Quirks);
        for selector in [".foo", ".Foo", ".fOO"] {
            assert_eq!(matched(&doc, selector), ["a", "b", "c"]);
        }
        assert_eq!(matched(&doc, "p.FOO"), ["a", "b"]);
        assert_eq!(matched(&doc, "I.foo"), ["c"]);
        assert!(matched(&doc, ".fo").is_empty());
    }

    #[test]
    fn foreign_names_fold_case_and_verbatim_names_do_not() {
        let mut doc = page(concat!(
            "<svg id=svg class=k><linearGradient id=grad class='k g'></linearGradient>",
            "<foreignObject id=fo class=k><div id=div class=k></div></foreignObject></svg>",
            "<math id=math class=k></math>",
        ));
        let verbatim = create(&mut doc, "DIV", &[("id", "verbatim"), ("class", "k")]);
        assert!(doc.append_child(by_id(&doc, "svg"), verbatim));
        let all = ["svg", "grad", "fo", "div", "verbatim", "math"];
        assert_eq!(matched(&doc, ".k"), all);
        assert_eq!(matched(&doc, "linearGradient.g"), ["grad"]);
        assert_eq!(matched(&doc, "lineargradient.g"), ["grad"]);
        assert_eq!(matched(&doc, "linearGradient"), ["grad"]);
        assert_eq!(matched(&doc, "lineargradient"), ["grad"]);
        assert_eq!(matched(&doc, "div"), ["div"]);
        assert_eq!(matched(&doc, "DIV"), ["div"]);
        assert_eq!(matched(&doc, "div.k"), ["div"]);
        assert_eq!(matched(&doc, "MATH.k"), ["math"]);
    }

    #[test]
    fn xml_documents_compare_names_exactly() {
        let doc = parse_xml(
            concat!(
                "<html xmlns='http://www.w3.org/1999/xhtml'><Foo id='upper' class='k'/>",
                "<foo id='lower' class='k K'/><o:Foo xmlns:o='urn:o' id='other' class='k'/></html>",
            ),
            Url::parse("about:blank").expect("static URL"),
            Viewport::default(),
        );
        assert_eq!(matched(&doc, "Foo"), ["upper", "other"]);
        assert_eq!(matched(&doc, "foo"), ["lower"]);
        assert_eq!(matched(&doc, "Foo.k"), ["upper", "other"]);
        assert_eq!(matched(&doc, "foo.k"), ["lower"]);
        assert_eq!(matched(&doc, ".k"), ["upper", "lower", "other"]);
        assert_eq!(matched(&doc, ".K"), ["lower"]);
    }

    #[test]
    fn template_contents_replace_children_only_with_scripting() {
        let mut doc = page(concat!(
            "<div id=a><template id=t1 class=k><p id=p1 class=k></p><template id=t2>",
            "<p id=p2 class=k></p></template><p id=p3 class=k></p></template>",
            "<template id=t3></template><p id=p4 class=k></p></div><p id=p5 class=k></p>",
        ));
        let (t1, t3) = (by_id(&doc, "t1"), by_id(&doc, "t3"));
        for template in [t1, t3] {
            let child = create(&mut doc, "p", &[("id", "child"), ("class", "k")]);
            assert!(doc.append_child(template, child));
        }
        let (root, a) = (doc.root(), by_id(&doc, "a"));
        let within = ["p1", "p2", "p3", "p4"];
        assert_eq!(matched_in(&doc, a, "p.k"), within);
        assert_eq!(matched_in(&doc, root, "p.k")[4..], ["p5"]);
        assert_eq!(matched_in(&doc, a, ".k")[0], "t1");
        assert_eq!(matched_in(&doc, t1, ".k"), ["p1", "p2", "p3"]);
        assert!(matched_in(&doc, t3, ".k").is_empty());

        doc.set_scripting(false);
        assert_eq!(matched_in(&doc, a, "p.k"), ["child", "child", "p4"]);
        assert_eq!(matched_in(&doc, t3, ".k"), ["child"]);
    }

    #[test]
    fn shadow_roots_and_slot_assignments_are_not_followed() {
        let mut doc = page("<div id=host><i id=light class=k></i></div><i id=after class=k></i>");
        let host = by_id(&doc, "host");
        let shadow = doc
            .attach_shadow(host, ShadowRootMode::Open)
            .expect("shadow root attaches");
        let slot = create(&mut doc, "slot", &[("id", "slot"), ("class", "k")]);
        let fallback = create(&mut doc, "i", &[("id", "fallback"), ("class", "k")]);
        assert!(doc.append_child(slot, fallback));
        assert!(doc.append_child(shadow, slot));
        doc.flush_slot_assignments();
        assert_eq!(doc.assigned_slot(by_id(&doc, "light")), Some(slot));

        assert_eq!(matched(&doc, ".k"), ["light", "after"]);
        assert_eq!(matched_in(&doc, host, "i.k"), ["light"]);
        assert_eq!(matched_in(&doc, shadow, ".k"), ["slot", "fallback"]);
        assert_eq!(matched_in(&doc, slot, ".k"), ["fallback"]);
    }

    #[test]
    fn subtree_queries_exclude_the_scope_and_its_siblings() {
        let mut doc = page("<p id=attached class=k></p>");
        let holder = create(&mut doc, "div", &[("id", "holder"), ("class", "k")]);
        let scope = create(&mut doc, "div", &[("id", "scope"), ("class", "k")]);
        let inner = create(&mut doc, "p", &[("id", "inner"), ("class", "k")]);
        let sibling = create(&mut doc, "p", &[("id", "sibling"), ("class", "k")]);
        assert!(doc.append_child(holder, scope));
        assert!(doc.append_child(scope, inner));
        assert!(doc.append_child(holder, sibling));
        assert_eq!(matched_in(&doc, scope, ".k"), ["inner"]);
        let in_holder = matched_in(&doc, holder, ".k");
        assert_eq!(in_holder, ["scope", "inner", "sibling"]);
        assert_eq!(matched_in(&doc, holder, "p.k"), ["inner", "sibling"]);
        assert!(matched_in(&doc, inner, ".k").is_empty());
        assert_eq!(matched(&doc, ".k"), ["attached"]);
    }

    #[test]
    fn the_walk_stops_at_the_first_match() {
        let doc = page("<p id=a></p><p id=b class=k></p><p id=c class=k></p>");
        let query = SimpleQuery::parse(&doc, "p.k").expect("simple");
        let mut seen = Vec::new();
        let found = query.visit(&doc, doc.root(), |id| {
            seen.push(id);
            true
        });
        assert_eq!(found, Some(by_id(&doc, "b")));
        assert_eq!(seen, [by_id(&doc, "b")]);
        assert_eq!(query.first(&doc, doc.root()), found);
    }

    #[test]
    fn other_selectors_still_meet_the_parser() {
        let mut doc = page("<p id=a class=k></p>");
        let a = by_id(&doc, "a");
        let digit = create(&mut doc, "i", &[("class", "1a")]);
        let accent = create(&mut doc, "i", &[("class", "\u{e9}t\u{e9}")]);
        let dash = create(&mut doc, "i", &[("class", "-x")]);
        for child in [digit, accent, dash] {
            assert!(doc.append_child(a, child));
        }
        let root = doc.root();
        for invalid in ["", ".", "p.", ". k", ".1a", "1p.k", ".k.", ".k,", "p..k"] {
            assert!(SimpleQuery::parse(&doc, invalid).is_none(), "{invalid}");
            assert!(doc.query_selector(root, invalid).is_err(), "{invalid}");
            assert!(doc.query_selector_all(root, invalid).is_err(), "{invalid}");
        }
        for (parsed, node) in [
            (".\\31 a", digit),
            (".\u{e9}t\u{e9}", accent),
            (".-x", dash),
            (".\\6b", a),
            ("p.k.k", a),
            ("*.k", a),
            ("body .k", a),
            (".k:first-child", a),
        ] {
            assert!(SimpleQuery::parse(&doc, parsed).is_none(), "{parsed:?}");
            assert_eq!(doc.query_selector(root, parsed), Ok(Some(node)));
            assert_eq!(doc.query_selector_all(root, parsed), Ok(vec![node]));
        }
    }
}
