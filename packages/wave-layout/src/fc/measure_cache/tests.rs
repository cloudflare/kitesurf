use markup5ever::LocalName;
use wave_dom::element::NamespaceId;
use wave_dom::{Document, NodeId, NodeKind};
use wave_text::TextContext;

use crate::geometry::IntrinsicSizes;
use crate::tests::incremental_layout;
use crate::LayoutEngine;

fn style_attr() -> LocalName {
    LocalName::from("style")
}

fn by_id(doc: &Document, id: &str) -> NodeId {
    doc.query_selector(doc.root(), &format!("#{id}"))
        .expect("selector")
        .expect("element")
}

fn set_style(doc: &mut Document, node: NodeId, style: &str) {
    assert!(doc.set_attr(node, style_attr(), NamespaceId::None, None, style));
}

fn clear_style(doc: &mut Document, node: NodeId) {
    assert!(doc.remove_attr(node, &style_attr(), NamespaceId::None));
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum CaseKind {
    Grid,
    FlexWrap,
    FlexColumn,
    Table,
    Floats,
    NestedFlexInGrid,
    InlineBlockList,
    AnonymousFlex,
}

const CASES: [CaseKind; 8] = [
    CaseKind::Grid,
    CaseKind::FlexWrap,
    CaseKind::FlexColumn,
    CaseKind::Table,
    CaseKind::Floats,
    CaseKind::NestedFlexInGrid,
    CaseKind::InlineBlockList,
    CaseKind::AnonymousFlex,
];

fn repeat(count: usize, mut item: impl FnMut(usize) -> String) -> String {
    (0..count).map(|i| item(i)).collect()
}

fn div_items(count: usize, style: &str) -> String {
    repeat(count, |i| format!("<div id='i{i}'{style}>item {i}</div>"))
}

fn case_html(kind: CaseKind) -> String {
    let body = match kind {
        CaseKind::Grid => {
            let items = div_items(60, "");
            format!(
                "<div id='container' style='display:grid;\
                     grid-template-columns:repeat(4,1fr);width:400px'>{items}</div>"
            )
        }
        CaseKind::FlexWrap => {
            let items = div_items(60, "");
            format!(
                "<div id='container' style='display:flex;flex-wrap:wrap;width:400px'>\
                     {items}</div>"
            )
        }
        CaseKind::FlexColumn => {
            let items = div_items(60, "");
            format!(
                "<div id='container' style='display:flex;flex-direction:column;width:400px'>\
                     {items}</div>"
            )
        }
        CaseKind::Table => {
            let rows = repeat(30, |i| format!("<tr id='i{i}'><td>item {i}</td></tr>"));
            format!("<table id='container' style='width:400px'>{rows}</table>")
        }
        CaseKind::Floats => {
            let items = div_items(20, " style='float:left'");
            format!(
                "<div id='container' style='width:400px'>{items}\
                     <div style='clear:both'></div></div>"
            )
        }
        CaseKind::NestedFlexInGrid => {
            let items = div_items(20, "");
            format!(
                "<div id='container' style='display:grid;\
                     grid-template-columns:1fr 1fr;width:400px'>\
                     <div id='inner' style='display:flex;flex-wrap:wrap;grid-column:1 / -1'>\
                     {items}</div></div>"
            )
        }
        CaseKind::InlineBlockList => {
            let items = repeat(20, |i| {
                format!("<span id='i{i}' style='display:inline-block'>item {i}</span>")
            });
            format!("<div id='container' style='width:400px'>{items}</div>")
        }
        CaseKind::AnonymousFlex => {
            let parts = (0..20)
                .map(|i| format!("item {i}"))
                .collect::<Vec<_>>()
                .join("<!-- -->");
            format!(
                "<div id='container' style='display:flex;flex-wrap:wrap;width:400px'>\
                     {parts}</div>"
            )
        }
    };
    format!(
        "<!doctype html><html><head><style>body{{margin:0}}</style></head>\
             <body>{body}</body></html>"
    )
}

fn first_text_node(doc: &Document, root: NodeId) -> Option<NodeId> {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if doc
            .links(node)
            .is_some_and(|links| links.kind == NodeKind::Text)
        {
            return Some(node);
        }
        for child in doc.children(node).into_iter().rev() {
            stack.push(child);
        }
    }
    None
}

