use super::{
    parse_html, parse_with_options, parse_xml, ParseMode, ParseOptions, ParseStream, WaveTreeSink,
};
use crate::element::{NamespaceId, ShadowRootOptions};
use crate::{Document, NodeId, NodeKind, Viewport};
use html5ever::interface::{ElementFlags, NodeOrText, TreeSink};
use html5ever::tendril::StrTendril;
use html5ever::{local_name, ns, LocalName, QualName};
use style::context::QuirksMode as StyleQuirksMode;
use url::Url;

const NS: &str = "http://www.w3.org/1999/xhtml";

fn base_url() -> Url {
    Url::parse("https://example.test/").expect("static URL parses")
}

fn parse(html: &str) -> Document {
    parse_html(html, base_url(), Viewport::default())
}

fn find_element(doc: &Document, name: &str) -> Option<NodeId> {
    let mut stack = vec![doc.root()];
    while let Some(id) = stack.pop() {
        if doc
            .element(id)
            .is_some_and(|el| &**doc.tag_name(el) == name)
        {
            return Some(id);
        }
        let mut child = doc.links(id).and_then(|l| l.first_child());
        while let Some(child_id) = child {
            stack.push(child_id);
            child = doc.links(child_id).and_then(|l| l.next_sibling);
        }
    }
    None
}

fn first_child(doc: &Document, node: NodeId) -> NodeId {
    doc.links(node)
        .and_then(|l| l.first_child())
        .expect("node has a child")
}

#[test]
fn parses_html5_document_with_style_attributes_and_doctype() {
    let html = "<!doctype html><html><head><style>div { color: red; }</style></head>\
                    <body><div id=\"a\" class=\"x y\" style=\"width:10px\">hello</div></body></html>";
    let mut doc = parse(html);
    assert!(!doc.is_xml());
    assert_eq!(doc.quirks_mode(), StyleQuirksMode::NoQuirks);
    let doctype = doc.doctype_node().expect("doctype node exists");
    assert_eq!(
        doc.doctype_info(doctype).map(|d| d.name.as_str()),
        Some("html")
    );
    assert_eq!(doc.author_stylesheets.len(), 1);
    let div = find_element(&doc, "div").expect("div exists");
    let el = doc.element(div).expect("element data");
    assert_eq!(el.classes(doc.attr_pool()).len(), 2);
    assert!(el.inline_style().is_none());
    assert_eq!(doc.attr(div, &local_name!("style")), Some("width:10px"));
    doc.resolve_styles();
    let el = doc.element(div).expect("element data");
    assert!(el.inline_style().is_some());
    let child = first_child(&doc, div);
    assert_eq!(doc.text(child), Some("hello"));
    let quirks = parse("<html><body><p>x</p></body></html>");
    assert_eq!(quirks.quirks_mode(), StyleQuirksMode::Quirks);
}

#[test]
fn template_contents_are_inert_and_style_inside_does_not_register() {
    let html = "<!doctype html><html><head><style>body { color: red; }</style></head>\
                    <body><template><style>p { color: blue; }</style>\
                    <div>x</div></template></body></html>";
    let doc = parse(html);
    assert_eq!(doc.author_stylesheets.len(), 1);
    let template = find_element(&doc, "template").expect("template exists");
    let contents = doc
        .element(template)
        .and_then(|el| el.template_contents())
        .expect("template contents");
    assert!(doc
        .links(contents)
        .is_some_and(|l| l.kind == NodeKind::Document));
    assert_eq!(doc.links(template).and_then(|l| l.first_child()), None);
    assert!(find_element(&doc, "div").is_none());
}

#[test]
fn html_parse_routing_keeps_minified_html() {
    let xhtml_input =
        format!("<?xml version=\"1.0\"?><html xmlns=\"{NS}\"><body><p>hi</p></body></html>");
    let forced_html = parse_with_options(
        &xhtml_input,
        base_url(),
        Viewport::default(),
        ParseOptions::default(),
    );
    assert!(!forced_html.is_xml());
    assert!(!parse_html(&xhtml_input, base_url(), Viewport::default()).is_xml());
    let html = parse_html(
        &format!("<!doctype html><html><body><p>xhtml and xmlns=\"{NS}\"</p></body></html>"),
        base_url(),
        Viewport::default(),
    );
    assert!(!html.is_xml());
    let p = find_element(&html, "p").expect("p exists");
    let expected = format!("xhtml and xmlns=\"{NS}\"");
    assert_eq!(html.text(first_child(&html, p)), Some(expected.as_str()));
    assert!(parse_xml("<root><child/></root>", base_url(), Viewport::default()).is_xml());
}

#[test]
fn the_caller_picks_the_parser_not_the_text() {
    let xhtml_text = format!(
        "<?xml version=\"1.0\"?><html xmlns=\"{NS}\"><head><title>t</title></head>\
             <body><p>a<p>b</body></html>"
    );
    let mut stream = ParseStream::new(base_url(), Viewport::default(), true, false);
    stream.feed(xhtml_text.as_bytes());
    let doc = stream.finish();
    assert!(!doc.is_xml());
    let body = find_element(&doc, "body").expect("body exists");
    let mut ps = 0usize;
    let mut child = doc.links(body).and_then(|links| links.first_child());
    while let Some(id) = child {
        if doc.is_html_tag(id, &local_name!("p")) {
            ps += 1;
        }
        child = doc.links(id).and_then(|links| links.next_sibling);
    }
    assert_eq!(ps, 2, "Chrome keeps two sibling p elements");
    let mut xml = ParseStream::new(base_url(), Viewport::default(), true, true);
    xml.feed(b"<html><body><p>a</p></body></html>");
    assert!(xml.finish().is_xml());
}

#[test]
fn html_mode_never_sniffs_xml_and_respects_scripting_flag() {
    let xml_input =
        format!("<?xml version=\"1.0\"?><html xmlns=\"{NS}\"><body><p>hi</p></body></html>");
    let html = parse_with_options(
        &xml_input,
        base_url(),
        Viewport::default(),
        ParseOptions::default(),
    );
    assert!(!html.is_xml());
    let p = find_element(&html, "p").expect("p exists");
    assert_eq!(html.text(first_child(&html, p)), Some("hi"));

    let no_script = parse_with_options(
        "<!doctype html><html><body><noscript><div id=\"ns\"></div></noscript></body></html>",
        base_url(),
        Viewport::default(),
        ParseOptions {
            mode: ParseMode::Html,
            scripting_enabled: false,
        },
    );
    assert!(find_by_id(&no_script, "div", "ns").is_some());
    let scripted = parse_with_options(
        "<!doctype html><html><body><noscript><div id=\"ns\"></div></noscript></body></html>",
        base_url(),
        Viewport::default(),
        ParseOptions::default(),
    );
    assert!(find_by_id(&scripted, "div", "ns").is_none());
}

