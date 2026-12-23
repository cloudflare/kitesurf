// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runs the float placement of `sweep::floats` beside the finished layout of a page and compares
//! each float place, each cleared block and each band. Read only.

use rustc_hash::FxHashMap;
use wave_dom::Document;

use super::floats::{Band, Floats, MarginBox};
use super::flow::{resolve, Strut, Used};
use super::island::OldLayout;
use crate::box_tree::BoxKind;
use crate::context::MarginStrut;
use crate::fragment::FragmentTree;
use crate::geometry::{Direction, PhysicalEdges, PhysicalRect, WritingMode};
use crate::style_extract::{BoxStyle, FloatSide, LengthPctAuto, PositionKind};
use crate::{BoxId, FragmentId, LayoutEngine};

const MAX_LISTED: usize = 8;

/// The comparison of the float arithmetic with the old layout of one page.
pub struct FloatsProbe {
    report: String,
}

#[derive(Default)]
struct Counts {
    asked: u32,
    handled: u32,
    equal: u32,
    reasons: FxHashMap<&'static str, u32>,
}

#[derive(Default)]
struct Report {
    floats: Counts,
    cleared: Counts,
    bands: Counts,
    lines: Counts,
    differences: Vec<String>,
}

impl Counts {
    fn ask(&mut self) -> bool {
        self.asked += 1;
        true
    }

    fn refuse(&mut self, reason: &'static str) {
        *self.reasons.entry(reason).or_default() += 1;
    }

    fn finish(&mut self, equal: bool) {
        self.handled += 1;
        self.equal += u32::from(equal);
    }
}

impl Report {
    fn note(&mut self, text: String) {
        if self.differences.len() < MAX_LISTED {
            self.differences.push(text);
        }
    }

    fn json(&self) -> String {
        let counts = |counts: &Counts| {
            let reasons = counts
                .reasons
                .iter()
                .map(|(k, v)| format!("\"{k}\":{v}"))
                .collect::<Vec<_>>()
                .join(",");
            format!(
                "{{\"asked\":{},\"handled\":{},\"equal\":{},\"reasons\":{{{reasons}}}}}",
                counts.asked, counts.handled, counts.equal
            )
        };
        format!(
            "{{\"floats\":{},\"cleared\":{},\"bands\":{},\"lines\":{},\"differences\":{:?}}}",
            counts(&self.floats),
            counts(&self.cleared),
            counts(&self.bands),
            counts(&self.lines),
            self.differences
        )
    }
}

fn bits(a: f32, b: f32) -> bool {
    (a + 0.0).to_bits() == (b + 0.0).to_bits()
}

fn fragments_by_box(fragments: &FragmentTree) -> FxHashMap<BoxId, FragmentId> {
    let mut out = FxHashMap::default();
    let mut stack = Vec::new();
    if let Some(root) = fragments.root() {
        stack.push(root);
    }
    while let Some(id) = stack.pop() {
        let Some(fragment) = fragments.get(id) else {
            continue;
        };
        out.entry(fragment.box_id).or_insert(id);
        for child in fragments.children(id) {
            stack.push(child);
        }
    }
    out
}

/// The formatting context of the boxes being walked.
struct Context {
    direction: Direction,
    /// The content box origin of the context root in physical coordinates.
    content_abs: (f32, f32),
    content_inline: f32,
    floats: Floats,
}

/// The box whose children are being walked.
struct Parent<'a> {
    id: BoxId,
    style: &'a BoxStyle,
    abs: (f32, f32),
    content_abs: (f32, f32),
    inline_bfc: f32,
    block_bfc: f32,
    inline: f32,
    has_lines: bool,
}

/// One child box with the geometry of the finished layout.
struct Child<'a> {
    id: BoxId,
    style: &'a BoxStyle,
    frag: FragmentId,
    rect: PhysicalRect,
    margin: PhysicalEdges,
    used: Used,
    logical_x: f32,
    logical_y: f32,
    abs: (f32, f32),
}

