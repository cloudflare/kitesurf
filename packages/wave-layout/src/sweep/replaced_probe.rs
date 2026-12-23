// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compares the size, intrinsic widths and baselines that `sweep::replaced` works out from the DOM
//! and the style of every replaced box with the finished layout of the same page.

use std::collections::BTreeMap;
use wave_dom::Document;
use wave_text::TextContext;

use super::probe::OldPage as OldLayout;
use super::replaced::{self, Refusal};
use crate::box_tree::{BoxKind, BoxNode};
use crate::context::ConstraintSpace;
use crate::fc::LayoutCtx;
use crate::fragment::{FragmentTree, LayoutCache};
use crate::geometry::{LogicalSize, WritingMode};
use crate::style_extract::{BoxStyle, FloatSide, PositionKind};
use crate::{BoxId, FragmentId, LayoutEngine};

const MAX_LISTED: usize = 5;

/// Why a replaced box was not measured from the DOM and its style.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Reason {
    /// The DOM and style said nothing usable.
    Meta(Refusal),
    /// The box has no fragment in the finished layout.
    NoFragment,
    /// The box has no parent box.
    NoParent,
    /// The parent is out of flow, vertical or not a block container.
    Parent,
    /// The parent has a percentage height, so its block size is not known here.
    ParentHeight,
    /// The box itself is out of flow or vertical, so the space below is not its space.
    BoxSpace,
}

#[derive(Default)]
struct Report {
    asked: usize,
    handled: usize,
    equal: usize,
    refused: BTreeMap<Reason, usize>,
    differences: Vec<String>,
}

impl Report {
    fn difference(&mut self, node: u32, message: impl FnOnce() -> String) {
        if self.differences.len() < MAX_LISTED {
            self.differences.push(format!("node {node}: {}", message()));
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
            "{{\"asked\":{},\"handled\":{},\"equal\":{},\"refusals\":{{{reasons}}},\"differences\":{:?}}}",
            self.asked, self.handled, self.equal, self.differences
        )
    }
}

fn first_fragment_of(old: OldLayout<'_>, box_id: BoxId) -> Option<FragmentId> {
    (0..old.fragments.len() as u32)
        .filter_map(FragmentId::from_index)
        .find(|id| old.fragments.get(*id).is_some_and(|f| f.box_id == box_id))
}

fn content_size(old: OldLayout<'_>, fragment: FragmentId) -> Option<(f32, f32)> {
    let rect = old.exact_rect(fragment)?;
    let fragment = old.fragments.get(fragment)?;
    let p = fragment.padding(old.fragments);
    let b = fragment.border(old.fragments);
    Some((
        (rect.width - (p.left + p.right + b.left + b.right)).max(0.0),
        (rect.height - (p.top + p.bottom + b.top + b.bottom)).max(0.0),
    ))
}

fn is_in_flow(style: &BoxStyle) -> bool {
    style.position == PositionKind::Static && style.float == FloatSide::None
}

fn is_block_container(kind: BoxKind) -> bool {
    matches!(
        kind,
        BoxKind::Block
            | BoxKind::AnonymousBlock
            | BoxKind::InlineBlock
            | BoxKind::TableCell
            | BoxKind::TableCaption
    )
}

/// The space of a replaced box as a child of its in-flow horizontal parent, as `flex_probe` builds
/// the space of a flex item.
fn child_space(
    doc: &Document,
    old: OldLayout<'_>,
    node: &BoxNode,
    style: &BoxStyle,
) -> Result<ConstraintSpace, Reason> {
    if !is_in_flow(style) || style.writing_mode != WritingMode::HorizontalTb {
        return Err(Reason::BoxSpace);
    }
    let parent_id = node.parent.ok_or(Reason::NoParent)?;
    let parent = old.boxes.get(parent_id).ok_or(Reason::NoParent)?;
    let parent_style = old.boxes.style_by_id(parent.style_id);
    if !is_in_flow(parent_style)
        || parent_style.writing_mode != WritingMode::HorizontalTb
        || !is_block_container(parent.kind)
    {
        return Err(Reason::Parent);
    }
    let fragment = first_fragment_of(old, parent_id).ok_or(Reason::NoFragment)?;
    let (inline, block) = content_size(old, fragment).ok_or(Reason::NoFragment)?;
    let height = parent_style.height;
    if height.has_percentage() {
        return Err(Reason::ParentHeight);
    }
    let block = (!height.is_auto()).then_some(block);
    let viewport = doc.viewport();
    let mut space = ConstraintSpace::for_viewport(
        viewport.width,
        viewport.height,
        style.writing_mode,
        style.direction,
        doc.is_quirks_mode(),
    );
    space.pct_inline = Some(inline);
    space.fixed_inline = Some(inline);
    space.available = LogicalSize {
        inline,
        block: block.unwrap_or(space.available.block),
    };
    space.pct_block = block;
    space.fixed_block = None;
    space.used_inline = None;
    space.used_block = None;
    space.is_new_bfc = false;
    Ok(space)
}