#[test]
fn fragment_parsing_uses_context_element_rules() {
    let mut doc = Document::new();
    let table = doc.create_element(LocalName::from("table"), NamespaceId::Html, None);
    let frag = doc.parse_fragment(
        "<tr><td>x",
        LocalName::from("table"),
        NamespaceId::Html,
        true,
    );
    assert_eq!(doc.links(frag).map(|l| l.kind), Some(NodeKind::Document));
    let html = doc.outer_html(frag);
    assert!(
        html.contains("<tbody><tr><td>x</td></tr></tbody>"),
        "{html}"
    );
    assert!(doc.links(table).is_some());
}

#[test]
fn declarative_shadow_root_moves_template_contents_into_shadow() {
    let doc = parse(
        "<!doctype html><html><body>\
             <div id=\"host\"><template shadowrootmode=\"open\">\
             <span id=\"inner\">hi</span></template></div>\
             </body></html>",
    );
    let host = find_by_id(&doc, "div", "host").expect("host exists");
    let shadow = doc
        .element(host)
        .and_then(|el| el.shadow_root())
        .expect("shadow root attached");
    assert!(find_element(&doc, "template").is_none());
    assert_eq!(doc.links(host).and_then(|l| l.first_child()), None);
    let inner = doc
        .links(shadow)
        .and_then(|links| links.first_child())
        .expect("shadow child exists");
    assert_eq!(doc.attr(inner, &local_name!("id")), Some("inner"));
    assert_eq!(doc.links(inner).and_then(|l| l.parent), Some(shadow));
}

#[test]
fn declarative_shadow_root_keeps_its_declared_options() {
    let doc = parse(
        "<!doctype html><html><body>\
             <div id=\"all\"><template shadowrootmode=\"open\" shadowrootdelegatesfocus \
             shadowrootserializable shadowrootclonable></template></div>\
             <div id=\"none\"><template shadowrootmode=\"open\"></template></div>\
             </body></html>",
    );
    let options = |id: &str| {
        let host = find_by_id(&doc, "div", id).expect("host exists");
        let shadow = doc
            .element(host)
            .and_then(|el| el.shadow_root())
            .expect("shadow root attached");
        doc.shadow_root_data(shadow).expect("shadow data").options
    };
    assert_eq!(
        options("all"),
        ShadowRootOptions {
            delegates_focus: true,
            serializable: true,
            clonable: true,
        }
    );
    assert_eq!(options("none"), ShadowRootOptions::default());
}

fn find_by_id(doc: &Document, name: &str, id: &str) -> Option<NodeId> {
    let mut stack = vec![doc.root()];
    while let Some(node) = stack.pop() {
        if doc
            .element(node)
            .is_some_and(|el| &**doc.tag_name(el) == name)
            && doc.attr(node, &local_name!("id")) == Some(id)
        {
            return Some(node);
        }
        let mut child = doc.last_child(node);
        while let Some(child_id) = child {
            stack.push(child_id);
            child = doc.prev_sibling(child_id);
        }
    }
    None
}

#[test]
fn style_type_media_owner_and_tree_order_lifecycle() {
    use style::color::AbsoluteColor;
    let mut doc = parse(
        "<!doctype html><html><head>\
             <style id=\"a\">p{color:red}</style>\
             <style type=\"text/plain\">p{color:blue}</style>\
             <style id=\"c\" type=\"TEXT/CSS\">p{color:orange}</style>\
             <style media=\"print\">p{color:yellow}</style>\
             <style id=\"b\" media=\"screen\">p{color:green}</style>\
             </head><body><p>x</p></body></html>",
    );
    assert_eq!(doc.author_stylesheets.len(), 4);
    assert_eq!(doc.author_stylesheets().count(), 4);
    assert_eq!(doc.author_stylesheet_media(0), None);
    assert_eq!(doc.author_stylesheet_media(2), Some("print"));
    assert_eq!(doc.author_stylesheet_media(3), Some("screen"));
    let p = find_element(&doc, "p").expect("p exists");
    doc.resolve_styles();
    let color = |doc: &Document| *doc.computed_style(p).expect("style").get_color();
    assert_eq!(color(&doc), AbsoluteColor::srgb_legacy(0, 128, 0, 1.0));

    let style_a = find_by_id(&doc, "style", "a").expect("style a");
    let style_b = find_by_id(&doc, "style", "b").expect("style b");
    let style_c = find_by_id(&doc, "style", "c").expect("style c");
    let text_a = first_child(&doc, style_a);
    assert!(doc.set_text(text_a, "p{color:rgb(0,0,255)}"));
    doc.update_style_element(style_a);
    doc.resolve_styles();
    assert_eq!(color(&doc), AbsoluteColor::srgb_legacy(0, 128, 0, 1.0));

    let text_b = first_child(&doc, style_b);
    assert!(doc.set_text(text_b, "p{color:rgb(255,0,255)}"));
    doc.update_style_element(style_b);
    doc.resolve_styles();
    assert_eq!(color(&doc), AbsoluteColor::srgb_legacy(255, 0, 255, 1.0));

    assert!(doc.remove_stylesheet_for_node(style_b));
    doc.resolve_styles();
    assert_eq!(color(&doc), AbsoluteColor::srgb_legacy(255, 165, 0, 1.0));
    assert!(doc.remove_stylesheet_for_node(style_c));
    doc.resolve_styles();
    assert_eq!(color(&doc), AbsoluteColor::srgb_legacy(0, 0, 255, 1.0));
    assert!(!doc.remove_stylesheet_for_node(style_b));
}

#[test]
fn first_base_href_resolves_against_document_url_and_skips_inert_trees() {
    let html = "<!doctype html><html><head>\
                    <template><base href=\"/tpl/\"></template>\
                    <svg><base href=\"/svg/\"></base></svg>\
                    <base href=\"/first/\"><base href=\"/second/\">\
                    </head><body></body></html>";
    let doc = parse(html);
    assert_eq!(doc.document_url().as_str(), "https://example.test/");
    assert_eq!(doc.base_url().as_str(), "https://example.test/first/");

    let mut updated = parse("<!doctype html><html></html>");
    updated.set_base_url(Url::parse("https://example.test/sub/").expect("url"));
    assert_eq!(updated.document_url().as_str(), "https://example.test/");
    assert_eq!(updated.base_url().as_str(), "https://example.test/sub/");
}

#[test]
fn font_face_rules_are_collected_from_author_stylesheets() {
    let mut doc = parse(
        "<!doctype html><html><head><style>\
             @font-face { font-family: \"X\"; src: url(\"x.woff2\"); }\
             p { color: red; }</style></head></html>",
    );
    assert_eq!(doc.collect_font_face_rules().len(), 1);
}

#[test]
fn deep_nested_div_parse_is_time_bounded() {
    use std::time::Instant;
    let mut html = String::from("<!doctype html><html><body>");
    for _ in 0..20_000 {
        html.push_str("<div>");
    }
    for _ in 0..20_000 {
        html.push_str("</div>");
    }
    html.push_str("</body></html>");
    let started = Instant::now();
    let doc = parse(&html);
    assert!(doc.live_node_count() > 20_000);
    assert!(
        started.elapsed().as_secs() < 10,
        "deep parse took {:?}",
        started.elapsed()
    );
}

