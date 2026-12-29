use super::*;
use crate::element::{NamespaceId, ShadowRootMode};
use crate::Document;
use markup5ever::LocalName;

fn html_element(doc: &mut Document, name: &str) -> NodeId {
    doc.create_element(LocalName::from(name), NamespaceId::Html, None)
}

fn text_node(doc: &mut Document, text: &str) -> NodeId {
    doc.create_text(text)
}

fn set_attr(doc: &mut Document, node: NodeId, name: &str, value: &str) {
    doc.set_attr(node, LocalName::from(name), NamespaceId::None, None, value);
}

fn shadow_host(doc: &mut Document) -> (NodeId, NodeId) {
    let host = html_element(doc, "div");
    doc.append_child(doc.root(), host);
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root attaches");
    (host, shadow)
}

#[test]
fn light_children_can_meet_in_the_middle_without_wrapping() {
    let mut doc = Document::new();
    let parent = html_element(&mut doc, "p");
    assert_eq!(light_children(&doc, parent).next_back(), None);
    let a = text_node(&mut doc, "a");
    let b = html_element(&mut doc, "span");
    let c = text_node(&mut doc, "c");
    for child in [a, b, c] {
        doc.append_child(parent, child);
    }
    assert_eq!(
        light_children(&doc, parent).rev().collect::<Vec<_>>(),
        [c, b, a]
    );
    let mut children = light_children(&doc, parent);
    assert_eq!(children.next(), Some(a));
    assert_eq!(children.next_back(), Some(c));
    assert_eq!(children.next_back(), Some(b));
    assert_eq!(children.next(), None);
    assert_eq!(children.next_back(), None);
}

#[test]
fn flat_child_fast_path_matches_light_dom_and_shadow_docs() {
    let mut plain = Document::new();
    let parent = html_element(&mut plain, "div");
    plain.append_child(plain.root(), parent);
    let first = html_element(&mut plain, "span");
    let text = text_node(&mut plain, "hi");
    let last = html_element(&mut plain, "p");
    for child in [first, text, last] {
        plain.append_child(parent, child);
    }
    let mut fast = Vec::new();
    for_each_flat_child(&plain, parent, |child| fast.push(child));
    assert_eq!(fast, vec![first, text, last]);
    assert_eq!(flat_children(&plain, parent), fast);
    assert_eq!(light_children(&plain, parent).collect::<Vec<_>>(), fast);
    assert_eq!(flat_parent(&plain, first), Some(parent));
    assert_eq!(flat_parent(&plain, plain.root()), None);

    let mut shadowed = Document::new();
    let _ = shadow_host(&mut shadowed);
    let parent = html_element(&mut shadowed, "div");
    shadowed.append_child(shadowed.root(), parent);
    let first = html_element(&mut shadowed, "span");
    let text = text_node(&mut shadowed, "hi");
    let last = html_element(&mut shadowed, "p");
    for child in [first, text, last] {
        shadowed.append_child(parent, child);
    }
    let mut slow = Vec::new();
    for_each_flat_child(&shadowed, parent, |child| slow.push(child));
    assert_eq!(slow, vec![first, text, last]);
    assert_eq!(slow.len(), fast.len());
    assert_eq!(flat_children(&shadowed, parent), slow);
    assert_eq!(flat_parent(&shadowed, first), Some(parent));
}

