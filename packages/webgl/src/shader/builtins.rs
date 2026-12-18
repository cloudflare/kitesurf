// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! GLSL ES 1.00 / 3.00 built-in functions.
//! Every numeric, geometric, matrix, relational and derivative builtin lowers to VM ops through
//! the shared `Builder`. Texture sampling is split out (`call_texture`) because the sampler
//! binding is a compile-time constant the frontend resolves before calling.

use super::codegen::{Arith, Builder, Cmp, Kind, Origin, Ty, Val};
use super::ir::{BitCast, BitUnOp, Op};

/// The sampler kind a texture builtin was called with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SamplerKind {
    Tex2D,
    Cube,
    Tex3D,
    Tex2DArray,
    /// Depth-comparison 2D shadow map, sampled with `(u, v, ref_z)`.
    Shadow2D,
    ShadowCube,
    Shadow2DArray,
    ITex2D,
    UTex2D,
    ITex3D,
    UTex3D,
    ITex2DArray,
    UTex2DArray,
    ICube,
    UCube,
}

/// Coordinate shape a sampler indexes, which selects the lowering of every lookup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SamplerShape {
    /// `vec2` texel coordinates over one 2D image.
    Tex2D,
    /// `vec3` direction over a cube map.
    Cube,
    /// `vec2` coordinates plus a layer index.
    Tex2DArray,
    /// `vec3` coordinates over a volume.
    Tex3D,
}

impl SamplerKind {
    pub fn shape(self) -> SamplerShape {
        match self {
            Self::Tex2D | Self::ITex2D | Self::UTex2D | Self::Shadow2D => SamplerShape::Tex2D,
            Self::Cube | Self::ICube | Self::UCube | Self::ShadowCube => SamplerShape::Cube,
            Self::Tex2DArray | Self::ITex2DArray | Self::UTex2DArray | Self::Shadow2DArray => {
                SamplerShape::Tex2DArray
            }
            Self::Tex3D | Self::ITex3D | Self::UTex3D => SamplerShape::Tex3D,
        }
    }

    /// True for the depth-comparison samplers, whose lookups return one `float`.
    pub fn is_shadow(self) -> bool {
        matches!(
            self,
            Self::Shadow2D | Self::ShadowCube | Self::Shadow2DArray
        )
    }

    /// True for the `isampler*` / `usampler*` kinds, whose lookups return `ivec4` / `uvec4`.
    pub fn is_integer(self) -> bool {
        matches!(
            self,
            Self::ITex2D
                | Self::UTex2D
                | Self::ITex3D
                | Self::UTex3D
                | Self::ITex2DArray
                | Self::UTex2DArray
                | Self::ICube
                | Self::UCube
        )
    }

    /// True for the `usampler*` kinds, whose results are `uint` and shift logically.
    pub fn is_unsigned_int(self) -> bool {
        matches!(
            self,
            Self::UTex2D | Self::UTex3D | Self::UTex2DArray | Self::UCube
        )
    }

    /// The GLSL type a `texture` / `texelFetch` lookup returns.
    pub fn sampled_ty(self) -> Ty {
        if self.is_shadow() {
            return Ty::FLOAT;
        }
        if self.is_integer() {
            return Ty::Vec(Kind::Int, 4);
        }
        Ty::vec(4)
    }

    /// Components of the size vector `textureSize` returns: 3 for array and 3D kinds.
    pub fn size_dims(self) -> u8 {
        match self.shape() {
            SamplerShape::Tex2DArray | SamplerShape::Tex3D => 3,
            SamplerShape::Tex2D | SamplerShape::Cube => 2,
        }
    }
}

/// Allocates `n` consecutive fresh float registers and returns the first.
#[inline(never)]
fn alloc_lanes(b: &mut Builder, n: u8) -> u16 {
    b.alloc(&Ty::Vec(Kind::Float, n)).lane(0)
}

/// Returns the register holding the constant `v`, allocating it on first use.
#[inline(never)]
fn const_lane(b: &mut Builder, v: f32) -> u16 {
    b.const_f32(v).lane(0)
}

/// Returns the register holding the constant with bit pattern `bits`.
#[inline(never)]
fn const_lane_bits(b: &mut Builder, bits: u32) -> u16 {
    b.const_f32(f32::from_bits(bits)).lane(0)
}

#[derive(Clone, Copy)]
enum LowBin {
    Add,
    Sub,
    Mul,
    Div,
    FloorMod,
    Max,
    Min,
    Lt,
    Ge,
    And,
    Dot3,
    Cross3,
}