#[test]
fn foster_parented_divs_parse_is_time_bounded() {
    use std::time::Instant;
    let mut html = String::from("<!doctype html><html><body><table>");
    for _ in 0..20_000 {
        html.push_str("<div>x</div>");
    }
    html.push_str("</table></body></html>");
    let started = Instant::now();
    let doc = parse(&html);
    assert!(doc.live_node_count() > 20_000);
    assert!(
        started.elapsed().as_secs() < 10,
        "foster parse took {:?}",
        started.elapsed()
    );
}

#[test]
fn many_style_elements_parse_is_time_bounded() {
    use std::time::Instant;
    let mut html = String::from("<!doctype html><html><head>");
    for _ in 0..2_000 {
        html.push_str("<style>p{color:red}</style>");
    }
    html.push_str("</head><body><p>x</p></body></html>");
    let started = Instant::now();
    let doc = parse(&html);
    assert_eq!(doc.author_stylesheets.len(), 2_000);
    assert!(
        started.elapsed().as_secs() < 10,
        "style parse took {:?}",
        started.elapsed()
    );
}

#[test]
fn declarative_shadow_rejects_disallowed_hosts_and_accepts_case_insensitive_mode() {
    let doc = parse(
            "<!doctype html><html><body>\
             <a id=\"link\"><template shadowrootmode=\"open\"><span id=\"inner\">x</span></template></a>\
             <div id=\"host\"><template shadowrootmode=\"ClOsEd\"><em id=\"inside\">y</em></template></div>\
             </body></html>",
        );
    let link = find_by_id(&doc, "a", "link").expect("link");
    assert!(doc.element(link).and_then(|el| el.shadow_root()).is_none());
    assert!(find_element(&doc, "template").is_some());
    let host = find_by_id(&doc, "div", "host").expect("host");
    let shadow = doc
        .element(host)
        .and_then(|el| el.shadow_root())
        .expect("shadow root attached");
    assert_eq!(
        doc.shadow_root_data(shadow).map(|data| data.mode),
        Some(crate::element::ShadowRootMode::Closed)
    );
    let inside = doc
        .links(shadow)
        .and_then(|links| links.first_child())
        .expect("shadow child");
    assert_eq!(doc.attr(inside, &local_name!("id")), Some("inside"));
    assert_eq!(
        doc.links(inside).and_then(|links| links.parent),
        Some(shadow)
    );
}

#[test]
fn writing_the_base_href_moves_the_epoch_when_the_base_url_stays_equal() {
    let mut doc = parse("<!doctype html><html><head><base href=\"file:///C:/a/b\"></head></html>");
    let base = find_element(&doc, "base").expect("base");
    let (epoch, url) = (doc.base_epoch(), doc.base_url().clone());
    let href = LocalName::from("href");
    doc.set_attr(base, href, NamespaceId::None, None, "file://h/C:/a/b");
    assert_eq!(
        doc.base_url(),
        &url,
        "the url crate drops a host before a drive letter"
    );
    assert_ne!(doc.base_epoch(), epoch, "baseURI must be resolved again");
}

#[test]
fn base_href_updates_dynamically_and_allows_foreign_object() {
    let mut doc = parse("<!doctype html><html><head></head><body></body></html>");
    let head = find_element(&doc, "head").expect("head");
    let base = doc.create_element(LocalName::from("base"), NamespaceId::Html, None);
    doc.set_attr(
        base,
        LocalName::from("href"),
        NamespaceId::None,
        None,
        "/first/",
    );
    doc.append_child(head, base);
    assert_eq!(doc.base_url().as_str(), "https://example.test/first/");
    assert_eq!(doc.document_url().as_str(), "https://example.test/");
    doc.set_attr(
        base,
        LocalName::from("href"),
        NamespaceId::None,
        None,
        "/second/",
    );
    assert_eq!(doc.base_url().as_str(), "https://example.test/second/");
    let second = doc.create_element(LocalName::from("base"), NamespaceId::Html, None);
    doc.set_attr(
        second,
        LocalName::from("href"),
        NamespaceId::None,
        None,
        "/third/",
    );
    doc.append_child(head, second);
    assert_eq!(doc.base_url().as_str(), "https://example.test/second/");
    doc.remove_node(base);
    assert_eq!(doc.base_url().as_str(), "https://example.test/third/");
    assert!(doc.remove_attr(second, &LocalName::from("href"), NamespaceId::None));
    assert_eq!(doc.base_url().as_str(), "https://example.test/");

    let foreign = parse(
        "<!doctype html><html><body>\
             <svg><foreignObject><base href=\"/fo/\"></foreignObject></svg>\
             </body></html>",
    );
    assert_eq!(foreign.base_url().as_str(), "https://example.test/fo/");
}

#[test]
fn duplicate_custom_namespace_attributes_keep_distinct_uris() {
    let doc = parse_xml(
        "<root xmlns:a=\"urn:a\" xmlns:b=\"urn:b\" a:id=\"1\" b:id=\"2\"/>",
        base_url(),
        Viewport::default(),
    );
    let root = find_element(&doc, "root").expect("root");
    let el = doc.element(root).expect("root element");
    let attrs = el.attrs(doc.attr_pool());
    let ids: Vec<(&str, &str, &str)> = attrs
        .iter()
        .enumerate()
        .filter(|(_, attr)| &**doc.attr_pool().names.name(attr.name) == "id")
        .map(|(index, attr)| {
            let slot = el.attr_start + index as u32;
            (
                doc.attr_pool()
                    .prefix(slot)
                    .map(|p| p.as_ref())
                    .unwrap_or(""),
                doc.attr_pool()
                    .custom_attr_ns(slot)
                    .map(|ns| ns.as_str())
                    .unwrap_or(""),
                doc.strings().get(attr.value),
            )
        })
        .collect();
    assert_eq!(ids.len(), 2, "{ids:?}");
    assert!(ids.contains(&("a", "urn:a", "1")), "{ids:?}");
    assert!(ids.contains(&("b", "urn:b", "2")), "{ids:?}");
    let html = doc.outer_html(root);
    assert!(html.contains("xmlns:a=\"urn:a\""), "{html}");
    assert!(html.contains("xmlns:b=\"urn:b\""), "{html}");
    assert!(html.contains("a:id=\"1\""), "{html}");
    assert!(html.contains("b:id=\"2\""), "{html}");
}

#[test]
fn many_options_parse_is_time_bounded_and_selects_one_option() {
    use std::time::Instant;
    let mut html = String::from("<!doctype html><html><body><select required>");
    for i in 0..20_000 {
        html.push_str(&format!("<option>o{i}</option>"));
    }
    html.push_str("</select></body></html>");
    let started = Instant::now();
    let doc = parse(&html);
    assert!(
        started.elapsed().as_secs() < 10,
        "option parse took {:?}",
        started.elapsed()
    );
    let select = find_element(&doc, "select").expect("select");
    assert_eq!(
        crate::stylo_bridge::matches_selector(&doc, select, ":valid"),
        Ok(true)
    );
    let mut checked = 0;
    let mut stack = vec![select];
    while let Some(id) = stack.pop() {
        if doc
            .element(id)
            .is_some_and(|el| *doc.tag_name(el) == local_name!("option"))
            && doc
                .element(id)
                .is_some_and(|el| el.state().contains(stylo_dom::ElementState::CHECKED))
        {
            checked += 1;
        }
        let mut child = doc.last_child(id);
        while let Some(child_id) = child {
            stack.push(child_id);
            child = doc.prev_sibling(child_id);
        }
    }
    assert_eq!(checked, 1);
}

