use super::*;
use crate::style_extract::VerticalAlign;
use wave_dom::NaturalSize;
use wave_dom::Viewport;

fn parse_doc(html: &str) -> Document {
    let base_url = Document::new().base_url().clone();
    Document::parse_html(html, base_url, Viewport::default())
}

fn parse_resolved(html: &str) -> Document {
    let mut doc = parse_doc(html);
    doc.resolve_styles();
    doc
}

fn find_by_id(doc: &Document, id: &str) -> NodeId {
    doc.query_selector(doc.root(), &format!("#{id}"))
        .expect("valid selector")
        .expect("element found")
}

fn find_box(tree: &BoxTree, node: NodeId) -> Option<BoxId> {
    let root = tree.root()?;
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if tree.get(id).is_some_and(|b| b.node_id == Some(node)) {
            return Some(id);
        }
        stack.extend(tree.children(id));
    }
    None
}

fn box_for(tree: &BoxTree, doc: &Document, id: &str) -> BoxId {
    find_box(tree, find_by_id(doc, id)).expect("box for element")
}

fn meta_for(tree: &BoxTree, doc: &Document, id: &str) -> BoxMetadata {
    *tree.meta(box_for(tree, doc, id))
}

fn child_kinds(tree: &BoxTree, parent: BoxId) -> Vec<BoxKind> {
    tree.children(parent)
        .filter_map(|id| tree.get(id).map(|b| b.kind))
        .collect()
}

fn child_texts<'a>(tree: &'a BoxTree, doc: &'a Document, parent: BoxId) -> Vec<&'a str> {
    tree.children(parent)
        .filter_map(|id| tree.text(id, doc))
        .collect()
}

fn expect_child(tree: &BoxTree, parent: BoxId, kind: BoxKind) -> BoxId {
    tree.children(parent)
        .find(|&id| tree.get(id).is_some_and(|b| b.kind == kind))
        .expect("child")
}

fn marker_text(tree: &BoxTree, doc: &Document, id: &str) -> String {
    let item = box_for(tree, doc, id);
    tree.children(item)
        .find_map(|child| tree.synthetic_text_of(child, tree.get(child)?))
        .unwrap_or_default()
        .to_string()
}

fn marker_texts(tree: &BoxTree, doc: &Document, ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| marker_text(tree, doc, id)).collect()
}

fn subtree_text(tree: &BoxTree, doc: &Document, id: &str) -> String {
    let mut text = String::new();
    let mut stack = vec![box_for(tree, doc, id)];
    while let Some(current) = stack.pop() {
        if let Some(value) = tree.text(current, doc) {
            text.push_str(value);
        }
        stack.extend(tree.children(current));
    }
    text
}

fn pseudo_box(tree: &BoxTree, doc: &Document, id: &str) -> Option<BoxId> {
    let origin = find_by_id(doc, id);
    let mut stack = vec![tree.root()?];
    while let Some(current) = stack.pop() {
        let source = tree.pseudo_box(current);
        if source.is_some_and(|source| source.origin == origin) {
            return Some(current);
        }
        stack.extend(tree.children(current));
    }
    None
}

fn pseudo_text(tree: &BoxTree, doc: &Document, id: &str) -> Option<String> {
    let texts = child_texts(tree, doc, pseudo_box(tree, doc, id)?);
    Some(texts.concat())
}

#[test]
fn built_tree_drops_computed_style_addresses() {
    let mut doc = parse_resolved("<div id=\"a\" style=\"width:10px\">x</div>");
    let mut tree = build_box_tree(&doc);
    let node = find_by_id(&doc, "a");
    let key = doc
        .with_computed_style(node, |cv| cv as *const _ as usize)
        .expect("computed style");
    assert_eq!(tree.style_id_for_computed(key), None);
    doc.mark_node_dirty(node, true, true);
    assert!(sync_dirty_styles(&mut tree, &doc).is_some());
    let key = doc
        .with_computed_style(node, |cv| cv as *const _ as usize)
        .expect("computed style");
    assert_eq!(tree.style_id_for_computed(key), None);
}

fn sync_after_attr_change(html: &str, id: &str, name: &str, value: &str) -> Option<Vec<BoxId>> {
    let mut doc = parse_resolved(html);
    let mut tree = build_box_tree(&doc);
    doc.clear_all_layout_dirty();
    let node = find_by_id(&doc, id);
    assert!(doc.set_attr(
        node,
        LocalName::from(name),
        wave_dom::element::NamespaceId::None,
        None,
        value
    ));
    doc.resolve_styles();
    doc.mark_node_dirty(node, true, true);
    sync_dirty_styles(&mut tree, &doc)
}

#[test]
fn sync_dirty_outline_change_keeps_anonymous_block() {
    let html = "<div id=\"host\"><p>block</p>text</div>";
    assert!(sync_after_attr_change(html, "host", "style", "outline:2px solid").is_some());
}

#[test]
fn sync_dirty_inherited_box_style_change_refuses_anonymous_block() {
    let html = "<div id=\"host\"><p>block</p>text</div>";
    assert!(sync_after_attr_change(html, "host", "style", "font-size:30px").is_none());
}

#[test]
fn sync_dirty_pseudo_style_change_refuses_pseudo_box() {
    let html = "<style>#host::before{content:\"B\"} \
                #host[data-x]::before{font-size:30px}</style><div id=\"host\">x</div>";
    assert!(sync_after_attr_change(html, "host", "data-x", "").is_none());
}

/// An outline is not in the box style, so a split inline keeps its pieces and blocks. Padding
/// adds edges to them, which rebuilds the boxes.
#[test]
fn sync_dirty_split_inline_outline_keeps_boxes_and_padding_rebuilds() {
    let html = "<!doctype html><style>body{margin:0}</style><div id=\"host\">\
        <span id=\"in\">before<div id=\"block\" style=\"height:20px\">block</div>after</span>\
        </div>";
    let (mut doc, mut text, mut engine) = crate::tests::incremental_layout(html);
    let inline = find_by_id(&doc, "in");
    let set_style = |doc: &mut Document, value: &str| {
        assert!(doc.set_attr(
            inline,
            LocalName::from("style"),
            wave_dom::element::NamespaceId::None,
            None,
            value
        ));
        doc.resolve_styles();
    };
    let builds = TREE_BUILDS.with(std::cell::Cell::get);
    set_style(&mut doc, "outline:2px solid");
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    assert_eq!(
        TREE_BUILDS.with(std::cell::Cell::get),
        builds,
        "outline keeps the boxes"
    );
    let mut fresh_text = wave_text::TextContext::new();
    let mut fresh = crate::LayoutEngine::new();
    let _ = fresh.layout_document(&doc, &mut fresh_text);
    for id in ["host", "in", "block"] {
        let node = find_by_id(&doc, id);
        assert_eq!(
            engine.bounding_client_rect(node),
            fresh.bounding_client_rect(node),
            "rects of {id}"
        );
    }
    let builds = TREE_BUILDS.with(std::cell::Cell::get);
    set_style(&mut doc, "outline:2px solid;padding:0 4px");
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let padded = TREE_BUILDS.with(std::cell::Cell::get);
    assert!(padded > builds, "padding builds the boxes again");
    set_style(&mut doc, "outline:2px solid;padding:0 4px;border:1px solid");
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    assert!(
        TREE_BUILDS.with(std::cell::Cell::get) > padded,
        "a border builds the boxes again"
    );
}

