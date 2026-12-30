// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The text of a field, cut at its line breaks. Each paragraph is laid out on its own, so that a
//! letter typed in a long text shapes the paragraph around it and no other.

use std::borrow::Cow;
use std::ops::Range;
use std::rc::Rc;

use smallvec::SmallVec;
use wave_dom::{Document, NodeId};
use wave_text::TextContext;

use super::{text_styles, Field, Look};
use crate::box_tree::{BoxTree, StyleId};
use crate::context::{ConstraintSpace, ExclusionSpace};
use crate::fc::inline::layout_inline;
use crate::fc::LayoutCtx;
use crate::fragment::{FragmentGlyph, FragmentTree, LayoutCache, LineBox, LineItem};
use crate::geometry::WritingMode;
use crate::query::Run;
use crate::FragmentId;

/// How far around the rows on screen a field keeps its lines, in heights of the field. A long text
/// has 20 bytes for each letter in them, and scrolling back shapes them again.
const KEPT_HEIGHTS: f32 = 2.0;
/// The least of that in pixels. A field can be flatter than its line, which it still has to keep
/// for the caret.
const KEPT_PIXELS: f32 = 100.0;

/// The lines of one paragraph. Offsets count from its start and places from its top, so an edit
/// before it leaves them as they are.
#[derive(Debug)]
struct Lines {
    all: Box<[LineBox]>,
    items: Box<[LineItem]>,
    glyphs: Box<[FragmentGlyph]>,
}

impl Lines {
    fn of(tree: &FragmentTree, root: FragmentId) -> Self {
        let lines = tree.get(root).map_or(&[][..], |root| tree.lines_for(root));
        let item_count: usize = lines.iter().map(|line| tree.line_items(line).len()).sum();
        let mut items: Vec<LineItem> = Vec::with_capacity(item_count);
        let mut glyphs: Vec<FragmentGlyph> = Vec::new();
        let mut all = Vec::with_capacity(lines.len());
        for line in lines {
            let start = items.len();
            for item in tree.line_items(line) {
                let mut item = item.clone();
                if let LineItem::TextRun {
                    glyph_start,
                    glyph_len,
                    ..
                } = &mut item
                {
                    let from = *glyph_start as usize;
                    let run = tree
                        .glyphs()
                        .get(from..from + *glyph_len as usize)
                        .unwrap_or(&[]);
                    *glyph_start = glyphs.len() as u32;
                    *glyph_len = run.len() as u32;
                    glyphs.extend_from_slice(run);
                }
                items.push(item);
            }
            all.push(LineBox {
                item_start: start as u32,
                item_len: (items.len() - start) as u32,
                ..*line
            });
        }
        Self {
            all: all.into(),
            items: items.into(),
            glyphs: glyphs.into(),
        }
    }

    fn size(&self) -> Size {
        let last = self.all.last().map(|line| line.rect);
        let mut size = Size {
            height: last.map_or(0.0, |rect| rect.y + rect.height),
            ..Size::default()
        };
        for run in self.items.iter().filter_map(|item| self.run(item)) {
            size.left = size.left.min(run.x);
            size.right = size.right.max(run.x + run.width);
        }
        size
    }

    fn run(&self, item: &LineItem) -> Option<Run<'_>> {
        Run::new(&self.glyphs[..], item)
    }

    fn items_of(&self, line: &LineBox) -> &[LineItem] {
        let start = line.item_start as usize;
        let items = self.items.get(start..start + line.item_len as usize);
        items.unwrap_or_default()
    }

    fn start(&self, line: &LineBox) -> usize {
        let runs = self.items_of(line).iter().filter_map(|item| self.run(item));
        runs.map(|run| run.source.start).min().unwrap_or(0)
    }
}

/// How far the runs of a paragraph reach to both sides, and how high its lines are.
/// This stays when the lines go.
#[derive(Clone, Copy, Debug, Default)]
struct Size {
    left: f32,
    right: f32,
    height: f32,
}

#[derive(Clone, Debug)]
struct Paragraph {
    start: usize,
    top: f32,
    size: Size,
    lines: Option<Rc<Lines>>,
}

impl Paragraph {
    fn bottom(&self) -> f32 {
        self.top + self.size.height
    }

    fn is_in(&self, rows: &Range<f32>) -> bool {
        self.top < rows.end && self.bottom() > rows.start
    }
}

/// One line by its paragraph and its number in there.
/// A later line is a greater place.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct Place {
    paragraph: usize,
    line: usize,
}