#[test]
fn deep_contenteditable_parse_is_time_bounded() {
    use std::time::Instant;
    let mut html = String::from("<!doctype html><html><body>");
    for _ in 0..4_000 {
        html.push_str("<div contenteditable=\"true\">");
    }
    html.push('x');
    for _ in 0..4_000 {
        html.push_str("</div>");
    }
    html.push_str("</body></html>");
    let started = Instant::now();
    let doc = parse(&html);
    assert!(
        started.elapsed().as_secs() < 10,
        "contenteditable parse took {:?}",
        started.elapsed()
    );
    let body = find_element(&doc, "body").expect("body");
    let deepest = find_element(&doc, "div").expect("div");
    assert!(doc
        .element(deepest)
        .expect("div")
        .state()
        .contains(stylo_dom::ElementState::READWRITE));
    assert!(doc.links(body).is_some());
}

#[test]
fn many_base_elements_parse_is_time_bounded_and_track_first() {
    use std::time::Instant;
    let mut html = String::from("<!doctype html><html><head>");
    for i in 0..10_000 {
        html.push_str(&format!("<base href=\"/b{i}/\">"));
    }
    html.push_str("</head><body></body></html>");
    let started = Instant::now();
    let mut doc = parse(&html);
    assert!(
        started.elapsed().as_secs() < 10,
        "base parse took {:?}",
        started.elapsed()
    );
    assert_eq!(doc.base_url().as_str(), "https://example.test/b0/");
    let head = find_element(&doc, "head").expect("head");
    let first = doc
        .links(head)
        .and_then(|links| links.first_child())
        .expect("first base");
    doc.remove_node(first);
    assert_eq!(doc.base_url().as_str(), "https://example.test/b1/");
    let inserted = doc.create_element(LocalName::from("base"), NamespaceId::Html, None);
    doc.set_attr(
        inserted,
        LocalName::from("href"),
        NamespaceId::None,
        None,
        "/before/",
    );
    let current_first = doc
        .links(head)
        .and_then(|links| links.first_child())
        .expect("current first base");
    assert!(doc.insert_before(current_first, inserted));
    assert_eq!(doc.base_url().as_str(), "https://example.test/before/");
}

#[test]
fn template_style_is_not_counted_as_connected_style() {
    let doc = parse(
            "<!doctype html><html><head><template><style>p{color:red}</style></template></head><body><p>x</p></body></html>",
        );
    assert!(!doc.has_style_elements());
    let styled = parse(
        "<!doctype html><html><head><style>p{color:red}</style></head><body><p>x</p></body></html>",
    );
    assert!(styled.has_style_elements());
}

#[test]
fn adjacent_text_chunks_coalesce_into_one_text_node() {
    let doc = {
        let sink = WaveTreeSink::new(Box::new(Document::new()));
        let document = sink.get_document();
        let name = QualName::new(None, ns!(html), LocalName::from("div"));
        let div = sink.create_element(name, Vec::new(), ElementFlags::default());
        TreeSink::append(&sink, &document, NodeOrText::AppendNode(div.clone()));
        let first = NodeOrText::AppendText(StrTendril::from_slice("hello"));
        TreeSink::append(&sink, &div, first);
        let second = NodeOrText::AppendText(StrTendril::from_slice(" world"));
        TreeSink::append(&sink, &div, second);
        *TreeSink::finish(sink)
    };
    let div = find_element(&doc, "div").expect("div exists");
    let first = first_child(&doc, div);
    assert_eq!(doc.text(first), Some("hello world"));
}

#[test]
fn many_hrefless_base_elements_parse_is_time_bounded() {
    use std::time::Instant;
    let mut html = String::from("<!doctype html><html><head>");
    for _ in 0..10_000 {
        html.push_str("<base>");
    }
    html.push_str("</head><body>");
    for _ in 0..10_000 {
        html.push_str("<div>x</div>");
    }
    html.push_str("</body></html>");
    let started = Instant::now();
    let doc = parse(&html);
    let elapsed = started.elapsed();
    assert!(doc.live_node_count() > 20_000);
    assert_eq!(doc.base_url().as_str(), "https://example.test/");
    assert!(elapsed.as_secs_f64() < 1.0, "base parse took {elapsed:?}");
}

#[test]
fn fragment_parsing_disables_declarative_shadow_roots() {
    let mut doc = Document::new();
    let frag = doc.parse_fragment(
        "<div id=\"host\"><template shadowrootmode=\"open\">\
             <span id=\"inner\">x</span></template></div>",
        LocalName::from("div"),
        NamespaceId::Html,
        true,
    );
    let mut host = None;
    let mut stack = vec![frag];
    while let Some(id) = stack.pop() {
        if doc.attr(id, &local_name!("id")) == Some("host") {
            host = Some(id);
        }
        let mut child = doc.last_child(id);
        while let Some(child_id) = child {
            stack.push(child_id);
            child = doc.prev_sibling(child_id);
        }
    }
    let host = host.expect("host exists");
    assert!(doc.element(host).and_then(|el| el.shadow_root()).is_none());
    let html = doc.outer_html(frag);
    assert!(
        html.contains("<template shadowrootmode=\"open\">"),
        "{html}"
    );
    assert!(html.contains("<span id=\"inner\">x</span>"), "{html}");
}

#[test]
fn selectedcontent_clones_selected_option_children() {
    let doc = parse(
        "<!doctype html><html><body>\
             <select id=\"s\"><button><selectedcontent id=\"sc\"></selectedcontent></button>\
             <option id=\"a\">Alpha</option>\
             <option id=\"b\" selected><span>Beta</span></option></select>\
             <select id=\"s2\"><button><selectedcontent id=\"sc2\"></selectedcontent></button>\
             <option>First</option><option>Second</option></select>\
             </body></html>",
    );
    let sc = find_by_id(&doc, "selectedcontent", "sc").expect("sc");
    assert_eq!(doc.inner_html(sc), "<span>Beta</span>");
    let sc2 = find_by_id(&doc, "selectedcontent", "sc2").expect("sc2");
    assert_eq!(doc.inner_html(sc2), "First");

    let mut runtime = parse(
        "<!doctype html><html><body><select id=\"s3\">\
             <selectedcontent id=\"sc3\"></selectedcontent>\
             <option id=\"a3\">One</option><option id=\"b3\">Two</option>\
             </select></body></html>",
    );
    let sc3 = find_by_id(&runtime, "selectedcontent", "sc3").expect("sc3");
    let b3 = find_by_id(&runtime, "option", "b3").expect("b3");
    assert_eq!(runtime.inner_html(sc3), "One");
    assert!(runtime.set_attr(b3, LocalName::from("selected"), NamespaceId::None, None, ""));
    assert_eq!(runtime.inner_html(sc3), "Two");
}