fn mixed_block_and_inline_children_get_anonymous_block_wrappers() {
    let doc = parse_resolved(
        "<div id=\"host\" style=\"display:block\">\
             <p style=\"display:block\">block</p><span>inline</span>tail</div>",
    );
    let tree = build_box_tree(&doc);
    let host = box_for(&tree, &doc, "host");
    assert_eq!(tree.get(host).map(|b| b.kind), Some(BoxKind::Block));
    let kinds = child_kinds(&tree, host);
    assert_eq!(kinds, [BoxKind::Block, BoxKind::AnonymousBlock]);
    let wrapper = tree.children(host).nth(1).expect("wrapper");
    let kinds = child_kinds(&tree, wrapper);
    assert_eq!(kinds, [BoxKind::Inline, BoxKind::Text]);
    assert_eq!(child_texts(&tree, &doc, wrapper), ["tail"]);
}

#[test]
fn adjacent_text_nodes_are_one_grid_item() {
    let doc = parse_resolved("<div id=\"host\" style=\"display:grid\">two <!--gap-->words</div>");
    let tree = build_box_tree(&doc);
    let host = box_for(&tree, &doc, "host");
    assert_eq!(child_kinds(&tree, host), [BoxKind::Block]);
    let wrapper = tree.children(host).next().expect("wrapper");
    assert_eq!(child_kinds(&tree, wrapper), [BoxKind::Text, BoxKind::Text]);
}

#[test]
fn display_none_omits_subtree_and_contents_hoists_children() {
    let doc = parse_resolved(
        "<div id=\"host\" style=\"display:block\">\
             <span id=\"hidden\" style=\"display:none\"><b>gone</b></span>\
             <section id=\"contents\" style=\"display:contents\">\
             <em id=\"hoisted\" style=\"display:block\">hoisted</em></section>\
             <span id=\"kept\">kept</span></div>",
    );
    let tree = build_box_tree(&doc);
    assert!(find_box(&tree, find_by_id(&doc, "hidden")).is_none());
    assert!(find_box(&tree, find_by_id(&doc, "contents")).is_none());
    let host = box_for(&tree, &doc, "host");
    let hoisted = box_for(&tree, &doc, "hoisted");
    assert_eq!(tree.get(hoisted).and_then(|b| b.parent), Some(host));
    let kinds = child_kinds(&tree, host);
    assert_eq!(kinds, [BoxKind::Block, BoxKind::AnonymousBlock]);
    let wrapper = tree.children(host).nth(1).expect("wrapper");
    assert_eq!(child_kinds(&tree, wrapper), [BoxKind::Inline]);
}

fn all_closed_details(doc: &Document) -> FxHashSet<NodeId> {
    let mut opened = FxHashSet::default();
    let mut stack = vec![doc.root()];
    while let Some(node) = stack.pop() {
        if is_closed_details(doc, node) {
            opened.insert(node);
        }
        for_each_flat_child(doc, node, |child| stack.push(child));
    }
    opened
}

fn build_opened_details(doc: &Document) -> BoxTree {
    let opened = all_closed_details(doc);
    build_box_tree_with_skips(
        doc,
        None,
        &Default::default(),
        &Default::default(),
        &Default::default(),
        &opened,
    )
}

fn laid_out_with_details(html: &str, opened: bool) -> (Document, crate::LayoutEngine) {
    let doc = parse_resolved(html);
    let mut text = wave_text::TextContext::new();
    let mut engine = crate::LayoutEngine::new();
    if opened {
        engine.details_opened = all_closed_details(&doc);
    }
    engine.layout_document(&doc, &mut text);
    (doc, engine)
}

#[test]
fn closed_details_keeps_content_boxes_in_a_hidden_wrapper() {
    let doc = parse_resolved(
        "<details id=\"closed\">bare<div style=\"display:contents\">\
             <summary id=\"nested\">nested</summary>wrapped</div>\
             <summary id=\"first\">first</summary><summary id=\"second\">second</summary>\
             <span id=\"forced\" style=\"display:block\">forced</span></details>\
             <details id=\"text\">only text</details>\
             <details id=\"open\" open><div style=\"display:contents\">\
             <span id=\"shown\">shown</span></div></details>",
    );
    let tree = build_opened_details(&doc);
    let subtree_text = |id: &str| {
        let mut text = String::new();
        let mut stack = vec![box_for(&tree, &doc, id)];
        while let Some(current) = stack.pop() {
            text.extend(tree.text(current, &doc));
            stack.extend(tree.children(current));
            // The box of an element with only text has no boxes for it.
            let own = tree.get(current).filter(|b| b.is_inline_dom_direct());
            let texts = own.and_then(|b| b.node_id).into_iter();
            text.extend(
                texts
                    .flat_map(|node| doc.children(node))
                    .filter_map(|id| doc.text(id)),
            );
        }
        text
    };
    let closed = subtree_text("closed");
    for content in ["first", "bare", "nested", "wrapped", "second"] {
        assert!(closed.contains(content), "{content} in closed={closed:?}");
    }
    let closed_box = box_for(&tree, &doc, "closed");
    let first_box = box_for(&tree, &doc, "first");
    assert_eq!(tree.get(first_box).and_then(|b| b.parent), Some(closed_box));
    let wrapper = tree
        .children(closed_box)
        .find(|&id| tree.get(id).is_some_and(|b| b.node_id.is_none()))
        .expect("hidden content wrapper");
    assert!(tree
        .style(wrapper)
        .is_some_and(|style| style.has_size_containment() && style.skips_contents()));
    for content in ["nested", "second", "forced"] {
        assert!(
            find_box(&tree, find_by_id(&doc, content)).is_some(),
            "{content}"
        );
    }
    assert!(subtree_text("text").contains("only text"));
    assert!(find_box(&tree, find_by_id(&doc, "shown")).is_some());
    assert!(subtree_text("open").contains("shown"));
}

#[test]
fn table_fixup_wraps_orphans_raw_text_and_skips_whitespace() {
    let mut doc = parse_doc(
            "<div id=\"host\" style=\"display:block\"></div>\
             <table><tr><td id=\"cell\" style=\"display:table-cell\" \
             colspan=\"2000\" rowspan=\"0\">x</td></tr>\
             <tr><td id=\"rs2\" rowspan=\"2000\">y</td><td id=\"rs7\" rowspan=\"70000\">z</td></tr></table>\
             <div style=\"display:block\">\
             <table id=\"table\" style=\"display:table\">\
             <tbody style=\"display:table-row-group\">\
             <tr id=\"row\" style=\"display:table-row\">\
             <td style=\"display:table-cell\">x</td></tr>\
             </tbody></table></div>",
        );
    let host = find_by_id(&doc, "host");
    let cell = find_by_id(&doc, "cell");
    doc.append_child(host, cell);
    let table_node = find_by_id(&doc, "table");
    let row_node = find_by_id(&doc, "row");
    let raw = doc.create_text("raw");
    let spaces = doc.create_text("   ");
    doc.append_child(table_node, raw);
    doc.append_child(row_node, spaces);
    doc.resolve_styles();

    let tree = build_box_tree(&doc);
    let host = box_for(&tree, &doc, "host");
    let wrapper = expect_child(&tree, host, BoxKind::AnonymousTableWrapper);
    let table = expect_child(&tree, wrapper, BoxKind::Table);
    let row = expect_child(&tree, table, BoxKind::TableRow);
    let cell_box = expect_child(&tree, row, BoxKind::TableCell);
    let meta = *tree.meta(cell_box);
    // A row span of zero goes on to the end of the section.
    assert_eq!((meta.col_span, meta.row_span), (1000, u16::MAX));
    let rs2 = *tree.meta(box_for(&tree, &doc, "rs2"));
    assert_eq!((rs2.col_span, rs2.row_span), (1, 2000));
    let rs7 = *tree.meta(box_for(&tree, &doc, "rs7"));
    assert_eq!((rs7.col_span, rs7.row_span), (1, 65534));
    let table_box = box_for(&tree, &doc, "table");
    let kinds = child_kinds(&tree, table_box);
    assert_eq!(kinds, [BoxKind::TableRowGroup, BoxKind::TableRow]);
    let raw_row = expect_child(&tree, table_box, BoxKind::TableRow);
    let raw_cell = expect_child(&tree, raw_row, BoxKind::TableCell);
    assert_eq!(child_kinds(&tree, raw_cell), [BoxKind::Text]);
    assert_eq!(child_texts(&tree, &doc, raw_cell), ["raw"]);
    let group = expect_child(&tree, table_box, BoxKind::TableRowGroup);
    let row = expect_child(&tree, group, BoxKind::TableRow);
    assert_eq!(child_kinds(&tree, row), [BoxKind::TableCell]);
}

