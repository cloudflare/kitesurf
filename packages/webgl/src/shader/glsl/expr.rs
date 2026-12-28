// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::decl::sampler_gl_type;
use super::*;
use crate::shader::builtins::SamplerShape;

// -- Expressions ---------------------------------------------------------------------------

/// A call argument: a value, an assignment target for an `out`/`inout` parameter, or the
/// texture unit bound to a `sampler2D` / `samplerCube` parameter.
pub(crate) enum Arg {
    Value(Val),
    /// A struct/array value that carries samplers, with its canonical sampler path.
    ValuePath(Val, String),
    Place(Place),
    Sampler(u8),
}

impl Arg {
    pub(super) fn ty(&self) -> Ty {
        match self {
            Arg::Value(v) | Arg::ValuePath(v, _) => v.ty.clone(),
            Arg::Place(p) => p.ty(),
            Arg::Sampler(_) => Ty::INT,
        }
    }
}

/// Builtins GLSL ES 1.00 lacks.
fn is_es3_builtin(name: &str) -> bool {
    matches!(
        name,
        "trunc"
            | "round"
            | "roundEven"
            | "sinh"
            | "cosh"
            | "tanh"
            | "isnan"
            | "isinf"
            | "floatBitsToInt"
            | "intBitsToFloat"
            | "floatBitsToUint"
            | "uintBitsToFloat"
            | "transpose"
            | "determinant"
            | "inverse"
            | "outerProduct"
            | "asinh"
            | "acosh"
            | "atanh"
            | "modf"
            | "packUnorm2x16"
            | "unpackUnorm2x16"
            | "packSnorm2x16"
            | "unpackSnorm2x16"
            | "packUnorm4x8"
            | "unpackUnorm4x8"
            | "packHalf2x16"
            | "unpackHalf2x16"
            | "packSnorm4x8"
            | "unpackSnorm4x8"
            | "bitCount"
            | "findLSB"
            | "findMSB"
            | "bitfieldReverse"
            | "bitfieldExtract"
            | "bitfieldInsert"
            | "ldexp"
            | "frexp"
    )
}

/// Texture builtins GLSL ES 1.00 lacks.
fn is_es3_texture(name: &str) -> bool {
    matches!(
        name,
        "texture"
            | "textureLod"
            | "texelFetch"
            | "textureSize"
            | "textureGrad"
            | "textureProjLod"
            | "textureOffset"
            | "texelFetchOffset"
            | "textureLodOffset"
            | "textureGradOffset"
            | "textureProjOffset"
            | "textureProjLodOffset"
            | "textureProjGradOffset"
            | "textureProjGrad"
    )
}

fn is_derivative(name: &str) -> bool {
    matches!(name, "dFdx" | "dFdy" | "fwidth")
}

/// `EXT_shader_texture_lod` entry points, which ESSL 3.00 replaces with `texture*`.
fn is_texture_lod_ext(name: &str) -> bool {
    matches!(
        name,
        "texture2DLodEXT"
            | "textureCubeLodEXT"
            | "texture2DProjLodEXT"
            | "texture2DGradEXT"
            | "texture2DProjGradEXT"
            | "textureCubeGradEXT"
    )
}

/// Builtins whose result is a `uint`, so a following `>>` is logical.
fn is_uint_builtin(name: &str) -> bool {
    matches!(
        name,
        "floatBitsToUint"
            | "packUnorm2x16"
            | "packSnorm2x16"
            | "packUnorm4x8"
            | "packSnorm4x8"
            | "packHalf2x16"
    )
}

pub(super) fn is_texture_function(name: &str) -> bool {
    matches!(
        name,
        "texture"
            | "texture2D"
            | "texture2DLod"
            | "texture2DLodEXT"
            | "texture2DProj"
            | "texture2DProjLod"
            | "texture2DProjLodEXT"
            | "textureProj"
            | "textureProjLod"
            | "textureCube"
            | "textureCubeLod"
            | "textureCubeLodEXT"
            | "textureLod"
            | "texelFetch"
            | "textureSize"
            | "textureGrad"
            | "texture2DGradEXT"
            | "textureCubeGradEXT"
            | "textureOffset"
            | "texelFetchOffset"
            | "textureLodOffset"
            | "textureGradOffset"
            | "textureProjOffset"
            | "textureProjLodOffset"
            | "textureProjGradOffset"
            | "textureProjGrad"
            | "texture2DProjGradEXT"
    )
}

enum AssignOp {
    Plain,
    Arith(Arith),
    Bit(BitOp),
}

/// Assignment operators, including the increment and decrement forms.
pub(super) fn is_assignment_op(tok: &Tok) -> bool {
    matches!(
        tok,
        Tok::Eq
            | Tok::PlusEq
            | Tok::MinusEq
            | Tok::StarEq
            | Tok::SlashEq
            | Tok::PercentEq
            | Tok::AmpEq
            | Tok::PipeEq
            | Tok::CaretEq
            | Tok::ShlEq
            | Tok::ShrEq
            | Tok::PlusPlus
            | Tok::MinusMinus
    )
}

impl Compiler {
    /// `a, b, c`: evaluates each and yields the last.
    pub(crate) fn expr(&mut self) -> Result<Val, String> {
        let mut v = self.assign()?;
        while self.toks.eat(&Tok::Comma) {
            self.reject_sequence_operand(&v)?;
            v = self.assign()?;
            self.reject_sequence_operand(&v)?;
            if self.version == Version::Essl300 {
                self.sequence_non_const = true;
                let was_unsigned = self.is_unsigned(&v);
                v = self.b.copy(&v);
                if was_unsigned {
                    self.mark_unsigned(&v);
                }
            }
        }
        Ok(v)
    }

    /// Rejects sequence operands WebGL disallows: void, arrays, and structs with arrays.
    fn reject_sequence_operand(&self, v: &Val) -> Result<(), String> {
        if self.is_void_value(v) {
            return Err("',' cannot operate on void".into());
        }
        if self.b.type_contains_array(&v.ty) {
            return Err(format!("',' cannot operate on {}", v.ty));
        }
        Ok(())
    }

    pub(crate) fn assign(&mut self) -> Result<Val, String> {
        self.enter_depth()?;
        let r = self.assign_inner();
        self.leave_depth();
        r
    }

    #[optimize(size)]
    fn assign_inner(&mut self) -> Result<Val, String> {
        let start = self.toks.pos;
        if let Some(place) = self.place_path(true, false)? {
            let op = match self.toks.peek() {
                Tok::Eq => Some(AssignOp::Plain),
                Tok::PlusEq => Some(AssignOp::Arith(Arith::Add)),
                Tok::MinusEq => Some(AssignOp::Arith(Arith::Sub)),
                Tok::StarEq => Some(AssignOp::Arith(Arith::Mul)),
                Tok::SlashEq => Some(AssignOp::Arith(Arith::Div)),
                Tok::PercentEq => Some(AssignOp::Arith(Arith::Rem)),
                Tok::AmpEq => Some(AssignOp::Bit(BitOp::And)),
                Tok::PipeEq => Some(AssignOp::Bit(BitOp::Or)),
                Tok::CaretEq => Some(AssignOp::Bit(BitOp::Xor)),
                Tok::ShlEq => Some(AssignOp::Bit(BitOp::Shl)),
                Tok::ShrEq => Some(AssignOp::Bit(BitOp::Shr)),
                _ => None,
            };
            if let Some(op) = op {
                let reserved = match self.toks.peek() {
                    Tok::PercentEq => Some("the '%=' operator"),
                    Tok::AmpEq => Some("the '&=' operator"),
                    Tok::PipeEq => Some("the '|=' operator"),
                    Tok::CaretEq => Some("the '^=' operator"),
                    Tok::ShlEq => Some("the '<<=' operator"),
                    Tok::ShrEq => Some("the '>>=' operator"),
                    _ => None,
                };
                if let Some(what) = reserved {
                    self.require_es3(what)?;
                }
                self.advance();
                let rhs = self.assign()?;
                match op {
                    AssignOp::Plain => {
                        if self.b.type_contains_sampler(&place.ty()) {
                            return Err("a struct containing a sampler cannot be assigned".into());
                        }
                        if self.version == Version::Essl100
                            && matches!(place.ty(), Ty::Struct { .. })
                            && self.b.type_contains_array(&place.ty())
                        {
                            return Err(
                                "a struct containing an array cannot be assigned in GLSL ES 1.00"
                                    .into(),
                            );
                        }
                        if place.ty().kind() == Kind::Int
                            && self.is_unsigned(place.root()) != self.is_unsigned(&rhs)
                        {
                            return Err("assignment mixes signed and unsigned integer types".into());
                        }
                        self.b.store(&place, &rhs)?
                    }
                    AssignOp::Arith(Arith::Rem) => {
                        let current = self.b.load(&place)?;
                        let v = self.remainder(&current, &rhs)?;
                        self.b.store(&place, &v)?;
                    }
                    AssignOp::Arith(op) => {
                        let unsigned = self.is_unsigned(place.root()) || self.is_unsigned(&rhs);
                        self.b.compound_assign(&place, op, &rhs, unsigned)?;
                    }
                    AssignOp::Bit(op) => {
                        let current = self.b.load(&place)?;
                        let v = self.bitwise_typed(op, &current, &rhs)?;
                        self.b.store(&place, &v)?;
                    }
                }
                return self.b.load(&place);
            }
            // Postfix increment is a postfix expression, so higher-precedence operators may
            // follow it; `postfix` handles it after the full expression is parsed.
            self.toks.pos = start;
        }
        self.ternary()
    }

