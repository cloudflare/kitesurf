//! Outside list marker placement, struts and lines.

#[cfg(test)]
use super::MARKER_STRUTS;
use super::{inline, replaced_oof, relative_offset, LayoutCtx};
use crate::box_tree::{BoxKind, BoxNode};
use crate::context::{ConstraintSpace, ExclusionSpace};
use crate::fragment::{Fragment, FragmentPayload, FragmentTree};
use crate::geometry::{Direction, LogicalPoint, LogicalRect, WritingMode};
use crate::style_extract::{BoxStyle, DisplayMode, ListStyleType, PositionKind};
use crate::{BoxId, FragmentId};

const SYMBOL_MARKER_GAP: f32 = 8.0; // A 7px marker padding plus one.
pub(crate) const DISCLOSURE_MARKER_EM: f32 = 0.66;

impl<'a> LayoutCtx<'a> {
    /// The item lays its marker out after its own content, because the marker follows the first
    /// line; keeping it out of the out-of-flow candidates lets a clean item be reused whole.
    #[cold]
    #[inline(never)]
    pub(super) fn layout_outside_marker(
        &mut self,
        item: BoxId,
        item_frag: FragmentId,
        space: &ConstraintSpace,
    ) {
        let boxes = self.boxes;
        let Some(marker) = self.outside_marker(item) else {
            return;
        };
        let (Some(item_style), Some(style)) = (boxes.style(item), boxes.style(marker)) else {
            return;
        };
        let Some(item_fragment) = self.fragments.get(item_frag) else {
            return;
        };
        let (mode, direction) = (item_style.writing_mode, item_style.direction);
        let container = item_fragment.border_size();
        let content = content_origin(item_fragment, self.fragments, mode, direction);
        let line = self.first_marker_line(item_frag, mode, direction);
        let mut marker_space = ConstraintSpace::for_viewport(
            container.width,
            container.height,
            mode,
            style.direction,
            space.quirks_mode,
        );
        let inline_size = match crate::fc::text_sizes::lookup(&self.text_sizes, marker) {
            Some(record) => record.content_width,
            None => self.measure_intrinsic(marker, &marker_space).max_content,
        };
        marker_space.used_inline = Some(inline_size);
        let frag = self.layout_child(marker, &marker_space, &mut ExclusionSpace::new());
        let image = self.marker_image(marker);
        let own_baseline = match image {
            Some((above, _)) => Some(above),
            None => self
                .first_marker_line(frag, mode, direction)
                .map(|line| line.baseline),
        };
        let lead = match (image, line) {
            (Some((above, _)), None) => self.marker_strut(marker).ascent - above,
            _ => 0.0,
        };
        let gap = self.fragments.get(frag).map_or(0.0, |fragment| {
            let margin = fragment.margin(self.fragments);
            margin.to_logical(mode, direction).inline_end
        });
        let edge = line.map_or(content.inline, |line| content.inline.max(line.float_edge));
        let inline = match symbol_marker_box(style, &self.text.fonts) {
            Some((distance, width)) => edge - distance + (width - inline_size) * 0.5,
            None => edge - gap - inline_size,
        };
        let Some(fragment) = self.fragments.get_mut(frag) else {
            return;
        };
        let origin = LogicalPoint {
            inline,
            block: content.block + lead,
        };
        let size = fragment.border_size().to_logical(mode);
        let placed = LogicalRect { origin, size }.to_physical(container, mode, direction);
        fragment.border_rect.x = placed.x;
        fragment.border_rect.y = placed.y;
        if let (Some(line), Some(own_baseline)) = (line, own_baseline) {
            let block = line.baseline - own_baseline;
            if mode.is_vertical() {
                fragment.border_rect.x = block;
            } else {
                fragment.border_rect.y = block;
            }
        }
        self.fragments.prepend_child(item_frag, frag);
        if let Some(item) = self.fragments.get_mut(item_frag) {
            item.set_marker_child(true);
        }
    }

    fn outside_marker(&self, item: BoxId) -> Option<BoxId> {
        let boxes = self.boxes;
        boxes
            .children(item)
            .find(|&id| boxes.get(id).is_some_and(BoxNode::is_outside_marker))
    }

