// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Four tap indices in the target's vector form: `v128` on wasm, `[usize; 4]` on host.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(super) type Tap4 = v128;
/// Four tap indices in the target's vector form: `v128` on wasm, `[usize; 4]` on host.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
pub(super) type Tap4 = [usize; 4];

/// Bilinear taps for one axis: the left index, right index, and fraction per lane.
pub(super) type QuadAxis = (Tap4, Tap4, Lane4);

/// The four tap indices as slice indices, for the cold lane-by-lane paths.
#[inline(always)]
pub(super) fn tap_array(taps: Tap4) -> [usize; 4] {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        [
            i32x4_extract_lane::<0>(taps) as usize,
            i32x4_extract_lane::<1>(taps) as usize,
            i32x4_extract_lane::<2>(taps) as usize,
            i32x4_extract_lane::<3>(taps) as usize,
        ]
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        taps
    }
}

/// One lane of a tap vector at a compile-time lane index.
#[inline(always)]
pub(super) fn tap_lane<const L: usize>(taps: Tap4) -> usize {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        i32x4_extract_lane::<L>(taps) as usize
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        taps[L]
    }
}

/// Builds a tap vector from four slice indices, for the exact scalar fallbacks.
#[inline(always)]
pub(super) fn tap4_from_array(taps: [usize; 4]) -> Tap4 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        i32x4(
            taps[0] as i32,
            taps[1] as i32,
            taps[2] as i32,
            taps[3] as i32,
        )
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        taps
    }
}

/// Integer tap rule for the wrap modes the wide kernels cover.
#[derive(Clone, Copy)]
pub(super) enum FastWrap {
    /// Power-of-two repeat, holding `size - 1`: the tap is `i & mask`.
    PotRepeat(i32),
    /// Clamp to edge, holding `size - 1`: the tap is `i.max(0).min(max)`.
    Clamp(i32),
    /// Power-of-two mirrored repeat, holding `size - 1`: the tap mirrors over `2 * size`.
    PotMirroredRepeat(i32),
}

impl FastWrap {
    /// `None` for NPOT repeat and mirror, which keep the exact scalar wrap.
    #[inline(always)]
    pub(super) fn new(wrap: AxisWrap) -> Option<Self> {
        match wrap {
            AxisWrap::PotRepeat(mask) => Some(Self::PotRepeat(mask)),
            AxisWrap::Clamp(max) => Some(Self::Clamp(max)),
            // A POT mirror is an exact texel-space bitmask wrap: no `fmodf`, no divide.
            AxisWrap::Mirror(size) if (size as u32).is_power_of_two() => {
                Some(Self::PotMirroredRepeat(size - 1))
            }
            AxisWrap::NpotRepeat(_) | AxisWrap::Mirror(_) => None,
        }
    }

    /// The `AxisWrap` this rule came from, for the exact fallback.
    #[inline(always)]
    pub(super) fn axis(self) -> AxisWrap {
        match self {
            Self::PotRepeat(mask) => AxisWrap::PotRepeat(mask),
            Self::Clamp(max) => AxisWrap::Clamp(max),
            Self::PotMirroredRepeat(last) => AxisWrap::Mirror(last + 1),
        }
    }

    /// Axis size in texels: the inverse of the `size - 1` the rule holds.
    #[inline(always)]
    pub(super) fn size(self) -> u32 {
        match self {
            Self::PotRepeat(last) | Self::Clamp(last) | Self::PotMirroredRepeat(last) => {
                last as u32 + 1
            }
        }
    }
}

/// Resolves one wrap mode to its integer `FastWrap` rule, matching `axis_wrap` + `FastWrap::new`.
#[inline(always)]
pub(super) fn fast_wrap(size: u32, mode: WrapMode) -> Option<FastWrap> {
    let last = size.saturating_sub(1) as i32;
    let wrapped_size = last as u32 + 1;
    match mode {
        WrapMode::Repeat if size.is_power_of_two() => Some(FastWrap::PotRepeat(last)),
        WrapMode::ClampToEdge => Some(FastWrap::Clamp(last)),
        WrapMode::MirroredRepeat if wrapped_size.is_power_of_two() => {
            Some(FastWrap::PotMirroredRepeat(last))
        }
        _ => None,
    }
}