    /// True when the path from the identifier at `pos` ends at an assignment or `++`/`--`.
    /// Bracket expressions are skipped without evaluating them, so plain reads are never parsed
    /// as speculative assignment targets and their index expressions have no side effects.
    fn place_maybe_written(&self, allow_incdec: bool) -> bool {
        let mut i = self.toks.pos;
        let mut open = 0i32;
        while *self.toks.tok(i) == Tok::LParen {
            open += 1;
            i += 1;
        }
        if !matches!(self.toks.tok(i), Tok::Ident(_)) {
            return false;
        }
        i += 1;
        loop {
            match self.toks.tok(i) {
                Tok::Dot if matches!(self.toks.tok(i + 1), Tok::Ident(_)) => i += 2,
                Tok::LBracket => {
                    let mut depth = 0i32;
                    loop {
                        match self.toks.tok(i) {
                            Tok::LBracket => depth += 1,
                            Tok::RBracket => {
                                depth -= 1;
                                if depth == 0 {
                                    i += 1;
                                    break;
                                }
                            }
                            Tok::Eof => return false,
                            _ => {}
                        }
                        i += 1;
                    }
                }
                Tok::RParen if open > 0 => {
                    open -= 1;
                    i += 1;
                }
                Tok::PlusPlus | Tok::MinusMinus if open == 0 => return allow_incdec,
                t if open == 0 => return is_assignment_op(t),
                _ => return false,
            }
        }
    }

    /// Parses `name(.field | .swizzle | [index])*` if `name` is a mutable variable.
    /// With `target_only`, a path no assignment follows is rejected before building a place.
    #[optimize(size)]
    fn place_path(
        &mut self,
        target_only: bool,
        allow_incdec: bool,
    ) -> Result<Option<Place>, String> {
        let start = self.toks.pos;
        let mut peek = start;
        let mut parens = 0usize;
        while *self.toks.tok(peek) == Tok::LParen {
            parens += 1;
            peek += 1;
        }
        let Tok::Ident(name) = self.toks.tok(peek) else {
            return Ok(None);
        };
        if *self.toks.tok(peek + 1) == Tok::LParen {
            return Ok(None);
        }
        if name == "gl_FragData" {
            if parens != 0 {
                return Ok(None);
            }
            return self.frag_data_place();
        }
        if target_only && !self.place_maybe_written(allow_incdec) {
            return Ok(None);
        }
        let Some(binding) = self.b.lookup_ref_at(name, peek) else {
            return Ok(None);
        };
        if !binding.mutable {
            return Ok(None);
        }
        let binding = binding.clone();
        let mut place = self.b.place(binding, name)?;
        self.toks.pos = peek;
        self.advance();
        let mut bad_swizzle: Option<String> = None;
        loop {
            if self.toks.eat(&Tok::Dot) {
                if self.toks.is_ident("length") && *self.toks.peek_at(1) == Tok::LParen {
                    self.toks.pos = start;
                    return Ok(None);
                }
                let sel = match self.toks.peek() {
                    Tok::Ident(s) => s.as_str(),
                    _ => {
                        let msg = err_expected_ident(self.toks.peek());
                        self.advance();
                        return Err(msg);
                    }
                };
                if self.b.struct_def(&place.ty()).is_some() {
                    let field_unsigned = self.b.field_unsigned(&place.ty(), sel);
                    let next = self.b.place_field(&place, sel);
                    self.advance();
                    place = next?;
                    if let Some(unsigned) = field_unsigned {
                        let root = place.root().clone();
                        if unsigned {
                            self.mark_unsigned(&root);
                        } else if place.ty().kind() == Kind::Int {
                            self.clear_unsigned(&root);
                        }
                    }
                } else {
                    let next = self.b.place_swizzle(&place, sel);
                    self.advance();
                    match next {
                        Ok(next) => place = next,
                        // A repeated component is only an error on an assignment target, so
                        // keep walking to see whether an assignment operator follows.
                        Err(e) => {
                            if bad_swizzle.is_none() {
                                bad_swizzle = Some(e);
                            }
                        }
                    }
                }
            } else if self.toks.eat(&Tok::LBracket) {
                let index = self.expr()?;
                self.toks.expect(&Tok::RBracket)?;
                if self.version == Version::Essl100
                    && self.stage == ShaderStage::Fragment
                    && matches!(place.ty(), Ty::Array { .. })
                    && !self.b.is_uniform_value(place.root())
                    && self.b.const_value(&index).is_none()
                {
                    return Err(
                        "fragment shader array indices must be constant-index-expressions".into(),
                    );
                }
                place = self.b.place_index(&place, &index)?;
            } else if *self.toks.peek() == Tok::RParen && parens > 0 {
                self.advance();
                parens -= 1;
            } else {
                if parens != 0 {
                    self.toks.pos = start;
                    return Ok(None);
                }
                if let Some(e) = bad_swizzle {
                    if is_assignment_op(self.toks.peek()) {
                        return Err(e);
                    }
                    self.toks.pos = start;
                    return Ok(None);
                }
                return Ok(Some(place));
            }
        }
    }

    fn frag_data_place(&mut self) -> Result<Option<Place>, String> {
        if self.stage != ShaderStage::Fragment {
            return Err("gl_FragData is only available in fragment shaders".into());
        }
        if self.version == Version::Essl300 {
            return Err("gl_FragData is not available in GLSL ES 3.00".into());
        }
        let line = self.toks.line();
        self.advance();
        self.toks.expect(&Tok::LBracket)?;
        let index = self.expr()?;
        self.toks.expect(&Tok::RBracket)?;
        let i = self
            .b
            .const_int(&index)
            .ok_or("gl_FragData needs a constant index")?;
        if !(0..MAX_MRT_OUTPUTS as i64).contains(&i) {
            return Err(format!(
                "gl_FragData[{i}] is out of range; gl_FragData has {MAX_MRT_OUTPUTS} outputs"
            ));
        }
        if i >= 1 && !self.active_extensions(line).ext_draw_buffers {
            return Err(
                "gl_FragData[i] with i >= 1 needs #extension GL_EXT_draw_buffers : enable".into(),
            );
        }
        let value = self
            .frag_data
            .iter()
            .find(|(n, _)| *n == i as usize)
            .map(|(_, v)| v)
            .ok_or_else(|| err_frag_data_unwritten(i))?;
        Ok(Some(self.b.place_of(value)))
    }

    fn step(&mut self, place: &Place, up: bool) -> Result<(), String> {
        let kind = place.ty().kind();
        let one = if kind == Kind::Int {
            self.b.const_i32(1)
        } else {
            self.b.constant(kind, 1.0)
        };
        let unsigned = self.is_unsigned(place.root());
        self.b.compound_assign(
            place,
            if up { Arith::Add } else { Arith::Sub },
            &one,
            unsigned,
        )
    }

    fn ternary(&mut self) -> Result<Val, String> {
        let cond = self.logical_or()?;
        if !self.toks.eat(&Tok::Question) {
            return Ok(cond);
        }
        if self.is_void_value(&cond) {
            return Err("'?:' cannot operate on void".into());
        }
        if cond.ty.kind() != Kind::Bool || !cond.ty.is_scalar() {
            return Err(err_ternary_condition(&cond.ty));
        }
        if self.ternary_needs_branch() {
            return self.lazy_ternary(cond);
        }
        let t = self.expr()?;
        self.reject_ternary_operand(&t)?;
        self.toks.expect(&Tok::Colon)?;
        let f = self.assign()?;
        self.reject_ternary_operand(&f)?;
        let v = self.b.select(&cond, &t, &f)?;
        Ok(self.keep_unsigned(v, &[&t, &f]))
    }

    /// Rejects void, arrays, and structs containing arrays as ternary operands.
    fn reject_ternary_operand(&self, v: &Val) -> Result<(), String> {
        if self.is_void_value(v) {
            return Err("'?:' cannot operate on void".into());
        }
        if self.b.type_contains_array(&v.ty) {
            return Err(format!("'?:' cannot operate on {}", v.ty));
        }
        Ok(())
    }