    /// The outside marker that takes part in the first line of `item`. Terminal rows all have the
    /// height of a cell, so there a marker must not change the height of its item.
    pub(super) fn line_marker(&self, item: BoxId) -> Option<BoxId> {
        let node = self.boxes.get(item)?;
        let display = self.boxes.style_by_id(node.style_id).display;
        let is_item = node.kind == BoxKind::Block && display == DisplayMode::ListItem;
        if self.has_cell_rows || !is_item {
            return None;
        }
        self.outside_marker(item)
    }

    /// Whether lines of `marker` and `other` have the same strut, so that the marker fits without
    /// being measured. Most markers inherit their font and line height, and lists are common.
    pub(super) fn shares_strut(&self, marker: BoxId, other: BoxId) -> bool {
        let (Some(a), Some(b)) = (self.boxes.style(marker), self.boxes.style(other)) else {
            return false;
        };
        let node = self.boxes.get(marker);
        if node.is_some_and(BoxNode::is_marker_image) {
            return false;
        }
        a.font_size == b.font_size
            && a.line_height == b.line_height
            && a.font_weight == b.font_weight
            && a.font_style == b.font_style
            && a.font_stretch() == b.font_stretch()
            && a.generic_family == b.generic_family
            && a.font_families == b.font_families
    }

    /// Measure the line box of `marker` from its own font and line height. Fallback fonts do not
    /// count: finding them takes a layout of the marker, which no item should have to wait for.
    pub(super) fn marker_strut(&self, marker: BoxId) -> MarkerStrut {
        #[cfg(test)]
        MARKER_STRUTS.with(|count| count.set(count.get() + 1));
        let Some(style) = self.boxes.style(marker) else {
            return MarkerStrut::default();
        };
        let (ascent, _, size) = inline::style_metrics(&self.text.fonts, style);
        let ascent = if style.writing_mode.is_vertical() {
            size * 0.5
        } else {
            ascent
        };
        let Some((above, image)) = self.marker_image(marker) else {
            return MarkerStrut { ascent, size };
        };
        let below = (size - ascent).max(image - above);
        let ascent = ascent.max(above);
        MarkerStrut {
            ascent,
            size: ascent + below,
        }
    }

    /// Height of the line that `marker` makes when the item has no other: as high over the
    /// baseline as the taller of marker and item, and as far under it as the item.
    pub(crate) fn marker_line_size(&self, marker: BoxId) -> f32 {
        let strut = self.marker_strut(marker);
        let item = self.boxes.get(marker).and_then(|node| node.parent);
        let Some(item) = item.and_then(|item| self.boxes.style(item)) else {
            return strut.size;
        };
        if item.writing_mode.is_vertical() || self.marker_image(marker).is_some() {
            return strut.size;
        }
        let (over, under, _) = inline::style_metrics(&self.text.fonts, item);
        over.max(strut.ascent) + under
    }