#[test]
fn slot_assignment_matches_named_and_default_slots() {
    let mut doc = Document::new();
    let (host, shadow) = shadow_host(&mut doc);

    let named = html_element(&mut doc, "slot");
    set_attr(&mut doc, named, "name", "title");
    let named_fallback = text_node(&mut doc, "named fallback");
    doc.append_child(named, named_fallback);

    let default = html_element(&mut doc, "slot");
    let default_fallback = text_node(&mut doc, "default fallback");
    doc.append_child(default, default_fallback);

    let empty = html_element(&mut doc, "slot");
    set_attr(&mut doc, empty, "name", "empty");
    let empty_fallback = text_node(&mut doc, "empty fallback");
    doc.append_child(empty, empty_fallback);

    let duplicate = html_element(&mut doc, "slot");
    set_attr(&mut doc, duplicate, "name", "title");
    for slot in [named, default, empty, duplicate] {
        doc.append_child(shadow, slot);
    }

    let heading = html_element(&mut doc, "h1");
    set_attr(&mut doc, heading, "slot", "title");
    let paragraph = html_element(&mut doc, "p");
    let tail = text_node(&mut doc, "tail");
    let orphan = html_element(&mut doc, "span");
    set_attr(&mut doc, orphan, "slot", "missing");
    for child in [heading, paragraph, tail, orphan] {
        doc.append_child(host, child);
    }

    assign_slots(&mut doc, shadow);

    assert_eq!(doc.slot_assignments.get(&named), Some(&vec![heading]));
    assert_eq!(
        doc.slot_assignments.get(&default),
        Some(&vec![paragraph, tail])
    );
    assert!(!doc.slot_assignments.contains_key(&empty));
    assert!(!doc.slot_assignments.contains_key(&duplicate));
    assert_eq!(doc.assigned_slot.get(&heading), Some(&named));
    assert_eq!(doc.assigned_slot.get(&paragraph), Some(&default));
    assert_eq!(doc.assigned_slot.get(&tail), Some(&default));
    assert!(!doc.assigned_slot.contains_key(&orphan));
    assert_eq!(
        doc.shadow_root_data(shadow)
            .map(|data| data.slot_assignment_dirty),
        Some(false)
    );

    assert_eq!(flat_parent(&doc, heading), Some(named));
    assert_eq!(flat_parent(&doc, paragraph), Some(default));
    assert_eq!(flat_parent(&doc, tail), Some(default));
    assert_eq!(flat_parent(&doc, named_fallback), None);
    assert_eq!(flat_parent(&doc, default_fallback), None);
    assert_eq!(flat_parent(&doc, empty_fallback), Some(empty));
    assert_eq!(flat_children(&doc, named), vec![heading]);
    assert_eq!(flat_children(&doc, default), vec![paragraph, tail]);
    assert_eq!(flat_children(&doc, empty), vec![empty_fallback]);
}

#[test]
fn reassigning_slots_clears_prior_assignments() {
    let mut doc = Document::new();
    let (host, shadow) = shadow_host(&mut doc);

    let named = html_element(&mut doc, "slot");
    set_attr(&mut doc, named, "name", "title");
    let default = html_element(&mut doc, "slot");
    doc.append_child(shadow, named);
    doc.append_child(shadow, default);

    let child = html_element(&mut doc, "span");
    set_attr(&mut doc, child, "slot", "title");
    doc.append_child(host, child);
    assign_slots(&mut doc, shadow);
    assert_eq!(doc.assigned_slot.get(&child), Some(&named));

    set_attr(&mut doc, child, "slot", "other");
    assign_slots(&mut doc, shadow);
    assert!(!doc.assigned_slot.contains_key(&child));
    assert!(!doc.slot_assignments.contains_key(&named));

    set_attr(&mut doc, child, "slot", "title");
    assign_slots(&mut doc, shadow);
    doc.detach_node(child);
    assign_slots(&mut doc, shadow);
    assert!(!doc.assigned_slot.contains_key(&child));
    assert!(!doc.slot_assignments.contains_key(&named));
}

