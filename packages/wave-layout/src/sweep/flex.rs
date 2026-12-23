// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Flex geometry in order-modified document order. Only the caller knows what an item contains.

use crate::context::OofStaticPosition;
use crate::fc::flex::helpers::{
    justify, logical_f32, align_lines, align_offset, aligns_by_baseline, aligns_safely,
    assign_column_offsets, box_border_size, build_lines, clamp_size, effective_align, flex_line,
    is_oof, logical_margins, line_extent, line_hyp_extent, margin_sum, relative_offset,
    resolve_box, resolve_len, stretched_row_cross, AxisCtx,
};
use crate::fc::flex::{Item, Line, EPS};
use crate::geometry::{Direction, PhysicalRect};
use crate::style_extract::{
    AlignValue, BoxStyle, FlexDirection, FlexWrap, LengthPctAuto, OverflowMode, PositionKind,
};
use crate::BoxId;

#[derive(Clone, Copy, Default)]
pub(super) struct ItemSize {
    pub block: f32,
    pub first: Option<f32>,
    pub last: Option<f32>,
}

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
    fn notices_height(&self, item: usize, given: bool) -> bool;
}

#[derive(Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum Refusal {
    Direction,
    Sticky,
    Percentage,
    Ratio,
    Missing,
    Containment,
}

pub(super) struct Container<'a> {
    pub style: &'a BoxStyle,
    pub inline: f32,
    pub block: Option<f32>,
    // Container padding resolves against its parent, not its own content width.
    pub origin: (f32, f32),
    pub edges: f32,
}

#[derive(Default)]
pub(super) struct Scratch {
    items: Vec<Item>,
    lines: Vec<Line>,
    measured: Vec<Option<ItemSize>>,
    pub rects: Vec<PhysicalRect>,
    pub positioned: Vec<OofStaticPosition>,
}

