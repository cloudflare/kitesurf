// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runs the table kernel beside the finished layout of a page and compares the two. Read only:
//! every answer of `ItemSizes` is a trial layout of the old engine that is taken back.

use std::fmt::Write as _;

use rustc_hash::FxHashMap;
use wave_dom::{Document, NodeId};
use wave_text::TextContext;

use super::island::OldLayout;
use super::table::{
    intrinsic, layout, CaptionPart, CellPart, ItemSize, ItemSizes, RowPart, TableInput, TableOut,
    TableScratch, REFUSALS,
};
use crate::box_tree::{BoxKind, BoxTree};
use crate::context::ConstraintSpace;
use crate::fc::table::{
    collect_structure, column_width, edges, padding_edges, table_edges, table_is_flex_or_grid_item,
    CellPlan, Collapsed, Run, Structure,
};
use crate::fc::LayoutCtx;
use crate::fragment::{FragmentTree, LayoutCache};
use crate::geometry::PhysicalRect;
use crate::style_extract::{BorderCollapse, DisplayMode, FloatSide, LengthPctAuto, PositionKind};
use crate::{BoxId, FragmentId, LayoutEngine};

const MAX_LISTED: usize = 14;

/// The comparison of the table kernel with the old layout of one page.
pub struct TableProbe {
    report: String,
}

