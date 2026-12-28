// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::dom::tree::{matches_leading_doctype, OuterHtmlBytes, OuterHtmlStream};
use crate::DomHandle;

const DEEP_NESTING: usize = 8_000;
// Recursive serialization of DEEP_NESTING levels overflows this stack, as it did the wasm one.
const SMALL_STACK_BYTES: usize = 1024 * 1024;

#[test]
fn serializes_a_document_nested_deeper_than_the_call_stack() {
    let html = format!(
        "{}leaf{}",
        "<div>".repeat(DEEP_NESTING),
        "</div>".repeat(DEEP_NESTING)
    );
    // DomHandle is not Send, so it is built on the small-stack thread too.
    let out = std::thread::Builder::new()
        .stack_size(SMALL_STACK_BYTES)
        .spawn(move || DomHandle::new(&html, "https://example.test/").outer_html(0))
        .expect("spawn serializer thread")
        .join()
        .expect("serializer thread");

    assert_eq!(out.matches("<div>").count(), DEEP_NESTING);
    assert_eq!(out.matches("</div>").count(), DEEP_NESTING);
    assert!(out.contains("<div>leaf</div>"));
    assert!(out.ends_with("</div></body></html>"));
}

#[test]
fn sizes_serialized_html_exactly_for_escapes_and_multibyte_text() {
    let dom = DomHandle::new(
        "<body><p title='\"q\" &amp; é'>a&nbsp;&lt;b&gt; 𝔽 é</p>\
         <script>if (a < b) {}</script><input type=checkbox checked><!--ü--></body>",
        "https://example.test/",
    );
    let body = dom.query_selector("body").expect("query ok") as u32;
    let outer = dom.outer_html(0);
    let inner = dom.inner_html(body);

    assert!(outer.contains("<p title=\"&quot;q&quot; &amp; é\">a&nbsp;&lt;b&gt; 𝔽 é</p>"));
    assert!(outer.contains("<script>if (a < b) {}</script>"));
    assert!(outer.ends_with("<!--ü--></body></html>"));
    assert!(outer.ends_with(&format!("{inner}</body></html>")));
    assert_eq!(outer.capacity(), outer.len());
    assert_eq!(inner.capacity(), inner.len());
}

#[test]
fn spliced_source_parses_like_the_joined_source() {
    let url = "https://example.test/";
    let spliced = DomHandle::new_spliced("<!DOCTYPE html>", "<!--marker-->", "<p>é</p>", url);
    let joined = DomHandle::new("<!DOCTYPE html><!--marker--><p>é</p>", url);

    assert_eq!(spliced.outer_html(0), joined.outer_html(0));
    assert!(spliced.outer_html(0).starts_with("<!--marker--><html>"));
    assert_eq!(spliced.node_count(), joined.node_count());
}

#[test]
fn utf8_source_parses_like_the_string_source() {
    let url = "https://example.test/";
    let source = "<!DOCTYPE html><p>é</p>";
    let doctype_end = "<!DOCTYPE html>".len();
    let spliced = DomHandle::new_utf8(
        source.as_bytes().to_vec(),
        doctype_end,
        "<!--marker-->",
        url,
        None,
        None,
    );
    let joined = DomHandle::new("<!DOCTYPE html><!--marker--><p>é</p>", url);
    assert_eq!(spliced.outer_html(0), joined.outer_html(0));

    let plain = DomHandle::new(source, url);
    assert_eq!(
        DomHandle::new_utf8(source.as_bytes().to_vec(), 0, "", url, None, None).outer_html(0),
        plain.outer_html(0)
    );
    // An offset inside "é" is not a char boundary, so nothing is spliced in.
    let inside = source.find('é').expect("source has é") + 1;
    let unspliced = DomHandle::new_utf8(
        source.as_bytes().to_vec(),
        inside,
        "<!--marker-->",
        url,
        None,
        None,
    );
    assert_eq!(unspliced.outer_html(0), plain.outer_html(0));
}

