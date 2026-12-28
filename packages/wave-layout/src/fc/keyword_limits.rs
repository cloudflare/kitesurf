// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Minimum and maximum sizes that name the size of the content, such as `max-width: max-content`.
//! Whoever settles a size reads them from a copy of the style that has lengths in their place.

use super::LayoutCtx;
use crate::box_tree::BoxKind;
use crate::context::ConstraintSpace;
use crate::geometry::IntrinsicSizes;
use crate::style_extract::{layout_length, BoxSizing, BoxStyle, LengthPct, LengthPctAuto};
use crate::BoxId;

pub(crate) fn is_content_size(value: LengthPctAuto) -> bool {
    matches!(
        value,
        LengthPctAuto::MinContent | LengthPctAuto::MaxContent | LengthPctAuto::FitContent
    )
}

/// The minimum and maximum on the inline axis of the box, or on its block axis.
fn limits(style: &BoxStyle, inline: bool) -> [LengthPctAuto; 2] {
    if style.writing_mode.is_vertical() == inline {
        [style.min_height(), style.max_height()]
    } else {
        [style.min_width(), style.max_width()]
    }
}

fn set_limits(style: &mut BoxStyle, inline: bool, [min, max]: [LengthPctAuto; 2]) {
    let vertical = style.writing_mode.is_vertical() == inline;
    style.set_rare(|rare| {
        if vertical {
            rare.min_height = min;
            rare.max_height = max;
        } else {
            rare.min_width = min;
            rare.max_width = max;
        }
    });
}

pub(crate) fn has_block_limits(style: &BoxStyle) -> bool {
    limits(style, false).into_iter().any(is_content_size)
}

fn has_inline_limits(style: &BoxStyle) -> bool {
    let needs_room = |value| is_content_size(value) || value == LengthPctAuto::Stretch;
    limits(style, true).into_iter().any(needs_room)
}

/// Drop the limits that need the height of the content, for the layout that finds that height.
pub(crate) fn clear_block_limits(style: &mut BoxStyle) {
    let cleared = limits(style, false).map(|value| {
        if is_content_size(value) {
            LengthPctAuto::Auto
        } else {
            value
        }
    });
    set_limits(style, false, cleared);
}

/// Padding and borders on one axis of the box.
fn edges(style: &BoxStyle, inline: bool, basis: Option<f32>) -> f32 {
    let sides = if style.writing_mode.is_vertical() == inline {
        [0, 2]
    } else {
        [1, 3]
    };
    let side =
        |i: usize| style.padding()[i].resolve_or_zero(basis).max(0.0) + style.border[i].max(0.0);
    side(sides[0]) + side(sides[1])
}

fn inline_margins(style: &BoxStyle, basis: Option<f32>) -> f32 {
    let sides = if style.writing_mode.is_vertical() {
        [0, 2]
    } else {
        [1, 3]
    };
    let side = |i: usize| style.margin[i].resolve(basis).unwrap_or(0.0);
    side(sides[0]) + side(sides[1])
}

/// A size of the content box as the length that the style has to give for it.
fn length(style: &BoxStyle, content: f32, edges: f32) -> LengthPctAuto {
    LengthPctAuto::Px(layout_length(match style.box_sizing {
        BoxSizing::BorderBox => content + edges,
        BoxSizing::ContentBox => content,
    }))
}

