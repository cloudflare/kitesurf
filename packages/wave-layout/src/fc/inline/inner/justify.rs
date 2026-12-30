// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Where a justified line grows.

use super::*;
use crate::fc::expansion::{gap_between, is_transparent, Side, OBJECT};

/// A place on a line that takes a share of its free space.
#[derive(Clone, Copy)]
pub(super) struct Gap {
    item: usize,
    /// Index of the part in its item. A ruby column has none.
    part: Option<usize>,
    /// The shaped glyph that the space stands beside. A tab has none, as its width is set apart.
    glyph: Option<u32>,
    leading: bool,
}

impl Gap {
    pub(super) fn is_in_text(&self) -> bool {
        self.part.is_some()
    }
}

/// Find the gaps of the line at hand. Returns what each one in the text takes of the free space;
/// the ruby columns took their part when they were laid out.
pub(super) fn share_of_gaps(s: &mut InlineScratch, style: &BoxStyle, plan: Plan) -> f32 {
    s.gaps.clear();
    if is_justified(style, plan) {
        find_gaps(s, plan);
    }
    match s.gaps.iter().filter(|gap| gap.is_in_text()).count() {
        0 => 0.0,
        count => free_space(style, plan) / count as f32,
    }
}

/// The glyphs of one character, or a whole ruby column.
#[derive(Clone, Copy)]
struct Place {
    item: usize,
    part: Option<usize>,
    glyphs: Option<(u32, u32)>,
    is_rtl: bool,
}

impl Place {
    fn gap(self, side: Side) -> Gap {
        let leading = (side == Side::Before) != self.is_rtl;
        let glyph = self
            .glyphs
            .map(|(first, last)| if leading { first } else { last });
        Gap {
            item: self.item,
            part: self.part,
            glyph,
            leading,
        }
    }
}

struct Walk {
    last: Option<(char, Place)>,
    gaps: Vec<Gap>,
}

impl Walk {
    fn step(&mut self, (first, last): (char, char), place: Place) {
        let gap = self
            .last
            .and_then(|(ch, before)| match gap_between(ch, first)? {
                Side::After => Some(before.gap(Side::After)),
                Side::Before => Some(place.gap(Side::Before)),
            });
        self.gaps.extend(gap);
        self.last = Some((last, place));
    }

    fn text(&mut self, s: &InlineScratch, item: usize, text: TextAtom, line_end: usize) {
        let ends_line = trailing_only_items(
            &s.items,
            &s.parts_pool,
            &s.atomics_pool,
            &s.edges_pool,
            item + 1,
            line_end,
        );
        for (index, part) in text.parts(&s.parts_pool).iter().enumerate() {
            if part.bidi_only || part.soft_hyphen {
                continue;
            }
            if part.tab.is_some() {
                if ends_line && part.trailing_len > 0 {
                    continue;
                }
                self.step(
                    ('\t', '\t'),
                    Place {
                        item,
                        part: Some(index),
                        glyphs: None,
                        is_rtl: false,
                    },
                );
                continue;
            }
            self.glyphs(s, part, (item, index), ends_line);
        }
    }

    fn glyphs(
        &mut self,
        s: &InlineScratch,
        part: &Part,
        (item, index): (usize, usize),
        ends_line: bool,
    ) {
        let glyphs = s.shaped.glyphs_for_run(&part.run);
        let len = glyphs.len();
        let trailing = usize::from(part.trailing_start);
        let trailing = trailing..trailing + usize::from(part.trailing_len);
        let is_rtl = part.run.is_rtl;
        let visual = |at: usize| if is_rtl { len - 1 - at } else { at };
        let mut at = 0;
        while at < len {
            let from = visual(at);
            let cluster = glyphs[from].cluster;
            while at < len && glyphs[visual(at)].cluster == cluster {
                at += 1;
            }
            let to = visual(at - 1);
            // Spaces at the end of a line hang or go away, so nothing grows there.
            if ends_line && trailing.contains(&from) {
                continue;
            }
            let start = (part.text_base as usize).saturating_add(cluster as usize);
            let ch = s
                .collapsed_buf
                .get(start..)
                .and_then(|rest| rest.chars().next());
            let Some(ch) = ch.filter(|&ch| !is_transparent(ch) && !matches!(ch, '\n' | '\r'))
            else {
                continue;
            };
            let glyph = |at: usize| {
                part.run
                    .glyph_start
                    .saturating_add(u32::try_from(at).unwrap_or(u32::MAX))
            };
            let glyphs = Some((glyph(from.min(to)), glyph(from.max(to))));
            self.step(
                (ch, ch),
                Place {
                    item,
                    part: Some(index),
                    glyphs,
                    is_rtl,
                },
            );
        }
    }