#[test]
fn leading_doctype_check_matches_the_js_regex() {
    // Expected values follow /^(?:\s|<!--(?:(?!-->)[\s\S])*-->)*<!doctype\b/i in JS.
    let cases = [
        ("<!DOCTYPE html>", true),
        (" \n\t<!doctype html>", true),
        ("<!--a--> <!--b--><!DocType html>", true),
        (" \n<!-- a --><!----><!DOCTYPE html>", true),
        ("<!-- --!> --><!doctype html>", true),
        ("<!-- a --> x --><!doctype html>", false),
        ("<!-- open", false),
        ("<!--a--> x<!doctype html>", false),
        ("<!doctype", true),
        ("<!doctype-x>", true),
        ("<!doctypes>", false),
        ("<!doctype_>", false),
        ("\u{FEFF}\u{3000}<!doctype html>", true),
        ("\u{0085}<!doctype html>", false),
        ("<!---><!doctype html>", false),
        ("<!----><!doctype html>", true),
        ("<html><!doctype html>", false),
        ("<!--<!doctype html>", false),
        ("", false),
    ];
    for (input, expected) in cases {
        assert_eq!(matches_leading_doctype(input), expected, "{input:?}");
    }
}

#[test]
fn utf8_outer_html_strips_the_marker_and_restores_the_doctype() {
    let url = "https://example.test/";
    let dom = DomHandle::new("<!DOCTYPE html><!--m--><!--c--><p title=\"é\">𝔽</p>", url);
    let plain = dom.outer_html(0);
    let serialize =
        |marker: &str, doctype: &str| drain(dom.outer_html_bytes(0, marker, doctype), 3);

    assert!(plain.starts_with("<!--m--><!--c--><html>"));
    assert_eq!(serialize("", ""), plain);
    assert_eq!(
        serialize("", "<!DOCTYPE html>"),
        format!("<!DOCTYPE html>{plain}")
    );
    assert_eq!(serialize("<!--m-->", ""), plain.replacen("<!--m-->", "", 1));
    assert_eq!(
        serialize("<!--m-->", "<!DOCTYPE html>"),
        format!("<!DOCTYPE html>{}", plain.replacen("<!--m-->", "", 1))
    );
    assert_eq!(serialize("<!--absent-->", "<!DOCTYPE html>"), plain);

    let prefixed = DomHandle::new("<!--m--><!--<!doctype x>--><p></p>", url);
    let kept = drain(
        prefixed.outer_html_bytes(0, "<!--m-->", "<!DOCTYPE html>"),
        1 << 20,
    );
    assert!(kept.starts_with("<!DOCTYPE html><!--<!doctype x>-->"));
}

/// Reads every chunk, checking each against `max` and the total against `byteLength`.
fn drain(mut bytes: OuterHtmlBytes, max: usize) -> String {
    let mut out = Vec::new();
    loop {
        let chunk = bytes.next_chunk(max);
        if chunk.is_empty() {
            break;
        }
        assert!(chunk.len() <= max);
        out.extend_from_slice(chunk);
    }
    assert_eq!(out.len(), bytes.byte_length());
    assert!(bytes.next_chunk(max).is_empty());
    String::from_utf8(out).expect("valid UTF-8")
}

#[test]
fn outer_html_bytes_split_multibyte_text_across_chunks() {
    let dom = DomHandle::new("<p>é𝔽ü</p>", "https://example.test/");
    let whole = dom.outer_html(0);

    for max in [1, 2, 5, whole.len(), whole.len() + 1] {
        assert_eq!(
            drain(dom.outer_html_bytes(0, "", ""), max),
            whole,
            "max {max}"
        );
    }
}

#[test]
fn a_zero_chunk_size_still_emits_a_byte() {
    let dom = DomHandle::new("<p>é𝔽ü</p>", "https://example.test/");

    assert_eq!(dom.outer_html_bytes(0, "", "").next_chunk(0).len(), 1);
}