struct Case {
    kind: CaseKind,
    doc: Document,
    text: TextContext,
    engine: LayoutEngine,
    container: NodeId,
    item: NodeId,
    text_node: NodeId,
    original_text: String,
    original_item_style: String,
    original_container_style: String,
}

impl Case {
    fn new(kind: CaseKind) -> Self {
        let html = case_html(kind);
        let (doc, text, engine) = incremental_layout(&html);
        let container = by_id(&doc, "container");
        let item = if kind == CaseKind::AnonymousFlex {
            let children = doc.children(container);
            children
                .into_iter()
                .filter(|node| {
                    doc.links(*node)
                        .is_some_and(|links| links.kind == NodeKind::Text)
                })
                .nth(5)
                .expect("fifth text item")
        } else {
            by_id(&doc, "i5")
        };
        let text_node = first_text_node(&doc, item).expect("text node");
        let original_text = doc.text(text_node).expect("text").to_owned();
        let original_item_style = doc.attr(item, &style_attr()).unwrap_or("").to_owned();
        let original_container_style = doc.attr(container, &style_attr()).unwrap_or("").to_owned();
        Self {
            kind,
            doc,
            text,
            engine,
            container,
            item,
            text_node,
            original_text,
            original_item_style,
            original_container_style,
        }
    }

    fn set_text(&mut self, value: &str) {
        assert!(self.doc.set_text(self.text_node, value));
        self.relayout();
    }

    fn set_item_font(&mut self) {
        let (node, base) = if self.kind == CaseKind::AnonymousFlex {
            (self.container, &self.original_container_style)
        } else {
            (self.item, &self.original_item_style)
        };
        let style = if base.is_empty() {
            "font-size:30px".to_owned()
        } else {
            format!("{base};font-size:30px")
        };
        set_style(&mut self.doc, node, &style);
        self.relayout();
    }

    fn remove_item_font(&mut self) {
        if self.kind == CaseKind::AnonymousFlex {
            let style = self.original_container_style.clone();
            set_style(&mut self.doc, self.container, &style);
        } else if self.original_item_style.is_empty() {
            clear_style(&mut self.doc, self.item);
        } else {
            let style = self.original_item_style.clone();
            set_style(&mut self.doc, self.item, &style);
        }
        self.relayout();
    }

    fn set_container_width(&mut self, width: f32) {
        let style = self
            .original_container_style
            .replace("width:400px", &format!("width:{width}px"));
        set_style(&mut self.doc, self.container, &style);
        self.relayout();
    }

    fn restore_container_width(&mut self) {
        let style = self.original_container_style.clone();
        set_style(&mut self.doc, self.container, &style);
        self.relayout();
    }

    fn relayout(&mut self) {
        self.doc.resolve_styles();
        let _ = self
            .engine
            .layout_document_incremental(&mut self.doc, &mut self.text);
    }

    fn assert_matches_fresh(&self, step: &str) {
        let html_node = self
            .doc
            .query_selector(self.doc.root(), "html")
            .expect("selector")
            .expect("html");
        let html = format!("<!doctype html>{}", self.doc.outer_html(html_node));
        let mut fresh_doc = Document::from_html(&html);
        fresh_doc.resolve_styles();
        let mut fresh = LayoutEngine::new();
        let _ = fresh.layout_document(&fresh_doc, &mut TextContext::new());
        let nodes = self
            .doc
            .query_selector_all(self.doc.root(), "*")
            .expect("selector");
        let fresh_nodes = fresh_doc
            .query_selector_all(fresh_doc.root(), "*")
            .expect("selector");
        assert_eq!(
            nodes.len(),
            fresh_nodes.len(),
            "{:?} {step}: element count",
            self.kind
        );
        for (node, fresh_node) in nodes.iter().zip(&fresh_nodes) {
            let incremental = self.engine.bounding_client_rect(*node);
            let expected = fresh.bounding_client_rect(*fresh_node);
            assert_eq!(
                incremental, expected,
                "{:?} {step}: node {node:?}",
                self.kind
            );
        }
    }
}

