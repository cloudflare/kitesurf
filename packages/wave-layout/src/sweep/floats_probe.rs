// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runs the float placement of `sweep::floats` beside the finished layout of a page and compares
//! each float place, each cleared block and each band. Read only.

use rustc_hash::FxHashMap;
use wave_dom::Document;

use super::floats::{Band, Floats, MarginBox};
use super::flow::{resolve, Strut, Used};
use super::probe::OldPage as OldLayout;
use crate::box_tree::BoxKind;
use crate::context::MarginStrut;
use crate::fragment::FragmentTree;
use crate::geometry::{Direction, PhysicalEdges, PhysicalRect, WritingMode};
use crate::style_extract::{BoxStyle, DisplayMode, FloatSide, LengthPctAuto, PositionKind};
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
    fn ask(&mut self) {
        self.asked += 1;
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
    floats: Floats,
}

/// The box whose children are being walked.
struct Parent<'a> {
    id: BoxId,
    style: &'a BoxStyle,
    inline_bfc: f32,
    block_bfc: f32,
    inline: f32,
    edge_top: f32,
    edge_left: f32,
    has_top_edge: bool,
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
    local_x: f32,
    local_y: f32,
}

struct Walk<'a> {
    old: OldLayout<'a>,
    doc: &'a Document,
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
            doc,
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
            self.report.floats.ask();
            self.report.floats.refuse("vertical");
            return;
        }
        let used = resolve(style, viewport_width.max(0.0), None);
        let content_inline = (rect.width - used.edges_x).max(0.0);
        let mut ctx = Context {
            direction: style.direction,
            floats: Floats::new(
                Band {
                    origin: 0.0,
                    inline: content_inline,
                },
                style.direction,
            ),
        };
        let parent = Parent {
            id: root,
            style,
            inline_bfc: 0.0,
            block_bfc: 0.0,
            inline: content_inline,
            edge_top: used.edge_top,
            edge_left: used.edge_left,
            has_top_edge: used.has_top_edge,
            has_lines: self.has_lines(frag),
        };
        self.children(root, &parent, true, &mut ctx);
    }

    fn has_lines(&self, frag: FragmentId) -> bool {
        self.old
            .fragments
            .get(frag)
            .is_some_and(|f| !self.old.fragments.lines_for(f).is_empty())
    }

    fn tag(&self, id: BoxId) -> String {
        self.old
            .boxes
            .get(id)
            .and_then(|node| node.node_id)
            .and_then(|node| self.doc.element(node))
            .map_or_else(String::new, |el| el.local_name.to_string())
    }

    fn close_open(&mut self, ctx: &mut Context) {
        ctx.floats.move_open_floats(1.0);
        ctx.floats.move_open_floats(0.0);
        ctx.floats.settle(0.0);
    }

    /// Walk the children of `parent` in document order inside `ctx`.
    fn children(&mut self, parent: BoxId, p: &Parent, is_bfc: bool, ctx: &mut Context) {
        ctx.floats.set_band(Band {
            origin: p.inline_bfc,
            inline: p.inline,
        });
        let mut top_open = !is_bfc && !p.has_top_edge;
        let (mut cursor, mut pending) = (0.0f32, MarginStrut::default());
        let mut child = self.old.boxes.get(parent).and_then(|node| node.first_child);
        while let Some(id) = child {
            let next = self.old.boxes.get(id).and_then(|node| node.next_sibling);
            child = next;
            self.visit(id, p, &mut top_open, &mut cursor, &mut pending, ctx);
        }
        if top_open {
            self.close_open(ctx);
        }
    }

    fn visit(
        &mut self,
        id: BoxId,
        parent: &Parent,
        top_open: &mut bool,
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
            self.report.floats.ask();
            self.report.floats.refuse("vertical");
            return;
        }
        if matches!(style.position, PositionKind::Absolute | PositionKind::Fixed) {
            return;
        }
        let physical_x = rect.x - parent.edge_left;
        let local_y = rect.y - parent.edge_top;
        let local_x = match parent.style.direction {
            Direction::Ltr => physical_x,
            Direction::Rtl => parent.inline - physical_x - rect.width,
        };
        let used = resolve(style, parent.inline.max(0.0), None);
        let margin = old
            .fragments
            .get(frag)
            .map_or_else(Default::default, |f| f.margin(old.fragments));
        let mirror = parent.style.direction != ctx.direction;
        let is_float = matches!(style.float, FloatSide::Left | FloatSide::Right);
        if !is_float
            && matches!(
                style.display,
                DisplayMode::InlineBlock
                    | DisplayMode::InlineFlex
                    | DisplayMode::InlineGrid
                    | DisplayMode::InlineTable
            )
        {
            let content_inline = (rect.width - used.edges_x).max(0.0);
            let mut inner = Context {
                direction: style.direction,
                floats: Floats::new(
                    Band {
                        origin: 0.0,
                        inline: content_inline,
                    },
                    style.direction,
                ),
            };
            let inner_parent = Parent {
                id,
                style,
                inline_bfc: 0.0,
                block_bfc: 0.0,
                inline: content_inline,
                edge_top: used.edge_top,
                edge_left: used.edge_left,
                has_top_edge: used.has_top_edge,
                has_lines: self.has_lines(frag),
            };
            self.children(id, &inner_parent, true, &mut inner);
            return;
        }
        if !is_float
            && matches!(
                style.display,
                DisplayMode::None
                    | DisplayMode::Contents
                    | DisplayMode::Inline
                    | DisplayMode::Ruby
                    | DisplayMode::RubyBase
                    | DisplayMode::RubyBaseContainer
                    | DisplayMode::RubyText
                    | DisplayMode::RubyTextContainer
            )
        {
            return;
        }
        if is_float {
            let child = Child {
                id,
                style,
                frag,
                rect,
                margin,
                used,
                local_x,
                local_y,
            };
            self.float(&child, parent, *top_open, cursor, pending, ctx);
            return;
        }
        let is_bfc = crate::fc::block::establishes_bfc(style, style.is_multicol());
        let clears = style.clear != crate::style_extract::ClearSide::None;
        let all = old.fragments.collapsed_margin(frag);
        let is_through = !all.is_empty();
        let was_top_open = *top_open;
        if !is_through && was_top_open {
            self.close_open(ctx);
            *top_open = false;
        }
        let combined = Strut::from(*pending).with(Strut::of(margin.top));
        let flow_before = *cursor + combined.sum();
        let pre_y_bfc = parent.block_bfc + flow_before;
        let shift_y = used.shift.1;
        let shift_x = match parent.style.direction {
            Direction::Ltr => used.shift.0,
            Direction::Rtl => -used.shift.0,
        };
        let old_y_bfc = parent.block_bfc + local_y - shift_y;
        if clears {
            self.report.cleared.ask();
            if mirror {
                self.report.cleared.refuse("mirror");
            } else if was_top_open {
                self.report.cleared.refuse("openTop");
            } else if is_through {
                self.report.cleared.refuse("collapseThrough");
            } else {
                let cleared = ctx.floats.clearance(style, pre_y_bfc);
                if bits(cleared, old_y_bfc) {
                    self.report.cleared.finish(true);
                } else if !bits(pre_y_bfc, old_y_bfc) {
                    self.report.cleared.refuse("cursor");
                } else {
                    self.report.cleared.finish(false);
                    self.report.note(format!(
                        "clear {} <{}> parent <{}> pre {} old {} end {} instead of {}",
                        id.index(),
                        self.tag(id),
                        self.tag(parent.id),
                        pre_y_bfc,
                        old_y_bfc,
                        ctx.floats.end(),
                        cleared
                    ));
                }
            }
        }
        if is_bfc && !ctx.floats.is_empty() {
            self.report.bands.ask();
            if mirror {
                self.report.bands.refuse("mirror");
            } else if was_top_open {
                self.report.bands.refuse("openTop");
            } else {
                let start = if clears {
                    ctx.floats.clearance(style, pre_y_bfc)
                } else {
                    pre_y_bfc
                };
                let auto_margins = matches!(style.margin[1], LengthPctAuto::Auto)
                    || matches!(style.margin[3], LengthPctAuto::Auto);
                let resolve_margin = |index: usize| match style.margin[index] {
                    LengthPctAuto::Auto => 0.0,
                    value => value.resolve(Some(parent.inline)).unwrap_or(0.0),
                };
                let (start_index, end_index) = match parent.style.direction {
                    Direction::Ltr => (3, 1),
                    Direction::Rtl => (1, 3),
                };
                let margins = (resolve_margin(start_index), resolve_margin(end_index));
                let (by, ls, le) =
                    ctx.floats
                        .band_for_block(start, rect.width, rect.height, margins);
                let equal_y = bits(by, old_y_bfc);
                let equal_x = auto_margins || bits(ls, local_x - shift_x);
                let equal = equal_y && equal_x;
                if equal {
                    self.report.bands.finish(true);
                } else if !bits(start, old_y_bfc) {
                    self.report.bands.refuse("cursor");
                } else {
                    self.report.bands.finish(false);
                    self.report.note(format!(
                        "band {} <{}> node {:?} at ({by} {ls} {le}) instead of ({old_y_bfc} {})",
                        id.index(),
                        self.tag(id),
                        node.node_id,
                        local_x - shift_x
                    ));
                }
                if !auto_margins && margins == (0.0, 0.0) {
                    self.report.lines.ask();
                    let (left, right) = ctx.floats.band(by, rect.height);
                    let equal_line = bits(left, ls) && bits(right, le);
                    self.report.lines.finish(equal_line);
                    if !equal_line {
                        self.report.note(format!(
                            "line band {} node {:?} at ({left} {right}) instead of ({ls} {le})",
                            id.index(),
                            node.node_id
                        ));
                    }
                }
            }
        }
        if is_through {
            pending.combine(all);
        } else {
            *cursor = (local_y - shift_y) + rect.height.max(0.0);
            *pending = MarginStrut::default();
            pending.append(margin.bottom);
        }
        let content_inline = (rect.width - used.edges_x).max(0.0);
        if is_bfc {
            let mut inner = Context {
                direction: style.direction,
                floats: Floats::new(
                    Band {
                        origin: 0.0,
                        inline: content_inline,
                    },
                    style.direction,
                ),
            };
            let inner_parent = Parent {
                id,
                style,
                inline_bfc: 0.0,
                block_bfc: 0.0,
                inline: content_inline,
                edge_top: used.edge_top,
                edge_left: used.edge_left,
                has_top_edge: used.has_top_edge,
                has_lines: self.has_lines(frag),
            };
            self.children(id, &inner_parent, true, &mut inner);
        } else {
            let edge_inline_start = match parent.style.direction {
                Direction::Ltr => used.edge_left,
                Direction::Rtl => used.edges_x - used.edge_left,
            };
            let child_parent = Parent {
                id,
                style,
                inline_bfc: parent.inline_bfc + local_x + edge_inline_start,
                block_bfc: parent.block_bfc + (local_y - shift_y) + used.edge_top,
                inline: content_inline,
                edge_top: used.edge_top,
                edge_left: used.edge_left,
                has_top_edge: used.has_top_edge,
                has_lines: self.has_lines(frag),
            };
            self.children(id, &child_parent, false, ctx);
        }
    }

    fn float(
        &mut self,
        child: &Child,
        parent: &Parent,
        top_open: bool,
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
        let mirror = parent.style.direction != ctx.direction;
        self.report.floats.ask();
        if parent.has_lines {
            self.report.floats.refuse("inline");
            return;
        }
        if mirror {
            self.report.floats.refuse("mirror");
            return;
        }
        let margin_box = MarginBox {
            inline: rect.width + margin.left + margin.right,
            block: rect.height + margin.top + margin.bottom,
            inline_start: match ctx.direction {
                Direction::Ltr => margin.left,
                Direction::Rtl => margin.right,
            },
            block_start: margin.top,
        };
        let flow = parent.block_bfc + *cursor + if top_open { 0.0 } else { pending.sum() };
        let (x, y) = if top_open {
            ctx.floats.place_open(style, margin_box, flow, 0.0, 0.0)
        } else {
            ctx.floats.place(style, margin_box, flow, 0.0)
        };
        let shift_x = match ctx.direction {
            Direction::Ltr => used.shift.0,
            Direction::Rtl => -used.shift.0,
        };
        let got = (x, y);
        let expected = (
            child.local_x - shift_x,
            parent.block_bfc + child.local_y - used.shift.1,
        );
        let equal = bits(got.0, expected.0) && bits(got.1, expected.1);
        let expected_flow = expected.1 - margin_box.block_start;
        if equal {
            self.report.floats.finish(true);
        } else if !bits(flow, expected_flow) {
            self.report.floats.refuse("cursor");
        } else if (got.0 - expected.0).abs() < 1e-3 && (got.1 - expected.1).abs() < 1e-3 {
            self.report.floats.refuse("bits");
        } else {
            self.report.floats.finish(false);
            self.report.note(format!(
                "float {} <{}> parent <{}> at ({}, {}) instead of ({}, {}), margin {:?}, flow {flow}, local ({}, {})",
                id.index(),
                self.tag(id),
                self.tag(parent.id),
                got.0,
                got.1,
                expected.0,
                expected.1,
                margin,
                child.local_x,
                child.local_y
            ));
        }
        let Some(node) = self.old.boxes.get(id) else {
            return;
        };
        if node.first_child.is_some() {
            let content_inline = (rect.width - used.edges_x).max(0.0);
            let mut inner = Context {
                direction: style.direction,
                floats: Floats::new(
                    Band {
                        origin: 0.0,
                        inline: content_inline,
                    },
                    style.direction,
                ),
            };
            let inner_parent = Parent {
                id,
                style,
                inline_bfc: 0.0,
                block_bfc: 0.0,
                inline: content_inline,
                edge_top: used.edge_top,
                edge_left: used.edge_left,
                has_top_edge: used.has_top_edge,
                has_lines: self.has_lines(frag),
            };
            self.children(id, &inner_parent, true, &mut inner);
        }
    }
}