#[test]
fn replaced_elements_populate_metadata() {
    let doc = parse_resolved(
        "<div id=\"host\" style=\"display:block\">\
             <img id=\"pic\" width=\"40\" height=\"20\">\
             <input id=\"txt\"><input id=\"box\" type=\"checkbox\">\
             <input id=\"range\" type=\"range\">\
             <svg id=\"icon\" viewBox=\"0 0 100 50\"></svg></div>",
    );
    let tree = build_box_tree(&doc);
    let pic = meta_for(&tree, &doc, "pic");
    assert_eq!(
        (pic.natural_width, pic.natural_height, pic.aspect_ratio),
        (Some(0.0), Some(0.0), None)
    );
    assert!(!pic.is_form_control);
    assert!(pic.has_natural_size);
    let dims = |id| {
        let meta = meta_for(&tree, &doc, id);
        (meta.natural_width, meta.natural_height)
    };
    let txt = meta_for(&tree, &doc, "txt");
    assert!(txt.is_form_control);
    assert_eq!(dims("txt"), (Some(163.0), Some(14.0)));
    assert_eq!(dims("box"), (Some(13.0), Some(13.0)));
    assert_eq!(dims("range"), (Some(129.0), Some(16.0)));
    assert_eq!(meta_for(&tree, &doc, "icon").aspect_ratio, Some(2.0));
}

#[test]
fn decoded_image_natural_size_sets_flag() {
    let mut doc = parse_doc("<div id=\"host\"><img id=\"pic\" width=\"20\" height=\"50\"></div>");
    let pic = find_by_id(&doc, "pic");
    doc.element_mut(pic)
        .expect("img element")
        .ensure_rare()
        .replaced = Some(Box::new(ReplacedData::Image(
        wave_dom::element::ImageResourceState {
            src: "".into(),
            natural_width: 20.0,
            natural_height: 50.0,
            loaded: true,
            dims_only: false,
            request_id: 0,
            failed: false,
        },
    )));
    doc.resolve_styles();
    let tree = build_box_tree(&doc);
    let meta = meta_for(&tree, &doc, "pic");
    assert!(meta.has_natural_size);
    assert_eq!(meta.aspect_ratio, Some(0.4));
}

#[test]
fn anonymous_wrapper_resets_non_inherited_properties() {
    let doc = parse_resolved(
            "<div id=\"host\" style=\"display:block;padding:7px;margin:9px;width:150px;opacity:0.5;font-size:21px;line-height:1.5\">\
             <p style=\"display:block\">block</p><span>inline</span></div>",
        );
    let tree = build_box_tree(&doc);
    let host = box_for(&tree, &doc, "host");
    let wrapper = expect_child(&tree, host, BoxKind::AnonymousBlock);
    let style = tree.style(wrapper).expect("wrapper style");
    assert_eq!(style.display, DisplayMode::Block);
    assert_eq!(style.width, crate::style_extract::LengthPctAuto::Auto);
    assert_eq!(
        style.margin,
        [crate::style_extract::LengthPctAuto::Px(0.0); 4]
    );
    assert_eq!(
        style.padding(),
        [crate::style_extract::LengthPct::Px(0.0); 4]
    );
    assert_eq!(style.opacity(), 1.0);
    assert_eq!(style.font_size, 21.0);
    assert_eq!(style.line_height, Some(31.5));
}

#[test]
fn button_is_a_container_not_a_replaced_leaf() {
    let doc = parse_resolved(
            "<div id=\"host\" style=\"display:block\"><button id=\"btn\"><span style=\"display:block\">Click</span></button></div>",
        );
    let tree = build_box_tree(&doc);
    let button = box_for(&tree, &doc, "btn");
    let node = tree.get(button).expect("button box");
    assert_ne!(node.kind, BoxKind::Replaced);
    assert!(tree.children(button).next().is_some());
}

#[test]
fn a_block_child_splits_its_inline_parent() {
    let doc = parse_resolved(
        "<div id=\"host\" style=\"display:block\"><a id=\"link\">\
             <div id=\"inner\" style=\"display:block\">block</div></a>tail</div>",
    );
    let tree = build_box_tree(&doc);
    let host = box_for(&tree, &doc, "host");
    let inner = box_for(&tree, &doc, "inner");
    let split = tree.get(inner).and_then(|b| b.parent).expect("split block");
    assert_eq!(tree.split_block_node(split), Some(find_by_id(&doc, "link")));
    assert_eq!(tree.get(split).and_then(|b| b.parent), Some(host));
    // The empty piece before the block has no box; the one after it shares a line.
    assert_eq!(
        child_kinds(&tree, host),
        [BoxKind::AnonymousBlock, BoxKind::AnonymousBlock]
    );
    let line = tree.get(split).and_then(|b| b.next_sibling).expect("line");
    assert_eq!(child_kinds(&tree, line), [BoxKind::Inline, BoxKind::Text]);
}

#[test]
fn hidden_input_is_skipped() {
    let doc = parse_resolved(
        "<div id=\"host\" style=\"display:block\"><input id=\"hidden\" type=\"hidden\"></div>",
    );
    let tree = build_box_tree(&doc);
    assert!(find_box(&tree, find_by_id(&doc, "hidden")).is_none());
}

#[test]
fn list_items_get_markers() {
    let doc = parse_resolved("<ul><li id=\"first\">one</li><li id=\"second\">two</li></ul>");
    let tree = build_box_tree(&doc);
    let first = box_for(&tree, &doc, "first");
    assert!(child_texts(&tree, &doc, first)
        .iter()
        .any(|text| text.contains('\u{2022}')));
    let ordered = parse_resolved("<ol><li id=\"one\">one</li><li id=\"two\">two</li></ol>");
    let ordered_tree = build_box_tree(&ordered);
    let second = box_for(&ordered_tree, &ordered, "two");
    assert!(child_texts(&ordered_tree, &ordered, second)
        .iter()
        .any(|text| text.contains("2.")));
}

#[test]
fn contents_pseudo_elements_are_emitted() {
    let doc = parse_resolved(
        "<style>#host::before{content:\"B\"} #host::after{content:\"A\"}</style>\
             <div id=\"wrap\" style=\"display:block\"><div id=\"host\" style=\"display:contents\">\
             <span>mid</span></div></div>",
    );
    let tree = build_box_tree(&doc);
    let wrap = box_for(&tree, &doc, "wrap");
    fn collect<'a>(tree: &'a BoxTree, doc: &'a Document, id: BoxId, out: &mut Vec<&'a str>) {
        if let Some(text) = tree.text(id, doc) {
            out.push(text);
        }
        for child in tree.children(id) {
            collect(tree, doc, child, out);
        }
    }
    let mut texts = Vec::new();
    collect(&tree, &doc, wrap, &mut texts);
    assert_eq!(texts.first().copied(), Some("B"), "texts={texts:?}");
    assert_eq!(texts.last().copied(), Some("A"), "texts={texts:?}");
}