/// Which integer wrap a [`TapRule`] applies to a floored texel coordinate.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TapKind {
    PotRepeat,
    Clamp,
    PotMirror,
    /// Non-power-of-two repeat: the coordinate wraps into `[0, 1)` and the taps wrap by select.
    NpotRepeat,
    /// Non-power-of-two mirror: the coordinate mirrors into `[0, 1)` and the taps clamp.
    NpotMirror,
}

/// Integer tap rule of one axis, matched once per batch instead of once per quad.
#[derive(Clone, Copy)]
pub(super) struct TapRule {
    pub(super) kind: TapKind,
    /// `size - 1` under the mask, clamp and mirror rules; `size` under the NPOT rules.
    pub(super) bound: i32,
}

impl TapRule {
    /// The rule behind a `FastWrap`, which already excludes NPOT repeat and mirror.
    #[inline(always)]
    pub(super) fn new(wrap: FastWrap) -> Self {
        match wrap {
            FastWrap::PotRepeat(mask) => Self {
                kind: TapKind::PotRepeat,
                bound: mask,
            },
            FastWrap::Clamp(max) => Self {
                kind: TapKind::Clamp,
                bound: max,
            },
            FastWrap::PotMirroredRepeat(last) => Self {
                kind: TapKind::PotMirror,
                bound: last,
            },
        }
    }

    /// The rule behind any `AxisWrap`, including the NPOT repeat and mirror wraps.
    #[inline(always)]
    pub(super) fn from_axis(wrap: AxisWrap) -> Self {
        match wrap {
            AxisWrap::PotRepeat(mask) => Self {
                kind: TapKind::PotRepeat,
                bound: mask,
            },
            AxisWrap::Clamp(max) => Self {
                kind: TapKind::Clamp,
                bound: max,
            },
            AxisWrap::NpotRepeat(size) => Self {
                kind: TapKind::NpotRepeat,
                bound: size,
            },
            AxisWrap::Mirror(size) if (size as u32).is_power_of_two() => Self {
                kind: TapKind::PotMirror,
                bound: size - 1,
            },
            AxisWrap::Mirror(size) => Self {
                kind: TapKind::NpotMirror,
                bound: size,
            },
        }
    }

    /// One tap index for a floored texel coordinate, on the host scalar fallback.
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    #[inline(always)]
    pub(super) fn tap(self, i: i32) -> usize {
        match self.kind {
            TapKind::PotRepeat => (i & self.bound) as usize,
            TapKind::Clamp => i.max(0).min(self.bound) as usize,
            TapKind::PotMirror => mirror_tap(i, self.bound),
            TapKind::NpotRepeat | TapKind::NpotMirror => i.max(0).min(self.bound - 1) as usize,
        }
    }