struct Walk<'a> {
    old: OldLayout<'a>,
    by_box: FxHashMap<BoxId, FragmentId>,
    report: Report,
}

impl FloatsProbe {
    /// Run the comparison over a page that `engine` has laid out.
    pub fn new(engine: &LayoutEngine, doc: &Document) -> Self {
        let old = OldLayout {
            boxes: &engine.boxes,
            fragments: &engine.fragments,
            backup: &engine.round_backup,
        };
        let mut walk = Walk {
            old,
            by_box: fragments_by_box(old.fragments),
            report: Report::default(),
        };
        if let Some(root) = old.boxes.root() {
            walk.root(root, doc.viewport().width);
        }
        Self {
            report: walk.report.json(),
        }
    }

    /// The comparison as JSON.
    pub fn report(&self) -> &str {
        &self.report
    }

    /// The comparison as an owned JSON string.
    pub fn into_report(self) -> String {
        self.report
    }
}

impl<'a> Walk<'a> {
    fn root(&mut self, root: BoxId, viewport_width: f32) {
        let Some(frag) = self.by_box.get(&root).copied() else {
            return;
        };
        let Some(rect) = self.old.exact_rect(frag) else {
            return;
        };
        let Some(style) = self.old.boxes.style(root) else {
            return;
        };
        if style.writing_mode != WritingMode::HorizontalTb {
            self.report.floats.refuse("vertical");
            return;
        }
        let used = resolve(style, viewport_width.max(0.0), None);
        let content_abs = (rect.x + used.edge_left, rect.y + used.edge_top);
        let content_inline = (rect.width - used.edges_x).max(0.0);
        let mut ctx = Context {
            direction: style.direction,
            content_abs,
            content_inline,
            floats: Floats::new(
                Band {
                    origin: 0.0,
                    inline: content_inline,
                },
                style.direction,
            ),
        };
        self.children(root, frag, style, &used, content_abs, &mut ctx);
        self.check_end(&ctx, frag, style, &used);
    }

    fn check_end(&mut self, ctx: &Context, frag: FragmentId, style: &BoxStyle, used: &Used) {
        if ctx.floats.is_empty() || !style.height.is_auto() {
            return;
        }
        let old = self
            .old
            .fragments
            .get(frag)
            .map_or(0.0, |f| f.border_rect.height)
            - used.edges_y;
        let end = ctx.floats.end();
        if old + 1e-3 < end {
            self.report.note(format!(
                "floats end at {end} past the context end {old}, {} floats",
                ctx.floats.len()
            ));
        }
    }

    /// Walk the children of `parent` in document order inside `ctx`.
    fn children(
        &mut self,
        parent: BoxId,
        parent_frag: FragmentId,
        parent_style: &BoxStyle,
        parent_used: &Used,
        parent_content_abs: (f32, f32),
        ctx: &mut Context,
    ) {
        let parent_abs = (
            parent_content_abs.0 - parent_used.edge_left,
            parent_content_abs.1 - parent_used.edge_top,
        );
        let content_inline = (self.old.exact_rect(parent_frag).map_or(0.0, |r| r.width)
            - parent_used.edges_x)
            .max(0.0);
        let parent_inline_bfc = match ctx.direction {
            Direction::Ltr => parent_content_abs.0 - ctx.content_abs.0,
            Direction::Rtl => {
                ctx.content_inline - (parent_content_abs.0 - ctx.content_abs.0) - content_inline
            }
        };
        let parent_block_bfc = parent_content_abs.1 - ctx.content_abs.1;
        ctx.floats.set_band(Band {
            origin: parent_inline_bfc,
            inline: content_inline,
        });
        let parent_has_lines = self
            .old
            .fragments
            .get(parent_frag)
            .is_some_and(|f| !self.old.fragments.lines_for(f).is_empty());
        let parent = Parent {
            id: parent,
            style: parent_style,
            abs: parent_abs,
            content_abs: parent_content_abs,
            inline_bfc: parent_inline_bfc,
            block_bfc: parent_block_bfc,
            inline: content_inline,
            has_lines: parent_has_lines,
        };
        let (mut cursor, mut pending) = (0.0f32, MarginStrut::default());
        let mut child = self
            .old
            .boxes
            .get(parent.id)
            .and_then(|node| node.first_child);
        while let Some(id) = child {
            let next = self.old.boxes.get(id).and_then(|node| node.next_sibling);
            child = next;
            self.visit(id, &parent, &mut cursor, &mut pending, ctx);
        }
    }

