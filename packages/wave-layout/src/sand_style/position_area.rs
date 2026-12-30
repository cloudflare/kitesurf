// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The `position-area` tracks of an anchor box from a Sand computed style.

use sand::properties::ext::ExtValue;

use crate::style_extract::{AnchorArea, AreaTrack};

#[derive(Clone, Copy, Eq, PartialEq)]
enum Axis {
    None,
    Inferred,
    Horizontal,
    Vertical,
    X,
    Y,
    Block,
    Inline,
}

impl Axis {
    fn is_axisless(self) -> bool {
        matches!(self, Self::None | Self::Inferred)
    }
}

#[derive(Clone, Copy)]
struct Keyword {
    axis: Axis,
    track: AreaTrack,
}

/// Computed `position-area` keywords by axis and track; `none` names no area.
static GROUPS: &[(Axis, AreaTrack, &[&str])] = &[
    (Axis::None, AreaTrack::Center, &["center"]),
    (Axis::None, AreaTrack::SpanAll, &["span-all"]),
    (Axis::Inferred, AreaTrack::Start, &["start", "self-start"]),
    (Axis::Inferred, AreaTrack::End, &["end", "self-end"]),
    (
        Axis::Inferred,
        AreaTrack::SpanStart,
        &["span-start", "span-self-start"],
    ),
    (
        Axis::Inferred,
        AreaTrack::SpanEnd,
        &["span-end", "span-self-end"],
    ),
    (Axis::Horizontal, AreaTrack::Start, &["left"]),
    (Axis::Horizontal, AreaTrack::End, &["right"]),
    (Axis::Horizontal, AreaTrack::SpanStart, &["span-left"]),
    (Axis::Horizontal, AreaTrack::SpanEnd, &["span-right"]),
    (Axis::Vertical, AreaTrack::Start, &["top"]),
    (Axis::Vertical, AreaTrack::End, &["bottom"]),
    (Axis::Vertical, AreaTrack::SpanStart, &["span-top"]),
    (Axis::Vertical, AreaTrack::SpanEnd, &["span-bottom"]),
    (Axis::X, AreaTrack::Start, &["x-start", "self-x-start"]),
    (Axis::X, AreaTrack::End, &["x-end", "self-x-end"]),
    (
        Axis::X,
        AreaTrack::SpanStart,
        &["span-x-start", "span-self-x-start"],
    ),
    (
        Axis::X,
        AreaTrack::SpanEnd,
        &["span-x-end", "span-self-x-end"],
    ),
    (Axis::Y, AreaTrack::Start, &["y-start", "self-y-start"]),
    (Axis::Y, AreaTrack::End, &["y-end", "self-y-end"]),
    (
        Axis::Y,
        AreaTrack::SpanStart,
        &["span-y-start", "span-self-y-start"],
    ),
    (
        Axis::Y,
        AreaTrack::SpanEnd,
        &["span-y-end", "span-self-y-end"],
    ),
    (
        Axis::Block,
        AreaTrack::Start,
        &["block-start", "self-block-start"],
    ),
    (
        Axis::Block,
        AreaTrack::End,
        &["block-end", "self-block-end"],
    ),
    (
        Axis::Block,
        AreaTrack::SpanStart,
        &["span-block-start", "span-self-block-start"],
    ),
    (
        Axis::Block,
        AreaTrack::SpanEnd,
        &["span-block-end", "span-self-block-end"],
    ),
    (
        Axis::Inline,
        AreaTrack::Start,
        &["inline-start", "self-inline-start"],
    ),
    (
        Axis::Inline,
        AreaTrack::End,
        &["inline-end", "self-inline-end"],
    ),
    (
        Axis::Inline,
        AreaTrack::SpanStart,
        &["span-inline-start", "span-self-inline-start"],
    ),
    (
        Axis::Inline,
        AreaTrack::SpanEnd,
        &["span-inline-end", "span-self-inline-end"],
    ),
];

fn lookup(name: &str) -> Option<Keyword> {
    GROUPS
        .iter()
        .find_map(|&(axis, track, names)| names.contains(&name).then_some(Keyword { axis, track }))
}

fn keywords(value: Option<&ExtValue>) -> Option<(Keyword, Option<Keyword>)> {
    let value = value?;
    match value {
        ExtValue::Keyword("none") => None,
        ExtValue::Keyword(name) => Some((lookup(name)?, None)),
        ExtValue::List { items, .. } => {
            let [ExtValue::Keyword(first), ExtValue::Keyword(second)] = &items[..] else {
                return None;
            };
            Some((lookup(first)?, Some(lookup(second)?)))
        }
        _ => None,
    }
}

pub(crate) fn position_area(value: Option<&ExtValue>) -> Option<AnchorArea> {
    let (first, second) = keywords(value)?;
    let paired = second.is_some();
    let both_axisless =
        paired && first.axis.is_axisless() && second.is_some_and(|kw| kw.axis.is_axisless());
    let mut inline = AreaTrack::SpanAll;
    let mut block = AreaTrack::SpanAll;
    let mut inline_set = false;
    let mut block_set = false;
    let mut pending: Option<AreaTrack> = None;
    for (index, keyword) in [Some(first), second].into_iter().enumerate() {
        let Some(keyword) = keyword else { continue };
        if paired && !both_axisless && keyword.axis.is_axisless() {
            pending = Some(keyword.track);
            continue;
        }
        match keyword.axis {
            Axis::None | Axis::Inferred => {
                if !paired || index == 0 {
                    block = keyword.track;
                    block_set = true;
                }
                if !paired || index == 1 {
                    inline = keyword.track;
                    inline_set = true;
                }
            }
            Axis::Horizontal | Axis::X | Axis::Inline => {
                inline = keyword.track;
                inline_set = true;
            }
            Axis::Vertical | Axis::Y | Axis::Block => {
                block = keyword.track;
                block_set = true;
            }
        }
    }
    if let Some(track) = pending {
        if !inline_set {
            inline = track;
        } else if !block_set {
            block = track;
        }
    }
    Some(AnchorArea {
        inline_track: inline,
        block_track: block,
    })
}
