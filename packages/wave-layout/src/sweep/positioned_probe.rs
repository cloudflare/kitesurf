// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compare the positioned kernel with the finished layout of the old engine. Sizes are answered
//! by the old engine live, as in `flex_probe`.

use std::collections::BTreeMap;

use wave_dom::Document;
use wave_text::TextContext;

use super::probe::OldPage as OldLayout;
use super::positioned::{place, Input, Refusal, Sizes};
use crate::box_tree::{BoxKind, BoxTree};
use crate::context::{ConstraintSpace, OofStaticPosition};
use crate::fc::flex::helpers::is_oof;
use crate::fc::replaced_oof::{child_constraint_space, resolve_length};
use crate::fc::LayoutCtx;
use crate::fragment::{FragmentTree, LayoutCache};
use crate::geometry::{PhysicalRect, PhysicalSize, WritingMode};
use crate::style_extract::{BoxStyle, FloatSide, PositionKind};
use crate::{BoxId, FragmentId, LayoutEngine};

const MAX_LISTED: usize = 5;

#[derive(Default)]
struct Report {
    asked: usize,
    handled: usize,
    equal: usize,
    intrinsic: usize,
    at: usize,
    refused: BTreeMap<Refusal, usize>,
    differences: Vec<String>,
}

impl Report {
    fn difference(&mut self, box_id: BoxId, message: impl FnOnce() -> String) {
        if self.differences.len() < MAX_LISTED {
            self.differences
                .push(format!("box {}: {}", box_id.index(), message()));
        }
    }

    fn json(self) -> String {
        let reasons = self
            .refused
            .iter()
            .map(|(reason, count)| format!("\"{reason:?}\":{count}"))
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "{{\"asked\":{},\"handled\":{},\"equal\":{},\"intrinsic\":{},\"at\":{},\"refusals\":{{{reasons}}},\"differences\":{:?}}}",
            self.asked, self.handled, self.equal, self.intrinsic, self.at, self.differences
        )
    }
}

struct Answers<'a, 'b> {
    ctx: &'a mut LayoutCtx<'b>,
    id: BoxId,
    style: &'a BoxStyle,
    cb: PhysicalRect,
    cb_w: f32,
    cb_h: f32,
    intrinsic: usize,
    at: usize,
}

impl Sizes for Answers<'_, '_> {
    fn intrinsic(&mut self) -> (f32, f32) {
        self.intrinsic += 1;
        let mode = self.style.writing_mode;
        let mut space =
            ConstraintSpace::for_viewport(self.cb_w, self.cb_h, mode, self.style.direction, false);
        let inline_cb = if mode.is_vertical() {
            self.cb_h
        } else {
            self.cb_w
        };
        space.pct_inline = Some(inline_cb);
        space.fixed_inline = Some(inline_cb);
        let sizes = self.ctx.measure_intrinsic(self.id, &space);
        (sizes.min_content, sizes.max_content)
    }

    fn at(&mut self, inline: f32, block: Option<f32>) -> PhysicalSize {
        self.at += 1;
        let mut space =
            child_constraint_space(self.cb, self.style, Some(inline), block, block.is_some());
        let cb_block = if self.style.writing_mode.is_vertical() {
            self.cb_w
        } else {
            self.cb_h
        };
        space.pct_block = space.pct_block.or(Some(cb_block));
        space.keep_inline_band = (f32::MIN, f32::INFINITY);
        self.ctx.probe(self.id, &space).size
    }
}

fn fieldset_inset(old: OldLayout<'_>, doc: &Document, cb_frag: FragmentId) -> f32 {
    let Some(fieldset) = old.fragments.get(cb_frag) else {
        return 0.0;
    };
    let Some(node_id) = old.boxes.get(fieldset.box_id).and_then(|node| node.node_id) else {
        return 0.0;
    };
    let Some(el) = doc.element(node_id) else {
        return 0.0;
    };
    if !el.ns.is_html() || &*el.local_name != "fieldset" {
        return 0.0;
    }
    let legend_box = old.boxes.children(fieldset.box_id).find(|&child| {
        let Some(node) = old.boxes.get(child) else {
            return false;
        };
        let style = old.boxes.style_by_id(node.style_id);
        if matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
            || matches!(style.float, FloatSide::Left | FloatSide::Right)
        {
            return false;
        }
        node.node_id
            .and_then(|id| doc.element(id))
            .is_some_and(|el| el.ns.is_html() && &*el.local_name == "legend")
    });
    let Some(legend_box) = legend_box else {
        return 0.0;
    };
    let Some(legend_id) = old
        .fragments
        .children(cb_frag)
        .find(|&id| old.fragments.get(id).is_some_and(|f| f.box_id == legend_box))
    else {
        return 0.0;
    };
    let Some(legend) = old.fragments.get(legend_id) else {
        return 0.0;
    };
    let border_top = old
        .backup
        .unrounded_edges(cb_frag)
        .map_or_else(|| fieldset.border(old.fragments).top, |(border, _)| border.top);
    let margin = legend.margin(old.fragments);
    let height = old
        .exact_rect(legend_id)
        .map_or(legend.border_rect.height, |rect| rect.height);
    let top = ((border_top - height) * 0.5).max(0.0);
    (top + height + margin.bottom - border_top).max(0.0)
}