    /// The two tap vectors of four floored coordinates.
    #[inline(always)]
    pub(super) fn taps(self, fl: Lane4) -> (Tap4, Tap4) {
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            // Every caller proves `|floor| < 1e9`, so the bounded trunc is exact and
            // `i0 + 1` stays inside `i32`; see `trunc_i32_bounded_v128`.
            let i0 = crate::math::trunc_i32_bounded_v128(fl.0);
            let i1 = i32x4_add(i0, i32x4_splat(1));
            let hi = i32x4_splat(self.bound);
            match self.kind {
                TapKind::PotRepeat => (v128_and(i0, hi), v128_and(i1, hi)),
                TapKind::Clamp => {
                    let lo = i32x4_splat(0);
                    (
                        i32x4_min(i32x4_max(i0, lo), hi),
                        i32x4_min(i32x4_max(i1, lo), hi),
                    )
                }
                TapKind::PotMirror => (mirror_taps(i0, self.bound), mirror_taps(i1, self.bound)),
                // `fast_taps_*` taps the NPOT kinds itself; clamping keeps this arm total.
                TapKind::NpotRepeat | TapKind::NpotMirror => npot_clamp_taps(self, fl),
            }
        }
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            let fls = fl.to_f32s();
            let mut lo = [0usize; 4];
            let mut hi = [0usize; 4];
            for l in 0..4 {
                let i = fls[l] as i32;
                lo[l] = self.tap(i);
                hi[l] = self.tap(i + 1);
            }
            (tap4_from_array(lo), tap4_from_array(hi))
        }
    }

    /// The two tap vectors of four NPOT repeat coordinates, all inside `0..size`.
    #[inline(always)]
    pub(super) fn npot_repeat_taps(self, fl: Lane4) -> Option<(Tap4, Tap4)> {
        let n = self.bound;
        // `|fl| < 4n` keeps the wrap to two additions and three subtractions: no divide.
        if !fl.abs().lt(Lane4::splat_f32((4 * n) as f32)).mask_all() {
            return None;
        }
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            let zero = i32x4_splat(0);
            let n4 = i32x4_splat(n);
            let two_n = i32x4_splat(2 * n);
            let mut i = crate::math::trunc_i32_bounded_v128(fl.0);
            i = lane_select_i32(i32x4_add(i, two_n), i, i32x4_lt(i, zero));
            i = lane_select_i32(i32x4_add(i, two_n), i, i32x4_lt(i, zero));
            for _ in 0..3 {
                i = lane_select_i32(i, i32x4_sub(i, n4), i32x4_lt(i, n4));
            }
            let next = i32x4_add(i, i32x4_splat(1));
            Some((i, lane_select_i32(next, zero, i32x4_lt(next, n4))))
        }
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            let fs = fl.to_f32s();
            let mut taps = [0usize; 4];
            let mut next = [0usize; 4];
            for l in 0..4 {
                let mut i = fs[l] as i32;
                if i < 0 {
                    i += 2 * n;
                }
                if i < 0 {
                    i += 2 * n;
                }
                while i >= n {
                    i -= n;
                }
                taps[l] = i as usize;
                next[l] = if i + 1 >= n { 0 } else { (i + 1) as usize };
            }
            Some((tap4_from_array(taps), tap4_from_array(next)))
        }
    }

    /// The two tap vectors and fraction of an NPOT mirrored axis, from its texel-space
    /// coordinate: the fold matches `wrap_floor`, so the fraction is the folded one.
    #[inline(always)]
    pub(super) fn npot_mirror_taps(self, x: Lane4) -> Option<QuadAxis> {
        let n = self.bound;
        let two_n = 2 * n;
        // `|x| <= 2n` makes the fold exact with one fixup per side, as `wrap_floor` does.
        if !x.abs().le(Lane4::splat_f32(two_n as f32)).mask_all() {
            return None;
        }
        let period = Lane4::splat_f32(two_n as f32);
        let zero = Lane4::zero();
        let m = x.add(Lane4::select(x.lt(zero), period, zero));
        let m = m.sub(Lane4::select(m.ge(period), period, zero));
        let xm = Lane4::select(
            m.ge(Lane4::splat_f32(n as f32)),
            period.sub(Lane4::splat_f32(1.0)).sub(m),
            m,
        );
        let fl = xm.floor();
        // `xm` is in `[-1, n - 1]`, so `floor(xm)` is `-1` or in `0..=n - 1`: the first tap
        // only needs a lower clamp and the second only an upper clamp, matching `wrap_index`.
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            let i = crate::math::trunc_i32_bounded_v128(fl.0);
            let zero = i32x4_splat(0);
            let t0 = i32x4_max(i, zero);
            let t1 = i32x4_min(i32x4_add(i, i32x4_splat(1)), i32x4_splat(n - 1));
            Some((t0, t1, xm.sub(fl)))
        }
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            let fls = fl.to_f32s();
            let mut t0 = [0usize; 4];
            let mut t1 = [0usize; 4];
            for l in 0..4 {
                let i = fls[l] as i32;
                t0[l] = i.max(0).min(n - 1) as usize;
                t1[l] = (i + 1).max(0).min(n - 1) as usize;
            }
            Some((tap4_from_array(t0), tap4_from_array(t1), xm.sub(fl)))
        }
    }

    /// The single tap vector of an NPOT mirrored axis from the floored texel coordinate.
    #[inline(always)]
    pub(super) fn npot_mirror_index(self, fl: Lane4) -> Option<Tap4> {
        let n = self.bound;
        let two_n = 2 * n;
        // `|fl| <= 2n` makes the integer fold exact, matching `wrap_index`'s mirror.
        if !fl.abs().le(Lane4::splat_f32(two_n as f32)).mask_all() {
            return None;
        }
        let period = Lane4::splat_f32(two_n as f32);
        let zero = Lane4::zero();
        let m = fl.add(Lane4::select(fl.lt(zero), period, zero));
        let m = m.sub(Lane4::select(m.ge(period), period, zero));
        let mirrored = m.ge(Lane4::splat_f32(n as f32));
        let idx = Lane4::select(mirrored, period.sub(Lane4::splat_f32(1.0)).sub(m), m);
        let fs = idx.to_f32s();
        Some(tap4_from_array([
            fs[0] as usize,
            fs[1] as usize,
            fs[2] as usize,
            fs[3] as usize,
        ]))
    }

    /// The single tap vector of four floored coordinates.
    #[inline(always)]
    pub(super) fn tap4(self, fl: Lane4) -> Tap4 {
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            // Every caller proves `|floor| < 1e9`; see `trunc_i32_bounded_v128`.
            let i = crate::math::trunc_i32_bounded_v128(fl.0);
            match self.kind {
                TapKind::PotRepeat => v128_and(i, i32x4_splat(self.bound)),
                TapKind::Clamp => i32x4_min(i32x4_max(i, i32x4_splat(0)), i32x4_splat(self.bound)),
                TapKind::PotMirror => mirror_taps(i, self.bound),
                TapKind::NpotRepeat | TapKind::NpotMirror => {
                    i32x4_min(i32x4_max(i, i32x4_splat(0)), i32x4_splat(self.bound - 1))
                }
            }
        }
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            let fls = fl.to_f32s();
            tap4_from_array([
                self.tap(fls[0] as i32),
                self.tap(fls[1] as i32),
                self.tap(fls[2] as i32),
                self.tap(fls[3] as i32),
            ])
        }
    }

    /// Axis size in texels: the inverse of the `size - 1` (or `size`) the rule holds.
    #[inline(always)]
    pub(super) fn size(self) -> u32 {
        match self.kind {
            TapKind::PotRepeat | TapKind::Clamp | TapKind::PotMirror => self.bound as u32 + 1,
            TapKind::NpotRepeat | TapKind::NpotMirror => self.bound as u32,
        }
    }

    /// Mirrors a continuous coordinate into `[0, 1)`: `odd(floor(c)) ? 1 - f : f`.
    #[inline(always)]
    pub(super) fn mirror_coord(self, c: Lane4) -> Lane4 {
        if !matches!(self.kind, TapKind::PotMirror | TapKind::NpotMirror) {
            return c;
        }
        let p = c.floor();
        let f = c.sub(p);
        let one = Lane4::splat_f32(1.0);
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            // Only the POT-mirror arms reach this, and both guard `|c| < 1e9` first.
            let bit = v128_and(crate::math::trunc_i32_bounded_v128(p.0), i32x4_splat(1));
            let odd = Lane4(i32x4_ne(bit, i32x4_splat(0)));
            Lane4::select(odd, one.sub(f), f)
        }
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            let ps = p.to_f32s();
            let odd = Lane4::mask_from_bools([
                (ps[0] as i32) & 1 != 0,
                (ps[1] as i32) & 1 != 0,
                (ps[2] as i32) & 1 != 0,
                (ps[3] as i32) & 1 != 0,
            ]);
            Lane4::select(odd, one.sub(f), f)
        }
    }
}