    /// True when either arm of the ternary at the cursor calls a user function, samples a
    /// texture, or assigns, so the ternary lowers to a masked branch instead of `Select`.
    fn ternary_needs_branch(&self) -> bool {
        let then_start = self.toks.pos;
        let mut depth = 0i32;
        let mut pending = 0u32;
        let mut i = then_start;
        let colon = loop {
            match self.toks.tok(i) {
                Tok::Eof | Tok::Semi => return false,
                Tok::LParen | Tok::LBracket | Tok::LBrace => depth += 1,
                Tok::RParen | Tok::RBracket | Tok::RBrace => {
                    if depth == 0 {
                        return false;
                    }
                    depth -= 1;
                }
                Tok::Question if depth == 0 => pending += 1,
                Tok::Colon if depth == 0 => {
                    if pending == 0 {
                        break i;
                    }
                    pending -= 1;
                }
                _ => {}
            }
            i += 1;
        };
        let else_start = colon + 1;
        depth = 0;
        pending = 0;
        i = else_start;
        let else_end = loop {
            match self.toks.tok(i) {
                Tok::Eof | Tok::Semi | Tok::Comma => break i,
                Tok::LParen | Tok::LBracket | Tok::LBrace => depth += 1,
                Tok::RParen | Tok::RBracket | Tok::RBrace => {
                    if depth == 0 {
                        break i;
                    }
                    depth -= 1;
                }
                Tok::Question if depth == 0 => pending += 1,
                Tok::Colon if depth == 0 => {
                    if pending == 0 {
                        break i;
                    }
                    pending -= 1;
                }
                _ => {}
            }
            i += 1;
        };
        self.arm_has_work(then_start, colon) || self.arm_has_work(else_start, else_end)
    }

    /// True when tokens `from..to` contain an assignment, increment/decrement, user call,
    /// texture lookup, or `out`-parameter builtin call.
    fn arm_has_work(&self, from: usize, to: usize) -> bool {
        (from..to).any(|i| match self.toks.tok(i) {
            Tok::Eq
            | Tok::PlusEq
            | Tok::MinusEq
            | Tok::StarEq
            | Tok::SlashEq
            | Tok::PercentEq
            | Tok::AmpEq
            | Tok::PipeEq
            | Tok::CaretEq
            | Tok::ShlEq
            | Tok::ShrEq
            | Tok::PlusPlus
            | Tok::MinusMinus => true,
            Tok::Ident(name) if *self.toks.tok(i + 1) == Tok::LParen => {
                self.resolves_user_function(name)
                    || is_texture_function(name)
                    || matches!(name.as_bytes(), b"modf" | b"frexp")
            }
            _ => false,
        })
    }

    /// Lowers a ternary as a masked `if`/`else` so each lane runs only its taken arm. Equal
    /// arm types write one fresh destination; mixed types merge after the branch with `select`.
    #[optimize(size)]
    fn lazy_ternary(&mut self, cond: Val) -> Result<Val, String> {
        let mut branch = self.b.begin_if(cond.lane(0));
        let t = self.expr()?;
        self.reject_ternary_operand(&t)?;
        let dst = self.b.alloc(&t.ty);
        let then_place = self.b.place_of(&dst);
        self.b.store(&then_place, &t)?;
        self.toks.expect(&Tok::Colon)?;
        self.b.begin_else(&mut branch);
        let f = self.assign()?;
        self.reject_ternary_operand(&f)?;
        let same_type = f.ty == dst.ty;
        let else_val = if same_type {
            let else_place = self.b.place_of(&dst);
            self.b.store(&else_place, &f)?;
            dst.clone()
        } else {
            let saved = self.b.alloc(&f.ty);
            let else_place = self.b.place_of(&saved);
            self.b.store(&else_place, &f)?;
            saved
        };
        self.b.end_if(branch);
        let v = if same_type {
            else_val
        } else {
            self.b.select(&cond, &dst, &else_val)?
        };
        Ok(self.keep_unsigned(v, &[&t, &f]))
    }

    fn logical_or(&mut self) -> Result<Val, String> {
        let mut lhs = self.logical_xor()?;
        while self.toks.eat(&Tok::OrOr) {
            lhs = self.logical_operand(lhs, true, Self::logical_xor)?;
        }
        Ok(lhs)
    }

    fn logical_xor(&mut self) -> Result<Val, String> {
        let mut lhs = self.logical_and()?;
        while self.toks.eat(&Tok::XorXor) {
            let rhs = self.logical_and()?;
            if lhs.ty != Ty::BOOL {
                return Err(err_logical_scalar(&lhs.ty));
            }
            if rhs.ty != Ty::BOOL {
                return Err(err_logical_scalar(&rhs.ty));
            }
            lhs = self.b.compare(Cmp::Ne, &lhs, &rhs)?;
        }
        Ok(lhs)
    }

    #[optimize(size)]
    fn logical_and(&mut self) -> Result<Val, String> {
        let mut lhs = self.bit_or()?;
        while self.toks.eat(&Tok::AndAnd) {
            lhs = self.logical_operand(lhs, false, Self::bit_or)?;
        }
        Ok(lhs)
    }

    /// One `&&` or `||` operand. `&&` evaluates its right operand only when the left is true,
    /// and `||` only when the left is false, so a right operand with side effects runs in a
    /// branch. Pure right operands stay branchless.
    fn logical_operand<F>(&mut self, lhs: Val, is_or: bool, parse_rhs: F) -> Result<Val, String>
    where
        F: FnOnce(&mut Self) -> Result<Val, String>,
    {
        if lhs.ty != Ty::BOOL {
            return Err(err_logical_scalar(&lhs.ty));
        }
        let rhs_start = self.toks.pos;
        let rhs_end = self.logical_operand_end(rhs_start);
        if !self.arm_has_work(rhs_start, rhs_end) {
            let rhs = parse_rhs(self)?;
            if rhs.ty != Ty::BOOL {
                return Err(err_logical_scalar(&rhs.ty));
            }
            return if is_or {
                self.b.or(&lhs, &rhs)
            } else {
                self.b.and(&lhs, &rhs)
            };
        }
        let temp = self.b.alloc(&Ty::BOOL);
        let place = self.b.place_of(&temp);
        let initial = self.b.const_bool(is_or);
        self.b.store(&place, &initial)?;
        let cond = if is_or {
            self.b.not(&lhs)?.lane(0)
        } else {
            lhs.lane(0)
        };
        let branch = self.b.begin_if(cond);
        let rhs = parse_rhs(self)?;
        if rhs.ty != Ty::BOOL {
            return Err(err_logical_scalar(&rhs.ty));
        }
        self.b.store(&place, &rhs)?;
        self.b.end_if(branch);
        self.b.load(&place)
    }

    /// Index just past the logical operand starting at `from`: the first `&&`, `||`, `^^`,
    /// `?`, `:`, `,`, `;` or closing bracket outside nested parentheses or brackets.
    fn logical_operand_end(&self, from: usize) -> usize {
        let mut depth = 0i32;
        let mut i = from;
        loop {
            match self.toks.tok(i) {
                Tok::Eof => return i,
                Tok::LParen | Tok::LBracket | Tok::LBrace => depth += 1,
                Tok::RParen | Tok::RBracket | Tok::RBrace => {
                    if depth == 0 {
                        return i;
                    }
                    depth -= 1;
                }
                Tok::AndAnd
                | Tok::OrOr
                | Tok::XorXor
                | Tok::Question
                | Tok::Colon
                | Tok::Comma
                | Tok::Semi
                    if depth == 0 =>
                {
                    return i;
                }
                _ => {}
            }
            i += 1;
        }
    }

    fn bit_or(&mut self) -> Result<Val, String> {
        let mut lhs = self.bit_xor()?;
        while self.toks.eat(&Tok::Pipe) {
            self.require_es3("the '|' operator")?;
            let rhs = self.bit_xor()?;
            lhs = self.bitwise_typed(BitOp::Or, &lhs, &rhs)?;
        }
        Ok(lhs)
    }

    fn bit_xor(&mut self) -> Result<Val, String> {
        let mut lhs = self.bit_and()?;
        while self.toks.eat(&Tok::Caret) {
            self.require_es3("the '^' operator")?;
            let rhs = self.bit_and()?;
            lhs = self.bitwise_typed(BitOp::Xor, &lhs, &rhs)?;
        }
        Ok(lhs)
    }

    fn bit_and(&mut self) -> Result<Val, String> {
        let mut lhs = self.equality()?;
        while self.toks.eat(&Tok::Amp) {
            self.require_es3("the '&' operator")?;
            let rhs = self.equality()?;
            lhs = self.bitwise_typed(BitOp::And, &lhs, &rhs)?;
        }
        Ok(lhs)
    }

    /// `==` and `!=` compare whole values: vectors and matrices give one bool.
    #[optimize(size)]
    fn equality(&mut self) -> Result<Val, String> {
        let mut lhs = self.relational()?;
        loop {
            let cmp = match self.toks.peek() {
                Tok::EqEq => Cmp::Eq,
                Tok::NotEq => Cmp::Ne,
                _ => return Ok(lhs),
            };
            self.advance();
            let rhs = self.relational()?;
            if lhs.ty != rhs.ty {
                return Err(err_compare_types(&lhs.ty, &rhs.ty));
            }
            if self.b.type_contains_sampler(&lhs.ty) {
                return Err(format!(
                    "'==' and '!=' cannot compare a value containing a sampler ({})",
                    lhs.ty
                ));
            }
            if self.version != Version::Essl300 && self.b.type_contains_array(&lhs.ty) {
                return Err(format!("'==' and '!=' cannot compare {}", lhs.ty));
            }
            lhs = self.compare_values(cmp, &lhs, &rhs)?;
        }
    }

    /// Compares two values recursively so boolean fields compare as masks.
    fn compare_values(&mut self, cmp: Cmp, a: &Val, b: &Val) -> Result<Val, String> {
        let ty = a.ty.clone();
        self.compare_typed(cmp, a, b, &ty)
    }

