// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Draw-level capability flags shared by the tile-cache fast paths and the flushes.
#[derive(Clone, Copy, Debug)]
pub(super) struct DrawCaps {
    pub(super) single_color0_target: bool,
    pub(super) full_color_mask: bool,
    pub(super) unshifted_samples: bool,
    pub(super) no_blend: bool,
    pub(super) no_stencil: bool,
    pub(super) no_depth_test: bool,
    pub(super) can_early_z: bool,
    pub(super) uses_discard: bool,
    pub(super) frag_depth: bool,
    pub(super) force_vm: bool,
}

impl DrawCaps {
    pub(super) fn single_color0_draw_buffer(state: &DrawState) -> bool {
        state.draw_buffers[0] == Some(0)
    }

    pub(super) fn full_color_mask(state: &DrawState) -> bool {
        state.color_mask == [true; 4]
    }

    pub(super) fn unshifted_samples(state: &DrawState) -> bool {
        state.sample_offset == [0.0, 0.0]
    }

    pub(super) fn new(
        state: &DrawState,
        writes_color: bool,
        color_outputs: usize,
        uses_discard: bool,
        frag_depth: bool,
        force_vm: bool,
    ) -> Self {
        let single_color0 = Self::single_color0_draw_buffer(state);
        Self {
            single_color0_target: writes_color && color_outputs == 1 && single_color0,
            full_color_mask: Self::full_color_mask(state),
            unshifted_samples: Self::unshifted_samples(state),
            no_blend: !state.blend.enabled,
            no_stencil: !state.stencil.enabled,
            no_depth_test: !state.depth.test_enabled,
            can_early_z: !frag_depth && !uses_discard,
            uses_discard,
            frag_depth,
            force_vm,
        }
    }

    /// Separable blur: opaque single RGBA8 with no depth test, frag depth, or VM.
    pub(super) fn separable_eligible(&self) -> bool {
        self.opaque_single_rgba8() && self.no_depth_test && !self.frag_depth && !self.force_vm
    }

    /// Cached single-output opaque flush: one full-mask RGBA8 target, no blend or discard.
    pub(super) fn opaque_single_rgba8(&self) -> bool {
        self.single_color0_target
            && self.no_stencil
            && self.no_blend
            && self.full_color_mask
            && !self.uses_discard
    }
}

impl DrawCtx<'_> {
    pub(super) fn draw_caps(&self) -> DrawCaps {
        let (writes, outputs) = (self.writes_color, self.color_outputs);
        let (discard, frag_depth) = (self.uses_discard, self.frag_depth);
        DrawCaps::new(self.state, writes, outputs, discard, frag_depth, false)
    }

    pub(super) fn is_flat(&self, slot: usize) -> bool {
        (self.flat_mask >> slot) & 1 != 0
    }

    /// Fast path 1: depth-free solid fill or stencil-only mask with a tile cache.
    pub(super) fn fast_solid_or_stencil(&self) -> bool {
        if self.needs_depth || self.uses_discard {
            return false;
        }
        let solid = matches!(
            self.fast_color,
            Some(TrivialFragment::ConstantColor(_) | TrivialFragment::UniformColor { .. })
        );
        if !solid && self.writes_color {
            return false;
        }
        !self.writes_color || (DrawCaps::full_color_mask(self.state) && !self.state.blend.enabled)
    }

    /// Fast path 2: opaque, depth-tested, single-RGBA8 shader with no stencil or blend.
    pub(super) fn fast_opaque(&self) -> bool {
        opaque_draw(
            self.state,
            self.writes_color,
            self.color_outputs,
            self.uses_discard,
            self.fast_color,
            self.has_depth,
        )
    }

    /// Fast path 2b: `fast_opaque` for an alpha-cutout shader, whose discard defers the
    /// depth write to the flush but never invalidates the early-Z rejection.
    pub(super) fn fast_opaque_discard(&self) -> bool {
        opaque_discard_draw(
            self.state,
            self.writes_color,
            self.color_outputs,
            self.uses_discard,
            self.fast_color,
            self.has_depth,
        )
    }

    /// Fast path 3: the depth-test-free sibling of `fast_opaque`.
    pub(super) fn fast_opaque_untested(&self) -> bool {
        opaque_untested_draw(
            self.state,
            self.writes_color,
            self.color_outputs,
            self.uses_discard,
            self.fast_color,
        )
    }

    /// Fast path 4: the 4-wide alpha-blend formula family, or `None` for the general path.
    pub(super) fn blend_fast_kind(&self) -> BlendFastKind {
        blend_fast_kind(
            self.state,
            self.writes_color,
            self.color_outputs,
            self.color_is_rgba8,
        )
    }
}

