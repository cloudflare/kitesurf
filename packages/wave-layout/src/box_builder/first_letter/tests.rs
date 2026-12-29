use markup5ever::LocalName;
use style::selector_parser::PseudoElement;
use wave_dom::element::NamespaceId;
use wave_dom::{Document, NodeId};
use wave_text::TextContext;

use super::super::build_box_tree;
use crate::box_tree::kept_boxes::KeptBoxes;
use crate::box_tree::{BoxKind, BoxTree};
use crate::fragment::LineItem;
use crate::geometry::{PhysicalPoint, PhysicalRect};
use crate::{query, BoxId, LayoutEngine};

const RED: &str = "#x::first-letter{color:red}";
const DROP_CAP: &str = "#x{width:200px}\
        #x::first-letter{float:left;font-size:30px;line-height:30px;padding-right:4px}";

fn page(css: &str, body: &str) -> Document {
    let mut doc = Document::from_html(&format!(
        "<!doctype html><style>body,p,div,ul,pre{{margin:0;font-size:10px}}{css}</style>{body}"
    ));
    doc.resolve_styles();
    doc
}

fn node(doc: &Document, selector: &str) -> NodeId {
    doc.query_selector(doc.root(), selector)
        .expect("selector")
        .expect("node")
}

fn first_text(doc: &Document, selector: &str) -> NodeId {
    doc.children(node(doc, selector))[0]
}

fn preorder(tree: &BoxTree) -> Vec<BoxId> {
    let mut out = Vec::new();
    let mut stack = vec![tree.root().expect("root")];
    while let Some(id) = stack.pop() {
        out.push(id);
        let children: Vec<BoxId> = tree.children(id).collect();
        stack.extend(children.into_iter().rev());
    }
    out
}

fn letter_boxes(tree: &BoxTree) -> Vec<BoxId> {
    let mut boxes = preorder(tree);
    boxes.retain(|&id| {
        tree.pseudo_box(id)
            .is_some_and(|source| source.pseudo == PseudoElement::FirstLetter)
    });
    boxes
}

fn child_texts(tree: &BoxTree, doc: &Document, id: BoxId) -> Vec<String> {
    tree.children(id)
        .filter_map(|child| tree.text(child, doc))
        .map(str::to_string)
        .collect()
}

fn letters(css: &str, body: &str) -> Vec<String> {
    let doc = page(css, body);
    let tree = build_box_tree(&doc);
    let boxes = letter_boxes(&tree);
    boxes
        .into_iter()
        .map(|id| child_texts(&tree, &doc, id).concat())
        .collect()
}

fn kinds(tree: &BoxTree, id: BoxId) -> Vec<BoxKind> {
    tree.children(id)
        .filter_map(|child| tree.get(child).map(|b| b.kind))
        .collect()
}

fn box_of(tree: &BoxTree, node: NodeId) -> BoxId {
    preorder(tree)
        .into_iter()
        .find(|&id| tree.get(id).is_some_and(|b| b.node_id == Some(node)))
        .expect("box")
}

#[test]
fn the_letter_is_the_first_text_of_the_first_line() {
    for (body, expected) in [
        ("<p id=x>Hello</p>", "H"),
        ("<p id=x>\n  \u{201c}Hello\u{201d}</p>", "\u{201c}H"),
        ("<p id=x><!--c--><b></b> <i> <b>Hello</b></i></p>", "H"),
        ("<p id=x>\u{201c}<b>Hello</b></p>", "\u{201c}"),
        ("<div id=x><div></div><div><p>Hello</p></div>x</div>", "H"),
        (
            "<p id=x><b style=float:left>A</b><b style=position:absolute>B</b>Hello</p>",
            "H",
        ),
        ("<ul><li id=x>item</li></ul>", "i"),
        (
            "<ul style=list-style-position:inside><li id=x>item</li></ul>",
            "i",
        ),
        ("<p><b id=x style=display:inline-block>Hello</b></p>", "H"),
        ("<table><tr><td id=x>Hello</td></tr></table>", "H"),
        ("<table><caption id=x>Hello</caption></table>", "H"),
        ("<div style=display:flex><p id=x>Hello</p></div>", "H"),
        ("<div style=display:grid><p id=x>Hello</p></div>", "H"),
    ] {
        assert_eq!(letters(RED, body), [expected], "{body}");
    }
}

