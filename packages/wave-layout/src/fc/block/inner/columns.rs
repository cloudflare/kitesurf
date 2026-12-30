// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Balanced multi-column trials for block layout.

use super::layout::layout_block_inner;
use crate::context::{ConstraintSpace, ExclusionSpace};
use crate::fc::multicol::ColumnTrial;
use crate::fc::LayoutCtx;
use crate::fragment::FragmentPayload;
use crate::{BoxId, FragmentId};

/// How often the content of balanced columns is laid out again for the height they got.
const MAX_COLUMN_TRIALS: usize = 4;

/// Lay out a balanced multi-column box. Columns inside it are as high as its own, which are
/// only known once the content is balanced, so the content is laid out until they agree.
/// The first layout has no limit and balances the columns inside, whatever their fill. When
/// none of them is cut, it is repeated with their own fill.
#[inline(never)]
pub(super) fn layout_balanced_columns(
    ctx: &mut LayoutCtx<'_>,
    box_id: BoxId,
    space: &ConstraintSpace,
    exclusions: &mut ExclusionSpace,
) -> FragmentId {
    let mark = ctx.fragments.mark();
    let oof_mark = ctx.oof_candidates.len();
    ctx.ignored_column_fill = false;
    let mut trial = ColumnTrial {
        box_id,
        height: f32::INFINITY,
        too_low: 0.0,
    };
    ctx.column_trial = Some(trial);
    let mut fragment = layout_block_inner(ctx, box_id, space, exclusions);
    ctx.column_trial = None;
    for _ in 0..MAX_COLUMN_TRIALS {
        let height = match around_columns(ctx, fragment) {
            height if height > 0.0 => height,
            _ if std::mem::take(&mut ctx.ignored_column_fill) => f32::NEG_INFINITY,
            _ => break,
        };
        if (height - trial.height).abs() < 1.0 / 32.0 {
            break;
        }
        if height > trial.height {
            trial.too_low = trial.too_low.max(trial.height);
        }
        trial.height = height;
        ctx.fragments.rollback(mark);
        ctx.oof_candidates.truncate(oof_mark);
        forget_layouts(ctx, box_id);
        ctx.column_trial = Some(trial);
        fragment = layout_block_inner(ctx, box_id, space, exclusions);
        ctx.column_trial = None;
    }
    ctx.fragments.release();
    fragment
}

/// Drop this pass's cached layouts inside a box whose fragments were rolled back. The layouts of
/// the last pass stay, so the next trial can find them.
fn forget_layouts(ctx: &mut LayoutCtx<'_>, box_id: BoxId) {
    let mut stack = vec![box_id];
    while let Some(id) = stack.pop() {
        ctx.cache.forget_current(id);
        stack.extend(ctx.boxes.children(id));
    }
}

fn around_columns(ctx: &LayoutCtx<'_>, fragment: FragmentId) -> f32 {
    match ctx
        .fragments
        .get(fragment)
        .map(|fragment| fragment.payload())
    {
        Some(FragmentPayload::Columns(index)) => ctx
            .fragments
            .column_info(index)
            .map_or(0.0, |info| info.around_columns),
        _ => 0.0,
    }
}