#[test]
fn only_a_changed_assignment_damages_boxes() {
    let mut doc = Document::new();
    let (host, shadow) = shadow_host(&mut doc);
    let named = html_element(&mut doc, "slot");
    set_attr(&mut doc, named, "name", "title");
    let default = html_element(&mut doc, "slot");
    doc.append_child(shadow, named);
    doc.append_child(shadow, default);
    let child = html_element(&mut doc, "span");
    doc.append_child(host, child);
    let mut damage_of = |node: NodeId, name: &str, value: &str| {
        doc.resolve_styles();
        doc.take_damage();
        set_attr(&mut doc, node, name, value);
        doc.resolve_styles();
        (doc.assigned_slot(child), doc.damage())
    };

    let (slot, damage) = damage_of(child, "slot", "title");
    assert_eq!(slot, Some(named));
    assert!(damage.contains(Damage::CONSTRUCT_BOX | Damage::LAYOUT));
    let (slot, damage) = damage_of(child, "title", "unrelated");
    assert_eq!(slot, Some(named));
    assert!(!damage.contains(Damage::CONSTRUCT_BOX));
    assert!(!damage.contains(Damage::LAYOUT));
    let (slot, damage) = damage_of(named, "name", "renamed");
    assert_eq!(slot, None);
    assert!(damage.contains(Damage::CONSTRUCT_BOX | Damage::LAYOUT));
}

#[test]
fn dirty_slotted_nodes_flag_the_shadow_elements_around_their_slots() {
    let mut doc = Document::new();
    let (host, shadow) = shadow_host(&mut doc);
    let inner_host = html_element(&mut doc, "div");
    doc.append_child(shadow, inner_host);
    let slot = html_element(&mut doc, "slot");
    doc.append_child(inner_host, slot);
    let inner_shadow = doc
        .attach_shadow(inner_host, ShadowRootMode::Open)
        .expect("inner shadow root attaches");
    let wrapper = html_element(&mut doc, "div");
    doc.append_child(inner_shadow, wrapper);
    let inner_slot = html_element(&mut doc, "slot");
    doc.append_child(wrapper, inner_slot);
    let unrelated = html_element(&mut doc, "div");
    doc.append_child(inner_shadow, unrelated);
    let child = html_element(&mut doc, "p");
    doc.append_child(host, child);
    doc.resolve_styles();
    doc.clear_all_layout_dirty();
    let flags_around = |doc: &Document| {
        let around = [host, inner_host, slot, wrapper, inner_slot];
        around.map(|id| doc.has_dirty_layout_descendants(id))
    };
    assert_eq!(flags_around(&doc), [false; 5]);

    doc.mark_layout_dirty(child);
    assert_eq!(flags_around(&doc), [true; 5]);
    assert!(!doc.has_dirty_layout_descendants(unrelated));
    doc.clear_all_layout_dirty();
    assert_eq!(flags_around(&doc), [false; 5]);
    assert!(!doc.is_layout_dirty(child));
}

#[test]
fn flat_tree_traversal_crosses_shadow_boundary() {
    let mut doc = Document::new();
    let (host, shadow) = shadow_host(&mut doc);

    let slot = html_element(&mut doc, "slot");
    let direct = html_element(&mut doc, "span");
    doc.append_child(shadow, slot);
    doc.append_child(shadow, direct);

    let slotted = html_element(&mut doc, "p");
    doc.append_child(host, slotted);
    assign_all_dirty_slots(&mut doc);

    assert_eq!(doc.assigned_slot.get(&slotted), Some(&slot));
    assert_eq!(flat_parent(&doc, slotted), Some(slot));
    assert_eq!(flat_parent(&doc, slot), Some(host));
    assert_eq!(flat_parent(&doc, direct), Some(host));
    assert_eq!(flat_parent(&doc, host), Some(doc.root()));
    assert_eq!(flat_children(&doc, host), vec![slot, direct]);
    assert_eq!(flat_children(&doc, slot), vec![slotted]);

    let mut collected = Vec::new();
    for_each_flat_child(&doc, host, |child| collected.push(child));
    assert_eq!(collected, vec![slot, direct]);
    assert_eq!(
        light_children(&doc, host).collect::<Vec<_>>(),
        vec![slotted]
    );
    assert_eq!(containing_shadow_root(&doc, slot), Some(shadow));
    assert_eq!(containing_shadow_root(&doc, direct), Some(shadow));
    assert_eq!(containing_shadow_root(&doc, host), None);
    assert_eq!(containing_shadow_root(&doc, slotted), None);
}