#[test]
fn an_unknown_node_streams_no_bytes() {
    let dom = DomHandle::new("", "https://example.test/");

    assert!(dom.outer_html_bytes(9_999, "", "").next_chunk(8).is_empty());
}

/// Reads `stream` to the end, `max` bytes at a time, then calls `between` before each pull.
fn drain_stream(
    dom: &DomHandle,
    mut stream: OuterHtmlStream,
    max: usize,
    mut between: impl FnMut(usize),
) -> (Vec<u8>, usize) {
    let mut out = Vec::new();
    for pull in 0.. {
        if pull > 0 {
            between(pull);
        }
        let chunk = stream.next_chunk(dom, max);
        if chunk.is_empty() {
            break;
        }
        assert!(chunk.len() <= max);
        out.extend_from_slice(chunk);
    }
    assert!(stream.next_chunk(dom, max).is_empty());
    (out, stream.byte_length())
}

fn check_chunk_sizes(
    dom: &DomHandle,
    node: u32,
    marker: &str,
    doctype: &str,
    expected: &str,
    source_len: usize,
) {
    for max in [1, 3, 7, 64, 256 * 1024] {
        // Byte-at-a-time drains of the long sources dominate the suite runtime.
        if max < 7 && source_len > 10_000 {
            continue;
        }
        let stream = dom
            .outer_html_stream(node, marker, doctype)
            .expect("marker within the prefix");
        let (out, len) = drain_stream(dom, stream, max, |_| {});
        assert_eq!(len, expected.len());
        assert_eq!(String::from_utf8(out).unwrap(), expected, "{node} {max}");
    }
}

#[test]
fn streamed_output_equals_the_one_pass_output() {
    let url = "https://example.test/";
    let long = "é𝔽x".repeat(30_000);
    let sources = [
        "<!DOCTYPE html><!--m-->\n<!-- é --><p title=\"𝔽\">é𝔽 &amp; ü</p>".to_string(),
        "<!--m--><!--<!doctype x>--><p>é</p>".to_string(),
        "<!--a--><!--m--><!-- --><!-- --><!DOCTYPE html><p>é</p>".to_string(),
        "<!--m--><!doctypes><p>x</p>".to_string(),
        "<p>no marker 𝔽</p><script>a < b</script><br><template><i>t</i></template>".to_string(),
        format!("<!--m--><div id=\"long\"><p>{long}</p><textarea>{long}</textarea></div>"),
        String::new(),
    ];
    let marker_and_doctype = [("<!--m-->", "<!DOCTYPE html>"), ("<!--m-->", ""), ("", "")];
    for source in &sources {
        let dom = DomHandle::new(source, url);
        let paragraph = dom.query_selector("p").ok().filter(|&id| id > 0);
        let nodes = [Some(0), paragraph.map(|id| id as u32)];
        for node in nodes.into_iter().flatten() {
            for (marker, doctype) in marker_and_doctype {
                let expected = drain(dom.outer_html_bytes(node, marker, doctype), 1 << 30);
                check_chunk_sizes(&dom, node, marker, doctype, &expected, source.len());
            }
        }
    }
}

#[test]
fn stream_declines_a_marker_past_the_prefix() {
    let source = format!("<p>{}</p><!--m-->", "x".repeat(70 * 1024));
    let dom = DomHandle::new(&source, "https://example.test/");
    assert!(dom.outer_html_stream(0, "<!--m-->", "").is_none());
    assert!(dom.outer_html_stream(0, "<!--absent-->", "").is_some());
    assert!(dom.outer_html_stream(9_999, "", "").is_none());
}

#[test]
fn stream_declines_when_the_doctype_rule_needs_more_than_the_prefix() {
    let comment = "x".repeat(70 * 1024);
    let source = format!("<!--m--><!--{comment}--><!doctype html><p></p>");
    let dom = DomHandle::new(&source, "https://example.test/");
    // The prefix ends inside a leading comment, so whether a doctype follows is unknown.
    assert!(dom
        .outer_html_stream(0, "<!--m-->", "<!DOCTYPE html>")
        .is_none());
    assert!(dom.outer_html_stream(0, "<!--m-->", "").is_some());
}