/// Lane-wise `mask ? a : b` for canonical all-0/all-1 32-bit masks: one `vblendvps` on
/// x86-64 under `+relaxed-simd`, the 3-op `vpand`/`vpandn`/`vpor` bitselect otherwise.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn lane_select_i32(a: v128, b: v128, mask: v128) -> v128 {
    #[cfg(target_feature = "relaxed-simd")]
    {
        i32x4_relaxed_laneselect(a, b, mask)
    }
    #[cfg(not(target_feature = "relaxed-simd"))]
    {
        v128_bitselect(a, b, mask)
    }
}

/// The clamped tap pair for the NPOT arms of `taps`, which no hot path reaches.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
pub(super) fn npot_clamp_taps(rule: TapRule, fl: Lane4) -> (Tap4, Tap4) {
    TapRule {
        kind: TapKind::Clamp,
        bound: rule.bound - 1,
    }
    .taps(fl)
}

/// Mirrors four floored texel coordinates over `2n` with a bitmask, no `fmodf`, no divide.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn mirror_taps(i: v128, bound: i32) -> v128 {
    let mask = i32x4_splat(2 * bound + 1);
    let p = v128_and(i, mask);
    // `p < n ? p : 2n - 1 - p`, with `n = bound + 1`; both halves are exact integers.
    lane_select_i32(p, i32x4_sub(mask, p), i32x4_lt(p, i32x4_splat(bound + 1)))
}

