// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use markup5ever::LocalName;
use stylo_dom::ElementState;
use url::Url;

use super::{Document, NamespaceId, NodeId, ShadowRootMode, Viewport, LINK_READS};

fn app_url(fragment: &str) -> Url {
    Url::parse(&format!("https://example.test/app#{fragment}")).expect("valid URL")
}

fn page(fragment: &str, body: &str) -> Document {
    let html = format!("<!doctype html><body>{body}</body>");
    Document::parse_html(&html, app_url(fragment), Viewport::default())
}

fn select(doc: &Document, selector: &str) -> Vec<NodeId> {
    doc.query_selector_all(doc.root(), selector)
        .expect("valid selector")
}

fn only(doc: &Document, selector: &str) -> NodeId {
    let found = select(doc, selector);
    assert_eq!(found.len(), 1, "{selector}");
    found[0]
}

fn set(doc: &mut Document, node: NodeId, name: &str, value: &str) {
    assert!(doc.set_attr(node, LocalName::from(name), NamespaceId::None, None, value));
}

fn unset(doc: &mut Document, node: NodeId, name: &str) {
    assert!(doc.remove_attr(node, &LocalName::from(name), NamespaceId::None));
}

fn detached(doc: &mut Document, html: &str) -> NodeId {
    let block = doc.create_element(LocalName::from("section"), NamespaceId::Html, None);
    assert!(doc.set_inner_html(block, html));
    block
}

fn is_marked(doc: &Document, node: NodeId) -> bool {
    doc.element(node)
        .is_some_and(|el| el.state().contains(ElementState::URLTARGET))
}

fn target_position(doc: &Document) -> Option<usize> {
    let target = *select(doc, ":target").first()?;
    select(doc, "*").iter().position(|&node| node == target)
}

/// The target is `expected`, and is also where a document parsed from the same markup at the same
/// URL finds it, which never saw a mutation.
#[track_caller]
fn assert_target(doc: &Document, expected: Option<NodeId>) {
    assert_eq!(select(doc, ":target"), Vec::from_iter(expected));
    let html = format!("<!doctype html>{}", doc.inner_html(doc.root()));
    let fresh = Document::parse_html(&html, doc.document_url().clone(), Viewport::default());
    assert_eq!(target_position(doc), target_position(&fresh), "{html}");
}

fn reads_during(run: impl FnOnce()) -> usize {
    let before = LINK_READS.get();
    run();
    LINK_READS.get() - before
}

fn append_and_remove(doc: &mut Document, parent: NodeId) {
    let block = detached(doc, "<b id=new>new</b>");
    assert!(doc.append_child(parent, block));
    doc.remove_node(block);
}

fn reads_per_mutation(fragment: &str, rows: usize) -> [usize; 5] {
    let rows: String = (0..rows)
        .map(|row| format!("<li id=r{row}><a name=n{row}>{row}</a></li>"))
        .collect();
    let body = format!("<h1 id=here>Inbox</h1><ul>{rows}</ul><p>edited</p>");
    let mut doc = page(fragment, &body);
    let edited = only(&doc, "p");
    let text = doc
        .links(edited)
        .and_then(|links| links.first_child())
        .expect("text");
    set(&mut doc, edited, "id", "x");
    [
        reads_during(|| set(&mut doc, edited, "id", "other")),
        reads_during(|| set(&mut doc, edited, "title", "t")),
        reads_during(|| set(&mut doc, edited, "class", "c")),
        reads_during(|| assert!(doc.set_text(text, "again"))),
        reads_during(|| append_and_remove(&mut doc, edited)),
    ]
}

#[test]
fn a_mutation_that_keeps_the_target_reads_the_same_nodes_on_any_page() {
    for fragment in ["/inbox", "a%20b", "here"] {
        let small = reads_per_mutation(fragment, 40);
        let large = reads_per_mutation(fragment, 640);
        assert_eq!(small, large, "#{fragment}: id, title, class, text, child");
    }
}

#[test]
fn an_id_or_anchor_name_set_later_moves_the_target() {
    let mut doc = page("here", "<p>1</p><div>2</div><a>3</a>");
    let (p, div, a) = (only(&doc, "p"), only(&doc, "div"), only(&doc, "a"));
    assert_target(&doc, None);
    set(&mut doc, div, "name", "here");
    assert_target(&doc, None);
    set(&mut doc, a, "name", "here");
    assert_target(&doc, Some(a));
    set(&mut doc, div, "id", "here");
    assert_target(&doc, Some(div));
    set(&mut doc, p, "id", "here");
    assert_target(&doc, Some(p));
    set(&mut doc, p, "id", "there");
    assert_target(&doc, Some(div));
    unset(&mut doc, div, "id");
    assert_target(&doc, Some(a));
    unset(&mut doc, a, "name");
    assert_target(&doc, None);
}