#[test]
fn a_text_node_larger_than_a_chunk_streams_whole() {
    let script = "é".repeat(300 * 1024);
    let source = format!("<script>{script}</script><p>after</p>");
    let dom = DomHandle::new(&source, "https://example.test/");
    let expected = drain(dom.outer_html_bytes(0, "", ""), 1 << 30);
    let stream = dom.outer_html_stream(0, "", "").unwrap();
    let (out, _) = drain_stream(&dom, stream, 4093, |_| {});
    assert_eq!(String::from_utf8(out).unwrap(), expected);
}

/// Mutates the tree at `at_pull`, then checks the stream tore or matched the call-time snapshot.
fn assert_stream_torn_by_mutation(source: &str, selector: &str, change: Change, at_pull: usize) {
    let url = "https://example.test/";
    let dom = DomHandle::new(source, url);
    let full = dom.outer_html(0);
    let id = dom.query_selector(selector).unwrap() as u32;
    let stream = dom.outer_html_stream(0, "", "").unwrap();
    let (out, len) = drain_stream(&dom, stream, 1, |pull| {
        if pull == at_pull {
            change(&dom, id);
        }
    });

    assert_eq!(len, full.len());
    // A change to bytes already read leaves the rest as the call-time snapshot.
    let torn = out.len() < len;
    assert!(
        torn || out == full.as_bytes(),
        "{selector} at pull {at_pull}"
    );
    if at_pull == 1 {
        assert!(torn, "{selector} at pull {at_pull}");
    }
}

type Change = fn(&DomHandle, u32);

#[test]
fn a_tree_changed_between_pulls_ends_the_stream_short() {
    let source =
        "<div id=\"a\" title=\"one\"><p id=\"b\">text</p><i id=\"c\">c</i></div><b>end</b>";
    // (selector, mutation): same-length attribute, longer and shorter text, removal, insertion.
    let changes: [(&str, Change); 5] = [
        ("#a", |d, id| assert!(d.set_attribute(id, "title", "two"))),
        ("#b", |d, id| assert!(d.set_node_text(id, "longer text"))),
        ("#b", |d, id| assert!(d.set_node_text(id, "t"))),
        ("#c", |d, id| assert!(d.remove_node(id))),
        ("b", |d, id| {
            let child = d.create_element("u");
            assert!(d.append_child_node(id, child));
        }),
    ];

    for (selector, change) in changes {
        // Early pulls change emitted output, late pulls output still to come.
        for at_pull in [1, 20, 60] {
            assert_stream_torn_by_mutation(source, selector, change, at_pull);
        }
    }
}

#[test]
fn serializes_siblings_void_raw_text_and_comments_in_document_order() {
    let dom = DomHandle::new(
        "<html><head><style>a > b { color: red }</style></head>\
         <body><p class=\"x\">a &amp; b</p><!--note--><br><span>c</span></body></html>",
        "https://example.test/",
    );

    assert_eq!(
        dom.outer_html(0),
        "<html><head><style>a > b { color: red }</style></head>\
         <body><p class=\"x\">a &amp; b</p><!--note--><br><span>c</span></body></html>"
    );
}

#[test]
fn escapes_markup_characters_and_no_break_space_in_attribute_values() {
    let dom = DomHandle::new(
        "<html><head></head><body>\
         <p title=\"a&lt;b&gt;c&amp;d&quot;e&nbsp;f\u{a9}\">x</p></body></html>",
        "https://example.test/",
    );

    assert_eq!(
        dom.outer_html(0),
        "<html><head></head><body>\
         <p title=\"a&lt;b&gt;c&amp;d&quot;e&nbsp;f\u{a9}\">x</p></body></html>"
    );
}