    #[optimize(size)]
    fn compare_typed(&mut self, cmp: Cmp, a: &Val, b: &Val, ty: &Ty) -> Result<Val, String> {
        match ty {
            Ty::Array { elem, len } => {
                let elem_ty = elem.as_ref();
                let mut acc: Option<Val> = None;
                for i in 0..*len {
                    let offset = i as usize * elem_ty.lanes();
                    let ae = a
                        .try_part(elem_ty.clone(), offset)
                        .ok_or_else(|| "comparison operand is too small".to_string())?;
                    let be = b
                        .try_part(elem_ty.clone(), offset)
                        .ok_or_else(|| "comparison operand is too small".to_string())?;
                    let r = self.compare_typed(cmp, &ae, &be, elem_ty)?;
                    acc = Some(match acc {
                        Some(prev) => self.combine_equality(prev, r, cmp == Cmp::Eq)?,
                        None => r,
                    });
                }
                Ok(acc.unwrap_or_else(|| self.b.const_bool(cmp == Cmp::Eq)))
            }
            Ty::Struct { .. } => {
                let fields = self
                    .b
                    .struct_def(ty)
                    .map(|def| def.fields.clone())
                    .unwrap_or_default();
                let mut acc: Option<Val> = None;
                for field in fields {
                    let ae = a
                        .try_part(field.ty.clone(), field.offset)
                        .ok_or_else(|| "comparison operand is too small".to_string())?;
                    let be = b
                        .try_part(field.ty.clone(), field.offset)
                        .ok_or_else(|| "comparison operand is too small".to_string())?;
                    let r = self.compare_typed(cmp, &ae, &be, &field.ty)?;
                    acc = Some(match acc {
                        Some(prev) => self.combine_equality(prev, r, cmp == Cmp::Eq)?,
                        None => r,
                    });
                }
                Ok(acc.unwrap_or_else(|| self.b.const_bool(cmp == Cmp::Eq)))
            }
            _ => {
                let unsigned = self.is_unsigned(a) || self.is_unsigned(b);
                let lanes = self.b.compare_int(cmp, a, b, unsigned)?;
                self.reduce(&lanes, cmp == Cmp::Eq)
            }
        }
    }

    fn combine_equality(&mut self, a: Val, b: Val, all: bool) -> Result<Val, String> {
        if all {
            self.b.and(&a, &b)
        } else {
            self.b.or(&a, &b)
        }
    }

    /// One bool from a componentwise comparison: all components (`all`) or any of them.
    fn reduce(&mut self, lanes: &Val, all: bool) -> Result<Val, String> {
        let Some((&first, rest)) = lanes.lanes().split_first() else {
            return Ok(lanes.clone());
        };
        let mut acc = self.b.flag_val(first);
        for &r in rest {
            let c = self.b.flag_val(r);
            acc = if all {
                self.b.and(&acc, &c)?
            } else {
                self.b.or(&acc, &c)?
            };
        }
        Ok(acc)
    }

    fn relational(&mut self) -> Result<Val, String> {
        let mut lhs = self.shift()?;
        loop {
            let cmp = match self.toks.peek() {
                Tok::Lt => Cmp::Lt,
                Tok::Le => Cmp::Le,
                Tok::Gt => Cmp::Gt,
                Tok::Ge => Cmp::Ge,
                _ => return Ok(lhs),
            };
            self.advance();
            let rhs = self.shift()?;
            if !lhs.ty.is_scalar() || !rhs.ty.is_scalar() {
                return Err(err_relational_scalars());
            }
            let unsigned = self.is_unsigned(&lhs) || self.is_unsigned(&rhs);
            lhs = self.b.compare_int(cmp, &lhs, &rhs, unsigned)?;
        }
    }

    fn shift(&mut self) -> Result<Val, String> {
        let mut lhs = self.additive()?;
        loop {
            let op = match self.toks.peek() {
                Tok::Shl => BitOp::Shl,
                Tok::Shr => BitOp::Shr,
                _ => return Ok(lhs),
            };
            self.advance();
            self.require_es3("the '<<' and '>>' operators")?;
            let rhs = self.additive()?;
            lhs = self.bitwise_typed(op, &lhs, &rhs)?;
        }
    }

    fn additive(&mut self) -> Result<Val, String> {
        let mut lhs = self.multiplicative()?;
        loop {
            let op = match self.toks.peek() {
                Tok::Plus => Arith::Add,
                Tok::Minus => Arith::Sub,
                _ => return Ok(lhs),
            };
            self.advance();
            let rhs = self.multiplicative()?;
            let unsigned = self.is_unsigned(&lhs) || self.is_unsigned(&rhs);
            let v = self.b.arith_int(op, &lhs, &rhs, unsigned)?;
            lhs = self.keep_unsigned(v, &[&lhs, &rhs]);
        }
    }

    #[optimize(size)]
    fn multiplicative(&mut self) -> Result<Val, String> {
        let mut lhs = self.unary()?;
        loop {
            let op = match self.toks.peek() {
                Tok::Star => Arith::Mul,
                Tok::Slash => Arith::Div,
                Tok::Percent => {
                    self.advance();
                    let rhs = self.unary()?;
                    lhs = self.remainder(&lhs, &rhs)?;
                    continue;
                }
                _ => return Ok(lhs),
            };
            self.advance();
            let rhs = self.unary()?;
            let unsigned = self.is_unsigned(&lhs) || self.is_unsigned(&rhs);
            let v = self.b.arith_int(op, &lhs, &rhs, unsigned)?;
            lhs = self.keep_unsigned(v, &[&lhs, &rhs]);
        }
    }

    fn remainder(&mut self, a: &Val, b: &Val) -> Result<Val, String> {
        self.require_es3("the '%' operator")?;
        if a.ty.kind() != Kind::Int || b.ty.kind() != Kind::Int {
            return Err(err_remainder_ints());
        }
        let unsigned = self.is_unsigned(a) || self.is_unsigned(b);
        let v = self.b.arith_int(Arith::Rem, a, b, unsigned)?;
        Ok(self.keep_unsigned(v, &[a, b]))
    }

    fn unary(&mut self) -> Result<Val, String> {
        self.enter_depth()?;
        let r = self.unary_inner();
        self.leave_depth();
        r
    }

    #[optimize(size)]
    fn unary_inner(&mut self) -> Result<Val, String> {
        let kind = match self.toks.peek() {
            Tok::Minus => 1,
            Tok::Plus => 2,
            Tok::Bang => 3,
            Tok::Tilde => 4,
            Tok::PlusPlus => 5,
            Tok::MinusMinus => 6,
            _ => 0,
        };
        match kind {
            1 => {
                self.advance();
                let v = self.unary()?;
                let n = self.b.neg(&v)?;
                Ok(self.keep_unsigned(n, &[&v]))
            }
            2 => {
                self.advance();
                let v = self.unary()?;
                if matches!(v.ty, Ty::Struct { .. } | Ty::Array { .. }) || v.ty.kind() == Kind::Bool
                {
                    return Err(format!("unary '+' cannot be applied to {}", v.ty));
                }
                Ok(v)
            }
            3 => {
                self.advance();
                let v = self.unary()?;
                self.b.not(&v)
            }
            4 => {
                self.advance();
                self.require_es3("the '~' operator")?;
                let v = self.unary()?;
                let ones = self.b.const_i32(-1);
                self.bitwise_typed(BitOp::Xor, &v, &ones)
            }
            5 | 6 => {
                self.advance();
                let place = self.required_place(|| "'++' or '--'".to_string())?;
                self.step(&place, kind == 5)?;
                self.b.load(&place)
            }
            _ => self.postfix(),
        }
    }

    fn required_place(&mut self, what: impl FnOnce() -> String) -> Result<Place, String> {
        let path = self
            .place_path(false, true)?
            .ok_or_else(|| err_needs_writable(&what()))?;
        Ok(path)
    }