/// Opaque, depth-tested, single-RGBA8 draw: the tile cache can early-Z and pack bytes.
/// `LEQUAL` (the Three.js and MapLibre default) shares the path with `LESS`; read-only
/// `EQUAL`/`GREATER`/`GEQUAL` with `depthMask(false)` (the depth-prepass shade pass and
/// deferred lighting volumes) share it too because depth never changes.
pub(super) fn opaque_draw(
    state: &DrawState,
    writes_color: bool,
    color_outputs: usize,
    uses_discard: bool,
    fast_color: Option<TrivialFragment>,
    has_depth: bool,
) -> bool {
    writes_color
        && color_outputs == 1
        && has_depth
        && !uses_discard
        && fast_color.is_none()
        && !state.stencil.enabled
        && state.depth.test_enabled
        && (matches!(state.depth.func, CompareFunc::Less | CompareFunc::Lequal)
            || (!state.depth.write_mask
                && matches!(
                    state.depth.func,
                    CompareFunc::Equal | CompareFunc::Greater | CompareFunc::Gequal
                )))
        && !state.blend.enabled
        && DrawCaps::full_color_mask(state)
}

/// Opaque, depth-tested, single-RGBA8 cutout draw: `fast_opaque` with discard allowed.
pub(super) fn opaque_discard_draw(
    state: &DrawState,
    writes_color: bool,
    color_outputs: usize,
    uses_discard: bool,
    fast_color: Option<TrivialFragment>,
    has_depth: bool,
) -> bool {
    writes_color
        && color_outputs == 1
        && has_depth
        && uses_discard
        && fast_color.is_none()
        && !state.stencil.enabled
        && state.depth.test_enabled
        && matches!(state.depth.func, CompareFunc::Less | CompareFunc::Lequal)
        && !state.blend.enabled
        && DrawCaps::full_color_mask(state)
}

/// Opaque, untested, single-RGBA8 draw with a non-trivial shader: depth is inert.
pub(super) fn opaque_untested_draw(
    state: &DrawState,
    writes_color: bool,
    color_outputs: usize,
    uses_discard: bool,
    fast_color: Option<TrivialFragment>,
) -> bool {
    writes_color
        && color_outputs == 1
        && !uses_discard
        && fast_color.is_none()
        && !state.stencil.enabled
        && !state.depth.test_enabled
        && !state.blend.enabled
        && DrawCaps::full_color_mask(state)
        && state.draw_buffers[0] == Some(0)
}

/// The alpha factor pair of an additive `SRC_ALPHA` / `ONE` RGB blend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SrcAlphaOneAlpha {
    /// `SRC_ALPHA` / `ONE`: `src.a * src.a + dst.a`.
    SrcAlpha,
    /// `ONE` / `ONE`: `src.a + dst.a`.
    One,
    /// `ZERO` / `ONE`: the destination alpha is kept.
    Keep,
}

