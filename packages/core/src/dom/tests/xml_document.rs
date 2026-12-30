// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::dom::xml_document::{
    decode, leading_doctype, nesting_bound, parse_tree, Doctype, Parsed, XmlDocument,
    ENTITY_DEPTH_LIMIT, MAX_NESTING,
};
use crate::DomHandle;

const XHTML: &str = "http://www.w3.org/1999/xhtml";

fn well_formed(text: &str) -> bool {
    parse_tree(text, leading_doctype(text).as_ref()).is_ok()
}

fn parse(text: &str) -> DomHandle {
    XmlDocument::parse(text.as_bytes(), None, "https://example.test/doc.xml")
        .expect("document")
        .into_handle()
}

/// Every element's prefix, namespace and local name, in tree order.
fn element_names(dom: &DomHandle) -> Vec<String> {
    let doc = dom.doc.borrow();
    let mut names = Vec::new();
    let mut pending = vec![doc.root()];
    while let Some(id) = pending.pop() {
        if let Some(data) = doc.element(id) {
            let prefix = data.prefix().map_or(String::new(), |p| format!("{p}:"));
            let namespace = doc
                .element_namespace(id)
                .map(|ns| ns.to_string())
                .unwrap_or_default();
            names.push(format!("{prefix}{{{namespace}}}{}", doc.tag_name(data)));
        }
        pending.extend(doc.children(id).into_iter().rev());
    }
    drop(doc);
    names
}

/// The document's children in XML form, as XMLSerializer writes each. The serializer picks
/// element prefixes itself, so `element_names` checks those.
fn serialized(dom: &DomHandle) -> Vec<String> {
    dom.child_ids(0)
        .into_iter()
        .map(|id| dom.serialize_xml(id, ""))
        .collect()
}

fn decoded(bytes: &[u8], charset: Option<&str>) -> Option<(&'static str, String)> {
    decode(bytes, charset).map(|(encoding, text)| (encoding.name(), text.into_owned()))
}

#[test]
fn documents_without_a_root_element_are_not_well_formed() {
    for text in [
        "",
        "  \n ",
        "<?xml version='1.0'?><!-- none -->",
        "hello",
        "<!DOCTYPE r>",
    ] {
        assert!(!well_formed(text), "{text:?}");
    }
}

#[test]
fn malformed_markup_is_not_well_formed() {
    for text in [
        "<r><a></b></r>",
        "<r><a>",
        "<r/><s/>",
        "<r/>junk",
        "<r a='1' a='2'/>",
        "<r a=1/>",
        "<p:r/>",
        "<r>&nbsp;</r>",
        "<r>a & b</r>",
        "<r>a < b</r>",
        "\u{a0}<r/>",
        "<\u{d7}/>",
        "<!doctype r><r/>",
    ] {
        assert!(!well_formed(text), "{text:?}");
    }
}

#[test]
fn doctypes_with_quoted_brackets_and_internal_subsets_are_well_formed() {
    for text in [
        "<r><a x='1'/>t</r>",
        "\u{feff}<r/>",
        r#"<!DOCTYPE r SYSTEM "a>b.dtd"><r/>"#,
        r#"<!DOCTYPE r [<!ENTITY e "]">]><r>&e;</r>"#,
        "<!DOCTYPE r [<!-- ] -->]><r/>",
        "<?xml version='1.0'?>\n<?pi x?><!-- c --><!DOCTYPE r><r/>",
        "<p:r xmlns:p='urn:p'/>",
    ] {
        assert!(well_formed(text), "{text:?}");
    }
}