    #[optimize(size)]
    fn postfix(&mut self) -> Result<Val, String> {
        let start = self.toks.pos;
        let mut v = match self.place_path(true, true)? {
            Some(place) if matches!(self.toks.peek(), Tok::PlusPlus | Tok::MinusMinus) => {
                let up = *self.toks.peek() == Tok::PlusPlus;
                self.advance();
                let current = self.b.load(&place)?;
                let old = self.b.copy(&current);
                self.step(&place, up)?;
                old
            }
            _ => {
                self.toks.pos = start;
                self.primary()?
            }
        };
        loop {
            match self.toks.peek() {
                Tok::Dot => {
                    self.advance();
                    if self.toks.is_ident("length") && *self.toks.peek_at(1) == Tok::LParen {
                        self.toks.pos += 2;
                        self.toks.expect(&Tok::RParen)?;
                        let Ty::Array { len, .. } = v.ty else {
                            return Err(err_length_needs_array());
                        };
                        return Ok(self.b.const_i32(len as i32));
                    }
                    let sel = match self.toks.peek() {
                        Tok::Ident(s) => s.as_str(),
                        _ => {
                            let msg = err_expected_ident(self.toks.peek());
                            self.advance();
                            return Err(msg);
                        }
                    };
                    let is_struct = self.b.struct_def(&v.ty).is_some();
                    let field_unsigned = if is_struct {
                        self.b.field_unsigned(&v.ty, sel)
                    } else {
                        None
                    };
                    let next = if is_struct {
                        self.b.field_value(&v, sel)
                    } else {
                        self.b.swizzle(&v, sel)
                    };
                    self.advance();
                    v = next?;
                    if let Some(unsigned) = field_unsigned {
                        if unsigned {
                            self.mark_unsigned(&v);
                        } else if v.ty.kind() == Kind::Int {
                            self.clear_unsigned(&v);
                        }
                    }
                }
                Tok::LBracket => {
                    self.advance();
                    let index = self.expr()?;
                    self.toks.expect(&Tok::RBracket)?;
                    if self.version == Version::Essl100
                        && self.stage == ShaderStage::Fragment
                        && matches!(v.ty, Ty::Array { .. })
                        && !self.b.is_uniform_value(&v)
                        && self.b.const_value(&index).is_none()
                    {
                        return Err(
                            "fragment shader array indices must be constant-index-expressions"
                                .into(),
                        );
                    }
                    let elem = self.b.index(&v, &index)?;
                    v = self.keep_unsigned(elem, &[&v]);
                }
                Tok::PlusPlus | Tok::MinusMinus => {
                    return Err("'++' and '--' need a variable".into())
                }
                _ => return Ok(v),
            }
        }
    }

    fn primary(&mut self) -> Result<Val, String> {
        if let Tok::Ident(name) = self.toks.peek() {
            if *self.toks.peek_at(1) == Tok::LParen {
                let line = self.toks.line();
                if name.len() <= MAX_STACK_IDENT {
                    let mut buf = [0u8; MAX_STACK_IDENT];
                    let len = name.len();
                    buf[..len].copy_from_slice(name.as_bytes());
                    self.advance();
                    self.toks.expect(&Tok::LParen)?;
                    if let Ok(word) = std::str::from_utf8(&buf[..len]) {
                        return self.call(word, line);
                    }
                }
                let name = self.toks.expect_ident()?;
                self.toks.expect(&Tok::LParen)?;
                return self.call(&name, line);
            }
            if *self.toks.peek_at(1) == Tok::LBracket && self.try_type_named(name)?.is_some() {
                let name = self.toks.expect_ident()?;
                return self.array_constructor(&name);
            }
            if name == "true" {
                self.advance();
                return Ok(self.b.const_bool(true));
            }
            if name == "false" {
                self.advance();
                return Ok(self.b.const_bool(false));
            }
            if let Some(binding) = self.b.lookup_ref_at(name, self.toks.pos) {
                let value = binding.value();
                self.advance();
                return Ok(value);
            }
            let msg = unknown_identifier(name);
            self.advance();
            return Err(msg);
        }
        if let Tok::Int(n) = self.toks.peek() {
            let n = *n;
            self.advance();
            // The lexer drops a `u` suffix; a hex/octal literal past `i32::MAX` is unsigned.
            if n > i64::from(i32::MAX) {
                let v = self.b.const_u32(n as u32);
                return Ok(self.unsigned_result(v));
            }
            return Ok(self.b.const_i32(n as i32));
        }
        if let Tok::Float(n) = self.toks.peek() {
            let n = *n;
            self.advance();
            return Ok(self.b.const_f32(n));
        }
        if *self.toks.peek() == Tok::LParen {
            self.advance();
            let v = self.expr()?;
            self.toks.expect(&Tok::RParen)?;
            return Ok(v);
        }
        let msg = match self.toks.peek() {
            Tok::Ident(name) => unknown_identifier(name),
            other => err_unexpected_expr(other),
        };
        self.advance();
        Err(msg)
    }

    #[inline(never)]
    #[optimize(size)]
    fn array_constructor(&mut self, name: &str) -> Result<Val, String> {
        self.require_es3("array constructors")?;
        let base = self.type_named(name)?;
        self.toks.expect(&Tok::LBracket)?;
        let len = if self.toks.eat(&Tok::RBracket) {
            None
        } else {
            let v = self.expr()?;
            self.toks.expect(&Tok::RBracket)?;
            Some(
                u32::try_from(
                    self.b
                        .const_int(&v)
                        .ok_or("array constructor size must be constant")?,
                )
                .map_err(|_| "negative array size")?,
            )
        };
        self.toks.expect(&Tok::LParen)?;
        let args = self.value_args()?;
        if args.iter().any(|arg| self.is_void_value(arg)) {
            self.recycle_args(args);
            return Err("a void function call cannot be used as a constructor argument".into());
        }
        let len = len.unwrap_or(args.len() as u32);
        if len == 0 || len > MAX_ARRAY_LEN {
            self.recycle_args(args);
            return Err(err_array_size(len));
        }
        let ty = Ty::array(base, len);
        let arg_unsigned: Vec<bool> = args.iter().map(|a| self.is_unsigned(a)).collect();
        let dst_unsigned = Self::is_unsigned_name(name);
        let result = match self
            .b
            .construct_typed(&ty, &args, &arg_unsigned, dst_unsigned)
        {
            Ok(v) => {
                if dst_unsigned {
                    Ok(self.unsigned_result(v))
                } else if Self::is_signed_int_name(name) {
                    self.signed_result(v, &args)
                } else {
                    Ok(v)
                }
            }
            Err(e) => Err(e),
        };
        self.recycle_args(args);
        result
    }

    // -- Calls ---------------------------------------------------------------------------------

    /// A `uint` / `uvec*` constructor result in registers of its own, tagged so a following `>>`
    /// is logical. The copy keeps the tag off the constant or variable registers it came from,
    /// and copy propagation folds it away again.
    fn unsigned_result(&mut self, v: Val) -> Val {
        let v = self.b.copy(&v);
        self.mark_unsigned(&v);
        v
    }

    /// An `int` / `ivec*` constructor result: raw bits stay two's-complement signed.
    fn signed_result(&mut self, v: Val, args: &[Val]) -> Result<Val, String> {
        let unsigned = v.ty.kind() == Kind::Int
            && (args.iter().any(|a| self.is_unsigned(a)) || self.is_unsigned(&v));
        let v = if unsigned { self.b.copy(&v) } else { v };
        self.clear_unsigned(&v);
        Ok(v)
    }

    /// After `name(`: a constructor, user function or builtin call.
    #[optimize(size)]
    fn call(&mut self, name: &str, line: u32) -> Result<Val, String> {
        if !self.in_prelude() && name.starts_with(super::prelude::PREFIX) {
            return Err(err_unknown_function(name));
        }
        if let Some(ty) = self.try_type_named(name)? {
            let args = self.value_args()?;
            if args.iter().any(|arg| self.is_void_value(arg)) {
                self.recycle_args(args);
                return Err("a void function call cannot be used as a constructor argument".into());
            }
            let arg_unsigned: Vec<bool> = args.iter().map(|a| self.is_unsigned(a)).collect();
            let dst_unsigned = Self::is_unsigned_name(name);
            let v = match self
                .b
                .construct_typed(&ty, &args, &arg_unsigned, dst_unsigned)
            {
                Ok(v) => v,
                Err(e) => {
                    self.recycle_args(args);
                    return Err(e);
                }
            };
            let result = if dst_unsigned {
                Ok(self.unsigned_result(v))
            } else if Self::is_signed_int_name(name) {
                self.signed_result(v, &args)
            } else {
                Ok(v)
            };
            self.recycle_args(args);
            return result;
        }
        let active = self.active_extensions(line);
        let special = if self.resolves_user_function(name) {
            Some(0usize)
        } else if is_texture_function(name) {
            if self.version != Version::Essl300 && is_es3_texture(name) {
                return Err(err_builtin_needs_es3(name));
            }
            if is_texture_lod_ext(name) {
                if self.version == Version::Essl300 {
                    return Err(format!(
                        "'{name}' is not available in GLSL ES 3.00; use textureLod or textureGrad"
                    ));
                }
                if !active.ext_shader_texture_lod {
                    return Err(format!(
                        "{name} needs #extension GL_EXT_shader_texture_lod : enable"
                    ));
                }
            }
            Some(1)
        } else if is_derivative(name) {
            if self.stage != ShaderStage::Fragment {
                return Err(err_derivative_stage(name));
            }
            if self.version != Version::Essl300 && !active.oes_standard_derivatives {
                return Err(format!(
                    "{name} needs #extension GL_OES_standard_derivatives : enable"
                ));
            }
            None
        } else if self.version != Version::Essl300 && is_es3_builtin(name) {
            return Err(err_builtin_needs_es3(name));
        } else if super::prelude::entry(name).is_some() {
            Some(6)
        } else {
            match name {
                "modf" => Some(2),
                "frexp" => Some(3),
                "bitfieldExtract" => Some(4),
                "bitfieldInsert" => Some(5),
                _ => None,
            }
        };
        if let Some(index) = special {
            return SPECIAL_CALLS[index](self, name);
        }
        let args = self.value_args()?;
        let first_unsigned = args.first().is_some_and(|a| self.is_unsigned(a));
        let built = self.b.call_builtin(name, &args, first_unsigned);
        self.recycle_args(args);
        let v = built.unwrap_or_else(|| Err(err_unknown_function(name)))?;
        // `floatBitsToUint` reinterprets in place, so only a private result keeps the tag.
        if is_uint_builtin(name) {
            self.mark_fresh_unsigned(&v);
        } else if name == "floatBitsToInt" {
            self.clear_unsigned(&v);
        } else if name == "bitfieldReverse" && first_unsigned {
            self.mark_fresh_unsigned(&v);
        } else if first_unsigned
            && matches!(name, "abs" | "sign" | "min" | "max" | "clamp")
            && v.ty.kind() == Kind::Int
        {
            // These keep their argument's integer type, so a `uint` result stays unsigned.
            self.mark_fresh_unsigned(&v);
        }
        Ok(v)
    }

