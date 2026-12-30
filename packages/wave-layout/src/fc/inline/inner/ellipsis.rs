// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What `text-overflow: ellipsis` leaves of a line. Boxes keep the place and the size that they
//! have without it. Only the glyphs and the atomic boxes behind the cut are not painted.

use super::{InlineScratch, Item, Visual, VisualItem, FIT_SLACK};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Shown {
    All,
    Glyphs(ShownGlyphs),
    Nothing,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ShownGlyphs {
    pub first: usize,
    pub count: usize,
    pub offset: f32,
    pub width: f32,
}

pub(super) struct Cut {
    /// One entry per visual of the line.
    pub shown: Vec<Shown>,
    /// Where the ellipsis starts.
    pub at: f32,
}

/// Where the line is and what it may fill, along the axis on which it is laid out from the left.
#[derive(Clone, Copy)]
pub(super) struct Room {
    pub line_start: f32,
    pub edge: f32,
    pub is_right_to_left: bool,
}

impl Cut {
    /// Cut the line where the first content does not fit in front of `room.edge`. The first
    /// content on the line always shows, clipped by the container.
    pub fn new(s: &InlineScratch, room: Room, ellipsis_width: f32) -> Self {
        let sign = if room.is_right_to_left { -1.0 } else { 1.0 };
        let mut shown = vec![Shown::All; s.visuals.len()];
        let mut near = room.line_start;
        if room.is_right_to_left {
            near += s.visuals.iter().map(|entry| entry.width).sum::<f32>();
        }
        let (mut at, mut has_content) = (None, false);
        for step in 0..s.order.len() {
            let position = if room.is_right_to_left {
                s.order.len() - 1 - step
            } else {
                step
            };
            let index = s.order[position];
            let entry = s.visuals[index];
            let far = near + sign * entry.width;
            if at.is_some() {
                shown[index] = Shown::Nothing;
            } else if is_content(s, entry) {
                let free = (room.edge - near) * sign;
                if entry.width > free + FIT_SLACK {
                    let (part, width) = fit(s, entry, free, room.is_right_to_left, !has_content);
                    shown[index] = part;
                    at = Some(near + sign * width);
                }
                has_content = true;
            }
            near = far;
        }
        let at = at.unwrap_or(if room.is_right_to_left {
            near.max(room.edge)
        } else {
            near.min(room.edge)
        });
        let at = if room.is_right_to_left {
            at - ellipsis_width
        } else {
            at
        };
        Self { shown, at }
    }
}

fn is_content(s: &InlineScratch, entry: VisualItem) -> bool {
    match entry.item {
        Visual::Atomic(_) => true,
        Visual::Edge(_) => false,
        Visual::Text(item, part) => match s.items.get(item) {
            Some(Item::Text(text)) => text
                .parts(&s.parts_pool)
                .get(part)
                .is_some_and(|part| !part.bidi_only),
            _ => false,
        },
    }
}

/// The part of an item that fits in `free`, and how wide that is.
fn fit(
    s: &InlineScratch,
    entry: VisualItem,
    free: f32,
    is_from_right: bool,
    is_first: bool,
) -> (Shown, f32) {
    let Visual::Text(item, part) = entry.item else {
        return if is_first {
            (Shown::All, entry.width)
        } else {
            (Shown::Nothing, 0.0)
        };
    };
    let Some(Item::Text(text)) = s.items.get(item) else {
        return (Shown::Nothing, 0.0);
    };
    let run = text.parts(&s.parts_pool)[part].run;
    let start = run.glyph_start as usize;
    let glyphs = s
        .shaped
        .glyphs
        .get(start..start.saturating_add(run.glyph_len as usize))
        .unwrap_or(&[]);
    let (mut width, mut count) = (0.0f32, 0usize);
    while count < glyphs.len() {
        let glyph = if is_from_right {
            &glyphs[glyphs.len() - 1 - count]
        } else {
            &glyphs[count]
        };
        let advance = if run.is_vertical {
            glyph.y_advance
        } else {
            glyph.x_advance
        };
        let must_show = is_first && count == 0;
        if width + advance > free + FIT_SLACK && !must_show {
            break;
        }
        width += advance;
        count += 1;
    }
    if count == 0 {
        return (Shown::Nothing, 0.0);
    }
    let (first, offset) = if is_from_right {
        (glyphs.len() - count, entry.width - width)
    } else {
        (0, 0.0)
    };
    let part = ShownGlyphs {
        first,
        count,
        offset,
        width,
    };
    (Shown::Glyphs(part), width)
}
