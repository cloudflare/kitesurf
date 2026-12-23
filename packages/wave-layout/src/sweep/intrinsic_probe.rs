// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compares the DOM intrinsic widths with the old engine's measurement of every block that is a
//! flex item, grid item, table cell, inline-block, float or positioned box.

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

fn is_target(
    boxes: &BoxTree,
    box_id: BoxId,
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

fn gather(engine: &LayoutEngine, doc: &Document) -> Vec<Target> {
    let boxes = &engine.boxes;
    let mut targets = Vec::new();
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
        if !is_target(boxes, box_id, node, style) {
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
        targets.push(Target {
            box_id,
            node: node_id,
            space,
        });
    }
    targets
}

impl IntrinsicProbe {
    /// Run the intrinsic walk over every target block of a page that `engine` has laid out.
    pub fn new(engine: &mut LayoutEngine, doc: &Document, text: &mut TextContext) -> Self {
        let targets = gather(engine, doc);
        let mut results = Vec::with_capacity(targets.len());
        {
            let mut styles = Styles::new(doc);
            let mut finder = LineFinder::new(text);
            let mut cache = intrinsic::Cache::default();
            for target in &targets {
                results.push(intrinsic::widths(
                    doc,
                    &mut styles,
                    &mut finder,
                    &mut cache,
                    target.node,
                    &target.space,
                ));
            }
        }
        let mut fragments = FragmentTree::new();
        let mut cache = LayoutCache::new();
        let mut ctx = LayoutCtx::new(Some(doc), &engine.boxes, text, &mut fragments, &mut cache);
        ctx.suppress_cache = true;
        ctx.cache_enabled = false;
        let mut counts = [0u32; REASONS.len()];
        let (mut handled, mut equal) = (0u32, 0u32);
        let mut differences: Vec<String> = Vec::new();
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
                        let style = engine
                            .boxes
                            .style(target.box_id)
                            .expect("target box has a style");
                        let tag = doc
                            .element(target.node)
                            .map_or_else(String::new, |el| el.local_name.to_string());
                        let mut kids = String::new();
                        let mut next = doc.links(target.node).and_then(|links| links.first_child());
                        while let Some(child) = next {
                            if doc.text(child).is_some() {
                                let text = doc.text(child).unwrap_or("");
                                kids.push_str(&format!("t({:?}) ", &text[..text.len().min(12)]));
                            } else if let Some(el) = doc.element(child) {
                                kids.push_str(&format!("<{}> ", el.local_name));
                            }
                            next = doc.links(child).and_then(|links| links.next_sibling);
                        }
                        differences.push(format!(
                            "box {} node {:?} <{tag}> display {:?} ws {:?} w {:?} minw {:?} maxw {:?} dir {:?} kids [{}]: min {:?} max {:?} instead of min {:?} max {:?}",
                            target.box_id.raw(),
                            target.node,
                            style.display,
                            style.white_space,
                            style.width,
                            style.min_width,
                            style.max_width,
                            style.direction,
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
        let report = format!(
            "{{\"containers\":{},\"handled\":{handled},\"equal\":{equal},\"refusals\":{{{refused}}},\"differences\":{:?}}}",
            targets.len(),
            differences,
        );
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