fn initial_containing_block(old: OldLayout<'_>, doc: &Document) -> PhysicalRect {
    let (x, y) = old
        .fragments
        .root()
        .and_then(|id| old.fragments.get(id))
        .map_or((0.0, 0.0), |fragment| {
            (fragment.border_rect.x, fragment.border_rect.y)
        });
    let viewport = doc.viewport();
    PhysicalRect {
        x: -x,
        y: -y,
        width: viewport.width,
        height: viewport.height,
    }
}

fn has_fixed_cb_ancestor(old: OldLayout<'_>, box_id: BoxId) -> bool {
    let mut current = old.boxes.get(box_id).and_then(|node| node.parent);
    while let Some(id) = current {
        let Some(node) = old.boxes.get(id) else {
            break;
        };
        if old.boxes.style_by_id(node.style_id).is_fixed_cb() {
            return true;
        }
        current = node.parent;
    }
    false
}

fn in_multicol(old: OldLayout<'_>, box_id: BoxId) -> bool {
    let mut current = Some(box_id);
    while let Some(id) = current {
        let Some(node) = old.boxes.get(id) else {
            break;
        };
        if old.boxes.style_by_id(node.style_id).is_multicol() {
            return true;
        }
        current = node.parent;
    }
    false
}

fn is_cb_inline_or_split(old: OldLayout<'_>, cb_box: BoxId, cb_frag: FragmentId) -> bool {
    let Some(cb_node) = old.boxes.get(cb_box) else {
        return true;
    };
    cb_node.kind == BoxKind::Inline
        || old.boxes.split_block_node(cb_box).is_some()
        || old.fragments.split_block_node(cb_frag).is_some()
        || cb_node
            .node_id
            .is_some_and(|node| old.fragments.split_parts(node).len() > 1)
}

fn containing_rect(
    old: OldLayout<'_>,
    doc: &Document,
    box_id: BoxId,
    style: &BoxStyle,
    cb_frag: FragmentId,
    cb_box: BoxId,
    cb_style: &BoxStyle,
) -> PhysicalRect {
    let Some(fragment) = old.fragments.get(cb_frag) else {
        return PhysicalRect::default();
    };
    let Some(exact) = old.exact_rect(cb_frag) else {
        return PhysicalRect::default();
    };
    let border = old
        .backup
        .unrounded_edges(cb_frag)
        .map_or_else(|| fragment.border(old.fragments), |(border, _)| border);
    let inset = fieldset_inset(old, doc, cb_frag);
    let padding_rect = PhysicalRect {
        x: border.left,
        y: border.top + inset,
        width: (exact.width - border.left - border.right).max(0.0),
        height: (exact.height - border.top - border.bottom).max(0.0) - inset,
    };
    if style.position == PositionKind::Fixed {
        if has_fixed_cb_ancestor(old, box_id) {
            return padding_rect;
        }
        return initial_containing_block(old, doc);
    }
    let is_root = old.boxes.root() == Some(cb_box);
    if !is_root || cb_style.is_abs_cb() {
        return padding_rect;
    }
    initial_containing_block(old, doc)
}

fn static_position(
    old: OldLayout<'_>,
    frag: FragmentId,
    style: &BoxStyle,
    cb: PhysicalRect,
    cb_style: &BoxStyle,
    cb_kind: BoxKind,
) -> OofStaticPosition {
    let Some(rect) = old.exact_rect(frag) else {
        return OofStaticPosition::default();
    };
    let Some(fragment) = old.fragments.get(frag) else {
        return OofStaticPosition::default();
    };
    let margin = fragment.margin(old.fragments);
    let [top, right, bottom, left] = style.inset;
    let h_auto = resolve_length(left, Some(cb.width)).is_none()
        && resolve_length(right, Some(cb.width)).is_none();
    let v_auto = resolve_length(top, Some(cb.height)).is_none()
        && resolve_length(bottom, Some(cb.height)).is_none();
    let mut pos = OofStaticPosition::default();
    if h_auto {
        let x_end = !matches!(cb_kind, BoxKind::Flex | BoxKind::Grid)
            && cb_style.direction == crate::geometry::Direction::Rtl;
        pos.x_end = x_end;
        pos.x = if x_end {
            rect.x + margin.right + rect.width
        } else {
            rect.x - margin.left
        };
    }
    if v_auto {
        pos.y = rect.y - margin.top;
    }
    pos
}