#[test]
fn inserting_moving_and_removing_a_subtree_moves_the_target() {
    let mut doc = page("here", "<nav></nav><main></main><aside></aside>");
    let (nav, main) = (only(&doc, "nav"), only(&doc, "main"));
    let aside = only(&doc, "aside");
    let late = detached(&mut doc, "<p><b id=here>late</b></p>");
    assert_target(&doc, None);
    assert!(doc.append_child(aside, late));
    let late_match = only(&doc, "aside b");
    assert_target(&doc, Some(late_match));

    let early = detached(&mut doc, "<p><i id=here>early</i></p>");
    assert_target(&doc, Some(late_match));
    assert!(doc.append_child(nav, early));
    let early_match = only(&doc, "nav i");
    assert_target(&doc, Some(early_match));
    assert!(doc.insert_before(early, late));
    assert_target(&doc, Some(late_match));
    assert!(doc.append_child(main, late));
    assert_target(&doc, Some(early_match));

    doc.detach_node(early);
    assert_target(&doc, Some(late_match));
    assert!(!is_marked(&doc, early_match));
    assert!(doc.insert_before(main, early));
    assert_target(&doc, Some(early_match));
    doc.remove_node(early);
    assert_target(&doc, Some(late_match));

    assert!(doc.set_inner_html(main, "<u>none</u>"));
    assert_target(&doc, None);
    assert!(doc.set_inner_html(main, "<a name=here>new</a>"));
    let anchor = only(&doc, "main a");
    assert_target(&doc, Some(anchor));
    doc.remove_node(anchor);
    assert_target(&doc, None);
}

#[test]
fn a_match_outside_the_document_tree_is_not_the_target() {
    let mut doc = page("here", "<div></div><p id=here>x</p>");
    let (body, host, p) = (only(&doc, "body"), only(&doc, "div"), only(&doc, "p"));
    assert_target(&doc, Some(p));
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root");
    assert!(doc.append_child(shadow, p));
    assert!(!is_marked(&doc, p));
    assert!(doc.append_child(body, p));
    assert_eq!(select(&doc, ":target"), [p]);
    let block = detached(&mut doc, "");
    assert!(doc.append_child(block, p));
    assert!(!is_marked(&doc, p));
}

#[test]
fn the_fragment_as_written_wins_over_its_decoded_form() {
    let body = "<a name='b c'>1</a><p id='b c'>2</p><a name='b%20c'>3</a><p id='b%20c'>4</p>";
    let mut doc = page("b%20c", body);
    let matches = select(&doc, "body > *");
    for (index, attribute) in [(3, "id"), (2, "name"), (1, "id"), (0, "name")] {
        assert_target(&doc, Some(matches[index]));
        unset(&mut doc, matches[index], attribute);
    }
    assert_target(&doc, None);

    let doc = page("é", "<p id='é'>x</p>");
    assert_target(&doc, Some(only(&doc, "p")));
}

#[test]
fn top_is_an_element_only_when_one_has_that_id() {
    let mut doc = page("top", "<p>x</p>");
    let p = only(&doc, "p");
    assert_target(&doc, None);
    set(&mut doc, p, "id", "top");
    assert_target(&doc, Some(p));
}

#[test]
fn changes_after_a_new_url_follow_its_fragment() {
    let mut doc = page("a", "<p id=a>1</p><div id=b>2</div><ul>3</ul>");
    let (p, div, ul) = (only(&doc, "p"), only(&doc, "div"), only(&doc, "ul"));
    assert_target(&doc, Some(p));
    doc.set_url(app_url("b"));
    assert_target(&doc, Some(div));
    set(&mut doc, p, "id", "b");
    assert_target(&doc, Some(p));
    set(&mut doc, p, "id", "a");
    assert_target(&doc, Some(div));

    doc.set_url(app_url("later"));
    assert_target(&doc, None);
    set(&mut doc, ul, "id", "later");
    assert_target(&doc, Some(ul));
    doc.set_base_url(Url::parse("https://other.test/#a").expect("valid URL"));
    assert_target(&doc, Some(ul));
    doc.set_url(app_url(""));
    assert_target(&doc, None);
}

fn is_hidden(doc: &Document, node: NodeId) -> bool {
    doc.with_computed_style(node, |style| style.get_box().display.is_none())
        .expect("styled")
}

#[test]
fn a_fragment_navigation_restyles_only_what_the_target_reaches() {
    let mut doc = page(
        "a",
        "<style>:target{display:none}</style><p id=a>1</p><p id=b>2</p>",
    );
    let (a, b) = (only(&doc, "#a"), only(&doc, "#b"));
    doc.resolve_styles();
    assert_eq!((is_hidden(&doc, a), is_hidden(&doc, b)), (true, false));
    doc.set_url(app_url("b"));
    assert!(!doc.full_restyle_needed);
    doc.resolve_styles();
    assert_eq!((is_hidden(&doc, a), is_hidden(&doc, b)), (false, true));
}

#[test]
fn a_history_entry_moves_the_base_url_but_not_the_target() {
    let mut doc = page("a", "<p id=a>1</p><p id=b>2</p>");
    let (a, b) = (only(&doc, "#a"), only(&doc, "#b"));
    let pushed = Url::parse("https://example.test/deep/page#b").expect("valid URL");
    doc.resolve_styles();
    doc.set_history_url(pushed.clone());
    assert_eq!(select(&doc, ":target"), [a]);
    assert_eq!(doc.base_url(), &pushed);
    assert!(!doc.full_restyle_needed);
    set(&mut doc, b, "title", "still not a navigation");
    assert_eq!(select(&doc, ":target"), [a]);
    doc.set_url(pushed);
    assert_eq!(select(&doc, ":target"), [b]);
}

#[test]
fn content_copied_from_the_selected_option_can_hold_the_target() {
    let body = "<select><button><selectedcontent></selectedcontent></button>\
        <option>1</option><option><b id=here>2</b></option></select>";
    let mut doc = page("here", body);
    let option = select(&doc, "option")[1];
    assert_eq!(select(&doc, ":target"), [only(&doc, "option b")]);
    set(&mut doc, option, "selected", "");
    assert_eq!(select(&doc, ":target"), [only(&doc, "selectedcontent b")]);
}
