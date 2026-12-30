// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Chunked parse tests: every-byte splits, mutations between chunks and the `</script>` pause.

use super::{parse_html, ParseStream, ScriptKind};
use crate::element::NamespaceId;
use crate::{Document, NodeId, Viewport};
use html5ever::local_name;
use url::Url;

fn base_url() -> Url {
    Url::parse("https://example.test/").expect("static URL parses")
}

fn open_stream(xml: bool) -> ParseStream {
    ParseStream::new(base_url(), Viewport::default(), true, xml)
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

const DOCS: [&str; 12] = [
    "<!doctype html><html><head><title>t &amp; u</title></head><body><p id=a class=\"x y\">Hello &lt;world&gt;</p></body></html>",
    "<div class=\"one two\" data-x='a&b'>text</div><input disabled value=\"v\">",
    "<p>a &amp; b &#x1F600; &notanentity; &copy</p>",
    "<p>caf\u{e9} \u{1f600} \u{4e2d}\u{6587}</p>",
    "<p>line1\r\nline2\rline3\nline4</p>",
    "<script>var s = \"<p>&amp;</p>\";</script><p>after</p>",
    "<style>p::before { content: \"<x>\"; }</style><p>styled</p>",
    "<textarea>a &amp; <b>raw</b></textarea><p>after</p>",
    "<!-- c --><!doctype html><html><body><table>foster<tr><td>cell</td></tr></table></body></html>",
    "<div><template shadowrootmode=\"open\"><span>shadow</span></template><p>light</p></div>",
    "\u{feff}<svg viewBox=\"0 0 10 10\"><circle r=\"4\"/></svg><math><mi>x</mi></math>",
    "<p>unclosed <b>bold <i>italic</p> tail<br>end",
];

#[test]
fn every_byte_split_matches_the_one_shot_tree() {
    for (index, html) in DOCS.iter().enumerate() {
        let one_shot = parse_html(html, base_url(), Viewport::default());
        let expected = one_shot.inner_html(one_shot.root());
        let quirks = one_shot.quirks_mode();
        let bytes = html.as_bytes();
        for split in 0..=bytes.len() {
            let mut stream = open_stream(false);
            stream.feed(&bytes[..split]);
            stream.feed(&bytes[split..]);
            let doc = stream.finish();
            assert_eq!(
                doc.inner_html(doc.root()),
                expected,
                "doc {index} split {split}"
            );
            assert_eq!(doc.quirks_mode(), quirks, "doc {index} split {split}");
        }
        let mut stream = open_stream(false);
        for byte in bytes {
            stream.feed(std::slice::from_ref(byte));
        }
        let doc = stream.finish();
        assert_eq!(doc.inner_html(doc.root()), expected, "doc {index} bytes");
        let mut stream = open_stream(false);
        let mut next = stream.feed_paused(bytes);
        while next.is_some() {
            next = stream.resume();
        }
        let doc = stream.finish();
        assert_eq!(doc.inner_html(doc.root()), expected, "doc {index} paused");
    }
}

#[test]
fn mutations_between_chunks_keep_the_parse_going() {
    let mut stream = open_stream(false);
    stream.feed(b"<ul id=list><li id=a>one</li><li id=b>tw");
    stream.with_document(|doc| {
        let list = doc.get_element_by_id("list").expect("list");
        let a = doc.get_element_by_id("a").expect("first item");
        let b = doc.get_element_by_id("b").expect("open item");
        let added = doc.create_element(local_name!("li"), NamespaceId::Html, None);
        doc.set_attr(added, local_name!("id"), NamespaceId::None, None, "added");
        doc.append_child(list, added);
        doc.append_child(list, a);
        doc.remove_node(b);
    });
    stream.feed(b"o</li><li id=c>three</li></ul>");
    let doc = stream.finish();
    let list = doc.get_element_by_id("list").expect("list");
    assert_eq!(doc.text_content(list), "onethree");
    let mut ids = Vec::new();
    let mut child = doc.links(list).and_then(|l| l.first_child());
    while let Some(id) = child {
        if doc.element(id).is_some() {
            ids.push(doc.attr(id, &local_name!("id")).unwrap_or("").to_owned());
        }
        child = doc.links(id).and_then(|l| l.next_sibling);
    }
    assert_eq!(ids, ["added", "a", "c"]);
}

#[test]
fn script_pause_writes_at_the_pause_point_and_resumes() {
    let mut stream = open_stream(false);
    assert!(!stream.write_document("ignored"));
    let text = b"<div><script id=one>1</script><script id=two>2</script>";
    let first = stream.feed_paused(text).expect("first script");
    assert!(stream.write_document("bet"));
    assert!(stream.write_document("ween"));
    let second = stream.resume().expect("second script");
    assert_ne!(first, second);
    assert!(stream.write_document("<b>bold</b>"));
    assert_eq!(stream.resume(), None);
    assert!(!stream.write_document("late"));
    let doc = stream.finish();
    let one = doc.get_element_by_id("one").expect("first script");
    let two = doc.get_element_by_id("two").expect("second script");
    assert_eq!(doc.text_content(one), "1");
    assert_eq!(doc.text_content(two), "2");
    let between = doc
        .links(one)
        .and_then(|l| l.next_sibling)
        .expect("write one");
    assert_eq!(doc.text(between), Some("between"));
    assert_eq!(doc.links(between).and_then(|l| l.next_sibling), Some(two));
    let bold = doc
        .links(two)
        .and_then(|l| l.next_sibling)
        .expect("write two");
    assert_eq!(doc.text_content(bold), "bold");
    assert_eq!(doc.links(bold).and_then(|l| l.next_sibling), None);
}

#[test]
fn pause_survives_a_split_end_tag_and_xml_never_pauses() {
    let mut stream = open_stream(false);
    assert_eq!(stream.feed_paused(b"<div><script>a</scr"), None);
    let script = stream
        .feed_paused(b"ipt>b</div>")
        .expect("script after split");
    assert!(stream.write_document("w"));
    assert_eq!(stream.resume(), None);
    let doc = stream.finish();
    assert!(doc.element(script.0).is_some());
    let div = find_element(&doc, "div").expect("div");
    assert_eq!(doc.text_content(div), "awb");
    let mut xml = open_stream(true);
    assert_eq!(xml.feed_paused(b"<root><script>1</script></root>"), None);
    assert!(!xml.write_document("x"));
    let xml_doc = xml.finish();
    let root = find_element(&xml_doc, "root").expect("root");
    assert_eq!(xml_doc.text_content(root), "1");
}

#[test]
fn every_script_kind_is_classified_by_the_html_standard() {
    let cases: [(&str, ScriptKind); 18] = [
        ("<script>1</script>", ScriptKind::BlockingClassic),
        ("<script src=a.js></script>", ScriptKind::BlockingClassic),
        ("<script defer>1</script>", ScriptKind::BlockingClassic),
        (
            "<script language=JavaScript>1</script>",
            ScriptKind::BlockingClassic,
        ),
        ("<script async src=a.js></script>", ScriptKind::Async),
        ("<script defer src=a.js></script>", ScriptKind::Defer),
        ("<script type=module>1</script>", ScriptKind::Module),
        ("<script type=importmap>{}</script>", ScriptKind::ImportMap),
        (
            "<script type=text/template>1</script>",
            ScriptKind::NotRunType,
        ),
        (
            "<script language=vbscript>1</script>",
            ScriptKind::NotRunLanguage,
        ),
        (
            "<script for=document event=onload>1</script>",
            ScriptKind::NotRunForEvent,
        ),
        ("<script src=\"\"></script>", ScriptKind::NotRunEmptySrc),
        ("<script nomodule>1</script>", ScriptKind::NotRunNoModule),
        ("<script></script>", ScriptKind::NotRunNoSource),
        ("<svg><script>1</script></svg>", ScriptKind::BlockingClassic),
        (
            "<svg><script href=a.js></script></svg>",
            ScriptKind::BlockingClassic,
        ),
        (
            "<svg><script async href=a.js></script></svg>",
            ScriptKind::Async,
        ),
        (
            "<svg><script type=text/template>1</script></svg>",
            ScriptKind::NotRunType,
        ),
    ];
    for (html, expected) in cases {
        let mut stream = open_stream(false);
        let pause = stream.feed_paused(html.as_bytes()).expect(html);
        assert_eq!(pause.1, expected, "{html}");
        assert_eq!(stream.resume(), None, "{html}");
        let _ = stream.finish();
    }
}

#[test]
fn script_page_chunk_borders_match_one_chunk() {
    let html = concat!(
        "<div id=a></div><script id=s1>1</script>",
        "<script async src=a.js></script><svg><script>2</script></svg>",
        "<template><script>3</script></template><!-- <script>4</script> -->",
        "<textarea><script>5</script></textarea><p id=after>end</p>"
    );
    let one_shot = parse_html(html, base_url(), Viewport::default());
    let expected = one_shot.inner_html(one_shot.root());
    let bytes = html.as_bytes();
    for split in 0..=bytes.len() {
        let mut stream = open_stream(false);
        stream.feed(&bytes[..split]);
        stream.feed(&bytes[split..]);
        let doc = stream.finish();
        assert_eq!(doc.inner_html(doc.root()), expected, "split {split}");
        let mut stream = open_stream(false);
        let mut pause = stream.feed_paused(&bytes[..split]);
        while pause.is_some() {
            pause = stream.resume();
        }
        pause = stream.feed_paused(&bytes[split..]);
        while pause.is_some() {
            pause = stream.resume();
        }
        let doc = stream.finish();
        assert_eq!(doc.inner_html(doc.root()), expected, "paused split {split}");
    }
}

#[test]
fn script_text_outside_a_script_element_never_pauses() {
    let html = concat!(
        "<!-- <script>1</script> -->",
        "<template><script>2</script></template>",
        "<textarea><script>3</script></textarea>"
    );
    let mut stream = open_stream(false);
    assert_eq!(stream.feed_paused(html.as_bytes()), None);
    assert_eq!(stream.resume(), None);
    assert!(!stream.write_document("x"));
    let doc = stream.finish();
    let textarea = find_element(&doc, "textarea").expect("textarea");
    assert_eq!(doc.text_content(textarea), "<script>3</script>");
}