#[test]
fn selectedcontent_clones_many_option_children() {
    let mut html = String::from(
            "<!doctype html><html><body><select><button><selectedcontent id=\"sc\"></selectedcontent></button><option id=\"o\" selected>",
        );
    for _ in 0..1200 {
        html.push_str("<span></span>");
    }
    html.push_str("</option></select></body></html>");
    let doc = parse(&html);
    let sc = find_by_id(&doc, "selectedcontent", "sc").expect("sc");
    assert_eq!(doc.inner_html(sc).matches("<span>").count(), 1200);
}

#[test]
fn selectedcontent_deep_nesting_no_overflow() {
    const DEPTH: usize = 3_000;
    let mut html = String::from(
            "<!doctype html><html><body><select><button><selectedcontent id=\"sc\"></selectedcontent></button><option id=\"o\">",
        );
    for _ in 0..DEPTH {
        html.push_str("<div>");
    }
    html.push('x');
    for _ in 0..DEPTH {
        html.push_str("</div>");
    }
    html.push_str("</option></select></body></html>");
    let doc = parse(&html);
    let sc = find_by_id(&doc, "selectedcontent", "sc").expect("sc");
    let mut depth = 0;
    let mut current = doc.links(sc).and_then(|l| l.first_child());
    while let Some(id) = current {
        if doc
            .element(id)
            .is_some_and(|el| *doc.tag_name(el) == local_name!("div"))
        {
            depth += 1;
        }
        current = doc.links(id).and_then(|l| l.first_child());
    }
    // The parser stops nesting at level 512, and the option's children start at level 4.
    assert_eq!(depth, 509);
}

/// Levels below `<html>`, by element id or text, recorded from Chrome 159.
#[test]
fn parser_nesting_stops_at_the_depth_chrome_allows() {
    let level = |doc: &Document, mut id: NodeId| {
        let mut level = 0;
        while let Some(parent) = doc.links(id).and_then(|links| links.parent) {
            level += 1;
            id = parent;
        }
        level - 1
    };
    let tail = "<i id=a>t1<b id=b>t2</b></i>";
    for (divs, a, b) in [
        (509, 511, 512),
        (510, 512, 512),
        (511, 512, 512),
        (600, 512, 512),
    ] {
        let doc = parse(&format!("<!doctype html>{}{tail}", "<div>".repeat(divs)));
        let a_id = find_by_id(&doc, "i", "a").expect("a");
        let b_id = find_by_id(&doc, "b", "b").expect("b");
        assert_eq!(
            (level(&doc, a_id), level(&doc, b_id)),
            (a, b),
            "{divs} divs"
        );
        for id in [a_id, b_id] {
            let text = doc.links(id).and_then(|links| links.first_child());
            assert!(text.is_some_and(|text| doc.element(text).is_none()));
        }
    }
    let doc = parse(&format!(
        "<!doctype html>{}<svg id=s><g id=g><path id=p></g></svg>",
        "<div>".repeat(511)
    ));
    for (name, id) in [("svg", "s"), ("g", "g"), ("path", "p")] {
        let node = find_by_id(&doc, name, id).expect(name);
        assert_eq!(level(&doc, node), 512, "{name}");
    }
}

#[test]
fn selectedcontent_10000_options_parse_linear() {
    use std::time::{Duration, Instant};
    fn build(count: usize) -> String {
        let mut html = String::from(
                "<!doctype html><html><body><select><button><selectedcontent id=\"sc\"></selectedcontent></button>",
            );
        for i in 0..count {
            html.push_str(&format!("<option>o{i}</option>"));
        }
        html.push_str("</select></body></html>");
        html
    }
    let html5 = build(5_000);
    let html10 = build(10_000);
    let started = Instant::now();
    let doc5 = parse(&html5);
    let t5 = started.elapsed();
    let started = Instant::now();
    let doc10 = parse(&html10);
    let t10 = started.elapsed();
    assert!(doc5.live_node_count() > 5_000);
    assert!(doc10.live_node_count() > 10_000);
    let sc = find_by_id(&doc10, "selectedcontent", "sc").expect("sc");
    assert_eq!(doc10.inner_html(sc), "o0");
    assert!(
        t10.as_secs_f64() < 2.0,
        "10k selectedcontent parse took {t10:?} (5k {t5:?})"
    );
    assert!(
        t10 < t5 * 5 + Duration::from_millis(100),
        "selectedcontent parse not linear: 5k {t5:?}, 10k {t10:?}"
    );
}

#[test]
fn selectedcontent_inside_option_does_not_expand() {
    let mut html = String::from("<!doctype html><html><body><select><option>");
    for _ in 0..64 {
        html.push_str("<selectedcontent></selectedcontent>");
    }
    html.push_str("</option></select></body></html>");
    let doc = parse(&html);
    assert!(
        doc.live_node_count() < 500,
        "node count {}",
        doc.live_node_count()
    );
}

#[test]
fn selectedcontent_template_shadow_and_omits_scripts_iframes() {
    let mut doc = parse(
        "<!doctype html><html><body><select id=\"s\">\
             <button><selectedcontent id=\"sc\"></selectedcontent></button>\
             <option id=\"o\" selected>\
             <script>alert(1)</script><iframe>f</iframe><embed><object></object>\
             <template id=\"tpl\"><span id=\"tpl_inner\">tpl</span></template>\
             <div id=\"host\"><template shadowrootmode=\"open\" shadowrootclonable>\
             <b id=\"shadow_inner\">shadow</b></template></div>\
             <span id=\"closed\"><template shadowrootmode=\"open\">\
             <i id=\"closed_inner\">no</i></template></span>\
             </option></select></body></html>",
    );
    let select = find_by_id(&doc, "select", "s").expect("select");
    let option = find_by_id(&doc, "option", "o").expect("option");
    let frame = doc.create_element(LocalName::from("frame"), NamespaceId::Html, None);
    doc.append_child(option, frame);
    super::sync_selectedcontent(&mut doc, select, Some(option));
    let sc = find_by_id(&doc, "selectedcontent", "sc").expect("sc");
    let mut tags = Vec::new();
    let mut stack = vec![sc];
    while let Some(id) = stack.pop() {
        let mut child = doc.last_child(id);
        while let Some(child_id) = child {
            child = doc.prev_sibling(child_id);
            if let Some(el) = doc.element(child_id) {
                tags.push(doc.tag_name(el).to_string());
                stack.push(child_id);
            }
        }
    }
    for skipped in ["script", "iframe", "embed", "object", "frame"] {
        assert!(!tags.iter().any(|tag| tag == skipped), "{tags:?}");
    }
    let tpl = doc
        .query_selector(sc, "template")
        .expect("query parses")
        .expect("template cloned");
    let contents = doc
        .element(tpl)
        .and_then(|el| el.template_contents())
        .expect("template contents cloned");
    let tpl_inner = doc
        .query_selector(contents, "#tpl_inner")
        .expect("query parses")
        .expect("template child cloned");
    assert_eq!(doc.inner_html(tpl_inner), "tpl");
    let host = doc
        .query_selector(sc, "#host")
        .expect("query parses")
        .expect("host cloned");
    let shadow = doc
        .element(host)
        .and_then(|el| el.shadow_root())
        .expect("clonable shadow cloned");
    assert!(doc
        .shadow_root_data(shadow)
        .is_some_and(|data| data.options.clonable));
    let shadow_inner = doc
        .query_selector(shadow, "#shadow_inner")
        .expect("query parses")
        .expect("shadow child cloned");
    assert_eq!(doc.inner_html(shadow_inner), "shadow");
    let closed = doc
        .query_selector(sc, "#closed")
        .expect("query parses")
        .expect("closed host cloned");
    assert!(doc
        .element(closed)
        .and_then(|el| el.shadow_root())
        .is_none());
}