/// Mirrors one floored texel coordinate over `2n` with a bitmask, no `fmodf`, no divide.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
pub(super) fn mirror_tap(i: i32, bound: i32) -> usize {
    let mask = 2 * bound + 1;
    let p = i & mask;
    if p <= bound {
        p as usize
    } else {
        (mask - p) as usize
    }
}

/// Bilinear taps for one axis from a lane vector, with no wrap-mode dispatch.
#[inline(always)]
pub(super) fn fast_taps_rule(rule: TapRule, c: Lane4) -> Option<QuadAxis> {
    // A POT mirrored axis flips the coordinate first; its `i32` parity needs `|c| < 1e9`.
    let mirrored = rule.kind == TapKind::PotMirror;
    if mirrored && !c.abs().lt(Lane4::splat_f32(1e9)).mask_all() {
        return None;
    }
    let c = if mirrored { rule.mirror_coord(c) } else { c };
    let size = Lane4::splat_f32(rule.size() as f32);
    let half = Lane4::splat_f32(0.5);
    let x = c.mul(size).sub(half);
    let fl = x.floor();
    // `|floor| < 1e9` implies `|x| < 1e9`, so it admits the same `i32` fast path.
    if !fl.abs().lt(Lane4::splat_f32(1e9)).mask_all() {
        return None;
    }
    let fr = x.sub(fl);
    match rule.kind {
        // The NPOT repeat keeps the raw fraction and wraps only the taps, which is exactly
        // `axis_taps`; the NPOT mirror folds the coordinate, so its fraction moves with it.
        TapKind::NpotRepeat => {
            let (t0, t1) = rule.npot_repeat_taps(fl)?;
            Some((t0, t1, fr))
        }
        TapKind::NpotMirror => rule.npot_mirror_taps(x),
        _ => {
            let (t0, t1) = rule.taps(fl);
            Some((t0, t1, fr))
        }
    }
}

/// Bilinear taps for the mask, clamp and POT-mirror axes, which are all `i32`-exact.
#[inline(always)]
pub(super) fn fast_taps_pot(rule: TapRule, c: Lane4) -> Option<QuadAxis> {
    // A mirrored axis flips the coordinate first; its `i32` parity needs `|c| < 1e9`.
    let c = match rule.kind {
        TapKind::PotMirror if !c.abs().lt(Lane4::splat_f32(1e9)).mask_all() => return None,
        TapKind::PotMirror => rule.mirror_coord(c),
        _ => c,
    };
    let x = c.mul_sub(Lane4::splat_f32(rule.size() as f32), Lane4::splat_f32(0.5));
    let fl = x.floor();
    // `|floor| < 1e9` implies `|x| < 1e9`, so it admits the same `i32` fast path.
    if !fl.abs().lt(Lane4::splat_f32(1e9)).mask_all() {
        return None;
    }
    let fr = x.sub(fl);
    let (t0, t1) = rule.taps(fl);
    Some((t0, t1, fr))
}

/// Bilinear taps for one `FastWrap` axis from a lane vector.
#[inline(always)]
pub(super) fn fast_taps_lane(wrap: FastWrap, c: Lane4) -> Option<QuadAxis> {
    fast_taps_pot(TapRule::new(wrap), c)
}

/// `(repeat, bound)` of a plain POT repeat or clamp rule; `None` for mirror and NPOT kinds.
#[inline(always)]
pub(super) fn plain_tap_rule(rule: TapRule) -> Option<(bool, i32)> {
    match rule.kind {
        TapKind::PotRepeat => Some((true, rule.bound)),
        TapKind::Clamp => Some((false, rule.bound)),
        _ => None,
    }
}

/// Bilinear taps for one plain POT repeat or clamp axis from its bound.
#[inline(always)]
pub(super) fn fast_taps_plain_bound(c: Lane4, bound: i32, repeat: bool) -> Option<QuadAxis> {
    let x = c.mul_sub(Lane4::splat_f32((bound + 1) as f32), Lane4::splat_f32(0.5));
    let fl = x.floor();
    if !fl.abs().lt(Lane4::splat_f32(1e9)).mask_all() {
        return None;
    }
    let (t0, t1) = pot_axis_plain_bound(fl, bound, repeat);
    Some((t0, t1, x.sub(fl)))
}