    fn visit(
        &mut self,
        id: BoxId,
        parent: &Parent,
        cursor: &mut f32,
        pending: &mut MarginStrut,
        ctx: &mut Context,
    ) {
        let old = self.old;
        let Some(node) = old.boxes.get(id) else {
            return;
        };
        if matches!(node.kind, BoxKind::Inline | BoxKind::Text | BoxKind::Ruby) {
            return;
        }
        let Some(frag) = self.by_box.get(&id).copied() else {
            return;
        };
        let Some(rect) = old.exact_rect(frag) else {
            return;
        };
        let Some(style) = old.boxes.style(id) else {
            return;
        };
        if style.writing_mode != WritingMode::HorizontalTb {
            self.report.floats.refuse("vertical");
            return;
        }
        if matches!(style.position, PositionKind::Absolute | PositionKind::Fixed) {
            return;
        }
        let abs = (parent.abs.0 + rect.x, parent.abs.1 + rect.y);
        let used = resolve(style, parent.inline.max(0.0), None);
        let physical_x = abs.0 - parent.content_abs.0;
        let local_y = abs.1 - parent.content_abs.1;
        let local_x = match parent.style.direction {
            Direction::Ltr => physical_x,
            Direction::Rtl => parent.inline - physical_x - rect.width,
        };
        let logical_x = parent.inline_bfc + local_x;
        let logical_y = parent.block_bfc + local_y;
        let margin = old
            .fragments
            .get(frag)
            .map_or_else(Default::default, |f| f.margin(old.fragments));
        if matches!(style.float, FloatSide::Left | FloatSide::Right) {
            if parent.has_lines {
                self.report.floats.refuse("inline");
                return;
            }
            let child = Child {
                id,
                style,
                frag,
                rect,
                margin,
                used,
                logical_x,
                logical_y,
                abs,
            };
            self.float(&child, parent, cursor, pending, ctx);
            return;
        }
        let margin_top = margin.top;
        let margin_bottom = margin.bottom;
        let combined = Strut::from(*pending).with(Strut::of(margin_top));
        let flow_before = *cursor + combined.sum();
        let pre_y_bfc = parent.block_bfc + flow_before;
        let shift_y = used.shift.1;
        let old_y_bfc = logical_y - shift_y;
        let is_bfc = crate::fc::block::establishes_bfc(style, style.is_multicol());
        let clears = style.clear != crate::style_extract::ClearSide::None;
        if clears {
            let asked = self.report.cleared.ask();
            let cleared = ctx.floats.clearance(style, pre_y_bfc);
            let equal = bits(cleared, old_y_bfc);
            if asked {
                self.report.cleared.finish(equal);
            }
            if !equal {
                self.report.note(format!(
                    "clear {} node {:?} {} instead of {}",
                    id.index(),
                    node.node_id,
                    cleared,
                    old_y_bfc
                ));
            }
        }
        if is_bfc && !ctx.floats.is_empty() {
            let start = if clears {
                ctx.floats.clearance(style, pre_y_bfc)
            } else {
                pre_y_bfc
            };
            let start_margin = match parent.style.direction {
                Direction::Ltr => margin.left,
                Direction::Rtl => margin.right,
            };
            let end_margin = match parent.style.direction {
                Direction::Ltr => margin.right,
                Direction::Rtl => margin.left,
            };
            self.report.bands.ask();
            let (by, ls, le) = ctx.floats.band_for_block(
                start,
                rect.width,
                rect.height,
                (start_margin, end_margin),
            );
            let auto_margins = matches!(style.margin[1], LengthPctAuto::Auto)
                || matches!(style.margin[3], LengthPctAuto::Auto);
            let shift_x = match parent.style.direction {
                Direction::Ltr => used.shift.0,
                Direction::Rtl => -used.shift.0,
            };
            let equal_y = bits(by, old_y_bfc);
            let equal_x = auto_margins || bits(ls, local_x - shift_x);
            let equal = equal_y && equal_x;
            self.report.bands.finish(equal);
            if !equal {
                self.report.note(format!(
                    "band {} node {:?} at ({by} {ls} {le}) instead of ({old_y_bfc} {})",
                    id.index(),
                    node.node_id,
                    local_x - shift_x
                ));
            }
            if !auto_margins {
                self.report.lines.ask();
                let (left, right) = ctx.floats.band(by, rect.height);
                let equal_line = bits(left, ls) && bits(right, le);
                self.report.lines.finish(equal_line);
            }
        }
        let all = old.fragments.collapsed_margin(frag);
        if all.is_empty() {
            *cursor = (local_y - shift_y) + rect.height.max(0.0);
            *pending = MarginStrut::default();
            pending.append(margin_bottom);
        } else {
            pending.combine(all);
        }
        if is_bfc {
            let content_abs = (abs.0 + used.edge_left, abs.1 + used.edge_top);
            let content_inline = (rect.width - used.edges_x).max(0.0);
            let mut inner = Context {
                direction: style.direction,
                content_abs,
                content_inline,
                floats: Floats::new(
                    Band {
                        origin: 0.0,
                        inline: content_inline,
                    },
                    style.direction,
                ),
            };
            self.children(id, frag, style, &used, content_abs, &mut inner);
            self.check_end(&inner, frag, style, &used);
        } else {
            let content_abs = (abs.0 + used.edge_left, abs.1 + used.edge_top);
            self.children(id, frag, style, &used, content_abs, ctx);
        }
    }