/// Which 4-wide alpha-blend formula a draw can use in the cached flush.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BlendFastKind {
    /// Not eligible: keep the per-pixel general path.
    None,
    /// `SRC_ALPHA` / `ONE_MINUS_SRC_ALPHA` RGB, with either alpha factor pair.
    SrcAlpha { alpha_one: bool },
    /// `SRC_ALPHA` / `ONE_MINUS_SRC_ALPHA` RGB (`Add`), alpha `ZERO` / `ONE`: alpha is kept.
    SrcAlphaKeepAlpha,
    /// `SRC_ALPHA` / `ONE_MINUS_SRC_ALPHA` RGB (`Add`), alpha `ONE` / `ONE_MINUS_SRC_ALPHA`
    /// with `ReverseSubtract`: `dst.a - src.a * (1 - src.a)`.
    SrcAlphaAlphaReverse,
    /// `ONE` / `ONE_MINUS_SRC_ALPHA` for both RGB and alpha (premultiplied).
    Premult,
    /// `ONE` / `ONE` for both RGB and alpha (additive): `src + dst`, saturated on pack.
    OneOne,
    /// `SRC_ALPHA` / `ONE` RGB (`Add`) with one exact alpha factor pair: `src * src.a + dst`.
    SrcAlphaOne { alpha: SrcAlphaOneAlpha },
    /// `DST_COLOR` / `ZERO` for both RGB and alpha (multiply): `src * dst`.
    Multiply,
    /// `SUBTRACT` RGB with `ONE` / `ONE`, `ADD` alpha with `ONE` / `ONE`: `src - dst`.
    SubtractOneOne,
    /// `REVERSE_SUBTRACT` RGB with `ONE` / `ONE`, `ADD` alpha with `ONE` / `ONE`: `dst - src`.
    ReverseSubtractOneOne,
    /// `ADD` with `CONSTANT_ALPHA` / `ONE_MINUS_CONSTANT_ALPHA` on every channel.
    ConstantAlpha(u32),
    /// `SRC_COLOR` / `ONE_MINUS_SRC_COLOR` RGB, `ONE` / `ONE_MINUS_SRC_ALPHA` alpha, RGB
    /// `ADD` and alpha `SUBTRACT`: `src * src + dst * (1 - src)` and `a - dst.a * (1 - a)`.
    SrcColorSubtractAlpha,
    /// `CONSTANT_COLOR` / `ONE` RGB and `ONE` / `ONE_MINUS_CONSTANT_ALPHA` alpha, RGB `ADD`
    /// and alpha `REVERSE_SUBTRACT`: `src * c + dst` and `dst.a * (1 - c.a) - a`.
    ConstantColorReverseAlpha([u32; 4]),
    /// `ONE` / `ONE_MINUS_SRC_COLOR` RGB and `ONE` / `ONE_MINUS_SRC_COLOR` alpha (screen):
    /// `src + dst * (1 - src)`.
    Screen,
    /// `MIN` for both equations: component-wise `min`, blend factors ignored.
    Min,
    /// `MAX` for both equations: component-wise `max`, blend factors ignored.
    Max,
}

impl BlendFastKind {
    /// True for the additive canvas blend families whose result can leave `0..=1` (subtract
    /// goes negative), so the cached pack clamps to the scalar `pack_u8` range first.
    #[inline(always)]
    pub(super) fn needs_unit_clamp(self) -> bool {
        matches!(
            self,
            BlendFastKind::SubtractOneOne
                | BlendFastKind::ReverseSubtractOneOne
                | BlendFastKind::ConstantAlpha(_)
                | BlendFastKind::SrcColorSubtractAlpha
                | BlendFastKind::ConstantColorReverseAlpha(_)
                | BlendFastKind::Screen
        )
    }
}

