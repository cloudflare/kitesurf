// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Where a caret goes from one line to another. Lines count as they are on the screen, because the
//! next one can be in another box, and in a page of columns not in the next one of the tree.

use wave_dom::{Document, NodeId};
use wave_text::TextContext;

use super::{fragment_to_viewport, mat_apply, mat_invert, point, transform_local_rect};
use super::{Rows, Run, RunText, EVERYWHERE};
use crate::fragment::{Fragment, FragmentPayload, LineBox};
use crate::geometry::{PhysicalPoint, PhysicalRect, WritingMode};
use crate::query_ext::{caret_on_line, fragments_with_lines_for, has_vertical_lines, text_runs};
use crate::{FragmentId, LayoutEngine};

#[cfg(test)]
mod tests;

pub type Caret = (NodeId, usize);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineStep {
    Same,
    Next,
    Previous,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LinePart {
    pub node: NodeId,
    pub start: usize,
    pub end: usize,
    pub is_rtl: bool,
}

/// Text that had no lines yet has to get them before a caret can go there. Each try gives them to
/// one more box, and boxes this close to each other are few.
const MAX_SHAPED: usize = 64;

/// How many lines away the search for the next one goes first, and how much farther each time that
/// it finds none. The next line is mostly beside the last one, so few others are looked at.
const SEARCH_STEP: f32 = 8.0;
/// Nothing on a page is this far away. A search that comes here takes all that is left at once.
const FARTHEST: f32 = 1e8;
/// Hard cap on search steps, so a stalled `f32` step cannot loop forever.
const MAX_NEXT_SEARCH_STEPS: usize = 64;

#[derive(Clone, Copy, PartialEq)]
struct LineRef {
    holder: FragmentId,
    index: usize,
}

/// A line, or text that has none yet, as a caret on its way sees it. `near` is the side it comes
/// from, and both sides grow in the direction it goes.
#[derive(Clone, Copy)]
struct Stop {
    line: Option<LineRef>,
    holder: FragmentId,
    near: f32,
    far: f32,
    start: f32,
    end: f32,
}

impl Stop {
    fn middle(&self) -> f32 {
        (self.near + self.far) * 0.5
    }

    fn distance_to(&self, goal: f32) -> f32 {
        (self.start - goal).max(goal - self.end).max(0.0)
    }
}

struct Walk {
    mode: WritingMode,
    is_forward: bool,
}

impl Walk {
    /// The sides of a viewport rect along the way, and those along the line. Upwards all numbers
    /// change their sign, so that whoever compares them only knows one direction.
    fn sides(&self, rect: PhysicalRect) -> [(f32, f32); 2] {
        let x = (rect.x, rect.x + rect.width);
        let y = (rect.y, rect.y + rect.height);
        let (block, inline) = if self.mode.is_vertical() {
            (x, y)
        } else {
            (y, x)
        };
        let runs_back = self.mode.is_vertical() && self.mode.starts_right();
        if runs_back == self.is_forward {
            [(-block.1, -block.0), inline]
        } else {
            [block, inline]
        }
    }

    /// The rows of the viewport between two places on the way. Those of vertical text go across
    /// all rows.
    fn rows(&self, from: f32, to: f32) -> Rows {
        match (self.mode.is_vertical(), self.is_forward) {
            (true, _) => EVERYWHERE,
            (false, true) => (from, to),
            (false, false) => (-to, -from),
        }
    }

    /// Whether the boxes around a stop show its middle, if `clip` are the rows that they show.
    fn shows(&self, stop: &Stop, clip: Rows) -> bool {
        let (first, last) = self.rows(stop.middle(), stop.middle());
        first <= clip.1 && last >= clip.0
    }
}

/// The stop that is next from `from`, and up to where one could still be better. Boxes side by side
/// have lines at about the same height, and of those the one that the caret is over counts.
fn next_stop(stops: &[Stop], from: &Stop, goal: f32) -> Option<(Stop, f32)> {
    let by_place = |a: &&Stop, b: &&Stop| {
        let order = a.near.total_cmp(&b.near);
        order.then(a.holder.index().cmp(&b.holder.index()))
    };
    let ahead = stops.iter().filter(|stop| stop.middle() > from.far);
    let nearest = ahead.clone().min_by(by_place)?;
    // A line without height starts in its own middle.
    let is_beside = |stop: &&Stop| stop.near < nearest.middle() || stop.near == nearest.near;
    let beside = ahead.filter(is_beside);
    let best = beside.min_by(|a, b| {
        let order = a.distance_to(goal).total_cmp(&b.distance_to(goal));
        order.then(by_place(a, b))
    })?;
    Some((*best, nearest.middle()))
}

impl LayoutEngine {
    fn line(&self, line: LineRef) -> Option<(&Fragment, &LineBox)> {
        let fragment = self.fragments.get(line.holder)?;
        let lines = self.fragments.lines_for(fragment);
        Some((fragment, lines.get(line.index)?))
    }

    /// The line of a caret, and its place along the line in the box that has it. Where a line
    /// wraps, the caret is at the start of the later one, as its rect is.
    fn line_of(&self, doc: &Document, (node, offset): Caret) -> Option<(LineRef, f32)> {
        let text = RunText::of_node(doc, node)?;
        let offset = text.run_range(offset..offset).start;
        let tree = &self.fragments;
        let mut best: Option<(usize, LineRef, f32)> = None;
        for holder in fragments_with_lines_for(tree, node) {
            let fragment = tree.get(holder)?;
            let is_vertical = has_vertical_lines(tree, fragment);
            for (index, line) in tree.lines_for(fragment).iter().enumerate() {
                for (_, run) in text_runs(tree, doc, line).filter(|(id, _)| *id == node) {
                    let source = &run.source;
                    let before = source.start.saturating_sub(offset);
                    let distance = before.max(offset.saturating_sub(source.end));
                    if best.is_some_and(|(least, ..)| distance > least) {
                        continue;
                    }
                    let start = if is_vertical { run.y } else { run.x };
                    let place = start + run.position(text.text(), offset, false);
                    best = Some((distance, LineRef { holder, index }, place));
                }
            }
        }
        best.map(|(_, line, place)| (line, place))
    }

    /// The text on the line of a caret, from left to right.
    /// It has to have its lines already.
    pub fn text_on_line(&self, doc: &Document, caret: Caret) -> Vec<LinePart> {
        let line = self.line_of(doc, caret);
        let Some((_, line)) = line.and_then(|(line, _)| self.line(line)) else {
            return Vec::new();
        };
        let part = |(node, run): (NodeId, Run<'_>)| {
            let text = RunText::of_node(doc, node)?;
            Some(LinePart {
                node,
                start: text.caret_offset(run.source.start),
                end: text.caret_offset(run.source.end),
                is_rtl: run.is_rtl() == Some(true),
            })
        };
        text_runs(&self.fragments, doc, line)
            .filter_map(part)
            .collect()
    }

    fn mode_of(&self, id: FragmentId) -> WritingMode {
        let style = self.fragments.get(id);
        let style = style.and_then(|fragment| self.boxes.style(fragment.box_id));
        style.map_or(WritingMode::HorizontalTb, |style| style.writing_mode)
    }

    fn stop(&self, walk: &Walk, line: LineRef) -> Option<Stop> {
        let to_viewport = fragment_to_viewport(&self.fragments, line.holder, Some(&self.scroll))?;
        let bounds = transform_local_rect(to_viewport, self.line(line)?.1.rect);
        let [(near, far), (start, end)] = walk.sides(bounds);
        Some(Stop {
            line: Some(line),
            holder: line.holder,
            near,
            far,
            start,
            end,
        })
    }

    /// The lines with text between the end of `from` and a place on the way. A box that clips only
    /// has those that it shows, unless `from` is in it too, as a caret can scroll its own box.
    fn stops_until(&self, doc: &Document, walk: &Walk, from: &Stop, end: f32) -> Vec<Stop> {
        let tree = &self.fragments;
        let parent = |&id: &FragmentId| tree.get(id)?.parent;
        let around = std::iter::successors(Some(from.holder), parent);
        let around: Vec<FragmentId> = around.collect();
        let rows = walk.rows(from.far, end);
        let mut stops = Vec::new();
        for placed in self.places().in_rows(tree, &self.scroll, rows, &around) {
            let found = self.stops_of(doc, walk, from, placed.id).into_iter();
            stops.extend(found.filter(|stop| walk.shows(stop, placed.clip)));
        }
        stops
    }

    /// The lines with text in one fragment. Text that has no lines yet is one stop, as high as
    /// `from` is, because its first line is all that can be next.
    fn stops_of(&self, doc: &Document, walk: &Walk, from: &Stop, holder: FragmentId) -> Vec<Stop> {
        let tree = &self.fragments;
        let fragment = tree.get(holder);
        let Some(fragment) = fragment.filter(|fragment| !fragment.visibility_hidden()) else {
            return Vec::new();
        };
        if tree.stand_in_owner(holder).is_some() {
            return Vec::new();
        }
        if matches!(fragment.payload(), FragmentPayload::EvictedInline { .. }) {
            return Vec::from_iter(self.stop_of_box(walk, holder, fragment, from));
        }
        let lines = tree.lines_for(fragment).iter().enumerate();
        let lines = lines.filter(|(_, line)| text_runs(tree, doc, line).next().is_some());
        let stops = lines.map(|(index, _)| self.stop(walk, LineRef { holder, index }));
        stops.flatten().collect()
    }

    /// The stop that is next from `from`. The search ends where it has seen all that can be beside
    /// the nearest one, so it does not depend on how long the page is.
    fn next_from(&self, doc: &Document, walk: &Walk, from: &Stop, goal: f32) -> Option<Stop> {
        if !from.far.is_finite() || !from.near.is_finite() {
            return None;
        }
        let mut end = if walk.mode.is_vertical() {
            f32::INFINITY
        } else {
            from.far + SEARCH_STEP * (from.far - from.near).max(1.0)
        };
        for _ in 0..MAX_NEXT_SEARCH_STEPS {
            let stops = self.stops_until(doc, walk, from, end);
            end = match next_stop(&stops, from, goal) {
                Some((next, seen)) if seen <= end => return Some(next),
                Some((_, seen)) => seen,
                None if end == f32::INFINITY => return None,
                None if end - from.far < FARTHEST => {
                    let next_end = from.far + SEARCH_STEP * (end - from.far);
                    if next_end.is_finite() && next_end > end {
                        next_end
                    } else {
                        f32::INFINITY
                    }
                }
                None => f32::INFINITY,
            };
        }
        let stops = self.stops_until(doc, walk, from, f32::INFINITY);
        next_stop(&stops, from, goal).map(|(next, _)| next)
    }

    fn stop_of_box(
        &self,
        walk: &Walk,
        holder: FragmentId,
        fragment: &Fragment,
        from: &Stop,
    ) -> Option<Stop> {
        let to_viewport = fragment_to_viewport(&self.fragments, holder, Some(&self.scroll))?;
        let (width, height) = (fragment.border_rect.width, fragment.border_rect.height);
        let bounds = super::rect(0.0, 0.0, width, height);
        let sides = walk.sides(transform_local_rect(to_viewport, bounds));
        let [(near, far), (start, end)] = sides;
        Some(Stop {
            line: None,
            holder,
            near,
            far: far.min(near + from.far - from.near),
            start,
            end,
        })
    }

    fn line_beside(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        from: LineRef,
        goal: f32,
        is_forward: bool,
    ) -> Option<LineRef> {
        let mode = self.mode_of(from.holder);
        let after = |index: &usize| {
            if is_forward {
                index.checked_add(1)
            } else {
                index.checked_sub(1)
            }
        };
        let in_box = std::iter::successors(after(&from.index), after);
        for line in in_box.map(|index| LineRef { index, ..from }) {
            let Some((_, found)) = self.line(line) else {
                break;
            };
            if text_runs(&self.fragments, doc, found).next().is_some() {
                return Some(line);
            }
        }
        let walk = Walk { mode, is_forward };
        for _ in 0..MAX_SHAPED {
            let start = self.stop(&walk, from)?;
            let next = self.next_from(doc, &walk, &start, goal)?;
            if next.line.is_some() {
                return next.line;
            }
            if !self.ensure_inline_shaped(doc, text, next.holder) {
                return None;
            }
        }
        None
    }

    /// The caret on the line of `caret`, or on the next or the previous one, that is nearest to
    /// `goal`. This is a place along the line in the viewport, and without one that of `caret`.
    pub fn caret_on_line_of(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        caret: Caret,
        step: LineStep,
        goal: Option<f32>,
    ) -> Option<(Caret, f32)> {
        let (from, place) = self.line_of(doc, caret)?;
        let goal = match goal {
            Some(goal) => goal,
            None => self.along_line(from, place)?,
        };
        let line = match step {
            LineStep::Same => from,
            _ => self.line_beside(doc, text, from, goal, step == LineStep::Next)?,
        };
        let is_vertical = self.mode_of(from.holder).is_vertical();
        Some((self.caret_near(doc, line, goal, is_vertical)?, goal))
    }

    fn along_line(&self, line: LineRef, place: f32) -> Option<f32> {
        let to_viewport = fragment_to_viewport(&self.fragments, line.holder, Some(&self.scroll))?;
        let bounds = self.line(line)?.1.rect;
        if self.mode_of(line.holder).is_vertical() {
            Some(mat_apply(to_viewport, bounds.x + bounds.width * 0.5, place).1)
        } else {
            Some(mat_apply(to_viewport, place, bounds.y + bounds.height * 0.5).0)
        }
    }

    fn caret_near(
        &self,
        doc: &Document,
        line: LineRef,
        goal: f32,
        is_vertical: bool,
    ) -> Option<Caret> {
        let tree = &self.fragments;
        let (fragment, found) = self.line(line)?;
        let to_viewport = fragment_to_viewport(tree, line.holder, Some(&self.scroll))?;
        let bounds = transform_local_rect(to_viewport, found.rect);
        let PhysicalPoint { x, y } = if is_vertical {
            point(bounds.x + bounds.width * 0.5, goal)
        } else {
            point(goal, bounds.y + bounds.height * 0.5)
        };
        let (x, y) = mat_apply(mat_invert(to_viewport)?, x, y);
        let is_vertical = has_vertical_lines(tree, fragment);
        let along = if is_vertical { y } else { x };
        let (_, caret) = caret_on_line(tree, doc, found, is_vertical, along)?;
        Some(caret)
    }
}

#[cfg(test)]
mod next_search_guard_tests {
    use super::*;
    use std::num::NonZeroU32;

    #[test]
    fn next_from_terminates_at_huge_coordinates() {
        let mut doc = Document::from_html("<!doctype html><p>x</p>");
        doc.resolve_styles();
        let mut text = TextContext::new();
        let mut engine = LayoutEngine::new();
        engine.layout_document(&doc, &mut text);
        let walk = Walk {
            mode: WritingMode::HorizontalTb,
            is_forward: true,
        };
        let from = Stop {
            line: None,
            holder: FragmentId(NonZeroU32::new(1).unwrap()),
            near: 1e8 - 30.0,
            far: 1e8,
            start: 0.0,
            end: 100.0,
        };
        assert!(engine.next_from(&doc, &walk, &from, 0.0).is_none());
        let infinite = Stop {
            far: f32::INFINITY,
            ..from
        };
        assert!(engine.next_from(&doc, &walk, &infinite, 0.0).is_none());
    }
}