    fn float(
        &mut self,
        child: &Child,
        parent: &Parent,
        cursor: &f32,
        pending: &MarginStrut,
        ctx: &mut Context,
    ) {
        let (id, style, frag, rect, margin, used) = (
            child.id,
            child.style,
            child.frag,
            &child.rect,
            &child.margin,
            &child.used,
        );
        let margin_box = MarginBox {
            inline: rect.width + margin.left + margin.right,
            block: rect.height + margin.top + margin.bottom,
            inline_start: match ctx.direction {
                Direction::Ltr => margin.left,
                Direction::Rtl => margin.right,
            },
            block_start: margin.top,
        };
        let asked = self.report.floats.ask();
        let flow = parent.block_bfc + *cursor + pending.sum();
        let (x, y) = ctx.floats.place(style, margin_box, flow, 0.0);
        let shift_x = match ctx.direction {
            Direction::Ltr => used.shift.0,
            Direction::Rtl => -used.shift.0,
        };
        let got = (parent.inline_bfc + x, y);
        let expected = (child.logical_x - shift_x, child.logical_y - used.shift.1);
        let equal = bits(got.0, expected.0) && bits(got.1, expected.1);
        if asked {
            self.report.floats.finish(equal);
        }
        if !equal {
            self.report.note(format!(
                "float {} node {:?} at ({}, {}) instead of ({}, {})",
                id.index(),
                self.old.boxes.get(id).and_then(|n| n.node_id),
                got.0,
                got.1,
                expected.0,
                expected.1
            ));
        }
        let Some(node) = self.old.boxes.get(id) else {
            return;
        };
        if node.first_child.is_some() {
            let content_abs = (child.abs.0 + used.edge_left, child.abs.1 + used.edge_top);
            let content_inline = (rect.width - used.edges_x).max(0.0);
            let mut inner = Context {
                direction: style.direction,
                content_abs,
                content_inline,
                floats: Floats::new(
                    Band {
                        origin: 0.0,
                        inline: content_inline,
                    },
                    style.direction,
                ),
            };
            self.children(id, frag, style, used, content_abs, &mut inner);
        }
    }
}
