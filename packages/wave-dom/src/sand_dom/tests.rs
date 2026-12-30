use super::*;
use crate::ShadowRootMode;

fn find(doc: &Document, selector: &str) -> WaveNodeId {
    doc.query_selector(doc.root(), selector)
        .expect("selector")
        .expect("element")
}

#[test]
fn tree_order_text_comment_and_case_rules() {
    let mut doc = Document::from_html(
        "<div ID=\"Hero\" CLASS=\"Alpha beta\" data-X=\"1\">a<!--c--><p>b</p>\
             <svg viewBox=\"0 0 1 1\"><circle></circle></svg></div>",
    );
    let div = NodeId(find(&doc, "div").index());
    let svg = NodeId(find(&doc, "svg").index());
    let dom = SandDom::new(&doc);
    let text = dom.first_child(div).expect("text");
    let comment = dom.next_sibling(text).expect("comment");
    let p = dom.next_sibling(comment).expect("p");
    assert_eq!(dom.parent(text), Some(div));
    assert_eq!(dom.prev_sibling(p), Some(comment));
    assert_eq!(dom.next_sibling(p), Some(svg));
    assert_eq!(dom.text(text), Some("a"));
    assert_eq!(dom.text(comment), None);
    assert_eq!(dom.id_str(div), Some("Hero"));
    assert!(!dom.has_class(div, "alpha", false) && dom.has_class(div, "alpha", true));
    assert_eq!(dom.attr_value(div, "DATA-X"), Some("1"));
    assert_eq!(dom.namespace(svg), NamespaceId::Svg);
    assert_eq!(dom.attr_value(svg, "viewBox"), Some("0 0 1 1"));
    assert_eq!(dom.attr_value(svg, "viewbox"), None);
    assert_eq!(dom.attr_value(div, "data-X"), Some("1"));
    assert!(dom.is_quirks_mode() && dom.is_html_document());
    let strict = Document::from_html("<!DOCTYPE html>");
    assert!(!SandDom::new(&strict).is_quirks_mode());
    let hovered = find(&doc, "div");
    assert!(doc.set_element_state(hovered, StyloState::HOVER, true));
    let state = SandDom::new(&doc).element_state(div);
    assert!(state.contains(ElementState::HOVER) && !state.contains(ElementState::FOCUS));
}

#[test]
fn shadow_host_flat_parent_and_assigned_slot() {
    let mut doc = Document::from_html("<div id=\"host\"><span slot=\"s\">hi</span></div>");
    let host = find(&doc, "#host");
    let slotted = find(&doc, "span");
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow");
    assert!(doc.set_inner_html(shadow, "<slot name=\"s\"></slot>"));
    doc.flush_slot_assignments();
    let dom = SandDom::new(&doc);
    let h = NodeId(host.index());
    let sp = NodeId(slotted.index());
    let sh = NodeId(shadow.index());
    let slot = dom.first_child(sh).expect("slot");
    assert_eq!(dom.shadow_host(h), Some(h));
    assert_eq!(dom.flat_parent(sh), Some(h));
    assert_eq!(dom.flat_parent(sp), Some(slot));
    assert_eq!(dom.assigned_slot(sp), Some(slot));
}

#[test]
fn direction_state_and_own_dir_match_stylo() {
    let doc = Document::from_html(
        "<!doctype html><html id=html dir=ltr><body><div id=a dir=rtl></div>\
         <div id=b dir=auto>\u{5e9}\u{5dc}</div><div id=c dir=auto>hello</div>\
         <bdi id=d>\u{5e9}</bdi><input id=e type=tel><input id=f type=text dir=auto value=\u{5e9}>\
         <input id=g type=checkbox dir=auto value=\u{5e9}><div id=h dir=bogus></div>\
         <svg id=j dir=rtl></svg></body></html>",
    );
    for id in ["html", "a", "b", "c", "d", "e", "f", "g", "h", "j"] {
        let node = find(&doc, &format!("#{id}"));
        let sand = dir_state(&doc, node);
        let stylo = crate::stylo_bridge::dir_state(&doc, node);
        let same_state = match (sand, stylo) {
            (None, None) => true,
            (Some(DirState::Ltr), Some(crate::stylo_bridge::DirState::Ltr)) => true,
            (Some(DirState::Rtl), Some(crate::stylo_bridge::DirState::Rtl)) => true,
            (Some(DirState::Auto), Some(crate::stylo_bridge::DirState::Auto)) => true,
            _ => false,
        };
        assert!(same_state, "dir_state #{id}");
        assert_eq!(
            own_dir(&doc, node),
            crate::stylo_bridge::own_dir(&doc, node),
            "#{id}"
        );
    }
}
