// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Boxes for `::first-letter`. The DOM text node stays whole: its text box becomes one box per
//! piece, each with its offsets in the node, and the piece of the letter gets a box around it.

use std::ops::Range;

use style::selector_parser::PseudoElement;
use wave_dom::flat_tree::flat_parent;
use wave_dom::{Document, NodeId};
use wave_text::bidi_segment::{collapse_whitespace_into, WhiteSpaceMode};
use wave_text::first_letter::{find_first_letter, FirstLetter};

use super::{is_direct_inline_host, Builder};
use crate::box_tree::{is_inline_level_box, BoxKind, PseudoSource, StyleId, TextSlice};
use crate::style_extract::{extract_box_style, FloatSide, PositionKind};
use crate::BoxId;

/// A block container that still waits for its first letter. `line_start` and `inline_start` are
/// `child_stack` indices: of its line's first box, and of the inline box the search is inside.
#[derive(Clone, Copy)]
pub(super) struct Search {
    origin: NodeId,
    line_start: usize,
    inline_start: Option<usize>,
}

/// Boxes are built in document order, so the first letter of a line is the first text that
/// building meets, and one pending search is enough: an inner `::first-letter` hides an outer.
#[derive(Default)]
pub(super) struct FirstLetterState {
    has_rules: bool,
    search: Option<Search>,
    held_floats: Vec<(BoxId, usize)>,
}

impl FirstLetterState {
    pub(super) fn new(doc: &Document) -> Self {
        Self {
            has_rules: doc.may_have_pseudo_rules(&PseudoElement::FirstLetter),
            ..Self::default()
        }
    }

    pub(super) fn is_searching(&self) -> bool {
        self.search.is_some()
    }
}

/// What a box that was just built means to the search around it. `Aside` is out of flow, `Block`
/// may have held the first line, and `Atomic` put content on the line that has no letter.
pub(super) enum LetterScope {
    Unchanged,
    Inline { held_floats: usize },
    Aside(Option<Search>),
    Block(Option<Search>),
    Atomic,
}

