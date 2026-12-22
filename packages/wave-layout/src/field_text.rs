// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The text of an `<input>` or a `<textarea>`. Clicks, the caret, the selection and paint all read
//! the same lines, because a typed letter goes where the caret is and not where a guess put it.

use std::ops::Range;
use std::rc::Rc;

use style::values::computed::UnicodeBidi;
use wave_dom::element::{CaretHint, FormControlState};
use wave_dom::{Document, NodeId};
use wave_text::bidi_segment::{utf8_to_utf16_offset, OverflowWrap, WhiteSpaceMode};

use crate::box_builder::inline_text_style_id;
use crate::box_tree::{BoxTree, StyleId};
use crate::context::{ConstraintSpace, ExclusionSpace};
use crate::fc::inline::{computed_unicode_bidi, layout_inline, node_language};
use crate::fc::LayoutCtx;
use crate::fragment::{Fragment, FragmentTree, LayoutCache, LineBox};
use crate::geometry::{Direction, PhysicalPoint, PhysicalRect, PhysicalSize, WritingMode};
use crate::query::{fragment_to_viewport, mat_apply, mat_invert, rect, Run};
use crate::round_grid::LAYOUT_UNIT;
use crate::style_extract::{BoxStyle, DisplayMode};
use crate::{FragmentId, LayoutEngine};

mod moves;
#[cfg(test)]
mod tests;

pub use moves::{Caret, Step, Unit, Way};

const PASSWORD_LETTER: char = '*';

/// How much of its own height a textarea goes on by for a page key. The rest still shows where the
/// caret was.
const PAGE_SHARE: f32 = 0.875;

/// How wide the caret is. The view of a long line also has to have room for it after the last
/// letter.
pub const CARET_WIDTH: f32 = 1.0;

#[derive(Clone, Copy)]
struct Content<'a> {
    value: &'a str,
    placeholder: &'a str,
    selection: (usize, usize),
    is_password: bool,
    is_multiline: bool,
}

impl<'a> Content<'a> {
    fn of(state: &'a FormControlState) -> Option<Self> {
        match state {
            FormControlState::TextInput {
                value,
                placeholder,
                is_password,
                selection,
                ..
            } => Some(Self {
                value,
                placeholder,
                selection: *selection,
                is_password: *is_password,
                is_multiline: false,
            }),
            FormControlState::TextArea {
                value,
                placeholder,
                selection,
                ..
            } => Some(Self {
                value,
                placeholder,
                selection: *selection,
                is_password: false,
                is_multiline: true,
            }),
            _ => None,
        }
    }