#[test]
fn serializes_elements_attributes_and_escaped_text() {
    let mut doc = Document::new();
    let div = html_element(&mut doc, "div");
    set_attr(&mut doc, div, "id", "main");
    set_attr(&mut doc, div, "title", "a & \"b\" < c > d");
    let text = text_node(&mut doc, "x & y < z > w");
    doc.append_child(div, text);

    let br = html_element(&mut doc, "br");
    doc.append_child(div, br);
    let img = html_element(&mut doc, "img");
    set_attr(&mut doc, img, "src", "x.png");
    doc.append_child(div, img);
    let comment = doc.create_comment("note");
    doc.append_child(div, comment);
    let nested = html_element(&mut doc, "span");
    let inner_text = text_node(&mut doc, "inner");
    doc.append_child(nested, inner_text);
    doc.append_child(div, nested);

    assert_eq!(
            serialize_outer_html(&doc, div),
            "<div id=\"main\" title=\"a &amp; &quot;b&quot; &lt; c &gt; d\">x &amp; y &lt; z &gt; w<br><img src=\"x.png\"><!--note--><span>inner</span></div>"
        );
    assert_eq!(
        serialize_inner_html(&doc, div),
        "x &amp; y &lt; z &gt; w<br><img src=\"x.png\"><!--note--><span>inner</span>"
    );
    assert_eq!(text_content(&doc, div), "x & y < z > winner");
    assert_eq!(serialize_outer_html(&doc, text), "x &amp; y &lt; z &gt; w");
}

#[test]
fn void_elements_omit_closing_tags() {
    let mut doc = Document::new();
    for name in VOID_ELEMENTS {
        let element = html_element(&mut doc, name);
        assert_eq!(serialize_outer_html(&doc, element), format!("<{name}>"));
        assert_eq!(serialize_inner_html(&doc, element), "");
    }
}

#[test]
fn appending_light_child_after_resolve_reassigns_slots() {
    let mut doc = Document::new();
    let (host, shadow) = shadow_host(&mut doc);
    let slot = html_element(&mut doc, "slot");
    doc.append_child(shadow, slot);
    doc.resolve_styles();
    let span = html_element(&mut doc, "span");
    doc.append_child(host, span);
    doc.resolve_styles();
    assert_eq!(flat_parent(&doc, span), Some(slot));

    let second = html_element(&mut doc, "span");
    doc.append_child(host, second);
    doc.resolve_styles();
    assert_eq!(flat_parent(&doc, second), Some(slot));
    assert_eq!(flat_children(&doc, slot), vec![span, second]);
}

#[test]
fn serialization_handles_template_contents_raw_text_and_nbsp() {
    let mut doc = Document::new();
    let template = html_element(&mut doc, "template");
    let contents = doc.create_node(NodeKind::Document);
    doc.element_mut(template)
        .expect("template element")
        .ensure_rare()
        .template_contents = Some(contents);
    let inner = html_element(&mut doc, "span");
    doc.append_child(contents, inner);
    let direct = html_element(&mut doc, "p");
    doc.append_child(template, direct);
    assert_eq!(
        serialize_outer_html(&doc, template),
        "<template><span></span></template>"
    );
    assert_eq!(serialize_inner_html(&doc, template), "<span></span>");

    let script = html_element(&mut doc, "script");
    let script_text = text_node(&mut doc, "if (a < b && c > d) {}");
    doc.append_child(script, script_text);
    assert_eq!(
        serialize_outer_html(&doc, script),
        "<script>if (a < b && c > d) {}</script>"
    );

    let div = html_element(&mut doc, "div");
    let nbsp_text = text_node(&mut doc, "a\u{00A0}b");
    doc.append_child(div, nbsp_text);
    set_attr(&mut doc, div, "title", "x\u{00A0}y");
    assert_eq!(
        serialize_outer_html(&doc, div),
        "<div title=\"x&nbsp;y\">a&nbsp;b</div>"
    );
}

