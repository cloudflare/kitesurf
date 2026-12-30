// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Visibility tests and ink bounds for fragments in the stacking walk.
use wave_layout::fragment::LineItem;
use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wave_layout::view::{Piece, PieceFacts};

use super::super::fragments::FragmentState;
use super::super::rect::{rects_intersect, union_rect};
use super::super::stylo::{FACT_HAS_OUTLINE, FACT_REACHES_OUT};
use super::PlanBuilder;

impl<'a> PlanBuilder<'a> {
    pub(super) fn has_lines(&self, id: Piece) -> bool {
        self.view.has_lines(id)
    }

    pub(super) fn visible_rect(
        &self,
        id: Piece,
        facts: PieceFacts,
        origin: PhysicalPoint,
    ) -> Option<PhysicalRect> {
        let ink = self.view.ink_overflow(id)?;
        let rect = ink_rect(ink, facts.border, origin);
        if rects_intersect(rect, self.viewport_clip) || !self.has_lines(id) {
            return Some(rect);
        }
        Some(ink_rect(
            self.line_ink(id, ink, facts.border, origin),
            facts.border,
            origin,
        ))
    }

    /// The ink of a piece's lines: a long nowrap line paints past the box that holds it. Stops once
    /// the ink reaches the viewport, since the caller only tests whether it does.
    fn line_ink(
        &self,
        id: Piece,
        ink: PhysicalRect,
        border: PhysicalRect,
        origin: PhysicalPoint,
    ) -> PhysicalRect {
        let mut union = ink;
        let reaches = |union: PhysicalRect| {
            rects_intersect(ink_rect(union, border, origin), self.viewport_clip)
        };
        for (line, items) in self.view.lines_with_items(id) {
            union = union_rect(union, line.rect);
            if reaches(union) {
                return union;
            }
            for item in items {
                let LineItem::TextRun {
                    x,
                    y,
                    width,
                    is_vertical,
                    ..
                } = item
                else {
                    continue;
                };
                union = union_rect(union, run_rect(line.rect, *x, *y, *width, *is_vertical));
                if reaches(union) {
                    return union;
                }
            }
        }
        union
    }

    /// A zero-area box paints nothing unless it reaches out or owns painted content.
    pub(super) fn rect_may_paint(
        &self,
        id: Piece,
        facts: PieceFacts,
        rect: PhysicalRect,
        bounds: PhysicalRect,
    ) -> bool {
        if !rects_intersect(bounds, self.viewport_clip) {
            return false;
        }
        rect.width > 0.0 && rect.height > 0.0
            || facts.skips_contents
            || facts.first_child.is_some()
            || self.has_lines(id)
    }

    pub(super) fn is_visible(
        &mut self,
        id: Piece,
        facts: PieceFacts,
        origin: PhysicalPoint,
        transformed: bool,
        state: &mut FragmentState,
    ) -> bool {
        let Some(rect) = self.visible_rect(id, facts, origin) else {
            return transformed;
        };
        if transformed {
            return true;
        }
        if self.rect_may_paint(id, facts, rect, rect) {
            return true;
        }
        let bits = self.style_facts(id, state);
        bits & FACT_REACHES_OUT != 0 || self.outline_reaches(id, bits, facts, origin, rect)
    }

    /// Whether the outline around a piece's border can paint into the viewport.
    pub(super) fn outline_reaches(
        &mut self,
        id: Piece,
        style_bits: u16,
        facts: PieceFacts,
        origin: PhysicalPoint,
        rect: PhysicalRect,
    ) -> bool {
        if style_bits & FACT_HAS_OUTLINE == 0 {
            return false;
        }
        let reach = self.outline_reach(id);
        if reach <= 0.0 {
            return false;
        }
        let border = PhysicalRect {
            x: origin.x,
            y: origin.y,
            width: facts.border.width,
            height: facts.border.height,
        };
        let ink = union_rect(rect, border);
        let expanded = PhysicalRect {
            x: ink.x - reach,
            y: ink.y - reach,
            width: ink.width + reach * 2.0,
            height: ink.height + reach * 2.0,
        };
        rects_intersect(expanded, self.viewport_clip)
    }

    fn outline_reach(&self, id: Piece) -> f32 {
        self.styles
            .and_then(|styles| {
                styles.with_style(self.view, id, |cv| {
                    crate::style_extract::extract_outline(cv)
                        .map(|outline| (outline.offset + outline.width).max(0.0))
                        .unwrap_or(0.0)
                })
            })
            .unwrap_or(0.0)
    }

    pub(super) fn has_outline(&mut self, id: Piece, state: &mut FragmentState) -> bool {
        self.style_facts(id, state) & FACT_HAS_OUTLINE != 0
    }
}

/// A text run's rect in the line's fragment, along the axis it advances on.
fn run_rect(line: PhysicalRect, x: f32, y: f32, width: f32, vertical: bool) -> PhysicalRect {
    if vertical {
        PhysicalRect {
            x: line.x,
            y,
            width: line.width,
            height: width,
        }
    } else {
        PhysicalRect {
            x,
            y: line.y,
            width,
            height: line.height,
        }
    }
}

fn ink_rect(ink: PhysicalRect, border: PhysicalRect, origin: PhysicalPoint) -> PhysicalRect {
    if ink.width <= 0.0 || ink.height <= 0.0 {
        return PhysicalRect {
            x: origin.x,
            y: origin.y,
            width: border.width,
            height: border.height,
        };
    }
    let (dx, dy) = if ink == border {
        (0.0, 0.0)
    } else {
        (ink.x, ink.y)
    };
    PhysicalRect {
        x: origin.x + dx,
        y: origin.y + dy,
        width: ink.width,
        height: ink.height,
    }
}