impl LayoutCtx<'_> {
    /// Whether the box has limits that only its content or the room around it can tell.
    pub(crate) fn has_keyword_limits(&self, id: BoxId, style: &BoxStyle) -> bool {
        (has_inline_limits(style) || has_block_limits(style))
            && self.boxes.get(id).is_some_and(|node| {
                matches!(
                    node.kind,
                    BoxKind::Block
                        | BoxKind::InlineBlock
                        | BoxKind::Flex
                        | BoxKind::Grid
                        | BoxKind::Table
                        | BoxKind::TableCaption
                )
            })
    }

    /// The style of a box that lays itself out in `space`. A size that its container gives it has
    /// been through the limits already.
    #[inline(never)]
    pub(crate) fn own_limits(
        &mut self,
        id: BoxId,
        style: &BoxStyle,
        space: &ConstraintSpace,
    ) -> Option<Box<BoxStyle>> {
        if !self.has_keyword_limits(id, style) {
            return None;
        }
        let mut own = if space.used_inline.is_none() {
            self.with_inline_limits(id, style, space)
        } else {
            Box::new(style.clone())
        };
        if space.used_block.is_none() {
            self.set_block_limits(id, &mut own, space);
        }
        Some(own)
    }

    /// The style with lengths for the limits on the inline axis. Without a width around the box,
    /// `fit-content` and `stretch` limit nothing.
    #[inline(never)]
    pub(crate) fn with_inline_limits(
        &mut self,
        id: BoxId,
        style: &BoxStyle,
        space: &ConstraintSpace,
    ) -> Box<BoxStyle> {
        let mut own = Box::new(style.clone());
        if !has_inline_limits(style) {
            return own;
        }
        let local_space;
        let space = if space.writing_mode.is_vertical() == style.writing_mode.is_vertical() {
            space
        } else {
            local_space = super::block::reproject_space(space, style.writing_mode, style.direction);
            &local_space
        };
        let basis = space.pct_inline.or(Some(space.available.inline));
        let basis = basis.filter(|basis| basis.is_finite());
        let edges = edges(style, true, basis);
        let room = space.fixed_inline.unwrap_or(space.available.inline);
        let room = (room - inline_margins(style, basis) - edges).max(0.0);
        let sizes = self.content_sizes(id, space);
        let resolved = limits(style, true).map(|value| {
            let content = match value {
                LengthPctAuto::MinContent => sizes.min_content,
                LengthPctAuto::MaxContent => sizes.max_content,
                LengthPctAuto::FitContent if room.is_finite() => {
                    sizes.max_content.min(room).max(sizes.min_content)
                }
                LengthPctAuto::Stretch if room.is_finite() => room,
                _ => return value,
            };
            length(style, content, edges)
        });
        set_limits(&mut own, true, resolved);
        own
    }

    /// Put the height of the content in place of the limits on the block axis that name it.
    #[inline(never)]
    pub(crate) fn set_block_limits(
        &mut self,
        id: BoxId,
        style: &mut BoxStyle,
        space: &ConstraintSpace,
    ) {
        let is_table = self
            .boxes
            .get(id)
            .is_some_and(|node| node.kind == BoxKind::Table);
        if is_table || !has_block_limits(style) {
            return;
        }
        let border_box = self.content_height(id, style, space);
        let edges = edges(
            style,
            false,
            space.pct_inline.or(Some(space.available.inline)),
        );
        let height = length(style, (border_box - edges).max(0.0), edges);
        let resolved = limits(style, false).map(|value| {
            if is_content_size(value) {
                height
            } else {
                value
            }
        });
        set_limits(style, false, resolved);
    }

    /// The border box of `id` on its block axis if only the content decides it.
    pub(crate) fn content_height(
        &mut self,
        id: BoxId,
        style: &BoxStyle,
        space: &ConstraintSpace,
    ) -> f32 {
        let mut space = ConstraintSpace {
            used_block: None,
            fixed_block: None,
            definite_block: false,
            ..space.clone()
        };
        space.set_content_sized(Some(id));
        space.set_grown_box(None);
        space.set_fragmentainer_block_size(None);
        self.probe(id, &space).block_size(style.writing_mode)
    }

    fn content_sizes(&mut self, id: BoxId, space: &ConstraintSpace) -> IntrinsicSizes {
        let mut space = space.clone();
        space.ignore_preferred_inline = true;
        let sizes = self.measure_intrinsic(id, &space);
        IntrinsicSizes {
            min_content: sizes.min_content.max(0.0),
            max_content: sizes.max_content.max(sizes.min_content).max(0.0),
        }
    }

    /// Hold the measured `sizes` of a box within its limits that name the size of its content.
    #[inline(never)]
    pub(super) fn limit_sizes(
        &mut self,
        id: BoxId,
        space: &ConstraintSpace,
        sizes: IntrinsicSizes,
    ) -> IntrinsicSizes {
        let boxes = self.boxes;
        let Some(style) = boxes.style(id) else {
            return sizes;
        };
        let values = limits(style, true);
        if space.ignore_preferred_inline
            || !values.into_iter().any(is_content_size)
            || !self.has_keyword_limits(id, style)
        {
            return sizes;
        }
        if style
            .padding()
            .iter()
            .any(|value| !matches!(value, LengthPct::Px(_)))
        {
            self.reads_room = true;
        }
        let content = self.content_sizes(id, space);
        let edges = edges(style, true, space.pct_inline);
        let [least, most] = values.map(|value| match value {
            LengthPctAuto::MinContent => Some((content.min_content, content.min_content)),
            LengthPctAuto::MaxContent => Some((content.max_content, content.max_content)),
            LengthPctAuto::FitContent => Some((content.min_content, content.max_content)),
            _ => value.resolve(None).map(|value| {
                let value = match style.box_sizing {
                    BoxSizing::BorderBox => (value - edges).max(0.0),
                    BoxSizing::ContentBox => value.max(0.0),
                };
                (value, value)
            }),
        });
        let least = least.unwrap_or((0.0, 0.0));
        let most = most.unwrap_or((f32::INFINITY, f32::INFINITY));
        let min_content = sizes.min_content.min(most.0).max(least.0);
        let max_content = sizes.max_content.min(most.1).max(least.1);
        IntrinsicSizes {
            min_content,
            max_content: max_content.max(min_content),
        }
    }
}