#[test]
fn keeps_the_prefix_of_a_namespaced_attribute() {
    let dom = DomHandle::new(
        "<html><head></head><body><svg xmlns:xlink=\"http://www.w3.org/1999/xlink\">\
         <use xlink:href=\"#a\" xml:lang=\"en\"></use></svg></body></html>",
        "https://example.test/",
    );

    assert_eq!(
        dom.outer_html(0),
        "<html><head></head><body><svg xmlns:xlink=\"http://www.w3.org/1999/xlink\">\
         <use xlink:href=\"#a\" xml:lang=\"en\"></use></svg></body></html>"
    );
}

#[test]
fn writes_a_bare_xmlns_on_svg_and_math_without_a_prefix() {
    let html = "<html><head></head><body>\
                <svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\">\
                <circle r=\"4\"></circle></svg>\
                <math xmlns=\"http://www.w3.org/1998/Math/MathML\"><mi>x</mi></math>\
                </body></html>";
    let dom = DomHandle::new(html, "https://example.test/");

    assert_eq!(dom.outer_html(0), html);
}

#[test]
fn writes_the_checked_attribute_and_leaves_checkedness_to_the_snapshot() {
    let dom = DomHandle::new(
        "<html><head></head><body>\
         <input type=\"checkbox\" id=\"a\"><input type=\"checkbox\" id=\"b\" checked=\"checked\">\
         </body></html>",
        "https://example.test/",
    );
    let handle = |id: &str| u32::try_from(dom.get_element_by_id(id)).expect("element");
    // What a script or a click does: the first becomes checked and the second unchecked,
    // and neither touches an attribute.
    assert!(dom.set_checkbox_checked(handle("a"), true));
    assert!(dom.set_checkbox_checked(handle("b"), false));

    assert_eq!(
        dom.outer_html(0),
        "<html><head></head><body>\
         <input type=\"checkbox\" id=\"a\"><input type=\"checkbox\" id=\"b\" checked=\"checked\">\
         </body></html>"
    );
    assert_eq!(
        dom.snapshot_html(0),
        "<html><head></head><body>\
         <input checked=\"\" type=\"checkbox\" id=\"a\"><input type=\"checkbox\" id=\"b\">\
         </body></html>"
    );
    assert_eq!(
        dom.inner_html(handle("a")),
        "",
        "an input has no content either way"
    );
}

// What the DOM shim does the first time a script reads template.content: the children move to
// a detached node, and the core is told which.
fn move_template_content(dom: &DomHandle, template: u32) -> u32 {
    let contents = dom.create_element("#document-fragment");
    for child in dom.child_ids(template) {
        assert!(dom.remove_node(child));
        assert!(dom.append_child_node(contents, child));
    }
    assert!(dom.set_template_contents(template, contents));
    contents
}

fn element(dom: &DomHandle, id: &str) -> u32 {
    u32::try_from(dom.get_element_by_id(id)).expect("element")
}