    /// The characters of the value that a page can read. The attribute behind an untouched input
    /// can still have the line breaks that its value may not have.
    fn letters(&self, text: &'a str) -> impl Iterator<Item = char> + 'a {
        let is_multiline = self.is_multiline;
        let is_break = |ch: char| matches!(ch, '\n' | '\r');
        text.chars()
            .filter(move |&ch| is_multiline || !is_break(ch))
    }

    fn shown(&self, text: &'a str) -> String {
        let letters = self.letters(text);
        if self.is_password {
            letters.map(|_| PASSWORD_LETTER).collect()
        } else {
            letters.collect()
        }
    }
}

fn read<T>(doc: &Document, node: NodeId, read: impl FnOnce(Content<'_>) -> T) -> Option<T> {
    let untouched;
    let state = match doc.form_control_state(node) {
        Some(state) => state,
        None => {
            untouched = doc.default_form_control_state(node)?;
            &untouched
        }
    };
    Content::of(state).map(read)
}

/// Everything that the lines of a field depend on besides the fonts, which make every layout start
/// over. A new selection dirties the field too, and must not cost a long text its lines.
#[derive(Debug, PartialEq)]
struct Key {
    text: String,
    placeholder: Option<String>,
    is_password: bool,
    is_multiline: bool,
    style: u64,
    width: u32,
    bidi: UnicodeBidi,
    language: Option<String>,
}

impl Key {
    fn of(doc: &Document, node: NodeId, style: &BoxStyle, width: f32) -> Option<Self> {
        read(doc, node, |content| {
            let text = content.shown(content.value);
            let placeholder: String = content.letters(content.placeholder).collect();
            let has_placeholder = text.is_empty() && !placeholder.is_empty();
            Self {
                text,
                placeholder: has_placeholder.then_some(placeholder),
                is_password: content.is_password,
                is_multiline: content.is_multiline,
                style: style.hash64(),
                width: width.to_bits(),
                bidi: computed_unicode_bidi(Some(doc), Some(node)),
                language: node_language(Some(doc), Some(node)).map(str::to_owned),
            }
        })
    }
}

#[derive(Debug)]
struct Lines {
    tree: FragmentTree,
    root: FragmentId,
}

impl Lines {
    /// Lay out `text` as an ordinary text box. It ends in a line break of its own, so that an empty
    /// value and an empty last line have a line for the caret.
    fn new(ctx: &mut LayoutCtx<'_>, node: NodeId, style: &BoxStyle, key: &Key, text: &str) -> Self {
        let mut boxes = BoxTree::new();
        let style = text_style(&mut boxes, style, key.is_multiline);
        let text_box = boxes.alloc_synthetic_text(format!("{text}\n"), style);
        if let Some(text_box) = boxes.get_mut(text_box) {
            text_box.node_id = Some(node);
        }
        let width = f32::from_bits(key.width);
        let direction = boxes.style_by_id(style).direction;
        let mode = WritingMode::HorizontalTb;
        let mut space = ConstraintSpace::for_viewport(width, width, mode, direction, false);
        space.used_inline = Some(width);
        let (mut tree, mut cache) = (FragmentTree::new(), LayoutCache::new());
        let root = {
            let mut ctx = LayoutCtx::new(ctx.doc, &boxes, ctx.text, &mut tree, &mut cache);
            layout_inline(&mut ctx, text_box, &space, &mut ExclusionSpace::new())
        };
        Self { tree, root }
    }

    fn all(&self) -> &[LineBox] {
        let root = self.tree.get(self.root);
        root.map_or(&[], |root| self.tree.lines_for(root))
    }

    fn runs<'a>(&'a self, line: &LineBox) -> impl Iterator<Item = Run<'a>> + 'a {
        let items = self.tree.line_items(line).iter();
        items.filter_map(move |item| Run::new(&self.tree, item))
    }

    fn start(&self, line: &LineBox) -> usize {
        let starts = self.runs(line).map(|run| run.source.start);
        starts.min().unwrap_or(0)
    }
}

/// Text in a field can be edited, so none of its white space collapses. The box of a control does
/// not turn in a vertical writing mode, so its text does not either.
fn text_style(boxes: &mut BoxTree, style: &BoxStyle, is_multiline: bool) -> StyleId {
    let mut style = style.clone();
    style.display = DisplayMode::InlineBlock;
    style.writing_mode = WritingMode::HorizontalTb;
    style.line_clamp = None;
    if !is_multiline {
        style.overflow_wrap = OverflowWrap::Normal;
    }
    style.white_space = match style.white_space {
        mode if !is_multiline || !mode.allows_wrap() => WhiteSpaceMode::Pre,
        WhiteSpaceMode::BreakSpaces => WhiteSpaceMode::BreakSpaces,
        _ => WhiteSpaceMode::PreWrap,
    };
    let style = boxes.push_style(style);
    inline_text_style_id(boxes, style)
}

/// The laid out text of one field. Offsets count the bytes of the text that shows, and places
/// count from where that text starts.
#[derive(Debug)]
pub struct FieldText {
    key: Key,
    value: Lines,
    placeholder: Option<Lines>,
    is_rtl: bool,
    left: f32,
    right: f32,
    height: f32,
}

/// Lay out the text of a text field in a content box of the given width, or take it from the last
/// layout if it is the same. Other nodes have none.
pub(crate) fn layout_field_text(
    ctx: &mut LayoutCtx<'_>,
    node: NodeId,
    style: &BoxStyle,
    width: f32,
) -> Option<Rc<FieldText>> {
    let key = Key::of(ctx.doc?, node, style, width)?;
    let last = ctx.prev_fragments.and_then(|tree| tree.field_of(node));
    if let Some((_, last)) = last.filter(|(_, last)| last.key == key) {
        return Some(Rc::clone(last));
    }
    let value = Lines::new(ctx, node, style, &key, &key.text);
    let placeholder = key.placeholder.as_deref();
    let placeholder = placeholder.map(|text| Lines::new(ctx, node, style, &key, text));
    let (mut left, mut right) = (0.0_f32, 0.0_f32);
    for run in value.all().iter().flat_map(|line| value.runs(line)) {
        left = left.min(run.x);
        right = right.max(run.x + run.width);
    }
    // Only spaces at the end of a line can reach out of a field that breaks its words. They do not
    // make it scroll, and neither does a rounding error at the edge that the text is aligned to.
    let breaks_words = key.is_multiline
        && style.white_space.allows_wrap()
        && style.overflow_wrap != OverflowWrap::Normal;
    if breaks_words || right - width < LAYOUT_UNIT.0 {
        right = right.min(width);
    }
    if left > -LAYOUT_UNIT.0 {
        left = 0.0;
    }
    let last_line = value.all().last().map(|line| line.rect);
    let height = last_line.map_or(0.0, |rect| rect.y + rect.height);
    Some(Rc::new(FieldText {
        is_rtl: style.direction == Direction::Rtl,
        left,
        right,
        height,
        value,
        placeholder,
        key,
    }))
}

impl FieldText {
    pub fn is_multiline(&self) -> bool {
        self.key.is_multiline
    }