#[test]
fn undeclared_entities_pass_only_with_an_external_subset_and_no_standalone() {
    let xhtml = concat!(
        r#"<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Strict//EN" "#,
        r#""http://www.w3.org/TR/xhtml1/DTD/xhtml1-strict.dtd">"#,
        "<html xmlns='http://www.w3.org/1999/xhtml'>&nbsp;</html>",
    );
    assert!(matches!(
        parse_tree(xhtml, leading_doctype(xhtml).as_ref()),
        Ok(Parsed::Unchecked)
    ));
    let parsed = XmlDocument::parse(xhtml.as_bytes(), None, "https://example.test/").expect("doc");
    assert_eq!(parsed.error(), None);
    assert_eq!(
        element_names(&parsed.into_handle()),
        [format!("{{{XHTML}}}html")]
    );
    assert!(well_formed("<!DOCTYPE r SYSTEM ''><r>&x;</r>"));
    assert!(!well_formed("<!DOCTYPE r [<!ENTITY y 'y'>]><r>&x;</r>"));
    assert!(!well_formed(
        "<?xml version='1.0' standalone='yes'?><!DOCTYPE r SYSTEM 'r.dtd'><r>&x;</r>"
    ));
}

#[test]
fn leading_doctype_reads_the_name_and_ids() {
    let doctype = |name: &str, public_id: &str, system_id: &str, external: bool| Doctype {
        name: name.to_string(),
        public_id: public_id.to_string(),
        system_id: system_id.to_string(),
        external,
    };
    assert_eq!(
        leading_doctype(r#"<!DOCTYPE html PUBLIC "-//p" 'a>b.dtd'><html/>"#),
        Some(doctype("html", "-//p", "a>b.dtd", true))
    );
    assert_eq!(
        leading_doctype("<?xml version='1.0'?><!-- c -->\n<!DOCTYPE r SYSTEM \"\"><r/>"),
        Some(doctype("r", "", "", true))
    );
    assert_eq!(
        leading_doctype("<!DOCTYPE r[<!ENTITY e 'x'>]><r/>"),
        Some(doctype("r", "", "", false))
    );
    assert_eq!(leading_doctype("<r/>"), None);
    assert_eq!(leading_doctype("<r/><!DOCTYPE r>"), None);
}

#[test]
fn the_byte_order_mark_wins_then_the_charset_then_the_declaration() {
    let utf16le: Vec<u8> = [0xff, 0xfe]
        .into_iter()
        .chain("<x>\u{e9}</x>".encode_utf16().flat_map(u16::to_le_bytes))
        .collect();
    assert_eq!(
        decoded(&utf16le, Some("windows-1252")),
        Some(("UTF-16LE", "<x>\u{e9}</x>".into()))
    );
    let declared = b"<?xml version='1.0' encoding='windows-1252'?><x>\xe6\xa9\x9f</x>";
    assert_eq!(
        decoded(declared, None).map(|(_, text)| text),
        Some("<?xml version='1.0' encoding='windows-1252'?><x>\u{e6}\u{a9}\u{178}</x>".into())
    );
    assert_eq!(
        decoded(declared, Some("utf-8")).map(|(_, text)| text),
        Some("<?xml version='1.0' encoding='windows-1252'?><x>\u{6a5f}</x>".into())
    );
    assert_eq!(
        decoded(b"<x/>", Some("bogus")).map(|(name, _)| name),
        Some("UTF-8")
    );
    assert_eq!(
        decoded(b"<?xml version='1.0' encoding='utf-16'?><x/>", None).map(|(name, _)| name),
        Some("UTF-8")
    );
}

#[test]
fn bytes_that_do_not_decode_give_no_text() {
    assert_eq!(decoded(b"<x>\xff</x>", None), None);
    assert_eq!(
        decoded(b"<?xml version='1.0' encoding='no-such'?><x/>", None),
        None
    );
    assert_eq!(decoded(b"<x/>", Some("iso-2022-kr")), None);
}

#[test]
fn parse_builds_the_document_and_reports_its_encoding_and_doctype() {
    let bytes =
        b"<?xml version='1.0' encoding='windows-1252'?><!DOCTYPE r SYSTEM 's'><r id='a'>\xe9</r>";
    let parsed = XmlDocument::parse(bytes, None, "https://example.test/doc.xml").expect("document");
    assert_eq!(parsed.encoding(), "windows-1252");
    assert_eq!(parsed.doctype_name().as_deref(), Some("r"));
    assert_eq!(parsed.doctype_system_id(), "s");
    let dom = parsed.into_handle();
    let element = u32::try_from(dom.get_element_by_id("a")).expect("element");
    assert_eq!(dom.text_content(element), "\u{e9}");
    assert!(XmlDocument::parse(b"<r>", None, "https://example.test/").is_none());
}

#[test]
fn a_string_is_parsed_whatever_encoding_it_declares() {
    let text = "\u{feff}<?xml version='1.0' encoding='windows-1252'?><!DOCTYPE r><r>\u{e9}</r>";
    let parsed = DomHandle::parse_xml(text, "https://example.test/");
    assert_eq!(parsed.encoding(), "UTF-8");
    assert_eq!(parsed.error(), None);
    assert_eq!(parsed.doctype_name().as_deref(), Some("r"));
    assert_eq!(serialized(&parsed.into_handle()), ["<r>\u{e9}</r>"]);
}

/// The names in the document of a string that is not well-formed, without the XHTML namespace.
/// The error's text is in none of them.
fn names_with_error(text: &str) -> String {
    let parsed = DomHandle::parse_xml(text, "https://example.test/");
    let message = parsed.error().expect("error");
    let dom = parsed.into_handle();
    let error = dom.query_selector("parsererror").expect("selector");
    let error = u32::try_from(error).expect("element");
    assert!(dom.text_content(error).contains(&message), "{text:?}");
    element_names(&dom)
        .join(" ")
        .replace(&format!("{{{XHTML}}}"), "")
        .replace("parsererror h3 div h3", "ERROR")
}

#[test]
fn a_string_that_is_not_well_formed_keeps_what_was_read_and_reports_the_error() {
    let svg = "{http://www.w3.org/2000/svg}";
    let in_page = |rest: &str| {
        let names = rest.split(' ').map(|name| format!(" {svg}{name}"));
        format!("html head style body ERROR{}", names.collect::<String>())
    };
    for (text, names) in [
        ("<svg><broken", "{}svg ERROR {}broken".to_string()),
        ("<r><a>t</b><c/></r>", "{}r ERROR {}a".to_string()),
        ("<r>\n<a/>\u{e9}&nbsp;<c/></r>", "{}r ERROR {}a".to_string()),
        ("<r><a/><b x=1/></r>", "{}r ERROR {}a".to_string()),
        ("<r><a/>", "{}r ERROR {}a".to_string()),
        ("<r><a/><p:b/><c/></r>", "{}r ERROR {}a".to_string()),
        ("<a><b/><c x:y='1'/></a>", "{}a ERROR {}b".to_string()),
        ("<a/><b/>", "{}a ERROR".to_string()),
        ("", "html body ERROR".to_string()),
        ("junk<r/>", "html body ERROR".to_string()),
        (
            "<html xmlns='http://www.w3.org/1999/xhtml'><body><p>a & b</p></body></html>",
            "html ERROR body p".to_string(),
        ),
        (
            "<svg xmlns='http://www.w3.org/2000/svg'><g/><broken",
            in_page("svg g broken"),
        ),
        (
            "<svg xmlns='http://www.w3.org/2000/svg'><g/><use xlink:href='#a'/><g/></svg>",
            in_page("svg g"),
        ),
        (
            "<svg xmlns='http://www.w3.org/2000/svg'><text>a&nbsp;b</text></svg>",
            in_page("svg text"),
        ),
    ] {
        assert_eq!(names_with_error(text), names, "{text:?}");
    }
}

#[test]
fn a_string_nested_too_deep_to_check_is_no_error() {
    let deep = "<a>".repeat(MAX_NESTING + 1) + &"</a>".repeat(MAX_NESTING + 1);
    let parsed = DomHandle::parse_xml(&deep, "https://example.test/");
    assert_eq!(parsed.error(), None);
    assert_eq!(element_names(&parsed.into_handle()).len(), MAX_NESTING + 1);
}

#[test]
fn the_document_keeps_names_namespaces_and_prefixes() {
    let dom = parse(concat!(
        "<?xml version='1.0'?><!-- lead --><?pi data?>\n",
        "<r xmlns='urn:d' xmlns:p='urn:p' a='1' p:b='2' xml:lang='en'>",
        "<p:x><y xmlns=''>t&amp;<![CDATA[<c>]]></y></p:x><!-- in --></r>",
    ));
    assert_eq!(
        serialized(&dom),
        [
            "<!-- lead -->".to_string(),
            concat!(
                r#"<r xmlns="urn:d" xmlns:p="urn:p" a="1" p:b="2" xml:lang="en">"#,
                r#"<p:x><y xmlns="">t&amp;&lt;c&gt;</y></p:x><!-- in --></r>"#,
            )
            .to_string(),
        ]
    );
    assert_eq!(element_names(&dom), ["{urn:d}r", "p:{urn:p}x", "{}y"]);
}

#[test]
fn entity_replacement_text_builds_elements() {
    let dom = parse(r#"<!DOCTYPE r [<!ENTITY e "<p:i xmlns:p='urn:p'>v</p:i>">]><r>&e;</r>"#);
    assert_eq!(serialized(&dom), [r#"<r><p:i xmlns:p="urn:p">v</p:i></r>"#]);
    assert_eq!(element_names(&dom), ["{}r", "p:{urn:p}i"]);
}

#[test]
fn nesting_deeper_than_the_limit_gives_no_document() {
    // roxmltree recurses per level, and unoptimized test builds use far more stack per frame.
    let run = std::thread::Builder::new().stack_size(64 << 20).spawn(|| {
        let nested = |depth: usize| "<a>".repeat(depth) + &"</a>".repeat(depth);
        let dom = parse(&nested(MAX_NESTING));
        let mut id = dom.child_ids(0)[0];
        for _ in 1..MAX_NESTING {
            id = dom.child_ids(id)[0];
        }
        assert!(dom.child_ids(id).is_empty());
        let deeper = nested(MAX_NESTING + 1);
        assert!(XmlDocument::parse(deeper.as_bytes(), None, "https://e.test/").is_none());
    });
    run.expect("thread").join().expect("deep parse");
}

#[test]
fn the_nesting_bound_reads_quotes_comments_and_entity_text() {
    assert_eq!(nesting_bound("<a><b/><c x='/>'><d></d></c></a>"), 3);
    assert_eq!(nesting_bound("<a x=\"/>\"><a x='/>'><a/></a></a>"), 2);
    assert_eq!(
        nesting_bound("<a><!-- <b><b> --><![CDATA[<c>]]><?p <d>?></a>"),
        1
    );
    assert_eq!(
        nesting_bound("<!DOCTYPE r [<!-- it's --><!ENTITY e '<x><y/></x>'>]><r>&e;</r>"),
        1 + ENTITY_DEPTH_LIMIT
    );
}

#[test]
fn the_nesting_bound_counts_the_deepest_literal_once_per_expansion() {
    let depth = MAX_NESTING / ENTITY_DEPTH_LIMIT + 1;
    let looping = format!(
        "<!DOCTYPE r [<!ENTITY e '{}&e;{}'>]><r>&e;</r>",
        "<a>".repeat(depth),
        "</a>".repeat(depth)
    );
    assert!(nesting_bound(&looping) > MAX_NESTING);
    assert!(!well_formed(&looping));
    let siblings: String = (0..MAX_NESTING)
        .map(|i| format!("<!ENTITY e{i} '<x></x>'>"))
        .collect();
    let unreferenced = format!("<!DOCTYPE r [{siblings}]><r/>");
    assert_eq!(nesting_bound(&unreferenced), ENTITY_DEPTH_LIMIT);
    assert!(well_formed(&unreferenced));
}

#[test]
fn entities_that_expand_without_a_limit_are_rejected() {
    let nested = "[<!ENTITY a 'xx'><!ENTITY b '&a;&a;'>]><r>&b;</r>";
    let huge = format!(
        "[<!ENTITY a '{}'>]><r>{}</r>",
        "x".repeat(64 * 1024),
        "&a;".repeat(1024)
    );
    for subset in [nested, huge.as_str()] {
        for before in ["", "\u{feff}", "<!-- <!DOCTYPE r> -->"] {
            assert!(!well_formed(&format!("{before}<!DOCTYPE r {subset}")));
        }
    }
    assert!(!well_formed(
        "<!DOCTYPE r [<!--> \" --><!ENTITY a \"xx\"><!ENTITY b \"&a;\">]><r>&b;</r>"
    ));
    assert!(!well_formed(
        "<!DOCTYPE r [<!ENTITY a '&#38;b;'>]><r>&a;</r>"
    ));
    assert!(well_formed(
        "<!DOCTYPE r [<!ENTITY nbsp '&#160;'><!ENTITY ns 'http://www.w3.org/2000/svg'>]><r x='&ns;'>&nbsp;</r>"
    ));
}

#[test]
fn an_xml_prefix_declaration_keeps_its_namespace() {
    let dom = parse("<r xmlns:xml='http://www.w3.org/XML/1998/namespace'/>");
    assert_eq!(
        serialized(&dom),
        [r#"<r xmlns:xml="http://www.w3.org/XML/1998/namespace"/>"#]
    );
}

#[test]
fn import_subtree_keeps_names_and_lists_the_copied_elements() {
    let source = parse("<r xmlns:p='urn:p'><p:x xml:id='a'>t<y/></p:x></r>");
    let root = source.child_ids(0)[0];
    let x = source.child_ids(root)[0];
    let dest = DomHandle::new("<p></p>", "https://example.test/");
    let copied = dest.import_subtree(&source, x);
    assert_eq!(copied.len(), 2);
    assert_eq!(
        dest.element_name(copied[0]),
        Some(vec!["urn:p".to_string(), "p".to_string(), "x".to_string()])
    );
    assert_eq!(
        dest.element_name(copied[1]),
        Some(vec![String::new(), String::new(), "y".to_string()])
    );
    assert_eq!(
        dest.serialize_xml(copied[0], ""),
        r#"<p:x xmlns:p="urn:p" xml:id="a">t<y/></p:x>"#
    );
    assert!(dest.import_subtree(&dest, copied[0]).is_empty());
}

#[test]
fn import_subtree_translates_attribute_names_between_documents() {
    // The two documents learn attribute names in a different order, so a copied key is wrong.
    let source = DomHandle::new(
        "<!doctype html><div id='s' data-x='one'></div>",
        "https://example.test/",
    );
    let dest = DomHandle::new(
        "<!doctype html><p title='t' class='c'></p>",
        "https://example.test/",
    );
    let src = u32::try_from(source.query_selector("#s").expect("source div")).expect("id");
    let copied = dest.import_subtree(&source, src);
    assert_eq!(copied.len(), 1);
    let body = u32::try_from(dest.query_selector("body").expect("body")).expect("body id");
    assert!(dest.append_child_node(body, copied[0]));
    assert_eq!(
        dest.outer_html(copied[0]),
        "<div id=\"s\" data-x=\"one\"></div>"
    );
    assert_eq!(
        dest.query_selector("[data-x]").expect("query"),
        copied[0] as i32
    );
    let node = dest.resolve_node_id(copied[0]).expect("copied node");
    let doc = dest.doc_for_test().borrow();
    assert_eq!(
        doc.attr(node, &html5ever::LocalName::from("data-x")),
        Some("one")
    );
    assert_eq!(doc.attr(node, &html5ever::local_name!("class")), None);
}