#[test]
fn display_contents_pseudo_content_joins_the_parent_flow() {
    let doc = parse_resolved(
        "<style>#host::before{display:contents;content:\"P\";border:100px solid red}\
             #host::after{display:contents;content:\"S\"}</style>\
             <div id=\"host\" style=\"display:block\">A<span>S</span></div>",
    );
    let tree = build_box_tree(&doc);
    let host = box_for(&tree, &doc, "host");
    assert_eq!(
        child_kinds(&tree, host),
        [BoxKind::Text, BoxKind::Text, BoxKind::Inline, BoxKind::Text]
    );
    assert_eq!(child_texts(&tree, &doc, host), ["P", "A", "S"]);
    let generated = tree.children(host).next().expect("generated text");
    let style = tree.style(generated).expect("generated text style");
    assert_eq!(
        style.border, [0.0; 4],
        "the pseudo's own box properties do not apply"
    );
    assert_eq!(tree.pseudo_origin(generated), None);
    let source = tree.generating_pseudo(generated).expect("text source");
    assert_eq!(
        (source.origin, source.pseudo),
        (find_by_id(&doc, "host"), PseudoElement::Before)
    );
}

#[test]
fn pseudo_boxes_record_their_originating_element() {
    let doc = parse_resolved(
        "<style>#link::after{content:\"\";position:absolute;inset:0}</style>\
             <div id=\"wrap\" style=\"position:relative\">\
             <a id=\"link\" href=\"#\" style=\"display:contents\"></a></div>",
    );
    let tree = build_box_tree(&doc);
    let wrap = box_for(&tree, &doc, "wrap");
    let pseudo = tree.children(wrap).next().expect("pseudo box");
    assert_eq!(tree.get(pseudo).and_then(|b| b.node_id), None);
    assert_eq!(tree.pseudo_origin(pseudo), Some(find_by_id(&doc, "link")));
    assert_eq!(tree.pseudo_origin(wrap), None);
}

#[test]
fn generated_text_boxes_name_the_pseudo_that_styles_them() {
    let doc = parse_resolved(
        "<style>#x::before{content:\"B\"} #x::after{content:\"A\"}</style>\
             <ul><li id=\"x\">item</li></ul>",
    );
    let tree = build_box_tree(&doc);
    let x = box_for(&tree, &doc, "x");
    let mut sources = Vec::new();
    for child in tree.children(x) {
        let text = tree.children(child).next().unwrap_or(child);
        sources.push(tree.generating_pseudo(text).map(|source| source.pseudo));
        if tree.get(child).is_some_and(|b| b.kind == BoxKind::Text) {
            assert_eq!(tree.pseudo_origin(child), None, "hits skip bare text");
        }
    }
    for pseudo in [
        PseudoElement::Before,
        PseudoElement::Marker,
        PseudoElement::After,
    ] {
        assert!(sources.contains(&Some(pseudo)), "{pseudo:?}: {sources:?}");
    }
    assert!(sources.contains(&None), "DOM text: {sources:?}");
}

#[test]
fn text_style_resets_vertical_align() {
    let doc = parse_resolved(
        "<div id=\"host\" style=\"display:block;vertical-align:middle\">a<br>hi</div>",
    );
    let tree = build_box_tree(&doc);
    let host = box_for(&tree, &doc, "host");
    let text_box = tree
        .children(host)
        .find(|&id| {
            tree.get(id)
                .is_some_and(|b| b.kind == BoxKind::Text && tree.text(id, &doc) == Some("hi"))
        })
        .expect("text box");
    let style = tree.style(text_box).expect("text style");
    assert_eq!(style.vertical_align, VerticalAlign::Baseline);
}

#[test]
fn sync_dirty_text_style_uses_dom_parent_and_reuses_override() {
    let mut doc = parse_resolved(
        "<div id=\"host\" style=\"display:block;font-size:20px\">\
             <p style=\"display:block\">block</p><span id=\"inline\">tail</span></div>",
    );
    let mut tree = build_box_tree(&doc);
    doc.clear_all_layout_dirty();
    let host = find_by_id(&doc, "host");
    let span = find_by_id(&doc, "inline");
    let text_node = doc
        .links(span)
        .and_then(|links| links.first_child())
        .expect("text node");
    assert!(doc.set_attr(
        host,
        LocalName::from("style"),
        wave_dom::element::NamespaceId::None,
        None,
        "display:block;font-size:30px"
    ));
    doc.resolve_styles();
    doc.mark_node_dirty(text_node, true, true);
    let before = tree.style_count();
    let refresh = |tree: &mut BoxTree| {
        if sync_dirty_styles(tree, &doc).is_none() {
            *tree = build_box_tree(&doc);
        }
    };
    refresh(&mut tree);
    let mut stack = vec![tree.root().expect("root")];
    let mut text_box = None;
    while let Some(id) = stack.pop() {
        if tree
            .get(id)
            .is_some_and(|node| node.kind == BoxKind::Text && tree.text(id, &doc) == Some("tail"))
        {
            text_box = Some(id);
            break;
        }
        stack.extend(tree.children(id));
    }
    let text_box = text_box.expect("tail text box");
    assert_eq!(
        tree.style(text_box).expect("style").font_size,
        30.0,
        "text style should come from DOM parent"
    );
    let after_first = tree.style_count();
    refresh(&mut tree);
    assert_eq!(tree.style_count(), after_first, "no duplicate styles");
    assert!(after_first <= before + 3);
}

#[test]
fn ordered_list_honors_start_reversed_value_and_styles() {
    let doc = parse_resolved(
            "<ol start=\"4\" style=\"list-style-type:upper-roman\">\
             <li id=\"a\">a</li><li id=\"b\" value=\"9\">b</li><li id=\"c\">c</li></ol>\
             <ol reversed><li id=\"r1\">r1</li><li id=\"r2\">r2</li></ol>\
             <ol style=\"list-style-type:lower-alpha\"><li id=\"l1\">l1</li><li id=\"l2\">l2</li></ol>",
        );
    let tree = build_box_tree(&doc);
    let marker = |id: &str| {
        let li = box_for(&tree, &doc, id);
        child_texts(&tree, &doc, li)
            .into_iter()
            .find(|text| text.ends_with(". "))
            .map(str::to_string)
            .expect("marker text")
    };
    assert_eq!(marker("a"), "IV. ");
    assert_eq!(marker("b"), "IX. ");
    assert_eq!(marker("c"), "X. ");
    assert_eq!(marker("r1"), "2. ");
    assert_eq!(marker("r2"), "1. ");
    assert_eq!(marker("l1"), "a. ");
    assert_eq!(marker("l2"), "b. ");
}

