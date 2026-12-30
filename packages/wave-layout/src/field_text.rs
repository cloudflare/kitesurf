// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The text of an `<input>` or a `<textarea>`. Clicks, the caret, the selection and paint all read
//! the same lines, because a typed letter goes where the caret is and not where a guess put it.

use std::borrow::Cow;
use std::ops::Range;
use std::rc::Rc;

use wave_dom::element::{CaretHint, FormControlState};
use wave_dom::{Document, NodeId};
use wave_text::bidi_segment::{
    utf16_to_utf8_offset, utf8_to_utf16_offset, OverflowWrap, WhiteSpaceMode,
};
use wave_text::TextContext;

use crate::box_builder::inline_text_style_id;
use crate::box_tree::{BoxTree, StyleId};
use crate::fc::inline::node_language;
use crate::fragment::{Fragment, FragmentTree};
use crate::geometry::{Direction, PhysicalPoint, PhysicalRect, PhysicalSize, WritingMode};
use crate::query::{fragment_to_viewport, mat_apply, mat_invert, rect, transform_local_rect};
use crate::round_grid::LAYOUT_UNIT;
use crate::style_extract::{BoxStyle, DisplayMode, LengthPct, OverflowMode};
use crate::{FragmentId, LayoutEngine};

mod moves;
mod paragraphs;
#[cfg(test)]
mod tests;

pub use moves::{Caret, Step, Unit, Way};
pub use paragraphs::FieldLine;
use paragraphs::{Paragraphs, Shaper};

const PASSWORD_LETTER: char = '\u{2022}';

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

    /// The part of `text` that a page can read. The attribute behind an untouched input can still
    /// have the line breaks that its value may not have.
    fn readable(&self, text: &'a str) -> Cow<'a, str> {
        if self.is_multiline || !text.contains(is_break) {
            return Cow::Borrowed(text);
        }
        text.chars().filter(|&ch| !is_break(ch)).collect()
    }

    fn shown(&self, text: &'a str) -> Cow<'a, str> {
        let readable = self.readable(text);
        if !self.is_password {
            return readable;
        }
        let count = readable.chars().count();
        let mut shown = String::with_capacity(count * PASSWORD_LETTER.len_utf8());
        shown.extend(std::iter::repeat(PASSWORD_LETTER).take(count));
        Cow::Owned(shown)
    }
}

fn is_break(ch: char) -> bool {
    matches!(ch, '\n' | '\r')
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

/// Everything that the lines of a field depend on besides its text and the fonts, which make every
/// layout start over.
#[derive(Clone, Debug, PartialEq)]
struct Look {
    style: u64,
    width: u32,
    bidi: &'static str,
    is_password: bool,
    is_multiline: bool,
    language: Option<Box<str>>,
}

/// The styles of the first paragraph and of all others, which are not indented. No white space
/// collapses, as it can be edited, and the text turns in no writing mode, as its box does not.
fn text_styles(boxes: &mut BoxTree, style: &BoxStyle, is_multiline: bool) -> [StyleId; 2] {
    let mut style = style.clone();
    style.display = DisplayMode::InlineBlock;
    style.writing_mode = WritingMode::HorizontalTb;
    style.set_rare(|rare| rare.line_clamp = None);
    if !is_multiline {
        style.overflow_wrap = OverflowWrap::Normal;
    }
    style.white_space = match style.white_space {
        mode if !is_multiline || !mode.allows_wrap() => WhiteSpaceMode::Pre,
        WhiteSpaceMode::BreakSpaces => WhiteSpaceMode::BreakSpaces,
        _ => WhiteSpaceMode::PreWrap,
    };
    let mut rest = style.clone();
    rest.set_rare(|rare| rare.text_indent = LengthPct::Px(0.0));
    [style, rest].map(|style| {
        let style = boxes.push_style(style);
        inline_text_style_id(boxes, style)
    })
}

fn sand_unicode_bidi(doc: &Document, node: NodeId) -> &'static str {
    let Some(style) = doc.style_id(node) else {
        return "normal";
    };
    let styles = doc.styles();
    crate::sand_style::box_inputs::unicode_bidi(&styles.pool, style)
}

/// A text field to lay out, with the size of its content box.
/// Only a layout of the page changes the box, and a new text never does.
#[derive(Clone, Copy)]
pub(crate) struct Field<'a> {
    pub(crate) doc: &'a Document,
    pub(crate) node: NodeId,
    pub(crate) style: &'a BoxStyle,
    pub(crate) width: f32,
    pub(crate) height: f32,
}

