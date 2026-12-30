use super::*;
use sand::animation_set::AnimationSet;
use sand::cssom::parse_keyframes;
use sand::limits::StyleLimits;
use sand::properties::PropertyId;
use wave_dom::element::NamespaceId;
use wave_dom::sand_dom::styled_by_both;
use wave_dom::{Document, ShadowRootMode};

fn node(doc: &Document, selector: &str) -> NodeId {
    let id = doc.query_selector(doc.root(), selector).unwrap().unwrap();
    NodeId(id.index() as u32)
}

fn css_animations(
    html: &str,
    rules: &[sand::cssom::animation::KeyframesRule],
) -> (AnimationSet, Document) {
    let (doc, styles) = styled_by_both(html);
    let mut set = AnimationSet::default();
    for selector in ["#a", "#b"] {
        let id = node(&doc, selector);
        let style = styles.style_for(id.0 as usize);
        let ext = styles.pool.ext_style(styles.pool.get(style).ext);
        set.update_css_animations(
            (id, None),
            ext,
            &styles.pool,
            |name| rules.iter().find(|r| r.name == name),
            0.0,
        );
    }
    (set, doc)
}

#[test]
fn animation_events_match_chrome_phases_and_ranks() {
    let html = r#"<div id=a style="animation: spin 1s linear 2"></div>
        <div id=b style="animation: spin 1s linear 2"></div>"#;
    let rules = parse_keyframes(
        "@keyframes spin { from { opacity: 0 } to { opacity: 1 } }",
        &StyleLimits::default(),
    );
    let (mut set, doc) = css_animations(html, &rules);
    let mut prev = AnimationStates::default();
    let mut out = Vec::new();
    let map = |n: NodeId| Some(n.0);
    collect_animation_events(&set, &doc, 0.0, &mut prev, true, false, &mut out, map);
    assert_eq!(
        out.iter().map(|e| e.kind).collect::<Vec<_>>(),
        ["animationstart", "animationstart"]
    );
    assert!(out[0].node_id < out[1].node_id, "document order ranks");

    out.clear();
    collect_animation_events(&set, &doc, 1500.0, &mut prev, true, false, &mut out, map);
    assert_eq!(out.len(), 2);
    assert!(out
        .iter()
        .all(|e| e.kind == "animationiteration" && e.elapsed_time == 1000.0));

    out.clear();
    collect_animation_events(&set, &doc, 2500.0, &mut prev, true, false, &mut out, map);
    assert!(out
        .iter()
        .all(|e| e.kind == "animationend" && e.elapsed_time == 2000.0));

    let mut prev = AnimationStates::default();
    let mut out = Vec::new();
    collect_animation_events(&set, &doc, 0.0, &mut prev, true, false, &mut out, map);
    out.clear();
    set.remove_node(NodeId(node(&doc, "#a").0));
    collect_animation_events(&set, &doc, 500.0, &mut prev, true, false, &mut out, map);
    assert_eq!(out.len(), 1);
    assert_eq!(
        (out[0].kind, out[0].elapsed_time),
        ("animationcancel", 500.0)
    );
}

#[test]
fn transition_events_include_elapsed_and_pseudo() {
    let html = r#"<div id=a style="transition: opacity 1s linear"></div>"#;
    let (doc, styles) = styled_by_both(html);
    let id = node(&doc, "#a");
    let style = styles.style_for(id.0 as usize);
    let ext = styles.pool.ext_style(styles.pool.get(style).ext);
    let mut set = AnimationSet::default();
    for pseudo in [None, Some(PseudoElement::Before)] {
        set.update_transitions(
            (id, pseudo),
            &[(PropertyId::Opacity, "0")],
            &[(PropertyId::Opacity, "1")],
            ext,
            &styles.pool,
            0.0,
        );
    }
    let mut prev = TransitionStates::default();
    let mut out = Vec::new();
    let map = |n: NodeId| Some(n.0);
    collect_events(&set, &doc, 0.0, &mut prev, &mut out, map);
    assert_eq!(out.len(), 4);
    assert!(out
        .iter()
        .any(|e| e.kind == "transitionrun" && e.pseudo == Some(PseudoElement::Before)));
    assert!(out
        .iter()
        .any(|e| e.kind == "transitionstart" && e.pseudo.is_none()));
    out.clear();
    collect_events(&set, &doc, 1000.0, &mut prev, &mut out, map);
    assert_eq!(out.len(), 2);
    assert!(out
        .iter()
        .all(|e| e.kind == "transitionend" && e.elapsed_time == 1000.0));

    out.clear();
    set.remove_node(id);
    collect_events(&set, &doc, 1200.0, &mut prev, &mut out, map);
    assert!(out.iter().all(|e| e.kind == "transitionend"));
}

#[test]
fn tree_ranks_walk_document_order() {
    let (doc, _) = styled_by_both("<div id=a></div><div id=b></div>");
    let a = node(&doc, "#a");
    let b = node(&doc, "#b");
    let needed: HashSet<NodeId> = [a, b].into_iter().collect();
    let ranks = tree_ranks(&doc, &needed);
    assert!(ranks[&a] < ranks[&b]);
}

#[test]
fn tree_ranks_follow_the_flat_tree_through_slots() {
    let mut doc = Document::from_html("<div id=h><p id=s></p></div>");
    let host = doc.query_selector(doc.root(), "#h").unwrap().unwrap();
    let shadow = doc.attach_shadow(host, ShadowRootMode::Open).unwrap();
    let slot = doc.create_element(html5ever::LocalName::from("slot"), NamespaceId::Html, None);
    let direct = doc.create_element(html5ever::LocalName::from("span"), NamespaceId::Html, None);
    doc.append_child(shadow, slot);
    doc.append_child(shadow, direct);
    flat_tree::assign_all_dirty_slots(&mut doc);
    let slotted = doc.query_selector(doc.root(), "#s").unwrap().unwrap();
    let slot = NodeId(slot.index());
    let direct = NodeId(direct.index());
    let slotted = NodeId(slotted.index());
    let needed: HashSet<NodeId> = [slot, slotted, direct].into_iter().collect();
    let ranks = tree_ranks(&doc, &needed);
    assert!(
        ranks[&slot] < ranks[&slotted],
        "slot precedes its slotted child"
    );
    assert!(
        ranks[&slotted] < ranks[&direct],
        "slotted content precedes the next flat child"
    );
}