#[test]
fn no_letter_where_the_line_starts_with_something_else() {
    for body in [
        "<p id=x> </p>",
        "<p id=x><img>Hello</p>",
        "<p id=x><br>Hello</p>",
        "<p id=x><b style=display:inline-block>A</b>Hello</p>",
        "<div id=x><table><tr><td>A</td></tr></table>Hello</div>",
        "<div id=x><div style=display:flex>A</div>Hello</div>",
        "<pre id=x>\n\nHello</pre>",
        "<div id=x style=display:flex>Hello</div>",
        "<p><b id=x>Hello</b></p>",
    ] {
        assert_eq!(letters(RED, body), [""; 0], "{body}");
    }
}

#[test]
fn generated_text_can_hold_the_letter() {
    for (before, expected) in [
        ("content:'First '", Some("F")),
        ("content:'\u{201c}'", Some("\u{201c}")),
        ("content:'x';display:block", Some("x")),
        ("content:'x';position:absolute", Some("l")),
        ("content:'x';float:left", Some("l")),
        ("content:''", Some("l")),
        ("content:'';display:table", Some("l")),
        ("content:'';display:inline-block", None),
    ] {
        for effect in ["color:red", "float:left"] {
            let css = format!("#x::before{{{before}}}#x::first-letter{{{effect}}}");
            let found = letters(&css, "<p id=x>line</p>");
            let expected: Vec<&str> = expected.into_iter().collect();
            assert_eq!(found, expected, "{css}");
        }
    }
}

#[test]
fn an_inner_first_letter_replaces_an_outer_one() {
    let body = "<div id=x><p id=a>One</p><p id=b>Two</p></div>";
    assert_eq!(letters(RED, body), ["O"]);
    let css = "div::first-letter,p::first-letter{color:red}";
    assert_eq!(letters(css, body), ["O", "T"]);
    let doc = page(css, body);
    let tree = build_box_tree(&doc);
    let source = tree.pseudo_box(letter_boxes(&tree)[0]).expect("source");
    assert_eq!(source.origin, node(&doc, "#a"));
}

#[test]
fn a_letter_inherits_from_the_box_around_its_text() {
    for (css, body) in [
        ("", "<p id=x><b>Hello</b></p>"),
        ("", "<div id=x><h1>Hello</h1></div>"),
        ("#x::before{content:'A';font-weight:700}", "<p id=x>b</p>"),
    ] {
        for effect in ["font-size:20px", "font-size:20px;float:left"] {
            let doc = page(&format!("{css}#x::first-letter{{{effect}}}"), body);
            let tree = build_box_tree(&doc);
            let style = tree.style(letter_boxes(&tree)[0]).expect("style");
            assert_eq!(
                (style.font_size, style.font_weight),
                (20.0, 700.0),
                "{body}"
            );
        }
    }
}

#[test]
fn an_inline_letter_stays_in_place_and_a_floated_one_leads_the_line() {
    let body = "<p id=x> <b id=b>Hello</b> world</p>";
    let doc = page(RED, body);
    let tree = build_box_tree(&doc);
    let bold = box_of(&tree, node(&doc, "#b"));
    assert_eq!(kinds(&tree, bold), [BoxKind::Inline, BoxKind::Text]);
    assert_eq!(child_texts(&tree, &doc, bold), ["ello"]);

    let doc = page("#x::first-letter{float:left}", body);
    let tree = build_box_tree(&doc);
    let paragraph = box_of(&tree, node(&doc, "#x"));
    assert_eq!(
        kinds(&tree, paragraph),
        [BoxKind::Block, BoxKind::AnonymousBlock]
    );
    let line = tree.children(paragraph).nth(1).expect("line");
    assert_eq!(
        kinds(&tree, line),
        [BoxKind::Text, BoxKind::Inline, BoxKind::Text]
    );
    let bold = box_of(&tree, node(&doc, "#b"));
    assert_eq!(child_texts(&tree, &doc, bold), ["ello"]);
}