    /// Find the line an outside marker of `id` aligns with. Replaced blocks have no line, and
    /// relative positioning moves a child without moving the marker.
    pub(super) fn first_marker_line(
        &self,
        id: FragmentId,
        mode: WritingMode,
        direction: Direction,
    ) -> Option<MarkerLine> {
        let fragment = self.fragments.get(id)?;
        let size = fragment.border_size();
        if let Some(line) = self.fragments.lines_for(fragment).first() {
            let start = line.rect.to_logical(size, mode, direction).origin.inline;
            let content = content_origin(fragment, self.fragments, mode, direction);
            let is_beside_float = start > content.inline + 1e-3;
            return Some(MarkerLine {
                baseline: if mode.is_vertical() {
                    line.rect.x + line.rect.width * 0.5
                } else {
                    line.rect.y + line.ascent
                },
                float_edge: if is_beside_float { start } else { 0.0 },
                strut_of: (!mode.is_vertical()).then_some(fragment.box_id),
            });
        }
        let kind = self.boxes.get(fragment.box_id)?.kind;
        let is_evicted = matches!(fragment.payload(), FragmentPayload::EvictedInline { .. });
        if is_evicted || !matches!(kind, BoxKind::Block | BoxKind::AnonymousBlock) {
            if mode.is_vertical() || kind == BoxKind::Replaced {
                return None;
            }
            return fragment.first_baseline().map(|baseline| MarkerLine {
                baseline,
                float_edge: 0.0,
                strut_of: is_evicted.then_some(fragment.box_id),
            });
        }
        self.fragments.children(id).find_map(|child_id| {
            let child = self.fragments.get(child_id)?;
            let style = self.boxes.style(child.box_id)?;
            if child.is_float()
                || matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
            {
                return None;
            }
            let mut line = self.first_marker_line(child_id, mode, direction)?;
            let rect = child.border_rect;
            let (shift_x, shift_y) =
                relative_offset(style, Some(size.width), None, style.direction);
            let offset = if mode.is_vertical() {
                rect.x - shift_x
            } else {
                rect.y - shift_y
            };
            line.baseline += offset;
            if offset < 0.0 {
                line.strut_of = None;
            }
            if line.float_edge > 0.0 {
                line.float_edge += rect.to_logical(size, mode, direction).origin.inline;
            }
            Some(line)
        })
    }

    /// Extent above the baseline and block size of a marker image, `None` for marker text. An image
    /// stands on the baseline, except in vertical text, where the baseline is central.
    fn marker_image(&self, marker: BoxId) -> Option<(f32, f32)> {
        let node = self.boxes.get(marker)?;
        if !node.is_marker_image() {
            return None;
        }
        let style = self.boxes.style_by_id(node.style_id);
        let meta = *self.boxes.meta_of(marker, node);
        let meta = replaced_oof::marker_image_metadata(meta, style, &self.text.fonts);
        if style.writing_mode.is_vertical() {
            let width = meta.natural_width?;
            return Some((width * 0.5, width));
        }
        let height = meta.natural_height?;
        Some((height, height))
    }
}

/// The line an outside marker aligns with: its baseline, or centre in vertical text, on the
/// physical block axis, and its logical start when a float narrows it, else zero.
#[derive(Clone, Copy)]
pub(super) struct MarkerLine {
    pub(super) baseline: f32,
    float_edge: f32,
    pub(super) strut_of: Option<BoxId>, // Set if the strut is known to fit above `baseline`.
}

/// The line box of an outside marker on the block axis: the extent above its baseline, which is
/// central in vertical text, and its size. It merges into the first line of the item.
#[derive(Clone, Copy, Default)]
pub(super) struct MarkerStrut {
    pub(super) ascent: f32,
    size: f32,
}

fn content_origin(
    fragment: &Fragment,
    fragments: &FragmentTree,
    mode: WritingMode,
    direction: Direction,
) -> LogicalPoint {
    let padding = fragment.padding(fragments).to_logical(mode, direction);
    let border = fragment.border(fragments).to_logical(mode, direction);
    LogicalPoint {
        inline: padding.inline_start + border.inline_start,
        block: padding.block_start + border.block_start,
    }
}

/// Distance before the content edge and inline size of the box a symbol is drawn in. The
/// glyph is centred there because fonts disagree on a bullet's advance and side bearings.
fn symbol_marker_box(
    style: &BoxStyle,
    fonts: &wave_text::fonts::FontRegistry,
) -> Option<(f32, f32)> {
    let (offset, size) = match style.list_style_type() {
        ListStyleType::Disc | ListStyleType::Circle | ListStyleType::Square => {
            let ascent = inline::style_font_metrics(fonts, style).ascent.round();
            let offset = (ascent * 2.0 / 3.0).floor();
            (offset, ((offset + 1.0) / 2.0).floor() + 2.0)
        }
        ListStyleType::DisclosureOpen | ListStyleType::DisclosureClosed => {
            let size = style.font_size * DISCLOSURE_MARKER_EM;
            (size, size)
        }
        _ => return None,
    };
    Some((offset + SYMBOL_MARKER_GAP, size))
}