#[test]
fn markup_set_on_a_templates_content_keeps_table_rows() {
    let dom = DomHandle::new(
        "<html><head></head><body><template id=\"t\"></template></body></html>",
        "https://example.test/",
    );
    let contents = move_template_content(&dom, element(&dom, "t"));
    let ops =
        format!(r#"[{{"kind":"setInnerHtml","node":{contents},"html":"<tr><td>x</td></tr>"}}]"#);
    dom.apply_ops(&ops).expect("ops apply");
    assert_eq!(dom.inner_html(contents), "<tr><td>x</td></tr>");
}

#[test]
fn writes_a_templates_content_from_the_node_it_was_moved_to() {
    let dom = DomHandle::new(
        "<html><head></head><body>\
         <template id=\"t\"><b>in</b><template><i>deep</i></template></template>\
         </body></html>",
        "https://example.test/",
    );
    let template = element(&dom, "t");
    move_template_content(&dom, template);

    assert_eq!(
        dom.outer_html(template),
        "<template id=\"t\"><b>in</b><template><i>deep</i></template></template>"
    );
    assert_eq!(
        dom.inner_html(template),
        "<b>in</b><template><i>deep</i></template>"
    );
    let whole = "<html><head></head><body>\
                 <template id=\"t\"><b>in</b><template><i>deep</i></template></template>\
                 </body></html>";
    assert_eq!(dom.outer_html(0), whole);
    let stream = dom.outer_html_stream(0, "", "").expect("stream");
    let (streamed, _) = drain_stream(&dom, stream, 7, |_| {});
    assert_eq!(String::from_utf8(streamed).unwrap(), whole);

    // A node appended to the template element itself is not its content, and a browser
    // leaves it out of the serialization.
    let stray = dom.create_element("u");
    assert!(dom.append_child_node(template, stray));
    assert_eq!(
        dom.outer_html(template),
        "<template id=\"t\"><b>in</b><template><i>deep</i></template></template>"
    );
}

#[test]
fn a_template_inside_its_own_content_still_serializes() {
    let dom = DomHandle::new(
        "<html><head></head><body>\
         <template id=\"t\"><b>in</b></template><template id=\"a\"></template>\
         <template id=\"b\"></template></body></html>",
        "https://example.test/",
    );
    // The shim refuses both inserts, as Chrome does; if the core gets these trees anyway, the
    // serializer must still end.
    let t = element(&dom, "t");
    let contents = move_template_content(&dom, t);
    assert!(dom.remove_node(t) && dom.append_child_node(contents, t));
    let (a, b) = (element(&dom, "a"), element(&dom, "b"));
    let (a_contents, b_contents) = (
        move_template_content(&dom, a),
        move_template_content(&dom, b),
    );
    assert!(dom.remove_node(b) && dom.append_child_node(a_contents, b));
    assert!(dom.remove_node(a) && dom.append_child_node(b_contents, a));

    assert_eq!(
        dom.outer_html(t),
        "<template id=\"t\"><b>in</b><template id=\"t\"></template></template>"
    );
    assert_eq!(dom.inner_html(t), "<b>in</b><template id=\"t\"></template>");
    assert_eq!(
        dom.outer_html(a),
        "<template id=\"a\"><template id=\"b\"><template id=\"a\"></template></template></template>"
    );
}

#[test]
fn forgets_a_template_once_it_is_dropped() {
    let dom = DomHandle::new(
        "<html><head></head><body><div id=\"one\"><template id=\"a\"></template></div>\
         <div id=\"two\"><template id=\"b\"></template></div></body></html>",
        "https://example.test/",
    );
    move_template_content(&dom, element(&dom, "a"));
    move_template_content(&dom, element(&dom, "b"));
    assert_eq!(dom.template_contents.borrow().len(), 2);

    // innerHTML detaches the old children, which a script may still hold; the shim drops them
    // later through dropNode, which reports each node.
    let (one, a) = (element(&dom, "one"), element(&dom, "a"));
    let ops = format!(r#"[{{"kind":"setInnerHtml","node":{one},"html":"<p>x</p>"}}]"#);
    assert_eq!(dom.apply_ops(&ops).ok(), Some(1));
    assert_eq!(dom.template_contents.borrow().len(), 2);
    assert!(dom.drop_node(a));
    assert_eq!(dom.template_contents.borrow().len(), 1);
    // Setting an element's text drops its children without reporting them, so the core has to
    // notice that the template is gone.
    assert!(dom.set_node_text(element(&dom, "two"), "y"));
    assert!(dom.template_contents.borrow().is_empty());
}

#[test]
fn get_html_writes_listed_shadow_roots_as_declarative_templates() {
    let dom = DomHandle::new(
        "<body><div id=outer><span>light</span><p id=inner></p></div></body>",
        "https://example.test/",
    );
    let outer = dom.query_selector("#outer").expect("query ok") as u32;
    let inner = dom.query_selector("#inner").expect("query ok") as u32;
    let body = dom.query_selector("body").expect("query ok") as u32;
    let outer_root = u32::try_from(dom.attach_shadow(outer, "open")).expect("outer root");
    let inner_root = u32::try_from(dom.attach_shadow(inner, "closed")).expect("inner root");
    assert!(dom.append_child_node(outer_root, dom.create_element("slot")));
    let bold = dom.create_element("b");
    assert!(dom.append_child_node(bold, dom.create_text_node("in")));
    assert!(dom.append_child_node(inner_root, bold));

    assert_eq!(dom.get_html(body, &[], &[], false), dom.inner_html(body));
    assert_eq!(
        dom.get_html(body, &[outer_root, inner_root], &[4, 1 | 2 | 8], false),
        "<div id=\"outer\"><template shadowrootmode=\"open\" shadowrootserializable=\"\">\
         <slot></slot></template><span>light</span><p id=\"inner\">\
         <template shadowrootmode=\"closed\" shadowrootdelegatesfocus=\"\" \
         shadowrootclonable=\"\"><b>in</b></template></p></div>"
    );
    // The element's own shadow root comes first; an unlisted root is left out.
    assert_eq!(
        dom.get_html(outer, &[outer_root], &[0], false),
        "<template shadowrootmode=\"open\"><slot></slot></template>\
         <span>light</span><p id=\"inner\"></p>"
    );
}

fn append(dom: &DomHandle, parent: u32, child: u32) -> u32 {
    assert!(dom.append_child_node(parent, child));
    child
}

/// Serializes `node` in one pass and as a stream, which find their way through the tree
/// separately, and returns the output once every chunk size agrees on it.
fn outer_html_both_ways(dom: &DomHandle, node: u32) -> String {
    let whole = dom.outer_html(node);
    check_chunk_sizes(dom, node, "", "", &whole, whole.len());
    whole
}

fn escape_by_character(text: &str, attribute: bool) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attribute => out.push_str("&quot;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            _ => out.push(ch),
        }
    }
    out
}