#[test]
fn xml_serialization_emits_pi_doctype_prefix_and_self_closing_elements() {
    use crate::parse::parse_xml;
    use crate::Viewport;
    use url::Url;

    let url = Url::parse("https://example.test/").expect("url parses");
    let doc = parse_xml(
            "<!DOCTYPE root SYSTEM \"sys\"><?pi data?><root xmlns:foo=\"urn:test\"><foo:bar><br/></foo:bar></root>",
            url,
            Viewport::default(),
        );
    assert!(doc.is_xml());
    let doctype = doc.doctype_node().expect("doctype node");
    assert_eq!(
        doc.doctype_info(doctype).map(|d| d.name.as_str()),
        Some("root")
    );
    assert_eq!(
        doc.links(doc.root())
            .and_then(|l| l.first_child())
            .and_then(|id| doc.links(id))
            .map(|l| l.kind),
        Some(NodeKind::DocumentType)
    );
    assert_eq!(
        serialize_outer_html(&doc, doctype),
        "<!DOCTYPE root SYSTEM \"sys\">"
    );

    let mut stack = vec![doc.root()];
    let mut root_el = None;
    let mut foo_bar = None;
    let mut pi = None;
    while let Some(node) = stack.pop() {
        let Some(links) = doc.links(node) else {
            continue;
        };
        if links.kind == NodeKind::ProcessingInstruction {
            pi = Some(node);
        }
        if let Some(el) = doc.element(node) {
            if &**doc.tag_name(el) == "root" {
                root_el = Some(node);
            }
            if &**doc.tag_name(el) == "bar" {
                foo_bar = Some(node);
            }
        }
        let mut child = links.first_child();
        while let Some(id) = child {
            stack.push(id);
            child = doc.links(id).and_then(|l| l.next_sibling);
        }
    }
    assert!(root_el.is_some());
    let pi = pi.expect("pi node");
    let info = doc.pi_info(pi).expect("pi info");
    assert_eq!(info.target, "pi");
    assert_eq!(info.data, "data");
    assert_eq!(serialize_outer_html(&doc, pi), "<?pi data?>");

    let foo_bar = foo_bar.expect("foo:bar element");
    assert_eq!(
        doc.element(foo_bar).map(|el| el.ns()),
        Some(NamespaceId::Custom)
    );
    assert_eq!(
        doc.element_namespace(foo_bar),
        Some(markup5ever::Namespace::from("urn:test"))
    );
    let html = serialize_outer_html(&doc, foo_bar);
    assert!(html.starts_with("<foo:bar"), "{html}");
    assert!(html.contains("xmlns:foo=\"urn:test\""), "{html}");
    assert!(html.contains("<br/>"), "{html}");
    assert!(serialize_outer_html(&doc, doc.root()).contains("<?pi data?>"));
}

#[test]
fn xml_serialization_tracks_in_scope_known_and_custom_namespaces() {
    let mut doc = Document::new();
    doc.set_xml(true);
    let root = html_element(&mut doc, "div");
    let svg = doc.create_element(LocalName::from("svg"), NamespaceId::Svg, None);
    let anchor = doc.create_element(LocalName::from("a"), NamespaceId::Svg, None);
    doc.set_attr(
        anchor,
        LocalName::from("href"),
        NamespaceId::XLink,
        Some(markup5ever::Prefix::from("xlink")),
        "https://example.test/",
    );
    let nested_html = html_element(&mut doc, "span");
    let sibling = html_element(&mut doc, "p");
    let doc_root = doc.root();
    doc.append_child(doc_root, root);
    doc.append_child(doc_root, sibling);
    doc.append_child(root, svg);
    doc.append_child(svg, anchor);
    doc.append_child(svg, nested_html);
    let out = serialize_outer_html(&doc, root);
    assert!(
        out.starts_with("<div xmlns=\"http://www.w3.org/1999/xhtml\">"),
        "{out}"
    );
    assert!(
        out.contains("<svg xmlns=\"http://www.w3.org/2000/svg\">"),
        "{out}"
    );
    assert!(
        out.contains("xmlns:xlink=\"http://www.w3.org/1999/xlink\""),
        "{out}"
    );
    assert!(
        out.contains("xlink:href=\"https://example.test/\""),
        "{out}"
    );
    assert!(
        out.contains("<span xmlns=\"http://www.w3.org/1999/xhtml\"/>"),
        "{out}"
    );
    let sibling_out = serialize_outer_html(&doc, sibling);
    assert_eq!(sibling_out, "<p xmlns=\"http://www.w3.org/1999/xhtml\"/>");
}