#[test]
fn markers_and_counters_follow_author_counter_styles() {
    let mut doc = parse_resolved(
        "<style>@counter-style paren { system: extends decimal; suffix: ') '; }\
             #b::before { content: counter(list-item, paren) counters(list-item, '.', paren); }\
             </style>\
             <style id=\"last\">@counter-style paren { system: cyclic; symbols: x y; }</style>\
             <style media=\"print\">@counter-style paren { system: extends square; }\
             @counter-style printed { system: extends square; }</style>\
             <ol style=\"list-style-type:paren\"><li id=\"a\">a</li><li id=\"b\">b</li>\
             <li id=\"image\" style=\"list-style-image:linear-gradient(red,red)\">d</li></ol>\
             <ul style=\"list-style-type:printed\"><li id=\"c\">c</li></ul>",
    );
    let tree = build_box_tree(&doc);
    assert_eq!(marker_texts(&tree, &doc, &["a", "b"]), ["x. ", "y. "]);
    assert_eq!(pseudo_text(&tree, &doc, "b").as_deref(), Some("yy"));
    assert_eq!(marker_text(&tree, &doc, "c"), "1. ");
    assert_eq!(
        marker_text(&tree, &doc, "image"),
        "",
        "the image replaces the text"
    );
    let mut children = tree.children(box_for(&tree, &doc, "image"));
    assert!(children.any(|id| tree.get(id).is_some_and(BoxNode::is_marker_image)));

    let last = find_by_id(&doc, "last");
    let epoch = doc.style_epoch();
    assert!(doc.set_stylesheet_disabled(last, true));
    doc.resolve_styles();
    assert_ne!(
        doc.style_epoch(),
        epoch,
        "layout rebuilds boxes on a new epoch"
    );
    let tree = build_box_tree(&doc);
    assert_eq!(marker_texts(&tree, &doc, &["a", "b"]), ["1) ", "2) "]);
    assert_eq!(pseudo_text(&tree, &doc, "b").as_deref(), Some("22"));
}

#[test]
fn marker_pseudo_content_and_outside_position_are_honored() {
    let doc = parse_resolved(
        "<style>#x::marker{content:\"M \";font-size:20px;font-weight:700}</style>\
             <ul style=\"list-style-position:outside\"><li id=\"x\">item</li></ul>\
             <ul style=\"list-style-position:inside\"><li id=\"y\">item</li></ul>",
    );
    let tree = build_box_tree(&doc);
    let x = box_for(&tree, &doc, "x");
    let marker_x = tree
        .children(x)
        .find(|&id| tree.get(id).is_some_and(|b| b.kind == BoxKind::Text))
        .expect("marker text box");
    assert_eq!(tree.text(marker_x, &doc), Some("M "));
    let marker_x_style = tree.style(marker_x).expect("marker style");
    assert_eq!(marker_x_style.position, PositionKind::Absolute);
    assert_eq!(marker_x_style.font_size, 20.0);
    assert_eq!(marker_x_style.font_weight, 700.0);
    let y = box_for(&tree, &doc, "y");
    let marker_y = tree
        .children(y)
        .find(|&id| tree.get(id).is_some_and(|b| b.kind == BoxKind::Text))
        .expect("inside marker");
    assert_eq!(
        tree.style(marker_y).expect("inside style").position,
        PositionKind::Static
    );
}

#[test]
fn pseudo_content_evaluates_counters_and_attr() {
    let doc = parse_resolved(
        "<style>#c::before{content:\"[\" counter(item, upper-roman) \"] \"} \
             #a::before{content:attr(data-tag)}</style>\
             <div id=\"c\" style=\"counter-reset:item 4\">body</div>\
             <div id=\"a\" data-tag=\"hello\">body</div>",
    );
    let tree = build_box_tree(&doc);
    let collect_text = |id: &str| {
        let host = box_for(&tree, &doc, id);
        let mut text = String::new();
        let mut stack = vec![host];
        while let Some(current) = stack.pop() {
            if let Some(value) = tree.text(current, &doc) {
                text.push_str(value);
            }
            stack.extend(tree.children(current));
        }
        text
    };
    assert!(collect_text("c").contains("[IV] "), "{}", collect_text("c"));
    assert!(collect_text("a").contains("hello"), "{}", collect_text("a"));
}

#[test]
fn attr_content_keeps_the_cascaded_pseudo_style() {
    let mut doc = parse_doc(
        "<style>.badge::after{content:attr(data-count);position:absolute;font-size:20px}\
             </style><link id=\"link\"><p><a id=\"three\" class=\"badge\" data-count=\"3\">x</a>\
             <a id=\"four\" class=\"badge\" data-count=\"4\">x</a>\
             <a id=\"tip\" data-tip=\"Hi\">x</a></p>",
    );
    let link = find_by_id(&doc, "link");
    let linked = "[data-tip]::after{content:attr(data-tip);position:absolute;font-size:20px}";
    doc.add_linked_stylesheet(link, linked, None);
    doc.resolve_styles();
    let tree = build_box_tree(&doc);
    for (id, text) in [("three", "3"), ("four", "4"), ("tip", "Hi")] {
        assert_eq!(pseudo_text(&tree, &doc, id).as_deref(), Some(text), "{id}");
        let after = pseudo_box(&tree, &doc, id).expect("pseudo box");
        let style = tree.style(after).expect("pseudo style");
        assert_eq!(style.position, PositionKind::Absolute, "{id}");
        assert_eq!(style.font_size, 20.0, "{id}");
    }
}

#[test]
fn attr_content_loses_to_the_cascade_winner() {
    let doc = parse_resolved(
        "<style>#none::before{content:attr(data-t)} p#none::before{content:none}\
             @media print{p{color:red} #print::before{content:attr(data-t)}}\
             @supports (display:nope){p{color:red} #supports::before{content:attr(data-t)}}\
             @media print{li{color:red} #item::marker{content:attr(data-t)}}\
             #later::before{content:attr(data-t)} #later::before{content:\"won\"}\
             #important::before{content:attr(data-t)!important}\
             p#important::before{content:\"lost\"}</style>\
             <p id=\"none\" data-t=\"T\">x</p><p id=\"print\" data-t=\"T\">x</p>\
             <p id=\"supports\" data-t=\"T\">x</p><p id=\"later\" data-t=\"T\">x</p>\
             <p id=\"important\" data-t=\"T\">x</p><ul><li id=\"item\" data-t=\"T\">x</li></ul>",
    );
    let tree = build_box_tree(&doc);
    let text = |id: &str| pseudo_text(&tree, &doc, id);
    assert_eq!(text("none"), None);
    assert_eq!(text("print"), None);
    assert_eq!(text("supports"), None);
    assert_eq!(text("later").as_deref(), Some("won"));
    assert_eq!(text("important").as_deref(), Some("T"));
    let marker = marker_text(&tree, &doc, "item");
    assert!(marker.contains('\u{2022}'), "{marker}");
}

#[test]
fn attr_content_accepts_every_argument_form() {
    let cases = [
        ("attr(data-t)", "T"),
        ("attr(DATA-T)", "T"),
        ("attr(data-t raw-string)", "T"),
        ("attr(data-quoted type(<string>))", "q"),
        ("attr(data-special)", "a\"b\\c"),
        ("attr(data-empty, \"fallback\")", ""),
        ("attr(data-none)", ""),
        ("attr(data-none, \"fallback\")", "fallback"),
        ("\"(\" attr(data-t) \")\" counter(n)", "(T)7"),
        ("\"attr(data-t)\"", "attr(data-t)"),
        ("attr(data-t) / \"spoken\"", "T"),
        ("\"x\" / attr(data-t)", "x"),
        ("attr(DATA-CAPITALS)", ""),
    ];
    let mut html = String::from("<style>body{counter-reset:n 7}");
    for (index, (content, _)) in cases.iter().enumerate() {
        html.push_str(&format!("#c{index}::before{{content:{content}}}\n"));
    }
    html.push_str("</style>");
    for index in 0..cases.len() {
        html.push_str(&format!(
            "<p id=\"c{index}\" data-t=\"T\" data-empty=\"\" data-quoted='\"q\"' \
                 data-special='a\"b\\c'>x</p>"
        ));
    }
    let mut doc = parse_doc(&html);
    let last = find_by_id(&doc, &format!("c{}", cases.len() - 1));
    let name = LocalName::from("DATA-CAPITALS");
    assert!(doc.set_attr(
        last,
        name,
        wave_dom::element::NamespaceId::None,
        None,
        "wrong"
    ));
    doc.resolve_styles();
    let tree = build_box_tree(&doc);
    for (index, (content, expected)) in cases.iter().enumerate() {
        let text = pseudo_text(&tree, &doc, &format!("c{index}"));
        assert_eq!(text.as_deref(), Some(*expected), "{content}");
    }
}