#[test]
fn escapes_text_and_attributes_as_a_per_character_pass_does() {
    // U+00A0 is C2 A0 in UTF-8. U+00A9 shares its first byte, and U+00E0, U+10A0 and U+20A0
    // share its last one.
    let samples = [
        "",
        "plain",
        "&",
        "<>&\"'",
        "&amp;&&lt;",
        "say \"hi\" & go",
        "\u{a0}",
        "\u{a0}\u{a0}x\u{a0}",
        "\u{a9}\u{a0}\u{a9}",
        "\u{e0}\u{a0}\u{10a0}\u{20a0}",
        "é𝔽<𝔽>ü&é",
        "ends with \u{a9}",
    ];
    let dom = DomHandle::new("", "https://example.test/");
    for sample in samples {
        let p = dom.create_element("p");
        assert!(dom.set_attribute(p, "title", sample));
        append(&dom, p, dom.create_text_node(sample));

        let title = escape_by_character(sample, true);
        let text = escape_by_character(sample, false);
        assert_eq!(
            outer_html_both_ways(&dom, p),
            format!("<p title=\"{title}\">{text}</p>")
        );
        assert_eq!(dom.inner_html(p), text);
    }
}

#[test]
fn raw_text_resumes_after_an_element_inside_it() {
    let dom = DomHandle::new("", "https://example.test/");
    let script = dom.create_element("script");
    let first = append(&dom, script, dom.create_text_node("a < b"));
    let inner = append(&dom, script, dom.create_element("i"));
    append(&dom, inner, dom.create_text_node("c < d"));
    append(&dom, script, dom.create_text_node("e & f"));

    let content = "a < b<i>c &lt; d</i>e & f";
    assert_eq!(
        outer_html_both_ways(&dom, script),
        format!("<script>{content}</script>")
    );
    assert_eq!(dom.inner_html(script), content);
    // Only a walk that starts above a text node knows its parent keeps text raw.
    // On its own the same node is escaped.
    assert_eq!(outer_html_both_ways(&dom, first), "a &lt; b");
}

