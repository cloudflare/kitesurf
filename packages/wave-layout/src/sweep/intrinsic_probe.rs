// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compares DOM intrinsic widths with the old engine: target blocks, and flex containers.

use wave_dom::{Document, NodeId};
use wave_text::TextContext;

use super::intrinsic::{self, REASONS};
use super::styles::Styles;
use crate::box_tree::{BoxKind, BoxTree};
use crate::context::ConstraintSpace;
use crate::fc::inline::LineFinder;
use crate::fc::LayoutCtx;
use crate::fragment::{FragmentTree, LayoutCache};
use crate::geometry::IntrinsicSizes;
use crate::style_extract::{DisplayMode, FloatSide, PositionKind};
use crate::{BoxId, LayoutEngine};

const MAX_LISTED: usize = 5;

/// The comparison of DOM intrinsic widths with the old layout of one page.
pub struct IntrinsicProbe {
    report: String,
}

struct Target {
    box_id: BoxId,
    node: NodeId,
    space: ConstraintSpace,
}

fn bits(sizes: IntrinsicSizes) -> [u32; 2] {
    [
        (sizes.min_content + 0.0).to_bits(),
        (sizes.max_content + 0.0).to_bits(),
    ]
}

fn is_block_target(
    boxes: &BoxTree,
    node: &crate::box_tree::BoxNode,
    style: &crate::style_extract::BoxStyle,
) -> bool {
    if node.node_id.is_none() {
        return false;
    }
    if !matches!(
        node.kind,
        BoxKind::Block | BoxKind::InlineBlock | BoxKind::TableCell
    ) {
        return false;
    }
    let parent = node.parent.and_then(|id| boxes.get(id));
    let flex_or_grid =
        parent.is_some_and(|parent| matches!(parent.kind, BoxKind::Flex | BoxKind::Grid));
    flex_or_grid
        || node.kind == BoxKind::TableCell
        || node.kind == BoxKind::InlineBlock
        || style.display == DisplayMode::InlineBlock
        || style.float != FloatSide::None
        || matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
}

fn gather(engine: &LayoutEngine, doc: &Document) -> (Vec<Target>, Vec<Target>) {
    let boxes = &engine.boxes;
    let mut blocks = Vec::new();
    let mut flex = Vec::new();
    for index in 0..boxes.len() as u32 {
        let Some(box_id) = BoxId::from_index(index) else {
            continue;
        };
        let Some(node) = boxes.get(box_id) else {
            continue;
        };
        let Some(style) = boxes.style(box_id) else {
            continue;
        };
        let block = is_block_target(boxes, node, style);
        let is_flex = node.kind == BoxKind::Flex;
        if !block && !is_flex {
            continue;
        }
        let Some(node_id) = node.node_id else {
            continue;
        };
        let mut space = ConstraintSpace::for_viewport(
            doc.viewport().width,
            doc.viewport().height,
            style.writing_mode,
            style.direction,
            doc.is_quirks_mode(),
        );
        space.pct_block = None;
        space.fixed_block = None;
        let target = Target {
            box_id,
            node: node_id,
            space,
        };
        if block {
            blocks.push(target);
        } else {
            flex.push(target);
        }
    }
    (blocks, flex)
}
fn run_new<'a>(
    doc: &'a Document,
    styles: &mut Styles<'a>,
    finder: &mut LineFinder<'_>,
    cache: &mut intrinsic::Cache,
    targets: &[Target],
) -> Vec<Result<IntrinsicSizes, intrinsic::Reason>> {
    targets
        .iter()
        .map(|target| intrinsic::widths(doc, styles, finder, cache, target.node, &target.space))
        .collect()
}