#[test]
fn attr_content_follows_attribute_writes() {
    let mut doc = parse_resolved(
        "<style>#p::before,#item::marker{content:attr(data-t)}</style>\
             <p id=\"p\" data-t=\"one\">x</p><ul><li id=\"item\" data-t=\"one\">x</li></ul>",
    );
    let texts = |doc: &Document| {
        let tree = build_box_tree(doc);
        let before = pseudo_text(&tree, doc, "p").expect("generated box");
        (before, marker_text(&tree, doc, "item"))
    };
    assert_eq!(texts(&doc), ("one".to_string(), "one".to_string()));
    let name = LocalName::from("data-t");
    let none = wave_dom::element::NamespaceId::None;
    for id in ["p", "item"] {
        let node = find_by_id(&doc, id);
        assert!(doc.set_attr(node, name.clone(), none, None, "two"));
    }
    doc.resolve_styles();
    assert_eq!(texts(&doc), ("two".to_string(), "two".to_string()));
    assert!(doc.remove_attr(find_by_id(&doc, "p"), &name, none));
    doc.resolve_styles();
    assert_eq!(texts(&doc).0, "");
}

#[test]
fn deep_dom_build_box_tree_does_not_overflow() {
    let mut html = String::from("<style>div{color:red}</style>");
    for _ in 0..20_000 {
        html.push_str("<div>");
    }
    html.push('x');
    let doc = parse_doc(&html);
    assert!(doc.author_stylesheets().next().is_some());
    let tree = build_box_tree(&doc);
    assert!(!tree.is_empty());
}

#[test]
fn only_counter_properties_that_win_the_cascade_count() {
    let cases = [
        ("p{counter-increment:n}", "1"),
        ("p{counter-increment:n} p{counter-increment:none}", "0"),
        ("p{counter-increment:n!important}", "1"),
        ("@media print{i{} p{counter-increment:n}}", "0"),
        ("@media screen{i{} p{counter-increment:n}}", "1"),
        ("@media screen{i{color:red}} p{counter-increment:n}", "1"),
        ("@media print{i{color:red}} p{counter-increment:n}", "1"),
        ("p{& i{counter-increment:n} color:red}", "0"),
        ("/* p{counter-increment:n} */", "0"),
    ];
    for (rules, expected) in cases {
        let doc = parse_resolved(&format!(
            "<style>body{{counter-reset:n}} p::before{{content:counter(n)}} {rules}</style>\
                 <p id=p>text"
        ));
        let tree = build_box_tree(&doc);
        let shown = pseudo_text(&tree, &doc, "p");
        assert_eq!(shown.as_deref(), Some(expected), "{rules}");
    }
}

#[test]
fn marker_rule_without_content_applies_font_size() {
    let doc = parse_resolved(
        "<style>li::marker{font-size:40px}</style>\
             <ul><li id=\"x\">item</li></ul>",
    );
    let tree = build_box_tree(&doc);
    let x = box_for(&tree, &doc, "x");
    let marker = tree
        .children(x)
        .find(|&id| {
            tree.text(id, &doc)
                .is_some_and(|text| text.contains('\u{2022}'))
        })
        .expect("marker text box");
    assert_eq!(tree.style(marker).expect("marker style").font_size, 40.0);
}

#[test]
fn marker_content_none_suppresses_default_marker() {
    let doc = parse_resolved(
        "<style>#x::marker{content:none}</style>\
             <ul><li id=\"x\">item</li></ul>",
    );
    let tree = build_box_tree(&doc);
    let x = box_for(&tree, &doc, "x");
    assert_eq!(child_texts(&tree, &doc, x), ["item"]);
}

fn image_list(rules: &str, is_loaded: bool) -> (Document, BoxTree) {
    let url = "https://test.example/a.png";
    let mut doc = parse_doc(&format!(
        "<style>ol{{list-style:none url({url})}} {rules}</style>\
             <ol><li id=\"a\">x</li><li id=\"b\">x</li><li id=\"c\">x</li></ol>"
    ));
    if is_loaded {
        let size = NaturalSize {
            width: Some(8.0),
            height: Some(8.0),
            aspect_ratio: None,
        };
        assert!(doc.set_marker_image_size(url, size));
    }
    doc.resolve_styles();
    let tree = build_box_tree(&doc);
    (doc, tree)
}

#[test]
fn a_loaded_marker_image_replaces_only_a_normal_marker() {
    let kinds = |rules: &str, is_loaded: bool| {
        let (doc, tree) = image_list(rules, is_loaded);
        child_kinds(&tree, box_for(&tree, &doc, "a"))
    };
    assert_eq!(kinds("", true), [BoxKind::Replaced, BoxKind::Text]);
    assert_eq!(kinds("", false), [BoxKind::Text], "only the item's text");
    let square = "ol{list-style-type:square}";
    assert_eq!(kinds(square, true), [BoxKind::Replaced, BoxKind::Text]);
    assert_eq!(kinds(square, false), [BoxKind::Text, BoxKind::Text]);
    let content = "#a::marker{content:\"M \"}";
    assert_eq!(kinds(content, true), [BoxKind::Text, BoxKind::Text]);
    assert_eq!(kinds("#a::marker{content:none}", true), [BoxKind::Text]);

    let (doc, tree) = image_list("ol{list-style-position:inside}", true);
    let marker = expect_child(&tree, box_for(&tree, &doc, "a"), BoxKind::Replaced);
    let node = tree.get(marker).expect("marker box");
    assert!(node.is_marker_image() && !node.is_outside_marker());
    let source = tree.pseudo_box(marker).expect("paint finds the item by it");
    assert_eq!(source.origin, find_by_id(&doc, "a"));
}

#[test]
fn counter_properties_do_not_apply_to_markers() {
    let doc = parse_resolved(
        "<style>ol{counter-reset:n 3}\
             ::marker{counter-increment:n;content:\"[\" counters(n, \":\") \"] \"}\
             .set::marker{counter-set:n 10} .reset::marker{counter-reset:n}\
             .reset::after{counter-increment:n;content:\" (\" counters(n, \":\") \")\"}</style>\
             <ol><li id=\"a\">a</li><li id=\"b\" class=\"set\">b</li>\
             <li id=\"c\" class=\"reset\">c</li><li id=\"d\">d</li></ol>",
    );
    let tree = build_box_tree(&doc);
    assert_eq!(
        marker_texts(&tree, &doc, &["a", "b", "c", "d"]),
        ["[3] ", "[3] ", "[3] ", "[4] "]
    );
    let reset = subtree_text(&tree, &doc, "c");
    assert!(reset.contains(" (4)"), "{reset}");
}

#[test]
fn marker_quotes_follow_the_marker_style() {
    let doc = parse_resolved(
        "<style>ol{quotes:\"\\2018\" \"\\2019\"}\
             ::marker{content:open-quote counter(list-item) close-quote \" \"}\
             #b::marker{quotes:\"«\" \"»\"} #c::marker{quotes:none}\
             #d::marker{quotes:\"<\"}</style><ol><li id=\"a\">a</li><li id=\"b\">b</li>\
             <li id=\"c\">c</li><li id=\"d\">d</li></ol>",
    );
    let tree = build_box_tree(&doc);
    assert_eq!(
        marker_texts(&tree, &doc, &["a", "b", "c", "d"]),
        ["‘1’ ", "«2» ", "3 ", "‘4’ "]
    );
}