#[test]
fn selectedcontent_cloned_option_not_an_option() {
    let mut doc = parse(
        "<!doctype html><html><body><select id=\"s\" required>\
             <button><selectedcontent id=\"sc\"></selectedcontent></button>\
             </select></body></html>",
    );
    let select = find_by_id(&doc, "select", "s").expect("select");
    let sc = find_by_id(&doc, "selectedcontent", "sc").expect("sc");
    let outer = doc.create_element(LocalName::from("option"), NamespaceId::Html, None);
    doc.set_attr(
        outer,
        LocalName::from("id"),
        NamespaceId::None,
        None,
        "outer",
    );
    let inner = doc.create_element(LocalName::from("option"), NamespaceId::Html, None);
    doc.set_attr(
        inner,
        LocalName::from("id"),
        NamespaceId::None,
        None,
        "inner",
    );
    doc.append_child(outer, inner);
    doc.append_child(select, outer);
    let options = doc.collect_select_options(select);
    assert_eq!(options.len(), 1);
    assert_eq!(options[0].0, outer);
    let selected = doc
        .element(select)
        .and_then(|el| el.rare())
        .and_then(|rare| rare.selected_option);
    assert_eq!(selected, Some(outer));
    let cloned_inner = doc
        .query_selector(sc, "option")
        .expect("query parses")
        .expect("cloned option");
    assert_ne!(cloned_inner, outer);
    assert_ne!(Some(cloned_inner), selected);
    assert_eq!(doc.collect_select_options(select).len(), 1);
    doc.remove_node(outer);
    let selected = doc
        .element(select)
        .and_then(|el| el.rare())
        .and_then(|rare| rare.selected_option);
    assert_eq!(selected, None);
    assert_eq!(doc.collect_select_options(select).len(), 0);
}

#[test]
fn selectedcontent_between_options_keeps_first_selected() {
    let doc = parse(
        "<!doctype html><html><body><select>\
             <option id=\"a\">First</option>\
             <selectedcontent id=\"sc\"></selectedcontent>\
             <option id=\"b\">Second</option>\
             </select></body></html>",
    );
    let sc = find_by_id(&doc, "selectedcontent", "sc").expect("sc");
    assert_eq!(doc.inner_html(sc), "First");
}

#[test]
fn selectedcontent_multiple_targets_and_multiple_attr() {
    let mut doc = parse(
        "<!doctype html><html><body><select id=\"s\" required>\
             <selectedcontent id=\"sc1\"></selectedcontent>\
             <button><selectedcontent id=\"sc2\"></selectedcontent></button>\
             <option id=\"a\" selected>Alpha</option>\
             </select></body></html>",
    );
    let select = find_by_id(&doc, "select", "s").expect("select");
    let sc1 = find_by_id(&doc, "selectedcontent", "sc1").expect("sc1");
    let sc2 = find_by_id(&doc, "selectedcontent", "sc2").expect("sc2");
    assert_eq!(doc.inner_html(sc1), "Alpha");
    assert_eq!(doc.inner_html(sc2), "Alpha");
    assert!(doc.set_attr(
        select,
        LocalName::from("multiple"),
        NamespaceId::None,
        None,
        ""
    ));
    assert_eq!(doc.inner_html(sc1), "");
    assert_eq!(doc.inner_html(sc2), "");
    assert!(doc.remove_attr(select, &LocalName::from("multiple"), NamespaceId::None));
    assert_eq!(doc.inner_html(sc1), "Alpha");
    assert_eq!(doc.inner_html(sc2), "Alpha");
    let sc3 = doc.create_element(LocalName::from("selectedcontent"), NamespaceId::Html, None);
    let parent = doc
        .links(sc2)
        .and_then(|links| links.parent)
        .expect("button parent");
    doc.append_child(parent, sc3);
    assert_eq!(doc.inner_html(sc3), "Alpha");
}

#[test]
fn deep_nested_parse_with_base_is_linear() {
    use std::time::{Duration, Instant};
    fn build(depth: usize) -> String {
        let mut html = String::from("<!doctype html><html><head><base href=\"/b/\"></head><body>");
        for _ in 0..depth {
            html.push_str("<div>");
        }
        for _ in 0..depth {
            html.push_str("</div>");
        }
        html.push_str("</body></html>");
        html
    }
    let html5 = build(5_000);
    let html10 = build(10_000);
    let started = Instant::now();
    let doc5 = parse(&html5);
    let t5 = started.elapsed();
    let started = Instant::now();
    let doc10 = parse(&html10);
    let t10 = started.elapsed();
    assert!(doc5.live_node_count() > 5_000);
    assert!(doc10.live_node_count() > 10_000);
    assert_eq!(doc10.base_url().as_str(), "https://example.test/b/");
    assert!(
        t10.as_secs_f64() < 2.0,
        "deep base parse took {t10:?} (5k {t5:?})"
    );
    assert!(
        t10 < t5 * 5 + Duration::from_millis(100),
        "deep base parse not linear: 5k {t5:?}, 10k {t10:?}"
    );
}

#[test]
fn noscript_scripting_toggles_parse_tree_ua_rule_and_serialization() {
    use style::values::computed::Display;
    let html = "<!doctype html><html><body>\
                    <noscript><p id='f'>fallback</p></noscript></body></html>";
    let mut on = parse_with_options(
        html,
        base_url(),
        Viewport::default(),
        ParseOptions {
            mode: ParseMode::Html,
            scripting_enabled: true,
        },
    );
    let mut off = parse_with_options(
        html,
        base_url(),
        Viewport::default(),
        ParseOptions {
            mode: ParseMode::Html,
            scripting_enabled: false,
        },
    );
    assert!(on.scripting());
    assert!(!off.scripting());
    let on_noscript = find_element(&on, "noscript").expect("noscript");
    let off_noscript = find_element(&off, "noscript").expect("noscript");
    assert!(on.is_text_node(on.child_at(on_noscript, 0).expect("text")));
    assert!(off.is_element(off.child_at(off_noscript, 0).expect("p")));
    on.resolve_styles();
    off.resolve_styles();
    let display = |doc: &Document, node| doc.computed_style(node).expect("style").get_box().display;
    assert_eq!(display(&on, on_noscript), Display::None);
    assert_ne!(display(&off, off_noscript), Display::None);

    let mut manual = Document::new();
    let noscript = manual.create_element(LocalName::from("noscript"), NamespaceId::Html, None);
    let text = manual.create_text("a < b");
    manual.append_child(manual.root(), noscript);
    manual.append_child(noscript, text);
    assert_eq!(manual.inner_html(noscript), "a < b");
    manual.set_scripting(false);
    assert_eq!(manual.inner_html(noscript), "a &lt; b");
}