#[test]
fn restyling_one_item_measures_only_that_item() {
    for style in [
        "display:grid;grid-template-columns:repeat(4,1fr)",
        "display:flex;flex-wrap:wrap",
        "display:flex;flex-direction:column",
    ] {
        let items = div_items(60, "");
        let html = format!(
            "<!doctype html><html><head><style>body{{margin:0}}</style></head><body>\
                 <div id='container' style='{style};width:400px'>{items}</div></body></html>"
        );
        let (mut doc, mut text, mut engine) = incremental_layout(&html);
        let first = engine.cache.measures.misses;
        assert!(first >= 60, "{style}: first pass misses {first}");
        let item = by_id(&doc, "i30");
        set_style(&mut doc, item, "color:red");
        doc.resolve_styles();
        engine.cache.measures.misses = 0;
        let _ = engine.layout_document_incremental(&mut doc, &mut text);
        let misses = engine.cache.measures.misses;
        assert!(misses <= 12, "{style}: restyle misses {misses}");
        set_style(&mut doc, item, "color:red;font-size:30px");
        doc.resolve_styles();
        engine.cache.measures.misses = 0;
        let _ = engine.layout_document_incremental(&mut doc, &mut text);
        let misses = engine.cache.measures.misses;
        assert!(misses <= 12, "{style}: layout restyle misses {misses}");
    }
}

#[test]
fn incremental_matches_full_after_mutations() {
    for kind in CASES {
        let mut case = Case::new(kind);
        case.assert_matches_fresh("initial");
        let original = case.original_text.clone();
        case.set_text("a considerably longer item label");
        case.assert_matches_fresh("longer text");
        case.set_text(&original);
        case.assert_matches_fresh("text restored");
        case.set_item_font();
        case.assert_matches_fresh("font size");
        case.remove_item_font();
        case.assert_matches_fresh("font removed");
        case.set_container_width(300.0);
        case.assert_matches_fresh("width 300");
        case.restore_container_width();
        case.assert_matches_fresh("width restored");
        case.set_container_width(300.0);
        case.assert_matches_fresh("width 300 again");
        case.set_text("changed again");
        case.assert_matches_fresh("text changed at width 300");
        case.restore_container_width();
        case.assert_matches_fresh("width restored again");
    }
}

/// The block is in an anonymous box, which is in the box that takes the width of its content.
#[test]
fn a_restyled_block_in_an_inline_element_widens_the_box_around_it() {
    let html = "<!doctype html><html><body><div id='outer' style='float:left'><span>\
                    <strong id='block' style='display:block'>a</strong></span></div></body></html>";
    let (mut doc, mut text, mut engine) = incremental_layout(html);
    let (outer, block) = (by_id(&doc, "outer"), by_id(&doc, "block"));
    set_style(&mut doc, block, "display:block;width:300px");
    doc.resolve_styles();
    let fragments = engine.layout_document_incremental(&mut doc, &mut text);
    let outer = fragments.get(fragments.fragments_for_node(outer)[0]);
    assert_eq!(outer.expect("fragment").border_rect.width, 300.0);
}