#[test]
fn generated_quotes_follow_the_quotes_property() {
    let doc = parse_resolved(
            "<style>#q{quotes:\"<\" \">\" \"(\" \")\"}\
             #q::before{content:close-quote open-quote no-open-quote open-quote}\
             #q::after{content:close-quote no-close-quote close-quote}</style><div id=\"q\">x</div>",
        );
    let tree = build_box_tree(&doc);
    let text = subtree_text(&tree, &doc, "q");
    assert!(text.contains("<(") && text.contains(")>"), "{text}");
}

#[test]
fn marker_cascade_drops_malformed_declarations() {
    let doc = parse_resolved(
        "<style>li{font-size:10px}\
             #m::marker{font-size:2em;content:\"x\" bogus}\
             #t::marker{content:attr(data-m)}</style>\
             <ol><li id=\"m\">m</li><li id=\"t\" data-m=\"* \">t</li></ol>",
    );
    let tree = build_box_tree(&doc);
    assert_eq!(marker_texts(&tree, &doc, &["m", "t"]), ["1. ", "* "]);
    let m = box_for(&tree, &doc, "m");
    let marker = tree
        .children(m)
        .find(|&id| tree.get(id).is_some_and(|b| b.kind == BoxKind::Text))
        .expect("marker text box");
    assert_eq!(tree.style(marker).expect("marker style").font_size, 20.0);
}

#[test]
fn inline_parent_drops_space_after_orphan_cells() {
    let doc = parse_resolved(
        "<span id=\"host\"><span>a</span> \
             <span style=\"display:table-cell\">b</span> \
             <span style=\"display:table-cell\">c</span> \
             <span>d</span></span>",
    );
    let tree = build_box_tree(&doc);
    let host = box_for(&tree, &doc, "host");
    assert_eq!(
        child_kinds(&tree, host),
        [
            BoxKind::Inline,
            BoxKind::Text,
            BoxKind::Table,
            BoxKind::Inline,
        ]
    );
    let table = expect_child(&tree, host, BoxKind::Table);
    assert_eq!(
        tree.style(table).expect("table style").display,
        DisplayMode::InlineTable
    );
    let row = expect_child(&tree, table, BoxKind::TableRow);
    assert_eq!(
        child_kinds(&tree, row),
        [BoxKind::TableCell, BoxKind::TableCell]
    );
}

#[test]
fn table_row_drops_collapsible_space_but_keeps_pre() {
    let doc = parse_resolved(
        "<div id=\"r1\" style=\"display:table-row\"> \
             <span>a</span> <span>b</span> </div>\
             <div id=\"r2\" style=\"display:table-row; white-space:pre\">\
             <span style=\"display:table-cell\">a</span> \
             <span>bc</span> \
             <span style=\"display:table-cell\">d</span></div>",
    );
    let tree = build_box_tree(&doc);
    let r1 = box_for(&tree, &doc, "r1");
    let c1 = expect_child(&tree, r1, BoxKind::TableCell);
    assert_eq!(child_kinds(&tree, c1), [BoxKind::Inline, BoxKind::Inline]);
    let r2 = box_for(&tree, &doc, "r2");
    let r2_cells: Vec<_> = tree.children(r2).collect();
    assert_eq!(r2_cells.len(), 3);
    assert_eq!(
        child_kinds(&tree, r2_cells[1]),
        [BoxKind::Text, BoxKind::Inline, BoxKind::Text]
    );
}

#[test]
fn a_counter_still_runs_when_the_common_path_skips_it() {
    let doc = parse_resolved(
        "<style>body{counter-reset:n} #b{counter-increment:n}\
             #b::before{content:counter(n)}</style><p id=\"b\">x</p>",
    );
    let tree = build_box_tree(&doc);
    assert_eq!(pseudo_text(&tree, &doc, "b").as_deref(), Some("1"));
}

#[test]
fn a_before_pseudo_still_builds_its_box() {
    let doc = parse_resolved("<style>#a::before{content:\"hi\"}</style><div id=\"a\">x</div>");
    let tree = build_box_tree(&doc);
    assert_eq!(pseudo_text(&tree, &doc, "a").as_deref(), Some("hi"));
}

#[test]
fn a_closed_details_still_hides_its_content() {
    let doc =
        parse_resolved("<details id=\"d\"><summary>s</summary><p id=\"body\">x</p></details>");
    let tree = build_box_tree(&doc);
    let closed = box_for(&tree, &doc, "d");
    assert!(tree
        .children(closed)
        .any(|id| tree.style(id).is_some_and(|style| style.skips_contents())));
}

/// A closed `<details>` with 200 paragraphs builds far fewer boxes than an open one, and the
/// block after it starts right after the summary, as it did when its content was laid out.
#[test]
fn closed_details_skips_its_content_and_keeps_the_next_block_place() {
    let paragraphs = "<p>para</p>".repeat(200);
    let page = |open: &str| {
        format!(
            "<style>body{{margin:0}} summary{{height:10px}} #after{{height:5px}}</style>\
             <details id='d'{open}><summary>s</summary>{paragraphs}</details><div id='after'></div>"
        )
    };
    let boxes = |open: &str| build_box_tree(&parse_resolved(&page(open))).len();
    assert!(boxes("") + 100 < boxes(" open"));
    let (doc, engine) = laid_out_with_details(&page(""), false);
    let after = find_by_id(&doc, "after");
    let y = engine.bounding_client_rect(after).expect("after").y;
    assert_eq!(y, 10.0, "the block after the closed details");
}

/// A geometry read of a paragraph in a closed `<details>` gives the size it has when the
/// content was built from the start, and a second read in another closed `<details>` builds no
/// boxes.
#[test]
fn a_geometry_read_of_closed_details_content_opens_every_details_once() {
    let html = "<!doctype html><style>body{margin:0} p{margin:0;height:20px}</style>\
        <details><summary>s1</summary><p id='p1'>one</p></details>\
        <details><summary>s2</summary><p id='p2'>two</p></details>";
    let (fresh_doc, fresh) = laid_out_with_details(html, true);
    let want = |id: &str| fresh.bounding_client_rect(find_by_id(&fresh_doc, id));
    let (mut doc, mut text, mut engine) = crate::tests::incremental_layout(html);
    let (p1, p2) = (find_by_id(&doc, "p1"), find_by_id(&doc, "p2"));
    assert_eq!(
        engine.bounding_client_rect(p1),
        None,
        "no box before the read"
    );
    assert!(engine.ensure_skipped_descendant_laid_out(&mut doc, &mut text, p1));
    assert_eq!(engine.bounding_client_rect(p1), want("p1"));
    let builds = TREE_BUILDS.with(std::cell::Cell::get);
    assert!(!engine.ensure_skipped_descendant_laid_out(&mut doc, &mut text, p2));
    assert_eq!(TREE_BUILDS.with(std::cell::Cell::get), builds);
    assert_eq!(engine.bounding_client_rect(p2), want("p2"));
}

/// The first summary of a closed `<details>` is laid out without opening its content.
#[test]
fn the_first_summary_of_a_closed_details_lays_out_without_opening() {
    let html = "<!doctype html><style>body{margin:0} summary{height:12px}</style>\
        <details><summary id='s'>s</summary><p>body</p></details>";
    let (mut doc, mut text, mut engine) = crate::tests::incremental_layout(html);
    let summary = find_by_id(&doc, "s");
    assert_eq!(
        engine
            .bounding_client_rect(summary)
            .expect("summary")
            .height,
        12.0
    );
    assert!(!engine.ensure_skipped_descendant_laid_out(&mut doc, &mut text, summary));
    assert!(engine.details_opened.is_empty());
}