#[test]
fn xml_serialization_self_closes_html_void_names() {
    let mut doc = Document::new();
    doc.set_xml(true);
    let br = html_element(&mut doc, "br");
    doc.append_child(doc.root(), br);
    assert_eq!(
        serialize_outer_html(&doc, br),
        "<br xmlns=\"http://www.w3.org/1999/xhtml\"/>"
    );
    let img = html_element(&mut doc, "img");
    let text = text_node(&mut doc, "x");
    doc.append_child(img, text);
    doc.append_child(doc.root(), img);
    assert_eq!(
        serialize_outer_html(&doc, img),
        "<img xmlns=\"http://www.w3.org/1999/xhtml\">x</img>"
    );
}

#[test]
fn shadow_root_serializes_children_without_host_content() {
    let mut doc = Document::new();
    let (host, shadow) = shadow_host(&mut doc);

    let shadow_child = html_element(&mut doc, "span");
    doc.append_child(shadow, shadow_child);
    let light_child = html_element(&mut doc, "p");
    doc.append_child(host, light_child);

    assert_eq!(serialize_outer_html(&doc, host), "<div><p></p></div>");
    assert_eq!(serialize_outer_html(&doc, shadow), "<span></span>");
    assert_eq!(serialize_inner_html(&doc, shadow), "<span></span>");
    assert_eq!(text_content(&doc, host), "");
}

fn append_element(doc: &mut Document, parent: NodeId, name: &str) -> NodeId {
    let node = html_element(doc, name);
    assert!(doc.append_child(parent, node));
    node
}

fn append_text(doc: &mut Document, parent: NodeId, text: &str) {
    let node = text_node(doc, text);
    assert!(doc.append_child(parent, node));
}

#[test]
fn text_content_reads_light_descendants_in_order_within_the_root() {
    let mut doc = Document::new();
    let root = doc.root();
    let outer = append_element(&mut doc, root, "section");
    let div = append_element(&mut doc, outer, "div");
    append_text(&mut doc, div, "a");
    let span = append_element(&mut doc, div, "span");
    append_text(&mut doc, span, "b");
    let em = append_element(&mut doc, span, "em");
    append_text(&mut doc, em, "c");
    let comment = doc.create_comment("skip");
    doc.append_child(div, comment);
    append_text(&mut doc, div, "d");
    let empty = append_element(&mut doc, div, "p");
    append_text(&mut doc, div, "e");
    append_text(&mut doc, outer, "outside");

    assert_eq!(text_content(&doc, div), "abcde");
    assert_eq!(text_content(&doc, span), "bc");
    assert_eq!(text_content(&doc, em), "c");
    assert_eq!(text_content(&doc, empty), "");
    assert_eq!(text_content(&doc, root), "abcdeoutside");
}

#[test]
fn text_content_of_leaves_empty_and_stale_nodes() {
    let mut doc = Document::new();
    let text = text_node(&mut doc, "leaf");
    let blank = text_node(&mut doc, "");
    let comment = doc.create_comment("note");
    let pi = doc.create_processing_instruction("pi", "data");
    assert_eq!(text_content(&doc, text), "leaf");
    assert_eq!(text_content(&doc, blank), "");
    assert_eq!(text_content(&doc, comment), "");
    assert_eq!(text_content(&doc, pi), "");

    let holder = html_element(&mut doc, "div");
    assert_eq!(text_content(&doc, holder), "");
    for child in [blank, comment, pi] {
        assert!(doc.append_child(holder, child));
    }
    let shell = append_element(&mut doc, holder, "span");
    assert_eq!(text_content(&doc, shell), "");
    assert_eq!(text_content(&doc, holder), "");
    doc.append_child(holder, text);
    assert_eq!(text_content(&doc, holder), "leaf");

    doc.remove_node(holder);
    assert_eq!(text_content(&doc, holder), "");
    assert_eq!(text_content(&doc, text), "");
}