/// Both axes' bilinear taps for one plain POT quad with a single range guard.
#[inline(always)]
pub(super) fn fast_taps_pot_pair_dyn(
    x_bound: i32,
    y_bound: i32,
    x_repeat: bool,
    y_repeat: bool,
    u: Lane4,
    v: Lane4,
) -> Option<(QuadAxis, QuadAxis)> {
    let half = Lane4::splat_f32(0.5);
    let x = u.mul_sub(Lane4::splat_f32((x_bound + 1) as f32), half);
    let y = v.mul_sub(Lane4::splat_f32((y_bound + 1) as f32), half);
    let (flx, fly) = (x.floor(), y.floor());
    let limit = Lane4::splat_f32(1e9);
    if !flx.abs().lt(limit).and(fly.abs().lt(limit)).mask_all() {
        return None;
    }
    let (x0, x1) = pot_axis_plain_bound(flx, x_bound, x_repeat);
    let (y0, y1) = pot_axis_plain_bound(fly, y_bound, y_repeat);
    Some(((x0, x1, x.sub(flx)), (y0, y1, y.sub(fly))))
}

/// Bilinear taps for one `AxisWrap` axis from a lane vector, NPOT wraps included.
#[inline(always)]
pub(super) fn fast_taps_axis(wrap: AxisWrap, c: Lane4) -> Option<QuadAxis> {
    fast_taps_rule(TapRule::from_axis(wrap), c)
}

/// Nearest taps for one axis from a lane vector, with no wrap-mode dispatch.
#[inline(always)]
pub(super) fn nearest_rule_4(rule: TapRule, c: Lane4) -> Option<Tap4> {
    if rule.kind == TapKind::Clamp {
        return Some(clamp_nearest_taps(c, rule.bound));
    }
    let fl = c.mul(Lane4::splat_f32(rule.size() as f32)).floor();
    // The same `i32` guard `nearest_tap_4` uses, so the results stay bit-identical.
    if !fl.abs().lt(Lane4::splat_f32(1e9)).mask_all() {
        return None;
    }
    match rule.kind {
        TapKind::NpotRepeat => rule.npot_repeat_taps(fl).map(|taps| taps.0),
        TapKind::NpotMirror => rule.npot_mirror_index(fl),
        _ => Some(rule.tap4(fl)),
    }
}

/// Nearest taps for the mask, clamp and POT-mirror axes, which are all `i32`-exact.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
pub(super) fn nearest_tap4_pot(rule: TapRule, c: Lane4) -> Option<Tap4> {
    if rule.kind == TapKind::Clamp {
        return Some(clamp_nearest_taps(c, rule.bound));
    }
    let fl = c.mul(Lane4::splat_f32(rule.size() as f32)).floor();
    // The same `i32` guard `nearest_tap_4` uses, so the results stay bit-identical.
    if !fl.abs().lt(Lane4::splat_f32(1e9)).mask_all() {
        return None;
    }
    Some(rule.tap4(fl))
}

/// Nearest taps for one fast wrap axis from its floored coordinate.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn nearest_axis_fast(wrap: FastWrap, fl: Lane4) -> Tap4 {
    let i = crate::math::trunc_i32_bounded_v128(fl.0);
    match wrap {
        FastWrap::PotRepeat(mask) => v128_and(i, i32x4_splat(mask)),
        FastWrap::Clamp(max) => i32x4_min(i32x4_max(i, i32x4_splat(0)), i32x4_splat(max)),
        FastWrap::PotMirroredRepeat(last) => mirror_taps(i, last),
    }
}

/// Bilinear taps for one `FastWrap` axis, or `None` past the exact `i32` tap range.
#[inline(always)]
pub(super) fn fast_taps_4(wrap: FastWrap, coords: [f32; 4]) -> Option<QuadAxis> {
    fast_taps_lane(
        wrap,
        Lane4::from_f32s(coords[0], coords[1], coords[2], coords[3]),
    )
}