fn bits(rect: PhysicalRect) -> [u32; 4] {
    [rect.x, rect.y, rect.width, rect.height].map(|value| (value + 0.0).to_bits())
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

/// What the kernel is asked about one table, with the old engine's answers beside it.
struct Gathered {
    table: BoxId,
    structure: Structure,
    content_inline: f32,
    available: f32,
    pct_block: Option<f32>,
    old_width: f32,
    imposed: Option<f32>,
    unknown_available: bool,
    chain: String,
    cells: Vec<CellPart>,
    rows: Vec<RowPart>,
    captions: Vec<CaptionPart>,
    collapsed: Option<Collapsed>,
    col_auto: Vec<LengthPctAuto>,
    col_fixed: Vec<LengthPctAuto>,
    case: Option<String>,
    items: Vec<BoxId>,
    kinds: Vec<&'static str>,
    old: Vec<PhysicalRect>,
    old_height: f32,
    old_baselines: (Option<f32>, Option<f32>),
    node: Option<NodeId>,
}

impl TableProbe {
    /// Run the kernel over every table of a page that `engine` has laid out.
    pub fn new(engine: &mut LayoutEngine, doc: &Document, text: &mut TextContext) -> Self {
        let tables = gather(&engine.boxes, doc, &engine.fragments, &engine.round_backup);
        let mut cache = LayoutCache::new();
        let mut ctx = LayoutCtx::new(
            Some(doc),
            &engine.boxes,
            text,
            &mut engine.fragments,
            &mut cache,
        );
        ctx.suppress_cache = true;
        ctx.cache_enabled = false;
        let report = run_tables(&mut ctx, doc, &tables);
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

fn gather(
    boxes: &BoxTree,
    doc: &Document,
    fragments: &FragmentTree,
    backup: &crate::round_grid::RoundBackup,
) -> Vec<Gathered> {
    let old = OldLayout {
        boxes,
        fragments,
        backup,
    };
    let by_box = fragments_by_box(fragments);
    let mut out = Vec::new();
    for index in 0..boxes.len() as u32 {
        let Some(table) = BoxId::from_index(index) else {
            continue;
        };
        let Some(node) = boxes.get(table) else {
            continue;
        };
        if node.kind != BoxKind::Table {
            continue;
        }
        let Some(style) = boxes.style(table) else {
            continue;
        };
        let structure = collect_structure(boxes, Some(doc), table, false);
        let collapsed = (style.border_collapse == BorderCollapse::Collapse)
            .then(|| Collapsed::build(boxes, Some(doc), table, &structure));
        let mut col_auto = Vec::with_capacity(structure.cols);
        let mut col_fixed = Vec::with_capacity(structure.cols);
        for i in 0..structure.cols {
            col_auto.push(column_width(boxes, &structure, i, false));
            let fixed = structure
                .col_specs
                .iter()
                .filter(|(col, _)| *col == i)
                .filter_map(|(_, id)| boxes.style(*id))
                .map(|s| s.width)
                .find(|w| {
                    matches!(
                        w,
                        LengthPctAuto::Px(_)
                            | LengthPctAuto::Percent(_)
                            | LengthPctAuto::Calc { .. }
                    )
                })
                .unwrap_or(LengthPctAuto::Auto);
            col_fixed.push(fixed);
        }
        let case = node.node_id.and_then(|n| {
            let text = doc.text_content(n);
            let start = text.find("case:")? + 5;
            let end = text[start..]
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
                .map_or(text.len(), |offset| start + offset);
            Some(text[start..end].to_string())
        });
        let Some(&table_frag) = by_box.get(&table) else {
            continue;
        };
        let Some(table_rect) = old.exact_rect(table_frag) else {
            continue;
        };
        let (border, padding, ..) = table_edges(style, collapsed.as_ref(), 0.0);
        let bp = border[1] + border[3] + padding[1] + padding[3];
        let content_inline = (table_rect.width - bp).max(0.0);
        let parent = fragments.get(table_frag).and_then(|f| f.parent);
        // A block child's percentage block basis is the content height of its nearest ancestor with
        // a definite height; an auto-height box passes its own basis on.
        let mut pct_block = None;
        let mut walk = parent;
        for _ in 0..32 {
            let Some(id) = walk else { break };
            let Some(fragment) = fragments.get(id) else {
                break;
            };
            let Some(style) = boxes.style(fragment.box_id) else {
                break;
            };
            if !style.height.is_auto() {
                if let Some(rect) = old.exact_rect(id) {
                    let border = fragment.border(fragments);
                    let padding = fragment.padding_rect(fragments);
                    pct_block =
                        Some((rect.height - border.top - border.bottom - padding.height).max(0.0));
                }
                break;
            }
            walk = fragment.parent;
        }
        let parent_content = fragments
            .get(table_frag)
            .and_then(|f| f.parent)
            .and_then(|parent| {
                let rect = old.exact_rect(parent)?;
                let (border, padding) = old.backup.unrounded_edges(parent)?;
                Some(
                    (rect.width - border.left - border.right - padding.left - padding.right)
                        .max(0.0),
                )
            })
            .unwrap_or(content_inline + bp);
        // A percentage width needs the containing block's inline size, which the finished layout
        // only gives back when every ancestor is a plain block; otherwise take the width given.
        let unknown_available = !plain_ancestors(boxes, table)
            || matches!(
                style.width,
                LengthPctAuto::Percent(_) | LengthPctAuto::Calc { .. }
            );
        let imposed = if unknown_available {
            Some(table_rect.width)
        } else {
            None
        };
        let available = parent_content;
        let chain = if unknown_available {
            ancestor_chain(boxes, table)
        } else {
            String::new()
        };
        let mut items: Vec<BoxId> = Vec::new();
        let mut old_rects: Vec<PhysicalRect> = Vec::new();
        let mut kinds: Vec<&'static str> = Vec::new();
        let mut missing = false;
        let rect_of = |id: BoxId| -> Option<PhysicalRect> {
            let frag = *by_box.get(&id)?;
            let rect = old.exact_rect(frag)?;
            let (x, y) = old.exact_offset_within(frag, table_frag)?;
            Some(PhysicalRect {
                x,
                y,
                width: rect.width,
                height: rect.height,
            })
        };
        let mut cells = Vec::with_capacity(structure.cells.len());
        for cell in &structure.cells {
            if boxes.style(cell.box_id).is_none() {
                missing = true;
                break;
            }
            let Some(rect) = rect_of(cell.box_id) else {
                missing = true;
                break;
            };
            items.push(cell.box_id);
            old_rects.push(rect);
            kinds.push("cell");
            cells.push(CellPart {
                item: items.len() - 1,
                row: cell.row,
                col: cell.col,
                row_span: cell.row_span,
                col_span: cell.col_span,
            });
        }
        let mut rows = Vec::with_capacity(structure.rows.len());
        let mut groups: FxHashMap<BoxId, usize> = FxHashMap::default();
        if !missing {
            for &(rid, gid) in &structure.rows {
                let Some(rid) = rid.filter(|id| boxes.style(*id).is_some()) else {
                    missing = true;
                    break;
                };
                let Some(rect) = rect_of(rid) else {
                    missing = true;
                    break;
                };
                items.push(rid);
                old_rects.push(rect);
                kinds.push("row");
                let row_item = items.len() - 1;
                let group = match gid {
                    Some(gid) if boxes.style(gid).is_some() => {
                        let next = items.len();
                        let item = *groups.entry(gid).or_insert(next);
                        if item == next {
                            let Some(rect) = rect_of(gid) else {
                                missing = true;
                                break;
                            };
                            items.push(gid);
                            old_rects.push(rect);
                            kinds.push("group");
                        }
                        Some(item)
                    }
                    _ => None,
                };
                rows.push(RowPart {
                    item: row_item,
                    group,
                });
            }
        }
        if missing || items.len() != old_rects.len() {
            continue;
        }
        let mut captions = Vec::new();
        let sides = structure
            .top_caps
            .iter()
            .map(|id| (*id, false))
            .chain(structure.bottom_caps.iter().map(|id| (*id, true)));
        for (id, bottom) in sides {
            if boxes.style(id).is_none() {
                missing = true;
                break;
            }
            let Some(rect) = rect_of(id) else {
                missing = true;
                break;
            };
            items.push(id);
            old_rects.push(rect);
            kinds.push("caption");
            captions.push(CaptionPart {
                item: items.len() - 1,
                bottom,
            });
        }
        if missing {
            continue;
        }
        let old_baselines = fragments
            .get(table_frag)
            .map_or((None, None), |f| (f.first_baseline(), f.last_baseline()));
        out.push(Gathered {
            table,
            structure,
            content_inline,
            available,
            pct_block,
            old_width: table_rect.width,
            imposed,
            unknown_available,
            chain,
            cells,
            rows,
            captions,
            collapsed,
            col_auto,
            col_fixed,
            case,
            items,
            kinds,
            old: old_rects,
            old_height: table_rect.height,
            old_baselines,
            node: node.node_id,
        });
    }
    out
}

/// `ItemSizes` over the old engine: every question is a trial layout that is taken back.
struct ProbeItems<'a, 'b, 'c, 'd> {
    run: &'a mut Run<'b, 'c, 'd>,
    ids: &'a [BoxId],
    laid: &'a [CellPlan],
    cells: usize,
    border_box_width: f32,
}

impl ItemSizes for ProbeItems<'_, '_, '_, '_> {
    fn style(&self, item: usize) -> &crate::style_extract::BoxStyle {
        self.run
            .boxes
            .style(self.ids[item])
            .expect("the probe checked every style")
    }

    fn intrinsic(&mut self, item: usize) -> (f32, f32) {
        let id = self.ids[item];
        let sizes = self.run.ctx.measure_cell(id, self.run.space);
        (sizes.min_content, sizes.max_content)
    }

    fn at(&mut self, item: usize, inline: f32, _block: Option<f32>) -> ItemSize {
        let (id, padding, border, force_content) = if item < self.cells {
            let laid = &self.laid[item];
            (
                laid.cell.box_id,
                laid.padding,
                laid.border,
                laid.force_content,
            )
        } else {
            let id = self.ids[item];
            let style = self
                .run
                .boxes
                .style(id)
                .expect("the probe checked every style");
            (
                id,
                padding_edges(style, self.border_box_width),
                edges(style.border),
                true,
            )
        };
        let mut child = self
            .run
            .leaf_space(id, inline, padding, border, force_content);
        child.abs_block_y = self.run.space.abs_block_y;
        let probed = self.run.ctx.probe(id, &child);
        ItemSize {
            block: probed.size.height,
            first_baseline: probed.first_baseline,
            last_baseline: probed.last_baseline,
        }
    }
}

fn run_tables(ctx: &mut LayoutCtx<'_>, doc: &Document, tables: &[Gathered]) -> String {
    let boxes = ctx.boxes;
    let quirks = doc.is_quirks_mode();
    let mut counts = [0u32; REFUSALS.len()];
    let (mut handled, mut equal, mut items, mut questions) = (0u32, 0u32, 0u32, 0u32);
    let mut unknown = 0u32;
    let (mut intrinsic_compared, mut intrinsic_equal, mut intrinsic_diff) = (0u32, 0u32, 0u32);
    let mut chains: Vec<String> = Vec::new();
    let mut differences: Vec<String> = Vec::new();
    let mut cases: Vec<(String, String)> = Vec::new();
    let mut scratch = TableScratch::default();
    let mut out = TableOut::default();
    for table in tables {
        let Some(style) = boxes.style(table.table) else {
            continue;
        };
        let (border, padding, sx, _) = table_edges(style, table.collapsed.as_ref(), 0.0);
        let bp = border[1] + border[3] + padding[1] + padding[3];
        let content_width = table.content_inline;
        let available = table.available;
        let mut space = ConstraintSpace::for_viewport(
            available,
            0.0,
            style.writing_mode,
            style.direction,
            quirks,
        );
        space.available.inline = available;
        space.pct_inline = Some(available);
        space.fixed_inline = Some(available);
        let basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
        let input = TableInput {
            style,
            available,
            content_block: None,
            pct_block: table.pct_block,
            basis,
            imposed: table.imposed,
            quirks,
            cols: table.structure.cols,
            items: table.items.len(),
            cells: &table.cells,
            rows: &table.rows,
            captions: &table.captions,
            collapsed: table.collapsed.as_ref(),
            table: table.table,
            col_auto: &table.col_auto,
            col_fixed: &table.col_fixed,
            collapsed_tracks: table.structure.collapsed_rows.iter().any(|&v| v)
                || table.structure.collapsed_cols.iter().any(|&v| v),
        };
        let zeros = vec![0.0f32; table.structure.cols];
        let mut run = Run {
            ctx: &mut *ctx,
            boxes,
            space: &space,
            table_mode: style.writing_mode,
            table_dir: style.direction,
            percent_basis: content_width,
            exclusions: crate::context::ExclusionSpace::new(),
        };
        let laid = run.plan_cells(&table.structure, table.collapsed.as_ref(), &zeros, sx);
        let result = {
            let mut sizes = ProbeItems {
                run: &mut run,
                ids: &table.items,
                laid: &laid,
                cells: table.cells.len(),
                border_box_width: content_width + bp,
            };
            layout(&input, &mut sizes, &mut scratch, &mut out)
        };
        if let Err(reason) = result {
            let index = REFUSALS.iter().position(|(r, _)| *r == reason).unwrap_or(0);
            counts[index] += 1;
            if let Some(name) = &table.case {
                cases.push((name.clone(), format!("refused:{}", REFUSALS[index].1)));
            }
            continue;
        }
        // Only a table the kernel handles is asked for its intrinsic size: one it refuses may
        // still differ there, and the caller falls back to the old engine anyway.
        if table.case.is_some() {
            let mut intrinsic_scratch = TableScratch::default();
            let own = {
                let mut sizes = ProbeItems {
                    run: &mut run,
                    ids: &table.items,
                    laid: &laid,
                    cells: table.cells.len(),
                    border_box_width: content_width + bp,
                };
                intrinsic(&input, &mut sizes, &mut intrinsic_scratch)
            };
            if style.width.is_auto()
                && style.min_width.is_auto()
                && style.max_width.is_auto()
                && table.captions.is_empty()
            {
                intrinsic_compared += 1;
                let old = run.ctx.measure_intrinsic(table.table, &space);
                let same = ((own.0 - bp) + 0.0).to_bits() == (old.min_content + 0.0).to_bits()
                    && ((own.1 - bp) + 0.0).to_bits() == (old.max_content + 0.0).to_bits();
                if same {
                    intrinsic_equal += 1;
                } else {
                    intrinsic_diff += 1;
                    if differences.len() < MAX_LISTED {
                        differences.push(format!(
                            "intrinsic of table {} ({:?}): ({}, {}) instead of ({}, {})",
                            table.table.raw(),
                            table.node.map(|n| doc
                                .text_content(n)
                                .chars()
                                .take(30)
                                .collect::<String>()),
                            own.0 - bp,
                            own.1 - bp,
                            old.min_content,
                            old.max_content,
                        ));
                    }
                }
            }
        }
        handled += 1;
        items += table.cells.len() as u32;
        questions += out.questions[0] + out.questions[1];
        let mut is_same = (out.block_size + 0.0).to_bits() == (table.old_height + 0.0).to_bits();
        is_same &= (out.inline_size + 0.0).to_bits() == (table.old_width + 0.0).to_bits();
        if table.unknown_available {
            unknown += 1;
            if !table.chain.is_empty() && chains.len() < MAX_LISTED {
                chains.push(format!("table {}: {}", table.table.raw(), table.chain));
            }
        }
        let same_baselines = |own: Option<f32>, old: Option<f32>| match old {
            None => true,
            Some(old) => own.is_some_and(|own| (own + 0.0).to_bits() == (old + 0.0).to_bits()),
        };
        is_same &= same_baselines(out.first_baseline, table.old_baselines.0);
        is_same &= same_baselines(out.last_baseline, table.old_baselines.1);
        let mut worst: Option<String> = None;
        for (index, old) in table.old.iter().enumerate() {
            let own = out.rects.get(index).copied().unwrap_or_default();
            if bits(own) == bits(*old) {
                continue;
            }
            is_same = false;
            if worst.is_none() {
                worst = Some(format!(
                    "table {} {} {} ({}): {} instead of {}",
                    table.table.raw(),
                    table.kinds.get(index).copied().unwrap_or("item"),
                    index,
                    table.node.map_or_else(String::new, |n| format!("{n:?}")),
                    show(own),
                    show(*old),
                ));
            }
        }
        if is_same {
            equal += 1;
        } else if differences.len() < MAX_LISTED {
            differences.push(worst.unwrap_or_else(|| {
                format!(
                    "table {}: height {} instead of {}, baselines {:?} instead of {:?}",
                    table.table.raw(),
                    out.block_size,
                    table.old_height,
                    (out.first_baseline, out.last_baseline),
                    table.old_baselines,
                )
            }));
        }
        if let Some(name) = &table.case {
            cases.push((
                name.clone(),
                if is_same { "ok" } else { "diff" }.to_string(),
            ));
        }
    }
    let mut report = String::from("{");
    let _ = write!(
        report,
        "\"containers\":{},\"handled\":{handled},\"equal\":{equal},\"items\":{items},\"questions\":{questions}",
        tables.len(),
    );
    let per = if items == 0 {
        0.0
    } else {
        questions as f64 / items as f64
    };
    let _ = write!(report, ",\"questionsPerItem\":{per:.2}");
    let _ = write!(report, ",\"unknownAvailable\":{unknown}");
    let _ = write!(
        report,
        ",\"intrinsic\":{{\"compared\":{intrinsic_compared},\"equal\":{intrinsic_equal},\"diff\":{intrinsic_diff}}}"
    );
    report.push_str(",\"refusals\":{");
    for (index, (_, name)) in REFUSALS.iter().enumerate() {
        if index > 0 {
            report.push(',');
        }
        let _ = write!(report, "\"{name}\":{}", counts[index]);
    }
    report.push_str("},\"differences\":[");
    for (index, line) in differences.iter().enumerate() {
        if index > 0 {
            report.push(',');
        }
        let _ = write!(report, "{line:?}");
    }
    report.push_str("],\"chains\":[");
    for (index, line) in chains.iter().enumerate() {
        if index > 0 {
            report.push(',');
        }
        let _ = write!(report, "{line:?}");
    }
    report.push_str("],\"cases\":{");
    for (index, (name, status)) in cases.iter().enumerate() {
        if index > 0 {
            report.push(',');
        }
        let _ = write!(report, "{name:?}:{status:?}");
    }
    report.push_str("}}");
    report
}

/// Whether every ancestor of the table up to the root is a plain in-flow block with an auto or
/// pixel width. Only then is the finished content width of the parent the available inline size
/// that the old layout gave the table; a float, a positioned box, an inline-block, a flex or grid
/// item, a table cell or a percentage width leaves it a guess.
fn plain_ancestors(boxes: &BoxTree, table: BoxId) -> bool {
    let mut current = boxes.get(table).and_then(|node| node.parent);
    while let Some(id) = current {
        let Some(node) = boxes.get(id) else {
            return true;
        };
        let Some(style) = boxes.style(id) else {
            return true;
        };
        if !matches!(node.kind, BoxKind::Block | BoxKind::AnonymousBlock) {
            return false;
        }
        if !matches!(
            style.display,
            DisplayMode::Block | DisplayMode::FlowRoot | DisplayMode::ListItem
        ) {
            return false;
        }
        if style.float != FloatSide::None {
            return false;
        }
        if !matches!(
            style.position,
            PositionKind::Static | PositionKind::Relative
        ) {
            return false;
        }
        if !matches!(style.width, LengthPctAuto::Auto | LengthPctAuto::Px(_)) {
            return false;
        }
        current = node.parent;
    }
    true
}

/// The ancestors of a table, for the report: kind, display and width.
fn ancestor_chain(boxes: &BoxTree, table: BoxId) -> String {
    let mut parts = Vec::new();
    let mut current = boxes.get(table).and_then(|node| node.parent);
    while let Some(id) = current {
        let Some(node) = boxes.get(id) else { break };
        let style = boxes.style(id);
        let width = style.map_or_else(String::new, |s| format!("{:?}", s.width));
        let display = style.map_or_else(String::new, |s| format!("{:?}", s.display));
        parts.push(format!("{:?}/{display}/{width}", node.kind));
        if parts.len() >= 8 {
            break;
        }
        current = node.parent;
    }
    parts.join(" < ")
}

fn show(rect: PhysicalRect) -> String {
    format!("({} {} {} {})", rect.x, rect.y, rect.width, rect.height)
}