fn check_style(style: &BoxStyle) -> Result<(), Refusal> {
    if style.direction != Direction::Ltr || style.writing_mode.is_vertical() {
        return Err(Refusal::Direction);
    }
    if style.position == PositionKind::Sticky {
        return Err(Refusal::Sticky);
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
    effective_align(item.align_self, style.align_items) == AlignValue::Stretch
        && item.cross_auto
        && item.cross_margin.iter().all(Option::is_some)
}

impl Container<'_> {
    fn row(&self) -> bool {
        self.style.flex_direction == FlexDirection::Row
    }

    fn axes<T>(&self, inline: T, block: T) -> (T, T) {
        if self.row() {
            (inline, block)
        } else {
            (block, inline)
        }
    }

    fn item(
        &self,
        i: usize,
        sizes: &mut impl ItemSizes,
        measured: &mut Option<ItemSize>,
    ) -> Result<Item, Refusal> {
        let s = sizes.style(i);
        let pad = s.padding.map(|v| v.resolve(self.inline).max(0.0));
        let border = s.border.map(|v| v.max(0.0));
        let edge = |k: usize| pad[k] + border[k];
        let (main_pb, cross_pb) = self.axes(edge(3) + edge(1), edge(0) + edge(2));
        let margin = logical_margins(
            s.margin.map(|v| resolve_len(v, Some(self.inline))),
            s.writing_mode,
            s.direction,
        );
        let (main_margin, cross_margin) = self.axes([margin[0], margin[1]], [margin[2], margin[3]]);
        let (main_basis, cross_basis) = self.axes(Some(self.inline), self.block);
        let (main_style, cross_style) = self.axes(s.width, s.height);
        let (main_min, cross_min) = self.axes(s.min_width, s.min_height);
        let (main_max, cross_max) = self.axes(s.max_width, s.max_height);
        let (overflow, _) = self.axes(s.overflow_x, s.overflow_y);
        let main = |v| resolve_box(v, main_basis, main_pb, s.box_sizing);
        let cross = |v| resolve_box(v, cross_basis, cross_pb, s.box_sizing);
        let preferred = main(main_style);
        let info = sizes.info(i);
        let ratio = s
            .aspect_ratio
            .or(info.ratio)
            .filter(|r| r.is_finite() && *r > 0.0);
        let fixed = main(s.flex_basis).or(preferred);
        let mut min_main = main(main_min).unwrap_or(0.0);
        let max_main = main(main_max).unwrap_or(f32::INFINITY).max(min_main);
        let mut min_cross = cross(cross_min).unwrap_or(0.0);
        let max_cross = cross(cross_max).unwrap_or(f32::INFINITY).max(min_cross);
        let cross_prop = if cross_style == LengthPctAuto::Stretch {
            cross_basis.map(|basis| (basis - cross_pb - margin_sum(cross_margin)).max(0.0))
        } else {
            cross(cross_style)
        };
        let keyword = if intrinsic_keyword(s.flex_basis) {
            s.flex_basis
        } else {
            main_style
        };
        let intrinsic_min = intrinsic_keyword(main_min);
        let auto_min =
            main_min.is_auto() && matches!(overflow, OverflowMode::Visible | OverflowMode::Clip);
        let stretched = if self.row() {
            stretched_row_cross(self.style, s, self.block, cross_pb, cross_margin)
        } else {
            None
        };
        let transferred =
            ratio
                .zip(cross_prop.or(stretched))
                .map(|(r, value)| if self.row() { value * r } else { value / r });
        let fill = self.row() && info.fills_available && main_style.is_auto();
        let basis = fixed
            .or(transferred)
            .or_else(|| fill.then(|| (self.inline - main_pb - margin_sum(main_margin)).max(0.0)));
        let can_shrink = s.flex_shrink > 0.0 || fixed != preferred || preferred.is_none();
        let needs_min = auto_min && can_shrink && preferred != Some(0.0) && max_main > 0.0;
        let mut cross_pre = 0.0;
        let (min, max) = if self.row() {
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
            let fills = effective_align(s.align_self, self.style.align_items)
                == AlignValue::Stretch
                && cross_style.is_auto()
                && cross_margin.iter().all(Option::is_some)
                && self.style.flex_wrap == FlexWrap::NoWrap;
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
            if self.row() {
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
        let s = sizes.style(i);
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
            grow: s.flex_grow.max(0.0),
            shrink: s.flex_shrink.max(0.0),
            target: hyp,
            cross: 0.0,
            cross_prop,
            ratio,
            frag: None,
            frozen: false,
            violation: 0.0,
            align_self: s.align_self,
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

    fn check(&self, s: &BoxStyle) -> Result<(), Refusal> {
        check_style(s)?;
        if is_oof(s) {
            // The static height uses the parent's percentage basis, not the flex height.
            return if s.height.has_percentage() {
                Err(Refusal::Percentage)
            } else {
                Ok(())
            };
        }
        Ok(())
    }

    fn cross_axis(&self) -> AxisCtx {
        let mode = self.style.writing_mode;
        let dir = self.style.direction;
        AxisCtx {
            is_inline: !self.row(),
            reverse: false,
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
                s.padding[k].resolve(self.inline).max(0.0) + s.border[k].max(0.0)
            }),
            mode,
            dir,
        );
        let [left, right, top, bottom] = logical_margins(
            s.margin.map(|m| resolve_len(m, Some(self.inline))),
            mode,
            dir,
        )
        .map(|v| v.unwrap_or(0.0));
        let pb = edges[0] + edges[1];
        let height_edges = edges[2] + edges[3];
        let height = resolve_box(s.height, None, height_edges, s.box_sizing);
        let inline =
            resolve_box(s.width, Some(self.inline), pb, s.box_sizing).unwrap_or_else(|| {
                let (min, max) = sizes.intrinsic(i, None, Intrinsic::Preferred);
                max.max(min)
                    .max(0.0)
                    .min((self.inline - pb - left - right).max(0.0))
            });
        let width = inline + pb;
        let height = height.map_or_else(|| sizes.at(i, inline, None).block, |v| v + height_edges);
        let own = sizes.style(i);
        let align = effective_align(own.align_self, self.style.align_items);
        let (main, cross) = self.axes(
            self.inline - (width + left + right),
            block - (height + top + bottom),
        );
        let cross_axis = self.cross_axis();
        let rule = self.style.justify_content;
        let (start, _) = justify(
            (rule, self.style.justify_content_safe()),
            main,
            1,
            AxisCtx {
                is_inline: self.row(),
                ..cross_axis
            },
        );
        let offset = align_offset(
            (align, aligns_safely(own, self.style)),
            cross,
            0.0,
            0.0,
            0.0,
            false,
            cross_axis,
        );
        let (x, y) = self.axes(start, offset);
        let (horizontal, vertical) = self.axes(rule, align);
        OofStaticPosition {
            x: self.origin.0 + x,
            y: self.origin.1 + y,
            x_center: (horizontal == AlignValue::Center)
                .then_some(self.origin.0 + self.inline * 0.5),
            y_center: (vertical == AlignValue::Center).then_some(self.origin.1 + block * 0.5),
            ..OofStaticPosition::default()
        }
    }

    /// In-flow items in flex order, followed by positioned children in tree order.
    pub fn layout(
        &self,
        total: usize,
        sizes: &mut impl ItemSizes,
        scratch: &mut Scratch,
    ) -> Result<ItemSize, Refusal> {
        let style = self.style;
        check_style(style)?;
        if style.aspect_ratio.is_some() && self.block.is_none() {
            return Err(Refusal::Ratio);
        }
        if style.has_size_containment() {
            return Err(Refusal::Containment);
        }
        if !matches!(
            style.flex_direction,
            FlexDirection::Row | FlexDirection::Column
        ) {
            return Err(Refusal::Direction);
        }
        if style.flex_wrap == FlexWrap::WrapReverse {
            return Err(Refusal::Direction);
        }
        if self.block.is_none()
            && [style.height, style.min_height, style.max_height]
                .into_iter()
                .any(LengthPctAuto::has_percentage)
        {
            return Err(Refusal::Percentage);
        }
        let mut count = total;
        for i in 0..total {
            let s = sizes.style(i);
            self.check(s)?;
            if is_oof(s) {
                count = count.min(i);
            } else if i >= count {
                return Err(Refusal::Missing);
            }
        }
        let Scratch {
            items,
            lines,
            measured,
            rects,
            positioned,
        } = scratch;
        positioned.clear();
        items.clear();
        lines.clear();
        measured.clear();
        rects.clear();
        measured.resize(count, None);
        for (i, size) in measured.iter_mut().enumerate() {
            items.push(self.item(i, sizes, size)?);
        }
        let (gap, cross_gap) = self.axes(
            style.column_gap.resolve(self.inline).max(0.0),
            style.row_gap.resolve(self.block.unwrap_or(0.0)).max(0.0),
        );
        let min = self.limit(style.min_height).unwrap_or(0.0);
        let max = self.limit(style.max_height).unwrap_or(f32::INFINITY);
        let main = if self.row() {
            Some(self.inline)
        } else {
            self.block
        };
        let limit = main.unwrap_or(max);
        build_lines(items, style.flex_wrap, limit.is_finite(), limit, gap, lines);
        let main_size = main.unwrap_or_else(|| {
            let longest = lines
                .iter()
                .map(|l| line_hyp_extent(items, l.start, l.end, gap))
                .fold(0.0, f32::max);
            clamp_size(longest, min, max)
        });
        for line in lines.iter_mut() {
            line.main_size = main_size;
            flex_line(items, line.start, line.end, main_size, gap);
            if self.row() {
                self.measure_line(line, items, measured, sizes);
            } else {
                self.column_line(line, items, measured, sizes);
            }
        }
        let block = self.block.unwrap_or_else(|| {
            let auto = if self.row() {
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
        let (main_size, cross_size) = self.axes(self.inline, block);
        if main.is_none() {
            for line in lines.iter_mut() {
                line.main_size = block;
            }
        }
        if style.flex_wrap == FlexWrap::NoWrap {
            if let Some(line) = lines.first_mut() {
                line.cross = cross_size;
            }
        }
        align_lines(
            lines,
            (style.align_content, style.align_content_safe()),
            cross_size,
            cross_gap,
            style.flex_wrap,
            self.cross_axis(),
        );
        // The offset helper uses the block axis. In horizontal LTR rows only right needs
        // translating: on a block axis it would fall back to start.
        let justify = match style.justify_content {
            AlignValue::Right if self.row() => AlignValue::End,
            other => other,
        };
        assign_column_offsets(
            items,
            lines,
            (justify, style.justify_content_safe()),
            main_size,
            gap,
            false,
            style.writing_mode,
            style.direction,
        );
        let mut result = ItemSize {
            block: block + self.edges,
            ..ItemSize::default()
        };
        let mut fallback = None;
        for line in lines {
            for i in line.start..line.end {
                let item = &mut items[i];
                let align = effective_align(item.align_self, style.align_items);
                if self.row() && stretch(item, style) {
                    let keeps = measured[i].is_some_and(|m| {
                        m.block == item.border_cross
                            && m.block + margin_sum(item.cross_margin) == line.cross
                    }) && !sizes.notices_height(i, true);
                    if !keeps {
                        let content =
                            (line.cross - item.cross_pb - margin_sum(item.cross_margin)).max(0.0);
                        item.cross = clamp_size(content, item.min_cross, item.max_cross);
                        item.border_cross = item.cross + item.cross_pb;
                        measured[i] = None;
                    }
                }
                if !self.row() && stretch(item, style) {
                    let content =
                        (line.cross - item.cross_pb - margin_sum(item.cross_margin)).max(0.0);
                    item.cross = clamp_size(content, item.min_cross, item.max_cross);
                    item.border_cross = item.cross + item.cross_pb;
                }
                let rect = self.place(line, item, sizes.style(i), align);
                rects.push(rect);
                let first = self.row()
                    && line.start == 0
                    && align == AlignValue::Baseline
                    && aligns_by_baseline(item, align)
                    && result.first.is_none();
                if i == 0 || first || i + 1 == count {
                    let (inline, height) = self.axes(item.target, item.cross);
                    let given = self.row()
                        || self.block.is_some()
                        || item.main_definite
                        || (item.target - item.base).abs() > EPS;
                    let m =
                        measured[i].unwrap_or_else(|| sizes.at(i, inline, given.then_some(height)));
                    let base = rect.y + m.first.unwrap_or(rect.height);
                    fallback.get_or_insert(base);
                    if first {
                        result.first = Some(base);
                    }
                    result.last = Some(base);
                }
            }
        }
        for i in count..total {
            positioned.push(self.static_position(i, block, sizes));
        }
        result.first = result.first.or(fallback);
        Ok(result)
    }

    fn column_line(
        &self,
        line: &mut Line,
        items: &mut [Item],
        measured: &mut [Option<ItemSize>],
        sizes: &impl ItemSizes,
    ) {
        for i in line.start..line.end {
            let item = &mut items[i];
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
            let Some(m) = measured[i] else {
                continue;
            };
            let given =
                self.block.is_some() || item.main_definite || (item.target - item.base).abs() > EPS;
            if self.style.flex_wrap == FlexWrap::NoWrap
                && (item.ratio.is_none() || item.cross_prop.is_some())
                && item.target == (m.block - item.main_pb).max(0.0)
                && !sizes.notices_height(i, given)
            {
                item.border_main = m.block;
            } else if given
                || self.style.flex_wrap != FlexWrap::NoWrap
                || item.cross != item.cross_pre
            {
                measured[i] = None;
            }
        }
    }

    fn measure_line(
        &self,
        line: &mut Line,
        items: &mut [Item],
        measured: &mut [Option<ItemSize>],
        sizes: &mut impl ItemSizes,
    ) {
        let mut descent = [f32::NEG_INFINITY; 2];
        for i in line.start..line.end {
            let item = &mut items[i];
            let align = effective_align(item.align_self, self.style.align_items);
            let stretches = stretch(item, self.style);
            let known = self
                .block
                .filter(|_| stretches && self.style.flex_wrap == FlexWrap::NoWrap);
            let own = sizes.style(i);
            let floor = sizes.info(i).table
                && item.ratio.is_none()
                && (stretches || !own.height.is_auto() || !own.max_height.is_auto());
            if floor {
                let size = sizes.at(i, item.target, None);
                item.min_cross = item.min_cross.max(size.block - item.cross_pb);
                if item.cross_prop.is_none() && known.is_none() {
                    measured[i] = Some(size);
                }
            }
            let cross = if let Some(value) = item.cross_prop {
                value
            } else if let Some(ratio) = item.ratio {
                item.target / ratio
            } else if let Some(height) = known {
                (height - item.cross_pb - margin_sum(item.cross_margin)).max(0.0)
            } else {
                let size = measured[i].get_or_insert_with(|| sizes.at(i, item.target, None));
                (size.block - item.cross_pb).max(0.0)
            };
            item.cross = clamp_size(cross, item.min_cross, item.max_cross);
            item.border_cross = item.cross + item.cross_pb;
            if stretches && item.cross == cross {
                if let Some(m) = measured[i] {
                    item.border_cross = m.block;
                }
            }
            let total = item.border_cross + margin_sum(item.cross_margin);
            line.cross = line.cross.max(total);
            if !aligns_by_baseline(item, align) {
                continue;
            }
            let m = measured[i].get_or_insert_with(|| sizes.at(i, item.target, Some(item.cross)));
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
            *base = raw.unwrap_or(item.border_cross).max(0.0);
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

    fn place(&self, line: &Line, item: &Item, own: &BoxStyle, align: AlignValue) -> PhysicalRect {
        let free = line.cross - (item.border_cross + margin_sum(item.cross_margin));
        let auto = item.cross_margin.iter().filter(|m| m.is_none()).count();
        let share = if auto > 0 && free > 0.0 {
            free / auto as f32
        } else {
            0.0
        };
        let start = item.cross_margin[0].unwrap_or(share);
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
                self.cross_axis(),
            )
        };
        let (dx, dy) = relative_offset(own, self.inline, self.block);
        let (x, y) = self.axes(item.block_offset, line.origin + offset + start);
        let (width, height) = self.axes(item.border_main, item.border_cross);
        PhysicalRect {
            x: self.origin.0 + x + dx,
            y: self.origin.1 + y + dy,
            width,
            height,
        }
    }
}