#[test]
fn the_name_alone_makes_an_element_void_or_raw_text() {
    let dom = DomHandle::new("", "https://example.test/");
    let svg_ns = "http://www.w3.org/2000/svg";
    let root = dom.create_element("div");
    for name in ["link", "style", "desc"] {
        let child = append(&dom, root, dom.create_element_ns(svg_ns, name));
        append(&dom, child, dom.create_text_node("a > b"));
    }
    let br = append(&dom, root, dom.create_element("br"));
    append(&dom, br, dom.create_element("b"));
    append(&dom, root, dom.create_comment("a > b"));
    let mut doc = dom.doc.borrow_mut();
    let instruction = doc.create_processing_instruction("pi", "data");
    let parent = dom.resolve_node_id(root).expect("mapped node");
    assert!(doc.append_child(parent, instruction));
    drop(doc);
    append(&dom, root, dom.create_element("p"));

    assert_eq!(
        outer_html_both_ways(&dom, root),
        "<div><link><style>a > b</style><desc>a &gt; b</desc><br><!--a > b--><p></p></div>"
    );
}

#[test]
fn siblings_follow_a_template_whose_content_ends_several_levels() {
    let paragraph = "<p id=\"p\"><template id=\"t\">a &lt; b<b>x</b>\
                     <template><i>y</i></template></template></p>";
    let div = format!("<div id=\"d\">{paragraph}<u>z</u></div>");
    let dom = DomHandle::new(
        &format!("<html><head></head><body>{div}<s></s></body></html>"),
        "https://example.test/",
    );
    let (d, p, t) = (element(&dom, "d"), element(&dom, "p"), element(&dom, "t"));

    // First as the parser leaves the content, then as a script that read it does.
    // Neither may show in the output.
    for moved in [false, true] {
        if moved {
            move_template_content(&dom, t);
        }
        assert_eq!(outer_html_both_ways(&dom, d), div, "moved {moved}");
        assert_eq!(outer_html_both_ways(&dom, p), paragraph, "moved {moved}");
        assert_eq!(
            dom.inner_html(d),
            format!("{paragraph}<u>z</u>"),
            "moved {moved}"
        );
    }
}

#[test]
fn get_html_returns_to_a_hosts_children_from_empty_and_nested_shadow_roots() {
    let dom = DomHandle::new(
        "<body><div id=a><b>1</b></div><div id=b></div><div id=c><i>2</i></div></body>",
        "https://example.test/",
    );
    let body = dom.query_selector("body").expect("query ok") as u32;
    let shadow = |host| u32::try_from(dom.attach_shadow(host, "open")).expect("shadow root");
    let [a, b, c] = ["a", "b", "c"].map(|id| shadow(element(&dom, id)));
    let nested_host = append(&dom, c, dom.create_element("p"));
    let nested = shadow(nested_host);
    let template = append(&dom, nested, dom.create_element("template"));
    append(&dom, template, dom.create_element("u"));
    move_template_content(&dom, template);

    let open = "<template shadowrootmode=\"open\">";
    assert_eq!(
        dom.get_html(body, &[a, b, c, nested], &[0; 4], false),
        format!(
            "<div id=\"a\">{open}</template><b>1</b></div>\
             <div id=\"b\">{open}</template></div>\
             <div id=\"c\">{open}<p>{open}<template><u></u></template></template></p></template>\
             <i>2</i></div>"
        )
    );
}

#[test]
fn markup_shows_the_is_value_that_is_no_attribute() {
    let dom = DomHandle::new("<body></body>", "https://example.test/");
    let button = dom.create_element("button");
    assert!(dom.set_is_value(button, "z-\"b"));
    assert!(dom.set_attribute(button, "id", "a"));
    let markup = r#"<button is="z-&quot;b" id="a"></button>"#;
    assert_eq!(dom.outer_html(button), markup);
    assert_eq!(dom.outer_html(dom.deep_clone_node(button)), markup);

    assert!(dom.set_attribute(button, "is", "x-own"));
    assert_eq!(
        dom.outer_html(button),
        r#"<button id="a" is="x-own"></button>"#
    );
}