#[test]
fn a_nested_floated_letter_does_not_displace_the_outer_one() {
    let css = "#x::first-letter,#y::first-letter{float:left}";
    let body = "<p id=x><b>One <i id=y style=display:inline-block><u>Two</u></i></b></p>";
    assert_eq!(letters(css, body), ["O", "T"]);
    let doc = page(css, body);
    let tree = build_box_tree(&doc);
    let [outer, inner] = letter_boxes(&tree)[..] else {
        panic!("two letters");
    };
    let parent = |id: BoxId| tree.get(id).and_then(|b| b.parent);
    assert_eq!(parent(outer), Some(box_of(&tree, node(&doc, "#x"))));
    assert_eq!(parent(inner), Some(box_of(&tree, node(&doc, "#y"))));
}

#[test]
fn a_rule_that_matches_nothing_changes_no_box() {
    let body = "<div><p id=x>Hello <b>world</b></p><p>again</p></div>";
    let (plain_doc, unused_doc) = (page("", body), page(".y::first-letter{float:left}", body));
    let (plain, unused) = (build_box_tree(&plain_doc), build_box_tree(&unused_doc));
    let kept = KeptBoxes::between(&plain, &unused);
    let root = plain.root().expect("root");
    assert_eq!(kept.new_id(root), unused.root());
    for (tree, doc) in [(&plain, &plain_doc), (&unused, &unused_doc)] {
        let paragraph = tree.get(box_of(tree, node(doc, "#x"))).expect("box");
        assert!(paragraph.is_inline_dom_direct());
    }
}

struct Page {
    doc: Document,
    text: TextContext,
    engine: LayoutEngine,
}

impl Page {
    fn new(css: &str, body: &str) -> Self {
        let mut page = Self {
            doc: page(css, body),
            text: TextContext::new(),
            engine: LayoutEngine::new(),
        };
        page.layout();
        page
    }

    fn layout(&mut self) {
        self.doc.resolve_styles();
        self.engine
            .layout_document_incremental(&mut self.doc, &mut self.text);
    }

    fn range(&self, text: NodeId, start: usize, end: usize) -> Vec<PhysicalRect> {
        self.engine
            .text_rects(&self.doc, &self.text, text, start..end)
    }

    fn hit(&self, x: f32, y: f32) -> Option<NodeId> {
        self.engine
            .hit_test(PhysicalPoint { x, y })
            .and_then(|hit| hit.node_id)
    }

    fn caret(&self, x: f32, y: f32) -> Option<(NodeId, usize)> {
        self.engine
            .caret_from_point(&self.doc, PhysicalPoint { x, y })
    }

    /// Each text run as the text it draws, its place and its source range. Without fonts a
    /// glyph id is the character, so this shows text transforms too.
    fn runs(&self) -> Vec<(String, [f32; 4], (u32, u32))> {
        let tree = self.engine.fragments();
        let mut out = Vec::new();
        let mut stack = vec![tree.root().expect("root")];
        while let Some(id) = stack.pop() {
            let origin = query::absolute_layout_rect(tree, id).expect("rect");
            let fragment = tree.get(id).expect("fragment");
            let lines = tree.lines_for(fragment).iter();
            for item in lines.flat_map(|line| tree.line_items(line)) {
                let LineItem::TextRun {
                    glyph_start,
                    glyph_len,
                    source_start,
                    source_end,
                    font_size_px,
                    x,
                    y,
                    width,
                    ..
                } = item
                else {
                    continue;
                };
                let glyphs = *glyph_start as usize..(*glyph_start + *glyph_len) as usize;
                let drawn = tree.glyphs()[glyphs]
                    .iter()
                    .filter_map(|glyph| char::from_u32(glyph.glyph_id))
                    .collect();
                let place = [origin.x + *x, origin.y + *y, *width, *font_size_px];
                out.push((drawn, place, (*source_start, *source_end)));
            }
            stack.extend(tree.children(id));
        }
        out
    }
}

#[test]
fn a_letter_that_changes_no_metrics_keeps_every_offset() {
    let body = "<p id=x style=width:66px>\n (Hello) wide <b>world</b> again</p>";
    let (plain, styled) = (Page::new("", body), Page::new(RED, body));
    let texts = [&plain, &styled].map(|page| first_text(&page.doc, "#x"));
    for at in 0..13 {
        assert_eq!(
            plain.range(texts[0], at, at + 1),
            styled.range(texts[1], at, at + 1),
            "offset {at}"
        );
    }
    for y in [5.0, 15.0] {
        for x in (1..66).step_by(4) {
            let x = x as f32;
            assert_eq!(plain.caret(x, y), styled.caret(x, y), "caret at {x},{y}");
            assert_eq!(plain.hit(x, y), styled.hit(x, y), "hit at {x},{y}");
        }
    }
}