    /// `modf(x, out i)`: returns the fractional part and stores the integral part in `i`.
    #[inline(never)]
    #[optimize(size)]
    fn modf_call(&mut self) -> Result<Val, String> {
        let x = self.assign()?;
        self.toks.expect(&Tok::Comma)?;
        let place = self.required_place(|| "argument 2 of 'modf' (out)".to_string())?;
        self.toks.expect(&Tok::RParen)?;
        if !matches!(x.ty, Ty::Vec(Kind::Float, _)) {
            return Err(err_modf_type(&x.ty));
        }
        let integral = self.b.unary(&x, |dst, src| Op::Trunc { dst, src });
        let frac = self.b.arith(Arith::Sub, &x, &integral)?;
        self.b.store(&place, &integral)?;
        Ok(frac)
    }

    /// `frexp(x, out e)`: returns the significand in `[0.5, 1)` and stores the exponent in `e`.
    #[inline(never)]
    #[optimize(size)]
    fn frexp_call(&mut self) -> Result<Val, String> {
        let x = self.assign()?;
        self.toks.expect(&Tok::Comma)?;
        let place = self.required_place(|| "argument 2 of 'frexp' (out)".to_string())?;
        self.toks.expect(&Tok::RParen)?;
        if !matches!(x.ty, Ty::Vec(Kind::Float, _)) {
            return Err(err_frexp_type(&x.ty));
        }
        // e = floor(log2(|x|)) + 1, and 0 for a zero component where the log is -inf.
        let abs = self.b.unary(&x, |dst, src| Op::Abs { dst, src });
        let zero = self.b.const_f32(0.0);
        let is_zero = self.b.compare(Cmp::Eq, &abs, &zero)?;
        let lg = self.b.unary(&abs, |dst, src| Op::Log2 { dst, src });
        let fl = self.b.unary(&lg, |dst, src| Op::Floor { dst, src });
        let one = self.b.const_f32(1.0);
        let e = self.b.arith(Arith::Add, &fl, &one)?;
        let e = self.b.select(&is_zero, &zero, &e)?;
        let neg = self.b.neg(&e)?;
        let scale = self.b.unary(&neg, |dst, src| Op::Exp2 { dst, src });
        let sig = self.b.arith(Arith::Mul, &x, &scale)?;
        let e_int = self.b.convert(&e, Kind::Int);
        self.b.store(&place, &e_int)?;
        Ok(sig)
    }

    /// `bitfieldExtract(val, offset, bits)`: sign-extends when `val` is a signed integer.
    #[inline(never)]
    #[optimize(size)]
    fn bitfield_extract_call(&mut self) -> Result<Val, String> {
        let val = self.assign()?;
        self.toks.expect(&Tok::Comma)?;
        let offset = self.assign()?;
        self.toks.expect(&Tok::Comma)?;
        let bits = self.assign()?;
        self.toks.expect(&Tok::RParen)?;
        let signed = !self.is_unsigned(&val);
        let v = self.b.bitfield_extract(&val, &offset, &bits, signed)?;
        if signed {
            self.clear_unsigned(&v);
        } else {
            self.mark_unsigned(&v);
        }
        Ok(v)
    }

    /// `bitfieldInsert(base, insert, offset, bits)`: the result follows `base`'s signedness.
    #[inline(never)]
    #[optimize(size)]
    fn bitfield_insert_call(&mut self) -> Result<Val, String> {
        let base = self.assign()?;
        self.toks.expect(&Tok::Comma)?;
        let insert = self.assign()?;
        self.toks.expect(&Tok::Comma)?;
        let offset = self.assign()?;
        self.toks.expect(&Tok::Comma)?;
        let bits = self.assign()?;
        self.toks.expect(&Tok::RParen)?;
        let unsigned = self.is_unsigned(&base);
        let v = self.b.bitfield_insert(&base, &insert, &offset, &bits)?;
        if unsigned {
            self.mark_unsigned(&v);
        } else {
            self.clear_unsigned(&v);
        }
        Ok(v)
    }

    #[inline(never)]
    #[optimize(size)]
    fn texture_call(&mut self, name: &str) -> Result<Val, String> {
        if self.version != Version::Essl300 && is_es3_texture(name) {
            return Err(err_builtin_needs_es3(name));
        }
        let sampler_name = self.consume_sampler_name()?;
        let (slot, kind) = self.resolve_sampler(&sampler_name)?;
        let mut args = self.take_args();
        while self.toks.eat(&Tok::Comma) {
            args.push(self.assign()?);
        }
        self.toks.expect(&Tok::RParen)?;
        if self.version == Version::Essl100 {
            let bias_in_vertex = args.len() > 1
                && self.stage == ShaderStage::Vertex
                && matches!(
                    name,
                    "texture2D" | "textureCube" | "texture2DProj" | "textureProj"
                );
            let lod_in_fragment = self.stage == ShaderStage::Fragment
                && matches!(name, "texture2DLod" | "textureCubeLod");
            if bias_in_vertex {
                return Err(format!(
                    "{name} with a bias is only available in fragment shaders"
                ));
            }
            if lod_in_fragment {
                return Err(format!("{name} is only available in vertex shaders"));
            }
        }
        self.validate_texture_offset(name, kind, &args)?;
        let v =
            self.b
                .call_texture(name, slot, kind, &args, self.stage == ShaderStage::Fragment)?;
        self.recycle_args(args);
        if kind.is_unsigned_int() && name != "textureSize" {
            self.mark_unsigned(&v);
        }
        Ok(v)
    }

    /// Validates the texel offset argument of the `*Offset` texture builtins: it must be a
    /// constant `ivec2` (or `ivec3` for 3D) with every component in `[-8, 7]`.
    fn validate_texture_offset(
        &self,
        name: &str,
        kind: SamplerKind,
        args: &[Val],
    ) -> Result<(), String> {
        let index = match name {
            "textureOffset" | "textureProjOffset" => 1,
            "textureLodOffset" | "textureProjLodOffset" | "texelFetchOffset" => 2,
            "textureGradOffset" | "textureProjGradOffset" => 3,
            _ => return Ok(()),
        };
        let Some(offset) = args.get(index) else {
            return Ok(());
        };
        let dims = if kind.shape() == SamplerShape::Tex3D {
            3
        } else {
            2
        };
        if offset.ty != Ty::Vec(Kind::Int, dims) {
            return Err(format!("{name} offset must be an ivec{dims}"));
        }
        for lane in 0..offset.ty.lanes() {
            let component = Val::new(Ty::INT, Origin::Fixed, &[offset.lane(lane)]);
            let value = self
                .b
                .const_int(&component)
                .ok_or_else(|| format!("{name} offset must be a constant expression"))?;
            if !(-8..=7).contains(&value) {
                return Err(format!(
                    "{name} offset component {value} is outside the valid range [-8, 7]"
                ));
            }
        }
        Ok(())
    }

    /// Consumes a sampler lvalue path (`u_tex`, `u_tex[1]`, `block.m0`, `block.m[1]`) as its
    /// canonical name, with every index folded to its constant decimal value.
    #[optimize(size)]
    fn consume_sampler_name(&mut self) -> Result<String, String> {
        let mut name = self.toks.expect_ident()?;
        loop {
            if self.toks.eat(&Tok::Dot) {
                let field = self.toks.expect_ident()?;
                name.push('.');
                name.push_str(&field);
            } else if self.toks.eat(&Tok::LBracket) {
                let start = self.toks.pos;
                let index = self.expr()?;
                let end = self.toks.pos;
                self.toks.expect(&Tok::RBracket)?;
                if self.version == Version::Essl300
                    && (start..end).any(|i| {
                        matches!(self.toks.tok(i), Tok::Ident(word)
                            if self.unrolled_loop_vars.iter().any(|v| v == word.as_str()))
                    })
                {
                    return Err(
                        "GLSL ES 3.00 sampler array indices must be constant integral expressions"
                            .into(),
                    );
                }
                let i = self
                    .b
                    .const_int(&index)
                    .ok_or("a sampler array index must be constant")?;
                name.push('[');
                name.push_str(&i.to_string());
                name.push(']');
            } else {
                return Ok(name);
            }
        }
    }

