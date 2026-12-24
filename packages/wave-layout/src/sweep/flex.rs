// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Flex geometry in order-modified document order. Only the caller knows what an item contains.

use crate::context::{ConstraintSpace, OofStaticPosition};
use crate::fc::flex::helpers::{
    justify, logical_f32, align_lines, align_offset, aligns_by_baseline, aligns_safely,
    assign_column_offsets, box_border_size, build_lines, clamp_size, effective_align, flex_line,
    is_oof, logical_margins, line_extent, line_hyp_extent, margin_sum, relative_offset,
    resolve_box, resolve_len, stretched_row_cross, AxisCtx,
};
use crate::fc::flex::{Item, Line, EPS};
use crate::geometry::{
    Direction, LogicalEdges, LogicalPoint, LogicalRect, LogicalSize, PhysicalEdges, PhysicalRect,
    PhysicalSize,
};
use crate::style_extract::{
    AlignValue, BoxSizing, BoxStyle, FlexDirection, FlexWrap, LengthPctAuto, OverflowMode,
};
use crate::BoxId;

#[derive(Clone, Copy, Default)]
pub(super) struct ItemSize {
    pub block: f32,
    pub first: Option<f32>,
    pub last: Option<f32>,
}

#[derive(Clone, Copy)]
pub(super) struct ItemInfo {
    pub ratio: Option<f32>,
    pub fills_available: bool,
    pub table: bool,
    pub replaced: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Intrinsic {
    Content,
    Preferred,
    TableFloor,
}

pub(super) trait ItemSizes {
    fn info(&self, item: usize) -> ItemInfo;
    fn style(&self, item: usize) -> &BoxStyle;
    // Intrinsic sizes and used constraints are content sizes, as in the flex helpers. The
    // measured block size includes the edges: subtracting and adding them can lose a bit.
    fn intrinsic(&mut self, item: usize, stretch: Option<f32>, kind: Intrinsic) -> (f32, f32);
    fn at(&mut self, item: usize, inline: f32, block: Option<f32>) -> ItemSize;
    fn notices_height(&mut self, item: usize, given: bool) -> bool;
}

#[derive(Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum Refusal {
    Direction,
    Percentage,
    Ratio,
    Missing,
}

pub(super) struct Container<'a> {
    pub style: &'a BoxStyle,
    pub inline: f32,
    pub block: Option<f32>,
    pub resolved_limits: Option<(f32, f32)>,
    /// Positioned children resolve their height against the incoming basis, not the flex height.
    pub pct_block: Option<f32>,
    // Container padding resolves against its parent, not its own content width.
    pub origin: (f32, f32),
    pub edges: f32,
    pub physical: PhysicalSize,
    pub main_reverse: bool,
    pub cross_reverse: bool,
}

/// The last space asked for one item of a flex container.
pub(super) struct Space {
    pub generation: u32,
    pub inline: f32,
    pub block: Option<f32>,
    pub space: ConstraintSpace,
}

#[derive(Default)]
pub(super) struct Scratch {
    pub(super) items: Vec<Item>,
    lines: Vec<Line>,
    pub(super) measured: Vec<Option<ItemSize>>,
    tables: Vec<bool>,
    pub(super) stretches: Vec<bool>,
    aligns: Vec<AlignValue>,
    pub rects: Vec<PhysicalRect>,
    pub margins: Vec<PhysicalEdges>,
    pub positioned: Vec<OofStaticPosition>,
    pub spaces: Vec<Space>,
    pub generation: u32,
}

impl Scratch {
    /// Keep the exact content sizes. Subtracting edges from the rect can lose a bit.
    pub(super) fn constraint(
        &self,
        container: &Container<'_>,
        item: &Item,
        stretches: bool,
        measured: Option<ItemSize>,
    ) -> (f32, Option<f32>) {
        let (inline, height) = container.axes(item.target, item.cross);
        // A non-stretched row item keeps its natural layout. Giving it that same height
        // again would make percentages inside it definite for the first time.
        if container.row()
            && !stretches
            && item.cross_prop.is_none()
            && item.ratio.is_none()
            && measured.is_some_and(|m| m.block == item.border_cross)
        {
            return (inline, None);
        }
        let given = container.row()
            || container.block.is_some()
            || item.main_definite
            || (item.target - item.base).abs() > EPS;
        (inline, given.then_some(height))
    }
}

fn check_style(style: &BoxStyle) -> Result<(), Refusal> {
    if style.writing_mode.is_vertical() {
        return Err(Refusal::Direction);
    }
    Ok(())
}