impl<'a> Field<'a> {
    /// Lay out the text of the field, or take what is the same from its last layout. A field that
    /// was not scrolled since then is still where it was. Other nodes have no text.
    pub(crate) fn lay_out(
        self,
        text: &mut TextContext,
        last: Option<&Rc<FieldText>>,
        scroll: Option<f32>,
    ) -> Option<Rc<FieldText>> {
        let top = scroll.or_else(|| last.map(|last| last.top)).unwrap_or(0.0);
        read(self.doc, self.node, |content| {
            self.lay_out_content(content, text, last, top)
        })
    }

    fn lay_out_content(
        self,
        content: Content<'_>,
        text: &mut TextContext,
        last: Option<&Rc<FieldText>>,
        top: f32,
    ) -> Rc<FieldText> {
        let (doc, node) = (Some(self.doc), Some(self.node));
        let style = self.style.hash64();
        let width = self.width.to_bits();
        let bidi = sand_unicode_bidi(self.doc, self.node);
        let language = node_language(doc, node);
        let value = content.shown(content.value);
        let placeholder = if value.is_empty() {
            let text = content.readable(content.placeholder);
            (!text.is_empty()).then_some(text)
        } else {
            None
        };
        let last = last.filter(|last| {
            let look = &last.look;
            look.is_password == content.is_password
                && look.is_multiline == content.is_multiline
                && look.style == style
                && look.width == width
                && look.bidi == bidi
                && look.language.as_deref() == language
        });
        if let Some(last) = last {
            let old = last.placeholder.as_ref().map(Paragraphs::text);
            if last.value.text() == value && old == placeholder.as_deref() {
                return Rc::clone(last);
            }
        }
        let look = Look {
            style,
            width,
            bidi,
            is_password: content.is_password,
            is_multiline: content.is_multiline,
            language: language.map(Box::<str>::from),
        };
        let mut shaper = Shaper::new(self, &look, text);
        let view = top..top + self.height;
        let old = last.map(|last| &last.value);
        let value = Paragraphs::new(value, old, &mut shaper, &view);
        let start = 0.0..self.height;
        let placeholder = placeholder.map(|text| Paragraphs::new(text, None, &mut shaper, &start));
        let (left, right) = self.sides_of(&value, look.is_multiline);
        Rc::new(FieldText {
            is_rtl: self.style.direction == Direction::Rtl,
            left,
            right,
            top,
            look,
            value,
            placeholder,
        })
    }

    /// Only spaces at the end of a line can reach out of a field that breaks its words. They do
    /// not make it scroll, and neither does a rounding error at the edge that the text is at.
    fn sides_of(self, text: &Paragraphs, is_multiline: bool) -> (f32, f32) {
        let (left, right) = text.sides();
        let breaks_words = is_multiline
            && self.style.white_space.allows_wrap()
            && self.style.overflow_wrap != OverflowWrap::Normal;
        let is_inside = breaks_words || right - self.width < LAYOUT_UNIT.0;
        let right = if is_inside {
            right.min(self.width)
        } else {
            right
        };
        let left = if left > -LAYOUT_UNIT.0 { 0.0 } else { left };
        (left, right)
    }
}