impl Builder<'_> {
    pub(super) fn enter_letter_scope(
        &mut self,
        node: Option<NodeId>,
        kind: BoxKind,
        style: StyleId,
    ) -> LetterScope {
        if !self.first_letter.has_rules {
            return LetterScope::Unchanged;
        }
        let style = self.tree.style_by_id(style);
        let is_aside = style.float != FloatSide::None
            || matches!(style.position, PositionKind::Absolute | PositionKind::Fixed);
        let outer = self.first_letter.search;
        let line_start = self.child_stack.len();
        if kind == BoxKind::Inline && !is_aside {
            return self.enter_inline_letter_scope(node, line_start);
        }
        let is_block = kind == BoxKind::Block && !is_aside;
        let own = node.filter(|&node| {
            is_direct_inline_host(kind)
                && self
                    .doc
                    .probe_pseudo_style(node, PseudoElement::FirstLetter)
                    .is_some()
        });
        let origin = own.or_else(|| outer.filter(|_| is_block).map(|search| search.origin));
        self.first_letter.search = origin.map(|origin| Search {
            origin,
            line_start,
            inline_start: None,
        });
        if is_aside {
            LetterScope::Aside(outer)
        } else if is_block {
            LetterScope::Block(outer)
        } else {
            LetterScope::Atomic
        }
    }

    fn enter_inline_letter_scope(&mut self, node: Option<NodeId>, start: usize) -> LetterScope {
        let is_line_break = node
            .and_then(|node| self.doc.element(node))
            .is_some_and(|el| &*el.local_name == "br");
        if is_line_break {
            self.first_letter.search = None;
        }
        match &mut self.first_letter.search {
            Some(search) if search.inline_start.is_none() => {
                search.inline_start = Some(start);
                LetterScope::Inline {
                    held_floats: self.first_letter.held_floats.len(),
                }
            }
            _ => LetterScope::Unchanged,
        }
    }

    /// Like `enter_letter_scope`, for the box of a `::before` or `::after`. One that is empty and
    /// block-level, such as a clearfix table, leaves the first line to what follows it.
    pub(super) fn enter_generated_letter_scope(
        &mut self,
        kind: BoxKind,
        style: StyleId,
        content: &str,
    ) -> LetterScope {
        let display = self.tree.style_by_id(style).display;
        if content.trim().is_empty() && !is_inline_level_box(kind, display) {
            return LetterScope::Unchanged;
        }
        self.enter_letter_scope(None, kind, style)
    }

    pub(super) fn leave_letter_scope(&mut self, scope: LetterScope) {
        let state = &mut self.first_letter;
        match scope {
            LetterScope::Unchanged => {}
            LetterScope::Inline { held_floats } => {
                if let Some(search) = &mut state.search {
                    search.inline_start = None;
                }
                for (letter, index) in state.held_floats.drain(held_floats..) {
                    self.child_stack.insert(index, letter);
                }
            }
            LetterScope::Aside(outer) => state.search = outer,
            LetterScope::Block(outer) => state.search = state.search.and(outer),
            LetterScope::Atomic => state.search = None,
        }
    }

    /// Text that no letter can come from, because its box cannot be split, still takes the first
    /// line. The text after it must not pass for the start of that line.
    pub(super) fn abandon_letter_search(&mut self) {
        self.first_letter.search = None;
    }

    fn take_letter(&mut self, text: &str, style: StyleId) -> Option<(Search, Range<usize>)> {
        let search = self.first_letter.search?;
        let white_space = self.tree.style_by_id(style).white_space;
        let found = find_first_letter(text, white_space);
        if found != FirstLetter::Blank {
            self.first_letter.search = None;
        }
        match found {
            FirstLetter::Letter(range) => Some((search, range)),
            FirstLetter::Blank | FirstLetter::LineEnd => None,
        }
    }

    /// Allocate the letter's box, and return it with the style for the text box inside.
    /// `parent` is what the letter inherits from, if not from the element of the rule.
    fn alloc_letter(
        &mut self,
        origin: NodeId,
        parent: Option<(NodeId, Option<PseudoElement>)>,
    ) -> Option<(BoxId, StyleId)> {
        let source = PseudoSource {
            origin,
            pseudo: PseudoElement::FirstLetter,
            parent,
        };
        let style = extract_box_style(&*source.style(self.doc)?);
        let kind = if style.float == FloatSide::None {
            BoxKind::Inline
        } else {
            BoxKind::Block
        };
        let style = self.tree.push_style(style);
        let letter = self.tree.alloc_first_letter(kind, style, source);
        Some((letter, self.text_style_for(style)))
    }

    /// Put the letter's box on the line. A floated one goes before all of the line and outside
    /// its inline boxes, because a float among them would break them and the line apart.
    fn push_letter(&mut self, search: Search, letter: BoxId) {
        if self.box_kind(letter) == Some(BoxKind::Inline) {
            self.child_stack.push(letter);
            return;
        }
        let mut index = search.inline_start.unwrap_or(self.child_stack.len());
        while index > search.line_start {
            let previous = self.child_stack[index - 1];
            if self.box_is_oof(previous) || !self.is_inline_level_box(previous) {
                break;
            }
            index -= 1;
        }
        if search.inline_start.is_some() {
            self.first_letter.held_floats.push((letter, index));
        } else {
            self.child_stack.insert(index, letter);
        }
    }

    pub(super) fn split_first_letter(&mut self, node: NodeId, text: &str, style: StyleId) -> bool {
        let Some((search, range)) = self.take_letter(text, style) else {
            return false;
        };
        let parent = flat_parent(self.doc, node).filter(|&parent| parent != search.origin);
        let parent = parent.map(|parent| (parent, None));
        let Some((letter, letter_style)) = self.alloc_letter(search.origin, parent) else {
            return false;
        };
        let white_space = self.tree.style_by_id(style).white_space;
        if range.start > 0 {
            let slice = text_slice(text, 0..range.start, white_space);
            let space = self.tree.alloc_text_slice(node, style, slice);
            self.child_stack.push(space);
        }
        let slice = text_slice(text, range.clone(), white_space);
        let letter_text = self.tree.alloc_text_slice(node, letter_style, slice);
        self.tree.append_child(letter, letter_text);
        self.push_letter(search, letter);
        if range.end < text.len() {
            let slice = text_slice(text, range.end..text.len(), white_space);
            let rest = self.tree.alloc_text_slice(node, style, slice);
            self.child_stack.push(rest);
        }
        true
    }

    /// Give `pseudo_box` its text, split like DOM text if the first letter is in it. Generated
    /// text has no offsets to keep, so its pieces are texts of their own.
    pub(super) fn append_generated_text(
        &mut self,
        pseudo_box: BoxId,
        content: String,
        style: StyleId,
        source: (NodeId, PseudoElement),
    ) {
        let parent = Some((source.0, Some(source.1)));
        let split = self
            .take_letter(&content, style)
            .and_then(|(search, range)| {
                let (letter, letter_style) = self.alloc_letter(search.origin, parent)?;
                Some((search, range, letter, letter_style))
            });
        let Some((search, range, letter, letter_style)) = split else {
            let text = self.tree.alloc_synthetic_text(content, style);
            self.tree.append_child(pseudo_box, text);
            return;
        };
        let mark = self.child_stack.len();
        let letter_text = content[range.clone()].to_string();
        let letter_text = self.tree.alloc_synthetic_text(letter_text, letter_style);
        self.tree.append_child(letter, letter_text);
        if range.start > 0 {
            let space = content[..range.start].to_string();
            let space = self.tree.alloc_synthetic_text(space, style);
            self.child_stack.push(space);
        }
        self.push_letter(search, letter);
        if range.end < content.len() {
            let rest = content[range.end..].to_string();
            let rest = self.tree.alloc_synthetic_text(rest, style);
            self.child_stack.push(rest);
        }
        if let Some((kind, own_style)) = self.tree.get(pseudo_box).map(|b| (b.kind, b.style_id)) {
            self.normalize_children(kind, mark, own_style);
        }
        for index in mark..self.child_stack.len() {
            self.tree.append_child(pseudo_box, self.child_stack[index]);
        }
        self.child_stack.truncate(mark);
    }
}

fn text_slice(text: &str, range: Range<usize>, white_space: WhiteSpaceMode) -> TextSlice {
    let mut before = String::new();
    collapse_whitespace_into(&text[..range.start], white_space, true, &mut before, None);
    let offset = |value: usize| u32::try_from(value).unwrap_or(u32::MAX);
    TextSlice {
        start: offset(range.start),
        end: offset(range.end),
        collapsed_start: offset(before.len()),
        continues_word: before.ends_with(char::is_alphanumeric),
    }
}

#[cfg(test)]
mod tests {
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
            let (tree, scroll) = (self.engine.fragments(), self.engine.scroll());
            query::text_range_rects(tree, text, start, end, scroll)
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
}