    fn atomic(&mut self, s: &InlineScratch, item: usize, atom: Atomic) {
        let ends = if atom.grows { base_ends(s, atom) } else { None };
        let place = Place {
            item,
            part: None,
            glyphs: None,
            is_rtl: false,
        };
        self.step(ends.unwrap_or((OBJECT, OBJECT)), place);
    }
}

/// The first and the last character of a ruby column's base.
fn base_ends(s: &InlineScratch, atom: Atomic) -> Option<(char, char)> {
    let mark = ruby_mark(s, atom.bidi_offset)?;
    let base = s
        .collapsed_buf
        .get(mark.start as usize..(mark.start + mark.len) as usize)?;
    Some((base.chars().next()?, base.chars().next_back()?))
}

pub(super) fn is_justified(style: &BoxStyle, plan: Plan) -> bool {
    let is_stretched = plan.wrapped || style.text_align_last() == Some(TextAlign::Justify);
    is_stretched && line_align(style, plan) == TextAlign::Justify
}

/// The space that the gaps of a justified line share.
pub(super) fn free_space(style: &BoxStyle, plan: Plan) -> f32 {
    let used = (plan.used - hanging_space(style, plan)).max(0.0);
    (plan.band.1 - plan.band.0 - plan.indent - used).max(0.0)
}

/// Find the places in a line that grow, by ascending item and part.
pub(super) fn find_gaps(s: &mut InlineScratch, plan: Plan) {
    let mut gaps = std::mem::take(&mut s.gaps);
    gaps.clear();
    let mut walk = Walk { last: None, gaps };
    for at in plan.start..plan.end {
        match s.items[at] {
            Item::Text(text) if !text.conditional_hyphen => walk.text(s, at, text, plan.end),
            Item::Atomic(index) => {
                if let Some(atom) = s.atomics_pool.get(index as usize).copied() {
                    walk.atomic(s, at, atom);
                }
            }
            _ => {}
        }
    }
    s.gaps = walk.gaps;
}

/// Whether space goes before and after the ruby column at `item`, inside the column.
pub(super) fn column_ends(gaps: &[Gap], item: usize) -> (bool, bool) {
    let own = &gaps[range_of(gaps, (item, None))];
    (
        own.iter().any(|gap| gap.leading),
        own.iter().any(|gap| !gap.leading),
    )
}

/// The gaps of one part, or of a ruby column.
pub(super) fn range_of(gaps: &[Gap], key: (usize, Option<usize>)) -> std::ops::Range<usize> {
    let start = gaps.partition_point(|gap| (gap.item, gap.part) < key);
    let end = gaps.partition_point(|gap| (gap.item, gap.part) <= key);
    start..end
}

/// How many gaps the text of one item has.
pub(super) fn count_in_text(gaps: &[Gap], item: usize) -> usize {
    let start = gaps.partition_point(|gap| gap.item < item);
    gaps[start..]
        .iter()
        .take_while(|gap| gap.item == item)
        .filter(|gap| gap.is_in_text())
        .count()
}

/// Share `extra` among the gaps of a run.
pub(super) fn widen(glyphs: &mut [ShapedGlyph], gaps: &[Gap], run: &ShapedRun, extra: f32) {
    let share = extra / gaps.len().max(1) as f32;
    for gap in gaps {
        let index = gap
            .glyph
            .and_then(|glyph| glyph.checked_sub(run.glyph_start));
        let Some(glyph) = index.and_then(|index| glyphs.get_mut(index as usize)) else {
            continue;
        };
        *if run.is_vertical {
            &mut glyph.y_advance
        } else {
            &mut glyph.x_advance
        } += share;
        // A vertical run is drawn turned, so its x offset goes along the line as well.
        if gap.leading {
            glyph.x_offset += share;
        }
    }
}