#[inline(never)]
fn emit_bin(b: &mut Builder, op: LowBin, dst: u16, a: u16, c: u16) {
    let op = match op {
        LowBin::Add => Op::Add { dst, a, b: c },
        LowBin::Sub => Op::Sub { dst, a, b: c },
        LowBin::Mul => Op::Mul { dst, a, b: c },
        LowBin::Div => Op::Div { dst, a, b: c },
        LowBin::FloorMod => Op::FloorMod { dst, a, b: c },
        LowBin::Max => Op::Max { dst, a, b: c },
        LowBin::Min => Op::Min { dst, a, b: c },
        LowBin::Lt => Op::Lt { dst, a, b: c },
        LowBin::Ge => Op::Ge { dst, a, b: c },
        LowBin::And => Op::And { dst, a, b: c },
        LowBin::Dot3 => Op::Dot3 { dst, a, b: c },
        LowBin::Cross3 => Op::Cross3 { dst, a, b: c },
    };
    b.emit(op);
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn emit_bin_src(
    b: &mut Builder,
    op: LowBin,
    dst: u16,
    a_val: Option<&Val>,
    a_base: u16,
    a_n: u8,
    b_val: Option<&Val>,
    b_base: u16,
    b_n: u8,
    n: u8,
) {
    for l in 0..n as usize {
        let a = match a_val {
            Some(v) if a_n == n => v.lane(l),
            Some(v) => v.lane(0),
            None if a_n == 1 => a_base,
            None => a_base + l as u16,
        };
        let c = match b_val {
            Some(v) if b_n == n => v.lane(l),
            Some(v) => v.lane(0),
            None if b_n == 1 => b_base,
            None => b_base + l as u16,
        };
        emit_bin(b, op, dst + l as u16, a, c);
    }
}

#[inline(never)]
fn emit_un_lanes(b: &mut Builder, op: LowUn, dst: u16, src: u16, n: u8) {
    for l in 0..n as usize {
        emit_un(b, op, dst + l as u16, src + l as u16);
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn emit_select_lanes(
    b: &mut Builder,
    dst: u16,
    cond_base: u16,
    cond_n: u8,
    t_base: u16,
    t_n: u8,
    f_base: u16,
    f_n: u8,
    n: u8,
) {
    for l in 0..n as usize {
        let l16 = l as u16;
        let cond = if cond_n == 1 {
            cond_base
        } else {
            cond_base + l16
        };
        let t = if t_n == 1 { t_base } else { t_base + l16 };
        let f = if f_n == 1 { f_base } else { f_base + l16 };
        emit_select(b, dst + l16, cond, t, f);
    }
}

/// Lane count for `coerce(v, vec(n))`, or 0 when the conversion fails.
#[inline(always)]
fn coerce_vec_n(v: &Val, n: u8) -> u8 {
    match &v.ty {
        Ty::Vec(kind, lanes) if *kind != Kind::Bool && (*lanes == n || *lanes == 1) => *lanes,
        _ => 0,
    }
}

#[inline(always)]
fn vec_lane(v: &Val, lanes: u8, i: usize) -> u16 {
    if lanes == 1 {
        v.lane(0)
    } else {
        v.lane(i)
    }
}

#[cold]
#[inline(never)]
fn err_exact_arg_result(name: &str, count: usize, found: usize) -> Result<Val, String> {
    Err(err_exact_arg_count(name, count, found))
}

macro_rules! expect_args {
    ($name:expr, $args:expr, $n:expr) => {
        if $args.len() != $n {
            return err_exact_arg_result($name, $n, $args.len());
        }
    };
}

#[cold]
#[inline(never)]
fn err_convert_vec2(from: &Ty) -> Result<Val, String> {
    Err(format!("cannot convert {from} to vec2"))
}

#[cold]
#[inline(never)]
fn err_convert_vec4(from: &Ty) -> Result<Val, String> {
    Err(format!("cannot convert {from} to vec4"))
}

#[derive(Clone, Copy)]
enum LowUn {
    Mov,
    Round,
    Sqrt,
    Floor,
    Neg,
}

#[inline(never)]
fn emit_un(b: &mut Builder, op: LowUn, dst: u16, src: u16) {
    let op = match op {
        LowUn::Mov => Op::Mov { dst, src },
        LowUn::Round => Op::Round { dst, src },
        LowUn::Sqrt => Op::Sqrt { dst, src },
        LowUn::Floor => Op::Floor { dst, src },
        LowUn::Neg => Op::Neg { dst, src },
    };
    b.emit(op);
}

#[inline(never)]
fn emit_muladd(b: &mut Builder, dst: u16, a: u16, c: u16, acc: u16) {
    b.emit(Op::MulAdd {
        dst,
        a,
        b: c,
        c: acc,
    });
}

#[inline(never)]
fn emit_select(b: &mut Builder, dst: u16, cond: u16, t: u16, f: u16) {
    b.emit(Op::Select { dst, cond, t, f });
}

#[inline(never)]
fn scaled_int_lane(b: &mut Builder, reg: u16, scale: u32, lo: u32, hi: u32) -> u16 {
    let lo_r = const_lane_bits(b, lo);
    let hi_r = const_lane_bits(b, hi);
    let r0 = alloc_lanes(b, 1);
    emit_bin(b, LowBin::Max, r0, reg, lo_r);
    let r1 = alloc_lanes(b, 1);
    emit_bin(b, LowBin::Min, r1, r0, hi_r);
    let scale_r = const_lane_bits(b, scale);
    let r2 = alloc_lanes(b, 1);
    emit_bin(b, LowBin::Mul, r2, r1, scale_r);
    let r3 = alloc_lanes(b, 1);
    emit_un(b, LowUn::Round, r3, r2);
    r3
}

#[inline(never)]
fn int_result(b: &mut Builder, reg: u16) -> Result<Val, String> {
    Ok(fresh_scalar(b, reg).retyped(Ty::INT))
}

#[inline(never)]
fn join2_result(b: &mut Builder, r0: u16, r1: u16) -> Result<Val, String> {
    let parts = [fresh_scalar(b, r0), fresh_scalar(b, r1)];
    b.join(&Ty::vec(2), &parts)
}

#[inline(never)]
fn join4_result(b: &mut Builder, r0: u16, r1: u16, r2: u16, r3: u16) -> Result<Val, String> {
    let parts = [
        fresh_scalar(b, r0),
        fresh_scalar(b, r1),
        fresh_scalar(b, r2),
        fresh_scalar(b, r3),
    ];
    b.join(&Ty::vec(4), &parts)
}

#[inline(always)]
fn src_lane(v: Option<&Val>, base: u16, lanes: u8, l: usize, n: u8) -> u16 {
    match v {
        Some(v) if lanes == n => v.lane(l),
        Some(v) => v.lane(0),
        None if lanes == 1 => base,
        None => base + l as u16,
    }
}

#[inline(always)]
fn unified_lanes(a: u8, b: u8) -> u8 {
    if a == b || b == 1 {
        a
    } else if a == 1 {
        b
    } else {
        0
    }
}

#[cold]
#[inline(never)]
fn err_mismatch_float_lanes(a: u8, b: u8) -> Result<Val, String> {
    let a = Ty::Vec(Kind::Float, a);
    let b = Ty::Vec(Kind::Float, b);
    Err(format!("mismatched operand types {a} and {b}"))
}

#[inline(never)]
fn join_float_result(b: &mut Builder, base: u16, n: u8) -> Result<Val, String> {
    let parts = [
        fresh_scalar(b, base),
        fresh_scalar(b, base.saturating_add(1)),
        fresh_scalar(b, base.saturating_add(2)),
        fresh_scalar(b, base.saturating_add(3)),
    ];
    let mut out = b.join(&Ty::vec(n), &parts)?;
    out.origin = Origin::Fresh;
    Ok(out)
}

#[inline(never)]
fn mat2_result(b: &mut Builder, base: u16) -> Result<Val, String> {
    let parts = [
        fresh_scalar(b, base),
        fresh_scalar(b, base + 1),
        fresh_scalar(b, base + 2),
        fresh_scalar(b, base + 3),
    ];
    let mut out = b.join(&Ty::mat(2, 2), &parts)?;
    out.origin = Origin::Fresh;
    Ok(out)
}

#[inline(never)]
fn mat3_result(b: &mut Builder, base: u16) -> Result<Val, String> {
    let parts = [
        fresh_scalar(b, base),
        fresh_scalar(b, base + 1),
        fresh_scalar(b, base + 2),
        fresh_scalar(b, base + 3),
        fresh_scalar(b, base + 4),
        fresh_scalar(b, base + 5),
        fresh_scalar(b, base + 6),
        fresh_scalar(b, base + 7),
        fresh_scalar(b, base + 8),
    ];
    let mut out = b.join(&Ty::mat(3, 3), &parts)?;
    out.origin = Origin::Fresh;
    Ok(out)
}

#[inline(always)]
fn vec4_row_lane(m: &Val, idx: u8, l: usize) -> u16 {
    if l == 0 {
        m.lane(4 + idx as usize)
    } else {
        m.lane(idx as usize)
    }
}

#[inline(always)]
fn coef_fac_reg(coef: u16, idx: u8, l: usize) -> u16 {
    coef + 3 * INV4_FAC[idx as usize][l] as u16 + 2
}

#[inline(never)]
fn inverse4_finish(b: &mut Builder, sm: u16, det: u16) -> Result<Val, String> {
    let mut out = b.alloc(&Ty::mat(4, 4));
    for i in 0..4u16 {
        for l in 0..4u16 {
            emit_bin(
                b,
                LowBin::Div,
                out.lane((i * 4 + l) as usize),
                sm + i * 4 + l,
                det,
            );
        }
    }
    out.origin = Origin::Fixed;
    Ok(out)
}

#[cold]
#[inline(never)]
fn err_inverse_result(ty: &Ty) -> Result<Val, String> {
    Err(err_inverse_ty(ty))
}

#[cold]
#[inline(never)]
fn err_determinant_result(ty: &Ty) -> Result<Val, String> {
    Err(err_determinant_ty(ty))
}

#[cold]
#[inline(never)]
fn refract_generic(b: &mut Builder, i: &Val, n: &Val, eta: &Val) -> Result<Val, String> {
    // k = 1 - eta^2 (1 - dot(N, I)^2); k < 0 ? 0 : eta I - (eta dot(N, I) + sqrt(k)) N
    let d = b.dot(n, i)?;
    let one = b.const_f32(1.0);
    let zero = b.const_f32(0.0);
    let d2 = b.arith(Arith::Mul, &d, &d)?;
    let s = b.arith(Arith::Sub, &one, &d2)?;
    let eta2 = b.arith(Arith::Mul, eta, eta)?;
    let e = b.arith(Arith::Mul, &eta2, &s)?;
    let k = b.arith(Arith::Sub, &one, &e)?;
    let sk = b.unary(&k, |dst, src| Op::Sqrt { dst, src });
    let ed = b.arith(Arith::Mul, eta, &d)?;
    let f = b.arith(Arith::Add, &ed, &sk)?;
    let ei = b.arith(Arith::Mul, eta, i)?;
    let fnv = b.arith(Arith::Mul, &f, n)?;
    let r = b.arith(Arith::Sub, &ei, &fnv)?;
    let tir = b.compare(Cmp::Lt, &k, &zero)?;
    b.select(&tir, &zero, &r)
}

/// A scalar `float` value backed by an already allocated fresh register.
#[inline(always)]
fn fresh_scalar(b: &Builder, reg: u16) -> Val {
    let mut v = b.scalar_at(reg);
    v.origin = Origin::Fresh;
    v
}

/// Returns the base register of three lanes, copying them when they are not consecutive.
#[inline(never)]
fn contiguous3(b: &mut Builder, first: u16, second: u16, third: u16) -> u16 {
    if first.checked_add(1) == Some(second) && first.checked_add(2) == Some(third) {
        return first;
    }
    let dst = alloc_lanes(b, 3);
    emit_un(b, LowUn::Mov, dst, first);
    emit_un(b, LowUn::Mov, dst + 1, second);
    emit_un(b, LowUn::Mov, dst + 2, third);
    dst
}

/// A 4x4 cofactor product: `(e[a] * e[b]) - (e[c] * e[d])` over the 16 matrix entries.
const DET4_COEF: [[u8; 4]; 12] = [
    [0, 5, 4, 1],
    [0, 6, 4, 2],
    [0, 7, 4, 3],
    [1, 6, 5, 2],
    [1, 7, 5, 3],
    [2, 7, 6, 3],
    [10, 15, 14, 11],
    [9, 15, 13, 11],
    [9, 14, 13, 10],
    [8, 15, 12, 11],
    [8, 14, 12, 10],
    [8, 13, 12, 9],
];

impl Builder {
    /// Lowers the builtin `name`, or returns `None` when there is no builtin of that name.
    /// `unsigned` is true when the first argument holds a `uint` / `uvec*` value, which selects
    /// the unsigned `findMSB` form.
    pub fn call_builtin(
        &mut self,
        name: &str,
        args: &[Val],
        unsigned: bool,
    ) -> Option<Result<Val, String>> {
        let arity = builtin_arity(name)?;
        if !arity.contains(&args.len()) {
            return Some(Err(err_builtin_arity(name, &arity, args.len())));
        }
        Some(self.lower_builtin(name, args, unsigned))
    }

    #[inline(never)]
    fn lower_builtin(&mut self, name: &str, args: &[Val], unsigned: bool) -> Result<Val, String> {
        let out = if keeps_int_builtin(name) || args.iter().all(|v| v.ty.kind() != Kind::Int) {
            self.lower_builtin_dispatch(name, args, unsigned)?
        } else {
            self.lower_builtin_converted(name, args, unsigned)?
        };
        self.fold_builtin_const(name, args, &out);
        Ok(out)
    }

    fn fold_unary_const(&mut self, arg: &Val, out: &Val, f: fn(f32) -> f32) {
        let Some(values) = self.const_lanes(arg) else {
            return;
        };
        if values.is_empty() {
            return;
        }
        let len = out.lanes().len();
        let mut result = Vec::with_capacity(len);
        for i in 0..len {
            result.push(f(values[i % values.len()]));
        }
        self.record_const_lanes(out, &result);
    }

    fn fold_binary_const(&mut self, a: &Val, b: &Val, out: &Val, f: fn(f32, f32) -> f32) {
        let (Some(av), Some(bv)) = (self.const_lanes(a), self.const_lanes(b)) else {
            return;
        };
        if av.is_empty() || bv.is_empty() {
            return;
        }
        let len = out.lanes().len();
        let mut result = Vec::with_capacity(len);
        for i in 0..len {
            result.push(f(av[i % av.len()], bv[i % bv.len()]));
        }
        self.record_const_lanes(out, &result);
    }

    /// Records constant values of common pure builtins so constant expressions keep folding.
    fn fold_builtin_const(&mut self, name: &str, args: &[Val], out: &Val) {
        match name {
            "radians" => self.fold_unary_const(&args[0], out, f32::to_radians),
            "degrees" => self.fold_unary_const(&args[0], out, f32::to_degrees),
            "sin" => self.fold_unary_const(&args[0], out, f32::sin),
            "cos" => self.fold_unary_const(&args[0], out, f32::cos),
            "tan" => self.fold_unary_const(&args[0], out, f32::tan),
            "sqrt" => self.fold_unary_const(&args[0], out, f32::sqrt),
            "exp" => self.fold_unary_const(&args[0], out, f32::exp),
            "exp2" => self.fold_unary_const(&args[0], out, f32::exp2),
            "log" => self.fold_unary_const(&args[0], out, f32::ln),
            "log2" => self.fold_unary_const(&args[0], out, f32::log2),
            "abs" => self.fold_unary_const(&args[0], out, f32::abs),
            "sign" => self.fold_unary_const(&args[0], out, |x| {
                if x > 0.0 {
                    1.0
                } else if x < 0.0 {
                    -1.0
                } else {
                    0.0
                }
            }),
            "floor" => self.fold_unary_const(&args[0], out, f32::floor),
            "ceil" => self.fold_unary_const(&args[0], out, f32::ceil),
            "trunc" => self.fold_unary_const(&args[0], out, f32::trunc),
            "round" | "roundEven" => self.fold_unary_const(&args[0], out, f32::round),
            "fract" => self.fold_unary_const(&args[0], out, |x| x - x.floor()),
            "inversesqrt" => self.fold_unary_const(&args[0], out, |x| 1.0 / x.sqrt()),
            "min" => self.fold_binary_const(&args[0], &args[1], out, f32::min),
            "max" => self.fold_binary_const(&args[0], &args[1], out, f32::max),
            "clamp" => {
                let (Some(av), Some(lo), Some(hi)) = (
                    self.const_lanes(&args[0]),
                    self.const_lanes(&args[1]),
                    self.const_lanes(&args[2]),
                ) else {
                    return;
                };
                if av.is_empty() || lo.is_empty() || hi.is_empty() {
                    return;
                }
                let len = out.lanes().len();
                let mut result = Vec::with_capacity(len);
                for i in 0..len {
                    let x = av[i % av.len()];
                    let lo = lo[i % lo.len()];
                    let hi = hi[i % hi.len()];
                    result.push(x.max(lo).min(hi));
                }
                self.record_const_lanes(out, &result);
            }
            "length" => {
                if let Some(values) = self.const_lanes(&args[0]) {
                    let sum: f32 = values.iter().map(|x| x * x).sum();
                    self.record_const_lanes(out, &[sum.sqrt()]);
                }
            }
            "dot" => {
                if let (Some(av), Some(bv)) =
                    (self.const_lanes(&args[0]), self.const_lanes(&args[1]))
                {
                    let sum: f32 = av.iter().zip(&bv).map(|(a, b)| a * b).sum();
                    self.record_const_lanes(out, &[sum]);
                }
            }
            "distance" => {
                if let (Some(av), Some(bv)) =
                    (self.const_lanes(&args[0]), self.const_lanes(&args[1]))
                {
                    let sum: f32 = av.iter().zip(&bv).map(|(a, b)| (a - b) * (a - b)).sum();
                    self.record_const_lanes(out, &[sum.sqrt()]);
                }
            }
            _ => {}
        }
    }

    /// Converts integer arguments to float for numeric builtins that do not keep them.
    #[inline(never)]
    fn lower_builtin_converted(
        &mut self,
        name: &str,
        args: &[Val],
        unsigned: bool,
    ) -> Result<Val, String> {
        let owned: Vec<Val> = args
            .iter()
            .map(|v| {
                if v.ty.kind() != Kind::Int {
                    v.clone()
                } else {
                    self.convert(v, Kind::Float)
                }
            })
            .collect();
        self.lower_builtin_dispatch(name, &owned, unsigned)
    }

    #[inline(never)]
    fn lower_builtin_dispatch(
        &mut self,
        name: &str,
        a: &[Val],
        unsigned: bool,
    ) -> Result<Val, String> {
        match name {
            "radians" => Ok(half_eval(self, &a[0], RADIANS_STEPS)),
            "degrees" => Ok(half_eval(self, &a[0], DEGREES_STEPS)),
            "sin" => builtin_unary(self, &a[0], |dst, src| Op::Sin { dst, src }),
            "cos" => builtin_unary(self, &a[0], |dst, src| Op::Cos { dst, src }),
            "tan" => builtin_unary(self, &a[0], |dst, src| Op::Tan { dst, src }),
            "asin" => builtin_unary(self, &a[0], |dst, src| Op::Asin { dst, src }),
            "acos" => builtin_unary(self, &a[0], |dst, src| Op::Acos { dst, src }),
            "sinh" => builtin_unary(self, &a[0], |dst, src| Op::Sinh { dst, src }),
            "cosh" => builtin_unary(self, &a[0], |dst, src| Op::Cosh { dst, src }),
            "tanh" => builtin_unary(self, &a[0], |dst, src| Op::Tanh { dst, src }),
            "asinh" => Ok(half_eval(self, &a[0], ASINH_STEPS)),
            "acosh" => Ok(half_eval(self, &a[0], ACOSH_STEPS)),
            "atanh" => Ok(half_eval(self, &a[0], ATANH_STEPS)),
            "packUnorm2x16" => self.pack_2x16(
                &a[0],
                65535.0f32.to_bits(),
                0.0f32.to_bits(),
                1.0f32.to_bits(),
            ),
            "packSnorm2x16" => self.pack_2x16(
                &a[0],
                32767.0f32.to_bits(),
                (-1.0f32).to_bits(),
                1.0f32.to_bits(),
            ),
            "packHalf2x16" => self.pack_half2x16(&a[0]),
            "packUnorm4x8" => self.pack_4x8(&a[0]),
            "packSnorm4x8" => self.pack_4x8_snorm(&a[0]),
            "unpackUnorm2x16" => self.unpack_2x16(&a[0], 65535.0f32.to_bits(), false),
            "unpackSnorm2x16" => self.unpack_2x16(&a[0], 32767.0f32.to_bits(), true),
            "unpackHalf2x16" => self.unpack_half2x16(&a[0]),
            "unpackUnorm4x8" => self.unpack_4x8(&a[0]),
            "unpackSnorm4x8" => self.unpack_4x8_snorm(&a[0]),
            "bitCount" => self.bit_un(name, &a[0], BitUnOp::BitCount),
            "findLSB" => self.bit_un(name, &a[0], BitUnOp::FindLsb),
            "findMSB" => {
                let op = if unsigned {
                    BitUnOp::FindMsbU
                } else {
                    BitUnOp::FindMsb
                };
                self.bit_un(name, &a[0], op)
            }
            "bitfieldReverse" => self.bit_un(name, &a[0], BitUnOp::BitfieldReverse),
            "ldexp" => Ok(eval_program2(self, &a[0], &a[1], LDEXP_STEPS)),
            "atan" if a.len() == 2 => builtin_zip(self, &a[0], &a[1], |dst, a, b| Op::Atan2 {
                dst,
                y: a,
                x: b,
            }),
            "atan" => Ok(half_eval(self, &a[0], ATAN_STEPS)),
            "pow" => builtin_zip(self, &a[0], &a[1], |dst, a, b| Op::Pow { dst, a, b }),
            "exp" => builtin_unary(self, &a[0], |dst, src| Op::Exp { dst, src }),
            "log" => builtin_unary(self, &a[0], |dst, src| Op::Log { dst, src }),
            "exp2" => builtin_unary(self, &a[0], |dst, src| Op::Exp2 { dst, src }),
            "log2" => builtin_unary(self, &a[0], |dst, src| Op::Log2 { dst, src }),
            "sqrt" => builtin_unary(self, &a[0], |dst, src| Op::Sqrt { dst, src }),
            "inversesqrt" => builtin_unary(self, &a[0], |dst, src| Op::Rsqrt { dst, src }),
            "abs" => builtin_unary(self, &a[0], |dst, src| Op::Abs { dst, src }),
            "sign" => builtin_unary(self, &a[0], |dst, src| Op::Sign { dst, src }),
            "floor" => builtin_unary(self, &a[0], |dst, src| Op::Floor { dst, src }),
            "trunc" => builtin_unary(self, &a[0], |dst, src| Op::Trunc { dst, src }),
            "round" | "roundEven" => builtin_unary(self, &a[0], |dst, src| Op::Round { dst, src }),
            "ceil" => builtin_unary(self, &a[0], |dst, src| Op::Ceil { dst, src }),
            "fract" => builtin_unary(self, &a[0], |dst, src| Op::Fract { dst, src }),
            "mod" => builtin_zip(self, &a[0], &a[1], |dst, a, b| Op::FloorMod { dst, a, b }),
            "min" => builtin_zip(self, &a[0], &a[1], |dst, a, b| Op::Min { dst, a, b }),
            "max" => builtin_zip(self, &a[0], &a[1], |dst, a, b| Op::Max { dst, a, b }),
            "clamp" => Ok(eval_program3(self, &a[0], &a[1], &a[2], CLAMP_STEPS)),
            "mix" if a[2].ty.kind() == Kind::Bool => builtin_select(self, &a[2], &a[1], &a[0]),
            "mix" => Ok(eval_program3(self, &a[0], &a[1], &a[2], MIX_STEPS)),
            "step" => Ok(eval_program2(self, &a[0], &a[1], STEP_STEPS)),
            "smoothstep" => builtin_smoothstep(self, &a[0], &a[1], &a[2]),
            "isnan" => builtin_compare(self, Cmp::Ne, &a[0], &a[0]),
            "isinf" => Ok(half_eval(self, &a[0], ISINF_STEPS)),
            // A bit-cast is a per-lane reinterpretation of the same register bits.
            "floatBitsToInt" | "intBitsToFloat" | "floatBitsToUint" | "uintBitsToFloat" => {
                let kind = match name {
                    "floatBitsToInt" => BitCast::FloatToInt,
                    "floatBitsToUint" => BitCast::FloatToUint,
                    _ => BitCast::ToFloat,
                };
                self.bit_cast(&a[0], kind)
            }
            "length" => self.length(&a[0]),
            "distance" => Ok(eval_program2(self, &a[0], &a[1], DISTANCE_STEPS)),
            "dot" => builtin_dot(self, &a[0], &a[1]),
            "cross" => self.cross(&a[0], &a[1]),
            "normalize" => self.normalize(&a[0]),
            "faceforward" => Ok(eval_program3(self, &a[0], &a[1], &a[2], FACEFORWARD_STEPS)),
            "reflect" => self.reflect(&a[0], &a[1]),
            "refract" => self.refract(&a[0], &a[1], &a[2]),
            "matrixCompMult" => {
                if !matches!((&a[0].ty, &a[1].ty), (Ty::Mat { .. }, Ty::Mat { .. })) {
                    return Err(err_matrix_comp_mult());
                }
                builtin_zip(self, &a[0], &a[1], |dst, a, b| Op::Mul { dst, a, b })
            }
            "outerProduct" => self.outer_product(&a[0], &a[1]),
            "transpose" => self.transpose(&a[0]),
            "determinant" => self.determinant(&a[0]),
            "inverse" => self.inverse(&a[0]),
            "lessThan" => builtin_compare(self, Cmp::Lt, &a[0], &a[1]),
            "lessThanEqual" => builtin_compare(self, Cmp::Le, &a[0], &a[1]),
            "greaterThan" => builtin_compare(self, Cmp::Gt, &a[0], &a[1]),
            "greaterThanEqual" => builtin_compare(self, Cmp::Ge, &a[0], &a[1]),
            "equal" => builtin_compare(self, Cmp::Eq, &a[0], &a[1]),
            "notEqual" => builtin_compare(self, Cmp::Ne, &a[0], &a[1]),
            "any" | "all" => self.reduce_bool(&a[0], name == "all"),
            "not" => self.not(&a[0]),
            "dFdx" => builtin_unary(self, &a[0], |dst, src| Op::DfDx { dst, src }),
            "dFdy" => builtin_unary(self, &a[0], |dst, src| Op::DfDy { dst, src }),
            "fwidth" => builtin_unary(self, &a[0], |dst, src| Op::Fwidth { dst, src }),
            _ => Err(err_no_builtin_lowering(name)),
        }
    }

    // -- Packing ----------------------------------------------------------------------------

    /// `floatBitsToInt` / `floatBitsToUint` / `intBitsToFloat` / `uintBitsToFloat`: one
    /// `BitCast` per component into fresh registers, so the result type is the cast's type.
    #[inline(never)]
    fn bit_cast(&mut self, v: &Val, kind: BitCast) -> Result<Val, String> {
        let out_kind = if kind == BitCast::ToFloat {
            Kind::Float
        } else {
            Kind::Int
        };
        let ty = Ty::Vec(out_kind, v.ty.lanes() as u8);
        let dst = self.alloc(&ty);
        for l in 0..v.ty.lanes() {
            self.emit(Op::BitCast {
                dst: dst.lane(l),
                src: v.lane(l),
                kind,
            });
        }
        Ok(dst)
    }

    /// `packUnorm2x16` / `packSnorm2x16` / `packHalf2x16`: two clamped, scaled components.
    fn pack_2x16(&mut self, v: &Val, scale: u32, lo: u32, hi: u32) -> Result<Val, String> {
        let lanes = coerce_vec_n(v, 2);
        if lanes == 0 {
            return err_convert_vec2(&v.ty);
        }
        let base = const_lane(self, 65536.0);
        // Signed values wrap into `0..65536` so each digit is non-negative, as two's complement.
        let low = scaled_int_lane(self, vec_lane(v, lanes, 0), scale, lo, hi);
        let low_mod = alloc_lanes(self, 1);
        emit_bin(self, LowBin::FloorMod, low_mod, low, base);
        let high = scaled_int_lane(self, vec_lane(v, lanes, 1), scale, lo, hi);
        let high_mod = alloc_lanes(self, 1);
        emit_bin(self, LowBin::FloorMod, high_mod, high, base);
        let high_mul = alloc_lanes(self, 1);
        emit_bin(self, LowBin::Mul, high_mul, high_mod, base);
        let packed = alloc_lanes(self, 1);
        emit_bin(self, LowBin::Add, packed, low_mod, high_mul);
        int_result(self, packed)
    }

    /// `packUnorm4x8`: four clamped components in base-256 digits.
    fn pack_4x8(&mut self, v: &Val) -> Result<Val, String> {
        let lanes = coerce_vec_n(v, 4);
        if lanes == 0 {
            return err_convert_vec4(&v.ty);
        }
        let mut acc = 0u16;
        let mut shift = 1.0f32;
        for i in 0..4 {
            let component = scaled_int_lane(
                self,
                vec_lane(v, lanes, i),
                255.0f32.to_bits(),
                0.0f32.to_bits(),
                1.0f32.to_bits(),
            );
            let factor = const_lane(self, shift);
            let term = alloc_lanes(self, 1);
            emit_bin(self, LowBin::Mul, term, component, factor);
            acc = if i == 0 {
                term
            } else {
                let next = alloc_lanes(self, 1);
                emit_bin(self, LowBin::Add, next, acc, term);
                next
            };
            shift *= 256.0;
        }
        int_result(self, acc)
    }

    /// `unpackUnorm2x16` / `unpackSnorm2x16` / `unpackHalf2x16`.
    fn unpack_2x16(&mut self, u: &Val, scale: u32, signed: bool) -> Result<Val, String> {
        let n = u.ty.lanes() as u8;
        let mut rest_val = None;
        let mut rest_base = 0u16;
        if u.ty.kind() == Kind::Bool {
            let one = const_lane(self, 1.0);
            let base = alloc_lanes(self, n);
            emit_bin_src(self, LowBin::And, base, Some(u), 0, n, None, one, 1, n);
            rest_base = base;
        } else {
            rest_val = Some(u);
        }
        let base = const_lane(self, 65536.0);
        let mut p0 = 0u16;
        let mut p1 = 0u16;
        for iter in 0..2 {
            let digit = alloc_lanes(self, n);
            emit_bin_src(
                self,
                LowBin::FloorMod,
                digit,
                rest_val,
                rest_base,
                n,
                None,
                base,
                1,
                n,
            );
            let mut digit_base = digit;
            if signed {
                let half = const_lane(self, 32768.0);
                let negative = alloc_lanes(self, n);
                emit_bin_src(
                    self,
                    LowBin::Sub,
                    negative,
                    None,
                    digit_base,
                    n,
                    None,
                    base,
                    1,
                    n,
                );
                let is_negative = alloc_lanes(self, n);
                emit_bin_src(
                    self,
                    LowBin::Ge,
                    is_negative,
                    None,
                    digit_base,
                    n,
                    None,
                    half,
                    1,
                    n,
                );
                let selected = alloc_lanes(self, n);
                emit_select_lanes(
                    self,
                    selected,
                    is_negative,
                    n,
                    negative,
                    n,
                    digit_base,
                    n,
                    n,
                );
                digit_base = selected;
            }
            let divisor = const_lane_bits(self, scale);
            let part = alloc_lanes(self, n);
            emit_bin_src(
                self,
                LowBin::Div,
                part,
                None,
                digit_base,
                n,
                None,
                divisor,
                1,
                n,
            );
            let next = alloc_lanes(self, n);
            emit_bin_src(
                self,
                LowBin::Div,
                next,
                rest_val,
                rest_base,
                n,
                None,
                base,
                1,
                n,
            );
            let rest = alloc_lanes(self, n);
            emit_un_lanes(self, LowUn::Floor, rest, next, n);
            rest_base = rest;
            rest_val = None;
            if iter == 0 {
                p0 = part;
            } else {
                p1 = part;
            }
        }
        let (r0, r1) = if n >= 2 { (p0, p0 + 1) } else { (p0, p1) };
        join2_result(self, r0, r1)
    }

    /// `unpackUnorm4x8`.
    fn unpack_4x8(&mut self, u: &Val) -> Result<Val, String> {
        let n = u.ty.lanes() as u8;
        let mut rest_val = None;
        let mut rest_base = 0u16;
        if u.ty.kind() == Kind::Bool {
            let one = const_lane(self, 1.0);
            let base = alloc_lanes(self, n);
            emit_bin_src(self, LowBin::And, base, Some(u), 0, n, None, one, 1, n);
            rest_base = base;
        } else {
            rest_val = Some(u);
        }
        let base = const_lane(self, 256.0);
        let (mut p0, mut p1, mut p2, mut p3) = (0u16, 0u16, 0u16, 0u16);
        for iter in 0..4 {
            let digit = alloc_lanes(self, n);
            emit_bin_src(
                self,
                LowBin::FloorMod,
                digit,
                rest_val,
                rest_base,
                n,
                None,
                base,
                1,
                n,
            );
            let divisor = const_lane(self, 255.0);
            let part = alloc_lanes(self, n);
            emit_bin_src(self, LowBin::Div, part, None, digit, n, None, divisor, 1, n);
            let next = alloc_lanes(self, n);
            emit_bin_src(
                self,
                LowBin::Div,
                next,
                rest_val,
                rest_base,
                n,
                None,
                base,
                1,
                n,
            );
            let rest = alloc_lanes(self, n);
            emit_un_lanes(self, LowUn::Floor, rest, next, n);
            rest_base = rest;
            rest_val = None;
            match iter {
                0 => p0 = part,
                1 => p1 = part,
                2 => p2 = part,
                _ => p3 = part,
            }
        }
        let (r0, r1, r2, r3) = match n {
            1 => (p0, p1, p2, p3),
            2 => (p0, p0 + 1, p1, p1 + 1),
            3 => (p0, p0 + 1, p0 + 2, p1),
            _ => (p0, p0 + 1, p0 + 2, p0 + 3),
        };
        join4_result(self, r0, r1, r2, r3)
    }

    /// `packSnorm4x8`: four signed components in two's-complement base-256 digits.
    fn pack_4x8_snorm(&mut self, v: &Val) -> Result<Val, String> {
        let lanes = coerce_vec_n(v, 4);
        if lanes == 0 {
            return err_convert_vec4(&v.ty);
        }
        let base = const_lane(self, 256.0);
        let mut acc = 0u16;
        let mut shift = 1.0f32;
        for i in 0..4 {
            let component = scaled_int_lane(
                self,
                vec_lane(v, lanes, i),
                127.0f32.to_bits(),
                (-1.0f32).to_bits(),
                1.0f32.to_bits(),
            );
            let digit = alloc_lanes(self, 1);
            emit_bin(self, LowBin::FloorMod, digit, component, base);
            let factor = const_lane(self, shift);
            let term = alloc_lanes(self, 1);
            emit_bin(self, LowBin::Mul, term, digit, factor);
            acc = if i == 0 {
                term
            } else {
                let next = alloc_lanes(self, 1);
                emit_bin(self, LowBin::Add, next, acc, term);
                next
            };
            shift *= 256.0;
        }
        int_result(self, acc)
    }

    /// `unpackSnorm4x8`: each base-256 digit sign-extends, divides by 127 and clamps to [-1, 1].
    #[inline(never)]
    fn unpack_4x8_snorm(&mut self, u: &Val) -> Result<Val, String> {
        Ok(unpack_4x8_snorm_steps(self, u))
    }

    // -- Integer bit intrinsics ---------------------------------------------------------------

    /// `bitCount` / `findLSB` / `findMSB` / `bitfieldReverse` over each integer component.
    fn bit_un(&mut self, name: &str, v: &Val, op: BitUnOp) -> Result<Val, String> {
        if v.ty.kind() != Kind::Int {
            return Err(err_bit_un_int(name, &v.ty));
        }
        Ok(self.unary(v, |dst, src| Op::BitUn { dst, op, src }))
    }

    /// `bitfieldExtract(val, offset, bits)`: `bits` bits of each component from `offset`.
    pub fn bitfield_extract(
        &mut self,
        val: &Val,
        offset: &Val,
        bits: &Val,
        signed: bool,
    ) -> Result<Val, String> {
        if val.ty.kind() != Kind::Int {
            return Err(err_bitfield_extract_int(&val.ty));
        }
        if !offset.ty.is_scalar() || !bits.ty.is_scalar() {
            return Err(err_bitfield_extract_scalars());
        }
        let ty = Ty::Vec(Kind::Int, val.ty.lanes() as u8);
        let dst = self.alloc(&ty);
        for l in 0..val.ty.lanes() {
            self.emit(Op::BitfieldExtract {
                dst: dst.lane(l),
                val: val.lane(l),
                offset: offset.lane(0),
                bits: bits.lane(0),
                signed,
            });
        }
        Ok(dst)
    }

    /// `bitfieldInsert(base, insert, offset, bits)`: `bits` bits of `insert` replace `base`'s.
    pub fn bitfield_insert(
        &mut self,
        base: &Val,
        insert: &Val,
        offset: &Val,
        bits: &Val,
    ) -> Result<Val, String> {
        if base.ty.kind() != Kind::Int || insert.ty.kind() != Kind::Int {
            return Err(err_bitfield_insert_ints(&base.ty, &insert.ty));
        }
        if base.ty != insert.ty {
            return Err(err_bitfield_insert_mismatch(&base.ty, &insert.ty));
        }
        if !offset.ty.is_scalar() || !bits.ty.is_scalar() {
            return Err(err_bitfield_insert_scalars());
        }
        let ty = Ty::Vec(Kind::Int, base.ty.lanes() as u8);
        let dst = self.alloc(&ty);
        for l in 0..base.ty.lanes() {
            self.emit(Op::BitfieldInsert {
                dst: dst.lane(l),
                base: base.lane(l),
                insert: insert.lane(l),
                offset: offset.lane(0),
                bits: bits.lane(0),
            });
        }
        Ok(dst)
    }

    // -- IEEE-754 binary16 ----------------------------------------------------------------

    /// `packHalf2x16`: the low half encodes `v.x`, the high half `v.y`, in binary16.
    #[inline(never)]
    fn pack_half2x16(&mut self, v: &Val) -> Result<Val, String> {
        pack_half2x16_steps(self, v)
    }

    /// `unpackHalf2x16`: the low 16 bits decode to `x`, the high 16 bits to `y`.
    #[inline(never)]
    fn unpack_half2x16(&mut self, u: &Val) -> Result<Val, String> {
        Ok(half_eval(self, u, UNPACK_HALF2X16_STEPS))
    }

    /// The integer value of `x`'s binary16 bit pattern: sign bit, exponent bias 15, 10-bit
    /// mantissa, round to nearest, overflow clamped to infinity, subnormals toward zero.
    #[inline(never)]
    fn half_encode(&mut self, x: &Val) -> Result<Val, String> {
        Ok(half_eval(self, x, HALF_STEPS))
    }

    /// The `f32` value of the integer binary16 bit pattern `h`; `exp == 31` decodes to infinity.
    #[inline(never)]
    fn half_decode(&mut self, h: &Val) -> Result<Val, String> {
        Ok(half_eval(self, h, HALF_DECODE_STEPS))
    }

    // -- Texture sampling -------------------------------------------------------------------

    /// Lowers a texture builtin whose sampler binding is `sampler`.
    #[inline(never)]
    pub fn call_texture(
        &mut self,
        name: &str,
        sampler: u8,
        kind: SamplerKind,
        args: &[Val],
        fragment: bool,
    ) -> Result<Val, String> {
        self.call_texture_impl(name, sampler, kind, args, fragment)
    }

    #[inline(never)]
    fn call_texture_impl(
        &mut self,
        name: &str,
        sampler: u8,
        kind: SamplerKind,
        args: &[Val],
        fragment: bool,
    ) -> Result<Val, String> {
        if name == "textureSize" {
            expect_args!(name, args, 1);
            return self.texture_size(sampler, kind, &args[0]);
        }
        if kind.is_shadow() {
            return self.call_shadow(name, sampler, kind, args, fragment);
        }
        self.call_texture_sample(name, sampler, kind, args)
    }

    #[inline(never)]
    fn call_texture_sample(
        &mut self,
        name: &str,
        sampler: u8,
        kind: SamplerKind,
        args: &[Val],
    ) -> Result<Val, String> {
        let sampled = match kind.shape() {
            SamplerShape::Tex2D => self.call_texture_2d(name, sampler, args)?,
            SamplerShape::Cube => self.call_texture_cube(name, sampler, args)?,
            SamplerShape::Tex2DArray => self.call_texture_2d_array(name, sampler, args)?,
            SamplerShape::Tex3D => self.call_texture_3d(name, sampler, args)?,
        };
        // An integer sampler reads the same four registers; only the result type differs.
        Ok(sampled.retyped(kind.sampled_ty()))
    }

    /// `textureSize(sampler, lod)`: `ivec2` for 2D and cube kinds, `ivec3` for arrays and 3D.
    #[inline(never)]
    fn texture_size(&mut self, sampler: u8, kind: SamplerKind, lod: &Val) -> Result<Val, String> {
        if kind.size_dims() == 3 {
            self.texture_size_3d(sampler, lod)
        } else {
            self.texture_size_2d(sampler, lod)
        }
    }

    fn call_texture_2d(&mut self, name: &str, sampler: u8, args: &[Val]) -> Result<Val, String> {
        match name {
            "texture2D" | "texture" => match args {
                [uv] => self.sample_2d(sampler, uv),
                [uv, bias] => self.sample_2d_bias(sampler, uv, bias),
                _ => Err(err_texture_arity(name, args.len())),
            },
            "texture2DProj" | "textureProj" => match args {
                [p] => {
                    let uv = self.projective_uv(p)?;
                    self.sample_2d(sampler, &uv)
                }
                [p, bias] => {
                    let uv = self.projective_uv(p)?;
                    self.sample_2d_bias(sampler, &uv, bias)
                }
                _ => Err(err_texture_arity(name, args.len())),
            },
            "texture2DProjLod" | "texture2DProjLodEXT" | "textureProjLod" => {
                expect_args!(name, args, 2);
                let uv = self.projective_uv(&args[0])?;
                self.sample_2d_lod(sampler, &uv, &args[1])
            }
            "texture2DLod" | "texture2DLodEXT" | "textureLod" => {
                expect_args!(name, args, 2);
                self.sample_2d_lod(sampler, &args[0], &args[1])
            }
            "textureGrad" | "texture2DGradEXT" => {
                expect_args!(name, args, 3);
                self.sample_2d_grad(sampler, &args[0], &args[1], &args[2])
            }
            "textureProjGrad" | "texture2DProjGradEXT" => {
                expect_args!(name, args, 3);
                let uv = self.projective_uv(&args[0])?;
                self.sample_2d_grad(sampler, &uv, &args[1], &args[2])
            }
            "textureOffset" => match args {
                [uv, offset] => {
                    let uv = self.coerce(uv, &Ty::vec(2))?;
                    let lod = self.implicit_lod_2d(sampler, &uv)?;
                    let uv = self.offset_uv(sampler, &uv, offset, Some(&lod))?;
                    self.sample_2d(sampler, &uv)
                }
                [uv, offset, bias] => {
                    let uv = self.coerce(uv, &Ty::vec(2))?;
                    let lod = self.implicit_lod_2d(sampler, &uv)?;
                    let bias = self.clamp_lod_bias(bias)?;
                    let lod = self.arith(Arith::Add, &lod, &bias)?;
                    let uv = self.offset_uv(sampler, &uv, offset, Some(&lod))?;
                    self.sample_2d_bias(sampler, &uv, &bias)
                }
                _ => Err(err_texture_arity(name, args.len())),
            },
            "textureProjOffset" => match args {
                [p, offset] => {
                    let uv = self.projective_uv(p)?;
                    let lod = self.implicit_lod_2d(sampler, &uv)?;
                    let uv = self.offset_uv(sampler, &uv, offset, Some(&lod))?;
                    self.sample_2d(sampler, &uv)
                }
                [p, offset, bias] => {
                    let uv = self.projective_uv(p)?;
                    let lod = self.implicit_lod_2d(sampler, &uv)?;
                    let bias = self.clamp_lod_bias(bias)?;
                    let lod = self.arith(Arith::Add, &lod, &bias)?;
                    let uv = self.offset_uv(sampler, &uv, offset, Some(&lod))?;
                    self.sample_2d_bias(sampler, &uv, &bias)
                }
                _ => Err(err_texture_arity(name, args.len())),
            },
            "textureLodOffset" => {
                expect_args!(name, args, 3);
                let uv = self.offset_uv(sampler, &args[0], &args[2], Some(&args[1]))?;
                self.sample_2d_lod(sampler, &uv, &args[1])
            }
            "textureGradOffset" => {
                expect_args!(name, args, 4);
                let gx = self.coerce(&args[1], &Ty::vec(2))?;
                let gy = self.coerce(&args[2], &Ty::vec(2))?;
                let lod = self.grad_lod_2d(sampler, &gx, &gy)?;
                let uv = self.offset_uv(sampler, &args[0], &args[3], Some(&lod))?;
                self.sample_2d_grad(sampler, &uv, &gx, &gy)
            }
            "textureProjLodOffset" => {
                expect_args!(name, args, 3);
                let uv = self.projective_uv(&args[0])?;
                let uv = self.offset_uv(sampler, &uv, &args[2], Some(&args[1]))?;
                self.sample_2d_lod(sampler, &uv, &args[1])
            }
            "textureProjGradOffset" => {
                expect_args!(name, args, 4);
                let uv = self.projective_uv(&args[0])?;
                let gx = self.coerce(&args[1], &Ty::vec(2))?;
                let gy = self.coerce(&args[2], &Ty::vec(2))?;
                let lod = self.grad_lod_2d(sampler, &gx, &gy)?;
                let uv = self.offset_uv(sampler, &uv, &args[3], Some(&lod))?;
                self.sample_2d_grad(sampler, &uv, &gx, &gy)
            }
            "texelFetch" => {
                expect_args!(name, args, 2);
                self.texel_fetch_2d(sampler, &args[0], &args[1])
            }
            "texelFetchOffset" => {
                expect_args!(name, args, 3);
                let xy = self.coerce(&args[0], &Ty::Vec(Kind::Int, 2))?;
                let offset = self.coerce(&args[2], &Ty::Vec(Kind::Int, 2))?;
                let shifted = self.arith(Arith::Add, &xy, &offset)?;
                self.texel_fetch_2d(sampler, &shifted, &args[1])
            }
            _ => Err(err_texture_sampler_type(name)),
        }
    }

    fn call_texture_cube(&mut self, name: &str, sampler: u8, args: &[Val]) -> Result<Val, String> {
        match name {
            "textureCube" | "texture" => match args {
                [dir] => self.sample_cube(sampler, dir),
                // A bias is applied on top of the implicit LOD.
                [dir, bias] => self.sample_cube_bias(sampler, dir, bias),
                _ => Err(err_texture_arity(name, args.len())),
            },
            "textureCubeLod" | "textureCubeLodEXT" | "textureLod" => {
                expect_args!(name, args, 2);
                self.sample_cube_lod(sampler, &args[0], &args[1])
            }
            "textureGrad" | "textureCubeGradEXT" => {
                expect_args!(name, args, 3);
                let dir = self.coerce(&args[0], &Ty::vec(3))?;
                let gx = self.coerce(&args[1], &Ty::vec(3))?;
                let gy = self.coerce(&args[2], &Ty::vec(3))?;
                let lod = self.grad_lod_cube(sampler, &dir, &gx, &gy)?;
                self.sample_cube_lod(sampler, &dir, &lod)
            }
            _ => Err(err_texture_sampler_type(name)),
        }
    }

    fn call_texture_2d_array(
        &mut self,
        name: &str,
        sampler: u8,
        args: &[Val],
    ) -> Result<Val, String> {
        match name {
            "texture" | "texture2DArray" => match args {
                [uvl] => self.sample_2d_array(sampler, uvl),
                [uvl, bias] => self.sample_2d_array_bias(sampler, uvl, bias),
                _ => Err(err_texture_arity(name, args.len())),
            },
            "textureLod" | "texture2DArrayLod" => {
                expect_args!(name, args, 2);
                self.sample_2d_array_lod(sampler, &args[0], &args[1])
            }
            "textureGrad" => {
                expect_args!(name, args, 3);
                let uvl = self.coerce(&args[0], &Ty::vec(3))?;
                let gx = self.coerce(&args[1], &Ty::vec(2))?;
                let gy = self.coerce(&args[2], &Ty::vec(2))?;
                let lod = self.grad_lod_2d(sampler, &gx, &gy)?;
                self.sample_2d_array_lod(sampler, &uvl, &lod)
            }
            "textureOffset" | "texture2DArrayOffset" => match args {
                [uvl, offset] => {
                    let uvl = self.coerce(uvl, &Ty::vec(3))?;
                    let uv = self.swizzle(&uvl, "xy")?;
                    let lod = self.implicit_lod_2d(sampler, &uv)?;
                    let uvl = self.offset_uvl(sampler, &uvl, offset, Some(&lod))?;
                    self.sample_2d_array(sampler, &uvl)
                }
                [uvl, offset, bias] => {
                    let uvl = self.coerce(uvl, &Ty::vec(3))?;
                    let uv = self.swizzle(&uvl, "xy")?;
                    let lod = self.implicit_lod_2d(sampler, &uv)?;
                    let bias = self.clamp_lod_bias(bias)?;
                    let lod = self.arith(Arith::Add, &lod, &bias)?;
                    let uvl = self.offset_uvl(sampler, &uvl, offset, Some(&lod))?;
                    self.sample_2d_array_bias(sampler, &uvl, &bias)
                }
                _ => Err(err_texture_arity(name, args.len())),
            },
            "textureLodOffset" => {
                expect_args!(name, args, 3);
                let uvl = self.offset_uvl(sampler, &args[0], &args[2], Some(&args[1]))?;
                self.sample_2d_array_lod(sampler, &uvl, &args[1])
            }
            "textureGradOffset" => {
                expect_args!(name, args, 4);
                let uvl = self.coerce(&args[0], &Ty::vec(3))?;
                let gx = self.coerce(&args[1], &Ty::vec(2))?;
                let gy = self.coerce(&args[2], &Ty::vec(2))?;
                let lod = self.grad_lod_2d(sampler, &gx, &gy)?;
                let uvl = self.offset_uvl(sampler, &uvl, &args[3], Some(&lod))?;
                self.sample_2d_array_lod(sampler, &uvl, &lod)
            }
            "texelFetch" | "texelFetch2DArray" => {
                expect_args!(name, args, 2);
                self.texel_fetch_2d_array(sampler, &args[0], &args[1])
            }
            "texelFetchOffset" => {
                expect_args!(name, args, 3);
                let xyl = self.coerce(&args[0], &Ty::Vec(Kind::Int, 3))?;
                let offset = self.coerce(&args[2], &Ty::Vec(Kind::Int, 2))?;
                let shifted = self.shift_xy(&xyl, &offset)?;
                self.texel_fetch_2d_array(sampler, &shifted, &args[1])
            }
            _ => Err(err_texture_sampler_type(name)),
        }
    }

    fn call_texture_3d(&mut self, name: &str, sampler: u8, args: &[Val]) -> Result<Val, String> {
        match name {
            "texture" | "texture3D" => match args {
                [uvw] => self.sample_3d(sampler, uvw),
                [uvw, bias] => self.sample_3d_bias(sampler, uvw, bias),
                _ => Err(err_texture_arity(name, args.len())),
            },
            "textureLod" | "texture3DLod" => {
                expect_args!(name, args, 2);
                self.sample_3d_lod(sampler, &args[0], &args[1])
            }
            "textureGrad" | "texture3DGrad" => {
                expect_args!(name, args, 3);
                let uvw = self.coerce(&args[0], &Ty::vec(3))?;
                let gx = self.coerce(&args[1], &Ty::vec(3))?;
                let gy = self.coerce(&args[2], &Ty::vec(3))?;
                let lod = self.grad_lod_3d(sampler, &gx, &gy)?;
                self.sample_3d_lod(sampler, &uvw, &lod)
            }
            "textureProj" | "texture3DProj" => match args {
                [p] => {
                    let uvw = self.projective_uv3(p)?;
                    self.sample_3d(sampler, &uvw)
                }
                [p, bias] => {
                    let uvw = self.projective_uv3(p)?;
                    self.sample_3d_bias(sampler, &uvw, bias)
                }
                _ => Err(err_texture_arity(name, args.len())),
            },
            "textureProjLod" | "texture3DProjLod" => {
                expect_args!(name, args, 2);
                let uvw = self.projective_uv3(&args[0])?;
                self.sample_3d_lod(sampler, &uvw, &args[1])
            }
            "textureProjGrad" | "texture3DProjGrad" => {
                expect_args!(name, args, 3);
                let uvw = self.projective_uv3(&args[0])?;
                let gx = self.coerce(&args[1], &Ty::vec(3))?;
                let gy = self.coerce(&args[2], &Ty::vec(3))?;
                let lod = self.grad_lod_3d(sampler, &gx, &gy)?;
                self.sample_3d_lod(sampler, &uvw, &lod)
            }
            "textureOffset" | "texture3DOffset" => match args {
                [uvw, offset] => {
                    let uvw = self.coerce(uvw, &Ty::vec(3))?;
                    let lod = self.implicit_lod_3d(sampler, &uvw)?;
                    let uvw = self.offset_uvw(sampler, &uvw, offset, Some(&lod))?;
                    self.sample_3d(sampler, &uvw)
                }
                [uvw, offset, bias] => {
                    let uvw = self.coerce(uvw, &Ty::vec(3))?;
                    let lod = self.implicit_lod_3d(sampler, &uvw)?;
                    let bias = self.clamp_lod_bias(bias)?;
                    let lod = self.arith(Arith::Add, &lod, &bias)?;
                    let uvw = self.offset_uvw(sampler, &uvw, offset, Some(&lod))?;
                    self.sample_3d_bias(sampler, &uvw, &bias)
                }
                _ => Err(err_texture_arity(name, args.len())),
            },
            "textureLodOffset" | "texture3DLodOffset" => {
                expect_args!(name, args, 3);
                let uvw = self.offset_uvw(sampler, &args[0], &args[2], Some(&args[1]))?;
                self.sample_3d_lod(sampler, &uvw, &args[1])
            }
            "textureGradOffset" | "texture3DGradOffset" => {
                expect_args!(name, args, 4);
                let uvw = self.coerce(&args[0], &Ty::vec(3))?;
                let gx = self.coerce(&args[1], &Ty::vec(3))?;
                let gy = self.coerce(&args[2], &Ty::vec(3))?;
                let lod = self.grad_lod_3d(sampler, &gx, &gy)?;
                let uvw = self.offset_uvw(sampler, &uvw, &args[3], Some(&lod))?;
                self.sample_3d_lod(sampler, &uvw, &lod)
            }
            "textureProjOffset" | "texture3DProjOffset" => match args {
                [p, offset] => {
                    let uvw = self.projective_uv3(p)?;
                    let lod = self.implicit_lod_3d(sampler, &uvw)?;
                    let uvw = self.offset_uvw(sampler, &uvw, offset, Some(&lod))?;
                    self.sample_3d(sampler, &uvw)
                }
                [p, offset, bias] => {
                    let uvw = self.projective_uv3(p)?;
                    let lod = self.implicit_lod_3d(sampler, &uvw)?;
                    let bias = self.clamp_lod_bias(bias)?;
                    let lod = self.arith(Arith::Add, &lod, &bias)?;
                    let uvw = self.offset_uvw(sampler, &uvw, offset, Some(&lod))?;
                    self.sample_3d_bias(sampler, &uvw, &bias)
                }
                _ => Err(err_texture_arity(name, args.len())),
            },
            "textureProjLodOffset" | "texture3DProjLodOffset" => {
                expect_args!(name, args, 3);
                let uvw = self.projective_uv3(&args[0])?;
                let uvw = self.offset_uvw(sampler, &uvw, &args[2], Some(&args[1]))?;
                self.sample_3d_lod(sampler, &uvw, &args[1])
            }
            "textureProjGradOffset" | "texture3DProjGradOffset" => {
                expect_args!(name, args, 4);
                let uvw = self.projective_uv3(&args[0])?;
                let gx = self.coerce(&args[1], &Ty::vec(3))?;
                let gy = self.coerce(&args[2], &Ty::vec(3))?;
                let lod = self.grad_lod_3d(sampler, &gx, &gy)?;
                let uvw = self.offset_uvw(sampler, &uvw, &args[3], Some(&lod))?;
                self.sample_3d_lod(sampler, &uvw, &lod)
            }
            "texelFetch" | "texelFetch3D" => {
                expect_args!(name, args, 2);
                self.texel_fetch_3d(sampler, &args[0], &args[1])
            }
            "texelFetchOffset" => {
                expect_args!(name, args, 3);
                let xyz = self.coerce(&args[0], &Ty::Vec(Kind::Int, 3))?;
                let offset = self.coerce(&args[2], &Ty::Vec(Kind::Int, 3))?;
                let shifted = self.arith(Arith::Add, &xyz, &offset)?;
                self.texel_fetch_3d(sampler, &shifted, &args[1])
            }
            _ => Err(err_texture_sampler_type(name)),
        }
    }

    /// Depth-comparison lookups, which return one `float` instead of four registers.
    fn call_shadow(
        &mut self,
        name: &str,
        sampler: u8,
        kind: SamplerKind,
        args: &[Val],
        fragment: bool,
    ) -> Result<Val, String> {
        match (kind, name) {
            (SamplerKind::Shadow2D, "texture" | "texture2D") => match args {
                [p] | [p, _] => self.sample_2d_shadow(sampler, p),
                _ => Err(err_exact_arg_count(name, 1, args.len())),
            },
            (SamplerKind::Shadow2D, "textureLod") => {
                expect_args!(name, args, 2);
                self.sample_2d_shadow(sampler, &args[0])
            }
            (SamplerKind::Shadow2D, "textureGrad") => {
                expect_args!(name, args, 3);
                self.sample_2d_shadow(sampler, &args[0])
            }
            (SamplerKind::Shadow2D, "textureProj" | "texture2DProj") => match args {
                [p] | [p, _] => {
                    let p = self.projective_p3(p)?;
                    self.sample_2d_shadow(sampler, &p)
                }
                _ => Err(err_exact_arg_count(name, 1, args.len())),
            },
            (SamplerKind::Shadow2D, "textureProjLod") => {
                expect_args!(name, args, 2);
                let p = self.projective_p3(&args[0])?;
                self.sample_2d_shadow(sampler, &p)
            }
            (SamplerKind::Shadow2D, "textureProjGrad") => {
                expect_args!(name, args, 3);
                let p = self.projective_p3(&args[0])?;
                self.sample_2d_shadow(sampler, &p)
            }
            (SamplerKind::Shadow2D, "textureOffset") => match args {
                [p, offset] => {
                    let p = self.coerce(p, &Ty::vec(3))?;
                    let uv = self.swizzle(&p, "xy")?;
                    let lod = fragment
                        .then(|| self.implicit_lod_2d(sampler, &uv))
                        .transpose()?;
                    let p = self.offset_p3(sampler, &p, offset, lod.as_ref())?;
                    self.sample_2d_shadow(sampler, &p)
                }
                [p, offset, _] => {
                    let p = self.offset_p3(sampler, p, offset, None)?;
                    self.sample_2d_shadow(sampler, &p)
                }
                _ => Err(err_exact_arg_count(name, 2, args.len())),
            },
            (SamplerKind::Shadow2D, "textureLodOffset") => {
                expect_args!(name, args, 3);
                let p = self.offset_p3(sampler, &args[0], &args[2], Some(&args[1]))?;
                self.sample_2d_shadow(sampler, &p)
            }
            (SamplerKind::Shadow2D, "textureGradOffset") => {
                expect_args!(name, args, 4);
                let gx = self.coerce(&args[1], &Ty::vec(2))?;
                let gy = self.coerce(&args[2], &Ty::vec(2))?;
                let lod = self.grad_lod_2d(sampler, &gx, &gy)?;
                let p = self.offset_p3(sampler, &args[0], &args[3], Some(&lod))?;
                self.sample_2d_shadow(sampler, &p)
            }
            (SamplerKind::Shadow2D, "textureProjOffset") => match args {
                [p, offset] => {
                    let p = self.projective_p3(p)?;
                    let uv = self.swizzle(&p, "xy")?;
                    let lod = fragment
                        .then(|| self.implicit_lod_2d(sampler, &uv))
                        .transpose()?;
                    let p = self.offset_p3(sampler, &p, offset, lod.as_ref())?;
                    self.sample_2d_shadow(sampler, &p)
                }
                [p, offset, _] => {
                    let p = self.projective_p3(p)?;
                    let p = self.offset_p3(sampler, &p, offset, None)?;
                    self.sample_2d_shadow(sampler, &p)
                }
                _ => Err(err_exact_arg_count(name, 2, args.len())),
            },
            (SamplerKind::Shadow2D, "textureProjLodOffset") => {
                expect_args!(name, args, 3);
                let p = self.projective_p3(&args[0])?;
                let p = self.offset_p3(sampler, &p, &args[2], Some(&args[1]))?;
                self.sample_2d_shadow(sampler, &p)
            }
            (SamplerKind::Shadow2D, "textureProjGradOffset") => {
                expect_args!(name, args, 4);
                let p = self.projective_p3(&args[0])?;
                let gx = self.coerce(&args[1], &Ty::vec(2))?;
                let gy = self.coerce(&args[2], &Ty::vec(2))?;
                let lod = self.grad_lod_2d(sampler, &gx, &gy)?;
                let p = self.offset_p3(sampler, &p, &args[3], Some(&lod))?;
                self.sample_2d_shadow(sampler, &p)
            }
            (SamplerKind::ShadowCube, "texture") => match args {
                [p] | [p, _] => self.sample_cube_shadow(sampler, p),
                _ => Err(err_exact_arg_count(name, 1, args.len())),
            },
            (SamplerKind::ShadowCube, "textureGrad") => {
                expect_args!(name, args, 3);
                self.sample_cube_shadow(sampler, &args[0])
            }
            (SamplerKind::Shadow2DArray, "texture") => {
                expect_args!(name, args, 1);
                self.sample_2d_array_shadow(sampler, &args[0])
            }
            (SamplerKind::Shadow2DArray, "textureGrad") => {
                expect_args!(name, args, 3);
                self.sample_2d_array_shadow(sampler, &args[0])
            }
            (SamplerKind::Shadow2DArray, "textureOffset") => Err(err_texture_sampler_type(name)),
            _ => Err(err_texture_sampler_type(name)),
        }
    }

    fn projective_uv(&mut self, v: &Val) -> Result<Val, String> {
        let n = v.ty.lanes();
        if !(3..=4).contains(&n) {
            return Err(err_projective_coords("texture", &v.ty));
        }
        let xy = self.swizzle(v, "xy")?;
        let q = self.swizzle(v, if n == 4 { "w" } else { "z" })?;
        self.arith(Arith::Div, &xy, &q)
    }

    /// `(x, y, z) / w` for a projectively sampled 3D coordinate.
    fn projective_uv3(&mut self, v: &Val) -> Result<Val, String> {
        let n = v.ty.lanes();
        if !(3..=4).contains(&n) {
            return Err(err_projective_coords("texture", &v.ty));
        }
        let xyz = self.swizzle(v, "xyz")?;
        let q = self.swizzle(v, if n == 4 { "w" } else { "z" })?;
        self.arith(Arith::Div, &xyz, &q)
    }

    /// `(x, y, z) / w` for a shadow comparison, which keeps the reference depth.
    fn projective_p3(&mut self, v: &Val) -> Result<Val, String> {
        let n = v.ty.lanes();
        if !(3..=4).contains(&n) {
            return Err(err_projective_coords("shadow", &v.ty));
        }
        let xyz = self.swizzle(v, "xyz")?;
        let q = self.swizzle(v, if n == 4 { "w" } else { "z" })?;
        self.arith(Arith::Div, &xyz, &q)
    }

    /// The mip level whose texel dimensions scale a `*Offset` lookup, rounded from `lod`.
    fn offset_mip_level(&mut self, lod: Option<&Val>) -> Result<Val, String> {
        let Some(lod) = lod else {
            return Ok(self.constant(Kind::Int, 0.0));
        };
        let lod = self.coerce(lod, &Ty::FLOAT)?;
        let zero = self.constant(Kind::Float, 0.0);
        let clamped = self.zip(&lod, &zero, |dst, a, b| Op::Max { dst, a, b })?;
        let half = self.constant(Kind::Float, 0.5);
        let shifted = self.arith(Arith::Add, &clamped, &half)?;
        let ceiled = self.unary(&shifted, |dst, src| Op::Ceil { dst, src });
        let one = self.constant(Kind::Float, 1.0);
        let level = self.arith(Arith::Sub, &ceiled, &one)?;
        Ok(self.convert(&level, Kind::Int))
    }

    fn positive_dims2(&mut self, w: u16, h: u16) -> Result<Val, String> {
        let one = self.constant(Kind::Float, 1.0);
        let w = self.zip(&self.scalar_at(w), &one, |dst, a, b| Op::Max { dst, a, b })?;
        let h = self.zip(&self.scalar_at(h), &one, |dst, a, b| Op::Max { dst, a, b })?;
        self.join(&Ty::vec(2), &[w, h])
    }

    fn positive_dims3(&mut self, w: u16, h: u16, d: u16) -> Result<Val, String> {
        let one = self.constant(Kind::Float, 1.0);
        let w = self.zip(&self.scalar_at(w), &one, |dst, a, b| Op::Max { dst, a, b })?;
        let h = self.zip(&self.scalar_at(h), &one, |dst, a, b| Op::Max { dst, a, b })?;
        let d = self.zip(&self.scalar_at(d), &one, |dst, a, b| Op::Max { dst, a, b })?;
        self.join(&Ty::vec(3), &[w, h, d])
    }

    fn offset_dims2(&mut self, sampler: u8, lod: Option<&Val>) -> Result<Val, String> {
        let level = self.offset_mip_level(lod)?;
        let size = self.texture_size_2d(sampler, &level)?;
        let dims = self.convert(&size, Kind::Float);
        self.positive_dims2(dims.lane(0), dims.lane(1))
    }

    fn offset_dims3(&mut self, sampler: u8, lod: Option<&Val>) -> Result<Val, String> {
        let level = self.offset_mip_level(lod)?;
        let size = self.texture_size_3d(sampler, &level)?;
        let dims = self.convert(&size, Kind::Float);
        self.positive_dims3(dims.lane(0), dims.lane(1), dims.lane(2))
    }

    /// `uv + vec2(offset) / dims`: shifts a normalized coordinate by whole texels at the
    /// sampled mip level.
    fn offset_uv(
        &mut self,
        sampler: u8,
        uv: &Val,
        offset: &Val,
        lod: Option<&Val>,
    ) -> Result<Val, String> {
        let uv = self.coerce(uv, &Ty::vec(2))?;
        let offset = self.coerce(offset, &Ty::Vec(Kind::Int, 2))?;
        let offset = self.convert(&offset, Kind::Float);
        let dims = self.offset_dims2(sampler, lod)?;
        let delta = self.arith(Arith::Div, &offset, &dims)?;
        self.arith(Arith::Add, &uv, &delta)
    }

    /// `(u, v, ref_z)` with the texel offset applied to `u` and `v`.
    fn offset_p3(
        &mut self,
        sampler: u8,
        p: &Val,
        offset: &Val,
        lod: Option<&Val>,
    ) -> Result<Val, String> {
        let p = self.coerce(p, &Ty::vec(3))?;
        let uv = self.swizzle(&p, "xy")?;
        let uv = self.offset_uv(sampler, &uv, offset, lod)?;
        let z = self.swizzle(&p, "z")?;
        self.join(&Ty::vec(3), &[uv, z])
    }

    /// `(u, v, layer)` with the texel offset applied to `u` and `v` only.
    fn offset_uvl(
        &mut self,
        sampler: u8,
        uvl: &Val,
        offset: &Val,
        lod: Option<&Val>,
    ) -> Result<Val, String> {
        let uvl = self.coerce(uvl, &Ty::vec(3))?;
        let uv = self.swizzle(&uvl, "xy")?;
        let uv = self.offset_uv(sampler, &uv, offset, lod)?;
        let layer = self.swizzle(&uvl, "z")?;
        self.join(&Ty::vec(3), &[uv, layer])
    }

    /// `uvw + vec3(offset) / textureSize3D`: shifts a normalized volume coordinate.
    fn offset_uvw(
        &mut self,
        sampler: u8,
        uvw: &Val,
        offset: &Val,
        lod: Option<&Val>,
    ) -> Result<Val, String> {
        let uvw = self.coerce(uvw, &Ty::vec(3))?;
        let offset = self.coerce(offset, &Ty::Vec(Kind::Int, 3))?;
        let offset = self.convert(&offset, Kind::Float);
        let dims = self.offset_dims3(sampler, lod)?;
        let delta = self.arith(Arith::Div, &offset, &dims)?;
        self.arith(Arith::Add, &uvw, &delta)
    }

    /// `ivec3` with `offset` added to the first two components, keeping the layer.
    fn shift_xy(&mut self, v: &Val, offset: &Val) -> Result<Val, String> {
        let mut parts = Vec::with_capacity(3);
        for l in 0..2 {
            let c = self.scalar_at(v.lane(l));
            let o = self.scalar_at(offset.lane(l));
            parts.push(self.arith(Arith::Add, &c, &o)?);
        }
        parts.push(self.scalar_at(v.lane(2)));
        self.join(&Ty::Vec(Kind::Int, 3), &parts)
    }

    /// Samples `sampler` at `uv`, writing RGBA into a fresh vec4.
    pub fn sample_2d(&mut self, sampler: u8, uv: &Val) -> Result<Val, String> {
        let uv = self.coerce(uv, &Ty::vec(2))?;
        let (u, v) = (uv.lane(0), uv.lane(1));
        let dst = self.alloc(&Ty::vec(4));
        self.emit(Op::Sample2D {
            dst: dst.lane(0),
            sampler,
            u,
            v,
        });
        Ok(dst)
    }

    /// Samples `sampler` at `uv` with explicit mip level `lod`.
    pub fn sample_2d_lod(&mut self, sampler: u8, uv: &Val, lod: &Val) -> Result<Val, String> {
        let uv = self.coerce(uv, &Ty::vec(2))?;
        let lod = self.coerce(lod, &Ty::FLOAT)?;
        let (u, v) = (uv.lane(0), uv.lane(1));
        let dst = self.alloc(&Ty::vec(4));
        self.emit(Op::Sample2DLod {
            dst: dst.lane(0),
            sampler,
            u,
            v,
            lod: lod.lane(0),
        });
        Ok(dst)
    }

    /// Samples the cube map `sampler` along `dir`.
    pub fn sample_cube(&mut self, sampler: u8, dir: &Val) -> Result<Val, String> {
        let dir = self.coerce(dir, &Ty::vec(3))?;
        let dst = self.alloc(&Ty::vec(4));
        self.emit(Op::SampleCube {
            dst: dst.lane(0),
            sampler,
            x: dir.lane(0),
            y: dir.lane(1),
            z: dir.lane(2),
        });
        Ok(dst)
    }

    /// Samples the cube map `sampler` along `dir` at explicit mip level `lod`.
    pub fn sample_cube_lod(&mut self, sampler: u8, dir: &Val, lod: &Val) -> Result<Val, String> {
        let dir = self.coerce(dir, &Ty::vec(3))?;
        let dir = self.contiguous(&dir);
        let lod = self.coerce(lod, &Ty::FLOAT)?;
        let dst = self.alloc(&Ty::vec(4));
        self.emit(Op::SampleCubeLod {
            dst: dst.lane(0),
            sampler,
            dir: dir.lane(0),
            lod: lod.lane(0),
        });
        Ok(dst)
    }

    /// Compares `p = (u, v, ref_z)` against the 2D shadow map at `sampler`.
    pub fn sample_2d_shadow(&mut self, sampler: u8, p: &Val) -> Result<Val, String> {
        let p = self.coerce(p, &Ty::vec(3))?;
        let dst = self.alloc(&Ty::FLOAT);
        self.emit(Op::Sample2DShadow {
            dst: dst.lane(0),
            sampler,
            u: p.lane(0),
            v: p.lane(1),
            ref_z: p.lane(2),
        });
        Ok(dst)
    }

    /// Compares `p = (dx, dy, dz, ref_z)` against the cube shadow map at `sampler`.
    pub fn sample_cube_shadow(&mut self, sampler: u8, p: &Val) -> Result<Val, String> {
        let p = self.coerce(p, &Ty::vec(4))?;
        let dir = self.swizzle(&p, "xyz")?;
        let dir = self.contiguous(&dir);
        let dst = self.alloc(&Ty::FLOAT);
        self.emit(Op::SampleCubeShadow {
            dst: dst.lane(0),
            sampler,
            dir: dir.lane(0),
            ref_z: p.lane(3),
        });
        Ok(dst)
    }

    /// Compares `p = (u, v, layer, ref_z)` against the 2D array shadow map at `sampler`.
    pub fn sample_2d_array_shadow(&mut self, sampler: u8, p: &Val) -> Result<Val, String> {
        let p = self.coerce(p, &Ty::vec(4))?;
        let uvl = self.swizzle(&p, "xyz")?;
        let uvl = self.contiguous(&uvl);
        let dst = self.alloc(&Ty::FLOAT);
        self.emit(Op::Sample2DArrayShadow {
            dst: dst.lane(0),
            sampler,
            uvl: uvl.lane(0),
            ref_z: p.lane(3),
        });
        Ok(dst)
    }

    /// Samples layer `layer` of the 2D array `sampler` at `(u, v)`.
    pub fn sample_2d_array(&mut self, sampler: u8, uvl: &Val) -> Result<Val, String> {
        let uvl = self.coerce(uvl, &Ty::vec(3))?;
        let dst = self.alloc(&Ty::vec(4));
        self.emit(Op::Sample2DArray {
            dst: dst.lane(0),
            sampler,
            u: uvl.lane(0),
            v: uvl.lane(1),
            layer: uvl.lane(2),
        });
        Ok(dst)
    }

    /// Samples layer `layer` of the 2D array `sampler` at `(u, v)` and mip `lod`.
    pub fn sample_2d_array_lod(
        &mut self,
        sampler: u8,
        uvl: &Val,
        lod: &Val,
    ) -> Result<Val, String> {
        let uvl = self.coerce(uvl, &Ty::vec(3))?;
        let uvl = self.contiguous(&uvl);
        let lod = self.coerce(lod, &Ty::FLOAT)?;
        let dst = self.alloc(&Ty::vec(4));
        self.emit(Op::Sample2DArrayLod {
            dst: dst.lane(0),
            sampler,
            uvl: uvl.lane(0),
            lod: lod.lane(0),
        });
        Ok(dst)
    }

    /// Samples the volume `sampler` at `(u, v, w)`.
    pub fn sample_3d(&mut self, sampler: u8, uvw: &Val) -> Result<Val, String> {
        let uvw = self.coerce(uvw, &Ty::vec(3))?;
        let dst = self.alloc(&Ty::vec(4));
        self.emit(Op::Sample3D {
            dst: dst.lane(0),
            sampler,
            u: uvw.lane(0),
            v: uvw.lane(1),
            w: uvw.lane(2),
        });
        Ok(dst)
    }

    /// Samples the volume `sampler` at `(u, v, w)` and mip `lod`.
    pub fn sample_3d_lod(&mut self, sampler: u8, uvw: &Val, lod: &Val) -> Result<Val, String> {
        let uvw = self.coerce(uvw, &Ty::vec(3))?;
        let uvw = self.contiguous(&uvw);
        let lod = self.coerce(lod, &Ty::FLOAT)?;
        let dst = self.alloc(&Ty::vec(4));
        self.emit(Op::Sample3DLod {
            dst: dst.lane(0),
            sampler,
            uvw: uvw.lane(0),
            lod: lod.lane(0),
        });
        Ok(dst)
    }

    /// Clamps a texture LOD bias to the `MAX_TEXTURE_LOD_BIAS` limit (`16.0`).
    fn clamp_lod_bias(&mut self, bias: &Val) -> Result<Val, String> {
        let bias = self.coerce(bias, &Ty::FLOAT)?;
        let hi = self.constant(Kind::Float, 16.0);
        let lo = self.constant(Kind::Float, -16.0);
        let clamped = self.zip(&bias, &hi, |dst, a, b| Op::Min { dst, a, b })?;
        self.zip(&clamped, &lo, |dst, a, b| Op::Max { dst, a, b })
    }

    /// `texture(sampler2D, uv, bias)`: implicit derivatives plus a bias, as an explicit LOD.
    pub fn sample_2d_bias(&mut self, sampler: u8, uv: &Val, bias: &Val) -> Result<Val, String> {
        let uv = self.coerce(uv, &Ty::vec(2))?;
        let (w, h) = self.sampler_dims(sampler)?;
        let (du_dx, dv_dx, du_dy, dv_dy) = self.uv_gradients(uv.lane(0), uv.lane(1));
        let lod = self.grad_lod(w, h, du_dx, dv_dx, du_dy, dv_dy)?;
        let bias = self.clamp_lod_bias(bias)?;
        let lod = self.arith(Arith::Add, &lod, &bias)?;
        self.sample_2d_lod(sampler, &uv, &lod)
    }

    /// `textureGrad(sampler2D, uv, dPdx, dPdy)`: the OpenGL ES 3.0 §8.14.1 LOD from gradients.
    pub fn sample_2d_grad(
        &mut self,
        sampler: u8,
        uv: &Val,
        ddx: &Val,
        ddy: &Val,
    ) -> Result<Val, String> {
        let uv = self.coerce(uv, &Ty::vec(2))?;
        let ddx = self.coerce(ddx, &Ty::vec(2))?;
        let ddy = self.coerce(ddy, &Ty::vec(2))?;
        let (w, h) = self.sampler_dims(sampler)?;
        let lod = self.grad_lod(w, h, ddx.lane(0), ddx.lane(1), ddy.lane(0), ddy.lane(1))?;
        self.sample_2d_lod(sampler, &uv, &lod)
    }

    /// `(width, height)` of mip 0 as registers, for the explicit derivative scale.
    fn sampler_dims(&mut self, sampler: u8) -> Result<(u16, u16), String> {
        let lod = self.constant(Kind::Int, 0.0);
        let size = self.texture_size_2d(sampler, &lod)?;
        Ok((size.lane(0), size.lane(1)))
    }

    /// `(du/dx, dv/dx, du/dy, dv/dy)` of a 2D coordinate at the current fragment quad.
    fn uv_gradients(&mut self, u: u16, v: u16) -> (u16, u16, u16, u16) {
        let (u, v) = (self.scalar_at(u), self.scalar_at(v));
        let du_dx = self.unary(&u, |dst, src| Op::DfDx { dst, src }).lane(0);
        let dv_dx = self.unary(&v, |dst, src| Op::DfDx { dst, src }).lane(0);
        let du_dy = self.unary(&u, |dst, src| Op::DfDy { dst, src }).lane(0);
        let dv_dy = self.unary(&v, |dst, src| Op::DfDy { dst, src }).lane(0);
        (du_dx, dv_dx, du_dy, dv_dy)
    }

    /// `0.5 * log2(max(rho_sq, 1e-30))` from texture-scaled screen-space gradients.
    #[inline(never)]
    fn grad_lod(
        &mut self,
        w: u16,
        h: u16,
        du_dx: u16,
        dv_dx: u16,
        du_dy: u16,
        dv_dy: u16,
    ) -> Result<Val, String> {
        Ok(grad_lod_steps(self, w, h, du_dx, dv_dx, du_dy, dv_dy))
    }

    fn implicit_lod_2d(&mut self, sampler: u8, uv: &Val) -> Result<Val, String> {
        let uv = self.coerce(uv, &Ty::vec(2))?;
        let (w, h) = self.sampler_dims(sampler)?;
        let (du_dx, dv_dx, du_dy, dv_dy) = self.uv_gradients(uv.lane(0), uv.lane(1));
        self.grad_lod(w, h, du_dx, dv_dx, du_dy, dv_dy)
    }

    fn grad_lod_2d(&mut self, sampler: u8, ddx: &Val, ddy: &Val) -> Result<Val, String> {
        let ddx = self.coerce(ddx, &Ty::vec(2))?;
        let ddy = self.coerce(ddy, &Ty::vec(2))?;
        let (w, h) = self.sampler_dims(sampler)?;
        self.grad_lod(w, h, ddx.lane(0), ddx.lane(1), ddy.lane(0), ddy.lane(1))
    }

    fn vec3_square_sum(&mut self, a: &Val, b: &Val, c: &Val) -> Result<Val, String> {
        let aa = self.arith(Arith::Mul, a, a)?;
        let bb = self.arith(Arith::Mul, b, b)?;
        let cc = self.arith(Arith::Mul, c, c)?;
        let ab = self.arith(Arith::Add, &aa, &bb)?;
        self.arith(Arith::Add, &ab, &cc)
    }

    fn grad_lod_3d(&mut self, sampler: u8, ddx: &Val, ddy: &Val) -> Result<Val, String> {
        let ddx = self.coerce(ddx, &Ty::vec(3))?;
        let ddy = self.coerce(ddy, &Ty::vec(3))?;
        let zero = self.constant(Kind::Int, 0.0);
        let size = self.texture_size_3d(sampler, &zero)?;
        let dims = self.convert(&size, Kind::Float);
        let (w, h, d) = (dims.lane(0), dims.lane(1), dims.lane(2));
        let scale = |this: &mut Self, v: &Val, r: usize| -> Result<Val, String> {
            let c = this.scalar_at(v.lane(r));
            let dim = this.scalar_at([w, h, d][r]);
            this.arith(Arith::Mul, &c, &dim)
        };
        let x0 = scale(self, &ddx, 0)?;
        let y0 = scale(self, &ddx, 1)?;
        let z0 = scale(self, &ddx, 2)?;
        let x1 = scale(self, &ddy, 0)?;
        let y1 = scale(self, &ddy, 1)?;
        let z1 = scale(self, &ddy, 2)?;
        let s0 = self.vec3_square_sum(&x0, &y0, &z0)?;
        let s1 = self.vec3_square_sum(&x1, &y1, &z1)?;
        let rho = self.zip(&s0, &s1, |dst, a, b| Op::Max { dst, a, b })?;
        let eps = self.constant(Kind::Float, 1e-30);
        let rho = self.zip(&rho, &eps, |dst, a, b| Op::Max { dst, a, b })?;
        let log = self.unary(&rho, |dst, src| Op::Log2 { dst, src });
        let half = self.constant(Kind::Float, 0.5);
        self.arith(Arith::Mul, &log, &half)
    }

    fn implicit_lod_3d(&mut self, sampler: u8, uvw: &Val) -> Result<Val, String> {
        let uvw = self.coerce(uvw, &Ty::vec(3))?;
        let gx = self.vector_gradient(&uvw, false)?;
        let gy = self.vector_gradient(&uvw, true)?;
        self.grad_lod_3d(sampler, &gx, &gy)
    }

    /// Component-wise `dFdx`/`dFdy` of a vector, as a same-shaped vector.
    fn vector_gradient(&mut self, v: &Val, dy: bool) -> Result<Val, String> {
        let lanes = v.ty.lanes();
        let mut parts = Vec::with_capacity(lanes);
        for l in 0..lanes {
            let s = self.scalar_at(v.lane(l));
            let d = if dy {
                self.unary(&s, |dst, src| Op::DfDy { dst, src })
            } else {
                self.unary(&s, |dst, src| Op::DfDx { dst, src })
            };
            parts.push(d);
        }
        self.join(&v.ty, &parts)
    }

    fn grad_lod_cube(
        &mut self,
        sampler: u8,
        dir: &Val,
        ddx: &Val,
        ddy: &Val,
    ) -> Result<Val, String> {
        let dir = self.coerce(dir, &Ty::vec(3))?;
        let ddx = self.coerce(ddx, &Ty::vec(3))?;
        let ddy = self.coerce(ddy, &Ty::vec(3))?;
        let zero = self.constant(Kind::Int, 0.0);
        let size = self.texture_size_2d(sampler, &zero)?;
        let d = self.convert(&size, Kind::Float).lane(0);
        let z = self.swizzle(&dir, "z")?;
        let m = self.unary(&z, |dst, src| Op::Abs { dst, src });
        let two = self.constant(Kind::Float, 2.0);
        let denom = self.arith(Arith::Mul, &m, &two)?;
        let eps = self.constant(Kind::Float, 1e-30);
        let denom = self.zip(&denom, &eps, |dst, a, b| Op::Max { dst, a, b })?;
        let scale = |this: &mut Self, v: &Val, lane: usize| -> Result<Val, String> {
            let c = this.scalar_at(v.lane(lane));
            this.arith(Arith::Div, &c, &denom)
        };
        let du_dx = scale(self, &ddx, 0)?;
        let dv_dx = scale(self, &ddx, 1)?;
        let du_dy = scale(self, &ddy, 0)?;
        let dv_dy = scale(self, &ddy, 1)?;
        self.grad_lod(
            d,
            d,
            du_dx.lane(0),
            dv_dx.lane(0),
            du_dy.lane(0),
            dv_dy.lane(0),
        )
    }

    fn sample_cube_bias(&mut self, sampler: u8, dir: &Val, bias: &Val) -> Result<Val, String> {
        let dir = self.coerce(dir, &Ty::vec(3))?;
        let gx = self.vector_gradient(&dir, false)?;
        let gy = self.vector_gradient(&dir, true)?;
        let lod = self.grad_lod_cube(sampler, &dir, &gx, &gy)?;
        let bias = self.clamp_lod_bias(bias)?;
        let lod = self.arith(Arith::Add, &lod, &bias)?;
        self.sample_cube_lod(sampler, &dir, &lod)
    }

    fn sample_2d_array_bias(&mut self, sampler: u8, uvl: &Val, bias: &Val) -> Result<Val, String> {
        let uvl = self.coerce(uvl, &Ty::vec(3))?;
        let uv = self.swizzle(&uvl, "xy")?;
        let lod = self.implicit_lod_2d(sampler, &uv)?;
        let bias = self.clamp_lod_bias(bias)?;
        let lod = self.arith(Arith::Add, &lod, &bias)?;
        self.sample_2d_array_lod(sampler, &uvl, &lod)
    }

    fn sample_3d_bias(&mut self, sampler: u8, uvw: &Val, bias: &Val) -> Result<Val, String> {
        let uvw = self.coerce(uvw, &Ty::vec(3))?;
        let lod = self.implicit_lod_3d(sampler, &uvw)?;
        let bias = self.clamp_lod_bias(bias)?;
        let lod = self.arith(Arith::Add, &lod, &bias)?;
        self.sample_3d_lod(sampler, &uvw, &lod)
    }

    /// Unfiltered integer texel fetch at `xy` and mip `lod`.
    pub fn texel_fetch_2d(&mut self, sampler: u8, xy: &Val, lod: &Val) -> Result<Val, String> {
        let xy = self.coerce(xy, &Ty::Vec(Kind::Int, 2))?;
        let lod = self.coerce(lod, &Ty::INT)?;
        let dst = self.alloc(&Ty::vec(4));
        self.emit(Op::TexelFetch2D {
            dst: dst.lane(0),
            sampler,
            x: xy.lane(0),
            y: xy.lane(1),
            lod: lod.lane(0),
        });
        Ok(dst)
    }

    /// `(width, height)` of `sampler` at mip `lod` as an `ivec2`.
    pub fn texture_size_2d(&mut self, sampler: u8, lod: &Val) -> Result<Val, String> {
        let lod = self.coerce(lod, &Ty::INT)?;
        let ty = Ty::Vec(Kind::Int, 2);
        let dst = self.alloc(&ty);
        self.emit(Op::TextureSize2D {
            dst: dst.lane(0),
            sampler,
            lod: lod.lane(0),
        });
        Ok(dst)
    }

    /// `(width, height, depth)` of `sampler` at mip `lod` as an `ivec3`.
    pub fn texture_size_3d(&mut self, sampler: u8, lod: &Val) -> Result<Val, String> {
        let lod = self.coerce(lod, &Ty::INT)?;
        let ty = Ty::Vec(Kind::Int, 3);
        let dst = self.alloc(&ty);
        self.emit(Op::TextureSize3D {
            dst: dst.lane(0),
            sampler,
            lod: lod.lane(0),
        });
        Ok(dst)
    }

    /// Unfiltered texel fetch from layer `layer` of the 2D array `sampler`.
    pub fn texel_fetch_2d_array(
        &mut self,
        sampler: u8,
        xyl: &Val,
        lod: &Val,
    ) -> Result<Val, String> {
        let xyl = self.coerce(xyl, &Ty::Vec(Kind::Int, 3))?;
        let xyl = self.contiguous(&xyl);
        let lod = self.coerce(lod, &Ty::INT)?;
        let dst = self.alloc(&Ty::vec(4));
        self.emit(Op::TexelFetch2DArray {
            dst: dst.lane(0),
            sampler,
            xyl: xyl.lane(0),
            lod: lod.lane(0),
        });
        Ok(dst)
    }

    /// Unfiltered texel fetch from the volume `sampler`.
    pub fn texel_fetch_3d(&mut self, sampler: u8, xyz: &Val, lod: &Val) -> Result<Val, String> {
        let xyz = self.coerce(xyz, &Ty::Vec(Kind::Int, 3))?;
        let xyz = self.contiguous(&xyz);
        let lod = self.coerce(lod, &Ty::INT)?;
        let dst = self.alloc(&Ty::vec(4));
        self.emit(Op::TexelFetch3D {
            dst: dst.lane(0),
            sampler,
            xyz: xyz.lane(0),
            lod: lod.lane(0),
        });
        Ok(dst)
    }

    // -- Helpers ----------------------------------------------------------------------------

    fn length(&mut self, v: &Val) -> Result<Val, String> {
        let d = self.dot(v, v)?;
        Ok(self.unary(&d, |dst, src| Op::Sqrt { dst, src }))
    }

    fn normalize(&mut self, v: &Val) -> Result<Val, String> {
        if v.ty == Ty::vec(3) {
            let src = self.contiguous(v).lane(0);
            let dst = self.alloc(&Ty::vec(3));
            self.emit(Op::Norm3 {
                dst: dst.lane(0),
                src,
            });
            return Ok(dst);
        }
        let d = self.dot(v, v)?;
        let eps = self.const_f32(1e-8);
        let d = self.zip(&d, &eps, |dst, a, b| Op::Max { dst, a, b })?;
        let len = self.unary(&d, |dst, src| Op::Sqrt { dst, src });
        self.arith(Arith::Div, v, &len)
    }

    fn cross(&mut self, a: &Val, b: &Val) -> Result<Val, String> {
        if a.ty != Ty::vec(3) || b.ty != Ty::vec(3) {
            return Err(err_cross_vec3());
        }
        let ab = self.contiguous(a).lane(0);
        let bb = self.contiguous(b).lane(0);
        let dst = self.alloc(&Ty::vec(3));
        self.emit(Op::Cross3 {
            dst: dst.lane(0),
            a: ab,
            b: bb,
        });
        Ok(dst)
    }

    /// `i - 2 * dot(n, i) * n`, fused into one `Reflect3` for two contiguous vec3s. The unfused
    /// chain keeps `dot3`'s `(n0*i0 + n1*i1) + n2*i2` order, so both forms are bit-identical.
    fn reflect(&mut self, i: &Val, n: &Val) -> Result<Val, String> {
        if i.ty == Ty::vec(3) && n.ty == Ty::vec(3) {
            if let (Some(ib), Some(nb)) = (i.base(), n.base()) {
                let dst = self.alloc(&Ty::vec(3));
                self.emit(Op::Reflect3 {
                    dst: dst.lane(0),
                    i: ib,
                    n: nb,
                });
                return Ok(dst);
            }
        }
        let d = self.dot(n, i)?;
        let two = self.const_f32(2.0);
        let s = self.arith(Arith::Mul, &two, &d)?;
        let sn = self.arith(Arith::Mul, &s, n)?;
        self.arith(Arith::Sub, i, &sn)
    }

    fn refract(&mut self, i: &Val, n: &Val, eta: &Val) -> Result<Val, String> {
        let (i_n, n_n, eta_n) = match (&i.ty, &n.ty, &eta.ty) {
            (Ty::Vec(Kind::Float, a), Ty::Vec(Kind::Float, b), Ty::Vec(Kind::Float, c)) => {
                (*a, *b, *c)
            }
            _ => return refract_generic(self, i, n, eta),
        };
        let nlanes = unified_lanes(n_n, i_n);
        if nlanes == 0 {
            return err_mismatch_float_lanes(n_n, i_n);
        }
        let dot3 = nlanes == 3
            && (if n_n == 3 { n.base() } else { None }).is_some()
            && (if i_n == 3 { i.base() } else { None }).is_some();
        let d = if dot3 {
            let r = alloc_lanes(self, 1);
            emit_bin(self, LowBin::Dot3, r, n.base().unwrap(), i.base().unwrap());
            r
        } else {
            let r0 = alloc_lanes(self, 1);
            let a0 = src_lane(Some(n), 0, n_n, 0, nlanes);
            let b0 = src_lane(Some(i), 0, i_n, 0, nlanes);
            emit_bin(self, LowBin::Mul, r0, a0, b0);
            let mut prev = r0;
            for l in 1..nlanes as usize {
                let r = alloc_lanes(self, 1);
                let a = src_lane(Some(n), 0, n_n, l, nlanes);
                let b = src_lane(Some(i), 0, i_n, l, nlanes);
                emit_muladd(self, r, a, b, prev);
                prev = r;
            }
            prev
        };
        let one = const_lane(self, 1.0);
        let zero = const_lane(self, 0.0);
        let d2 = alloc_lanes(self, 1);
        emit_bin(self, LowBin::Mul, d2, d, d);
        let s = alloc_lanes(self, 1);
        emit_bin(self, LowBin::Sub, s, one, d2);
        let eta2 = alloc_lanes(self, eta_n);
        emit_bin_src(
            self,
            LowBin::Mul,
            eta2,
            Some(eta),
            0,
            eta_n,
            Some(eta),
            0,
            eta_n,
            eta_n,
        );
        let e = alloc_lanes(self, eta_n);
        emit_bin_src(self, LowBin::Mul, e, None, eta2, eta_n, None, s, 1, eta_n);
        let k = alloc_lanes(self, eta_n);
        emit_bin_src(self, LowBin::Sub, k, None, one, 1, None, e, eta_n, eta_n);
        let sk = alloc_lanes(self, eta_n);
        emit_un_lanes(self, LowUn::Sqrt, sk, k, eta_n);
        let ed = alloc_lanes(self, eta_n);
        emit_bin_src(
            self,
            LowBin::Mul,
            ed,
            Some(eta),
            0,
            eta_n,
            None,
            d,
            1,
            eta_n,
        );
        let f = alloc_lanes(self, eta_n);
        emit_bin_src(
            self,
            LowBin::Add,
            f,
            None,
            ed,
            eta_n,
            None,
            sk,
            eta_n,
            eta_n,
        );
        let ei_n = unified_lanes(eta_n, i_n);
        if ei_n == 0 {
            return err_mismatch_float_lanes(eta_n, i_n);
        }
        let ei = alloc_lanes(self, ei_n);
        emit_bin_src(
            self,
            LowBin::Mul,
            ei,
            Some(eta),
            0,
            eta_n,
            Some(i),
            0,
            i_n,
            ei_n,
        );
        let fnv_n = unified_lanes(eta_n, n_n);
        if fnv_n == 0 {
            return err_mismatch_float_lanes(eta_n, n_n);
        }
        let fnv = alloc_lanes(self, fnv_n);
        emit_bin_src(
            self,
            LowBin::Mul,
            fnv,
            None,
            f,
            eta_n,
            Some(n),
            0,
            n_n,
            fnv_n,
        );
        let r_n = unified_lanes(ei_n, fnv_n);
        if r_n == 0 {
            return err_mismatch_float_lanes(ei_n, fnv_n);
        }
        let r = alloc_lanes(self, r_n);
        emit_bin_src(self, LowBin::Sub, r, None, ei, ei_n, None, fnv, fnv_n, r_n);
        let tir = alloc_lanes(self, eta_n);
        emit_bin_src(self, LowBin::Lt, tir, None, k, eta_n, None, zero, 1, eta_n);
        let out = alloc_lanes(self, r_n);
        emit_select_lanes(self, out, tir, eta_n, zero, 1, r, r_n, r_n);
        if r_n == 1 {
            return Ok(fresh_scalar(self, out));
        }
        join_float_result(self, out, r_n)
    }

    #[inline(never)]
    fn reduce_bool(&mut self, v: &Val, all: bool) -> Result<Val, String> {
        if v.ty.kind() != Kind::Bool {
            return Err(err_any_all_bool(&v.ty));
        }
        Ok(reduce_bool_impl(self, v, all))
    }

    fn outer_product(&mut self, c: &Val, r: &Val) -> Result<Val, String> {
        let (Ty::Vec(_, rows), Ty::Vec(_, cols)) = (&c.ty, &r.ty) else {
            return Err(err_outer_product_vectors());
        };
        let mut out = Vec::with_capacity(*cols as usize);
        for j in 0..*cols {
            let sel = ["x", "y", "z", "w"].get(j as usize).copied().unwrap_or("x");
            let rj = self.swizzle(r, sel)?;
            out.push(self.arith(Arith::Mul, c, &rj)?);
        }
        self.join(&Ty::mat(*cols, *rows), &out)
    }

    fn determinant(&mut self, m: &Val) -> Result<Val, String> {
        match &m.ty {
            Ty::Mat { cols: 2, rows: 2 } => {
                let regs = alloc_lanes(self, 3);
                let (a, b, c, d) = (m.lane(0), m.lane(2), m.lane(1), m.lane(3));
                emit_bin(self, LowBin::Mul, regs, a, d);
                emit_bin(self, LowBin::Mul, regs + 1, c, b);
                emit_bin(self, LowBin::Sub, regs + 2, regs, regs + 1);
                Ok(fresh_scalar(self, regs + 2))
            }
            Ty::Mat { cols: 3, rows: 3 } => {
                let (c0, c1, c2) = (
                    (m.lane(0), m.lane(1), m.lane(2)),
                    (m.lane(3), m.lane(4), m.lane(5)),
                    (m.lane(6), m.lane(7), m.lane(8)),
                );
                let a = contiguous3(self, c1.0, c1.1, c1.2);
                let b = contiguous3(self, c2.0, c2.1, c2.2);
                let x = alloc_lanes(self, 3);
                emit_bin(self, LowBin::Cross3, x, a, b);
                let contiguous =
                    c0.0.checked_add(1) == Some(c0.1) && c0.0.checked_add(2) == Some(c0.2);
                let dst = if contiguous {
                    let dst = alloc_lanes(self, 1);
                    emit_bin(self, LowBin::Dot3, dst, c0.0, x);
                    dst
                } else {
                    let r0 = alloc_lanes(self, 1);
                    emit_bin(self, LowBin::Mul, r0, c0.0, x);
                    let r1 = alloc_lanes(self, 1);
                    emit_muladd(self, r1, c0.1, x + 1, r0);
                    let r2 = alloc_lanes(self, 1);
                    emit_muladd(self, r2, c0.2, x + 2, r1);
                    r2
                };
                Ok(fresh_scalar(self, dst))
            }
            Ty::Mat { cols: 4, rows: 4 } => {
                let regs = alloc_lanes(self, 47);
                for (k, pair) in DET4_COEF.iter().enumerate() {
                    let p = regs + (k as u16) * 3;
                    let (a, b, c, d) = (
                        m.lane(pair[0] as usize),
                        m.lane(pair[1] as usize),
                        m.lane(pair[2] as usize),
                        m.lane(pair[3] as usize),
                    );
                    emit_bin(self, LowBin::Mul, p, a, b);
                    emit_bin(self, LowBin::Mul, p + 1, c, d);
                    emit_bin(self, LowBin::Sub, p + 2, p, p + 1);
                }
                let t = regs + 36;
                for i in 0..6u16 {
                    let s = regs + i * 3 + 2;
                    let c = regs + (6 + i) * 3 + 2;
                    emit_bin(self, LowBin::Mul, t + i, s, c);
                }
                let (a01, a23, a45, a2345) = (regs + 42, regs + 43, regs + 44, regs + 45);
                emit_bin(self, LowBin::Sub, a01, t, t + 1);
                emit_bin(self, LowBin::Add, a23, a01, t + 2);
                emit_bin(self, LowBin::Sub, a45, t + 3, t + 4);
                emit_bin(self, LowBin::Add, a2345, a23, a45);
                emit_bin(self, LowBin::Add, regs + 46, a2345, t + 5);
                Ok(fresh_scalar(self, regs + 46))
            }
            ty => err_determinant_result(ty),
        }
    }

    fn inverse(&mut self, m: &Val) -> Result<Val, String> {
        match &m.ty {
            Ty::Mat { cols: 2, rows: 2 } => {
                let det = alloc_lanes(self, 3);
                let (a, b, c, d) = (m.lane(0), m.lane(2), m.lane(1), m.lane(3));
                emit_bin(self, LowBin::Mul, det, a, d);
                emit_bin(self, LowBin::Mul, det + 1, c, b);
                emit_bin(self, LowBin::Sub, det + 2, det, det + 1);
                let nb = alloc_lanes(self, 1);
                emit_un(self, LowUn::Neg, nb, b);
                let nc = alloc_lanes(self, 1);
                emit_un(self, LowUn::Neg, nc, c);
                let out = alloc_lanes(self, 4);
                emit_bin(self, LowBin::Div, out, d, det + 2);
                emit_bin(self, LowBin::Div, out + 1, nc, det + 2);
                emit_bin(self, LowBin::Div, out + 2, nb, det + 2);
                emit_bin(self, LowBin::Div, out + 3, a, det + 2);
                mat2_result(self, out)
            }
            Ty::Mat { cols: 3, rows: 3 } => {
                let (c0, c1, c2) = (
                    (m.lane(0), m.lane(1), m.lane(2)),
                    (m.lane(3), m.lane(4), m.lane(5)),
                    (m.lane(6), m.lane(7), m.lane(8)),
                );
                let a = contiguous3(self, c1.0, c1.1, c1.2);
                let b = contiguous3(self, c2.0, c2.1, c2.2);
                let r0 = alloc_lanes(self, 3);
                emit_bin(self, LowBin::Cross3, r0, a, b);
                let a = contiguous3(self, c2.0, c2.1, c2.2);
                let b = contiguous3(self, c0.0, c0.1, c0.2);
                let r1 = alloc_lanes(self, 3);
                emit_bin(self, LowBin::Cross3, r1, a, b);
                let a = contiguous3(self, c0.0, c0.1, c0.2);
                let b = contiguous3(self, c1.0, c1.1, c1.2);
                let r2 = alloc_lanes(self, 3);
                emit_bin(self, LowBin::Cross3, r2, a, b);
                let contiguous =
                    c0.0.checked_add(1) == Some(c0.1) && c0.0.checked_add(2) == Some(c0.2);
                let det = if contiguous {
                    let dst = alloc_lanes(self, 1);
                    emit_bin(self, LowBin::Dot3, dst, c0.0, r0);
                    dst
                } else {
                    let prev = alloc_lanes(self, 1);
                    emit_bin(self, LowBin::Mul, prev, c0.0, r0);
                    let next = alloc_lanes(self, 1);
                    emit_muladd(self, next, c0.1, r0 + 1, prev);
                    let last = alloc_lanes(self, 1);
                    emit_muladd(self, last, c0.2, r0 + 2, next);
                    last
                };
                let out = alloc_lanes(self, 9);
                for l in 0..9usize {
                    let k = (l % 3) * 3 + l / 3;
                    let src = match k / 3 {
                        0 => r0 + (k % 3) as u16,
                        1 => r1 + (k % 3) as u16,
                        _ => r2 + (k % 3) as u16,
                    };
                    emit_bin(self, LowBin::Div, out + l as u16, src, det);
                }
                mat3_result(self, out)
            }
            Ty::Mat { cols: 4, rows: 4 } => self.inverse4(m),
            ty => err_inverse_result(ty),
        }
    }

    /// The adjugate over the determinant, with cofactor columns scaled by the sign pattern.
    #[inline(never)]
    fn inverse4(&mut self, m: &Val) -> Result<Val, String> {
        let coef = alloc_lanes(self, 54);
        for (i, pair) in INV4_COEF.iter().enumerate() {
            let p = coef + (i as u16) * 3;
            let (a, b, c, d) = (
                m.lane(pair[0] as usize),
                m.lane(pair[1] as usize),
                m.lane(pair[2] as usize),
                m.lane(pair[3] as usize),
            );
            emit_bin(self, LowBin::Mul, p, a, b);
            emit_bin(self, LowBin::Mul, p + 1, c, d);
            emit_bin(self, LowBin::Sub, p + 2, p, p + 1);
        }
        let one = const_lane(self, 1.0);
        let neg = const_lane(self, -1.0);
        let comb = alloc_lanes(self, 80);
        for (r, row) in INV4_COMBINE.iter().enumerate() {
            let base = comb + (r as u16) * 20;
            let (va, fa, vb, fb, vc, fc) = (row[0], row[1], row[2], row[3], row[4], row[5]);
            for l in 0..4usize {
                emit_bin(
                    self,
                    LowBin::Mul,
                    base + l as u16,
                    vec4_row_lane(m, va, l),
                    coef_fac_reg(coef, fa, l),
                );
            }
            for l in 0..4usize {
                emit_bin(
                    self,
                    LowBin::Mul,
                    base + 4 + l as u16,
                    vec4_row_lane(m, vb, l),
                    coef_fac_reg(coef, fb, l),
                );
            }
            for l in 0..4usize {
                let l = l as u16;
                emit_bin(self, LowBin::Sub, base + 8 + l, base + l, base + 4 + l);
            }
            for l in 0..4usize {
                emit_bin(
                    self,
                    LowBin::Mul,
                    base + 12 + l as u16,
                    vec4_row_lane(m, vc, l),
                    coef_fac_reg(coef, fc, l),
                );
            }
            for l in 0..4usize {
                let l = l as u16;
                emit_bin(
                    self,
                    LowBin::Add,
                    base + 16 + l,
                    base + 8 + l,
                    base + 12 + l,
                );
            }
        }
        let sm = alloc_lanes(self, 16);
        for i in 0..4u16 {
            let right = comb + i * 20 + 16;
            for l in 0..4u16 {
                let sign = if (i & 1) == 0 {
                    if (l & 1) == 0 {
                        one
                    } else {
                        neg
                    }
                } else if (l & 1) == 0 {
                    neg
                } else {
                    one
                };
                emit_bin(self, LowBin::Mul, sm + i * 4 + l, right + l, sign);
            }
        }
        let det = alloc_lanes(self, 4);
        emit_bin(self, LowBin::Mul, det, m.lane(0), sm);
        emit_muladd(self, det + 1, m.lane(1), sm + 4, det);
        emit_muladd(self, det + 2, m.lane(2), sm + 8, det + 1);
        emit_muladd(self, det + 3, m.lane(3), sm + 12, det + 2);
        inverse4_finish(self, sm, det + 3)
    }
}

#[derive(Clone, Copy)]
enum HalfUn {
    Abs,
    Log2,
    Floor,
    Exp2,
    Round,
    Neg,
    Sqrt,
    Log,
}

#[derive(Clone, Copy)]
enum HalfBin {
    Div,
    Sub,
    Mul,
    Add,
    Max,
    Min,
    Lt,
    Ge,
    Eq,
    Or,
    FloorMod,
    Atan2,
}

#[derive(Clone, Copy)]
enum HalfZip {
    Max,
    Min,
    FloorMod,
}

#[derive(Clone, Copy)]
enum HalfStep {
    Const(f32),
    Unary(HalfUn, u8),
    Binary(HalfBin, u8, u8),
    Select(u8, u8, u8),
    ConvertFloat(u8),
    Copy(u8),
    JoinTail(u8),
    Dot(u8, u8),
    Length(u8),
    Lane(u8, u8),
    HalfEncode(u8),
    HalfDecode(u8),
}

/// `half_encode` as a table: constants, then operands by result slot (`0` is the input).
const HALF_STEPS: &[HalfStep] = &[
    HalfStep::Const(0.0),
    HalfStep::Const(1.0),
    HalfStep::Unary(HalfUn::Abs, 0),
    HalfStep::Binary(HalfBin::Lt, 0, 1),
    HalfStep::Binary(HalfBin::Div, 2, 0),
    HalfStep::Binary(HalfBin::Lt, 5, 1),
    HalfStep::Binary(HalfBin::Or, 4, 6),
    HalfStep::Const(32768.0),
    HalfStep::Select(7, 8, 1),
    HalfStep::Unary(HalfUn::Log2, 3),
    HalfStep::Unary(HalfUn::Floor, 10),
    HalfStep::Const(-14.0),
    HalfStep::Binary(HalfBin::Max, 11, 12),
    HalfStep::Const(15.0),
    HalfStep::Binary(HalfBin::Min, 13, 14),
    HalfStep::Unary(HalfUn::Exp2, 15),
    HalfStep::Binary(HalfBin::Div, 3, 16),
    HalfStep::Binary(HalfBin::Sub, 17, 2),
    HalfStep::Const(1024.0),
    HalfStep::Binary(HalfBin::Mul, 18, 19),
    HalfStep::Unary(HalfUn::Round, 20),
    HalfStep::Const(15.0),
    HalfStep::Binary(HalfBin::Add, 15, 22),
    HalfStep::Binary(HalfBin::Mul, 23, 19),
    HalfStep::Binary(HalfBin::Add, 24, 21),
    HalfStep::Const(16777216.0),
    HalfStep::Binary(HalfBin::Mul, 3, 26),
    HalfStep::Unary(HalfUn::Round, 27),
    HalfStep::Const(6.103_515_6e-5),
    HalfStep::Binary(HalfBin::Lt, 3, 29),
    HalfStep::Select(30, 28, 25),
    HalfStep::Const(31744.0),
    HalfStep::Binary(HalfBin::Min, 31, 32),
    HalfStep::Binary(HalfBin::Add, 33, 9),
];

/// `half_decode` as a table over the input in slot 0.
const HALF_DECODE_STEPS: &[HalfStep] = &[
    HalfStep::Const(1.0),
    HalfStep::Const(32768.0),
    HalfStep::Binary(HalfBin::Ge, 0, 2),
    HalfStep::Binary(HalfBin::FloorMod, 0, 2),
    HalfStep::Const(1024.0),
    HalfStep::Binary(HalfBin::Div, 4, 5),
    HalfStep::Unary(HalfUn::Floor, 6),
    HalfStep::Binary(HalfBin::FloorMod, 4, 5),
    HalfStep::Binary(HalfBin::Div, 8, 5),
    HalfStep::Const(15.0),
    HalfStep::Binary(HalfBin::Sub, 7, 10),
    HalfStep::Unary(HalfUn::Exp2, 11),
    HalfStep::Binary(HalfBin::Add, 1, 9),
    HalfStep::Binary(HalfBin::Mul, 13, 12),
    HalfStep::Const(6.103_515_6e-5),
    HalfStep::Binary(HalfBin::Mul, 9, 15),
    HalfStep::Binary(HalfBin::Lt, 7, 1),
    HalfStep::Select(17, 16, 14),
    HalfStep::Const(31.0),
    HalfStep::Binary(HalfBin::Ge, 7, 19),
    HalfStep::Const(f32::INFINITY),
    HalfStep::Select(20, 21, 18),
    HalfStep::Unary(HalfUn::Neg, 22),
    HalfStep::Select(3, 23, 22),
];

/// `unpackSnorm4x8` as a table: four sign-extended base-256 digits joined at the end.
const UNPACK_4X8_SNORM_STEPS: &[HalfStep] = &[
    HalfStep::ConvertFloat(0),
    HalfStep::Const(256.0),
    HalfStep::Binary(HalfBin::FloorMod, 1, 2),
    HalfStep::Const(128.0),
    HalfStep::Const(256.0),
    HalfStep::Binary(HalfBin::Sub, 3, 5),
    HalfStep::Binary(HalfBin::Ge, 3, 4),
    HalfStep::Select(7, 6, 3),
    HalfStep::Const(127.0),
    HalfStep::Binary(HalfBin::Div, 8, 9),
    HalfStep::Const(-1.0),
    HalfStep::Const(1.0),
    HalfStep::Binary(HalfBin::Max, 10, 11),
    HalfStep::Binary(HalfBin::Min, 13, 12),
    HalfStep::Binary(HalfBin::Div, 1, 2),
    HalfStep::Unary(HalfUn::Floor, 15),
    HalfStep::Binary(HalfBin::FloorMod, 16, 2),
    HalfStep::Const(128.0),
    HalfStep::Const(256.0),
    HalfStep::Binary(HalfBin::Sub, 17, 19),
    HalfStep::Binary(HalfBin::Ge, 17, 18),
    HalfStep::Select(21, 20, 17),
    HalfStep::Const(127.0),
    HalfStep::Binary(HalfBin::Div, 22, 23),
    HalfStep::Const(-1.0),
    HalfStep::Const(1.0),
    HalfStep::Binary(HalfBin::Max, 24, 25),
    HalfStep::Binary(HalfBin::Min, 27, 26),
    HalfStep::Binary(HalfBin::Div, 16, 2),
    HalfStep::Unary(HalfUn::Floor, 29),
    HalfStep::Binary(HalfBin::FloorMod, 30, 2),
    HalfStep::Const(128.0),
    HalfStep::Const(256.0),
    HalfStep::Binary(HalfBin::Sub, 31, 33),
    HalfStep::Binary(HalfBin::Ge, 31, 32),
    HalfStep::Select(35, 34, 31),
    HalfStep::Const(127.0),
    HalfStep::Binary(HalfBin::Div, 36, 37),
    HalfStep::Const(-1.0),
    HalfStep::Const(1.0),
    HalfStep::Binary(HalfBin::Max, 38, 39),
    HalfStep::Binary(HalfBin::Min, 41, 40),
    HalfStep::Binary(HalfBin::Div, 30, 2),
    HalfStep::Unary(HalfUn::Floor, 43),
    HalfStep::Binary(HalfBin::FloorMod, 44, 2),
    HalfStep::Const(128.0),
    HalfStep::Const(256.0),
    HalfStep::Binary(HalfBin::Sub, 45, 47),
    HalfStep::Binary(HalfBin::Ge, 45, 46),
    HalfStep::Select(49, 48, 45),
    HalfStep::Const(127.0),
    HalfStep::Binary(HalfBin::Div, 50, 51),
    HalfStep::Const(-1.0),
    HalfStep::Const(1.0),
    HalfStep::Binary(HalfBin::Max, 52, 53),
    HalfStep::Binary(HalfBin::Min, 55, 54),
    HalfStep::Binary(HalfBin::Div, 44, 2),
    HalfStep::Unary(HalfUn::Floor, 57),
    HalfStep::Copy(14),
    HalfStep::Copy(28),
    HalfStep::Copy(42),
    HalfStep::Copy(56),
    HalfStep::JoinTail(4),
];

/// `grad_lod` inputs are `w, h, du_dx, dv_dx, du_dy, dv_dy`.
const GRAD_LOD_STEPS: &[HalfStep] = &[
    HalfStep::Binary(HalfBin::Mul, 2, 0),
    HalfStep::Binary(HalfBin::Mul, 3, 1),
    HalfStep::Binary(HalfBin::Mul, 4, 0),
    HalfStep::Binary(HalfBin::Mul, 5, 1),
    HalfStep::Binary(HalfBin::Mul, 6, 6),
    HalfStep::Binary(HalfBin::Mul, 7, 7),
    HalfStep::Binary(HalfBin::Add, 10, 11),
    HalfStep::Binary(HalfBin::Mul, 8, 8),
    HalfStep::Binary(HalfBin::Mul, 9, 9),
    HalfStep::Binary(HalfBin::Add, 13, 14),
    HalfStep::Binary(HalfBin::Max, 12, 15),
    HalfStep::Const(1e-30),
    HalfStep::Binary(HalfBin::Max, 16, 17),
    HalfStep::Unary(HalfUn::Log2, 18),
    HalfStep::Const(0.5),
    HalfStep::Binary(HalfBin::Mul, 19, 20),
];

const RADIANS_STEPS: &[HalfStep] = &[
    HalfStep::Const(std::f32::consts::PI / 180.0),
    HalfStep::Binary(HalfBin::Mul, 0, 1),
];

const DEGREES_STEPS: &[HalfStep] = &[
    HalfStep::Const(180.0 / std::f32::consts::PI),
    HalfStep::Binary(HalfBin::Mul, 0, 1),
];

const ASINH_STEPS: &[HalfStep] = &[
    HalfStep::Binary(HalfBin::Mul, 0, 0),
    HalfStep::Const(1.0),
    HalfStep::Binary(HalfBin::Add, 1, 2),
    HalfStep::Unary(HalfUn::Sqrt, 3),
    HalfStep::Binary(HalfBin::Add, 0, 4),
    HalfStep::Unary(HalfUn::Log, 5),
];

const ACOSH_STEPS: &[HalfStep] = &[
    HalfStep::Binary(HalfBin::Mul, 0, 0),
    HalfStep::Const(1.0),
    HalfStep::Binary(HalfBin::Sub, 1, 2),
    HalfStep::Unary(HalfUn::Sqrt, 3),
    HalfStep::Binary(HalfBin::Add, 0, 4),
    HalfStep::Unary(HalfUn::Log, 5),
];

const ATANH_STEPS: &[HalfStep] = &[
    HalfStep::Const(1.0),
    HalfStep::Binary(HalfBin::Add, 1, 0),
    HalfStep::Binary(HalfBin::Sub, 1, 0),
    HalfStep::Binary(HalfBin::Div, 2, 3),
    HalfStep::Unary(HalfUn::Log, 4),
    HalfStep::Const(0.5),
    HalfStep::Binary(HalfBin::Mul, 6, 5),
];

const ATAN_STEPS: &[HalfStep] = &[HalfStep::Const(1.0), HalfStep::Binary(HalfBin::Atan2, 0, 1)];

const LDEXP_STEPS: &[HalfStep] = &[
    HalfStep::ConvertFloat(1),
    HalfStep::Unary(HalfUn::Exp2, 2),
    HalfStep::Binary(HalfBin::Mul, 0, 3),
];

const CLAMP_STEPS: &[HalfStep] = &[
    HalfStep::Binary(HalfBin::Max, 0, 1),
    HalfStep::Binary(HalfBin::Min, 3, 2),
];

const MIX_STEPS: &[HalfStep] = &[
    HalfStep::Binary(HalfBin::Sub, 1, 0),
    HalfStep::Binary(HalfBin::Mul, 3, 2),
    HalfStep::Binary(HalfBin::Add, 0, 4),
];

const STEP_STEPS: &[HalfStep] = &[
    HalfStep::Binary(HalfBin::Ge, 1, 0),
    HalfStep::ConvertFloat(2),
];

const ISINF_STEPS: &[HalfStep] = &[
    HalfStep::Unary(HalfUn::Abs, 0),
    HalfStep::Const(f32::INFINITY),
    HalfStep::Binary(HalfBin::Eq, 1, 2),
];

const DISTANCE_STEPS: &[HalfStep] = &[HalfStep::Binary(HalfBin::Sub, 0, 1), HalfStep::Length(2)];

const FACEFORWARD_STEPS: &[HalfStep] = &[
    HalfStep::Dot(2, 1),
    HalfStep::Const(0.0),
    HalfStep::Binary(HalfBin::Lt, 3, 4),
    HalfStep::Unary(HalfUn::Neg, 0),
    HalfStep::Select(5, 0, 6),
];

const PACK_HALF2X16_STEPS: &[HalfStep] = &[
    HalfStep::Lane(0, 0),
    HalfStep::HalfEncode(1),
    HalfStep::Lane(0, 1),
    HalfStep::HalfEncode(3),
    HalfStep::Const(65536.0),
    HalfStep::Binary(HalfBin::Mul, 4, 5),
    HalfStep::Binary(HalfBin::Add, 2, 6),
];

const UNPACK_HALF2X16_STEPS: &[HalfStep] = &[
    HalfStep::ConvertFloat(0),
    HalfStep::Const(65536.0),
    HalfStep::Binary(HalfBin::FloorMod, 1, 2),
    HalfStep::Binary(HalfBin::Div, 1, 2),
    HalfStep::Unary(HalfUn::Floor, 4),
    HalfStep::HalfDecode(3),
    HalfStep::HalfDecode(5),
    HalfStep::Copy(6),
    HalfStep::Copy(7),
    HalfStep::JoinTail(2),
];

/// `smoothstep(e0, e1, x)` inputs in slot order; the fused scalar form stays separate.
const SMOOTHSTEP_STEPS: &[HalfStep] = &[
    HalfStep::Binary(HalfBin::Sub, 2, 0),
    HalfStep::Binary(HalfBin::Sub, 1, 0),
    HalfStep::Binary(HalfBin::Div, 3, 4),
    HalfStep::Const(0.0),
    HalfStep::Const(1.0),
    HalfStep::Binary(HalfBin::Max, 5, 6),
    HalfStep::Binary(HalfBin::Min, 8, 7),
    HalfStep::Const(2.0),
    HalfStep::Const(3.0),
    HalfStep::Binary(HalfBin::Mul, 9, 9),
    HalfStep::Binary(HalfBin::Mul, 10, 9),
    HalfStep::Binary(HalfBin::Sub, 11, 13),
    HalfStep::Binary(HalfBin::Mul, 12, 14),
];

fn half_un_op(op: HalfUn) -> fn(u16, u16) -> Op {
    match op {
        HalfUn::Abs => |dst, src| Op::Abs { dst, src },
        HalfUn::Log2 => |dst, src| Op::Log2 { dst, src },
        HalfUn::Floor => |dst, src| Op::Floor { dst, src },
        HalfUn::Exp2 => |dst, src| Op::Exp2 { dst, src },
        HalfUn::Round => |dst, src| Op::Round { dst, src },
        HalfUn::Neg => |dst, src| Op::Neg { dst, src },
        HalfUn::Sqrt => |dst, src| Op::Sqrt { dst, src },
        HalfUn::Log => |dst, src| Op::Log { dst, src },
    }
}

fn half_zip_op(op: HalfZip) -> fn(u16, u16, u16) -> Op {
    match op {
        HalfZip::Max => |dst, a, b| Op::Max { dst, a, b },
        HalfZip::Min => |dst, a, b| Op::Min { dst, a, b },
        HalfZip::FloorMod => |dst, a, b| Op::FloorMod { dst, a, b },
    }
}

#[inline(never)]
fn half_push_const(b: &mut Builder, slots: &mut Vec<Val>, bits: u32) {
    slots.push(b.const_f32(f32::from_bits(bits)));
}

#[inline(never)]
fn half_push_unary(b: &mut Builder, slots: &mut Vec<Val>, op: HalfUn, src: u8) {
    let v = b.unary(&slots[src as usize], half_un_op(op));
    slots.push(v);
}

#[inline(never)]
fn half_push_arith(b: &mut Builder, slots: &mut Vec<Val>, arith: Arith, a: u8, c: u8) {
    let v = b
        .arith(arith, &slots[a as usize], &slots[c as usize])
        .unwrap();
    slots.push(v);
}

#[inline(never)]
fn half_push_zip_fn(
    b: &mut Builder,
    slots: &mut Vec<Val>,
    op: fn(u16, u16, u16) -> Op,
    a: u8,
    c: u8,
) {
    let v = b.zip(&slots[a as usize], &slots[c as usize], op).unwrap();
    slots.push(v);
}

#[inline(never)]
fn half_push_cmp(b: &mut Builder, slots: &mut Vec<Val>, cmp: Cmp, a: u8, c: u8) {
    let v = b
        .compare(cmp, &slots[a as usize], &slots[c as usize])
        .unwrap();
    slots.push(v);
}

#[inline(never)]
fn half_push_or(b: &mut Builder, slots: &mut Vec<Val>, a: u8, c: u8) {
    let v = b.or(&slots[a as usize], &slots[c as usize]).unwrap();
    slots.push(v);
}

#[inline(never)]
fn half_push_and(b: &mut Builder, slots: &mut Vec<Val>, a: u8, c: u8) {
    let v = b.and(&slots[a as usize], &slots[c as usize]).unwrap();
    slots.push(v);
}

#[inline(never)]
fn half_push_swizzle(b: &mut Builder, slots: &mut Vec<Val>, v: &Val, sel: &str) {
    let x = b.swizzle(v, sel).unwrap();
    slots.push(x);
}

#[inline(never)]
fn half_push_select(b: &mut Builder, slots: &mut Vec<Val>, cond: u8, t: u8, f: u8) {
    let v = b
        .select(
            &slots[cond as usize],
            &slots[t as usize],
            &slots[f as usize],
        )
        .unwrap();
    slots.push(v);
}

#[inline(never)]
fn half_push_convert(b: &mut Builder, slots: &mut Vec<Val>, src: u8) {
    let v = b.convert(&slots[src as usize], Kind::Float);
    slots.push(v);
}

#[inline(never)]
fn half_push_copy(slots: &mut Vec<Val>, src: u8) {
    let v = slots[src as usize].clone();
    slots.push(v);
}

static VEC2: Ty = Ty::vec(2);
static VEC4: Ty = Ty::vec(4);

#[inline(never)]
fn half_push_join_tail(b: &mut Builder, slots: &mut Vec<Val>, n: u8) {
    let len = slots.len();
    let ty = if n == 2 { &VEC2 } else { &VEC4 };
    let v = b.join(ty, &slots[len - n as usize..]).unwrap();
    slots.push(v);
}

#[inline(never)]
fn half_push_lane(b: &mut Builder, slots: &mut Vec<Val>, src: u8, lane: u8) {
    let v = b.scalar_at(slots[src as usize].lane(lane as usize));
    slots.push(v);
}

#[inline(never)]
fn half_push_encode(b: &mut Builder, slots: &mut Vec<Val>, src: u8) {
    let v = b.half_encode(&slots[src as usize]).unwrap();
    slots.push(v);
}

#[inline(never)]
fn half_push_decode(b: &mut Builder, slots: &mut Vec<Val>, src: u8) {
    let v = b.half_decode(&slots[src as usize]).unwrap();
    slots.push(v);
}

#[inline(never)]
fn half_push_dot(b: &mut Builder, slots: &mut Vec<Val>, a: u8, c: u8) {
    let v = b.dot(&slots[a as usize], &slots[c as usize]).unwrap();
    slots.push(v);
}

#[inline(never)]
fn half_push_length(b: &mut Builder, slots: &mut Vec<Val>, src: u8) {
    let v = b.length(&slots[src as usize]).unwrap();
    slots.push(v);
}

#[inline(never)]
fn eval_half_steps(b: &mut Builder, slots: &mut Vec<Val>, steps: &[HalfStep]) {
    for step in steps {
        core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
        match *step {
            HalfStep::Const(v) => half_push_const(b, slots, v.to_bits()),
            HalfStep::Unary(op, src) => half_push_unary(b, slots, op, src),
            HalfStep::Binary(op, a, c) => match op {
                HalfBin::Div => half_push_arith(b, slots, Arith::Div, a, c),
                HalfBin::Sub => half_push_arith(b, slots, Arith::Sub, a, c),
                HalfBin::Mul => half_push_arith(b, slots, Arith::Mul, a, c),
                HalfBin::Add => half_push_arith(b, slots, Arith::Add, a, c),
                HalfBin::Max => half_push_zip_fn(b, slots, half_zip_op(HalfZip::Max), a, c),
                HalfBin::Min => half_push_zip_fn(b, slots, half_zip_op(HalfZip::Min), a, c),
                HalfBin::FloorMod => {
                    half_push_zip_fn(b, slots, half_zip_op(HalfZip::FloorMod), a, c)
                }
                HalfBin::Atan2 => {
                    half_push_zip_fn(b, slots, |dst, y, x| Op::Atan2 { dst, y, x }, a, c)
                }
                HalfBin::Lt => half_push_cmp(b, slots, Cmp::Lt, a, c),
                HalfBin::Ge => half_push_cmp(b, slots, Cmp::Ge, a, c),
                HalfBin::Eq => half_push_cmp(b, slots, Cmp::Eq, a, c),
                HalfBin::Or => half_push_or(b, slots, a, c),
            },
            HalfStep::Select(cond, t, f) => half_push_select(b, slots, cond, t, f),
            HalfStep::ConvertFloat(src) => half_push_convert(b, slots, src),
            HalfStep::Copy(src) => half_push_copy(slots, src),
            HalfStep::JoinTail(n) => half_push_join_tail(b, slots, n),
            HalfStep::Dot(a, c) => half_push_dot(b, slots, a, c),
            HalfStep::Length(src) => half_push_length(b, slots, src),
            HalfStep::Lane(src, lane) => half_push_lane(b, slots, src, lane),
            HalfStep::HalfEncode(src) => half_push_encode(b, slots, src),
            HalfStep::HalfDecode(src) => half_push_decode(b, slots, src),
        }
    }
}

#[inline(never)]
fn half_eval(b: &mut Builder, x: &Val, steps: &[HalfStep]) -> Val {
    let mut slots: Vec<Val> = Vec::with_capacity(steps.len() + 1);
    slots.push(x.clone());
    eval_half_steps(b, &mut slots, steps);
    slots.pop().expect("builtin steps")
}

#[inline(never)]
fn eval_program2(b: &mut Builder, a: &Val, c: &Val, steps: &[HalfStep]) -> Val {
    let mut slots: Vec<Val> = Vec::with_capacity(steps.len() + 2);
    slots.push(a.clone());
    slots.push(c.clone());
    eval_half_steps(b, &mut slots, steps);
    slots.pop().expect("builtin steps")
}

#[inline(never)]
fn eval_program3(b: &mut Builder, a: &Val, c: &Val, d: &Val, steps: &[HalfStep]) -> Val {
    let mut slots: Vec<Val> = Vec::with_capacity(steps.len() + 3);
    slots.push(a.clone());
    slots.push(c.clone());
    slots.push(d.clone());
    eval_half_steps(b, &mut slots, steps);
    slots.pop().expect("builtin steps")
}

#[inline(never)]
fn unpack_4x8_snorm_steps(b: &mut Builder, u: &Val) -> Val {
    let mut slots: Vec<Val> = Vec::with_capacity(UNPACK_4X8_SNORM_STEPS.len() + 1);
    slots.push(u.clone());
    eval_half_steps(b, &mut slots, UNPACK_4X8_SNORM_STEPS);
    slots.pop().expect("unpackSnorm4x8 steps")
}

#[inline(never)]
fn grad_lod_steps(
    b: &mut Builder,
    w: u16,
    h: u16,
    du_dx: u16,
    dv_dx: u16,
    du_dy: u16,
    dv_dy: u16,
) -> Val {
    let mut slots: Vec<Val> = Vec::with_capacity(GRAD_LOD_STEPS.len() + 6);
    slots.push(b.scalar_at(w));
    slots.push(b.scalar_at(h));
    slots.push(b.scalar_at(du_dx));
    slots.push(b.scalar_at(dv_dx));
    slots.push(b.scalar_at(du_dy));
    slots.push(b.scalar_at(dv_dy));
    eval_half_steps(b, &mut slots, GRAD_LOD_STEPS);
    slots.pop().expect("grad_lod steps")
}

#[inline(never)]
fn keeps_int_builtin(name: &str) -> bool {
    matches!(
        name,
        "abs"
            | "sign"
            | "min"
            | "max"
            | "clamp"
            | "bitCount"
            | "findLSB"
            | "findMSB"
            | "bitfieldReverse"
    )
}

#[inline(never)]
fn builtin_unary(b: &mut Builder, v: &Val, op: fn(u16, u16) -> Op) -> Result<Val, String> {
    Ok(b.unary(v, op))
}

#[inline(never)]
fn builtin_zip(
    b: &mut Builder,
    a: &Val,
    c: &Val,
    op: fn(u16, u16, u16) -> Op,
) -> Result<Val, String> {
    b.zip(a, c, op)
}

#[inline(never)]
fn builtin_compare(b: &mut Builder, cmp: Cmp, a: &Val, c: &Val) -> Result<Val, String> {
    b.compare(cmp, a, c)
}

#[inline(never)]
fn builtin_select(b: &mut Builder, cond: &Val, t: &Val, f: &Val) -> Result<Val, String> {
    b.select(cond, t, f)
}

#[inline(never)]
fn builtin_dot(b: &mut Builder, a: &Val, c: &Val) -> Result<Val, String> {
    b.dot(a, c)
}

#[inline(never)]
fn pack_half2x16_steps(b: &mut Builder, v: &Val) -> Result<Val, String> {
    let mut slots: Vec<Val> = Vec::with_capacity(PACK_HALF2X16_STEPS.len() + 1);
    slots.push(b.coerce(v, &VEC2)?);
    eval_half_steps(b, &mut slots, PACK_HALF2X16_STEPS);
    Ok(slots.pop().expect("packHalf2x16 steps").retyped(Ty::INT))
}

#[inline(never)]
fn const_value_bits(b: &Builder, v: &Val) -> Option<u32> {
    b.const_value(v).map(f32::to_bits)
}

#[inline(never)]
fn const_value_pair(b: &Builder, e0: &Val, e1: &Val) -> Option<(u32, u32)> {
    let hi = const_value_bits(b, e1)?;
    let lo = const_value_bits(b, e0)?;
    Some((hi, lo))
}

#[inline(never)]
fn const_value_diff(b: &Builder, e0: &Val, e1: &Val) -> Option<f32> {
    let (hi, lo) = const_value_pair(b, e0, e1)?;
    Some(f32::from_bits(hi) - f32::from_bits(lo))
}

#[inline(never)]
fn reduce_bool_impl(b: &mut Builder, v: &Val, all: bool) -> Val {
    let n = v.ty.lanes();
    let mut slots: Vec<Val> = Vec::with_capacity(n);
    half_push_swizzle(b, &mut slots, v, "x");
    let mut acc = 0u8;
    for sel in ["y", "z", "w"].iter().take(n.saturating_sub(1)) {
        let c = slots.len() as u8;
        half_push_swizzle(b, &mut slots, v, sel);
        let next = slots.len() as u8;
        if all {
            half_push_and(b, &mut slots, acc, c);
        } else {
            half_push_or(b, &mut slots, acc, c);
        }
        acc = next;
    }
    slots.pop().expect("reduce_bool steps")
}

#[inline(never)]
fn builtin_smoothstep(b: &mut Builder, e0: &Val, e1: &Val, x: &Val) -> Result<Val, String> {
    if let Some(v) = builtin_fused_smoothstep(b, e0, e1, x) {
        return Ok(v);
    }
    Ok(eval_program3(b, e0, e1, x, SMOOTHSTEP_STEPS))
}

/// One fused `Smoothstep` for scalar compile-time edges, with the denominator folded to the
/// reciprocal the optimizer would compute: `reduce_uniform_divs` rewrites `Div` by a constant
/// into a multiply by `1 / den`, so the fused op must do the same to stay bit-identical.
#[inline(never)]
fn builtin_fused_smoothstep(b: &mut Builder, e0: &Val, e1: &Val, x: &Val) -> Option<Val> {
    if !x.ty.is_scalar() || !e0.ty.is_scalar() || !e1.ty.is_scalar() {
        return None;
    }
    fused_smoothstep_scalar(b, e0, e1, x)
}

#[inline(never)]
fn fused_smoothstep_scalar(b: &mut Builder, e0: &Val, e1: &Val, x: &Val) -> Option<Val> {
    let den = const_value_diff(b, e0, e1)?;
    let inv = b.const_f32(1.0 / den).lane(0);
    let e0 = e0.lane(0);
    let dst = b.alloc(&Ty::FLOAT);
    b.emit(Op::Smoothstep {
        dst: dst.lane(0),
        x: x.lane(0),
        e0,
        e1: inv,
        count: 1,
        flags: 0b1111,
    });
    Some(dst)
}

/// Cofactor product operands as entry indices (`col * 4 + row`).
const INV4_COEF: [[u8; 4]; 18] = [
    [10, 15, 14, 11],
    [6, 15, 14, 7],
    [6, 11, 10, 7],
    [9, 15, 13, 11],
    [5, 15, 13, 7],
    [5, 11, 9, 7],
    [9, 14, 13, 10],
    [5, 14, 13, 6],
    [5, 10, 9, 6],
    [8, 15, 12, 11],
    [4, 15, 12, 7],
    [4, 11, 8, 7],
    [8, 14, 12, 10],
    [4, 14, 12, 6],
    [4, 10, 8, 6],
    [8, 13, 12, 9],
    [4, 13, 12, 5],
    [4, 9, 8, 5],
];

/// Each cofactor column: the duplicated first coef plus the other three.
const INV4_FAC: [[u8; 4]; 6] = [
    [0, 0, 1, 2],
    [3, 3, 4, 5],
    [6, 6, 7, 8],
    [9, 9, 10, 11],
    [12, 12, 13, 14],
    [15, 15, 16, 17],
];

/// `(vec_a, fac_a, vec_b, fac_b, vec_c, fac_c)` for each inverse column.
const INV4_COMBINE: [[u8; 6]; 4] = [
    [1, 0, 2, 1, 3, 2],
    [0, 0, 2, 3, 3, 4],
    [0, 1, 1, 3, 3, 5],
    [0, 2, 1, 4, 2, 5],
];

#[cold]
#[inline(never)]
fn err_builtin_arity(name: &str, arity: &std::ops::RangeInclusive<usize>, found: usize) -> String {
    format!(
        "{name}() takes {} argument(s), found {found}",
        fmt_arity(arity)
    )
}

#[cold]
#[inline(never)]
fn err_exact_arg_count(name: &str, count: usize, found: usize) -> String {
    format!("{name}() takes {count} argument(s), found {found}")
}

#[cold]
#[inline(never)]
fn err_no_builtin_lowering(name: &str) -> String {
    format!("builtin {name} has no lowering")
}

#[cold]
#[inline(never)]
fn err_matrix_comp_mult() -> String {
    "matrixCompMult needs two matrices".into()
}

#[cold]
#[inline(never)]
fn err_bit_un_int(name: &str, ty: &Ty) -> String {
    format!("{name}() needs an integer, found {ty}")
}

#[cold]
#[inline(never)]
fn err_bitfield_extract_int(ty: &Ty) -> String {
    format!("bitfieldExtract() needs an integer, found {ty}")
}

#[cold]
#[inline(never)]
fn err_bitfield_extract_scalars() -> String {
    "bitfieldExtract() needs scalar offset and bits arguments".into()
}

#[cold]
#[inline(never)]
fn err_bitfield_insert_ints(base: &Ty, insert: &Ty) -> String {
    format!("bitfieldInsert() needs integers, found {base} and {insert}")
}

#[cold]
#[inline(never)]
fn err_bitfield_insert_mismatch(base: &Ty, insert: &Ty) -> String {
    format!("bitfieldInsert() needs matching types, found {base} and {insert}")
}

#[cold]
#[inline(never)]
fn err_bitfield_insert_scalars() -> String {
    "bitfieldInsert() needs scalar offset and bits arguments".into()
}

#[cold]
#[inline(never)]
fn err_any_all_bool(ty: &Ty) -> String {
    format!("any/all need a bool vector, found {ty}")
}

#[cold]
#[inline(never)]
fn err_outer_product_vectors() -> String {
    "outerProduct needs two vectors".into()
}

#[cold]
#[inline(never)]
fn err_texture_arity(name: &str, found: usize) -> String {
    format!("{name}() takes 1 or 2 argument(s), found {found}")
}

#[cold]
#[inline(never)]
fn err_texture_sampler_type(name: &str) -> String {
    format!("{name}() cannot be used with this sampler type")
}

#[cold]
#[inline(never)]
fn err_projective_coords(kind: &str, ty: &Ty) -> String {
    format!("projective {kind} coordinates need vec3 or vec4, found {ty}")
}

#[cold]
#[inline(never)]
fn err_cross_vec3() -> String {
    "cross needs two vec3".into()
}

#[cold]
#[inline(never)]
fn err_determinant_ty(ty: &Ty) -> String {
    format!("determinant is supported for mat2, mat3 and mat4, found {ty}")
}

#[cold]
#[inline(never)]
fn err_inverse_ty(ty: &Ty) -> String {
    format!("inverse is supported for mat2, mat3 and mat4, found {ty}")
}

/// Accepted argument counts per builtin.
fn builtin_arity(name: &str) -> Option<std::ops::RangeInclusive<usize>> {
    Some(match name {
        "radians" | "degrees" | "sin" | "cos" | "tan" | "asin" | "acos" | "sinh" | "cosh"
        | "tanh" | "asinh" | "acosh" | "atanh" | "sqrt" | "inversesqrt" | "exp" | "exp2"
        | "log" | "log2" | "abs" | "sign" | "floor" | "trunc" | "round" | "roundEven" | "ceil"
        | "fract" | "isnan" | "isinf" | "floatBitsToInt" | "intBitsToFloat" | "floatBitsToUint"
        | "uintBitsToFloat" | "length" | "normalize" | "any" | "all" | "not" | "transpose"
        | "determinant" | "inverse" | "dFdx" | "dFdy" | "fwidth" | "packUnorm2x16"
        | "unpackUnorm2x16" | "packSnorm2x16" | "unpackSnorm2x16" | "packUnorm4x8"
        | "unpackUnorm4x8" | "packHalf2x16" | "unpackHalf2x16" | "packSnorm4x8"
        | "unpackSnorm4x8" | "bitCount" | "findLSB" | "findMSB" | "bitfieldReverse" => 1..=1,
        "atan" => 1..=2,
        "pow" | "mod" | "min" | "max" | "step" | "dot" | "distance" | "cross" | "reflect"
        | "lessThan" | "lessThanEqual" | "greaterThan" | "greaterThanEqual" | "equal"
        | "notEqual" | "matrixCompMult" | "outerProduct" | "ldexp" => 2..=2,
        "clamp" | "mix" | "smoothstep" | "refract" | "faceforward" | "bitfieldExtract" => 3..=3,
        "bitfieldInsert" => 4..=4,
        _ => return None,
    })
}

/// True for builtin function names a shader may not redeclare.
pub(crate) fn is_builtin_function(name: &str) -> bool {
    builtin_arity(name).is_some()
        || matches!(
            name,
            "texture"
                | "textureLod"
                | "textureGrad"
                | "textureProj"
                | "textureProjLod"
                | "textureProjGrad"
                | "textureOffset"
                | "textureLodOffset"
                | "textureGradOffset"
                | "textureProjOffset"
                | "textureProjLodOffset"
                | "textureProjGradOffset"
                | "textureSize"
                | "texelFetch"
                | "texelFetchOffset"
                | "texture2D"
                | "texture2DProj"
                | "texture2DLod"
                | "texture2DProjLod"
                | "textureCube"
                | "textureCubeLod"
                | "modf"
                | "frexp"
        )
}

fn fmt_arity(r: &std::ops::RangeInclusive<usize>) -> String {
    if r.start() == r.end() {
        r.start().to_string()
    } else {
        format!("{} or {}", r.start(), r.end())
    }
}

#[cfg(test)]
mod tests {
    use crate::math::Lane16;
    use crate::shader::glsl::compile_stage;
    use crate::shader::ir::{GlApi, NullSampler, Op, ShaderStage, MAX_MRT_OUTPUTS};
    use crate::shader::opt::optimize_and_verify;
    use crate::shader::vm::{FragmentBuiltins, ShaderVm};

    fn run_fragment(src: &str) -> [[Lane16; 4]; MAX_MRT_OUTPUTS] {
        let raw = compile_stage(src, ShaderStage::Fragment, GlApi::WebGl2).expect("compiles");
        let shader = optimize_and_verify(raw).expect("optimizes");
        let mut vm = ShaderVm::new();
        vm.init_draw(&shader, &[], &NullSampler);
        let builtins = FragmentBuiltins {
            frag_coord_x: Lane16::zero(),
            frag_coord_y: Lane16::zero(),
            frag_coord_z: Lane16::zero(),
            frag_coord_w: Lane16::splat_f32(1.0),
            front_facing: Lane16::all_ones(),
            point_coord_x: Lane16::zero(),
            point_coord_y: Lane16::zero(),
        };
        let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let alive = vm.exec_fragment(
            &shader,
            &[],
            &NullSampler,
            &builtins,
            &[],
            Lane16::all_ones(),
            &mut outputs,
        );
        assert!(alive.all_true());
        outputs
    }

    fn lane(outputs: &[[Lane16; 4]; MAX_MRT_OUTPUTS], channel: usize) -> f32 {
        outputs[0][channel].to_array()[0]
    }

    #[test]
    fn bit_casts_reinterpret_the_ieee_bits() {
        // Breaker N2 probes 1-4: the four builtins used to return their argument unchanged.
        let scalar = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  fragColor = vec4(floatBitsToUint(1.0), floatBitsToInt(-1.0),
                   intBitsToFloat(1065353216), uintBitsToFloat(0x3F800000u));
}
"#;
        let outputs = run_fragment(scalar);
        assert_eq!(lane(&outputs, 0), 1065353216.0, "floatBitsToUint(1.0)");
        assert_eq!(lane(&outputs, 1), -1082130432.0, "floatBitsToInt(-1.0)");
        assert_eq!(lane(&outputs, 2), 1.0, "intBitsToFloat(1065353216)");
        assert_eq!(lane(&outputs, 3), 1.0, "uintBitsToFloat(0x3F800000u)");
    }

    #[test]
    fn bit_casts_cover_vectors_negative_zero_and_specials() {
        // Breaker N2 probes 5-6: the `vec2`/`vec4` overloads, `-0.0` and non-finite lanes.
        let vectors = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  uvec4 u = floatBitsToUint(vec4(1.0, -1.0, 0.0, -0.0));
  ivec2 i = floatBitsToInt(vec2(1.0, -1.0));
  fragColor = vec4(float(u.x), float(u.y), float(u.w), float(i.y));
}
"#;
        let outputs = run_fragment(vectors);
        assert_eq!(lane(&outputs, 0), 1065353216.0, "uvec4.x of 1.0");
        assert_eq!(lane(&outputs, 1), 3212836864.0, "uvec4.y of -1.0");
        assert_eq!(
            lane(&outputs, 2),
            2147483648.0,
            "floatBitsToUint(-0.0) is 0x80000000u"
        );
        assert_eq!(lane(&outputs, 3), -1082130432.0, "ivec2.y of -1.0");

        let decode = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  vec4 g = uintBitsToFloat(uvec4(0x3F800000u, 0xBF800000u, 0x80000000u, 0u));
  vec2 f = intBitsToFloat(ivec2(1065353216, -1082130432));
  fragColor = vec4(g.x, g.y, g.z, f.y);
}
"#;
        let outputs = run_fragment(decode);
        assert_eq!(lane(&outputs, 0), 1.0);
        assert_eq!(lane(&outputs, 1), -1.0);
        assert_eq!(
            lane(&outputs, 2).to_bits(),
            (-0.0f32).to_bits(),
            "0x80000000u decodes to -0.0"
        );
        assert_eq!(lane(&outputs, 3), -1.0, "intBitsToFloat(-1082130432)");

        // A non-finite integer lane decodes to +0.0 instead of a saturated bit pattern.
        let specials = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  fragColor = vec4(intBitsToFloat(int(1.0 / 0.0)), floatBitsToInt(1.0 / 0.0),
                   intBitsToFloat(0), floatBitsToUint(0.0));
}
"#;
        let outputs = run_fragment(specials);
        assert_eq!(lane(&outputs, 0), 0.0, "a non-finite integer lane is 0");
        assert_eq!(
            lane(&outputs, 1),
            2139095040.0,
            "floatBitsToInt(+inf) is 0x7F800000"
        );
        assert_eq!(lane(&outputs, 2), 0.0);
        assert_eq!(lane(&outputs, 3), 0.0, "floatBitsToUint(0.0) is 0u");
    }

    #[test]
    fn pack_half2x16_encodes_the_largest_finite_half_as_0x7bff() {
        // The largest finite binary16 is 0x7BFF; one more rounds to +inf (0x7C00). A `Min` over
        // the rounded mantissa must not carry 65504.0 over the boundary.
        let outputs = run_fragment(
            r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  uint p = packHalf2x16(vec2(65504.0, 0.0));
  fragColor = vec4(float(p), float(p & 0xFFFF), unpackHalf2x16(p).x, unpackHalf2x16(p).y);
}
"#,
        );
        assert_eq!(
            lane(&outputs, 0),
            31743.0,
            "packHalf2x16(vec2(65504.0, 0.0)) is 0x00007BFF"
        );
        assert_eq!(
            lane(&outputs, 1),
            31743.0,
            "the low half is 0x7BFF, not 0x7C00"
        );
        assert_eq!(lane(&outputs, 2), 65504.0, "0x7BFF decodes back to 65504");
        assert_eq!(lane(&outputs, 3), 0.0);
    }

    #[test]
    fn pack_half2x16_negative_high_half_keeps_its_bits() {
        // `packHalf2x16(vec2(0.0, -1.0))` is 0xBC00_0000: above i32::MAX as a float, so a
        // saturating `as i32` turns `& 0xFFFF` into 0xFFFF instead of the zero low half.
        let outputs = run_fragment(
            r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  uint p = packHalf2x16(vec2(0.0, -1.0));
  fragColor = vec4(float(p & 0xFFFF), float((p >> 16) & 0xFFFF),
                   unpackHalf2x16(p).x, unpackHalf2x16(p).y);
}
"#,
        );
        assert_eq!(lane(&outputs, 0), 0.0, "low half of 0.0 is 0x0000");
        assert_eq!(lane(&outputs, 1), 48128.0, "high half of -1.0 is 0xBC00");
        assert_eq!(lane(&outputs, 2).to_bits(), 0.0f32.to_bits());
        assert_eq!(lane(&outputs, 3).to_bits(), (-1.0f32).to_bits());
    }

    #[test]
    fn pack_half2x16_positive_negative_pair_roundtrips() {
        // `packHalf2x16(vec2(0.5, -2.0))` is 0xC000_3800: both halves are checked by mask
        // before the decode roundtrip.
        let outputs = run_fragment(
            r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  uint p = packHalf2x16(vec2(0.5, -2.0));
  fragColor = vec4(float(p & 0xFFFF), float((p >> 16) & 0xFFFF),
                   unpackHalf2x16(p).x, unpackHalf2x16(p).y);
}
"#,
        );
        assert_eq!(lane(&outputs, 0), 14336.0, "low half of 0.5 is 0x3800");
        assert_eq!(lane(&outputs, 1), 49152.0, "high half of -2.0 is 0xC000");
        assert_eq!(lane(&outputs, 2).to_bits(), 0.5f32.to_bits());
        assert_eq!(lane(&outputs, 3).to_bits(), (-2.0f32).to_bits());
    }

    #[test]
    fn inverse_mat4_applies_scale_shear_and_translation() {
        // Column-major: columns (2,0,0,0), (1,4,0,0), (0,0,8,0), (2,4,8,1).
        // Solving M*x = (1,1,1,1) gives exact binary fractions (-1/8, -3/4, -7/8, 1).
        let outputs = run_fragment(
            r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  mat4 m = mat4(
    2.0, 0.0, 0.0, 0.0,
    1.0, 4.0, 0.0, 0.0,
    0.0, 0.0, 8.0, 0.0,
    2.0, 4.0, 8.0, 1.0);
  fragColor = inverse(m) * vec4(1.0, 1.0, 1.0, 1.0);
}
"#,
        );
        assert_eq!(lane(&outputs, 0), -0.125, "x");
        assert_eq!(lane(&outputs, 1), -0.75, "y");
        assert_eq!(lane(&outputs, 2), -0.875, "z");
        assert_eq!(lane(&outputs, 3), 1.0, "w");
    }

    #[test]
    fn inverse_mat4_matches_adjugate_on_a_full_matrix() {
        let outputs = run_fragment(
            r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  mat4 m = mat4(
    1.0, 2.0, 3.0, 4.0,
    0.0, 1.0, 0.0, 0.0,
    0.0, 0.0, 1.0, 0.0,
    0.0, 0.0, 0.0, 1.0);
  mat4 inv = inverse(m);
  vec4 p = inv * vec4(1.0, 1.0, 1.0, 1.0);
  mat4 prod = m * inv;
  float err = 0.0;
  for (int i = 0; i < 4; i++) {
    for (int j = 0; j < 4; j++) {
      float want = (i == j) ? 1.0 : 0.0;
      err += abs(prod[i][j] - want);
    }
  }
  fragColor = vec4(p.x, p.y, p.z, err);
}
"#,
        );
        assert_eq!(lane(&outputs, 0), 1.0, "x");
        assert_eq!(lane(&outputs, 1), -1.0, "y");
        assert_eq!(lane(&outputs, 2), -2.0, "z");
        assert_eq!(lane(&outputs, 3), 0.0, "m * inverse(m) is identity");
    }

    #[test]
    fn unpack_half2x16_decodes_infinity_and_subnormal() {
        let outputs = run_fragment(
            r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  fragColor = vec4(unpackHalf2x16(0x7C00).x, unpackHalf2x16(0x0001).x,
                   unpackHalf2x16(0x8000).x, 1.0);
}
"#,
        );
        assert!(
            lane(&outputs, 0).is_infinite(),
            "0x7C00 decodes to infinity"
        );
        assert_eq!(
            lane(&outputs, 1),
            2f32.powi(-24),
            "0x0001 is the smallest subnormal"
        );
        assert_eq!(lane(&outputs, 2), 0.0, "0x8000 decodes to negative zero");
    }

    #[test]
    fn unpack_snorm4x8_decodes_signed_bytes_and_clamps() {
        let outputs = run_fragment(
            r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  vec4 a = unpackSnorm4x8(33151);
  vec4 b = unpackSnorm4x8(128);
  fragColor = vec4(a.x, a.y, a.z, b.x);
}
"#,
        );
        assert_eq!(lane(&outputs, 0), 1.0, "0x7F decodes to 1");
        assert_eq!(lane(&outputs, 1), -1.0, "0x81 decodes to -1");
        assert_eq!(lane(&outputs, 2), 0.0, "zero byte decodes to 0");
        assert_eq!(lane(&outputs, 3), -1.0, "-128/127 clamps to -1");
    }

    #[test]
    fn texture_grad_lowers_to_an_explicit_lod_sample() {
        let raw = compile_stage(
            r#"#version 300 es
precision highp float;
uniform sampler2D u_tex;
in vec2 v_uv;
out vec4 fragColor;
void main() {
  fragColor = textureGrad(u_tex, v_uv, vec2(0.25, 0.0), vec2(0.0, 0.25));
}
"#,
            ShaderStage::Fragment,
            GlApi::WebGl2,
        )
        .expect("compiles");
        let shader = optimize_and_verify(raw).expect("optimizes");
        assert!(shader
            .ops
            .iter()
            .any(|op| matches!(op, Op::Sample2DLod { .. })));
        assert!(shader.ops.iter().any(|op| matches!(op, Op::Log2 { .. })));
    }
}