#[test]
fn text_content_excludes_template_contents_and_shadow_trees() {
    let mut doc = Document::new();
    let root = doc.root();
    let template = append_element(&mut doc, root, "template");
    let contents = doc.create_node(NodeKind::Document);
    doc.element_mut(template)
        .expect("template element")
        .ensure_rare()
        .template_contents = Some(contents);
    let inner = append_element(&mut doc, contents, "span");
    append_text(&mut doc, inner, "inner");
    append_text(&mut doc, template, "direct");
    assert_eq!(text_content(&doc, template), "direct");
    assert_eq!(text_content(&doc, contents), "inner");

    let (host, shadow) = shadow_host(&mut doc);
    append_text(&mut doc, shadow, "shadow ");
    let slot = append_element(&mut doc, shadow, "slot");
    append_text(&mut doc, slot, "fallback");
    let tail = append_element(&mut doc, shadow, "b");
    append_text(&mut doc, tail, " tail");
    let light = append_element(&mut doc, host, "p");
    append_text(&mut doc, light, "light");
    assign_slots(&mut doc, shadow);
    assert_eq!(flat_children(&doc, slot), vec![light]);

    assert_eq!(text_content(&doc, host), "light");
    assert_eq!(text_content(&doc, shadow), "shadow fallback tail");
    assert_eq!(text_content(&doc, slot), "fallback");
    assert_eq!(text_content(&doc, root), "directlight");
}

#[test]
fn comments_and_pis_cannot_close_or_reopen_markup() {
    let mut doc = Document::new();
    let comment = doc.create_comment("--><img src=x><!--");
    let html = serialize_outer_html(&doc, comment);
    assert_eq!(html, "<!----&gt;<img src=x>&lt;!---->");
    let leading_gt = doc.create_comment(">");
    assert_eq!(serialize_outer_html(&doc, leading_gt), "<!--&gt;-->");
    let leading_arrow = doc.create_comment("->");
    assert_eq!(serialize_outer_html(&doc, leading_arrow), "<!---&gt;-->");
    let safe = doc.create_comment("note");
    assert_eq!(serialize_outer_html(&doc, safe), "<!--note-->");

    let pi = doc.create_processing_instruction("pi", "a?>b");
    assert_eq!(serialize_outer_html(&doc, pi), "<?pi a?&gt;b?>");
}

#[test]
fn xml_comments_never_contain_double_hyphens() {
    let mut doc = Document::new();
    doc.set_xml(true);
    let comment = doc.create_comment("a--b-");
    let out = serialize_outer_html(&doc, comment);
    assert_eq!(out, "<!--a-&#45;b&#45;-->");
    assert!(!out[4..out.len() - 3].contains("--"), "{out}");
    let safe = doc.create_comment("plain");
    assert_eq!(serialize_outer_html(&doc, safe), "<!--plain-->");
}

#[test]
fn crafted_names_cannot_break_out_of_tags_or_attributes() {
    let mut doc = Document::new();
    let el = doc.create_element(
        LocalName::from("div onclick=alert(1)"),
        NamespaceId::Html,
        None,
    );
    set_attr(&mut doc, el, "x\" onmouseover=\"evil", "v");
    doc.append_child(doc.root(), el);
    let html = serialize_outer_html(&doc, el);
    assert_eq!(
        html,
        "<div_onclick_alert(1) x__onmouseover__evil=\"v\"></div_onclick_alert(1)>"
    );
    assert!(!html.contains(" onclick="), "{html}");
    assert!(!html.contains(" onmouseover="), "{html}");

    let safe = html_element(&mut doc, "div");
    set_attr(&mut doc, safe, "id", "ok");
    assert_eq!(serialize_outer_html(&doc, safe), "<div id=\"ok\"></div>");
}