/// A line of a field. Its runs count in `text`, the paragraph that starts at the byte `base` of
/// the whole text.
#[derive(Clone, Copy)]
pub struct FieldLine<'a> {
    pub(super) text: &'a str,
    pub(super) base: usize,
    pub(super) top: f32,
    lines: &'a Lines,
    line: &'a LineBox,
}

impl<'a> FieldLine<'a> {
    /// How far the line is below the top of the text.
    /// Its runs have their `x` from the left of the text too.
    pub fn top(&self) -> f32 {
        self.top
    }

    pub fn height(&self) -> f32 {
        self.line.rect.height
    }

    pub fn baseline(&self) -> f32 {
        self.line.baseline
    }

    pub fn items(&self) -> &'a [LineItem] {
        self.lines.items_of(self.line)
    }

    pub fn glyphs(&self) -> &'a [FragmentGlyph] {
        &self.lines.glyphs
    }

    /// A range of the whole text as the runs and the glyphs of the line count it.
    pub fn own_range(&self, range: &Range<usize>) -> Range<usize> {
        range.start.saturating_sub(self.base)..range.end.saturating_sub(self.base)
    }

    pub(super) fn runs(&self) -> impl Iterator<Item = Run<'a>> + 'a {
        let lines = self.lines;
        self.items().iter().filter_map(move |item| lines.run(item))
    }
}

/// Lays out paragraphs of one field.
/// All have the same style, but only the first one can be indented.
pub(super) struct Shaper<'a> {
    doc: &'a Document,
    node: NodeId,
    text: &'a mut TextContext,
    boxes: BoxTree,
    styles: [StyleId; 2],
    width: f32,
}

impl<'a> Shaper<'a> {
    pub(super) fn new(field: Field<'a>, look: &Look, text: &'a mut TextContext) -> Self {
        let mut boxes = BoxTree::new();
        let styles = text_styles(&mut boxes, field.style, look.is_multiline);
        Self {
            doc: field.doc,
            node: field.node,
            text,
            boxes,
            styles,
            width: field.width,
        }
    }

    /// Lay out a paragraph as an ordinary text box. It ends in a line break of its own, so that an
    /// empty one has a line for the caret.
    fn shape(&mut self, text: &str, is_first: bool) -> Lines {
        #[cfg(test)]
        SHAPED.set(SHAPED.get() + 1);
        let style = self.styles[usize::from(!is_first)];
        let mut source = String::with_capacity(text.len() + 1);
        source.push_str(text);
        source.push('\n');
        let text_box = self.boxes.alloc_synthetic_text(source, style);
        if let Some(text_box) = self.boxes.get_mut(text_box) {
            text_box.node_id = Some(self.node);
        }
        let direction = self.boxes.style_by_id(style).direction;
        let mode = WritingMode::HorizontalTb;
        let width = self.width;
        let mut space = ConstraintSpace::for_viewport(width, width, mode, direction, false);
        space.used_inline = Some(width);
        let (mut tree, mut cache) = (FragmentTree::new(), LayoutCache::new());
        let root = {
            let (doc, boxes) = (Some(self.doc), &self.boxes);
            let mut ctx = LayoutCtx::new(doc, boxes, &mut *self.text, &mut tree, &mut cache);
            layout_inline(&mut ctx, text_box, &space, &mut ExclusionSpace::new())
        };
        Lines::of(&tree, root)
    }
}

#[derive(Clone, Debug)]
pub(super) struct Paragraphs {
    text: String,
    all: Vec<Paragraph>,
}

impl Paragraphs {
    /// Lay out a text, with the paragraphs of the last one that are still at its start or its end.
    /// Those that are far from the rows in `view` keep their size only.
    pub(super) fn new(
        text: Cow<'_, str>,
        last: Option<&Self>,
        shaper: &mut Shaper<'_>,
        view: &Range<f32>,
    ) -> Self {
        let parts: SmallVec<[&str; 8]> = text.split('\n').collect();
        let old = last.map_or(&[][..], |last| last.all.as_slice());
        let is_same =
            |from: usize, to: usize| last.map(|last| last.paragraph(from)) == Some(parts[to]);
        let shared = old.len().min(parts.len());
        let head = (0..shared).take_while(|&i| is_same(i, i)).count();
        // The first paragraph can be indented.
        // Its lines are no use to another one, nor the other way round.
        let rest = shared.saturating_sub(head.max(1));
        let tail = (1..=rest)
            .take_while(|&i| is_same(old.len() - i, parts.len() - i))
            .count();
        let near = kept_rows(view);
        let mut all = Vec::with_capacity(parts.len());
        let (mut start, mut top) = (0, 0.0);
        for (index, part) in parts.iter().enumerate() {
            let known = if index < head {
                old.get(index)
            } else if index >= parts.len() - tail {
                old.get(old.len() + index - parts.len())
            } else {
                None
            };
            let (size, lines) = match known {
                Some(known) => (known.size, known.lines.clone()),
                None => {
                    let lines = shaper.shape(part, index == 0);
                    (lines.size(), Some(Rc::new(lines)))
                }
            };
            let mut paragraph = Paragraph {
                start,
                top,
                size,
                lines,
            };
            if !paragraph.is_in(&near) {
                paragraph.lines = None;
            }
            start += part.len() + 1;
            top = paragraph.bottom();
            all.push(paragraph);
        }
        drop(parts);
        Self {
            text: text.into_owned(),
            all,
        }
    }

