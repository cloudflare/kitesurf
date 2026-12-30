use super::*;
use crate::element::NamespaceId;
use crate::parse::parse_html;
use crate::Viewport;
use html5ever::local_name;
use url::Url;

fn page(html: &str) -> Document {
    let url = Url::parse("https://stream.test/").expect("static URL parses");
    parse_html(html, url, Viewport::default())
}

fn by_id(doc: &Document, id: &str) -> NodeId {
    doc.get_element_by_id(id).expect("element by id")
}

#[test]
fn pending_sheets_block_scripts_and_paint_until_they_settle() {
    for html in [
        "<!doctype html><html><head><link id=l rel=stylesheet href=/a.css>\
         <script id=s></script></head><body><p>x</p></body></html>",
        "<!doctype html><html><head><style id=l>@import url(/a.css);</style>\
         <script id=s></script></head><body><p>x</p></body></html>",
        "<!doctype html><html><head><link id=l rel=stylesheet href=/a.css blocking=render>\
         <script id=s></script></head><body><p>x</p></body></html>",
        "<!doctype html><html><head></head><body><link id=l rel=stylesheet href=/a.css \
         blocking=render><p>x</p><script id=s></script></body></html>",
    ] {
        let mut doc = page(html);
        let sheet = by_id(&doc, "l");
        let script = by_id(&doc, "s");
        doc.begin_pending_stylesheet(sheet);
        assert!(!doc.may_paint_now(), "{html} holds the paint");
        assert!(doc.is_script_blocked_by_pending_stylesheet(script));
        doc.settle_pending_stylesheet(sheet);
        assert!(doc.may_paint_now(), "{html} holds the paint");
        assert!(!doc.is_script_blocked_by_pending_stylesheet(script));
    }
}

#[test]
fn sheets_that_do_not_apply_do_not_block() {
    for head in [
        "<link id=l rel=stylesheet href=/a.css media=print>",
        "<link id=l rel=stylesheet href=/a.css media=\"(max-width: 100px)\">",
        "<link id=l rel=\"alternate stylesheet\" title=alt href=/a.css>",
        "<link id=l rel=stylesheet href=/a.css disabled>",
        "<style id=l media=print>@import url(/a.css);</style>",
    ] {
        let mut doc = page(&format!(
            "<!doctype html><html><head>{head}<script id=s></script></head>\
             <body><p>x</p></body></html>"
        ));
        let sheet = by_id(&doc, "l");
        let script = by_id(&doc, "s");
        doc.begin_pending_stylesheet(sheet);
        assert!(doc.may_paint_now(), "{head} holds the paint");
        assert!(
            !doc.is_script_blocked_by_pending_stylesheet(script),
            "{head} blocks the script"
        );
    }
}

#[test]
fn a_body_sheet_blocks_only_the_scripts_after_it() {
    let mut doc = page(
        "<!doctype html><html><head></head><body>\
         <script id=before></script><link id=l rel=stylesheet href=/a.css>\
         <script id=after></script><link id=p rel=stylesheet href=/b.css media=print>\
         <script id=last></script></body></html>",
    );
    let link = by_id(&doc, "l");
    let print_link = by_id(&doc, "p");
    let before = by_id(&doc, "before");
    let after = by_id(&doc, "after");
    let last = by_id(&doc, "last");
    doc.begin_pending_stylesheet(link);
    doc.begin_pending_stylesheet(print_link);
    assert!(doc.may_paint_now(), "a body sheet does not hold the paint");
    assert!(!doc.is_script_blocked_by_pending_stylesheet(before));
    assert!(doc.is_script_blocked_by_pending_stylesheet(after));
    assert!(doc.is_script_blocked_by_pending_stylesheet(last));
    assert!(!doc.is_script_blocked_by_pending_stylesheet(link));
    doc.settle_pending_stylesheet(link);
    assert!(!doc.is_script_blocked_by_pending_stylesheet(after));
    assert!(!doc.is_script_blocked_by_pending_stylesheet(last));
}

#[test]
fn script_inserted_sheets_do_not_block_parser_scripts() {
    for blocking in [false, true] {
        let mut doc = page(
            "<!doctype html><html><head></head><body><p>x</p><script id=s></script></body></html>",
        );
        let head = doc
            .query_selector(doc.root(), "head")
            .expect("query")
            .expect("head");
        let link = doc.create_element(local_name!("link"), NamespaceId::Html, None);
        doc.set_attr(
            link,
            local_name!("rel"),
            NamespaceId::None,
            None,
            "stylesheet",
        );
        doc.set_attr(link, local_name!("href"), NamespaceId::None, None, "/a.css");
        if blocking {
            doc.set_attr(
                link,
                local_name!("blocking"),
                NamespaceId::None,
                None,
                "render",
            );
        }
        doc.append_child(head, link);
        doc.begin_pending_stylesheet(link);
        let script = by_id(&doc, "s");
        assert_eq!(doc.may_paint_now(), !blocking);
        assert!(!doc.is_script_blocked_by_pending_stylesheet(script));
    }
}

#[test]
fn a_removed_link_unblocks() {
    let mut doc = page(
        "<!doctype html><html><head><link id=l rel=stylesheet href=/a.css></head>\
         <body><p>x</p><script id=s></script></body></html>",
    );
    let link = by_id(&doc, "l");
    let script = by_id(&doc, "s");
    doc.begin_pending_stylesheet(link);
    assert!(doc.is_script_blocked_by_pending_stylesheet(script));
    doc.detach_node(link);
    assert!(doc.may_paint_now());
    assert!(!doc.is_script_blocked_by_pending_stylesheet(script));
}