#[test]
fn parse_html_parts_deferred_streams_slices() {
    use super::parse_html_parts_deferred;
    let doc = parse_html_parts_deferred(
        &["<!doctype html><html><body><p>hel", "lo</p></body></html>"],
        base_url(),
        Viewport::default(),
        true,
    );
    let p = find_element(&doc, "p").expect("p");
    assert_eq!(doc.text_content(p), "hello");
    let mut xhtml_stream = ParseStream::new(base_url(), Viewport::default(), true, true);
    for part in [
        "<?xml version=\"1.0\"?><html xmlns=\"",
        NS,
        "\"><body/></html>",
    ] {
        xhtml_stream.feed(part.as_bytes());
    }
    let xhtml = xhtml_stream.finish();
    assert!(xhtml.is_xml());
    assert!(find_element(&xhtml, "body").is_some());
}

#[test]
fn stream_lends_the_live_document_between_feeds() {
    let mut stream = ParseStream::new(base_url(), Viewport::default(), true, false);
    stream.feed(b"<p id=a>one</p><p id=b>tw");
    let seen = stream.with_document(|doc| {
        let a = doc.get_element_by_id("a").expect("first paragraph");
        doc.text(first_child(doc, a)).map(str::to_owned)
    });
    assert_eq!(seen.as_deref(), Some("one"));
    stream.feed(b"o</p>");
    let doc = stream.finish();
    let one_shot = parse("<p id=a>one</p><p id=b>two</p>");
    assert_eq!(
        doc.inner_html(doc.root()),
        one_shot.inner_html(one_shot.root())
    );
}

#[test]
fn stream_keeps_an_attribute_set_between_feeds() {
    let mut stream = ParseStream::new(base_url(), Viewport::default(), true, false);
    stream.feed(b"<p id=a>one</p>");
    stream.with_document(|doc| {
        let a = find_element(doc, "p").expect("paragraph");
        assert!(doc.set_attr(a, local_name!("title"), NamespaceId::None, None, "kept"));
    });
    let doc = stream.finish();
    let a = find_element(&doc, "p").expect("paragraph");
    assert_eq!(doc.attr(a, &local_name!("title")), Some("kept"));
}

#[test]
fn stream_accessor_sees_the_document_before_a_split_character_completes() {
    let mut stream = ParseStream::new(base_url(), Viewport::default(), true, false);
    stream.feed(b"<p id=a>caf\xc3");
    let seen = stream.with_document(|doc| {
        let a = find_element(doc, "p").expect("paragraph");
        doc.text(first_child(doc, a)).map(str::to_owned)
    });
    assert_eq!(seen.as_deref(), Some("caf"));
    stream.feed(b"\xa9</p>");
    let doc = stream.finish();
    let a = find_element(&doc, "p").expect("paragraph");
    assert_eq!(doc.text_content(a), "café");
}

#[test]
fn stream_lends_the_live_xml_document_between_feeds() {
    let mut stream = ParseStream::new(base_url(), Viewport::default(), true, true);
    stream.feed(b"<root><a>");
    let seen = stream.with_document(|doc| {
        assert!(doc.is_xml());
        find_element(doc, "a").is_some()
    });
    assert!(seen);
    stream.feed(b"x</a></root>");
    let doc = stream.finish();
    let a = find_element(&doc, "a").expect("a element");
    assert_eq!(doc.text_content(a), "x");
}

#[test]
fn streamed_inline_style_parses_once_when_its_tag_closes() {
    use style::color::AbsoluteColor;
    let url = base_url();
    let mut stream = ParseStream::new(url.clone(), Viewport::default(), false, false);
    let cache = stream.style_cache();
    let before = crate::SHEET_PARSES.get();
    stream.feed(b"<!doctype html><html><head><style>p { color: rgb(1, 2, 3); }");
    assert_eq!(crate::SHEET_PARSES.get() - before, 0, "an open style waits");
    assert!(cache.borrow().is_empty());
    stream.feed(b"</style></head><body><p id=\"a\">a</p></body></html>");
    assert_eq!(
        crate::SHEET_PARSES.get() - before,
        1,
        "a closed style parses once"
    );
    assert_eq!(cache.borrow().len(), 1);
    let mut doc = stream.finish();
    assert_eq!(
        crate::SHEET_PARSES.get() - before,
        1,
        "finish reuses the sheet"
    );
    assert_eq!(
        std::rc::Rc::strong_count(&cache),
        1,
        "a finished document lets go of the cache"
    );
    assert_eq!(doc.author_stylesheets.len(), 1);
    doc.resolve_styles();
    let paragraph = find_element(&doc, "p").expect("paragraph");
    let color = *doc.computed_style(paragraph).expect("style").get_color();
    assert_eq!(color, AbsoluteColor::srgb_legacy(1, 2, 3, 1.0));
}

#[test]
fn preparsed_external_stylesheet_attaches_without_a_second_parse() {
    use style::color::AbsoluteColor;
    let mut doc = parse_html(
        "<!doctype html><html><head><link rel=\"stylesheet\" href=\"/a.css\"></head>\
             <body><p>a</p></body></html>",
        base_url(),
        Viewport::default(),
    );
    let link = find_element(&doc, "link").expect("link");
    let base = Url::parse("https://example.test/a.css").expect("static URL parses");
    let css = "p { color: rgb(4, 5, 6); }";
    let before = crate::SHEET_PARSES.get();
    let preparsed =
        Document::preparse_external_stylesheet(css, Some(&base), None, doc.quirks_mode());
    assert_eq!(crate::SHEET_PARSES.get() - before, 1);
    assert!(!doc.attach_preparsed_stylesheet(link, &preparsed, Some("print")));
    assert_eq!(
        doc.author_stylesheets.len(),
        0,
        "a media mismatch attaches nothing"
    );
    let other_quirks =
        Document::preparse_external_stylesheet(css, Some(&base), None, StyleQuirksMode::Quirks);
    assert!(!doc.attach_preparsed_stylesheet(link, &other_quirks, None));
    assert!(doc.attach_preparsed_stylesheet(link, &preparsed, None));
    assert_eq!(
        crate::SHEET_PARSES.get() - before,
        2,
        "attach reuses the sheet"
    );
    assert_eq!(doc.author_stylesheets.len(), 1);
    doc.resolve_styles();
    let paragraph = find_element(&doc, "p").expect("paragraph");
    let color = *doc.computed_style(paragraph).expect("style").get_color();
    assert_eq!(color, AbsoluteColor::srgb_legacy(4, 5, 6, 1.0));
}