    pub(super) fn text(&self) -> &str {
        &self.text
    }

    pub(super) fn height(&self) -> f32 {
        self.all.last().map_or(0.0, Paragraph::bottom)
    }

    /// How far the lines reach to the left of the box, which is never positive, and to the right
    /// of its left edge.
    pub(super) fn sides(&self) -> (f32, f32) {
        self.all
            .iter()
            .fold((0.0_f32, 0.0_f32), |(left, right), next| {
                (left.min(next.size.left), right.max(next.size.right))
            })
    }

    fn paragraph(&self, index: usize) -> &str {
        let Range { start, end } = self.range(index);
        &self.text[start..end]
    }

    /// The bytes of a paragraph without the line break that ends it.
    /// Every text has a first paragraph, if only an empty one.
    fn range(&self, index: usize) -> Range<usize> {
        let start = |index: usize| self.all.get(index).map(|paragraph| paragraph.start);
        let end = start(index + 1).map_or(self.text.len(), |next| next - 1);
        start(index).unwrap_or(end)..end
    }

    fn index_of(&self, offset: usize) -> usize {
        let after = self.all.partition_point(|next| next.start <= offset);
        after.saturating_sub(1)
    }

    /// The bytes of the paragraph around `offset`, without its line break. A line that only wraps
    /// does not end it.
    pub(super) fn range_at(&self, offset: usize) -> Range<usize> {
        self.range(self.index_of(offset))
    }

    fn indexes_in(&self, rows: &Range<f32>) -> Range<usize> {
        let first = self.all.partition_point(|next| next.bottom() <= rows.start);
        let end = self.all.partition_point(|next| next.top < rows.end);
        first.min(end)..end
    }

    /// The rows from `reach` above the paragraph around `offset` to as much below it, and at least
    /// its neighbors. A key goes no further from there.
    pub(super) fn rows_around(&self, offset: usize, reach: f32) -> Range<f32> {
        let index = self.index_of(offset);
        let row = |index: usize, edge: fn(&Paragraph) -> f32| self.all.get(index).map_or(0.0, edge);
        let last = self.all.len().saturating_sub(1);
        let top = row(index, |own| own.top) - reach;
        let bottom = row(index, Paragraph::bottom) + reach;
        let above = row(index.saturating_sub(1), |next| next.top);
        let below = row((index + 1).min(last), Paragraph::bottom);
        top.min(above)..bottom.max(below)
    }

    pub(super) fn are_shaped_in(&self, rows: &Range<f32>) -> bool {
        let paragraphs = self.all.get(self.indexes_in(rows)).unwrap_or_default();
        paragraphs.iter().all(|next| next.lines.is_some())
    }

    /// Shape what is in `rows`, and drop the lines that are neither there nor near `view`.
    /// Otherwise a text that is read to its end would have all of them.
    pub(super) fn shape_in(
        &mut self,
        rows: &Range<f32>,
        view: &Range<f32>,
        shaper: &mut Shaper<'_>,
    ) {
        let near = kept_rows(view);
        for index in 0..self.all.len() {
            let paragraph = &self.all[index];
            let is_shaped = paragraph.lines.is_some();
            let lines = if paragraph.is_in(rows) && !is_shaped {
                Some(Rc::new(shaper.shape(self.paragraph(index), index == 0)))
            } else if is_shaped && !paragraph.is_in(rows) && !paragraph.is_in(&near) {
                None
            } else {
                continue;
            };
            self.all[index].lines = lines;
        }
    }

    /// The number of lines in a paragraph.
    /// One that has lost them counts as a single line, which every caller avoids by shaping it.
    fn count(&self, paragraph: usize) -> usize {
        let lines = self.all.get(paragraph).and_then(|own| own.lines.as_ref());
        lines.map_or(1, |lines| lines.all.len().max(1))
    }