fn intrinsic_keyword(value: LengthPctAuto) -> bool {
    matches!(
        value,
        LengthPctAuto::MinContent
            | LengthPctAuto::MaxContent
            | LengthPctAuto::FitContent
            | LengthPctAuto::CalcSize { .. }
    )
}

fn keyword_size(
    value: LengthPctAuto,
    (min, max): (f32, f32),
    available: f32,
    fallback: f32,
) -> f32 {
    match value {
        LengthPctAuto::MinContent => min,
        LengthPctAuto::MaxContent => max,
        LengthPctAuto::FitContent => max.min(available).max(min),
        LengthPctAuto::CalcSize { .. } => value
            .calc_size_basis(min, max, available, Some(available))
            .unwrap_or(fallback),
        _ => fallback,
    }
}

fn stretch(item: &Item, style: &BoxStyle) -> bool {
    effective_align(item.align_self, style.align_items()) == AlignValue::Stretch
        && item.cross_auto
        && item.cross_margin.iter().all(Option::is_some)
}

fn axes_of<T>(row: bool, inline: T, block: T) -> (T, T) {
    if row {
        (inline, block)
    } else {
        (block, inline)
    }
}

impl Container<'_> {
    fn row(&self) -> bool {
        matches!(
            self.style.flex_direction(),
            FlexDirection::Row | FlexDirection::RowReverse
        )
    }

    fn axes<T>(&self, inline: T, block: T) -> (T, T) {
        axes_of(self.row(), inline, block)
    }

    #[inline(never)]
    fn item(
        &self,
        i: usize,
        sizes: &mut impl ItemSizes,
        info: ItemInfo,
        measured: &mut Option<ItemSize>,
    ) -> Result<Item, Refusal> {
        let row = self.row();
        let s = sizes.style(i);
        let (grow, shrink, align_self) = (
            s.flex_grow().max(0.0),
            s.flex_shrink().max(0.0),
            s.align_self(),
        );
        let pad = s.padding().map(|v| v.resolve(self.inline).max(0.0));
        let border = s.border.map(|v| v.max(0.0));
        let edge = |k: usize| pad[k] + border[k];
        let (main_pb, cross_pb) = axes_of(row, edge(3) + edge(1), edge(0) + edge(2));
        let margin = logical_margins(
            s.margin.map(|v| resolve_len(v, Some(self.inline))),
            self.style.writing_mode,
            self.style.direction,
        );
        let (mut main_margin, mut cross_margin) =
            axes_of(row, [margin[0], margin[1]], [margin[2], margin[3]]);
        if self.main_reverse {
            main_margin.swap(0, 1);
        }
        if self.cross_reverse {
            cross_margin.swap(0, 1);
        }
        let (main_basis, cross_basis) = axes_of(row, Some(self.inline), self.block);
        let (main_style, cross_style) = axes_of(row, s.width, s.height);
        let (main_min, cross_min) = axes_of(row, s.min_width(), s.min_height());
        let (main_max, cross_max) = axes_of(row, s.max_width(), s.max_height());
        let (overflow, _) = axes_of(row, s.overflow_x, s.overflow_y);
        let main = |v| resolve_box(v, main_basis, main_pb, s.box_sizing);
        let cross = |v| resolve_box(v, cross_basis, cross_pb, s.box_sizing);
        let preferred = main(main_style);
        let ratio = s
            .aspect_ratio()
            .or(info.ratio)
            .filter(|r| r.is_finite() && *r > 0.0);
        let fixed = main(s.flex_basis()).or(preferred);
        let mut min_main = main(main_min).unwrap_or(0.0);
        let max_main = main(main_max).unwrap_or(f32::INFINITY).max(min_main);
        let mut min_cross = cross(cross_min).unwrap_or(0.0);
        let max_cross = cross(cross_max).unwrap_or(f32::INFINITY).max(min_cross);
        let cross_prop = if cross_style == LengthPctAuto::Stretch {
            cross_basis.map(|basis| (basis - cross_pb - margin_sum(cross_margin)).max(0.0))
        } else {
            cross(cross_style)
        };
        let keyword = if intrinsic_keyword(s.flex_basis()) {
            s.flex_basis()
        } else {
            main_style
        };
        let intrinsic_min = intrinsic_keyword(main_min);
        let auto_min =
            main_min.is_auto() && matches!(overflow, OverflowMode::Visible | OverflowMode::Clip);
        let stretched = if row {
            stretched_row_cross(self.style, s, self.block, cross_pb, cross_margin)
        } else {
            None
        };
        let transferred =
            ratio
                .zip(cross_prop.or(stretched))
                .map(|(r, value)| if row { value * r } else { value / r });
        let fill = row && info.fills_available && main_style.is_auto();
        let basis = fixed
            .or(transferred)
            .or_else(|| fill.then(|| (self.inline - main_pb - margin_sum(main_margin)).max(0.0)));
        let can_shrink = s.flex_shrink() > 0.0 || fixed != preferred || preferred.is_none();
        let needs_min = auto_min && can_shrink && preferred != Some(0.0) && max_main > 0.0;
        let mut cross_pre = 0.0;
        let (min, max) = if row {
            let content = if needs_min {
                Some(sizes.intrinsic(i, stretched, Intrinsic::Content))
            } else {
                None
            };
            let max = if basis.is_some() && !intrinsic_min {
                0.0
            } else {
                let preferred_sizes = content
                    .filter(|_| !info.replaced && !info.table && main_style.is_auto())
                    .unwrap_or_else(|| sizes.intrinsic(i, stretched, Intrinsic::Preferred));
                if intrinsic_min {
                    min_main = min_main.max(keyword_size(
                        main_min,
                        preferred_sizes,
                        self.inline,
                        preferred_sizes.1,
                    ));
                }
                keyword_size(keyword, preferred_sizes, self.inline, preferred_sizes.1)
            };
            (content.map_or(0.0, |v| v.0), max)
        } else {
            let fills = effective_align(align_self, self.style.align_items())
                == AlignValue::Stretch
                && cross_style.is_auto()
                && cross_margin.iter().all(Option::is_some)
                && self.style.flex_wrap() == FlexWrap::NoWrap;
            let width = if let Some(width) = cross_prop {
                width
            } else if fills || (info.fills_available && cross_style.is_auto()) {
                (self.inline - cross_pb - margin_sum(cross_margin)).max(0.0)
            } else {
                let (min, max) = sizes.intrinsic(i, None, Intrinsic::Preferred);
                let fit = max.max(0.0).min(self.inline.max(min.max(0.0)));
                keyword_size(cross_style, (min, max), self.inline, fit).max(0.0)
            };
            cross_pre = clamp_size(width, min_cross, max_cross);
            if basis.is_none() || needs_min || intrinsic_min || (info.table && ratio.is_none()) {
                let size = sizes.at(i, cross_pre, None);
                *measured = Some(size);
                let content = (size.block - main_pb).max(0.0);
                if intrinsic_min {
                    min_main = min_main.max(content);
                }
                (content, content)
            } else {
                (0.0, 0.0)
            }
        };
        if needs_min {
            min_main = min_main.max(min.min(max_main).min(preferred.unwrap_or(f32::INFINITY)));
        }
        if info.table {
            let floor = sizes.intrinsic(i, None, Intrinsic::TableFloor).0;
            if row {
                min_main = min_main.max(floor);
            } else {
                min_cross = min_cross.max(floor);
                if ratio.is_none() {
                    min_main = min_main.max(min);
                }
            }
        }
        let base = basis.unwrap_or(max.max(0.0));
        let hyp = clamp_size(base, min_main, max_main);
        Ok(Item {
            box_id: BoxId::from_index(i as u32).ok_or(Refusal::Missing)?,
            pad,
            border,
            main_pb,
            cross_pb,
            main_margin,
            cross_margin,
            base,
            hyp,
            min_main,
            max_main,
            min_cross,
            max_cross,
            grow,
            shrink,
            target: hyp,
            cross: 0.0,
            cross_prop,
            ratio,
            frag: None,
            frozen: false,
            violation: 0.0,
            align_self,
            border_main: hyp + main_pb,
            border_cross: cross_pb,
            baseline: 0.0,
            last_baseline: 0.0,
            cross_pre,
            block_offset: 0.0,
            cross_auto: cross_style.is_auto(),
            main_definite: fixed.is_some(),
            ortho_cross: None,
            tried: Default::default(),
            keeps_own: false,
            waiting: (0, 0),
        })
    }

    fn cross_axis(&self) -> AxisCtx {
        let mode = self.style.writing_mode;
        let dir = self.style.direction;
        AxisCtx {
            is_inline: !self.row(),
            reverse: self.cross_reverse,
            mode,
            dir,
            item_mode: mode,
            item_dir: dir,
        }
    }

    fn limit(&self, v: LengthPctAuto) -> Option<f32> {
        let border = box_border_size(self.style, v.resolve(None)?.max(0.0), self.edges);
        Some((border - self.edges).max(0.0))
    }

    #[cold]
    #[inline(never)]
    fn static_position(
        &self,
        i: usize,
        block: f32,
        sizes: &mut impl ItemSizes,
    ) -> OofStaticPosition {
        let s = sizes.style(i);
        let (mode, dir) = (self.style.writing_mode, self.style.direction);
        let edges = logical_f32(
            std::array::from_fn(|k| {
                s.padding()[k].resolve(self.inline).max(0.0) + s.border[k].max(0.0)
            }),
            mode,
            dir,
        );
        let margin = logical_margins(
            s.margin.map(|m| resolve_len(m, Some(self.inline))),
            mode,
            dir,
        );
        let m_inline = [margin[0].unwrap_or(0.0), margin[1].unwrap_or(0.0)];
        let m_block = [margin[2].unwrap_or(0.0), margin[3].unwrap_or(0.0)];
        let pb_i = edges[0] + edges[1];
        let pb_b = edges[2] + edges[3];
        let to_content = |v: f32, inset: f32| match s.box_sizing {
            BoxSizing::BorderBox => (v.max(0.0) - inset).max(0.0),
            BoxSizing::ContentBox => v.max(0.0),
        };
        let w_prop = resolve_len(s.width, Some(self.inline)).map(|v| to_content(v, pb_i));
        let h_prop = resolve_len(s.height, self.pct_block).map(|v| to_content(v, pb_b));
        let (item_mode, item_dir) = (s.writing_mode, s.direction);
        let align = effective_align(s.align_self(), self.style.align_items());
        let safe = aligns_safely(s, self.style);
        let (min, max) = sizes.intrinsic(i, None, Intrinsic::Preferred);
        let avail = (self.inline - pb_i - m_inline[0] - m_inline[1]).max(0.0);
        let inline = w_prop.unwrap_or_else(|| max.max(min).max(0.0).min(avail));
        let border_i = inline + pb_i;
        let border_b = match h_prop {
            Some(v) => v + pb_b,
            None => sizes.at(i, inline, None).block,
        };
        let (main_size, cross_size) = self.axes(self.inline, block);
        let (main_m, cross_m) = self.axes(m_inline, m_block);
        let (main_border, cross_border) = self.axes(border_i, border_b);
        let free_main = main_size - (main_border + main_m[0] + main_m[1]);
        let free_cross = cross_size - (cross_border + cross_m[0] + cross_m[1]);
        let (justify_offset, _) = justify(
            (
                self.style.justify_content(),
                self.style.justify_content_safe(),
            ),
            free_main,
            1,
            AxisCtx {
                is_inline: self.row(),
                reverse: self.main_reverse,
                mode,
                dir,
                item_mode,
                item_dir,
            },
        );
        let cross_offset = align_offset(
            (align, safe),
            free_cross,
            0.0,
            0.0,
            0.0,
            false,
            AxisCtx {
                is_inline: !self.row(),
                reverse: self.cross_reverse,
                mode,
                dir,
                item_mode,
                item_dir,
            },
        );
        let main_logical = if self.main_reverse {
            main_size - (justify_offset + main_border)
        } else {
            justify_offset
        };
        let cross_logical = if self.cross_reverse {
            cross_size - (cross_offset + cross_border)
        } else {
            cross_offset
        };
        let (inline_pos, block_pos) = if self.row() {
            (main_logical, cross_logical)
        } else {
            (cross_logical, main_logical)
        };
        let margin_box = LogicalRect {
            origin: LogicalPoint {
                inline: self.origin.0 + inline_pos,
                block: self.origin.1 + block_pos,
            },
            size: LogicalSize {
                inline: border_i + m_inline[0] + m_inline[1],
                block: border_b + m_block[0] + m_block[1],
            },
        };
        let rect = margin_box.to_physical(self.physical, mode, dir);
        let main_center = matches!(self.style.justify_content(), AlignValue::Center);
        let cross_center = align == AlignValue::Center;
        let (center_i, center_b) = if self.row() {
            (
                main_center.then_some(self.origin.0 + self.inline * 0.5),
                cross_center.then_some(self.origin.1 + block * 0.5),
            )
        } else {
            (
                cross_center.then_some(self.origin.0 + self.inline * 0.5),
                main_center.then_some(self.origin.1 + block * 0.5),
            )
        };
        let center_phys = LogicalRect {
            origin: LogicalPoint {
                inline: center_i.unwrap_or(0.0),
                block: center_b.unwrap_or(0.0),
            },
            size: LogicalSize::default(),
        }
        .to_physical(self.physical, mode, dir);
        let (x_center, y_center) = if mode.is_vertical() {
            (
                center_b.map(|_| center_phys.x),
                center_i.map(|_| center_phys.y),
            )
        } else {
            (
                center_i.map(|_| center_phys.x),
                center_b.map(|_| center_phys.y),
            )
        };
        OofStaticPosition {
            x: rect.x,
            y: rect.y,
            x_center,
            y_center,
            ..OofStaticPosition::default()
        }
    }

    /// In-flow items in flex order, followed by positioned children in tree order.
    #[inline(never)]
    pub fn layout(
        &self,
        total: usize,
        sizes: &mut impl ItemSizes,
        scratch: &mut Scratch,
    ) -> Result<ItemSize, Refusal> {
        let style = self.style;
        let row = self.row();
        check_style(style)?;
        if style.aspect_ratio().is_some() && self.block.is_none() {
            return Err(Refusal::Ratio);
        }
        if self.block.is_none()
            && self.resolved_limits.is_none()
            && [style.height, style.min_height(), style.max_height()]
                .into_iter()
                .any(LengthPctAuto::has_percentage)
        {
            return Err(Refusal::Percentage);
        }
        let mut count = total;
        for i in 0..total {
            let s = sizes.style(i);
            check_style(s)?;
            if is_oof(s) {
                count = count.min(i);
            } else if i >= count {
                return Err(Refusal::Missing);
            }
        }
        scratch.positioned.clear();
        scratch.rects.clear();
        scratch.rects.resize(count, PhysicalRect::default());
        scratch.margins.clear();
        scratch.margins.resize(count, PhysicalEdges::default());
        scratch.measured.clear();
        scratch.measured.resize(count, None);
        self.build_items(count, sizes, scratch)?;
        let Scratch {
            items,
            lines,
            measured,
            tables,
            stretches,
            aligns,
            rects,
            margins,
            positioned,
            ..
        } = scratch;
        lines.clear();
        let (gap, cross_gap) = axes_of(
            row,
            style.column_gap().resolve(self.inline).max(0.0),
            style.row_gap().resolve(self.block.unwrap_or(0.0)).max(0.0),
        );
        let (min, max) = self.resolved_limits.unwrap_or_else(|| {
            (
                self.limit(style.min_height()).unwrap_or(0.0),
                self.limit(style.max_height()).unwrap_or(f32::INFINITY),
            )
        });
        let main = if row { Some(self.inline) } else { self.block };
        let limit = main.unwrap_or(max);
        build_lines(
            items,
            style.flex_wrap(),
            limit.is_finite(),
            limit,
            gap,
            lines,
        );
        let main_size = main.unwrap_or_else(|| {
            let longest = lines
                .iter()
                .map(|l| line_hyp_extent(items, l.start, l.end, gap))
                .fold(0.0, f32::max);
            clamp_size(longest, min, max)
        });
        for line in lines.iter_mut() {
            line.main_size = main_size;
            flex_line(&mut *items, line.start, line.end, main_size, gap);
            if row {
                self.measure_line(
                    line,
                    &mut *items,
                    &mut *measured,
                    sizes,
                    tables,
                    stretches,
                    aligns,
                );
            } else {
                self.column_line(line, &mut *items, &mut *measured, sizes);
            }
        }
        let block = self.block.unwrap_or_else(|| {
            let auto = if row {
                lines.iter().map(|l| l.cross).sum::<f32>()
                    + cross_gap * lines.len().saturating_sub(1) as f32
            } else {
                lines
                    .iter()
                    .map(|l| line_extent(items, l.start, l.end, gap))
                    .fold(0.0, f32::max)
            };
            clamp_size(auto, min, max)
        });
        let (main_size, cross_size) = axes_of(row, self.inline, block);
        if main.is_none() {
            for line in lines.iter_mut() {
                line.main_size = block;
            }
        }
        if style.flex_wrap() == FlexWrap::NoWrap {
            if let Some(line) = lines.first_mut() {
                line.cross = cross_size;
            }
        }
        align_lines(
            lines,
            (style.align_content(), style.align_content_safe()),
            cross_size,
            cross_gap,
            style.flex_wrap(),
            self.cross_axis(),
        );
        // The helper uses the block axis. Rows map Left and Right to their physical side.
        let justify = match (style.justify_content(), row) {
            (AlignValue::Left, true) if style.direction == Direction::Ltr => AlignValue::Start,
            (AlignValue::Left, true) => AlignValue::End,
            (AlignValue::Right, true) if style.direction == Direction::Ltr => AlignValue::End,
            (AlignValue::Right, true) => AlignValue::Start,
            (other, _) => other,
        };
        assign_column_offsets(
            items,
            lines,
            (justify, style.justify_content_safe()),
            main_size,
            gap,
            self.main_reverse,
            style.writing_mode,
            style.direction,
        );
        let border_block = if style.has_size_containment() && style.height.is_auto() {
            style.contain_intrinsic_block(style.writing_mode) + self.edges
        } else {
            block + self.edges
        };
        let mut result = ItemSize {
            block: border_block,
            ..ItemSize::default()
        };
        self.place_lines(
            count,
            lines,
            items,
            measured,
            stretches,
            aligns,
            sizes,
            rects,
            margins,
            &mut result,
            cross_size,
            gap,
        );
        positioned.extend((count..total).map(|i| self.static_position(i, block, &mut *sizes)));
        Ok(result)
    }

    #[inline(never)]
    fn build_items(
        &self,
        count: usize,
        sizes: &mut impl ItemSizes,
        scratch: &mut Scratch,
    ) -> Result<(), Refusal> {
        let Scratch {
            items,
            measured,
            tables,
            stretches,
            aligns,
            ..
        } = scratch;
        tables.clear();
        tables.resize(count, false);
        stretches.clear();
        stretches.resize(count, false);
        aligns.clear();
        aligns.resize(count, AlignValue::Normal);
        items.clear();
        let mut failure = None;
        let slots = measured
            .iter_mut()
            .zip(tables.iter_mut())
            .zip(stretches.iter_mut())
            .zip(aligns.iter_mut());
        items.extend((0..count).zip(slots).filter_map(
            |(i, (((size, table), stretch_slot), align_slot))| {
                if failure.is_some() {
                    return None;
                }
                let info = sizes.info(i);
                match self.item(i, &mut *sizes, info, size) {
                    Ok(item) => {
                        *table = info.table;
                        *stretch_slot = stretch(&item, self.style);
                        *align_slot = effective_align(item.align_self, self.style.align_items());
                        Some(item)
                    }
                    Err(reason) => {
                        failure = Some(reason);
                        None
                    }
                }
            },
        ));
        failure.map_or(Ok(()), Err)
    }

    #[inline(never)]
    fn place_lines(
        &self,
        count: usize,
        lines: &[Line],
        items: &mut [Item],
        measured: &mut [Option<ItemSize>],
        stretches: &[bool],
        aligns: &[AlignValue],
        sizes: &mut impl ItemSizes,
        rects: &mut [PhysicalRect],
        margins: &mut [PhysicalEdges],
        result: &mut ItemSize,
        cross_size: f32,
        gap: f32,
    ) {
        let row = self.row();
        let mut fallback = None;
        for line in lines {
            let range = line.start..line.end;
            let (Some(line_items), Some(line_aligns), Some(line_stretches), Some(line_measured)) = (
                items.get_mut(range.clone()),
                aligns.get(range.clone()),
                stretches.get(range.clone()),
                measured.get_mut(range.clone()),
            ) else {
                continue;
            };
            let gaps = gap * range.len().saturating_sub(1) as f32;
            let used_main = line_items
                .iter()
                .map(|item| item.border_main + margin_sum(item.main_margin))
                .sum::<f32>()
                + gaps;
            let free_main = line.main_size - used_main;
            let auto_main: usize = line_items
                .iter()
                .map(|item| item.main_margin.iter().filter(|m| m.is_none()).count())
                .sum();
            let share_main = if auto_main > 0 && free_main > 0.0 {
                free_main / auto_main as f32
            } else {
                0.0
            };
            let zipped = line_items
                .iter_mut()
                .zip(line_aligns)
                .zip(line_stretches)
                .zip(line_measured.iter_mut());
            for (offset, (((item, &align), &stretches), measured)) in zipped.enumerate() {
                let i = line.start + offset;
                if stretches {
                    let keeps =
                        row && (*measured).is_some_and(|m| {
                            m.block == item.border_cross
                                && m.block + margin_sum(item.cross_margin) == line.cross
                        }) && !sizes.notices_height(i, true);
                    if !keeps {
                        let content =
                            (line.cross - item.cross_pb - margin_sum(item.cross_margin)).max(0.0);
                        item.cross = clamp_size(content, item.min_cross, item.max_cross);
                        item.border_cross = item.cross + item.cross_pb;
                        if row {
                            *measured = None;
                        }
                    }
                }
                let free_cross = line.cross - (item.border_cross + margin_sum(item.cross_margin));
                let auto_cross = item.cross_margin.iter().filter(|m| m.is_none()).count();
                let share_cross = if auto_cross > 0 && free_cross > 0.0 {
                    free_cross / auto_cross as f32
                } else {
                    0.0
                };
                let cross_start = item.cross_margin[0].unwrap_or(share_cross);
                let rect = self.place(
                    line,
                    item,
                    sizes.style(i),
                    align,
                    cross_size,
                    free_cross,
                    auto_cross,
                    cross_start,
                );
                if let Some(slot) = rects.get_mut(i) {
                    *slot = rect;
                }
                let main_start = item.main_margin[0].unwrap_or(share_main);
                let main_end = item.main_margin[1].unwrap_or(share_main);
                let cross_end = item.cross_margin[1].unwrap_or(share_cross);
                let main_l = if self.main_reverse {
                    [main_end, main_start]
                } else {
                    [main_start, main_end]
                };
                let cross_l = if self.cross_reverse {
                    [cross_end, cross_start]
                } else {
                    [cross_start, cross_end]
                };
                let (inline_m, block_m) = axes_of(row, main_l, cross_l);
                if let Some(slot) = margins.get_mut(i) {
                    *slot = LogicalEdges {
                        inline_start: inline_m[0],
                        inline_end: inline_m[1],
                        block_start: block_m[0],
                        block_end: block_m[1],
                    }
                    .to_physical(self.style.writing_mode, self.style.direction);
                }
                let first = row
                    && line.start == 0
                    && align == AlignValue::Baseline
                    && aligns_by_baseline(item, align)
                    && result.first.is_none();
                if i == 0 || first || i + 1 == count {
                    let (inline, height) = axes_of(row, item.target, item.cross);
                    let given = row
                        || self.block.is_some()
                        || item.main_definite
                        || (item.target - item.base).abs() > EPS;
                    let m =
                        (*measured).unwrap_or_else(|| sizes.at(i, inline, given.then_some(height)));
                    let base = rect.y + m.first.unwrap_or(rect.height);
                    fallback.get_or_insert(base);
                    if first {
                        result.first = Some(base);
                    }
                    result.last = Some(base);
                }
            }
        }
        result.first = result.first.or(fallback);
    }

    #[inline(never)]
    fn column_line(
        &self,
        line: &mut Line,
        items: &mut [Item],
        measured: &mut [Option<ItemSize>],
        sizes: &mut impl ItemSizes,
    ) {
        let range = line.start..line.end;
        let (Some(items), Some(measured)) = (
            items.get_mut(range.clone()),
            measured.get_mut(range.clone()),
        ) else {
            return;
        };
        for (i, (item, measured)) in range.zip(items.iter_mut().zip(measured.iter_mut())) {
            let width = match (item.cross_prop, item.ratio) {
                (Some(width), _) => width,
                (_, Some(ratio)) => item.target * ratio,
                _ => item.cross_pre,
            };
            item.cross = clamp_size(width, item.min_cross, item.max_cross);
            item.border_cross = item.cross + item.cross_pb;
            line.cross = line
                .cross
                .max(item.border_cross + margin_sum(item.cross_margin));
            let Some(m) = *measured else {
                continue;
            };
            let given =
                self.block.is_some() || item.main_definite || (item.target - item.base).abs() > EPS;
            if self.style.flex_wrap() == FlexWrap::NoWrap
                && (item.ratio.is_none() || item.cross_prop.is_some())
                && item.target == (m.block - item.main_pb).max(0.0)
                && !sizes.notices_height(i, given)
            {
                item.border_main = m.block;
            } else if given
                || self.style.flex_wrap() != FlexWrap::NoWrap
                || item.cross != item.cross_pre
            {
                *measured = None;
            }
        }
    }

    #[inline(never)]
    fn measure_line(
        &self,
        line: &mut Line,
        items: &mut [Item],
        measured: &mut [Option<ItemSize>],
        sizes: &mut impl ItemSizes,
        tables: &[bool],
        stretches: &[bool],
        aligns: &[AlignValue],
    ) {
        let mut descent = [f32::NEG_INFINITY; 2];
        let range = line.start..line.end;
        let (Some(items), Some(measured), Some(tables), Some(stretches), Some(aligns)) = (
            items.get_mut(range.clone()),
            measured.get_mut(range.clone()),
            tables.get(range.clone()),
            stretches.get(range.clone()),
            aligns.get(range.clone()),
        ) else {
            return;
        };
        let zipped = items
            .iter_mut()
            .zip(measured.iter_mut())
            .zip(tables)
            .zip(stretches)
            .zip(aligns);
        for (i, ((((item, measured), &table), &stretches), &align)) in range.zip(zipped) {
            let known = self
                .block
                .filter(|_| stretches && self.style.flex_wrap() == FlexWrap::NoWrap);
            let floor = table
                && item.ratio.is_none()
                && (stretches || {
                    let own = sizes.style(i);
                    !own.height.is_auto() || !own.max_height().is_auto()
                });
            if floor {
                let size = sizes.at(i, item.target, None);
                item.min_cross = item.min_cross.max(size.block - item.cross_pb);
                if item.cross_prop.is_none() && known.is_none() {
                    *measured = Some(size);
                }
            }
            let cross = if let Some(value) = item.cross_prop {
                value
            } else if let Some(ratio) = item.ratio {
                item.target / ratio
            } else if let Some(height) = known {
                (height - item.cross_pb - margin_sum(item.cross_margin)).max(0.0)
            } else {
                let size = measured.get_or_insert_with(|| sizes.at(i, item.target, None));
                (size.block - item.cross_pb).max(0.0)
            };
            item.cross = clamp_size(cross, item.min_cross, item.max_cross);
            item.border_cross = item.cross + item.cross_pb;
            if stretches && item.cross == cross {
                if let Some(m) = *measured {
                    item.border_cross = m.block;
                }
            }
            let total = item.border_cross + margin_sum(item.cross_margin);
            line.cross = line.cross.max(total);
            if !aligns_by_baseline(item, align) {
                continue;
            }
            let m = measured.get_or_insert_with(|| sizes.at(i, item.target, Some(item.cross)));
            let last = align == AlignValue::LastBaseline;
            let (raw, base, maximum, has) = if last {
                (
                    m.last,
                    &mut item.last_baseline,
                    &mut line.last_baseline,
                    &mut line.has_last_baseline,
                )
            } else {
                (
                    m.first,
                    &mut item.baseline,
                    &mut line.baseline,
                    &mut line.has_baseline,
                )
            };
            let raw = raw.unwrap_or(item.border_cross);
            *base = (if self.cross_reverse {
                item.border_cross - raw
            } else {
                raw
            })
            .max(0.0);
            let ascent = item.cross_margin[0].unwrap_or(0.0) + *base;
            *maximum = maximum.max(ascent);
            *has = true;
            let d = &mut descent[usize::from(last)];
            *d = d.max(total - ascent);
        }
        line.cross = line
            .cross
            .max(line.baseline + descent[0])
            .max(line.last_baseline + descent[1]);
    }

    #[inline(never)]
    fn place(
        &self,
        line: &Line,
        item: &Item,
        own: &BoxStyle,
        align: AlignValue,
        cross_size: f32,
        free: f32,
        auto: usize,
        start: f32,
    ) -> PhysicalRect {
        let (line_base, base, has) = match align {
            AlignValue::Baseline => (line.baseline, item.baseline, line.has_baseline),
            AlignValue::LastBaseline => (
                line.last_baseline,
                item.last_baseline,
                line.has_last_baseline,
            ),
            _ => (0.0, 0.0, false),
        };
        let offset = if auto > 0 {
            0.0
        } else {
            align_offset(
                (align, aligns_safely(own, self.style)),
                free,
                line_base,
                start,
                base,
                has,
                AxisCtx {
                    is_inline: !self.row(),
                    reverse: self.cross_reverse,
                    mode: self.style.writing_mode,
                    dir: self.style.direction,
                    item_mode: own.writing_mode,
                    item_dir: own.direction,
                },
            )
        };
        let cross_coord = line.origin + offset + start;
        let cross_logical = if self.cross_reverse {
            cross_size - (cross_coord + item.border_cross)
        } else {
            cross_coord
        };
        let (inline_pos, block_pos, inline_size, block_size) = if self.row() {
            (
                item.block_offset,
                cross_logical,
                item.border_main,
                item.border_cross,
            )
        } else {
            (
                cross_logical,
                item.block_offset,
                item.border_cross,
                item.border_main,
            )
        };
        let logical = LogicalRect {
            origin: LogicalPoint {
                inline: self.origin.0 + inline_pos,
                block: self.origin.1 + block_pos,
            },
            size: LogicalSize {
                inline: inline_size,
                block: block_size,
            },
        };
        let target =
            logical.to_physical(self.physical, self.style.writing_mode, self.style.direction);
        // Sticky constraints affect scrolling, not the unrounded in-flow rect.
        let (dx, dy) = relative_offset(own, self.inline, self.block);
        PhysicalRect {
            x: target.x + dx,
            y: target.y + dy,
            ..target
        }
    }
}