#[test]
fn only_html_options_close_into_the_selection() {
    let html = parse(
        "<!doctype html><select id=s><selectedcontent></selectedcontent>\
             <option>a</option></select>",
    );
    let select = html.get_element_by_id("s").expect("select");
    let option = html
        .children(select)
        .into_iter()
        .find(|&id| html.html_tag(id) == Some(&local_name!("option")))
        .expect("option");
    let chosen = html
        .element(select)
        .and_then(|el| el.rare())
        .and_then(|rare| rare.selected_option);
    assert_eq!(chosen, Some(option), "closing the option selects it");
    let svg = parse("<!doctype html><svg><option>a</option></svg>");
    let svg_option = find_element(&svg, "option").expect("svg option");
    assert_eq!(svg.html_tag(svg_option), None, "an SVG option is not HTML");
}

#[test]
fn parsed_element_states_match_the_same_page_built_with_dom_calls() {
    let parsed = parse(
        "<!doctype html><html><body>\
             <a id=link href=/next>l</a>\
             <input id=inp required disabled>\
             <select id=sel><option id=opt selected>o</option></select>\
             <textarea id=ta required>t</textarea>\
             <button id=btn disabled>b</button>\
             <x-widget id=custom data-x=1>c</x-widget>\
             </body></html>",
    );
    fn add_element(
        doc: &mut Document,
        parent: NodeId,
        tag: &str,
        id: &str,
        attrs: &[(&str, &str)],
    ) -> NodeId {
        let node = doc.create_element(LocalName::from(tag), NamespaceId::Html, None);
        doc.set_attr(node, local_name!("id"), NamespaceId::None, None, id);
        for &(name, value) in attrs {
            doc.set_attr(node, LocalName::from(name), NamespaceId::None, None, value);
        }
        doc.append_child(parent, node);
        node
    }
    let mut built = Document::new();
    let body = built.create_element(LocalName::from("body"), NamespaceId::Html, None);
    built.append_child(built.root(), body);
    let link = add_element(&mut built, body, "a", "link", &[("href", "/next")]);
    let input = add_element(
        &mut built,
        body,
        "input",
        "inp",
        &[("required", ""), ("disabled", "")],
    );
    let select = add_element(&mut built, body, "select", "sel", &[]);
    let option = built.create_element(LocalName::from("option"), NamespaceId::Html, None);
    built.set_attr(option, local_name!("id"), NamespaceId::None, None, "opt");
    built.set_attr(option, local_name!("selected"), NamespaceId::None, None, "");
    built.append_child(select, option);
    let textarea = add_element(&mut built, body, "textarea", "ta", &[("required", "")]);
    let text = built.create_text("t");
    built.append_child(textarea, text);
    let button = add_element(&mut built, body, "button", "btn", &[("disabled", "")]);
    let custom = add_element(&mut built, body, "x-widget", "custom", &[("data-x", "1")]);
    for (tag, id, built_node) in [
        ("a", "link", link),
        ("input", "inp", input),
        ("select", "sel", select),
        ("option", "opt", option),
        ("textarea", "ta", textarea),
        ("button", "btn", button),
        ("x-widget", "custom", custom),
    ] {
        let parsed_node = find_by_id(&parsed, tag, id).expect("parsed element");
        let parsed_state = parsed.element(parsed_node).expect("parsed data").state();
        let built_state = built.element(built_node).expect("built data").state();
        assert_eq!(parsed_state, built_state, "{tag} #{id}");
    }
}

#[test]
fn a_parsed_element_that_is_never_inserted_still_gets_its_state() {
    use html5ever::interface::Attribute;
    use stylo_dom::ElementState;
    let sink = WaveTreeSink::new(Box::new(Document::new()));
    let name = QualName::new(None, ns!(html), LocalName::from("input"));
    let attr = Attribute {
        name: QualName::new(None, ns!(), LocalName::from("disabled")),
        value: StrTendril::from_slice(""),
    };
    let input = sink.create_element(name, vec![attr], ElementFlags::default());
    let id = input.id;
    let doc = *TreeSink::finish(sink);
    let state = doc.element(id).expect("input survives").state();
    assert!(state.contains(ElementState::DISABLED));
    assert!(state.contains(ElementState::DEFINED));
}

#[test]
fn text_inserts_into_text_controls_title_and_style_still_take_effect() {
    use crate::FormControlState;
    use style::color::AbsoluteColor;
    use stylo_dom::ElementState;
    let mut doc = parse(
        "<!doctype html><html><head><title id=title></title><style id=style></style></head>\
             <body><textarea id=ta required placeholder=p></textarea>\
             <select id=sel><option id=opt selected>one</option></select>\
             <p id=p>x</p></body></html>",
    );
    fn append_text(doc: &mut Document, parent: NodeId, text: &str) {
        let node = doc.create_text(text);
        assert!(doc.append_child(parent, node));
    }
    let ta = find_by_id(&doc, "textarea", "ta").expect("textarea");
    append_text(&mut doc, ta, "hello");
    assert_eq!(doc.text_content(ta), "hello");
    let ta_state = doc.element(ta).expect("textarea data").state();
    assert!(ta_state.contains(ElementState::VALID));
    assert!(!ta_state.contains(ElementState::PLACEHOLDER_SHOWN));
    let opt = find_by_id(&doc, "option", "opt").expect("option");
    append_text(&mut doc, opt, "!");
    assert_eq!(doc.text_content(opt), "one!");
    let sel = find_by_id(&doc, "select", "sel").expect("select");
    match doc.default_form_control_state(sel) {
        Some(FormControlState::Select { label, .. }) => assert_eq!(label, "one!"),
        other => panic!("unexpected select state {other:?}"),
    }
    let title = find_by_id(&doc, "title", "title").expect("title");
    append_text(&mut doc, title, "Page");
    assert_eq!(doc.text_content(title), "Page");
    let style = find_by_id(&doc, "style", "style").expect("style");
    append_text(&mut doc, style, "p#p { color: rgb(1, 2, 3) }");
    doc.resolve_styles();
    let p = find_by_id(&doc, "p", "p").expect("paragraph");
    let color = *doc.computed_style(p).expect("style").get_color();
    assert_eq!(color, AbsoluteColor::srgb_legacy(1, 2, 3, 1.0));
}

#[test]
fn a_font_face_in_a_second_style_element_is_still_found() {
    let mut doc = parse(
        "<!doctype html><html><head><style id=a>p{color:red}</style>\
             <style id=b>@font-face{font-family:\"X\";src:url(\"x.woff2\")}</style>\
             </head><body><p>x</p></body></html>",
    );
    assert_eq!(doc.collect_font_face_rules().len(), 1);
    let a = find_by_id(&doc, "style", "a").expect("first style");
    let b = find_by_id(&doc, "style", "b").expect("second style");
    let mut count_a = 0;
    doc.for_each_owner_font_face(a, |_| count_a += 1);
    let mut count_b = 0;
    doc.for_each_owner_font_face(b, |_| count_b += 1);
    assert_eq!((count_a, count_b), (0, 1));
}