/// Single-RGBA8, unstencilled blend draw whose factors collapse to one SIMD formula.
pub(super) fn blend_fast_kind(
    state: &DrawState,
    writes_color: bool,
    color_outputs: usize,
    color_is_rgba8: bool,
) -> BlendFastKind {
    let caps = DrawCaps::new(state, writes_color, color_outputs, false, false, false);
    let blend = &state.blend;
    let depth_ok = !state.depth.test_enabled
        || matches!(
            state.depth.func,
            CompareFunc::Less | CompareFunc::Lequal | CompareFunc::Always
        )
        || (!state.depth.write_mask
            && matches!(
                state.depth.func,
                CompareFunc::Equal | CompareFunc::Greater | CompareFunc::Gequal
            ));
    if !writes_color
        || color_outputs != 1
        || !color_is_rgba8
        || state.draw_buffers[0] != Some(0)
        || !caps.no_stencil
        || !caps.full_color_mask
        || caps.no_blend
        || !depth_ok
    {
        return BlendFastKind::None;
    }
    let one = |f: BlendFactor| f == BlendFactor::One;
    let all_one =
        one(blend.src_rgb) && one(blend.dst_rgb) && one(blend.src_alpha) && one(blend.dst_alpha);
    // MIN/MAX ignore every blend factor, so only the equations matter.
    if blend.eq_rgb == BlendEquation::Min && blend.eq_alpha == BlendEquation::Min {
        return BlendFastKind::Min;
    }
    if blend.eq_rgb == BlendEquation::Max && blend.eq_alpha == BlendEquation::Max {
        return BlendFastKind::Max;
    }
    // The canvas `subtract` / `reverse-subtract` families: RGB subtract with `ONE`/`ONE`
    // factors and additive alpha.
    if blend.eq_alpha == BlendEquation::Add && all_one {
        if blend.eq_rgb == BlendEquation::Subtract {
            return BlendFastKind::SubtractOneOne;
        }
        if blend.eq_rgb == BlendEquation::ReverseSubtract {
            return BlendFastKind::ReverseSubtractOneOne;
        }
    }
    if blend.eq_rgb == BlendEquation::Add && blend.eq_alpha == BlendEquation::ReverseSubtract {
        if blend.src_rgb == BlendFactor::SrcAlpha
            && blend.dst_rgb == BlendFactor::OneMinusSrcAlpha
            && blend.src_alpha == BlendFactor::One
            && blend.dst_alpha == BlendFactor::OneMinusSrcAlpha
        {
            return BlendFastKind::SrcAlphaAlphaReverse;
        }
        // `CONSTANT_COLOR`/`ONE` RGB with `ONE`/`ONE_MINUS_CONSTANT_ALPHA` reverse alpha.
        if blend.src_rgb == BlendFactor::ConstantColor
            && blend.dst_rgb == BlendFactor::One
            && blend.src_alpha == BlendFactor::One
            && blend.dst_alpha == BlendFactor::OneMinusConstantAlpha
        {
            return BlendFastKind::ConstantColorReverseAlpha(
                blend.constant_color.map(f32::to_bits),
            );
        }
        return BlendFastKind::None;
    }
    if blend.eq_rgb == BlendEquation::Add && blend.eq_alpha == BlendEquation::Subtract {
        if blend.src_rgb == BlendFactor::SrcColor
            && blend.dst_rgb == BlendFactor::OneMinusSrcColor
            && blend.src_alpha == BlendFactor::One
            && blend.dst_alpha == BlendFactor::OneMinusSrcAlpha
        {
            return BlendFastKind::SrcColorSubtractAlpha;
        }
        return BlendFastKind::None;
    }
    if blend.eq_rgb != BlendEquation::Add || blend.eq_alpha != BlendEquation::Add {
        return BlendFastKind::None;
    }
    if blend.src_rgb == BlendFactor::SrcAlpha && blend.dst_rgb == BlendFactor::OneMinusSrcAlpha {
        if blend.src_alpha == BlendFactor::SrcAlpha
            && blend.dst_alpha == BlendFactor::OneMinusSrcAlpha
        {
            return BlendFastKind::SrcAlpha { alpha_one: false };
        }
        if blend.src_alpha == BlendFactor::One && blend.dst_alpha == BlendFactor::OneMinusSrcAlpha {
            return BlendFastKind::SrcAlpha { alpha_one: true };
        }
        if blend.src_alpha == BlendFactor::Zero && blend.dst_alpha == BlendFactor::One {
            return BlendFastKind::SrcAlphaKeepAlpha;
        }
        return BlendFastKind::None;
    }
    if blend.src_rgb == BlendFactor::ConstantAlpha
        && blend.dst_rgb == BlendFactor::OneMinusConstantAlpha
        && blend.src_alpha == BlendFactor::ConstantAlpha
        && blend.dst_alpha == BlendFactor::OneMinusConstantAlpha
    {
        return BlendFastKind::ConstantAlpha(blend.constant_color[3].to_bits());
    }
    if blend.src_rgb == BlendFactor::One
        && blend.dst_rgb == BlendFactor::OneMinusSrcColor
        && blend.src_alpha == BlendFactor::One
        && matches!(
            blend.dst_alpha,
            BlendFactor::OneMinusSrcColor | BlendFactor::OneMinusSrcAlpha
        )
    {
        return BlendFastKind::Screen;
    }
    if blend.src_rgb == BlendFactor::One
        && blend.dst_rgb == BlendFactor::OneMinusSrcAlpha
        && blend.src_alpha == BlendFactor::One
        && blend.dst_alpha == BlendFactor::OneMinusSrcAlpha
    {
        return BlendFastKind::Premult;
    }
    if blend.src_rgb == BlendFactor::One
        && blend.dst_rgb == BlendFactor::One
        && blend.src_alpha == BlendFactor::One
        && blend.dst_alpha == BlendFactor::One
    {
        return BlendFastKind::OneOne;
    }
    // Additive alpha blending: `SRC_ALPHA`/`ONE` RGB is what light rays, glowing
    // particles and Three.js `AdditiveBlending` use, and it keeps the 4-wide flush.
    if blend.src_rgb == BlendFactor::SrcAlpha && blend.dst_rgb == BlendFactor::One {
        let alpha = match (blend.src_alpha, blend.dst_alpha) {
            (BlendFactor::SrcAlpha, BlendFactor::One) => SrcAlphaOneAlpha::SrcAlpha,
            (BlendFactor::One, BlendFactor::One) => SrcAlphaOneAlpha::One,
            (BlendFactor::Zero, BlendFactor::One) => SrcAlphaOneAlpha::Keep,
            _ => return BlendFastKind::None,
        };
        return BlendFastKind::SrcAlphaOne { alpha };
    }
    // DstAlpha and DstColor both scale alpha by the destination alpha.
    let alpha_dst = matches!(
        blend.src_alpha,
        BlendFactor::DstColor | BlendFactor::DstAlpha
    );
    if blend.src_rgb == BlendFactor::DstColor
        && blend.dst_rgb == BlendFactor::Zero
        && alpha_dst
        && blend.dst_alpha == BlendFactor::Zero
    {
        return BlendFastKind::Multiply;
    }
    BlendFastKind::None
}