/// Controls: an open `<details>` builds its content, opening the attribute shows it after the
/// next layout, and one in a flex container with `gap` leaves the item after it in place.
#[test]
fn closed_details_controls_match_the_old_behavior() {
    let open = parse_resolved("<details open><summary>s</summary><p id='p'>x</p></details>");
    assert!(find_box(&build_box_tree(&open), find_by_id(&open, "p")).is_some());
    let closed = parse_resolved("<details><summary>s</summary><p id='p'>x</p></details>");
    assert!(find_box(&build_box_tree(&closed), find_by_id(&closed, "p")).is_none());
    let html = "<!doctype html><style>body{margin:0} p{margin:0;height:20px}</style>\
        <details id='d'><summary>s</summary><p id='p'>x</p></details>";
    let (mut doc, mut text, mut engine) = crate::tests::incremental_layout(html);
    let p = find_by_id(&doc, "p");
    assert_eq!(engine.bounding_client_rect(p), None);
    let open = markup5ever::LocalName::from("open");
    let details = find_by_id(&doc, "d");
    assert!(doc.set_attr(
        details,
        open,
        wave_dom::element::NamespaceId::None,
        None,
        ""
    ));
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    assert_eq!(engine.bounding_client_rect(p).expect("opened").height, 20.0);
    let flex = |open: &str| {
        format!(
            "<style>body{{margin:0}} summary{{height:10px}} #after{{width:5px;height:5px}}</style>\
             <div style='display:flex;gap:10px'><details{open}><summary>s</summary>\
             <p style='height:30px'>x</p></details><span id='after'></span></div>"
        )
    };
    let place = |opened: bool| {
        let (doc, engine) = laid_out_with_details(&flex(""), opened);
        engine.bounding_client_rect(find_by_id(&doc, "after"))
    };
    assert_eq!(
        place(false),
        place(true),
        "the item after the closed details"
    );
}

#[test]
fn a_float_still_keeps_its_side() {
    let doc = parse_resolved("<style>#a{float:left}</style><div id=\"a\">x</div>");
    let tree = build_box_tree(&doc);
    let host = box_for(&tree, &doc, "a");
    assert_eq!(
        tree.style(host).expect("float style").float,
        FloatSide::Left
    );
}

#[test]
fn a_closed_details_without_a_box_keeps_the_text_around_it_direct() {
    let is_direct = |style: &str| {
        let doc = parse_resolved(&format!(
            "<div id=a><details style='display:{style}'><p>x</p></details>text</div>"
        ));
        let tree = build_box_tree(&doc);
        let host = box_for(&tree, &doc, "a");
        tree.get(host).expect("box").flags & BOX_FLAG_INLINE_DOM_DIRECT != 0
    };
    assert!(is_direct("none"));
    assert!(!is_direct("inline"));
}

#[test]
fn nested_rtl_spans_keep_their_visual_order() {
    let doc = parse_resolved(
        "<!doctype html><style>body,p{margin:0;font:20px/30px monospace}\
             #x{width:400px}</style><p id=\"x\" style=\"direction:rtl\">\
             <span id=\"a\">אבג</span> <span id=\"b\"><span id=\"c\">דהו</span></span> \
             <span id=\"d\">זחט</span></p>",
    );
    let mut text = wave_text::TextContext::new();
    let mut engine = crate::LayoutEngine::new();
    engine.layout_document(&doc, &mut text);
    let x_of = |id: &str| {
        let host = find_by_id(&doc, id);
        let node = doc.children(host).into_iter().next().expect("text node");
        let rects = engine.text_rects(&doc, &text, node, 0..usize::MAX);
        rects.first().expect("text rect").x
    };
    assert!(
        x_of("a") > x_of("c"),
        "the first word is right of the second"
    );
    assert!(
        x_of("c") > x_of("d"),
        "the second word is right of the third"
    );
}

#[test]
fn white_space_between_blocks_makes_no_boxes() {
    let with_spaces = |space: &str| {
        let mut html = String::from("<div id=\"host\">");
        for _ in 0..100 {
            html.push_str("<p></p>");
            html.push_str(space);
        }
        html.push_str("</div>");
        html
    };
    let spaced = parse_resolved(&with_spaces(" "));
    let tree = build_box_tree(&spaced);
    let host = box_for(&tree, &spaced, "host");
    assert_eq!(tree.children(host).count(), 100);
    assert!(tree
        .children(host)
        .all(|id| tree.get(id).is_some_and(|b| b.kind == BoxKind::Block)));
    let plain = parse_resolved(&with_spaces(""));
    assert_eq!(tree.len(), build_box_tree(&plain).len());
}

#[test]
fn white_space_between_blocks_has_a_box_only_where_it_shows() {
    let has_text = |style: &str, space: &str| {
        let doc = parse_resolved(&format!(
            "<div id=\"host\" style=\"{style}\"><p></p>{space}<p></p></div>"
        ));
        let tree = build_box_tree(&doc);
        let host = box_for(&tree, &doc, "host");
        let found = tree.children(host).any(|id| {
            tree.children(id)
                .any(|child| tree.text(child, &doc) == Some(space))
        });
        found
    };
    assert!(has_text("white-space:pre-wrap", " "));
    assert!(has_text("white-space:pre-line", "\n"));
    assert!(!has_text("white-space:pre-line", " "));
    assert!(!has_text("white-space:normal", "\n"));
}

#[test]
fn white_space_beside_a_float_still_parts_two_words() {
    let width = |html: &str| {
        let doc = parse_resolved(&format!(
            "<!doctype html><style>body{{margin:0;font:20px/30px monospace}}\
             i{{float:right;width:5px;height:5px}}</style>\
             <div style='width:400px'><span id=x>{html}</span></div>"
        ));
        let mut text = wave_text::TextContext::new();
        let mut engine = crate::LayoutEngine::new();
        engine.layout_document(&doc, &mut text);
        let rect = engine.bounding_client_rect(find_by_id(&doc, "x"));
        rect.expect("rect").width
    };
    let (one_word, two_words) = (width("ab"), width("a b"));
    assert!(two_words > one_word);
    assert_eq!(width("a<i></i> <i></i>b"), two_words);
    assert_eq!(width("a<i></i> b"), two_words);
}

#[test]
fn a_block_deep_in_nested_inlines_keeps_the_boxes() {
    let mut html = String::from("<div id=a>");
    for _ in 0..12 {
        html.push_str("<span>");
    }
    html.push_str("<div id=b>x</div>");
    for _ in 0..12 {
        html.push_str("</span>");
    }
    html.push_str("tail</div>");
    let doc = parse_resolved(&html);
    let tree = build_box_tree(&doc);
    let host = box_for(&tree, &doc, "a");
    assert_eq!(
        tree.get(host).expect("box").flags & BOX_FLAG_INLINE_DOM_DIRECT,
        0
    );
    assert_eq!(subtree_text(&tree, &doc, "a"), "tail");
    assert!(find_box(&tree, find_by_id(&doc, "b")).is_some());
    let doc = parse_resolved("<div id=a><span><span>x</span></span></div>");
    let tree = build_box_tree(&doc);
    let host = box_for(&tree, &doc, "a");
    assert!(tree.get(host).expect("box").flags & BOX_FLAG_INLINE_DOM_DIRECT != 0);
}