    pub fn shows_placeholder(&self) -> bool {
        self.placeholder.is_some()
    }

    /// The lines to paint and the tree that has their glyphs. While a field shows its placeholder,
    /// the caret still goes where the empty value is.
    pub fn shown_lines(&self) -> (&FragmentTree, &[LineBox]) {
        let lines = self.placeholder.as_ref().unwrap_or(&self.value);
        (&lines.tree, lines.all())
    }

    pub(crate) fn size(&self) -> PhysicalSize {
        PhysicalSize {
            width: self.right - self.left,
            height: self.height,
        }
    }

    /// Where the text starts in the border box of its field. A single line is in the middle, also
    /// if it is higher than the field and loses as much at the top as at the bottom.
    pub fn origin(
        &self,
        tree: &FragmentTree,
        field: &Fragment,
        scroll: PhysicalPoint,
    ) -> PhysicalPoint {
        let view = field.content_rect(tree);
        let scroll = self.keep_in_range(scroll, view);
        let top = if self.is_multiline() {
            0.0
        } else {
            (view.height - self.height) * 0.5
        };
        PhysicalPoint {
            x: view.x - field.border_rect.x - scroll.x,
            y: view.y - field.border_rect.y + top - scroll.y,
        }
    }

    /// The nearest offset to `scroll` that the text can scroll to. A script can shorten the value
    /// of a field that is scrolled to the end of a long one.
    fn keep_in_range(&self, scroll: PhysicalPoint, view: PhysicalRect) -> PhysicalPoint {
        let end = if self.right > view.width {
            self.right + CARET_WIDTH - view.width
        } else {
            0.0
        };
        let bottom = if self.is_multiline() {
            (self.height - view.height).max(0.0)
        } else {
            0.0
        };
        PhysicalPoint {
            x: scroll.x.clamp(self.left, end),
            y: scroll.y.clamp(0.0, bottom),
        }
    }

    fn line_of(&self, caret: Caret) -> usize {
        let lines = self.value.all();
        let before = lines.partition_point(|line| self.value.start(line) < caret.offset);
        let starts_line =
            lines.get(before).map(|line| self.value.start(line)) == Some(caret.offset);
        if starts_line && !caret.hint.ends_line {
            before
        } else {
            before.saturating_sub(1)
        }
    }

    /// The place of the caret, as high as its line and without a width.
    /// It is what paint draws and what the field scrolls to.
    pub fn caret_rect(&self, caret: Caret) -> PhysicalRect {
        let Some(line) = self.value.all().get(self.line_of(caret)) else {
            return PhysicalRect::default();
        };
        let offset = caret.offset;
        // No run has a direction mark in it, so the caret goes to the next letter in the text.
        // There is none after a mark that ends the line.
        let after = self.value.runs(line).filter(|run| run.source.end > offset);
        let run = after.min_by_key(|run| run.source.start);
        let run = run.or_else(|| self.value.runs(line).max_by_key(|run| run.source.end));
        let x = run.map_or(0.0, |run| {
            run.x + run.position(&self.key.text, offset, false)
        });
        rect(x, line.rect.y, 0.0, line.rect.height)
    }

    /// The end of the selection that stays when the user extends it, and the caret at the other.
    /// Both are at one offset if nothing is selected.
    pub fn selection(&self, doc: &Document, node: NodeId) -> (usize, Caret) {
        let ends = read(doc, node, |content| {
            let (value, selection) = (content.value, content.selection);
            let shown = |end: usize| content.shown(value.get(..end).unwrap_or(value)).len();
            (shown(selection.0), shown(selection.1))
        });
        let (anchor, offset) = ends.unwrap_or_default();
        let hint = doc.caret_hint(node);
        (anchor, Caret { offset, hint })
    }

    /// The boxes around the letters in `range`, each as high as its line. Text in two directions
    /// has several on one line.
    pub fn letter_rects(&self, range: &Range<usize>) -> Vec<PhysicalRect> {
        let first = self.line_of(range.start.into());
        let lines = self.value.all().iter().skip(first);
        let lines = lines.take_while(|line| self.value.start(line) < range.end);
        let runs = lines.flat_map(|line| self.value.runs(line).map(move |run| (line.rect, run)));
        let rects = runs.map(|(line, run)| {
            let start = range.start.max(run.source.start);
            let part = start..range.end.min(run.source.end).max(start);
            let (x, width) = run.extent(&self.key.text, &part);
            rect(run.x + x, line.y, width, line.height)
        });
        rects.filter(|rect| rect.width > 0.0).collect()
    }