fn bits2(a: f32, b: f32) -> [u32; 2] {
    [(a + 0.0).to_bits(), (b + 0.0).to_bits()]
}

fn option_bits(value: Option<f32>) -> Option<u32> {
    value.map(|value| (value + 0.0).to_bits())
}

fn meta_of(
    doc: &Document,
    old: OldLayout<'_>,
    node: &BoxNode,
    style: &BoxStyle,
    text: &mut TextContext,
) -> Result<crate::box_tree::BoxMetadata, Reason> {
    let Some(id) = node.node_id else {
        if !node.is_marker_image() {
            return Err(Reason::Meta(Refusal::NoNode));
        }
        let item = node
            .parent
            .and_then(|id| old.boxes.get(id))
            .and_then(|parent| parent.node_id);
        let natural = item
            .and_then(|item| replaced::marker_natural(doc, item))
            .ok_or(Reason::Meta(Refusal::NoNode))?;
        return Ok(replaced::marker_meta(style, natural, text));
    };
    replaced::meta(doc, id, style, text).map_err(Reason::Meta)
}

fn compare_box(
    doc: &Document,
    old: OldLayout<'_>,
    text: &mut TextContext,
    id: BoxId,
    node: &BoxNode,
    report: &mut Report,
) {
    let style = old.boxes.style_by_id(node.style_id);
    let label = node.node_id.map_or(u32::MAX, |id| id.raw());
    let Some(fragment) = first_fragment_of(old, id) else {
        *report.refused.entry(Reason::NoFragment).or_default() += 1;
        return;
    };
    let space = match child_space(doc, old, node, style) {
        Ok(space) => space,
        Err(reason) => {
            *report.refused.entry(reason).or_default() += 1;
            return;
        }
    };
    let meta = match meta_of(doc, old, node, style, text) {
        Ok(meta) => meta,
        Err(reason) => {
            *report.refused.entry(reason).or_default() += 1;
            return;
        }
    };
    let size = replaced::size(style, &meta, &space);
    let (min, max) = replaced::intrinsic(style, &meta, &space);
    let (first, last) = replaced::baselines(Some(doc), node.node_id, style, &meta, &space, text);
    let measured = {
        let mut fragments = FragmentTree::new();
        let mut cache = LayoutCache::new();
        let mut ctx = LayoutCtx::new(Some(doc), old.boxes, text, &mut fragments, &mut cache);
        ctx.measure_intrinsic(id, &space)
    };
    report.handled += 1;
    let expected = old.exact_rect(fragment).unwrap_or_default();
    let old_fragment = old.fragments.get(fragment);
    let expected_baselines = (
        old_fragment.and_then(|f| f.first_baseline()),
        old_fragment.and_then(|f| f.last_baseline()),
    );
    let equal = bits2(size.width, size.height) == bits2(expected.width, expected.height)
        && bits2(min, max) == bits2(measured.min_content, measured.max_content)
        && (option_bits(first), option_bits(last))
            == (
                option_bits(expected_baselines.0),
                option_bits(expected_baselines.1),
            );
    if equal {
        report.equal += 1;
        return;
    }
    report.difference(label, || {
        format!(
            "size {} {} expected {} {}, intrinsic {} {} expected {} {}, baselines {:?} {:?} expected {:?}",
            size.width, size.height, expected.width, expected.height, min, max,
            measured.min_content, measured.max_content, first, last, expected_baselines
        )
    });
}

/// Compare every replaced box of a page that `engine` has laid out with the DOM and its style.
pub fn replaced_probe(engine: &LayoutEngine, doc: &Document, text: &mut TextContext) -> String {
    let old = OldLayout {
        boxes: &engine.boxes,
        fragments: &engine.fragments,
        backup: &engine.round_backup,
    };
    let mut report = Report::default();
    for index in 0..old.boxes.len() as u32 {
        let Some(id) = BoxId::from_index(index) else {
            continue;
        };
        let Some(node) = old.boxes.get(id) else {
            continue;
        };
        if node.kind != BoxKind::Replaced {
            continue;
        }
        report.asked += 1;
        compare_box(doc, old, text, id, node, &mut report);
    }
    report.json()
}