fn compare(
    old: OldLayout<'_>,
    ctx: &mut LayoutCtx<'_>,
    doc: &Document,
    frag: FragmentId,
    box_id: BoxId,
    style: &BoxStyle,
    report: &mut Report,
) {
    let Some(fragment) = old.fragments.get(frag) else {
        *report.refused.entry(Refusal::Missing).or_default() += 1;
        return;
    };
    let Some(cb_frag) = fragment.parent else {
        *report.refused.entry(Refusal::Missing).or_default() += 1;
        return;
    };
    let Some(cb_box) = old.fragments.get(cb_frag).map(|f| f.box_id) else {
        *report.refused.entry(Refusal::Missing).or_default() += 1;
        return;
    };
    let Some(cb_node) = old.boxes.get(cb_box) else {
        *report.refused.entry(Refusal::Missing).or_default() += 1;
        return;
    };
    let cb_style = old.boxes.style_by_id(cb_node.style_id);
    let cb = containing_rect(old, doc, box_id, style, cb_frag, cb_box, cb_style);
    let cb_inline_or_split = is_cb_inline_or_split(old, cb_box, cb_frag);
    let multicol = in_multicol(old, box_id);
    let static_pos = static_position(old, frag, style, cb, cb_style, cb_node.kind);
    let Some(node) = old.boxes.get(box_id) else {
        *report.refused.entry(Refusal::Missing).or_default() += 1;
        return;
    };
    let meta = *old.boxes.meta_of(node);
    let input = Input {
        style,
        kind: node.kind,
        meta: &meta,
        cb,
        cb_mode: cb_style.writing_mode,
        cb_direction: cb_style.direction,
        static_pos,
        cb_inline_or_split,
        multicol,
    };
    let cb_w = cb.width.max(0.0);
    let cb_h = cb.height.max(0.0);
    let mut answers = Answers {
        ctx,
        id: box_id,
        style,
        cb,
        cb_w,
        cb_h,
        intrinsic: 0,
        at: 0,
    };
    let result = place(&input, &mut answers);
    report.intrinsic += answers.intrinsic;
    report.at += answers.at;
    let result = match result {
        Ok(out) => out,
        Err(reason) => {
            *report.refused.entry(reason).or_default() += 1;
            return;
        }
    };
    report.handled += 1;
    let expected = old.exact_rect(frag).unwrap_or(fragment.border_rect);
    let margin = fragment.margin(old.fragments);
    let got = [
        cb.x + result.rect.x,
        cb.y + result.rect.y,
        result.rect.width,
        result.rect.height,
    ];
    let want = [expected.x, expected.y, expected.width, expected.height];
    let got_margins = result.margins;
    let want_margins = [margin.top, margin.right, margin.bottom, margin.left];
    let bits = |v: [f32; 4]| v.map(f32::to_bits);
    let equal = bits(got) == bits(want) && bits(got_margins) == bits(want_margins);
    if equal {
        report.equal += 1;
    } else {
        report.difference(box_id, || {
            format!(
                "rect {got:?} expected {want:?}, margins {got_margins:?} expected {want_margins:?}"
            )
        });
    }
}

/// Compare the positioned kernel with the finished old layout of a page.
pub fn positioned_probe(engine: &LayoutEngine, doc: &Document, text: &mut TextContext) -> String {
    let old = OldLayout {
        boxes: &engine.boxes,
        fragments: &engine.fragments,
        backup: &engine.round_backup,
    };
    let mut fragments = FragmentTree::new();
    let mut cache = LayoutCache::new();
    let mut ctx = LayoutCtx::new(Some(doc), old.boxes, text, &mut fragments, &mut cache);
    let mut report = Report::default();
    let mut stack: Vec<FragmentId> = old.fragments.root().into_iter().collect();
    while let Some(id) = stack.pop() {
        stack.extend(old.fragments.children(id));
        let Some(fragment) = old.fragments.get(id) else {
            continue;
        };
        let Some(node) = old.boxes.get(fragment.box_id) else {
            continue;
        };
        let style = old.boxes.style_by_id(node.style_id);
        if !is_oof(style) {
            continue;
        }
        report.asked += 1;
        compare(old, &mut ctx, doc, id, fragment.box_id, style, &mut report);
    }
    report.json()
}