    fn resolve_sampler(&mut self, name: &str) -> Result<(u8, SamplerKind), String> {
        let name = self.resolve_sampler_alias(name);
        let name = name.as_str();
        if let Some((slot, kind, _, _)) = self.find_sampler(name) {
            return Ok((slot, kind));
        }
        let trailing = name
            .rfind('[')
            .filter(|_| name.ends_with(']'))
            .and_then(|open| name.get(..open).map(|base| (open, base)));
        let Some((open, base_name)) = trailing else {
            return Err(err_unknown_sampler(name));
        };
        let Some((base, kind, _, len)) = self.find_sampler(base_name) else {
            return Err(err_unknown_sampler(name));
        };
        let i = name
            .get(open + 1..name.len() - 1)
            .and_then(|text| text.parse::<i64>().ok())
            .ok_or_else(|| err_unknown_sampler(name))?;
        let index = u8::try_from(i)
            .ok()
            .filter(|&index| u32::from(index) < len)
            .ok_or_else(|| err_sampler_index(i, base_name))?;
        let slot = base.checked_add(index).ok_or("too many samplers")?;
        Ok((slot, kind))
    }

    /// A cleared argument buffer from the pool, so a call allocates only at a new nesting depth.
    fn take_args(&mut self) -> Vec<Val> {
        self.arg_pool.pop().unwrap_or_else(|| Vec::with_capacity(4))
    }

    /// Captures a by-value argument before later argument side effects can change it.
    fn freeze_argument(&mut self, v: Val) -> Val {
        if v.origin != Origin::Var {
            return v;
        }
        let unsigned = self.is_unsigned(&v);
        let copy = self.b.copy(&v);
        if unsigned {
            self.mark_unsigned(&copy);
        }
        copy
    }

    /// Returns a finished argument buffer to the pool, keeping at most `MAX_ARG_POOL`.
    fn recycle_args(&mut self, mut args: Vec<Val>) {
        args.clear();
        if self.arg_pool.len() < MAX_ARG_POOL {
            self.arg_pool.push(args);
        }
    }

    /// Comma-separated arguments up to and including `)`.
    #[inline(never)]
    pub(super) fn value_args(&mut self) -> Result<Vec<Val>, String> {
        if self.toks.eat(&Tok::RParen) {
            return Ok(Vec::new());
        }
        let mut args = self.take_args();
        loop {
            args.push(self.assign()?);
            if !self.toks.eat(&Tok::Comma) {
                break;
            }
        }
        self.toks.expect(&Tok::RParen)?;
        Ok(args)
    }

    #[inline(never)]
    #[optimize(size)]
    fn user_call(&mut self, name: &str) -> Result<Val, String> {
        let call_pos = self.toks.pos;
        let count = self.argument_count();
        let (candidate_idx, candidate) = {
            let overloads = self
                .function_overloads(name)
                .ok_or_else(|| err_unknown_function(name))?;
            let idx = overloads
                .iter()
                .position(|f| f.params.len() == count)
                .ok_or_else(|| err_no_overload_arity(name, count))?;
            let candidate = overloads
                .get(idx)
                .ok_or_else(|| err_no_overload_arity(name, count))?
                .clone();
            (idx, candidate)
        };
        let mut args = Vec::with_capacity(count);
        for (i, param) in candidate.params.iter().enumerate() {
            if i > 0 {
                self.toks.expect(&Tok::Comma)?;
            }
            if let Some(kind) = param.sampler {
                let sampler = self.consume_sampler_name()?;
                let (slot, found) = self.resolve_sampler(&sampler)?;
                if found != kind {
                    return Err(err_sampler_argument(i + 1, name, kind, found));
                }
                args.push(Arg::Sampler(slot));
                continue;
            }
            args.push(match param.qual {
                ParamQual::In if self.b.type_contains_sampler(&param.ty) => {
                    let start = self.toks.pos;
                    let path = self.consume_sampler_name()?;
                    let end = self.toks.pos;
                    self.toks.pos = start;
                    let value = self.assign()?;
                    self.toks.pos = end;
                    Arg::ValuePath(value, path)
                }
                ParamQual::In => {
                    let value = self.assign()?;
                    let value = if i + 1 < count {
                        self.freeze_argument(value)
                    } else {
                        value
                    };
                    Arg::Value(value)
                }
                _ => Arg::Place(
                    self.required_place(|| format!("argument {} of '{name}' (out)", i + 1))?,
                ),
            });
        }
        self.toks.expect(&Tok::RParen)?;
        let chosen_idx = {
            let overloads = self
                .function_overloads(name)
                .ok_or_else(|| err_unknown_function(name))?;
            pick_overload_index(overloads, &args)
                .ok_or_else(|| err_no_overload_match(name, &args))?
        };
        let f = if chosen_idx == candidate_idx {
            candidate
        } else {
            self.function_overloads(name)
                .and_then(|overloads| overloads.get(chosen_idx))
                .cloned()
                .ok_or_else(|| err_no_overload_arity(name, count))?
        };
        if f.first_decl_pos >= call_pos {
            if self.frames.iter().any(|frame| frame.name == name) {
                return Err(err_self_recursion(name));
            }
            return Err(format!("function '{name}' is not declared before use"));
        }
        let result = self.inline(&f, args)?;
        let v = match result {
            Some(v) => v,
            None => {
                let v = self.b.alloc(&Ty::BOOL);
                self.void_regs.push(v.lane(0));
                v
            }
        };
        if f.ret_unsigned {
            self.mark_fresh_unsigned(&v);
        } else if f.ret.is_some_and(|ty| ty.kind() == Kind::Int) {
            self.clear_unsigned(&v);
        }
        Ok(v)
    }

    /// The number of top-level arguments from the cursor (just after `(`) to its `)`.
    fn argument_count(&self) -> usize {
        let mut depth = 0;
        let mut count = 0;
        let mut i = self.toks.pos;
        loop {
            match self.toks.tok(i) {
                Tok::RParen | Tok::Eof if depth == 0 => return count,
                Tok::LParen | Tok::LBracket => depth += 1,
                Tok::RParen | Tok::RBracket => depth -= 1,
                Tok::Comma if depth == 0 => count += 1,
                _ if count == 0 => count = 1,
                _ => {}
            }
            i += 1;
        }
    }

    /// Compiles `f`'s body in place of the call, with parameters bound to the arguments.
    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn inline(&mut self, f: &Function, args: Vec<Arg>) -> Result<Option<Val>, String> {
        if self.frames.iter().any(|fr| fr.body == f.body) {
            return Err(err_self_recursion(&f.name));
        }
        if self.frames.len() >= MAX_CALL_DEPTH {
            return Err(err_call_depth());
        }
        self.b.begin_inline()?;
        let saved_floor = self.b.enter_function();
        let mut saved_samplers: Vec<(String, Option<SamplerBinding>)> = Vec::new();
        let mut saved_aliases: Vec<(String, Option<String>)> = Vec::new();
        let mut out_places: Vec<(Val, Place)> = Vec::new();
        for (param, arg) in f.params.iter().zip(args) {
            if param.name.is_empty() {
                continue;
            }
            self.check_lanes(&param.ty, || {
                format!("parameter '{}' of '{}'", param.name, f.name)
            })?;
            if let Some(kind) = param.sampler {
                if let Arg::Sampler(slot) = arg {
                    let entry = (slot, kind, sampler_gl_type(kind), 1);
                    let previous = self.set_sampler(param.name.clone(), entry);
                    saved_samplers.push((param.name.clone(), previous));
                }
                continue;
            }
            match arg {
                Arg::Value(v) => self.bind_in_param(f, param, v)?,
                Arg::ValuePath(v, path) => {
                    let target = self.resolve_sampler_alias(&path);
                    let previous = self.set_sampler_alias(param.name.clone(), target);
                    saved_aliases.push((param.name.clone(), previous));
                    self.bind_in_param(f, param, v)?;
                }
                Arg::Place(place) => {
                    if place.ty() != param.ty {
                        return Err(err_out_arg_type(
                            &param.name,
                            &f.name,
                            &param.ty,
                            &place.ty(),
                        ));
                    }
                    // Registers keep the previous draw's values, so an `out` parameter the
                    // function never writes starts at zero. `declare` copies into fresh ones.
                    let temp = if param.qual == ParamQual::Out {
                        self.b.zero(&param.ty)
                    } else {
                        let temp = self.b.alloc(&param.ty);
                        let initial = self.b.load(&place)?;
                        let temp_place = self.b.place_of(&temp);
                        self.b.store(&temp_place, &initial)?;
                        temp
                    };
                    let binding = self.b.declare(param.name.clone(), temp, true);
                    if param.unsigned {
                        self.mark_unsigned(&binding.val);
                    } else if param.ty.kind() == Kind::Int {
                        self.clear_unsigned(&binding.val);
                    }
                    out_places.push((binding.val.clone(), place));
                }
                Arg::Sampler(_) => {}
            }
        }

        let early = self.return_shape(f);
        let slot = match &f.ret {
            Some(ty) if early => {
                let zero = self.b.zero(ty);
                Some(self.b.copy(&zero))
            }
            _ => None,
        };
        let running = early.then(|| self.b.new_flag(true));
        self.frames.push(Frame {
            name: f.name.clone(),
            body: f.body,
            ret_ty: f.ret.clone(),
            ret_unsigned: f.ret_unsigned,
            result: None,
            slot,
            running,
            loop_base: self.loops.len(),
            break_base: self.break_stack.len(),
        });
        let (saved_pos, saved_cleared) = (self.toks.pos, self.cleared.len());
        if !self.compiled_bodies.contains(&f.body) {
            self.compiled_bodies.push(f.body);
        }
        let prelude = f.name.starts_with(super::prelude::PREFIX);
        if prelude {
            self.prelude_depth += 1;
        }
        self.toks.pos = f.body;
        let body = self.shared_block();
        if prelude {
            self.prelude_depth -= 1;
        }
        self.toks.pos = saved_pos;
        self.cleared.truncate(saved_cleared);
        let frame = self.frames.pop().ok_or("missing call frame")?;
        self.b.leave_function(saved_floor);
        for (name, previous) in saved_samplers.into_iter().rev() {
            match previous {
                Some(entry) => {
                    self.set_sampler(name, entry);
                }
                None => {
                    self.remove_sampler(&name);
                }
            }
        }
        for (name, previous) in saved_aliases.into_iter().rev() {
            match previous {
                Some(target) => {
                    self.set_sampler_alias(name, target);
                }
                None => {
                    self.remove_sampler_alias(&name);
                }
            }
        }
        body?;
        for (value, place) in out_places {
            self.b.store(&place, &value)?;
        }
        self.b.check()?;
        match &f.ret {
            None => Ok(None),
            Some(ty) => frame
                .result
                .or(frame.slot)
                .map(Some)
                .ok_or_else(|| format!("'{}' must return a {ty}", f.name)),
        }
    }