/// Bilinear tap pairs and fractions for four lanes, dispatching on `wrap` once per quad.
#[inline(always)]
pub(super) fn axis_taps_4(wrap: AxisWrap, coords: [f32; 4], size: u32) -> QuadAxis {
    match FastWrap::new(wrap).and_then(|fast| fast_taps_4(fast, coords)) {
        Some(taps) => taps,
        None => axis_taps_4_exact(wrap, coords, size),
    }
}

/// Cold lane-by-lane taps for coordinates past the `i32` path and short buffers.
#[inline(never)]
pub(super) fn axis_taps_4_exact(wrap: AxisWrap, coords: [f32; 4], size: u32) -> QuadAxis {
    let taps: [(usize, usize, f32); 4] = core::array::from_fn(|l| axis_taps(wrap, coords[l], size));
    (
        tap4_from_array(core::array::from_fn(|l| taps[l].0)),
        tap4_from_array(core::array::from_fn(|l| taps[l].1)),
        Lane4::from_f32s(taps[0].2, taps[1].2, taps[2].2, taps[3].2),
    )
}

/// Nearest tap indices for four lanes, dispatching on `wrap` once per quad.
#[inline(always)]
pub(super) fn nearest_tap_4(wrap: AxisWrap, coords: [f32; 4], size: u32) -> [usize; 4] {
    nearest_tap_4_lane(
        wrap,
        Lane4::from_f32s(coords[0], coords[1], coords[2], coords[3]),
        size,
    )
}

/// Nearest tap indices from a lane vector, vectorizing the bounded wraps on wasm.
#[inline(always)]
pub(super) fn nearest_tap_4_lane(wrap: AxisWrap, c: Lane4, size: u32) -> [usize; 4] {
    match nearest_rule_4(TapRule::from_axis(wrap), c) {
        Some(taps) => tap_array(taps),
        None => nearest_tap_4_exact(wrap, c.to_f32s(), size),
    }
}

/// Cold lane-by-lane nearest taps for NPOT repeat, mirror, and out-of-range coords.
#[cold]
#[inline(never)]
pub(super) fn nearest_tap_4_exact(wrap: AxisWrap, coords: [f32; 4], size: u32) -> [usize; 4] {
    core::array::from_fn(|l| nearest_tap(wrap, coords[l], size))
}

pub(super) fn fetch_texel(level: &MipLevel, x: usize, y: usize) -> [f32; 4] {
    let w = level.width as usize;
    let h = level.height as usize;
    if w == 0 || h == 0 {
        return [0.0; 4];
    }
    let index = y.min(h - 1) * w + x.min(w - 1);
    if level.is_srgb() {
        if let TexelData::U8(bytes) = &level.data {
            if let Some(px) = bytes.as_chunks::<4>().0.get(index) {
                return [
                    SRGB_TO_LINEAR[px[0] as usize],
                    SRGB_TO_LINEAR[px[1] as usize],
                    SRGB_TO_LINEAR[px[2] as usize],
                    from_u8(px[3]),
                ];
            }
            return [0.0; 4];
        }
        return srgb_rgba(read_level_texel(level, index));
    }
    read_level_texel(level, index)
}

pub(super) fn lerp4(a: [f32; 4], b: [f32; 4], f: f32) -> [f32; 4] {
    let mut out = [0.0f32; 4];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = a[i] + (b[i] - a[i]) * f;
    }
    out
}

pub(super) fn sample_level(
    level: &MipLevel,
    s: f32,
    t: f32,
    filter: FilterMode,
    wrap_s: WrapMode,
    wrap_t: WrapMode,
) -> [f32; 4] {
    if level.width == 0 || level.height == 0 {
        return [0.0; 4];
    }
    match filter {
        FilterMode::Nearest => {
            let xi = wrap_index((s * level.width as f32).floor() as i64, level.width, wrap_s);
            let yi = wrap_index(
                (t * level.height as f32).floor() as i64,
                level.height,
                wrap_t,
            );
            fetch_texel(level, xi, yi)
        }
        FilterMode::Linear => {
            let (x0, x1, fx) = wrap_coord(s, level.width, wrap_s);
            let (y0, y1, fy) = wrap_coord(t, level.height, wrap_t);
            let top = lerp4(fetch_texel(level, x0, y0), fetch_texel(level, x1, y0), fx);
            let bot = lerp4(fetch_texel(level, x0, y1), fetch_texel(level, x1, y1), fx);
            lerp4(top, bot, fy)
        }
    }
}