fn compare(
    ctx: &mut LayoutCtx<'_>,
    targets: &[Target],
    results: Vec<Result<IntrinsicSizes, intrinsic::Reason>>,
) -> (usize, usize, usize, String, Vec<String>) {
    let mut counts = [0u32; REASONS.len()];
    let (mut handled, mut equal) = (0usize, 0usize);
    let mut differences = Vec::new();
    for (target, result) in targets.iter().zip(results) {
        match result {
            Err(reason) => {
                let index = REASONS.iter().position(|(r, _)| *r == reason).unwrap_or(0);
                counts[index] += 1;
            }
            Ok(ours) => {
                handled += 1;
                let old = ctx.measure_intrinsic(target.box_id, &target.space);
                if bits(ours) == bits(old) {
                    equal += 1;
                } else if differences.len() < MAX_LISTED {
                    let style = ctx.boxes.style(target.box_id).expect("style");
                    let tag = ctx
                        .doc
                        .and_then(|d| d.element(target.node))
                        .map_or(String::new(), |e| e.local_name.to_string());
                    let mut kids = String::new();
                    if let Some(doc) = ctx.doc {
                        kids = brief(doc, target.node, 4);
                    }
                    differences.push(format!(
                        "box {} node {:?} <{tag}> kind {:?} display {:?} ws {:?} w {:?} kids [{}]: min {:?} max {:?} instead of min {:?} max {:?}",
                        target.box_id.raw(),
                        target.node,
                        ctx.boxes.get(target.box_id).map(|n| n.kind),
                        style.display,
                        style.white_space,
                        style.width,
                        kids,
                        ours.min_content,
                        ours.max_content,
                        old.min_content,
                        old.max_content,
                    ));
                }
            }
        }
    }
    let refused = REASONS
        .iter()
        .enumerate()
        .filter(|(index, _)| counts[*index] > 0)
        .map(|(index, (_, name))| format!("\"{name}\":{}", counts[index]))
        .collect::<Vec<_>>()
        .join(",");
    (targets.len(), handled, equal, refused, differences)
}

fn brief(doc: &Document, node: NodeId, depth: usize) -> String {
    let mut out = String::new();
    if depth == 0 {
        return out;
    }
    if let Some(el) = doc.element(node) {
        let display = doc
            .with_computed_style(node, |cv| format!("{:?}", cv.get_box().get_display()))
            .unwrap_or_default();
        out.push_str(&format!("<{}:{}> ", el.local_name, display));
        let mut next = doc.links(node).and_then(|l| l.first_child());
        while let Some(c) = next {
            next = doc.links(c).and_then(|l| l.next_sibling);
            if doc.element(c).is_some() {
                out.push_str(&brief(doc, c, depth - 1));
            } else if let Some(t) = doc.text(c) {
                let shown: String = t.chars().take(8).collect();
                out.push_str(&format!("t({:?}) ", shown));
            }
        }
    }
    out
}

impl IntrinsicProbe {
    /// Run the intrinsic walk over every target block and flex container of a laid-out page.
    pub fn new(engine: &mut LayoutEngine, doc: &Document, text: &mut TextContext) -> Self {
        let (block_targets, flex_targets) = gather(engine, doc);
        let (block_results, flex_results, quick_stats);
        {
            let mut styles = Styles::new(doc);
            let mut finder = LineFinder::new(text);
            let mut cache = intrinsic::Cache::default();
            block_results = run_new(doc, &mut styles, &mut finder, &mut cache, &block_targets);
            flex_results = run_new(doc, &mut styles, &mut finder, &mut cache, &flex_targets);
            quick_stats = finder.stats_json();
        }
        let mut fragments = FragmentTree::new();
        let mut cache = LayoutCache::new();
        let mut ctx = LayoutCtx::new(Some(doc), &engine.boxes, text, &mut fragments, &mut cache);
        ctx.suppress_cache = true;
        ctx.cache_enabled = false;
        let (containers, handled, equal, refused, differences) =
            compare(&mut ctx, &block_targets, block_results);
        let (flex_containers, flex_handled, flex_equal, flex_refused, flex_differences) =
            compare(&mut ctx, &flex_targets, flex_results);
        let mut report = format!(
            "{{\"containers\":{containers},\"handled\":{handled},\"equal\":{equal},\"refusals\":{{{refused}}},\"differences\":{differences:?},\"flexContainers\":{flex_containers},\"flexHandled\":{flex_handled},\"flexEqual\":{flex_equal},\"flexRefusals\":{{{flex_refused}}},\"flexDifferences\":{flex_differences:?}}}",
        );
        report.pop();
        report.push_str(&quick_stats);
        report.push('}');
        Self { report }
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