    /// Binds a by-value call argument to its inlined parameter.
    fn bind_in_param(&mut self, f: &Function, param: &Param, v: Val) -> Result<(), String> {
        let mut v = self
            .b
            .coerce(&v, &param.ty)
            .map_err(|e| format!("argument '{}' of '{}': {e}", param.name, f.name))?;
        if self.b.const_lanes(&v).is_some() {
            let unsigned = self.is_unsigned(&v);
            let copy = self.b.copy(&v);
            if unsigned {
                self.mark_unsigned(&copy);
            } else if v.ty.kind() == Kind::Int {
                self.clear_unsigned(&copy);
            }
            v = copy;
        }
        if param.ty.kind() == Kind::Int && self.is_unsigned(&v) != param.unsigned {
            return Err(format!(
                "argument '{}' of '{}' mixes signed and unsigned integer types",
                param.name, f.name
            ));
        }
        let mutable = !param.constant && self.may_write(f.body + 1, f.end, &param.name);
        let owned = mutable || v.origin != Origin::Fixed;
        let binding = self.b.declare(param.name.clone(), v, mutable);
        if param.unsigned {
            if owned {
                self.mark_unsigned(&binding.val);
            }
        } else if param.ty.kind() == Kind::Int && owned {
            self.clear_unsigned(&binding.val);
        }
        Ok(())
    }

    /// True if the tokens in `from..to` may write the variable `name`.
    pub(crate) fn may_write(&self, from: usize, to: usize, name: &str) -> bool {
        let tok = |i: usize| self.toks.tok(i);
        (from..to).any(|i| {
            if !matches!(tok(i), Tok::Ident(s) if s == name) {
                return false;
            }
            if i > 0 && matches!(tok(i - 1), Tok::PlusPlus | Tok::MinusMinus) {
                return true;
            }
            let mut j = i + 1;
            loop {
                match tok(j) {
                    Tok::Dot => j += 2,
                    Tok::LBracket => {
                        let mut depth = 0;
                        while !matches!(tok(j), Tok::Eof) {
                            match tok(j) {
                                Tok::LBracket => depth += 1,
                                Tok::RBracket => depth -= 1,
                                _ => {}
                            }
                            j += 1;
                            if depth == 0 {
                                break;
                            }
                        }
                    }
                    _ => break,
                }
            }
            if matches!(
                tok(j),
                Tok::Eq
                    | Tok::PlusEq
                    | Tok::MinusEq
                    | Tok::StarEq
                    | Tok::SlashEq
                    | Tok::PercentEq
                    | Tok::AmpEq
                    | Tok::PipeEq
                    | Tok::CaretEq
                    | Tok::ShlEq
                    | Tok::ShrEq
                    | Tok::PlusPlus
                    | Tok::MinusMinus
            ) {
                return true;
            }
            i > 0
                && matches!(tok(i - 1), Tok::LParen | Tok::Comma)
                && self.enclosing_call_has_out(i)
        })
    }

    /// True if the token at `at` is an argument of a user function with an `out` parameter.
    fn enclosing_call_has_out(&self, at: usize) -> bool {
        let mut depth = 0;
        for i in (0..at).rev() {
            match self.toks.tok(i) {
                Tok::RParen => depth += 1,
                Tok::LParen if depth == 0 => {
                    let Some(Tok::Ident(callee)) = i.checked_sub(1).map(|k| self.toks.tok(k))
                    else {
                        return false;
                    };
                    return self.function_overloads(callee).is_some_and(|fs| {
                        fs.iter()
                            .any(|f| f.params.iter().any(|p| p.qual != ParamQual::In))
                    });
                }
                Tok::LParen => depth -= 1,
                _ => {}
            }
        }
        false
    }

    /// Whether the body returns from more than one place, so it needs an early-return slot.
    /// A trailing `return` that closes the body counts as the only return when nothing else
    /// returns; the count is only ever compared against that one.
    fn return_shape(&self, f: &Function) -> bool {
        let mut returns = 0usize;
        let mut last = None;
        for i in (f.body + 1..f.end).rev() {
            if self.is_return_tok(i) {
                returns += 1;
                last.get_or_insert(i);
            }
        }
        let Some(last) = last else { return false };
        let starts_statement = matches!(
            self.toks.tok(last - 1),
            Tok::Semi | Tok::LBrace | Tok::RBrace
        );
        let mut depth = 0i32;
        for i in f.body + 1..last {
            depth += self.brace_delta(i);
        }
        let top_level = depth == 0;
        let mut i = last;
        let mut parens = 0i32;
        while i < f.end {
            match self.toks.tok(i) {
                Tok::LParen => parens += 1,
                Tok::RParen => parens -= 1,
                Tok::Semi if parens == 0 => break,
                _ => {}
            }
            i += 1;
        }
        returns > usize::from(starts_statement && top_level && i + 1 == f.end)
    }

    /// Whether the token at `i` is the `return` keyword. Outlined so the scans in
    /// `return_shape` stay scalar; inlined, LLVM vectorises them into nine live v128 values
    /// that it then spills around every trap check.
    #[inline(never)]
    fn is_return_tok(&self, i: usize) -> bool {
        matches!(self.toks.tok(i), Tok::Ident(s) if s == "return")
    }

    /// Net brace depth contributed by the token at `i`, for `return_shape`'s scalar scan.
    #[inline(never)]
    fn brace_delta(&self, i: usize) -> i32 {
        match self.toks.tok(i) {
            Tok::LBrace => 1,
            Tok::RBrace => -1,
            _ => 0,
        }
    }
}

/// Special call forms reached through one runtime-indexed table: `wasm-opt -O3` inlines every
/// single-caller `#[inline(never)]` helper into `Compiler::call`, so table calls keep the user,
/// texture and bitfield lowering out of it.
type SpecialCallFn = fn(&mut Compiler, &str) -> Result<Val, String>;

fn call_user_handler(c: &mut Compiler, name: &str) -> Result<Val, String> {
    c.user_call(name)
}

fn call_texture_handler(c: &mut Compiler, name: &str) -> Result<Val, String> {
    c.texture_call(name)
}

fn call_modf_handler(c: &mut Compiler, _: &str) -> Result<Val, String> {
    c.modf_call()
}

fn call_frexp_handler(c: &mut Compiler, _: &str) -> Result<Val, String> {
    c.frexp_call()
}

fn call_bitfield_extract_handler(c: &mut Compiler, _: &str) -> Result<Val, String> {
    c.bitfield_extract_call()
}

fn call_bitfield_insert_handler(c: &mut Compiler, _: &str) -> Result<Val, String> {
    c.bitfield_insert_call()
}

fn call_prelude_handler(c: &mut Compiler, name: &str) -> Result<Val, String> {
    c.prelude_call(name)
}

const SPECIAL_CALLS: [SpecialCallFn; 7] = [
    call_user_handler,
    call_texture_handler,
    call_modf_handler,
    call_frexp_handler,
    call_bitfield_extract_handler,
    call_bitfield_insert_handler,
    call_prelude_handler,
];

fn pick_overload_index(overloads: &[Function], args: &[Arg]) -> Option<usize> {
    let fits = |f: &Function| {
        f.params.len() == args.len()
            && f.params
                .iter()
                .zip(args)
                .all(|(p, a)| match (p.sampler, a) {
                    (Some(_), Arg::Sampler(_)) => true,
                    (Some(_), _) | (None, Arg::Sampler(_)) => false,
                    (None, Arg::Value(v) | Arg::ValuePath(v, _)) => v.ty == p.ty,
                    (None, Arg::Place(place)) => place.ty() == p.ty,
                })
    };
    overloads.iter().position(fits)
}