    pub(super) fn line(&self, place: Place) -> Option<FieldLine<'_>> {
        let paragraph = self.all.get(place.paragraph)?;
        let lines = paragraph.lines.as_deref()?;
        let line = lines.all.get(place.line)?;
        Some(FieldLine {
            text: self.paragraph(place.paragraph),
            base: paragraph.start,
            top: paragraph.top + line.rect.y,
            lines,
            line,
        })
    }

    pub(super) fn lines_in(&self, rows: Range<f32>) -> impl Iterator<Item = FieldLine<'_>> {
        let places = self.indexes_in(&rows).flat_map(move |paragraph| {
            let lines = 0..self.count(paragraph);
            lines.map(move |line| Place { paragraph, line })
        });
        let lines = places.filter_map(move |place| self.line(place));
        lines.filter(move |line| line.top < rows.end && line.top + line.height() > rows.start)
    }

    /// The line with the caret at `offset`. Where a line wraps, that is the next one unless the
    /// caret is known to be behind this one.
    pub(super) fn place_of(&self, offset: usize, ends_line: bool) -> Place {
        let paragraph = self.index_of(offset);
        let Some((base, lines)) = self.all.get(paragraph).and_then(|own| {
            let lines = own.lines.as_deref()?;
            Some((own.start, lines))
        }) else {
            return Place { paragraph, line: 0 };
        };
        let offset = offset - base;
        let before = lines.all.partition_point(|line| lines.start(line) < offset);
        let next = lines.all.get(before).map(|line| lines.start(line));
        let line = if next == Some(offset) && !ends_line {
            before
        } else {
            before.saturating_sub(1)
        };
        Place { paragraph, line }
    }

    /// The bytes on a line, without the line break after it.
    /// Where it wraps, they end where the next line starts.
    pub(super) fn bytes_on(&self, place: Place) -> Range<usize> {
        let paragraph = self.range(place.paragraph);
        let start = |line: usize| {
            let place = Place { line, ..place };
            let line = self.line(place)?;
            Some(line.base + line.lines.start(line.line))
        };
        let end = start(place.line + 1).unwrap_or(paragraph.end);
        start(place.line).unwrap_or(paragraph.start)..end
    }

    /// Whether another line of the same paragraph follows.
    /// The caret can then be behind this line and at the start of the next at once.
    pub(super) fn wraps(&self, place: Place) -> bool {
        place.line + 1 < self.count(place.paragraph)
    }

    /// The line at a distance from the top of the text.
    /// Above and below the text that is the first or the last one.
    pub(super) fn place_at(&self, y: f32) -> Place {
        let after = self.all.partition_point(|next| next.bottom() <= y);
        let paragraph = after.min(self.all.len().saturating_sub(1));
        let Some(own) = self.all.get(paragraph) else {
            return Place::default();
        };
        let y = y - own.top;
        let lines = own.lines.as_deref().map_or(&[][..], |lines| &*lines.all);
        let after = lines.partition_point(|line| line.rect.y + line.rect.height <= y);
        let line = after.min(self.count(paragraph) - 1);
        Place { paragraph, line }
    }

    pub(super) fn after(&self, place: Place) -> Option<Place> {
        let Place { paragraph, line } = place;
        if self.wraps(place) {
            let line = line + 1;
            return Some(Place { paragraph, line });
        }
        let paragraph = paragraph + 1;
        (paragraph < self.all.len()).then_some(Place { paragraph, line: 0 })
    }

    pub(super) fn before(&self, place: Place) -> Option<Place> {
        let Place { paragraph, line } = place;
        if let Some(line) = line.checked_sub(1) {
            return Some(Place { paragraph, line });
        }
        let paragraph = paragraph.checked_sub(1)?;
        let line = self.count(paragraph) - 1;
        Some(Place { paragraph, line })
    }

    #[cfg(test)]
    pub(super) fn shaped(&self) -> Vec<usize> {
        let paragraphs = self.all.iter().enumerate();
        let shaped = paragraphs.filter(|(_, next)| next.lines.is_some());
        shaped.map(|(index, _)| index).collect()
    }
}

// Shaping is nearly all that a long text costs. A test that counts it fails on every machine once
// an edit does more of it than it has to.
#[cfg(test)]
thread_local! {
    pub(super) static SHAPED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn kept_rows(view: &Range<f32>) -> Range<f32> {
    let reach = (KEPT_HEIGHTS * (view.end - view.start)).max(KEPT_PIXELS);
    view.start - reach..view.end + reach
}