/// One 4-wide `BlendFastKind` expression over source and destination bytes. `dst` holds the
/// destination channels as `0..=1` after `div_255`, matching the scalar `blend_rgba` rounding.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn blend_fast_color(
    kind: BlendFastKind,
    sr: Lane4,
    sg: Lane4,
    sb: Lane4,
    sa: Lane4,
    dr: Lane4,
    dg: Lane4,
    db: Lane4,
    da: Lane4,
) -> (Lane4, Lane4, Lane4, Lane4) {
    let d0 = div_255(dr);
    let d1 = div_255(dg);
    let d2 = div_255(db);
    let d3 = div_255(da);
    let inv = Lane4::splat_f32(1.0).sub(sa);
    // `src * sa + dst * inv` is one fused multiply-add per channel: `src.mul_add`
    // saves the separate multiply the scalar `blend_rgba` keeps.
    let blend = |src: Lane4, d: Lane4| src.mul_add(sa, d.mul(inv));
    match kind {
        BlendFastKind::SrcAlpha { alpha_one } => (
            blend(sr, d0),
            blend(sg, d1),
            blend(sb, d2),
            if alpha_one {
                sa.add(d3.mul(inv))
            } else {
                sa.mul(sa).add(d3.mul(inv))
            },
        ),
        // Alpha `ZERO`/`ONE`: keep the destination alpha, exactly as the scalar
        // `src.a * 0.0 + dst.a * 1.0` does, signed zero included.
        BlendFastKind::SrcAlphaKeepAlpha => (
            blend(sr, d0),
            blend(sg, d1),
            blend(sb, d2),
            sa.mul(Lane4::zero()).add(d3.mul(Lane4::splat_f32(1.0))),
        ),
        // Alpha `ONE`/`ONE_MINUS_SRC_ALPHA` with `ReverseSubtract`: `dst - src`.
        BlendFastKind::SrcAlphaAlphaReverse => (
            blend(sr, d0),
            blend(sg, d1),
            blend(sb, d2),
            d3.mul(inv).sub(sa.mul(Lane4::splat_f32(1.0))),
        ),
        BlendFastKind::Premult => (
            sr.add(d0.mul(inv)),
            sg.add(d1.mul(inv)),
            sb.add(d2.mul(inv)),
            sa.add(d3.mul(inv)),
        ),
        BlendFastKind::OneOne => (sr.add(d0), sg.add(d1), sb.add(d2), sa.add(d3)),
        // `src * src.a + dst`, in the scalar `blend_rgba` order so the bytes match it.
        BlendFastKind::SrcAlphaOne { alpha } => (
            sr.mul(sa).add(d0),
            sg.mul(sa).add(d1),
            sb.mul(sa).add(d2),
            match alpha {
                SrcAlphaOneAlpha::SrcAlpha => sa.mul(sa).add(d3),
                SrcAlphaOneAlpha::One => sa.add(d3),
                SrcAlphaOneAlpha::Keep => sa.mul(Lane4::zero()).add(d3.mul(Lane4::splat_f32(1.0))),
            },
        ),
        // `dst * 0.0` keeps signed zero and NaN bit-identical to `blend_rgba`.
        BlendFastKind::Multiply => (
            sr.mul(d0).add(d0.mul(Lane4::zero())),
            sg.mul(d1).add(d1.mul(Lane4::zero())),
            sb.mul(d2).add(d2.mul(Lane4::zero())),
            sa.mul(d3).add(d3.mul(Lane4::zero())),
        ),
        // The canvas blend families below keep the scalar `blend_rgba` multiply/add order
        // (no fused multiply-add) so every packed byte matches the general path.
        BlendFastKind::SubtractOneOne => (sr.sub(d0), sg.sub(d1), sb.sub(d2), sa.add(d3)),
        BlendFastKind::ReverseSubtractOneOne => (d0.sub(sr), d1.sub(sg), d2.sub(sb), sa.add(d3)),
        BlendFastKind::ConstantAlpha(bits) => {
            let c = f32::from_bits(bits);
            let k = Lane4::splat_f32(c);
            let inv_k = Lane4::splat_f32(1.0 - c);
            (
                sr.mul(k).add(d0.mul(inv_k)),
                sg.mul(k).add(d1.mul(inv_k)),
                sb.mul(k).add(d2.mul(inv_k)),
                sa.mul(k).add(d3.mul(inv_k)),
            )
        }
        BlendFastKind::SrcColorSubtractAlpha => {
            let inv_r = Lane4::splat_f32(1.0).sub(sr);
            let inv_g = Lane4::splat_f32(1.0).sub(sg);
            let inv_b = Lane4::splat_f32(1.0).sub(sb);
            (
                sr.mul(sr).add(d0.mul(inv_r)),
                sg.mul(sg).add(d1.mul(inv_g)),
                sb.mul(sb).add(d2.mul(inv_b)),
                sa.sub(d3.mul(inv)),
            )
        }
        BlendFastKind::ConstantColorReverseAlpha(bits) => {
            let c = bits.map(f32::from_bits);
            let inv_ca = 1.0 - c[3];
            (
                sr.mul(Lane4::splat_f32(c[0])).add(d0),
                sg.mul(Lane4::splat_f32(c[1])).add(d1),
                sb.mul(Lane4::splat_f32(c[2])).add(d2),
                d3.mul(Lane4::splat_f32(inv_ca)).sub(sa),
            )
        }
        BlendFastKind::Screen => {
            let inv_r = Lane4::splat_f32(1.0).sub(sr);
            let inv_g = Lane4::splat_f32(1.0).sub(sg);
            let inv_b = Lane4::splat_f32(1.0).sub(sb);
            (
                sr.add(d0.mul(inv_r)),
                sg.add(d1.mul(inv_g)),
                sb.add(d2.mul(inv_b)),
                sa.add(d3.mul(inv)),
            )
        }
        BlendFastKind::Min => (sr.min(d0), sg.min(d1), sb.min(d2), sa.min(d3)),
        BlendFastKind::Max => (sr.max(d0), sg.max(d1), sb.max(d2), sa.max(d3)),
        BlendFastKind::None => (sr, sg, sb, sa),
    }
}

/// True when a discard draw commits opaque single-output RGBA8 straight into the tile cache.
pub(super) fn discard_cached_commit(ctx: &DrawCtx<'_>) -> bool {
    let caps = ctx.draw_caps();
    let single = ctx.color_outputs == 1 && ctx.state.draw_buffers[0] == Some(0);
    caps.no_stencil && caps.no_blend && caps.full_color_mask && single
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draw_caps_predicates_gate_on_state() {
        let base = DrawState::default();
        let ok = DrawCaps::new(&base, true, 1, false, false, false);
        assert!(ok.separable_eligible() && ok.opaque_single_rgba8());
        let mut states = [base; 3];
        states[0].blend.enabled = true;
        states[1].draw_buffers[0] = Some(1);
        states[2].color_mask = [true, true, true, false];
        for state in states {
            let caps = DrawCaps::new(&state, true, 1, false, false, false);
            assert!(!caps.separable_eligible() && !caps.opaque_single_rgba8());
        }
        assert!(!DrawCaps::new(&base, true, 1, false, true, false).separable_eligible());
    }
}