#[test]
fn a_lost_question_stays_lost_until_the_box_is_dirty_in_a_pass() {
    let html = "<!doctype html><html><body><p id='p'>text</p></body></html>";
    let (mut doc, mut text, mut engine) = incremental_layout(html);
    let node = by_id(&doc, "p");
    let fragments = engine.fragments();
    let fragment = fragments.get(fragments.fragments_for_node(node)[0]);
    let id = fragment.expect("fragment").box_id;
    assert!(!engine.cache.measures.has_lost_requests(id));
    engine.cache.measures.lose_requests(id);
    for _ in 0..2 {
        engine.cache.measures.invalidate(id);
        assert!(engine.cache.measures.has_lost_requests(id));
    }
    for color in ["red", "blue"] {
        let style = format!("width:90px;color:{color}");
        set_style(&mut doc, node, &style);
        doc.mark_layout_dirty(node);
        doc.resolve_styles();
        let _ = engine.layout_document_incremental(&mut doc, &mut text);
    }
    assert!(!engine.cache.measures.has_lost_requests(id));
}

#[test]
fn probe_entries_are_capped_per_box() {
    let mut cache = super::MeasureCache::default();
    let box_id = crate::BoxId::from_index(1).expect("box id");
    let limit = super::MAX_PROBE_ENTRIES_PER_BOX as u64;
    for hash in 0..limit * 4 {
        cache.insert_probed(box_id, hash, super::Probed::default());
    }
    assert_eq!(cache.probed.len(), super::MAX_PROBE_ENTRIES_PER_BOX);
    assert!(cache.get_probed(box_id, 0).is_some());
    let other = crate::BoxId::from_index(2).expect("box id");
    cache.insert_probed(other, 0, super::Probed::default());
    assert_eq!(cache.probed.len(), super::MAX_PROBE_ENTRIES_PER_BOX + 1);
}

#[test]
fn one_measurement_stays_inline_and_a_box_keeps_its_extras_across_a_rename() {
    assert_eq!(size_of::<(u64, super::Stamped<IntrinsicSizes>)>(), 24);
    assert_eq!(size_of::<(u64, super::Stamped<u32>)>(), 24);
    let mut cache = super::MeasureCache::default();
    let one = crate::BoxId::from_index(1).expect("box id");
    let two = crate::BoxId::from_index(2).expect("box id");
    let first = IntrinsicSizes {
        min_content: 1.0,
        max_content: 2.0,
    };
    let second = IntrinsicSizes {
        min_content: 3.0,
        max_content: 4.0,
    };
    cache.insert_intrinsic(one, 7, first);
    cache.insert_intrinsic(one, 8, second);
    assert_eq!(cache.get_intrinsic(one, 7), Some(first));
    assert_eq!(cache.get_intrinsic(one, 8), Some(second));
    cache.keep_boxes(|id| (id == one).then_some(two));
    assert_eq!(cache.get_intrinsic(one, 7), None);
    assert_eq!(cache.get_intrinsic(two, 7), Some(first));
    assert_eq!(cache.get_intrinsic(two, 8), Some(second));
    assert_eq!(cache.take_intrinsic(two, 7), Some(first));
    assert_eq!(cache.get_intrinsic(two, 8), Some(second));
}

#[test]
fn measurements_do_not_pile_up() {
    let items = div_items(60, "");
    let html = format!(
        "<!doctype html><html><head><style>body{{margin:0}}</style></head><body>\
             <div id='container' style='display:grid;grid-template-columns:repeat(4,1fr);\
             width:400px'>{items}</div></body></html>"
    );
    let (mut doc, mut text, mut engine) = incremental_layout(&html);
    let container = by_id(&doc, "container");
    let entries = |engine: &LayoutEngine| {
        engine.cache.measures.intrinsic.len() + engine.cache.measures.probed.len()
    };
    let first = entries(&engine);
    let limit = first * 4 + 1024;
    for pass in 0..200 {
        let width = 100.0 + pass as f32;
        let style = format!("display:grid;grid-template-columns:repeat(4,1fr);width:{width}px");
        set_style(&mut doc, container, &style);
        doc.resolve_styles();
        let _ = engine.layout_document_incremental(&mut doc, &mut text);
        let total = entries(&engine);
        assert!(total < limit, "pass {pass}: entries {total} >= {limit}");
    }
}