#[test]
fn a_floated_letter_and_its_rest_answer_for_one_text_node() {
    let page = Page::new(DROP_CAP, "<p id=x>Hello world</p>");
    let text = first_text(&page.doc, "#x");
    let rect = |x, y, width, height| PhysicalRect {
        x,
        y,
        width,
        height,
    };
    assert_eq!(page.range(text, 0, 1), [rect(0.0, 0.0, 18.0, 30.0)]);
    assert_eq!(page.range(text, 1, 2), [rect(22.0, 0.0, 6.0, 10.0)]);
    assert_eq!(page.range(text, 0, 11).len(), 2);
    let (tree, scroll) = (page.engine.fragments(), page.engine.scroll());
    let bounds = query::text_node_rect(tree, text, scroll);
    assert_eq!(bounds, Some(rect(0.0, 0.0, 82.0, 30.0)));

    assert_eq!(page.hit(5.0, 25.0), Some(text), "letter below the line");
    assert_eq!(page.hit(30.0, 5.0), Some(text), "rest");
    assert_eq!(page.hit(20.0, 5.0), Some(node(&page.doc, "#x")), "padding");
    for (x, y, offset) in [
        (2.0, 5.0, 0),
        (17.0, 5.0, 1),
        (17.0, 25.0, 1),
        (23.0, 5.0, 1),
        (29.0, 5.0, 2),
    ] {
        assert_eq!(page.caret(x, y), Some((text, offset)), "caret at {x},{y}");
    }
}

#[test]
fn a_space_lost_after_a_floated_letter_still_counts() {
    let page = Page::new(DROP_CAP, "<p id=x>A long day</p>");
    let text = first_text(&page.doc, "#x");
    let start = page.range(text, 2, 3);
    assert_eq!(start.len(), 1);
    assert_eq!((start[0].x, start[0].width), (22.0, 6.0));
    assert_eq!(page.caret(23.0, 5.0), Some((text, 2)));
}

#[test]
fn capitalizing_treats_the_letter_as_part_of_its_word() {
    for (body, expected) in [("hello world", "ello World"), ("a day", " Day")] {
        let css = format!("#x{{text-transform:capitalize}}{RED}");
        let page = Page::new(&css, &format!("<p id=x>{body}</p>"));
        let runs = page.runs();
        let drawn: Vec<&str> = runs.iter().map(|(drawn, ..)| drawn.as_str()).collect();
        assert_eq!(drawn[0], body[..1].to_uppercase(), "{body}");
        assert_eq!(drawn[1..].concat(), expected, "{body}");
    }
}

#[test]
fn live_changes_match_a_fresh_page() {
    let css = "#x{width:80px}.a::first-letter{font-size:20px}\
            .b::first-letter{float:left;font-size:20px}.c::first-letter{font-size:30px}";
    let body = |class: &str, text: &str| {
        format!("<div><p id=x class='{class}'>{text}<b>one</b> two</p><p>three</p></div>")
    };
    let mut live = Page::new(css, &body("", "Hello wide world "));
    let paragraph = node(&live.doc, "#x");
    let text = first_text(&live.doc, "#x");
    for class in ["a", "c", "b", "a", "", "b"] {
        let name = LocalName::from("class");
        let doc = &mut live.doc;
        doc.set_attr(paragraph, name, NamespaceId::None, None, class);
        live.layout();
        let fresh = Page::new(css, &body(class, "Hello wide world "));
        assert_eq!(live.runs(), fresh.runs(), "class {class:?}");
        for value in ["\u{201c}Hi\u{201d} ", "", "  ", "Hello wide world "] {
            assert!(live.doc.set_text(text, value));
            live.layout();
            let fresh = Page::new(css, &body(class, value));
            assert_eq!(live.runs(), fresh.runs(), "class {class:?}, text {value:?}");
        }
    }
}
