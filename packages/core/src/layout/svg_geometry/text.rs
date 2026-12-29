// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Where the characters of an SVG `<text>` are. The DOM counts them in UTF-16 code units and
//! measures any of them, while usvg places whole clusters of glyphs.

use std::ops::Range;

use kurbo::{Affine, Point, Rect};
use rustc_hash::FxHashMap;
use wave_dom::NodeId;

use crate::paint::wave_sink::usvg_transform;

/// The room of a cluster of glyphs, in a space whose x axis is the baseline.
/// It starts at the origin, which `matrix` puts into the user space of the text.
#[derive(Clone, Copy)]
struct Cell {
    first_char: usize,
    matrix: Affine,
    advance: f64,
    ascent: f64,
    descent: f64,
}

/// The part of a cell that belongs to one UTF-16 code unit.
/// A ligature is one cell for several characters, which then share it equally.
#[derive(Clone, Copy)]
pub(super) struct Unit {
    cell: Cell,
    from: f64,
    to: f64,
    owner: NodeId,
}

impl Unit {
    pub(super) fn start(&self) -> Point {
        self.cell.matrix * Point::new(self.from, 0.0)
    }

    pub(super) fn end(&self) -> Point {
        self.cell.matrix * Point::new(self.to, 0.0)
    }

    pub(super) fn extent(&self) -> Rect {
        let Cell {
            matrix,
            ascent,
            descent,
            ..
        } = self.cell;
        matrix.transform_rect_bbox(Rect::new(self.from, -ascent, self.to, descent))
    }

    pub(super) fn rotation(&self) -> f64 {
        let [a, b, ..] = self.cell.matrix.as_coeffs();
        b.atan2(a).to_degrees()
    }

    fn advance(&self) -> f64 {
        let [a, b, ..] = self.cell.matrix.as_coeffs();
        (self.to - self.from) * a.hypot(b)
    }

    fn contains(&self, point: Point) -> bool {
        let local = self.cell.matrix.inverse() * point;
        let height = -self.cell.ascent..=self.cell.descent;
        (self.from..self.to).contains(&local.x) && height.contains(&local.y)
    }
}

#[derive(Default)]
pub(super) struct TextLayout {
    units: Vec<Unit>,
}

/// The glyph clusters of `text` in the order of its characters. Heights are whole pixels at the
/// `scale` at which the text shows, like those of the fonts of other text.
fn cells_of(text: &usvg::Text, scale: f64) -> Vec<Cell> {
    let height = |side: f32| match scale > 0.0 {
        true => (f64::from(side) * scale).round() / scale,
        false => f64::from(side),
    };
    let glyphs = text
        .layouted()
        .iter()
        .flat_map(|span| &span.positioned_glyphs);
    let mut cells: Vec<Cell> = glyphs
        .map(|glyph| {
            let cell = glyph.cell();
            Cell {
                first_char: cell.first_char,
                matrix: usvg_transform(glyph.cluster_transform()),
                advance: f64::from(cell.advance),
                ascent: height(cell.ascent),
                descent: height(-cell.descent),
            }
        })
        .collect();
    cells.sort_by_key(|cell| cell.first_char);
    cells.dedup_by_key(|cell| cell.first_char);
    cells
}

/// Every character that shows, with the id of the element that it is in. White space that
/// collapses is not among them, and the DOM does not count it either.
fn characters(text: &usvg::Text) -> Vec<(char, &str)> {
    let mut characters = Vec::new();
    for chunk in text.chunks() {
        for span in chunk.spans() {
            let shown = chunk.text().get(span.start()..span.end());
            let shown = shown.unwrap_or_default().chars();
            characters.extend(shown.map(|character| (character, span.element_id())));
        }
    }
    characters
}

impl TextLayout {
    /// `owners` finds the elements of the text by the ids that they have in its source.
    /// A character of an unknown one counts as part of `text_node` alone.
    pub(super) fn new(
        text: &usvg::Text,
        text_node: NodeId,
        owners: &FxHashMap<String, NodeId>,
        scale: f64,
    ) -> Self {
        let cells = cells_of(text, scale);
        let characters = characters(text);
        let ends = cells.iter().skip(1).map(|cell| cell.first_char);
        let ends = ends.chain([characters.len()]);
        let mut units = Vec::new();
        let mut last_owner: Option<(&str, NodeId)> = None;
        for (&cell, end) in cells.iter().zip(ends) {
            let shown = characters.get(cell.first_char..end).unwrap_or_default();
            let share = cell.advance / shown.len().max(1) as f64;
            for (index, (character, id)) in shown.iter().enumerate() {
                let owner = match last_owner {
                    Some((last_id, owner)) if last_id == *id => owner,
                    _ => {
                        let owner = owners.get(*id).copied().unwrap_or(text_node);
                        last_owner = Some((*id, owner));
                        owner
                    }
                };
                let (from, to) = (share * index as f64, share * (index + 1) as f64);
                let unit = |from| Unit {
                    cell,
                    from,
                    to,
                    owner,
                };
                units.push(unit(from));
                // The second half of a surrogate pair takes no room, or the pair would count
                // twice in the length of the text.
                units.extend((1..character.len_utf16()).map(|_| unit(to)));
            }
        }
        Self { units }
    }

    pub(super) fn all(&self) -> Range<usize> {
        0..self.units.len()
    }

    pub(super) fn range_in(&self, is_inside: impl Fn(NodeId) -> bool) -> Range<usize> {
        let is_inside = |unit: &Unit| is_inside(unit.owner);
        let first = self.units.iter().position(is_inside);
        let last = self.units.iter().rposition(is_inside);
        first
            .zip(last)
            .map_or(0..0, |(first, last)| first..last + 1)
    }

    pub(super) fn units(&self, range: Range<usize>) -> &[Unit] {
        self.units.get(range).unwrap_or_default()
    }
}

pub(super) fn length_of(units: &[Unit]) -> f64 {
    units.iter().map(Unit::advance).sum()
}

pub(super) fn bounds_of(units: &[Unit]) -> Option<Rect> {
    let extents = units.iter().map(Unit::extent);
    extents.reduce(|bounds, extent| bounds.union(extent))
}

/// The character at `point`. Where characters overlap, the last one is painted over the others,
/// so it is the one that a user points at.
pub(super) fn unit_at(units: &[Unit], point: Point) -> Option<usize> {
    units.iter().rposition(|unit| unit.contains(point))
}