/// The laid out text of one field. Offsets count the bytes of the text that shows, and places
/// count from where that text starts.
#[derive(Clone, Debug)]
pub struct FieldText {
    look: Look,
    value: Paragraphs,
    placeholder: Option<Paragraphs>,
    is_rtl: bool,
    left: f32,
    right: f32,
    /// How far down it was scrolled when its lines were last looked at.
    /// A layout of the page does not know the scroll offset.
    top: f32,
}

impl FieldText {
    pub fn is_multiline(&self) -> bool {
        self.look.is_multiline
    }

    pub fn shows_placeholder(&self) -> bool {
        self.placeholder.is_some()
    }

    /// How far the text that shows reaches to the right, and how high all of its lines are.
    pub(crate) fn shown_size(&self) -> PhysicalSize {
        let shown = self.placeholder.as_ref().unwrap_or(&self.value);
        PhysicalSize {
            width: shown.sides().1,
            height: shown.height(),
        }
    }

    /// The lines to paint in some rows of the text. While a field shows its placeholder, the caret
    /// still goes where the empty value is.
    pub fn shown_lines(&self, rows: Range<f32>) -> impl Iterator<Item = FieldLine<'_>> {
        self.placeholder
            .as_ref()
            .unwrap_or(&self.value)
            .lines_in(rows)
    }

    /// The size of what a field scrolls, for a border box of `size` with a content box of `height`
    /// and a bottom border of `below`.
    pub(crate) fn scroll_size(&self, size: PhysicalSize, height: f32, below: f32) -> PhysicalSize {
        let width = f32::from_bits(self.look.width);
        let right = (self.right - self.left - width).max(0.0);
        // The scroll size of a box ends above its bottom border. A page that makes a textarea as
        // high as its text reads it, and would add the border to the height each time.
        let bottom = if self.is_multiline() {
            (self.value.height() - height - below).max(0.0)
        } else {
            0.0
        };
        PhysicalSize {
            width: size.width + right,
            height: size.height + bottom,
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
            (view.height - self.value.height()) * 0.5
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
            (self.value.height() - view.height).max(0.0)
        } else {
            0.0
        };
        PhysicalPoint {
            x: scroll.x.clamp(self.left, end),
            y: scroll.y.clamp(0.0, bottom),
        }
    }

    fn line_of(&self, caret: Caret) -> Option<FieldLine<'_>> {
        self.value.line(self.place_of(caret))
    }

    /// The place of the caret, as high as its line and without a width.
    /// It is what paint draws and what the field scrolls to.
    pub fn caret_rect(&self, caret: Caret) -> PhysicalRect {
        let Some(line) = self.line_of(caret) else {
            return PhysicalRect::default();
        };
        let offset = caret.offset - line.base;
        // No run has a direction mark in it, so the caret goes to the next letter in the text.
        // There is none after a mark that ends the line.
        let after = line.runs().filter(|run| run.source.end > offset);
        let run = after.min_by_key(|run| run.source.start);
        let run = run.or_else(|| line.runs().max_by_key(|run| run.source.end));
        let x = run.map_or(0.0, |run| run.x + run.position(line.text, offset, false));
        rect(x, line.top, 0.0, line.height())
    }

    /// The end of the selection that stays when the user extends it, and the caret at the other.
    /// Both are at one offset if nothing is selected.
    pub fn selection(&self, doc: &Document, node: NodeId) -> (usize, Caret) {
        let ends = read(doc, node, |content| {
            let (value, selection) = (content.value, content.selection);
            let shown = |end: usize| {
                let before = value.get(..end).unwrap_or(value);
                if content.is_multiline {
                    before.len()
                } else {
                    content.shown(before).len()
                }
            };
            (shown(selection.0), shown(selection.1))
        });
        let (anchor, offset) = ends.unwrap_or_default();
        let hint = doc.caret_hint(node);
        (anchor, Caret { offset, hint })
    }

    /// The boxes around the letters in `range` that are in some rows of the text, each as high as
    /// its line. Text in two directions has several on one line.
    pub fn letter_rects(&self, range: &Range<usize>, rows: Range<f32>) -> Vec<PhysicalRect> {
        let mut rects = Vec::new();
        for line in self.value.lines_in(rows) {
            let Range { start, end } = line.own_range(range);
            for run in line.runs() {
                let part = start.max(run.source.start)..end.min(run.source.end);
                if part.is_empty() {
                    continue;
                }
                let (x, width) = run.extent(line.text, &part);
                rects.push(rect(run.x + x, line.top, width, line.height()));
            }
        }
        rects.retain(|rect| rect.width > 0.0);
        rects
    }

    fn value_offset(&self, doc: &Document, node: NodeId, offset: usize) -> Option<usize> {
        read(doc, node, |content| {
            if content.is_password {
                let readable = content.readable(content.value);
                let letters = offset / PASSWORD_LETTER.len_utf8();
                readable.chars().take(letters).map(char::len_utf16).sum()
            } else {
                utf8_to_utf16_offset(self.value.text(), offset)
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
    /// Lay out the text of the controls that changed since the last layout, and return those that
    /// are on the page. Their boxes stay, so nothing else on the page can tell.
    pub fn lay_out_changed_fields(
        &mut self,
        doc: &mut Document,
        text: &mut TextContext,
    ) -> Vec<NodeId> {
        let mut changed = doc.take_changed_fields();
        changed.retain(|&node| self.lay_out_field(doc, text, node));
        changed
    }

    fn lay_out_field(&mut self, doc: &Document, text: &mut TextContext, node: NodeId) -> bool {
        let Some(&id) = self.fragments.fragments_for_node(node).first() else {
            return false;
        };
        self.lay_out_field_text(doc, text, node, id);
        true
    }

    fn lay_out_field_text(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        node: NodeId,
        id: FragmentId,
    ) -> Option<()> {
        let last = self.fragments.field_text(id)?;
        let fragment = *self.fragments.get(id)?;
        let content = self.unrounded_content_size(id)?;
        let field = Field {
            doc,
            node,
            style: self.boxes.style(fragment.box_id)?,
            // The same width as before, to the last bit.
            // With another one, all of the text would be shaped again.
            width: f32::from_bits(last.look.width),
            height: content.height,
        };
        let new = field.lay_out(text, Some(last), Some(self.scroll.get(id).y))?;
        if Rc::ptr_eq(last, &new) {
            return None;
        }
        let edges = self.round_backup.unrounded_edges(id);
        let border = edges.map_or_else(|| fragment.border(&self.fragments), |edges| edges.0);
        let shown = fragment.border_rect;
        let rect = self
            .round_backup
            .unrounded_rect(&self.fragments, id)
            .unwrap_or(shown);
        let size = PhysicalSize {
            width: rect.width,
            height: rect.height,
        };
        let scroll = new.scroll_size(size, content.height, border.bottom);
        let is_over = scroll != size;
        let scroll = if is_over {
            scroll
        } else {
            PhysicalSize {
                width: shown.width,
                height: shown.height,
            }
        };
        self.fragments.set_field_text(id, new);
        self.fragments.set_scroll_overflow(id, scroll);
        self.fragments.get_mut(id)?.set_clips_overflow(is_over);
        Some(())
    }

    /// Shape what a scroll brought into the view of a textarea. Each frame needs this first, as
    /// scrolling lays nothing out.
    pub fn shape_visible_fields(&mut self, doc: &Document, text: &mut TextContext) {
        let tree = &self.fragments;
        let is_bare = |id: &FragmentId| {
            let (field, rows) = (tree.field_text(*id), self.visible_rows(*id));
            field
                .zip(rows)
                .is_some_and(|(field, rows)| !field.value.are_shaped_in(&rows))
        };
        let bare: Vec<FragmentId> = tree.textareas().filter(is_bare).collect();
        for id in bare {
            if let Some(rows) = self.visible_rows(id) {
                self.shape_field(doc, text, id, &rows);
            }
        }
    }

    /// The rows of the text that a field shows where it is scrolled to. Its padding shows some
    /// more of them than its content box.
    fn visible_rows(&self, id: FragmentId) -> Option<Range<f32>> {
        let field = self.fragments.get(id)?;
        let text = self.fragments.field_text(id)?;
        let origin = text.origin(&self.fragments, field, self.scroll.get(id));
        let padding = field.padding_rect(&self.fragments);
        let top = padding.y - field.border_rect.y - origin.y;
        Some(top..top + padding.height)
    }

    /// Give the paragraphs of a field in `rows` their lines. A long text has them only near what is
    /// on screen, but a caret or a pointer can be anywhere.
    fn shape_field(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        id: FragmentId,
        rows: &Range<f32>,
    ) -> Option<()> {
        let view = self.visible_rows(id)?;
        let fragment = *self.fragments.get(id)?;
        let style = self.boxes.style(fragment.box_id)?;
        let field_text = self.fragments.field_text_mut(id)?;
        if field_text.value.are_shaped_in(rows) {
            return None;
        }
        let field_text = Rc::make_mut(field_text);
        let field = Field {
            doc,
            node: fragment.node_id?,
            style,
            width: f32::from_bits(field_text.look.width),
            height: view.end - view.start,
        };
        let mut shaper = Shaper::new(field, &field_text.look, text);
        field_text.top = view.start;
        field_text.value.shape_in(rows, &view, &mut shaper);
        Some(())
    }

    /// The fragment of a text field, and a viewport point as a place in its text.
    /// The point can be outside the field.
    fn point_in_field(
        &self,
        node: NodeId,
        point: PhysicalPoint,
    ) -> Option<(FragmentId, PhysicalPoint)> {
        let (id, text) = self.fragments.field_of(node)?;
        let to_viewport = fragment_to_viewport(&self.fragments, id, Some(&self.scroll))?;
        let (x, y) = mat_apply(mat_invert(to_viewport)?, point.x, point.y);
        let field = self.fragments.get(id)?;
        let origin = text.origin(&self.fragments, field, self.scroll.get(id));
        let point = PhysicalPoint {
            x: x - origin.x,
            y: y - origin.y,
        };
        Some((id, point))
    }

    /// The UTF-16 offset in the value of the text field `node` for a click at a viewport point on
    /// it. Other nodes have none.
    pub fn field_offset_at(
        &self,
        doc: &Document,
        node: NodeId,
        point: PhysicalPoint,
    ) -> Option<usize> {
        let (id, point) = self.point_in_field(node, point)?;
        let text = self.fragments.field_text(id)?;
        let (range, _) = text.range_at(point, Unit::Letter);
        text.value_offset(doc, node, range.end)
    }

    /// What a click at a viewport point selects in the text field `node`, in UTF-16 units. For
    /// letters that is an empty range, where the caret goes. A drag can end outside the field.
    pub fn field_range_at(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        node: NodeId,
        point: PhysicalPoint,
        unit: Unit,
    ) -> Option<(Range<usize>, CaretHint)> {
        let (id, point) = self.point_in_field(node, point)?;
        let height = self.fragments.field_text(id)?.value.height();
        let y = point.y.clamp(0.0, height);
        self.shape_field(doc, text, id, &(y - 1.0..y + 1.0));
        let text = self.fragments.field_text(id)?;
        let (range, hint) = text.range_at(point, unit);
        let start = text.value_offset(doc, node, range.start)?;
        let end = text.value_offset(doc, node, range.end)?;
        Some((start..end, hint))
    }

    /// Where a key moves the caret of the text field `node`, in UTF-16 units.
    /// The keys that delete a word or a line take the text up to there.
    pub fn moved_field_caret(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        node: NodeId,
        step: Step,
    ) -> Option<(usize, CaretHint)> {
        let (id, field) = self.fragments.field_of(node)?;
        let page = self.page_height(id, field.is_multiline());
        let selection = field.selection(doc, node);
        let caret = selection.1.offset;
        let rows = field.value.rows_around(caret, page.unwrap_or(0.0));
        self.shape_field(doc, text, id, &rows);
        let field = self.fragments.field_text(id)?;
        let caret = field.moved(selection, step, page);
        let offset = field.value_offset(doc, node, caret.offset)?;
        Some((offset, caret.hint))
    }

    /// How far a page key goes in a field.
    /// The key scrolls, so it does nothing where the user cannot.
    fn page_height(&self, id: FragmentId, is_multiline: bool) -> Option<f32> {
        let field = self.fragments.get(id)?;
        let style = self.boxes.style(field.box_id)?;
        let is_fixed = matches!(style.overflow_y, OverflowMode::Hidden | OverflowMode::Clip);
        let height = field.padding_rect(&self.fragments).height;
        (is_multiline && !is_fixed).then_some(height * PAGE_SHARE)
    }

    /// The viewport rect of the caret at a UTF-16 offset in the value of the text field `node`. It
    /// has no width, and other nodes have none. A script gives a plain offset, so it has no hint.
    pub fn field_caret_rect(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        node: NodeId,
        offset: usize,
    ) -> Option<PhysicalRect> {
        let (id, field) = self.fragments.field_of(node)?;
        let shown = read(doc, node, |content| {
            let end = utf16_to_utf8_offset(content.value, offset);
            content.shown(&content.value[..end]).len()
        })?;
        let rows = field.value.rows_around(shown, 0.0);
        self.shape_field(doc, text, id, &rows);
        let text = self.fragments.field_text(id)?;
        let to_viewport = fragment_to_viewport(&self.fragments, id, Some(&self.scroll))?;
        let field = self.fragments.get(id)?;
        let origin = text.origin(&self.fragments, field, self.scroll.get(id));
        let caret = text.caret_rect(shown.into());
        let caret = rect(origin.x + caret.x, origin.y + caret.y, 0.0, caret.height);
        Some(transform_local_rect(to_viewport, caret))
    }

    /// Scroll the text field `node` to its caret, and return whether it moved. Only the user and
    /// the focus do this, as a page that sets a value does not expect it to scroll.
    pub fn reveal_caret(&mut self, doc: &Document, text: &mut TextContext, node: NodeId) -> bool {
        let Some((id, scroll)) = self.scroll_for_caret(doc, text, node) else {
            return false;
        };
        let is_moved = self.scroll.get(id) != scroll;
        if is_moved {
            self.scroll_field(id, scroll);
        }
        is_moved
    }

    /// Scroll a field and nothing else. That brings no text of the page closer to the screen, so
    /// the next frame does not have to look for some without lines.
    fn scroll_field(&mut self, id: FragmentId, scroll: PhysicalPoint) {
        self.scroll.set(id, scroll);
        if let Some(view) = &mut self.shaped_view {
            view.scroll.set(id, scroll);
        }
    }

    fn scroll_for_caret(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        node: NodeId,
    ) -> Option<(FragmentId, PhysicalPoint)> {
        let (id, field) = self.fragments.field_of(node)?;
        let (_, caret) = field.selection(doc, node);
        let rows = field.value.rows_around(caret.offset, 0.0);
        self.shape_field(doc, text, id, &rows);
        let field = self.fragments.field_text(id)?;
        let view = self.fragments.get(id)?.content_rect(&self.fragments);
        let caret = field.caret_rect(caret);
        let scroll = self.scroll.get(id);
        let scroll = PhysicalPoint {
            x: scroll_to_show(scroll.x, caret.x, CARET_WIDTH, view.width),
            y: scroll_to_show(scroll.y, caret.y, caret.height, view.height),
        };
        Some((id, field.keep_in_range(scroll, view)))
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
        self.scroll_field(id, start);
        true
    }
}
