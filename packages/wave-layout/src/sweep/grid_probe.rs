// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::grid::{Grid, ItemSize, ItemSizes, Refusal};
use super::island::OldLayout;
use crate::box_tree::BoxKind;
use crate::context::{ConstraintSpace, ExclusionSpace};
use crate::fc::LayoutCtx;
use crate::fragment::{FragmentTree, LayoutCache};
use crate::geometry::{LogicalSize, PhysicalRect, WritingMode};
use crate::style_extract::{AlignValue, BoxStyle};
use crate::{BoxId, LayoutEngine};
use wave_dom::Document;
use wave_text::TextContext;

struct Answers<'a, 'b> {
    ctx: &'a mut LayoutCtx<'b>,
    children: Vec<(BoxId, &'a BoxStyle, PhysicalRect)>,
    kinds: Vec<BoxKind>,
    space: ConstraintSpace,
    intrinsic: usize,
    at: usize,
}
impl ItemSizes for Answers<'_, '_> {
    fn style(&self, n: usize) -> &BoxStyle {
        self.children[n].1
    }
    fn is_replaced(&self, n: usize) -> bool {
        self.kinds[n] == BoxKind::Replaced
    }
    fn is_table(&self, n: usize) -> bool {
        matches!(
            self.kinds[n],
            BoxKind::Table | BoxKind::AnonymousTableWrapper
        )
    }
    fn is_grid(&self, n: usize) -> bool {
        self.kinds[n] == BoxKind::Grid
    }
    fn reads_height(&self, n: usize) -> bool {
        self.ctx.reads_own_height(self.children[n].0, &self.space)
    }
    fn intrinsic(&mut self, n: usize, block: Option<f32>) -> (f32, f32) {
        self.intrinsic += 1;
        let mut space = self.space.clone();
        space.pct_inline = None;
        space.pct_block = block;
        space.annotation_space = 0.0;
        space.orthogonal = false;
        space.ignore_preferred_inline = false;
        let m = self.ctx.measure_intrinsic(self.children[n].0, &space);
        (m.min_content, m.max_content)
    }
    fn at(
        &mut self,
        n: usize,
        inline: f32,
        area: (f32, f32),
        block: Option<f32>,
        block_definite: bool,
    ) -> Option<ItemSize> {
        self.at += 1;
        let mut space = self.space.clone();
        space.writing_mode = WritingMode::HorizontalTb;
        space.direction = self.children[n].1.direction;
        space.annotation_space = 0.0;
        space.orthogonal = false;
        space.ignore_preferred_inline = false;
        space.is_new_bfc = true;
        space.fragmentainer_offset = 0.0;
        space.bfc_inline_offset = 0.0;
        space.subgrid_cols = None;
        space.subgrid_rows = None;
        space.subgrid_gaps = None;
        space.available = LogicalSize {
            inline,
            block: block.unwrap_or(0.0),
        };
        space.pct_inline = Some(area.0);
        space.fixed_inline = Some(inline);
        space.used_inline = Some(inline);
        match block {
            Some(h) => {
                space.available.block = h;
                space.fixed_block = Some(h);
                if block_definite {
                    space.pct_block = Some(h);
                    space.used_block = Some(h);
                    space.definite_block = true;
                } else {
                    space.pct_block = Some(area.1);
                    space.used_block = None;
                    space.definite_block = false;
                }
            }
            None => {
                space.available.block = 0.0;
                space.pct_block = None;
                space.fixed_block = None;
                space.used_block = None;
                space.definite_block = false;
            }
        }
        let id = self
            .ctx
            .layout_child(self.children[n].0, &space, &mut ExclusionSpace::new());
        let f = self.ctx.fragments.get(id)?;
        let block = f.border_rect.height;
        Some(ItemSize {
            inline: f.border_rect.width,
            block,
            first: f.first_baseline().or(f.last_baseline()).unwrap_or(block),
            last: f.last_baseline().or(f.first_baseline()).unwrap_or(block),
        })
    }
}

fn stretched_by_parent(old: &OldLayout, id: BoxId, s: &BoxStyle) -> bool {
    if !s.height.is_auto() || s.margin[0].is_auto() || s.margin[2].is_auto() {
        return false;
    }
    let Some(parent_id) = old.boxes.get(id).and_then(|b| b.parent) else {
        return false;
    };
    let Some(parent) = old.boxes.get(parent_id) else {
        return false;
    };
    let Some(ps) = old.boxes.style(parent_id) else {
        return false;
    };
    if !matches!(parent.kind, BoxKind::Grid | BoxKind::Flex) {
        return false;
    }
    let align = match s.align_self {
        AlignValue::Auto => match ps.align_items {
            AlignValue::Auto | AlignValue::Normal => AlignValue::Stretch,
            value => value,
        },
        AlignValue::Normal => AlignValue::Stretch,
        value => value,
    };
    align == AlignValue::Stretch
}

/// Compare grid placements without changing the page's fragments.
pub fn grid_report(engine: &LayoutEngine, doc: &Document, text: &mut TextContext) -> String {
    let old = OldLayout {
        boxes: &engine.boxes,
        fragments: &engine.fragments,
        backup: &engine.round_backup,
    };
    let mut grid = Grid::default();
    let mut refusals = std::collections::BTreeMap::new();
    let mut intrinsic_refusals = std::collections::BTreeMap::new();
    let mut named = std::collections::BTreeMap::new();
    let mut differences = Vec::new();
    let (mut containers, mut handled, mut equal, mut items, mut intrinsic, mut at) =
        (0, 0, 0, 0usize, 0usize, 0usize);
    let (mut intrinsic_compared, mut intrinsic_equal) = (0usize, 0usize);
    let fragment = |id| {
        old.boxes
            .get(id)?
            .node_id
            .and_then(|node| old.fragment_of(node))
    };
    for id in (0..old.boxes.len() as u32).filter_map(BoxId::from_index) {
        if !old.boxes.get(id).is_some_and(|b| b.kind == BoxKind::Grid) {
            continue;
        }
        let Some(fid) = fragment(id) else { continue };
        let Some(f) = old.fragments.get(fid) else {
            continue;
        };
        let Some(rect) = old.exact_rect(fid) else {
            continue;
        };
        let Some(s) = old.boxes.style(id) else {
            continue;
        };
        containers += 1;
        let pad = f.padding(old.fragments);
        let border = f.border(old.fragments);
        let pb_left = pad.left + border.left;
        let pb_right = pad.right + border.right;
        let pb_top = pad.top + border.top;
        let pb_bottom = pad.bottom + border.bottom;
        let (ox, oy) = (pb_left, pb_top);
        let inset_i = pb_left + pb_right;
        let inset_b = pb_top + pb_bottom;
        let content_w = rect.width - inset_i;
        let content_h = rect.height - inset_b;
        // A percentage height used the containing block's height, so the finished content
        // height is the definite one it resolved to.
        let height = if s.height.is_auto() {
            stretched_by_parent(&old, id, s).then_some(content_h)
        } else {
            Some(content_h)
        };
        let mut fragments = FragmentTree::new();
        let mut cache = LayoutCache::new();
        let mut ctx = LayoutCtx::new(Some(doc), old.boxes, text, &mut fragments, &mut cache);
        let mut q = Answers {
            ctx: &mut ctx,
            children: Vec::new(),
            kinds: Vec::new(),
            space: ConstraintSpace::for_viewport(
                content_w,
                content_h.max(0.0),
                WritingMode::HorizontalTb,
                s.direction,
                false,
            ),
            intrinsic: 0,
            at: 0,
        };
        let result = (|| {
            for child in old.boxes.children(id) {
                let style = old.boxes.style(child).ok_or(Refusal::Missing)?;
                let child_id = fragment(child).ok_or(Refusal::Missing)?;
                if old.fragments.get(child_id).and_then(|c| c.parent) != Some(fid) {
                    return Err(Refusal::Missing);
                }
                q.kinds
                    .push(old.boxes.get(child).ok_or(Refusal::Missing)?.kind);
                q.children.push((
                    child,
                    style,
                    old.exact_rect(child_id).ok_or(Refusal::Missing)?,
                ));
            }
            q.children.sort_by_key(|c| c.1.order);
            grid.run(s, content_w, height, q.children.len(), &mut q)
        })();
        let name = old
            .boxes
            .get(id)
            .and_then(|b| b.node_id)
            .and_then(|node| doc.attr(node, &markup5ever::local_name!("id")))
            .map(str::to_string);
        let block = match result {
            Ok(b) => b,
            Err(reason) => {
                *refusals.entry(format!("{reason:?}")).or_insert(0) += 1;
                if let Some(name) = name {
                    named.insert(name, format!("refused:{reason:?}"));
                }
                continue;
            }
        };
        handled += 1;
        items += q.children.len();
        intrinsic += q.intrinsic;
        at += q.at;
        let bits = |r: &PhysicalRect| [r.x, r.y, r.width, r.height].map(f32::to_bits);
        let diff = grid.rects.iter().zip(&q.children).find_map(|(r, c)| {
            let shifted = PhysicalRect {
                x: r.x + ox,
                y: r.y + oy,
                width: r.width,
                height: r.height,
            };
            (bits(&shifted) != bits(&c.2)).then(|| format!("{shifted:?} vs {:?}", c.2))
        });
        let actual = (
            block + inset_b,
            grid.first.map(|v| v + oy),
            grid.last.map(|v| v + oy),
        );
        let expected = (rect.height, f.first_baseline(), f.last_baseline());
        let same = diff.is_none()
            && (block + inset_b).to_bits() == rect.height.to_bits()
            && actual.1.map(f32::to_bits) == expected.1.map(f32::to_bits)
            && actual.2.map(f32::to_bits) == expected.2.map(f32::to_bits);
        let mut ispace = q.space.clone();
        ispace.pct_inline = None;
        ispace.pct_block = None;
        ispace.used_block = None;
        q.space = ispace;
        match grid.intrinsic(s, q.children.len(), &mut q) {
            Ok((min_c, max_c)) => {
                intrinsic_compared += 1;
                let old = q.ctx.measure_intrinsic(id, &q.space);
                if min_c.to_bits() == old.min_content.to_bits()
                    && max_c.to_bits() == old.max_content.to_bits()
                {
                    intrinsic_equal += 1;
                } else if differences.len() < 5 {
                    differences.push(format!(
                        "intrinsic {id:?}: ({min_c}, {max_c}) vs ({}, {})",
                        old.min_content, old.max_content
                    ));
                }
            }
            Err(reason) => {
                *intrinsic_refusals.entry(format!("{reason:?}")).or_insert(0) += 1;
            }
        }
        if let Some(name) = name {
            named.insert(name, if same { "exact" } else { "diff" }.to_string());
        }
        if same {
            equal += 1
        } else if differences.len() < 5 {
            differences.push(format!("{id:?}: {actual:?} vs {expected:?}, item {diff:?}"))
        }
    }
    let divisor = items.max(1) as f64;
    let named_json = if named.is_empty() {
        String::new()
    } else {
        format!(",\"named\":{named:?}")
    };
    format!("{{\"containers\":{containers},\"handled\":{handled},\"equal\":{equal},\"items\":{items},\"intrinsicPerItem\":{},\"atPerItem\":{},\"intrinsic\":{{\"compared\":{intrinsic_compared},\"equal\":{intrinsic_equal},\"diff\":{}}},\"intrinsicRefusals\":{intrinsic_refusals:?},\"refusals\":{refusals:?},\"differences\":{differences:?}{named_json}}}",intrinsic as f64/divisor,at as f64/divisor,intrinsic_compared-intrinsic_equal)
}