    fn value_offset(&self, doc: &Document, node: NodeId, offset: usize) -> Option<usize> {
        read(doc, node, |content| {
            if content.is_password {
                let hidden = content.letters(content.value).take(offset);
                hidden.map(char::len_utf16).sum()
            } else {
                utf8_to_utf16_offset(&self.key.text, offset)
            }
        })
    }
}

/// Scroll a view of `size` from `scroll` as little as it takes to show what starts at `start`.
/// If it does not fit, its end shows.
fn scroll_to_show(scroll: f32, start: f32, length: f32, size: f32) -> f32 {
    scroll.min(start).max(start + length - size)
}

impl LayoutEngine {
    /// The UTF-16 offset in the value of the text field `node` for a click at a viewport point.
    /// Other nodes have none.
    pub fn field_offset_at(
        &self,
        doc: &Document,
        node: NodeId,
        point: PhysicalPoint,
    ) -> Option<usize> {
        let clicked = self.field_range_at(doc, node, point, Unit::Letter)?;
        Some(clicked.0.end)
    }

    /// What a click at a viewport point selects in the text field `node`, in UTF-16 units. For
    /// letters that is an empty range, where the caret goes.
    pub fn field_range_at(
        &self,
        doc: &Document,
        node: NodeId,
        point: PhysicalPoint,
        unit: Unit,
    ) -> Option<(Range<usize>, CaretHint)> {
        let (id, text) = self.fragments.field_of(node)?;
        let to_viewport = fragment_to_viewport(&self.fragments, id, Some(&self.scroll))?;
        let (x, y) = mat_apply(mat_invert(to_viewport)?, point.x, point.y);
        let field = self.fragments.get(id)?;
        let origin = text.origin(&self.fragments, field, self.scroll.get(id));
        let point = PhysicalPoint {
            x: x - origin.x,
            y: y - origin.y,
        };
        let (range, hint) = text.range_at(point, unit);
        let start = text.value_offset(doc, node, range.start)?;
        let end = text.value_offset(doc, node, range.end)?;
        Some((start..end, hint))
    }

    /// Where a key moves the caret of the text field `node`, in UTF-16 units.
    /// The keys that delete a word or a line take the text up to there.
    pub fn moved_field_caret(
        &self,
        doc: &Document,
        node: NodeId,
        step: Step,
    ) -> Option<(usize, CaretHint)> {
        let (id, text) = self.fragments.field_of(node)?;
        let view = self.fragments.get(id)?.padding_rect(&self.fragments);
        let caret = text.moved(text.selection(doc, node), step, view.height * PAGE_SHARE);
        let offset = text.value_offset(doc, node, caret.offset)?;
        Some((offset, caret.hint))
    }

    /// Scroll the text field `node` to its caret, and return whether it moved. Only the user and
    /// the focus do this, as a page that sets a value does not expect it to scroll.
    pub fn reveal_caret(&mut self, doc: &Document, node: NodeId) -> bool {
        let Some((id, scroll)) = self.scroll_for_caret(doc, node) else {
            return false;
        };
        let is_moved = self.scroll.get(id) != scroll;
        if is_moved {
            self.scroll.set(id, scroll);
        }
        is_moved
    }

    fn scroll_for_caret(
        &self,
        doc: &Document,
        node: NodeId,
    ) -> Option<(FragmentId, PhysicalPoint)> {
        let (id, text) = self.fragments.field_of(node)?;
        let view = self.fragments.get(id)?.content_rect(&self.fragments);
        let caret = text.caret_rect(text.selection(doc, node).1);
        let scroll = self.scroll.get(id);
        let scroll = PhysicalPoint {
            x: scroll_to_show(scroll.x, caret.x, CARET_WIDTH, view.width),
            y: scroll_to_show(scroll.y, caret.y, caret.height, view.height),
        };
        Some((id, text.keep_in_range(scroll, view)))
    }

    /// Show the start of a single-line field again, and return whether it was scrolled. Its view
    /// follows the caret only while it has the focus.
    pub fn rewind_field(&mut self, node: NodeId) -> bool {
        let Some((id, text)) = self.fragments.field_of(node) else {
            return false;
        };
        let start = PhysicalPoint::default();
        if text.is_multiline() || self.scroll.get(id) == start {
            return false;
        }
        self.scroll.set(id, start);
        true
    }
}
