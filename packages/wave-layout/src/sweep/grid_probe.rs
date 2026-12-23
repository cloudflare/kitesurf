// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::grid::{Grid, ItemSize, ItemSizes, Refusal};
use super::island::OldLayout;
use crate::box_tree::BoxKind;
use crate::context::{ConstraintSpace, ExclusionSpace};
use crate::fc::LayoutCtx;
use crate::fragment::{FragmentTree, LayoutCache};
use crate::geometry::{Direction, WritingMode, PhysicalRect};
use crate::style_extract::{BoxStyle, LengthPctAuto};
use crate::{BoxId, LayoutEngine};
use wave_dom::Document;
use wave_text::TextContext;

struct Answers<'a, 'b> {
    ctx: &'a mut LayoutCtx<'b>,
    children: Vec<(BoxId, &'a BoxStyle, PhysicalRect)>,
    space: ConstraintSpace,
    intrinsic: usize,
    at: usize,
}
impl ItemSizes for Answers<'_, '_> {
    fn style(&self, n: usize) -> &BoxStyle {
        self.children[n].1
    }
    fn intrinsic(&mut self, n: usize) -> (f32, f32) {
        self.intrinsic += 1;
        let m = self.ctx.measure_intrinsic(self.children[n].0, &self.space);
        (m.min_content, m.max_content)
    }
    fn at(&mut self, n: usize, w: f32, h: Option<f32>) -> Option<ItemSize> {
        self.at += 1;
        let mut space = self.space.clone();
        space.fixed_inline = Some(w);
        space.fixed_block = h;
        space.pct_inline = Some(w);
        space.pct_block = h;
        let id = self
            .ctx
            .layout_child(self.children[n].0, &space, &mut ExclusionSpace::new());
        let f = self.ctx.fragments.get(id)?;
        let block = f.border_rect.height;
        Some(ItemSize {
            block,
            first: f.first_baseline().unwrap_or(block),
            last: f.last_baseline().unwrap_or(block),
        })
    }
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
    let mut differences = Vec::new();
    let (mut containers, mut handled, mut equal, mut items, mut intrinsic, mut at) =
        (0, 0, 0, 0usize, 0usize, 0usize);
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
        let mut fragments = FragmentTree::new();
        let mut cache = LayoutCache::new();
        let mut ctx = LayoutCtx::new(Some(doc), old.boxes, text, &mut fragments, &mut cache);
        let mut q = Answers {
            ctx: &mut ctx,
            children: Vec::new(),
            space: ConstraintSpace::for_viewport(
                rect.width,
                rect.height,
                WritingMode::HorizontalTb,
                Direction::Ltr,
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
                q.children.push((
                    child,
                    style,
                    old.exact_rect(child_id).ok_or(Refusal::Missing)?,
                ));
            }
            q.children.sort_by_key(|c| c.1.order);
            let height = (!matches!(s.height, LengthPctAuto::Auto)).then_some(rect.height);
            grid.run(s, rect.width, height, q.children.len(), &mut q)
        })();
        let block = match result {
            Ok(b) => b,
            Err(reason) => {
                *refusals.entry(format!("{reason:?}")).or_insert(0) += 1;
                continue;
            }
        };
        handled += 1;
        items += q.children.len();
        intrinsic += q.intrinsic;
        at += q.at;
        let bits = |r: &PhysicalRect| [r.x, r.y, r.width, r.height].map(f32::to_bits);
        let diff = grid
            .rects
            .iter()
            .zip(&q.children)
            .find(|(r, c)| bits(r) != bits(&c.2));
        let actual = (block, grid.first, grid.last);
        let expected = (rect.height, f.first_baseline(), f.last_baseline());
        if diff.is_none()
            && block.to_bits() == rect.height.to_bits()
            && grid.first.map(f32::to_bits) == expected.1.map(f32::to_bits)
            && grid.last.map(f32::to_bits) == expected.2.map(f32::to_bits)
        {
            equal += 1
        } else if differences.len() < 5 {
            differences.push(format!(
                "{id:?}: {actual:?} vs {expected:?}, item {:?}",
                diff.map(|(r, c)| (r, c.2))
            ))
        }
    }
    let divisor = items.max(1) as f64;
    format!("{{\"containers\":{containers},\"handled\":{handled},\"equal\":{equal},\"items\":{items},\"intrinsicPerItem\":{},\"atPerItem\":{},\"refusals\":{refusals:?},\"differences\":{differences:?}}}",intrinsic as f64/divisor,at as f64/divisor)
}
