// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! GLSL ES 1.00 / 3.00 vertex & fragment shader parser and lowering.
//! The frontend parses one stage, resolves globals into the reflection tables, and lowers
//! `main` through the shared `Builder`. User functions, including overloads and `out`/`inout`
//! parameters, are inlined at each call, so recursion is rejected.

use crate::shader::builtins::SamplerKind;
use crate::shader::codegen::{Arith, Binding, Builder, Cmp, Kind, Origin, Place, Ty, Val};
use crate::shader::ir::{
    builtin_id, frag_out, vert_out, AttribDesc, BitOp, GlApi, GlType, Op, RawShader, ShaderReflection,
    ShaderStage, UniformDesc, VaryingDesc, MAX_ATTRIB_SLOTS, MAX_MRT_OUTPUTS, MAX_SAMPLERS,
    MAX_VARYING_SLOTS,
};
use std::borrow::Cow;

use crate::shader::lex::{describe, lex_into_stripping_directives, Cursor, Tok, Tokens};
use crate::shader::preprocess::{declared_version, preprocess};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Version {
    Essl100,
    Essl300,
}

/// Fast path for the common exact `#version` prefixes; unusual spacing, leading comments and
/// malformed directives fall back to the preprocessor's `declared_version`.
fn declared_version_fast(src: &str) -> Result<Option<u32>, String> {
    if let Some(rest) = src.strip_prefix("#version 300 es") {
        if rest.is_empty() || rest.as_bytes()[0].is_ascii_whitespace() {
            return Ok(Some(300));
        }
        return declared_version_slow(src);
    }
    if let Some(rest) = src.strip_prefix("#version 100") {
        let line_end = rest.find('\n').unwrap_or(rest.len());
        if rest.as_bytes()[..line_end].iter().all(|b| b.is_ascii_whitespace()) {
            return Ok(Some(100));
        }
        return declared_version_slow(src);
    }
    declared_version_slow(src)
}

/// Cold fallback for unusual `#version` spacing, leading comments or malformed directives.
#[cold]
#[inline(never)]
fn declared_version_slow(src: &str) -> Result<Option<u32>, String> {
    declared_version(src)
}

/// Compiles one shader stage to unoptimized bytecode with reflection.
pub fn compile_stage(src: &str, stage: ShaderStage, api: GlApi) -> Result<RawShader, String> {
    let version = match (api, declared_version_fast(src)?) {
        (GlApi::WebGl1, Some(300)) => {
            return Err(
                "line 1: WebGL 1 compiles GLSL ES 1.00 only; '#version 300 es' needs WebGL 2".into()
            );
        }
        (_, Some(300)) => Version::Essl300,
        _ => Version::Essl100,
    };
    let number = if version == Version::Essl300 { 300 } else { 100 };
    let (text, strip_directives) = prepare_source(src, number)?;
    let toks = lex_sized(&text, strip_directives)?;
    let mut c = Compiler::new(Cursor::new(toks), version, stage);
    match c.program() {
        Ok(()) => {
            let reflection = c.reflection();
            c.b.finish(stage, reflection)
        }
        Err(e) => Err(format!("line {}: {e}", c.toks.line())),
    }
}

/// GLSL averages about three source bytes per token; the cap keeps huge preprocessed
/// sources from over-reserving.
const TOKEN_BYTES_PER_TOK: usize = 3;
const MAX_TOKEN_RESERVE: usize = 8192;

/// Lexes like `lex`, but pre-sizes the token vectors from the source length.
fn lex_sized(src: &str, strip_directives: bool) -> Result<Tokens, String> {
    let reserve = (src.len() / TOKEN_BYTES_PER_TOK).min(MAX_TOKEN_RESERVE);
    let mut out = Tokens::default();
    out.toks.reserve(reserve);
    out.lines.reserve(reserve);
    if strip_directives {
        lex_into_stripping_directives(src, 1, &mut out)?;
    } else {
        crate::shader::lex::lex_into(src, 1, &mut out)?;
    }
    let line = out.lines.last().copied().unwrap_or(1);
    out.push(Tok::Eof, line);
    Ok(out)
}

/// True when `s` has a digit-started token ending in `u`/`U`, which ES 3.00 rewrites to
/// `uint (...)`. Conservative: comments or malformed numbers take the slow path too.
fn has_unsigned_literal(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.') {
                i += 1;
            }
            let last = bytes[i - 1];
            if last == b'u' || last == b'U' {
                return true;
            }
        } else {
            i += 1;
        }
    }
    false
}

/// Fast path for sources the preprocessor would only copy: no macros, conditionals or line
/// continuations, and at most the ignored directives (`#version`, `#extension`, `#pragma`,
/// `#line`). Returns whether the lexer must skip those directive lines.
fn fast_source(src: &str) -> Option<bool> {
    let bytes = src.as_bytes();
    let mut saw_directive = false;
    let mut seen_code = false;
    let mut i = 0;
    while i < bytes.len() {
        let line_start = i;
        while i < bytes.len() && bytes[i] != b'\n' {
            i += 1;
        }
        let trimmed = src[line_start..i].trim_start();
        if trimmed.starts_with('#') {
            let directive = trimmed[1..].trim_start();
            let name_len =
                directive.bytes().take_while(|b| b.is_ascii_alphanumeric() || *b == b'_').count();
            let name = &directive[..name_len];
            let ignorable = match name {
                "version" => !seen_code,
                "extension" | "pragma" | "line" | "" => true,
                _ => false,
            };
            if !ignorable {
                return None;
            }
            if name != "version" && !name.is_empty() {
                seen_code = true;
            }
            saw_directive = true;
        } else {
            if trimmed.as_bytes().contains(&b'#') {
                return None;
            }
            if !trimmed.is_empty() {
                seen_code = true;
            }
        }
        if i < bytes.len() {
            i += 1;
        }
    }
    Some(saw_directive)
}

/// Returns the text the lexer reads and whether it must skip ignored directive lines: `src`
/// itself when preprocessing would only copy it, or the preprocessed text otherwise.
fn prepare_source(src: &str, number: u32) -> Result<(Cow<'_, str>, bool), String> {
    if !src.is_ascii() {
        return Ok((Cow::Owned(preprocess_slow(src, number)?), false));
    }
    if src.as_bytes().contains(&b'\\') {
        return Ok((Cow::Owned(preprocess_slow(src, number)?), false));
    }
    if number >= 300 && has_unsigned_literal(src) {
        return Ok((Cow::Owned(preprocess_slow(src, number)?), false));
    }
    match fast_source(src) {
        Some(strip_directives) => Ok((Cow::Borrowed(src), strip_directives)),
        None => Ok((Cow::Owned(preprocess_slow(src, number)?), false)),
    }
}

/// Outlined so the preprocessor stays out of `compile_stage`'s hot path; the extra call sites
/// keep wasm-opt's single-caller inliner from folding it back in.
#[cold]
#[inline(never)]
fn preprocess_slow(src: &str, number: u32) -> Result<String, String> {
    preprocess(src, number)
}

/// Inlined calls nest at most this deep; GLSL ES has no recursion.
const MAX_CALL_DEPTH: usize = 32;

/// Nested statements and expressions stop here, so a pathological source fails cleanly.
const MAX_PARSE_DEPTH: usize = 128;

/// Callee names up to this length are copied to the stack instead of the heap.
const MAX_STACK_IDENT: usize = 24;

/// Most call-argument buffers kept for reuse across calls in one stage.
const MAX_ARG_POOL: usize = 8;

/// Largest array length a declaration or constructor may request.
const MAX_ARRAY_LEN: u32 = 4096;

/// std140 places every array element on a 16-byte (four `f32`) boundary.
const STD140_STRIDE: u32 = 4;

/// A sampler binding: first texture unit, kind, reflection type, and array length.
pub(crate) type SamplerBinding = (u8, SamplerKind, GlType, u32);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ParamQual {
    In,
    Out,
    InOut,
}

#[derive(Clone)]
pub(crate) struct Param {
    pub name: String,
    pub ty: Ty,
    pub qual: ParamQual,
    /// Set for a `sampler2D` / `samplerCube` parameter, which binds a texture unit.
    pub sampler: Option<SamplerKind>,
    /// True for a `uint` / `uvec*` parameter, whose `>>` is a logical shift.
    pub unsigned: bool,
}

#[derive(Clone)]
pub(crate) struct Function {
    pub name: String,
    pub ret: Option<Ty>,
    /// True when the declared return type is `uint` / `uvec*`.
    pub ret_unsigned: bool,
    pub params: Vec<Param>,
    /// Token index of the body's `{` and its matching `}`.
    pub body: usize,
    pub end: usize,
}

/// An inlined call being compiled.
pub(crate) struct Frame {
    pub name: String,
    /// `Function::body` of the inlined overload: overloads share a name but not a body.
    pub body: usize,
    pub ret_ty: Option<Ty>,
    /// The return value: one register set when the body has a single closing `return`,
    /// otherwise a slot every `return` stores into.
    pub result: Option<Val>,
    pub slot: Option<Val>,
    /// True for lanes that have not returned, when a `return` can come before the end of
    /// the body.
    pub running: Option<u16>,
    /// `loops.len()` at the call: loops below belong to callers.
    pub loop_base: usize,
    /// `break_stack.len()` at the call: break targets below belong to callers.
    pub break_base: usize,
}

/// Exit flags of a loop, present when its body can `break` or `continue`.
pub(crate) struct LoopFrame {
    pub looping: Option<u16>,
    pub iterating: Option<u16>,
}

/// What a `break` terminates: the innermost enclosing loop or switch.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum BreakScope {
    Loop,
    Switch,
}

/// An open `switch`: `broken` is false for the lanes that executed its `break`.
pub(crate) struct SwitchFrame {
    pub broken: u16,
}

/// One `case C:` or `default:` label: its token position and where its body starts.
pub(crate) struct CaseLabel {
    pub label_pos: usize,
    pub body_start: usize,
    pub value: Option<Val>,
}

/// One group of a `switch` whose bodies cannot fall through, for lowering as an `if`/`else`
/// chain: the labels sharing the body, its token range, and a trailing `break` to skip.
pub(crate) struct SwitchGroup {
    pub labels: std::ops::Range<usize>,
    pub body_start: usize,
    pub body_end: usize,
    pub break_at: Option<usize>,
    pub is_default: bool,
}

/// Storage and interpolation qualifiers on a declaration.
#[derive(Default, Clone)]
pub(crate) struct Qualifiers {
    pub constant: bool,
    pub uniform: bool,
    pub input: bool,
    pub output: bool,
    pub attribute: bool,
    pub varying: bool,
    pub flat: bool,
    pub invariant: bool,
    pub location: Option<u32>,
    pub std140: bool,
}

/// The suffix on a declarator: no array, a sized array, or `[]` (length from the initializer).
pub(crate) enum ArraySuffix {
    None,
    Sized(u32),
    Unsized,
}

/// Builtin identifiers mentioned anywhere in the token stream.
#[derive(Default)]
struct BuiltinUses {
    point_size: bool,
    vertex_id: bool,
    instance_id: bool,
    frag_coord: bool,
    front_facing: bool,
    point_coord: bool,
    frag_depth: bool,
    frag_depth_ext: bool,
    max_vertex_attribs: bool,
    max_texture_image_units: bool,
    max_combined_texture_image_units: bool,
    max_draw_buffers: bool,
    max_vertex_uniform_vectors: bool,
    max_fragment_uniform_vectors: bool,
    max_varying_vectors: bool,
    depth_range: bool,
    /// Constant indices written through `gl_FragData[i]`.
    frag_data: Vec<usize>,
    /// Index of the closing `Tok::Eof`.
    token_end: usize,
}

pub(crate) struct Compiler {
    pub toks: Cursor,
    pub b: Builder,
    pub version: Version,
    pub stage: ShaderStage,
    pub functions: Vec<(String, Vec<Function>)>,
    pub frames: Vec<Frame>,
    pub loops: Vec<LoopFrame>,
    /// Loops and switches in lexical order, for `break` target resolution.
    pub break_stack: Vec<BreakScope>,
    /// Open `switch` statements in lexical order.
    pub switch_frames: Vec<SwitchFrame>,
    /// Flags cleared by `break`, `continue` and early `return` compiled so far.
    pub cleared: Vec<u16>,
    pub attribs: Vec<AttribDesc>,
    pub uniforms: Vec<UniformDesc>,
    pub varyings: Vec<VaryingDesc>,
    pub uniform_f32: u16,
    pub sampler_count: u8,
    /// Sampler uniforms: name -> (first texture unit, kind, reflection type, array length).
    pub samplers: Vec<(String, SamplerBinding)>,
    pub uses_discard: bool,
    /// Fragment color outputs: variable name and first `StoreOutput` slot.
    pub color_out: Vec<(String, u16)>,
    /// `gl_FragData[i]` registers for the indices the source writes.
    pub frag_data: Vec<(usize, Val)>,
    /// Vertex varyings to store when `main` finishes: index into `varyings`, scalar slot, type.
    pub varying_out: Vec<(usize, u16, Ty)>,
    pub attrib_index: u32,
    pub varying_slots: u16,
    pub point_size: bool,
    pub main_live: Option<u16>,
    pub frag_coord: bool,
    /// Register holding the writable `gl_FragDepth` / `gl_FragDepthEXT` builtin.
    pub frag_depth: Option<u16>,
    /// True when the fragment stage writes `gl_FragDepth` / `gl_FragDepthEXT`.
    pub writes_frag_depth: bool,
    /// Bitset of registers that hold a `uint` / `uvec*` value, so `>>` lowers to `BitOp::UShr`.
    pub unsigned: Vec<u64>,
    /// Current statement/expression nesting, capped at `MAX_PARSE_DEPTH`.
    depth: usize,
    /// Body tokens times trips the remaining unrolled loops may still compile.
    pub unroll_tokens_remaining: usize,
    /// Reusable call-argument buffers, one per nested call depth.
    arg_pool: Vec<Vec<Val>>,
}

impl Compiler {
    pub(crate) fn new(toks: Cursor, version: Version, stage: ShaderStage) -> Self {
        Self {
            toks,
            b: Builder::new(),
            version,
            stage,
            functions: Vec::new(),
            frames: Vec::new(),
            loops: Vec::new(),
            break_stack: Vec::new(),
            switch_frames: Vec::new(),
            cleared: Vec::new(),
            attribs: Vec::new(),
            uniforms: Vec::with_capacity(8),
            varyings: Vec::new(),
            uniform_f32: 0,
            sampler_count: 0,
            samplers: Vec::new(),
            uses_discard: false,
            color_out: Vec::new(),
            frag_data: Vec::new(),
            varying_out: Vec::new(),
            attrib_index: 0,
            varying_slots: 0,
            point_size: false,
            main_live: None,
            frag_coord: false,
            frag_depth: None,
            writes_frag_depth: false,
            unsigned: Vec::new(),
            depth: 0,
            unroll_tokens_remaining: UNROLL_TOKEN_BUDGET,
            arg_pool: Vec::new(),
        }
    }

    /// Enters one nesting level; the caller must pair it with `leave_depth`.
    fn enter_depth(&mut self) -> Result<(), String> {
        if self.depth >= MAX_PARSE_DEPTH {
            return Err(format!("statements and expressions nest deeper than {MAX_PARSE_DEPTH}"));
        }
        self.depth += 1;
        Ok(())
    }

    fn leave_depth(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn check_lanes(&self, ty: &Ty, what: impl FnOnce() -> String) -> Result<(), String> {
        if ty.checked_lanes().map_or(true, |n| n > u16::MAX as usize) {
            return Err(err_lanes_too_many(&what(), ty));
        }
        Ok(())
    }

    /// `uint` / `uvec2..4`: the only type names whose right shift is logical.
    fn is_unsigned_name(name: &str) -> bool {
        name == "uint" || matches!(name, "uvec2" | "uvec3" | "uvec4")
    }

    /// `int` / `ivec2..4`: a signed integer type that drops an unsigned tag on its registers.
    fn is_signed_int_name(name: &str) -> bool {
        name == "int" || matches!(name, "ivec2" | "ivec3" | "ivec4")
    }

    fn mark_unsigned(&mut self, v: &Val) {
        for &r in v.lanes() {
            let word = usize::from(r) >> 6;
            if word >= self.unsigned.len() {
                self.unsigned.resize(word + 1, 0);
            }
            self.unsigned[word] |= 1u64 << (r & 63);
        }
    }

    /// Tags `v` only when it owns fresh registers: a constant is shared by bit pattern with
    /// signed literals, and a variable's registers belong to its own declared type.
    fn mark_fresh_unsigned(&mut self, v: &Val) {
        if v.origin == Origin::Fresh {
            self.mark_unsigned(v);
        }
    }

    fn clear_unsigned(&mut self, v: &Val) {
        for &r in v.lanes() {
            if let Some(word) = self.unsigned.get_mut(usize::from(r) >> 6) {
                *word &= !(1u64 << (r & 63));
            }
        }
    }

    fn is_unsigned(&self, v: &Val) -> bool {
        v.lanes().iter().all(|&r| {
            self.unsigned
                .get(usize::from(r) >> 6)
                .is_some_and(|word| (word >> (r & 63)) & 1 != 0)
        })
    }

    /// Advances past a non-Eof token without cloning it.
    fn advance(&mut self) {
        self.toks.pos += 1;
    }

    /// `Cursor::skip_balanced` without cloning every token it walks.
    fn skip_balanced_toks(&mut self, open: &Tok, close: &Tok) -> Result<usize, String> {
        if *self.toks.peek() != *open {
            return Err(format!("expected {}, found {}", describe(open), describe(self.toks.peek())));
        }
        let mut i = self.toks.pos + 1;
        let mut depth = 1;
        loop {
            let t = self.toks.tok(i);
            if *t == Tok::Eof {
                self.toks.pos = i;
                return Err(format!("unclosed {}", describe(open)));
            }
            if *t == *open {
                depth += 1;
            } else if *t == *close {
                depth -= 1;
                if depth == 0 {
                    self.toks.pos = i + 1;
                    return Ok(i);
                }
            }
            i += 1;
        }
    }

    /// Tags a freshly computed integer result whose GLSL type follows an unsigned operand, so
    /// `(p + 0u) >> 24u`, `(h * K) >> k`, `-u`, `c ? u : u` and `u[i]` all keep a logical `>>`.
    /// Only fresh registers are tagged: a shared one belongs to its own declared type.
    fn keep_unsigned(&mut self, v: Val, operands: &[&Val]) -> Val {
        if v.ty.kind() == Kind::Int && operands.iter().any(|o| self.is_unsigned(o)) {
            self.mark_fresh_unsigned(&v);
        }
        v
    }

    /// Lowers a bitwise op: `>>` on an unsigned left operand is logical, and the result stays
    /// unsigned because a shift's type follows its left operand while `&`, `|` and `^` are
    /// unsigned when either side is.
    fn bitwise_typed(&mut self, op: BitOp, a: &Val, b: &Val) -> Result<Val, String> {
        let unsigned = match op {
            BitOp::Shl | BitOp::Shr => self.is_unsigned(a),
            _ => self.is_unsigned(a) || self.is_unsigned(b),
        };
        let op = if unsigned && op == BitOp::Shr { BitOp::UShr } else { op };
        let v = self.b.bitwise(op, a, b)?;
        if unsigned {
            self.mark_unsigned(&v);
        }
        Ok(v)
    }

    fn program(&mut self) -> Result<(), String> {
        self.collect()?;
        self.predeclare()?;
        let main = self.find_function("main", 0).ok_or("no 'void main()' found")?;
        self.toks.pos = main.body;
        self.b.push_scope();
        let r = self.block();
        self.b.pop_scope();
        r?;
        self.store_stage_outputs()
    }

    fn reflection(&mut self) -> ShaderReflection {
        let varyings = self.active_varyings();
        ShaderReflection {
            attributes: std::mem::take(&mut self.attribs),
            uniforms: std::mem::take(&mut self.uniforms),
            varyings,
            uniform_f32_count: self.uniform_f32,
            sampler_count: self.sampler_count,
            uses_discard: self.uses_discard,
            color_output_count: self.color_output_count(),
            trivial: None,
            builtin_mask: 0,
            // Recomputed from `ops` by `optimize_and_verify` and `RawShader::unoptimized`.
            needs_quad_neighbours: false,
            writes_frag_depth: self.writes_frag_depth,
        }
    }

    /// Fragment inputs that appear only in their declaration are not statically used, so
    /// GLSL ES 1.00 §4.3.5 and 3.00 §4.3.4 let them link without a matching vertex output.
    fn active_varyings(&mut self) -> Vec<VaryingDesc> {
        if self.stage != ShaderStage::Fragment {
            return std::mem::take(&mut self.varyings);
        }
        if self.varyings.is_empty() {
            return Vec::new();
        }
        // Typical shaders fit the fixed array; larger declarations fall back to a `Vec`.
        let mut stack_counts = [0u32; MAX_VARYING_SLOTS];
        let mut heap_counts = Vec::new();
        let counts: &mut [u32] = if self.varyings.len() <= MAX_VARYING_SLOTS {
            &mut stack_counts[..self.varyings.len()]
        } else {
            heap_counts.resize(self.varyings.len(), 0);
            &mut heap_counts[..]
        };
        let mut pending = self.varyings.len();
        let mut i = 0;
        loop {
            match self.toks.tok(i) {
                Tok::Eof => break,
                Tok::Ident(s) => {
                    for (v, count) in self.varyings.iter().zip(counts.iter_mut()) {
                        if v.name.as_bytes() == s.as_bytes() {
                            *count += 1;
                            if *count == 2 {
                                pending -= 1;
                            }
                        }
                    }
                    if pending == 0 {
                        break;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        let mut i = 0;
        self.varyings.retain(|_| {
            let used = counts[i] > 1;
            i += 1;
            used
        });
        std::mem::take(&mut self.varyings)
    }

    fn color_output_count(&self) -> u8 {
        let from_outs = self.color_out.iter().map(|(_, slot)| (*slot / 4) as u8 + 1).max().unwrap_or(0);
        let from_data = self.frag_data.iter().map(|(i, _)| *i as u8 + 1).max().unwrap_or(0);
        from_outs.max(from_data).max(1)
    }

    pub(crate) fn find_function(&self, name: &str, params: usize) -> Option<&Function> {
        self.function_overloads(name)?.iter().find(|f| f.params.len() == params)
    }

    fn function_overloads(&self, name: &str) -> Option<&[Function]> {
        self.functions.iter().find(|(n, _)| n == name).map(|(_, fs)| fs.as_slice())
    }

    fn find_sampler(&self, name: &str) -> Option<SamplerBinding> {
        self.samplers.iter().find(|(n, _)| n == name).map(|(_, binding)| *binding)
    }

    /// Replaces an existing sampler binding of `name` and returns it, or pushes a new one.
    fn set_sampler(&mut self, name: String, binding: SamplerBinding) -> Option<SamplerBinding> {
        if let Some((_, existing)) = self.samplers.iter_mut().find(|(n, _)| *n == name) {
            return Some(std::mem::replace(existing, binding));
        }
        self.samplers.push((name, binding));
        None
    }

    fn remove_sampler(&mut self, name: &str) -> Option<SamplerBinding> {
        let index = self.samplers.iter().position(|(n, _)| n == name)?;
        Some(self.samplers.remove(index).1)
    }

    // -- Top-level collection ---------------------------------------------------------------

    /// Records functions, structs, globals, uniforms and stage inputs/outputs.
    fn collect(&mut self) -> Result<(), String> {
        while !self.toks.at_end() {
            if self.toks.eat_ident("precision") {
                self.skip_to_semi();
                continue;
            }
            if self.toks.is_ident("struct") {
                self.struct_declaration()?;
                continue;
            }
            let start = self.toks.pos;
            let quals = self.qualifiers()?;
            if quals.invariant && matches!(self.toks.peek(), Tok::Ident(_)) && *self.toks.peek_at(1) == Tok::Semi {
                self.advance();
                self.advance();
                continue;
            }
            if self.toks.is_ident("struct") {
                self.struct_declaration()?;
                continue;
            }
            if quals.uniform && matches!(self.toks.peek(), Tok::Ident(_)) && *self.toks.peek_at(1) == Tok::LBrace {
                self.uniform_block(&quals)?;
                continue;
            }
            let mut type_buf = [0u8; MAX_STACK_IDENT];
            let type_owned;
            let type_name: &str = match self.toks.peek() {
                Tok::Ident(s) if s.len() <= MAX_STACK_IDENT => {
                    let len = s.len();
                    type_buf[..len].copy_from_slice(s.as_bytes());
                    self.advance();
                    match std::str::from_utf8(&type_buf[..len]) {
                        Ok(word) => word,
                        Err(_) => unreachable!(),
                    }
                }
                Tok::Ident(_) => {
                    type_owned = self.toks.expect_ident()?;
                    &type_owned
                }
                _ => return self.toks.expect_ident().map(|_| ()),
            };
            if let Some(kind) = sampler_kind(type_name) {
                if !quals.uniform {
                    return Err(format!("'{type_name}' can only be a uniform"));
                }
                if sampler_requires_es3(kind) {
                    self.require_es3_sampler(type_name)?;
                }
                self.sampler_uniform_declaration(kind)?;
                continue;
            }
            let ty = if type_name == "void" { None } else { Some(self.type_named(type_name)?) };
            if matches!(self.toks.peek(), Tok::Ident(_)) && *self.toks.peek_at(1) == Tok::LParen {
                self.function(ty, Self::is_unsigned_name(type_name))?;
                continue;
            }
            let ty = ty.ok_or("variables cannot be void")?;
            if quals.uniform {
                self.uniform_declaration(type_name, &ty, &quals)?;
            } else if quals.attribute || (quals.input && self.stage == ShaderStage::Vertex) {
                self.require_es1_only_attribute()?;
                self.attribute_declaration(type_name, &ty, &quals)?;
            } else if (quals.varying && self.stage == ShaderStage::Vertex)
                || (quals.output && self.stage == ShaderStage::Vertex)
            {
                self.varying_out_declaration(type_name, &ty, &quals)?;
            } else if (quals.varying && self.stage == ShaderStage::Fragment)
                || (quals.input && self.stage == ShaderStage::Fragment)
            {
                self.varying_in_declaration(type_name, &ty, &quals)?;
            } else if quals.output && self.stage == ShaderStage::Fragment {
                self.color_output_declaration(type_name, &ty, &quals)?;
            } else {
                self.toks.pos = start;
                self.declaration()?;
            }
        }
        Ok(())
    }

    fn require_es1_only_attribute(&self) -> Result<(), String> {
        if self.version == Version::Essl300 && self.stage == ShaderStage::Vertex && self.toks.is_ident("attribute")
        {
            return Err("'attribute' needs GLSL ES 1.00; use 'in'".into());
        }
        Ok(())
    }

    fn function(&mut self, ret: Option<Ty>, ret_unsigned: bool) -> Result<(), String> {
        let name = self.toks.expect_ident()?;
        self.toks.expect(&Tok::LParen)?;
        let mut params = Vec::new();
        if self.toks.is_ident("void") && *self.toks.peek_at(1) == Tok::RParen {
            self.advance();
        }
        while *self.toks.peek() != Tok::RParen && !self.toks.at_end() {
            let mut qual = ParamQual::In;
            loop {
                match self.toks.peek() {
                    Tok::Ident(q) if q == "out" => qual = ParamQual::Out,
                    Tok::Ident(q) if q == "inout" => qual = ParamQual::InOut,
                    Tok::Ident(q)
                        if matches!(
                            q.as_bytes(),
                            b"in" | b"const" | b"highp" | b"mediump" | b"lowp"
                        ) => {}
                    _ => break,
                }
                self.advance();
            }
            let mut type_buf = [0u8; MAX_STACK_IDENT];
            let type_owned;
            let type_name: &str = match self.toks.peek() {
                Tok::Ident(s) if s.len() <= MAX_STACK_IDENT => {
                    let len = s.len();
                    type_buf[..len].copy_from_slice(s.as_bytes());
                    self.advance();
                    match std::str::from_utf8(&type_buf[..len]) {
                        Ok(word) => word,
                        Err(_) => unreachable!(),
                    }
                }
                Tok::Ident(_) => {
                    type_owned = self.toks.expect_ident()?;
                    &type_owned
                }
                _ => return self.toks.expect_ident().map(|_| ()),
            };
            let sampler = sampler_kind(type_name);
            if let Some(kind) = sampler {
                if sampler_requires_es3(kind) {
                    self.require_es3_sampler(type_name)?;
                }
            }
            if sampler.is_some() && qual != ParamQual::In {
                return Err(format!("a '{type_name}' parameter cannot be 'out' or 'inout'"));
            }
            if sampler.is_some() && *self.toks.peek() == Tok::LBracket {
                return Err(format!("a '{type_name}' parameter cannot be an array"));
            }
            let ty = if sampler.is_some() { Ty::INT } else { self.type_named(type_name)? };
            let ty = self.with_array(ty)?;
            let name = match self.toks.peek() {
                Tok::Ident(_) => self.toks.expect_ident()?,
                _ => String::new(),
            };
            let ty = self.with_array(ty)?;
            let unsigned = Self::is_unsigned_name(type_name);
            params.push(Param { name, ty, qual, sampler, unsigned });
            if !self.toks.eat(&Tok::Comma) {
                break;
            }
        }
        self.toks.expect(&Tok::RParen)?;
        if self.toks.eat(&Tok::Semi) {
            return Ok(()); // a prototype
        }
        let body = self.toks.pos;
        let end = self.skip_balanced_toks(&Tok::LBrace, &Tok::RBrace)?;
        let key = name.clone();
        let f = Function { name, ret, ret_unsigned, params, body, end };
        if let Some((_, overloads)) = self.functions.iter_mut().find(|(n, _)| *n == key) {
            overloads.push(f);
        } else {
            self.functions.push((key, vec![f]));
        }
        Ok(())
    }

    fn uniform_block(&mut self, quals: &Qualifiers) -> Result<(), String> {
        self.require_es3("a uniform block")?;
        let block = self.toks.expect_ident()?;
        self.toks.expect(&Tok::LBrace)?;
        let mut fields = Vec::new();
        while *self.toks.peek() != Tok::RBrace && !self.toks.at_end() {
            let _ = self.qualifiers()?;
            let type_name = self.toks.expect_ident()?;
            let ty = self.type_named(&type_name)?;
            let ty = self.with_array(ty)?;
            loop {
                let field = self.toks.expect_ident()?;
                let ty = self.with_array(ty.clone())?;
                fields.push((field, ty));
                if !self.toks.eat(&Tok::Comma) {
                    break;
                }
            }
            self.toks.expect(&Tok::Semi)?;
        }
        self.toks.expect(&Tok::RBrace)?;
        let instance = match self.toks.peek() {
            Tok::Ident(_) => Some(self.toks.expect_ident()?),
            _ => None,
        };
        self.toks.expect(&Tok::Semi)?;
        let _ = quals;
        let block_ty = self.b.define_struct(&block, fields)?;
        // The block starts on a vec4 boundary and every member follows std140 alignment.
        let base = std140_round_up(u32::from(self.uniform_f32), STD140_STRIDE);
        let layout = self.std140_layout(&block_ty)?;
        let end = base.checked_add(layout.size).ok_or("uniform block is too large")?;
        self.uniform_f32 = u16::try_from(end).map_err(|_| "uniform block is too large".to_string())?;
        match instance {
            Some(name) => {
                let value = self.std140_value(&block, &block_ty, base, Some(&block))?;
                self.b.declare(name, value, false);
            }
            None => {
                // Block members are visible unqualified; bind each one to its own uniform range.
                let fields = self
                    .b
                    .struct_def(&block_ty)
                    .map(|def| def.fields.clone())
                    .ok_or("unknown uniform block")?;
                let mut offset = base;
                for field in fields {
                    let field_layout = self.std140_layout(&field.ty)?;
                    offset = std140_round_up(offset, field_layout.align);
                    let name = format!("{block}.{}", field.name);
                    let value = self.std140_value(&name, &field.ty, offset, Some(&block))?;
                    self.b.declare(field.name.clone(), value, false);
                    offset = offset.checked_add(field_layout.size).ok_or("uniform block is too large")?;
                }
            }
        }
        Ok(())
    }

    /// std140 alignment and size of `ty`, in `f32` slots.
    fn std140_layout(&self, ty: &Ty) -> Result<Std140, String> {
        Ok(match ty {
            Ty::Vec(_, n) => Std140 {
                align: match n {
                    1 => 1,
                    2 => 2,
                    _ => STD140_STRIDE,
                },
                size: u32::from(*n),
            },
            Ty::Mat { cols, .. } => Std140 { align: STD140_STRIDE, size: STD140_STRIDE * u32::from(*cols) },
            Ty::Array { elem, len } => {
                let inner = self.std140_layout(elem)?;
                let stride = std140_round_up(inner.size, STD140_STRIDE);
                let size = stride.checked_mul(*len).ok_or("uniform block is too large")?;
                Std140 { align: STD140_STRIDE, size }
            }
            Ty::Struct { .. } => {
                let def = self.b.struct_def(ty).ok_or("unknown struct")?;
                let mut offset = 0u32;
                let mut align = 1u32;
                for field in &def.fields {
                    let field_layout = self.std140_layout(&field.ty)?;
                    offset = std140_round_up(offset, field_layout.align);
                    offset = offset.checked_add(field_layout.size).ok_or("uniform block is too large")?;
                    align = align.max(field_layout.align);
                }
                Std140 { align: align.max(STD140_STRIDE), size: std140_round_up(offset, STD140_STRIDE) }
            }
        })
    }

    /// Loads a std140 block value and records one uniform entry per flattened leaf.
    fn std140_value(&mut self, name: &str, ty: &Ty, base: u32, block: Option<&str>) -> Result<Val, String> {
        if let Some(fields) = self.b.struct_def(ty).map(|def| def.fields.clone()) {
            let mut parts = Vec::with_capacity(fields.len());
            let mut offset = base;
            for field in fields {
                let field_layout = self.std140_layout(&field.ty)?;
                offset = std140_round_up(offset, field_layout.align);
                let field_name = format!("{name}.{}", field.name);
                parts.push(self.std140_value(&field_name, &field.ty, offset, block)?);
                offset = offset.checked_add(field_layout.size).ok_or("uniform block is too large")?;
            }
            return self.b.join(ty, &parts);
        }
        match ty {
            Ty::Array { elem, len } => {
                let element_layout = self.std140_layout(elem)?;
                let stride = std140_round_up(element_layout.size, STD140_STRIDE);
                let mut parts = Vec::with_capacity(*len as usize);
                let mut offset = base;
                if self.b.struct_def(elem).is_none() {
                    let stride = u16::try_from(stride).map_err(|_| "uniform block is too large".to_string())?;
                    self.record_uniform(name, ty, base, block, stride)?;
                }
                for i in 0..*len {
                    let element = format!("{name}[{i}]");
                    let value = if self.b.struct_def(elem).is_some() {
                        self.std140_value(&element, elem, offset, block)?
                    } else {
                        self.std140_scalar(&element, elem, offset)?
                    };
                    parts.push(value);
                    offset = offset.checked_add(stride).ok_or("uniform block is too large")?;
                }
                self.b.join(ty, &parts)
            }
            Ty::Mat { .. } => {
                self.record_uniform(name, ty, base, block, 0)?;
                self.std140_scalar(name, ty, base)
            }
            _ => {
                self.record_uniform(name, ty, base, block, 0)?;
                self.std140_scalar(name, ty, base)
            }
        }
    }

    /// Loads one scalar, vector or matrix at std140 offset `base`; matrix columns are strided.
    fn std140_scalar(&mut self, _name: &str, ty: &Ty, base: u32) -> Result<Val, String> {
        let Ty::Mat { cols, rows } = ty else {
            let offset = u16::try_from(base).map_err(|_| "uniform block is too large".to_string())?;
            return Ok(self.b.uniform_value(ty, offset));
        };
        let mut parts = Vec::with_capacity(u32::from(*cols) as usize);
        for column in 0..u32::from(*cols) {
            let offset = base.checked_add(column * STD140_STRIDE).ok_or("uniform block is too large")?;
            let offset = u16::try_from(offset).map_err(|_| "uniform block is too large".to_string())?;
            parts.push(self.b.uniform_value(&Ty::vec(*rows), offset));
        }
        self.b.join(ty, &parts)
    }

    fn record_uniform(
        &mut self,
        name: &str,
        ty: &Ty,
        base: u32,
        block: Option<&str>,
        array_stride: u16,
    ) -> Result<(), String> {
        let offset = u16::try_from(base).map_err(|_| "uniform block is too large".to_string())?;
        let (elem, array_len, is_array) = match ty {
            Ty::Array { elem, len } => (elem.as_ref(), *len, true),
            _ => (ty, 1, false),
        };
        self.uniforms.push(UniformDesc {
            name: name.to_string(),
            ty: gl_type_of(elem),
            array_len,
            is_array,
            offset,
            sampler_slot: None,
            block_name: block.map(str::to_string),
            array_stride,
            is_std140: block.is_some(),
        });
        Ok(())
    }

    /// Reserves `ty`'s scalars in the flat uniform buffer, records reflection, and loads it.
    fn flatten_uniform_value(&mut self, name: String, ty: &Ty, block: Option<&str>) -> Result<Val, String> {
        if let Some(fields) = self.b.struct_def(ty).map(|def| def.fields.clone()) {
            let mut parts = Vec::with_capacity(fields.len());
            for field in fields {
                let field_name = format!("{name}.{}", field.name);
                parts.push(self.flatten_uniform_value(field_name, &field.ty, block)?);
            }
            return self.b.join(ty, &parts);
        }
        if let Ty::Array { elem, len } = ty {
            if self.b.struct_def(elem).is_some() {
                let mut parts = Vec::with_capacity(*len as usize);
                for i in 0..*len {
                    let element = format!("{name}[{i}]");
                    parts.push(self.flatten_uniform_value(element, elem, block)?);
                }
                return self.b.join(ty, &parts);
            }
        }
        let (elem, len): (&Ty, u32) = match ty {
            Ty::Array { elem, len } => (elem.as_ref(), *len),
            _ => (ty, 1),
        };
        let is_array = matches!(ty, Ty::Array { .. });
        let total = elem.lanes() * len as usize;
        let offset = self.uniform_f32;
        self.uniform_f32 = self
            .uniform_f32
            .checked_add(u16::try_from(total).map_err(|_| "uniform is too large".to_string())?)
            .ok_or("too many uniform scalars")?;
        self.uniforms.push(UniformDesc {
            name,
            ty: gl_type_of(elem),
            array_len: len,
            is_array,
            offset,
            sampler_slot: None,
            block_name: block.map(str::to_string),
            array_stride: 0,
            is_std140: false,
        });
        Ok(self.b.uniform_value(ty, offset))
    }

    fn uniform_declaration(&mut self, type_name: &str, ty: &Ty, quals: &Qualifiers) -> Result<(), String> {
        loop {
            let name = self.toks.expect_ident()?;
            let array = self.array_suffix()?;
            let is_array = matches!(array, ArraySuffix::Sized(_));
            let (ty, len) = self.apply_array(ty, array, None)?;
            self.check_lanes(&ty, || format!("uniform '{name}'"))?;
            if let Some(kind) = sampler_kind(type_name) {
                self.sampler_uniform(name, kind, len, is_array)?;
            } else {
                let _ = quals;
                let value = self.flatten_uniform_value(name.clone(), &ty, None)?;
                let binding = self.b.declare(name, value, false);
                if Self::is_unsigned_name(type_name) {
                    self.mark_unsigned(&binding.val);
                }
            }
            if !self.toks.eat(&Tok::Comma) {
                return self.toks.expect(&Tok::Semi);
            }
        }
    }

    fn sampler_uniform_declaration(&mut self, kind: SamplerKind) -> Result<(), String> {
        loop {
            let name = self.toks.expect_ident()?;
            let (len, is_array) = match self.array_suffix()? {
                ArraySuffix::None => (1, false),
                ArraySuffix::Sized(n) => (n, true),
                ArraySuffix::Unsized => return Err(format!("sampler array '{name}' needs a size")),
            };
            self.sampler_uniform(name, kind, len, is_array)?;
            if !self.toks.eat(&Tok::Comma) {
                return self.toks.expect(&Tok::Semi);
            }
        }
    }

    fn sampler_uniform(&mut self, name: String, kind: SamplerKind, len: u32, is_array: bool) -> Result<(), String> {
        let slot = self.sampler_count;
        let count = u8::try_from(len).map_err(|_| format!("sampler array '{name}' is too large"))?;
        self.sampler_count = self.sampler_count.checked_add(count).ok_or("too many samplers")?;
        let gl = sampler_gl_type(kind);
        let desc_name = name.clone();
        self.set_sampler(name, (slot, kind, gl, len));
        self.uniforms.push(UniformDesc {
            name: desc_name,
            ty: gl,
            array_len: len,
            is_array,
            offset: slot as u16,
            sampler_slot: Some(slot),
            block_name: None,
            array_stride: 0,
            is_std140: false,
        });
        Ok(())
    }

    fn attribute_declaration(&mut self, type_name: &str, ty: &Ty, quals: &Qualifiers) -> Result<(), String> {
        let _ = type_name;
        if self.stage != ShaderStage::Vertex {
            return Err("attributes are only allowed in vertex shaders".into());
        }
        loop {
            let name = self.toks.expect_ident()?;
            if *self.toks.peek() == Tok::LBracket {
                return Err("attribute arrays are not supported".into());
            }
            // A matrix attribute consumes one location per column, so later attributes do not
            // reuse its slots.
            let locations = attribute_locations(ty);
            if self.attrib_index + locations > MAX_ATTRIB_SLOTS as u32 / 4 {
                return Err(format!("attribute '{name}' needs more than {} locations", MAX_ATTRIB_SLOTS / 4));
            }
            let slot = (self.attrib_index * 4) as u16;
            self.attrib_index += locations;
            self.attribs.push(AttribDesc {
                name: name.clone(),
                location: quals.location,
                ty: gl_type_of(ty),
                slot_start: slot,
            });
            let value = self.b.load_input(ty, slot);
            self.b.declare(name, value, false);
            if !self.toks.eat(&Tok::Comma) {
                return self.toks.expect(&Tok::Semi);
            }
        }
    }

    fn varying_out_declaration(&mut self, type_name: &str, ty: &Ty, quals: &Qualifiers) -> Result<(), String> {
        let _ = type_name;
        if self.version == Version::Essl100 && quals.output {
            return Err("'out' needs GLSL ES 3.00; use 'varying'".into());
        }
        loop {
            let name = self.toks.expect_ident()?;
            let array = self.array_suffix()?;
            let (ty, len) = self.apply_array(ty, array, None)?;
            self.check_lanes(&ty, || format!("varying '{name}'"))?;
            let slot = self.varying_slots;
            let count = u16::try_from(ty.lanes()).map_err(|_| "varying is too large".to_string())?;
            self.varying_slots = self.varying_slots.checked_add(count).ok_or("too many varying slots")?;
            let index = self.varyings.len();
            self.varyings.push(VaryingDesc {
                name: name.clone(),
                location: quals.location,
                ty: gl_type_of(elem_of(&ty)),
                array_len: len,
                flat: quals.flat,
                slot_start: slot,
            });
            let value = self.b.alloc(&ty);
            self.b.declare(name, value, true);
            self.varying_out.push((index, slot, ty));
            if !self.toks.eat(&Tok::Comma) {
                return self.toks.expect(&Tok::Semi);
            }
        }
    }

    fn varying_in_declaration(&mut self, type_name: &str, ty: &Ty, quals: &Qualifiers) -> Result<(), String> {
        let _ = type_name;
        if self.version == Version::Essl100 && quals.input && self.stage == ShaderStage::Fragment {
            return Err("'in' needs GLSL ES 3.00; use 'varying'".into());
        }
        loop {
            let name = self.toks.expect_ident()?;
            let array = self.array_suffix()?;
            let (ty, len) = self.apply_array(ty, array, None)?;
            self.check_lanes(&ty, || format!("varying '{name}'"))?;
            let slot = self.varying_slots;
            let count = u16::try_from(ty.lanes()).map_err(|_| "varying is too large".to_string())?;
            self.varying_slots = self.varying_slots.checked_add(count).ok_or("too many varying slots")?;
            self.varyings.push(VaryingDesc {
                name: name.clone(),
                location: quals.location,
                ty: gl_type_of(elem_of(&ty)),
                array_len: len,
                flat: quals.flat,
                slot_start: slot,
            });
            let value = self.b.load_input(&ty, slot);
            self.b.declare(name, value, false);
            if !self.toks.eat(&Tok::Comma) {
                return self.toks.expect(&Tok::Semi);
            }
        }
    }

    fn color_output_declaration(&mut self, type_name: &str, ty: &Ty, quals: &Qualifiers) -> Result<(), String> {
        let _ = type_name;
        if self.version == Version::Essl100 {
            return Err("'out' needs GLSL ES 3.00; write gl_FragColor".into());
        }
        let name = self.toks.expect_ident()?;
        if *ty != Ty::vec(4) {
            return Err(format!("the fragment output must be a vec4, found {ty}"));
        }
        self.toks.expect(&Tok::Semi)?;
        // MapLibre declares `out vec4 fragColor;` in its prelude and `out highp vec4
        // fragColor;` again in the body: one variable, so reuse its binding and slot.
        if let Some(&(_, slot)) = self.color_out.iter().find(|(other, _)| *other == name) {
            if let Some(location) = quals.location {
                if u32::from(slot) / 4 != location {
                    return Err(format!("fragment output '{name}' redeclared at location {location}"));
                }
            }
            return Ok(());
        }
        let location = match quals.location {
            Some(location) => {
                if self.color_out.iter().any(|(_, slot)| u32::from(*slot) / 4 == location) {
                    return Err(format!("two fragment outputs share location {location}"));
                }
                location
            }
            None => (0..MAX_MRT_OUTPUTS as u32)
                .find(|&l| !self.color_out.iter().any(|(_, slot)| u32::from(*slot) / 4 == l))
                .ok_or("too many fragment outputs")?,
        };
        if location as usize >= MAX_MRT_OUTPUTS {
            return Err(format!("fragment output location {location} is out of range"));
        }
        let value = self.b.alloc(&Ty::vec(4));
        self.b.declare(name.clone(), value, true);
        self.color_out.push((name, (location * 4) as u16));
        Ok(())
    }

    // -- Builtins ---------------------------------------------------------------------------

    fn predeclare(&mut self) -> Result<(), String> {
        let mut uses = self.scan_builtin_uses();
        self.predeclare_builtin_constants(&uses)?;
        match self.stage {
            ShaderStage::Vertex => {
                let pos = self.b.alloc(&Ty::vec(4));
                let z = self.b.const_f32(0.0).lane(0);
                let w = self.b.const_f32(1.0).lane(0);
                for l in 0..4 {
                    let src = if l == 3 { w } else { z };
                    let dst = pos.lane(l);
                    self.b.emit(Op::Mov { dst, src });
                }
                self.b.bind("gl_Position".into(), Binding { val: pos, mutable: true, depth: 0 });
                if uses.point_size {
                    self.point_size = true;
                    let size = self.b.alloc(&Ty::FLOAT);
                    self.b.bind("gl_PointSize".into(), Binding { val: size, mutable: true, depth: 0 });
                }
                if uses.vertex_id {
                    let v = self.b.load_builtin(builtin_id::VERTEX_ID);
                    self.b.declare("gl_VertexID".into(), v.retyped(Ty::INT), false);
                }
                if uses.instance_id {
                    let v = self.b.load_builtin(builtin_id::INSTANCE_ID);
                    self.b.declare("gl_InstanceID".into(), v.retyped(Ty::INT), false);
                }
            }
            ShaderStage::Fragment => {
                if uses.frag_coord {
                    self.frag_coord = true;
                    let lanes = [
                        self.b.load_builtin(builtin_id::FRAG_COORD_X),
                        self.b.load_builtin(builtin_id::FRAG_COORD_Y),
                        self.b.load_builtin(builtin_id::FRAG_COORD_Z),
                        self.b.load_builtin(builtin_id::FRAG_COORD_W),
                    ];
                    let coord = self.b.join(&Ty::vec(4), &lanes)?;
                    self.b.declare("gl_FragCoord".into(), coord, false);
                }
                if uses.front_facing {
                    let v = self.b.load_builtin(builtin_id::FRONT_FACING);
                    let v = self.b.convert(&v, Kind::Bool);
                    self.b.declare("gl_FrontFacing".into(), v, false);
                }
                if uses.point_coord {
                    let x = self.b.load_builtin(builtin_id::POINT_COORD_X);
                    let y = self.b.load_builtin(builtin_id::POINT_COORD_Y);
                    let coord = self.b.join(&Ty::vec(2), &[x, y])?;
                    self.b.declare("gl_PointCoord".into(), coord, false);
                }
                // `gl_FragDepth` (ES 3.00) and `gl_FragDepthEXT` (`EXT_frag_depth`) are the same
                // write-only float output, stored to `frag_out::DEPTH` when `main` exits.
                let depth_names = [
                    ("gl_FragDepth", uses.frag_depth),
                    ("gl_FragDepthEXT", uses.frag_depth_ext),
                ];
                for (name, present) in depth_names {
                    if !present || !self.may_write(0, uses.token_end, name) {
                        continue;
                    }
                    let reg = match self.frag_depth {
                        Some(reg) => reg,
                        None => {
                            let value = self.b.alloc(&Ty::FLOAT);
                            self.frag_depth = Some(value.lane(0));
                            value.lane(0)
                        }
                    };
                    self.writes_frag_depth = true;
                    let value = self.b.scalar_at(reg);
                    self.b.bind(name.to_string(), Binding { val: value, mutable: true, depth: 0 });
                }
                let mut frag_data = std::mem::take(&mut uses.frag_data);
                frag_data.sort_unstable();
                frag_data.dedup();
                if frag_data.is_empty() && self.color_out.is_empty() && self.version == Version::Essl100 {
                    let out = self.b.alloc(&Ty::vec(4));
                    self.b.bind("gl_FragColor".into(), Binding { val: out, mutable: true, depth: 0 });
                    self.color_out.push(("gl_FragColor".into(), 0));
                } else {
                    for index in frag_data {
                        let regs = self.b.alloc(&Ty::vec(4));
                        self.frag_data.push((index, regs));
                    }
                }
            }
        }
        Ok(())
    }

    /// Declares the ES 3.00 implementation limits and `gl_DepthRange` when the source uses them.
    fn predeclare_builtin_constants(&mut self, uses: &BuiltinUses) -> Result<(), String> {
        let limits = [
            ("gl_MaxVertexAttribs", (MAX_ATTRIB_SLOTS / 4) as f32, uses.max_vertex_attribs),
            ("gl_MaxTextureImageUnits", MAX_SAMPLERS as f32, uses.max_texture_image_units),
            (
                "gl_MaxCombinedTextureImageUnits",
                MAX_SAMPLERS as f32,
                uses.max_combined_texture_image_units,
            ),
            ("gl_MaxDrawBuffers", MAX_MRT_OUTPUTS as f32, uses.max_draw_buffers),
            ("gl_MaxVertexUniformVectors", 256.0, uses.max_vertex_uniform_vectors),
            ("gl_MaxFragmentUniformVectors", 224.0, uses.max_fragment_uniform_vectors),
            ("gl_MaxVaryingVectors", (MAX_VARYING_SLOTS / 4) as f32, uses.max_varying_vectors),
        ];
        for (name, value, used) in limits {
            if used {
                let v = self.b.constant(Kind::Int, value);
                self.b.declare(name.to_string(), v, false);
            }
        }
        if uses.depth_range {
            let ty = match self.b.struct_named("gl_DepthRangeParameters") {
                Some(ty) => ty,
                None => self.b.define_struct(
                    "gl_DepthRangeParameters",
                    vec![
                        ("near".to_string(), Ty::FLOAT),
                        ("far".to_string(), Ty::FLOAT),
                        ("diff".to_string(), Ty::FLOAT),
                    ],
                )?,
            };
            // glDepthRange defaults to (0, 1); `diff` is `far - near`.
            let near = self.b.const_f32(0.0);
            let far = self.b.const_f32(1.0);
            let diff = self.b.const_f32(1.0);
            let value = self.b.join(&ty, &[near, far, diff])?;
            self.b.declare("gl_DepthRange".to_string(), value, false);
        }
        Ok(())
    }

    /// Collects builtin identifiers, `gl_FragData` indices and the token end in one pass.
    fn scan_builtin_uses(&self) -> BuiltinUses {
        let mut uses = BuiltinUses::default();
        let mut i = 0;
        loop {
            match self.toks.tok(i) {
                Tok::Eof => {
                    uses.token_end = i;
                    return uses;
                }
                Tok::Ident(s) => match s.as_bytes() {
                    b"gl_PointSize" => uses.point_size = true,
                    b"gl_VertexID" => uses.vertex_id = true,
                    b"gl_InstanceID" => uses.instance_id = true,
                    b"gl_FragCoord" => uses.frag_coord = true,
                    b"gl_FrontFacing" => uses.front_facing = true,
                    b"gl_PointCoord" => uses.point_coord = true,
                    b"gl_FragDepth" => uses.frag_depth = true,
                    b"gl_FragDepthEXT" => uses.frag_depth_ext = true,
                    b"gl_MaxVertexAttribs" => uses.max_vertex_attribs = true,
                    b"gl_MaxTextureImageUnits" => uses.max_texture_image_units = true,
                    b"gl_MaxCombinedTextureImageUnits" => {
                        uses.max_combined_texture_image_units = true;
                    }
                    b"gl_MaxDrawBuffers" => uses.max_draw_buffers = true,
                    b"gl_MaxVertexUniformVectors" => uses.max_vertex_uniform_vectors = true,
                    b"gl_MaxFragmentUniformVectors" => uses.max_fragment_uniform_vectors = true,
                    b"gl_MaxVaryingVectors" => uses.max_varying_vectors = true,
                    b"gl_DepthRange" => uses.depth_range = true,
                    b"gl_FragData" => {
                        if let (Tok::LBracket, Tok::Int(n)) = (self.toks.tok(i + 1), self.toks.tok(i + 2)) {
                            uses.frag_data.push(*n as usize);
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
            i += 1;
        }
    }

    fn store_stage_outputs(&mut self) -> Result<(), String> {
        match self.stage {
            ShaderStage::Vertex => {
                let pos = self.b.lookup_ref("gl_Position").ok_or("missing gl_Position")?.value();
                self.b.store_output(vert_out::POSITION, &pos);
                if self.point_size {
                    let size = self.b.lookup_ref("gl_PointSize").ok_or("missing gl_PointSize")?.value();
                    self.b.store_output(vert_out::POINT_SIZE, &size);
                }
                for (index, slot, _) in &self.varying_out {
                    let name = self.varyings.get(*index).map(|v| v.name.as_str()).ok_or("missing varying")?;
                    let value = self.b.lookup_ref(name).ok_or_else(|| format!("missing varying '{name}'"))?.value();
                    self.b.store_output(vert_out::VARYING_BASE + *slot, &value);
                }
            }
            ShaderStage::Fragment => {
                if self.color_out.is_empty() && self.frag_data.is_empty() {
                    return Err("the fragment shader needs an 'out vec4' color output".into());
                }
                // Depth comes first: `ReturnVec4` retires the lanes it writes.
                if let Some(reg) = self.frag_depth {
                    let depth = self.b.scalar_at(reg);
                    self.b.store_output(frag_out::DEPTH, &depth);
                }
                // `ReturnVec4` writes output slot 0; any other layout stores each slot.
                let single_zero = match self.color_out.as_slice() {
                    [(name, 0)] => Some(name.as_str()),
                    _ => None,
                };
                if let Some(name) = single_zero.filter(|_| self.frag_data.is_empty()) {
                    let value = self.b.lookup_ref(name).ok_or_else(|| format!("missing output '{name}'"))?.value();
                    self.b.return_vec4(&value)?;
                } else {
                    for (name, slot) in &self.color_out {
                        let value = self.b.lookup_ref(name).ok_or_else(|| format!("missing output '{name}'"))?.value();
                        self.b.store_output(*slot, &value);
                    }
                }
                for (index, regs) in &self.frag_data {
                    self.b.store_output((*index * 4) as u16, regs);
                }
            }
        }
        Ok(())
    }

    // -- Declarations and qualifiers --------------------------------------------------------

    pub(crate) fn struct_declaration(&mut self) -> Result<(), String> {
        self.advance();
        let name = self.toks.expect_ident()?;
        self.toks.expect(&Tok::LBrace)?;
        let mut fields = Vec::new();
        while *self.toks.peek() != Tok::RBrace && !self.toks.at_end() {
            let _ = self.qualifiers()?;
            let type_name = self.toks.expect_ident()?;
            let ty = self.type_named(&type_name)?;
            let ty = self.with_array(ty)?;
            loop {
                let field = self.toks.expect_ident()?;
                let ty = self.with_array(ty.clone())?;
                fields.push((field, ty));
                if !self.toks.eat(&Tok::Comma) {
                    break;
                }
            }
            self.toks.expect(&Tok::Semi)?;
        }
        self.toks.expect(&Tok::RBrace)?;
        let ty = self.b.define_struct(&name, fields)?;
        // `struct S { ... } v;` declares a variable inline; a lone `;` ends the definition.
        if self.toks.eat(&Tok::Semi) {
            return Ok(());
        }
        loop {
            let var = self.toks.expect_ident()?;
            let suffix = self.array_suffix()?;
            let init = if self.toks.eat(&Tok::Eq) { Some(self.assign()?) } else { None };
            let (var_ty, _) = self.apply_array(&ty, suffix, init.as_ref())?;
            self.check_lanes(&var_ty, || format!("'{var}'"))?;
            let val = match init {
                Some(v) => self.b.coerce(&v, &var_ty).map_err(|e| format!("initializing '{var}': {e}"))?,
                None => self.b.zero(&var_ty),
            };
            self.b.declare(var, val, true);
            if !self.toks.eat(&Tok::Comma) {
                return self.toks.expect(&Tok::Semi);
            }
        }
    }

    pub(crate) fn qualifiers(&mut self) -> Result<Qualifiers, String> {
        let mut q = Qualifiers::default();
        loop {
            let action = match self.toks.peek() {
                Tok::Ident(word) => match word.as_bytes() {
                    b"const" => 1,
                    b"uniform" => 2,
                    b"out" => 3,
                    b"in" => 4,
                    b"varying" => 5,
                    b"attribute" => 6,
                    b"flat" => 7,
                    b"invariant" => 8,
                    b"highp" | b"mediump" | b"lowp" | b"smooth" | b"noperspective" | b"centroid"
                    | b"precise" => 9,
                    b"layout" => 10,
                    _ => return Ok(q),
                },
                _ => return Ok(q),
            };
            match action {
                1 => q.constant = true,
                2 => q.uniform = true,
                3 => q.output = true,
                4 => q.input = true,
                5 => {
                    if self.version == Version::Essl300 {
                        return Err(err_varying_es3());
                    }
                    q.varying = true;
                }
                6 => {
                    if self.version == Version::Essl300 {
                        return Err(err_attribute_es3());
                    }
                    q.attribute = true;
                }
                7 => q.flat = true,
                8 => q.invariant = true,
                10 => {
                    self.advance();
                    self.layout_qualifier(&mut q)?;
                    continue;
                }
                _ => {}
            }
            self.advance();
        }
    }

    fn layout_qualifier(&mut self, q: &mut Qualifiers) -> Result<(), String> {
        self.toks.expect(&Tok::LParen)?;
        loop {
            if self.toks.eat_ident("std140") {
                q.std140 = true;
            } else if self.toks.eat_ident("location") {
                self.toks.expect(&Tok::Eq)?;
                let v = self.expr()?;
                let location = self.b.const_int(&v).ok_or("layout location must be a constant")?;
                q.location = Some(u32::try_from(location).map_err(|_| "negative layout location")?);
            } else if matches!(self.toks.peek(), Tok::Ident(_)) {
                // Unknown layout qualifiers (`index`, `binding`, ...) are accepted and ignored.
                self.advance();
                if self.toks.eat(&Tok::Eq) {
                    self.expr()?;
                }
            } else {
                return self.toks.expect_ident().map(|_| ());
            }
            if !self.toks.eat(&Tok::Comma) {
                break;
            }
        }
        self.toks.expect(&Tok::RParen)
    }

    pub(crate) fn is_qualifier(word: &[u8]) -> bool {
        matches!(
            word,
            b"const"
                | b"highp"
                | b"mediump"
                | b"lowp"
                | b"uniform"
                | b"in"
                | b"out"
                | b"varying"
                | b"attribute"
                | b"flat"
                | b"smooth"
                | b"noperspective"
                | b"centroid"
                | b"invariant"
                | b"precise"
                | b"layout"
        )
    }

    pub(crate) fn type_named(&self, name: &str) -> Result<Ty, String> {
        self.try_type_named(name)?.ok_or_else(|| format!("unknown type '{name}'"))
    }

    pub(crate) fn try_type_named(&self, name: &str) -> Result<Option<Ty>, String> {
        if let Some(ty) = self.b.struct_named(name) {
            return Ok(Some(ty));
        }
        let es3 = |ty: Ty| {
            if self.version == Version::Essl300 {
                Ok(Some(ty))
            } else {
                Err(err_type_needs_es3(name))
            }
        };
        Ok(Some(match name {
            "float" => Ty::FLOAT,
            "int" => Ty::INT,
            "bool" => Ty::BOOL,
            "uint" => return es3(Ty::INT),
            "vec2" => Ty::vec(2),
            "vec3" => Ty::vec(3),
            "vec4" => Ty::vec(4),
            "ivec2" => Ty::Vec(Kind::Int, 2),
            "ivec3" => Ty::Vec(Kind::Int, 3),
            "ivec4" => Ty::Vec(Kind::Int, 4),
            "bvec2" => Ty::Vec(Kind::Bool, 2),
            "bvec3" => Ty::Vec(Kind::Bool, 3),
            "bvec4" => Ty::Vec(Kind::Bool, 4),
            "uvec2" => return es3(Ty::Vec(Kind::Int, 2)),
            "uvec3" => return es3(Ty::Vec(Kind::Int, 3)),
            "uvec4" => return es3(Ty::Vec(Kind::Int, 4)),
            "mat2" => Ty::mat(2, 2),
            "mat3" => Ty::mat(3, 3),
            "mat4" => Ty::mat(4, 4),
            "mat2x2" => return es3(Ty::mat(2, 2)),
            "mat3x3" => return es3(Ty::mat(3, 3)),
            "mat4x4" => return es3(Ty::mat(4, 4)),
            "mat2x3" => return es3(Ty::mat(2, 3)),
            "mat2x4" => return es3(Ty::mat(2, 4)),
            "mat3x2" => return es3(Ty::mat(3, 2)),
            "mat3x4" => return es3(Ty::mat(3, 4)),
            "mat4x2" => return es3(Ty::mat(4, 2)),
            "mat4x3" => return es3(Ty::mat(4, 3)),
            "sampler2D" | "samplerCube" | "sampler3D" | "sampler2DArray" | "sampler2DShadow"
            | "samplerCubeShadow" | "sampler2DArrayShadow" | "isampler2D" | "usampler2D"
            | "isampler2DArray" | "usampler2DArray" | "isampler3D" | "usampler3D"
            | "isamplerCube" | "usamplerCube" => {
                return Err(format!("sampler '{name}' can only be a uniform"));
            }
            _ => return Ok(None),
        }))
    }

    pub(crate) fn with_array(&mut self, base: Ty) -> Result<Ty, String> {
        match self.array_suffix()? {
            ArraySuffix::None => Ok(base),
            ArraySuffix::Sized(n) => Ok(Ty::array(base, n)),
            ArraySuffix::Unsized => Err("array size is required here".into()),
        }
    }

    pub(crate) fn array_suffix(&mut self) -> Result<ArraySuffix, String> {
        if !self.toks.eat(&Tok::LBracket) {
            return Ok(ArraySuffix::None);
        }
        if self.toks.eat(&Tok::RBracket) {
            return Ok(ArraySuffix::Unsized);
        }
        let v = self.expr()?;
        self.toks.expect(&Tok::RBracket)?;
        let n = self.b.const_int(&v).ok_or("array size must be a constant integer")?;
        let n = u32::try_from(n).map_err(|_| format!("array size must be positive, found {n}"))?;
        if n == 0 || n > MAX_ARRAY_LEN {
            return Err(format!("array size must be 1..={MAX_ARRAY_LEN}, found {n}"));
        }
        Ok(ArraySuffix::Sized(n))
    }

    /// Applies an array suffix, taking an unsized length from `value` when present.
    pub(crate) fn apply_array(&mut self, base: &Ty, suffix: ArraySuffix, value: Option<&Val>) -> Result<(Ty, u32), String> {
        match suffix {
            ArraySuffix::None => Ok((base.clone(), 1)),
            ArraySuffix::Sized(n) => Ok((Ty::array(base.clone(), n), n)),
            ArraySuffix::Unsized => {
                let v = value.ok_or("an unsized array needs an initializer")?;
                match &v.ty {
                    Ty::Array { len, .. } => Ok((v.ty.clone(), *len)),
                    other => Err(format!("an unsized array needs an array initializer, found {other}")),
                }
            }
        }
    }

    pub(crate) fn skip_to_semi(&mut self) {
        let mut depth = 0i32;
        let mut i = self.toks.pos;
        loop {
            match self.toks.tok(i) {
                Tok::Eof => {
                    self.toks.pos = i;
                    return;
                }
                Tok::LParen | Tok::LBrace | Tok::LBracket => depth += 1,
                Tok::RParen | Tok::RBrace | Tok::RBracket => depth -= 1,
                Tok::Semi if depth <= 0 => {
                    self.toks.pos = i + 1;
                    return;
                }
                _ => {}
            }
            i += 1;
        }
    }

    pub(crate) fn require_es3(&self, what: &str) -> Result<(), String> {
        if self.version == Version::Essl300 {
            Ok(())
        } else {
            Err(err_needs_es3(what))
        }
    }

    fn require_es3_sampler(&self, type_name: &str) -> Result<(), String> {
        if self.version == Version::Essl300 {
            Ok(())
        } else {
            Err(err_sampler_needs_es3(type_name))
        }
    }
}

fn elem_of(ty: &Ty) -> &Ty {
    match ty {
        Ty::Array { elem, .. } => elem,
        _ => ty,
    }
}

/// Locations a vertex attribute consumes: one per matrix column, otherwise one.
pub(crate) fn attribute_locations(ty: &Ty) -> u32 {
    match ty {
        Ty::Mat { cols, .. } => u32::from(*cols),
        _ => 1,
    }
}

/// A std140 base alignment and size, both in `f32` slots.
struct Std140 {
    align: u32,
    size: u32,
}

/// Rounds `value` up to the next multiple of `align`.
fn std140_round_up(value: u32, align: u32) -> u32 {
    value.div_ceil(align) * align
}

fn sampler_kind(type_name: &str) -> Option<SamplerKind> {
    match type_name {
        "sampler2D" => Some(SamplerKind::Tex2D),
        "samplerCube" => Some(SamplerKind::Cube),
        "sampler3D" => Some(SamplerKind::Tex3D),
        "sampler2DArray" => Some(SamplerKind::Tex2DArray),
        "sampler2DShadow" => Some(SamplerKind::Shadow2D),
        "samplerCubeShadow" => Some(SamplerKind::ShadowCube),
        "sampler2DArrayShadow" => Some(SamplerKind::Shadow2DArray),
        "isampler2D" => Some(SamplerKind::ITex2D),
        "usampler2D" => Some(SamplerKind::UTex2D),
        "isampler3D" => Some(SamplerKind::ITex3D),
        "usampler3D" => Some(SamplerKind::UTex3D),
        "isampler2DArray" => Some(SamplerKind::ITex2DArray),
        "usampler2DArray" => Some(SamplerKind::UTex2DArray),
        "isamplerCube" => Some(SamplerKind::ICube),
        "usamplerCube" => Some(SamplerKind::UCube),
        _ => None,
    }
}

/// `sampler2D` and `samplerCube` are GLSL ES 1.00; every other texture type needs ES 3.00.
fn sampler_requires_es3(kind: SamplerKind) -> bool {
    !matches!(kind, SamplerKind::Tex2D | SamplerKind::Cube)
}

fn sampler_gl_type(kind: SamplerKind) -> GlType {
    match kind {
        SamplerKind::Tex2D => GlType::Sampler2D,
        SamplerKind::Cube => GlType::SamplerCube,
        SamplerKind::Tex3D => GlType::Sampler3D,
        SamplerKind::Tex2DArray => GlType::Sampler2DArray,
        SamplerKind::Shadow2D => GlType::Sampler2DShadow,
        SamplerKind::ShadowCube => GlType::SamplerCubeShadow,
        SamplerKind::Shadow2DArray => GlType::Sampler2DArrayShadow,
        SamplerKind::ITex2D => GlType::ISampler2D,
        SamplerKind::UTex2D => GlType::USampler2D,
        SamplerKind::ITex3D => GlType::ISampler3D,
        SamplerKind::UTex3D => GlType::USampler3D,
        SamplerKind::ITex2DArray => GlType::ISampler2DArray,
        SamplerKind::UTex2DArray => GlType::USampler2DArray,
        SamplerKind::ICube => GlType::ISamplerCube,
        SamplerKind::UCube => GlType::USamplerCube,
    }
}

fn sampler_name(kind: SamplerKind) -> &'static str {
    match kind {
        SamplerKind::Tex2D => "sampler2D",
        SamplerKind::Cube => "samplerCube",
        SamplerKind::Tex3D => "sampler3D",
        SamplerKind::Tex2DArray => "sampler2DArray",
        SamplerKind::Shadow2D => "sampler2DShadow",
        SamplerKind::ShadowCube => "samplerCubeShadow",
        SamplerKind::Shadow2DArray => "sampler2DArrayShadow",
        SamplerKind::ITex2D => "isampler2D",
        SamplerKind::UTex2D => "usampler2D",
        SamplerKind::ITex3D => "isampler3D",
        SamplerKind::UTex3D => "usampler3D",
        SamplerKind::ITex2DArray => "isampler2DArray",
        SamplerKind::UTex2DArray => "usampler2DArray",
        SamplerKind::ICube => "isamplerCube",
        SamplerKind::UCube => "usamplerCube",
    }
}

/// The reflection type of an internal `Ty`.
pub(crate) fn gl_type_of(ty: &Ty) -> GlType {
    match ty {
        Ty::Vec(Kind::Float, 1) => GlType::Float,
        Ty::Vec(Kind::Float, 2) => GlType::Vec2,
        Ty::Vec(Kind::Float, 3) => GlType::Vec3,
        Ty::Vec(Kind::Float, 4) => GlType::Vec4,
        Ty::Vec(Kind::Int, 1) => GlType::Int,
        Ty::Vec(Kind::Int, 2) => GlType::IVec2,
        Ty::Vec(Kind::Int, 3) => GlType::IVec3,
        Ty::Vec(Kind::Int, 4) => GlType::IVec4,
        Ty::Vec(Kind::Bool, 1) => GlType::Bool,
        Ty::Vec(Kind::Bool, 2) => GlType::BVec2,
        Ty::Vec(Kind::Bool, 3) => GlType::BVec3,
        Ty::Vec(Kind::Bool, 4) => GlType::BVec4,
        Ty::Mat { cols: 2, rows: 2 } => GlType::Mat2,
        Ty::Mat { cols: 3, rows: 3 } => GlType::Mat3,
        Ty::Mat { cols: 4, rows: 4 } => GlType::Mat4,
        Ty::Mat { cols: 2, rows: 3 } => GlType::Mat2x3,
        Ty::Mat { cols: 2, rows: 4 } => GlType::Mat2x4,
        Ty::Mat { cols: 3, rows: 2 } => GlType::Mat3x2,
        Ty::Mat { cols: 3, rows: 4 } => GlType::Mat3x4,
        Ty::Mat { cols: 4, rows: 2 } => GlType::Mat4x2,
        Ty::Mat { cols: 4, rows: 3 } => GlType::Mat4x3,
        Ty::Mat { .. } => GlType::Mat4,
        Ty::Array { elem, .. } => gl_type_of(elem),
        _ => GlType::Float,
    }
}

// -- Expressions ---------------------------------------------------------------------------

/// A call argument: a value, an assignment target for an `out`/`inout` parameter, or the
/// texture unit bound to a `sampler2D` / `samplerCube` parameter.
pub(crate) enum Arg {
    Value(Val),
    Place(Place),
    Sampler(u8),
}

impl Arg {
    fn ty(&self) -> Ty {
        match self {
            Arg::Value(v) => v.ty.clone(),
            Arg::Place(p) => p.ty(),
            Arg::Sampler(_) => Ty::INT,
        }
    }
}

/// Builtins GLSL ES 1.00 lacks.
fn is_es3_builtin(name: &str) -> bool {
    matches!(
        name,
        "trunc" | "round" | "roundEven" | "sinh" | "cosh" | "tanh" | "isnan" | "isinf"
            | "floatBitsToInt" | "intBitsToFloat" | "floatBitsToUint" | "uintBitsToFloat"
            | "transpose" | "determinant" | "inverse" | "outerProduct" | "asinh" | "acosh"
            | "atanh" | "modf" | "packUnorm2x16" | "unpackUnorm2x16" | "packSnorm2x16"
            | "unpackSnorm2x16" | "packUnorm4x8" | "unpackUnorm4x8" | "packHalf2x16"
            | "unpackHalf2x16" | "packSnorm4x8" | "unpackSnorm4x8" | "bitCount" | "findLSB"
            | "findMSB" | "bitfieldReverse" | "bitfieldExtract" | "bitfieldInsert" | "ldexp"
            | "frexp"
    )
}

/// Texture builtins GLSL ES 1.00 lacks.
fn is_es3_texture(name: &str) -> bool {
    matches!(
        name,
        "texture" | "textureLod" | "texelFetch" | "textureSize" | "textureGrad"
            | "textureProjLod" | "textureOffset" | "texelFetchOffset" | "textureLodOffset"
            | "textureGradOffset" | "textureProjOffset" | "textureProjGrad"
    )
}

fn is_derivative(name: &str) -> bool {
    matches!(name, "dFdx" | "dFdy" | "fwidth")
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

fn is_texture_function(name: &str) -> bool {
    matches!(
        name,
        "texture"
            | "texture2D"
            | "texture2DLod"
            | "texture2DLodEXT"
            | "texture2DProj"
            | "texture2DProjLod"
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
fn is_assignment_op(tok: &Tok) -> bool {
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
            v = self.assign()?;
        }
        Ok(v)
    }

    pub(crate) fn assign(&mut self) -> Result<Val, String> {
        self.enter_depth()?;
        let r = self.assign_inner();
        self.leave_depth();
        r
    }

    fn assign_inner(&mut self) -> Result<Val, String> {
        let start = self.toks.pos;
        if let Some(place) = self.place_path(true)? {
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
                self.advance();
                let rhs = self.assign()?;
                match op {
                    AssignOp::Plain => self.b.store(&place, &rhs)?,
                    AssignOp::Arith(Arith::Rem) => {
                        let current = self.b.load(&place)?;
                        let v = self.remainder(&current, &rhs)?;
                        self.b.store(&place, &v)?;
                    }
                    AssignOp::Arith(op) => self.b.compound_assign(&place, op, &rhs)?,
                    AssignOp::Bit(op) => {
                        let current = self.b.load(&place)?;
                        let v = self.bitwise_typed(op, &current, &rhs)?;
                        self.b.store(&place, &v)?;
                    }
                }
                return self.b.load(&place);
            }
            let step = match self.toks.peek() {
                Tok::PlusPlus => Some(true),
                Tok::MinusMinus => Some(false),
                _ => None,
            };
            if let Some(up) = step {
                self.advance();
                let current = self.b.load(&place)?;
                let old = self.b.copy(&current);
                self.step(&place, up)?;
                return Ok(old);
            }
            self.toks.pos = start;
        }
        self.ternary()
    }

    /// True when the identifier at `pos` is followed by a `.field` / `.swizzle` / constant-index
    /// path ending at an assignment or `++`/`--`, or by a `[` that `place_path` must parse in full.
    fn place_maybe_written(&self) -> bool {
        let mut i = self.toks.pos + 1;
        loop {
            match self.toks.tok(i) {
                Tok::Dot if matches!(self.toks.tok(i + 1), Tok::Ident(_)) => i += 2,
                Tok::LBracket
                    if matches!(self.toks.tok(i + 1), Tok::Int(n) if (0..=i64::from(MAX_ARRAY_LEN)).contains(n))
                        && *self.toks.tok(i + 2) == Tok::RBracket =>
                {
                    i += 3;
                }
                Tok::Dot | Tok::LBracket => return true,
                t => return is_assignment_op(t),
            }
        }
    }

    /// Parses `name(.field | .swizzle | [index])*` if `name` is a mutable variable.
    /// With `target_only`, a path no assignment follows is rejected before building a place.
    fn place_path(&mut self, target_only: bool) -> Result<Option<Place>, String> {
        let start = self.toks.pos;
        let Tok::Ident(name) = self.toks.peek() else { return Ok(None) };
        if *self.toks.peek_at(1) == Tok::LParen {
            return Ok(None);
        }
        if name == "gl_FragData" {
            return self.frag_data_place();
        }
        if target_only && !self.place_maybe_written() {
            return Ok(None);
        }
        let Some(binding) = self.b.lookup_ref(name) else { return Ok(None) };
        if !binding.mutable {
            return Ok(None);
        }
        let binding = binding.clone();
        let mut place = self.b.place(binding, name)?;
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
                    let next = self.b.place_field(&place, sel);
                    self.advance();
                    place = next?;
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
                place = self.b.place_index(&place, &index)?;
            } else {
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
        self.advance();
        self.toks.expect(&Tok::LBracket)?;
        let index = self.expr()?;
        self.toks.expect(&Tok::RBracket)?;
        let i = self.b.const_int(&index).ok_or("gl_FragData needs a constant index")?;
        let value = self
            .frag_data
            .iter()
            .find(|(n, _)| *n == i as usize)
            .map(|(_, v)| v)
            .ok_or_else(|| err_frag_data_unwritten(i))?;
        Ok(Some(self.b.place_of(value)))
    }

    fn step(&mut self, place: &Place, up: bool) -> Result<(), String> {
        let one = self.b.constant(place.ty().kind(), 1.0);
        self.b.compound_assign(place, if up { Arith::Add } else { Arith::Sub }, &one)
    }

    fn ternary(&mut self) -> Result<Val, String> {
        let cond = self.logical_or()?;
        if !self.toks.eat(&Tok::Question) {
            return Ok(cond);
        }
        if cond.ty.kind() != Kind::Bool || !cond.ty.is_scalar() {
            return Err(err_ternary_condition(&cond.ty));
        }
        if self.ternary_needs_branch() {
            return self.lazy_ternary(cond);
        }
        let t = self.expr()?;
        self.toks.expect(&Tok::Colon)?;
        let f = self.assign()?;
        let v = self.b.select(&cond, &t, &f)?;
        Ok(self.keep_unsigned(v, &[&t, &f]))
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
                self.function_overloads(name).is_some()
                    || is_texture_function(name)
                    || matches!(name.as_bytes(), b"modf" | b"frexp")
            }
            _ => false,
        })
    }

    /// Lowers a ternary as a masked `if`/`else` so each lane runs only its taken arm. Equal
    /// arm types write one fresh destination; mixed types merge after the branch with `select`.
    fn lazy_ternary(&mut self, cond: Val) -> Result<Val, String> {
        let mut branch = self.b.begin_if(cond.lane(0));
        let t = self.expr()?;
        let dst = self.b.alloc(&t.ty);
        let then_place = self.b.place_of(&dst);
        self.b.store(&then_place, &t)?;
        self.toks.expect(&Tok::Colon)?;
        self.b.begin_else(&mut branch);
        let f = self.assign()?;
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
        let v = if same_type { else_val } else { self.b.select(&cond, &dst, &else_val)? };
        Ok(self.keep_unsigned(v, &[&t, &f]))
    }

    fn logical_or(&mut self) -> Result<Val, String> {
        let mut lhs = self.logical_xor()?;
        while self.toks.eat(&Tok::OrOr) {
            let rhs = self.logical_xor()?;
            lhs = self.b.or(&lhs, &rhs)?;
        }
        Ok(lhs)
    }

    fn logical_xor(&mut self) -> Result<Val, String> {
        let mut lhs = self.logical_and()?;
        while self.toks.eat(&Tok::XorXor) {
            let rhs = self.logical_and()?;
            lhs = self.b.compare(Cmp::Ne, &lhs, &rhs)?;
        }
        Ok(lhs)
    }

    fn logical_and(&mut self) -> Result<Val, String> {
        let mut lhs = self.bit_or()?;
        while self.toks.eat(&Tok::AndAnd) {
            let rhs = self.bit_or()?;
            lhs = self.b.and(&lhs, &rhs)?;
        }
        Ok(lhs)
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
            if lhs.ty != rhs.ty && !(lhs.ty.is_scalar() && rhs.ty.is_scalar()) {
                return Err(err_compare_types(&lhs.ty, &rhs.ty));
            }
            let lanes = self.b.compare(cmp, &lhs, &rhs)?;
            lhs = self.reduce(&lanes, cmp == Cmp::Eq)?;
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
            acc = if all { self.b.and(&acc, &c)? } else { self.b.or(&acc, &c)? };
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
            lhs = self.b.compare(cmp, &lhs, &rhs)?;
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
            let v = self.b.arith(op, &lhs, &rhs)?;
            lhs = self.keep_unsigned(v, &[&lhs, &rhs]);
        }
    }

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
            let v = self.b.arith(op, &lhs, &rhs)?;
            lhs = self.keep_unsigned(v, &[&lhs, &rhs]);
        }
    }

    fn remainder(&mut self, a: &Val, b: &Val) -> Result<Val, String> {
        self.require_es3("the '%' operator")?;
        if a.ty.kind() != Kind::Int || b.ty.kind() != Kind::Int {
            return Err(err_remainder_ints());
        }
        let v = self.b.arith(Arith::Rem, a, b)?;
        Ok(self.keep_unsigned(v, &[a, b]))
    }

    fn unary(&mut self) -> Result<Val, String> {
        self.enter_depth()?;
        let r = self.unary_inner();
        self.leave_depth();
        r
    }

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
                self.unary()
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
                let ones = self.b.constant(Kind::Int, -1.0);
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
        let path = self.place_path(false)?.ok_or_else(|| err_needs_writable(&what()))?;
        Ok(path)
    }

    fn postfix(&mut self) -> Result<Val, String> {
        let mut v = self.primary()?;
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
                        return Ok(self.b.constant(Kind::Int, len as f32));
                    }
                    let sel = match self.toks.peek() {
                        Tok::Ident(s) => s.as_str(),
                        _ => {
                            let msg = err_expected_ident(self.toks.peek());
                            self.advance();
                            return Err(msg);
                        }
                    };
                    let next = if self.b.struct_def(&v.ty).is_some() {
                        self.b.field_value(&v, sel)
                    } else {
                        self.b.swizzle(&v, sel)
                    };
                    self.advance();
                    v = next?;
                }
                Tok::LBracket => {
                    self.advance();
                    let index = self.expr()?;
                    self.toks.expect(&Tok::RBracket)?;
                    let elem = self.b.index(&v, &index)?;
                    v = self.keep_unsigned(elem, &[&v]);
                }
                Tok::PlusPlus | Tok::MinusMinus => return Err("'++' and '--' need a variable".into()),
                _ => return Ok(v),
            }
        }
    }

    fn primary(&mut self) -> Result<Val, String> {
        if let Tok::Ident(name) = self.toks.peek() {
            if *self.toks.peek_at(1) == Tok::LParen {
                if name.len() <= MAX_STACK_IDENT {
                    let mut buf = [0u8; MAX_STACK_IDENT];
                    let len = name.len();
                    buf[..len].copy_from_slice(name.as_bytes());
                    self.advance();
                    self.toks.expect(&Tok::LParen)?;
                    if let Ok(word) = std::str::from_utf8(&buf[..len]) {
                        return self.call(word);
                    }
                }
                let name = self.toks.expect_ident()?;
                self.toks.expect(&Tok::LParen)?;
                return self.call(&name);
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
            if let Some(binding) = self.b.lookup_ref(name) {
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
            let v = self.b.constant(Kind::Int, n as f32);
            // The lexer drops a `u` suffix; a hex/octal literal past `i32::MAX` is unsigned.
            if n > i64::from(i32::MAX) {
                self.mark_unsigned(&v);
            }
            return Ok(v);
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
    fn array_constructor(&mut self, name: &str) -> Result<Val, String> {
        let base = self.type_named(name)?;
        self.toks.expect(&Tok::LBracket)?;
        let len = if self.toks.eat(&Tok::RBracket) {
            None
        } else {
            let v = self.expr()?;
            self.toks.expect(&Tok::RBracket)?;
            Some(u32::try_from(self.b.const_int(&v).ok_or("array constructor size must be constant")?).map_err(|_| "negative array size")?)
        };
        self.toks.expect(&Tok::LParen)?;
        let args = self.value_args()?;
        let len = len.unwrap_or(args.len() as u32);
        if len == 0 || len > MAX_ARRAY_LEN {
            self.recycle_args(args);
            return Err(err_array_size(len));
        }
        let ty = Ty::array(base, len);
        let result = self.b.construct(&ty, &args);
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

    /// An `int` / `ivec*` constructor result. GLSL wraps a `uint` modulo 2^32, so a bit pattern
    /// at or above 2^31 becomes the negative `i32` it denotes instead of a large positive float.
    fn signed_result(&mut self, v: Val, args: &[Val]) -> Result<Val, String> {
        let v = if v.ty.kind() == Kind::Int && args.iter().any(|a| self.is_unsigned(a)) {
            self.wrap_to_signed(&v)?
        } else {
            v
        };
        self.clear_unsigned(&v);
        Ok(v)
    }

    /// `x >= 2^31 ? x - 2^32 : x` per component, into fresh registers.
    fn wrap_to_signed(&mut self, v: &Val) -> Result<Val, String> {
        let half = self.b.constant(Kind::Int, 2147483648.0);
        let span = self.b.constant(Kind::Int, 4294967296.0);
        let mut parts = Vec::with_capacity(v.ty.lanes());
        for l in 0..v.ty.lanes() {
            let x = self.b.scalar_at(v.lane(l));
            let negative = self.b.compare(Cmp::Ge, &x, &half)?;
            let wrapped = self.b.arith(Arith::Sub, &x, &span)?;
            parts.push(self.b.select(&negative, &wrapped, &x)?);
        }
        self.b.join(&v.ty, &parts)
    }

    /// After `name(`: a constructor, user function or builtin call.
    fn call(&mut self, name: &str) -> Result<Val, String> {
        if let Some(ty) = self.try_type_named(name)? {
            let args = self.value_args()?;
            let v = match self.b.construct(&ty, &args) {
                Ok(v) => v,
                Err(e) => {
                    self.recycle_args(args);
                    return Err(e);
                }
            };
            let result = if Self::is_unsigned_name(name) {
                Ok(self.unsigned_result(v))
            } else if Self::is_signed_int_name(name) {
                self.signed_result(v, &args)
            } else {
                Ok(v)
            };
            self.recycle_args(args);
            return result;
        }
        let special = if self.function_overloads(name).is_some() {
            Some(0usize)
        } else if is_texture_function(name) {
            Some(1)
        } else if is_derivative(name) && self.stage != ShaderStage::Fragment {
            return Err(err_derivative_stage(name));
        } else if self.version != Version::Essl300
            && (is_es3_builtin(name) || is_es3_texture(name))
        {
            return Err(err_builtin_needs_es3(name));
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
        self.b.store(&place, &e.retyped(place.ty()))?;
        Ok(sig)
    }

    /// `bitfieldExtract(val, offset, bits)`: sign-extends when `val` is a signed integer.
    #[inline(never)]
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
    fn texture_call(&mut self, name: &str) -> Result<Val, String> {
        if self.version != Version::Essl300 && is_es3_texture(name) {
            return Err(err_builtin_needs_es3(name));
        }
        let mut sampler_buf = [0u8; MAX_STACK_IDENT];
        let sampler_owned;
        let sampler_name: &str = match self.toks.peek() {
            Tok::Ident(s) if s.len() <= MAX_STACK_IDENT => {
                let len = s.len();
                sampler_buf[..len].copy_from_slice(s.as_bytes());
                self.advance();
                match std::str::from_utf8(&sampler_buf[..len]) {
                    Ok(word) => word,
                    Err(_) => unreachable!(),
                }
            }
            Tok::Ident(_) => {
                sampler_owned = self.toks.expect_ident()?;
                &sampler_owned
            }
            _ => {
                if let Err(e) = self.toks.expect_ident() {
                    return Err(e);
                }
                unreachable!()
            }
        };
        let (slot, kind) = self.resolve_sampler(sampler_name)?;
        let mut args = self.take_args();
        while self.toks.eat(&Tok::Comma) {
            args.push(self.assign()?);
        }
        self.toks.expect(&Tok::RParen)?;
        let v = self.b.call_texture(name, slot, kind, &args)?;
        self.recycle_args(args);
        if kind.is_unsigned_int() {
            self.mark_unsigned(&v);
        }
        Ok(v)
    }

    fn resolve_sampler(&mut self, name: &str) -> Result<(u8, SamplerKind), String> {
        let (base, kind, _, len) = self.find_sampler(name).ok_or_else(|| err_unknown_sampler(name))?;
        let mut slot = base;
        if self.toks.eat(&Tok::LBracket) {
            let index = self.expr()?;
            self.toks.expect(&Tok::RBracket)?;
            let i = self.b.const_int(&index).ok_or("a sampler array index must be constant")?;
            if i < 0 || i as u32 >= len {
                return Err(err_sampler_index(i, name));
            }
            slot = base + i as u8;
        }
        Ok((slot, kind))
    }

    /// A cleared argument buffer from the pool, so a call allocates only at a new nesting depth.
    fn take_args(&mut self) -> Vec<Val> {
        self.arg_pool.pop().unwrap_or_else(|| Vec::with_capacity(4))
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
    fn value_args(&mut self) -> Result<Vec<Val>, String> {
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
    fn user_call(&mut self, name: &str) -> Result<Val, String> {
        let count = self.argument_count();
        let (candidate_idx, candidate) = {
            let overloads = self.function_overloads(name).ok_or_else(|| err_unknown_function(name))?;
            let idx = overloads
                .iter()
                .position(|f| f.params.len() == count)
                .ok_or_else(|| err_no_overload_arity(name, count))?;
            let candidate = overloads.get(idx).ok_or_else(|| err_no_overload_arity(name, count))?.clone();
            (idx, candidate)
        };
        let mut args = Vec::with_capacity(count);
        for (i, param) in candidate.params.iter().enumerate() {
            if i > 0 {
                self.toks.expect(&Tok::Comma)?;
            }
            if let Some(kind) = param.sampler {
                let sampler = self.toks.expect_ident()?;
                let (slot, found) = self.resolve_sampler(&sampler)?;
                if found != kind {
                    return Err(err_sampler_argument(i + 1, name, kind, found));
                }
                args.push(Arg::Sampler(slot));
                continue;
            }
            args.push(match param.qual {
                ParamQual::In => Arg::Value(self.assign()?),
                _ => Arg::Place(self.required_place(|| format!("argument {} of '{name}' (out)", i + 1))?),
            });
        }
        self.toks.expect(&Tok::RParen)?;
        let chosen_idx = {
            let overloads = self.function_overloads(name).ok_or_else(|| err_unknown_function(name))?;
            pick_overload_index(overloads, &args).ok_or_else(|| err_no_overload_match(name, &args))?
        };
        let f = if chosen_idx == candidate_idx {
            candidate
        } else {
            self.function_overloads(name)
                .and_then(|overloads| overloads.get(chosen_idx))
                .cloned()
                .ok_or_else(|| err_no_overload_arity(name, count))?
        };
        let result = self.inline(&f, args)?;
        // A void call used as a value is caught by its consumer's type check.
        let v = result.unwrap_or_else(|| self.b.const_bool(false));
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
        for (param, arg) in f.params.iter().zip(args) {
            if param.name.is_empty() {
                continue;
            }
            self.check_lanes(&param.ty, || format!("parameter '{}' of '{}'", param.name, f.name))?;
            if let Some(kind) = param.sampler {
                if let Arg::Sampler(slot) = arg {
                    let entry = (slot, kind, sampler_gl_type(kind), 1);
                    let previous = self.set_sampler(param.name.clone(), entry);
                    saved_samplers.push((param.name.clone(), previous));
                }
                continue;
            }
            match arg {
                Arg::Value(v) => {
                    let v = self
                        .b
                        .coerce(&v, &param.ty)
                        .map_err(|e| format!("argument '{}' of '{}': {e}", param.name, f.name))?;
                    let mutable = self.may_write(f.body + 1, f.end, &param.name);
                    let owned = mutable || v.origin == Origin::Fresh;
                    let binding = self.b.declare(param.name.clone(), v, mutable);
                    if param.unsigned {
                        if owned {
                            self.mark_unsigned(&binding.val);
                        }
                    } else if param.ty.kind() == Kind::Int {
                        self.clear_unsigned(&binding.val);
                    }
                }
                Arg::Place(place) => {
                    if place.ty() != param.ty {
                        return Err(err_out_arg_type(&param.name, &f.name, &param.ty, &place.ty()));
                    }
                    let binding = place.as_binding().ok_or("an out argument cannot be dynamically indexed")?;
                    self.b.bind(param.name.clone(), binding);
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
            result: None,
            slot,
            running,
            loop_base: self.loops.len(),
            break_base: self.break_stack.len(),
        });
        let (saved_pos, saved_cleared) = (self.toks.pos, self.cleared.len());
        self.toks.pos = f.body;
        let body = self.block();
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
        body?;
        self.b.check()?;
        match &f.ret {
            None => Ok(None),
            Some(ty) => frame.result.or(frame.slot).map(Some).ok_or_else(|| format!("'{}' must return a {ty}", f.name)),
        }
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
            i > 0 && matches!(tok(i - 1), Tok::LParen | Tok::Comma) && self.enclosing_call_has_out(i)
        })
    }

    /// True if the token at `at` is an argument of a user function with an `out` parameter.
    fn enclosing_call_has_out(&self, at: usize) -> bool {
        let mut depth = 0;
        for i in (0..at).rev() {
            match self.toks.tok(i) {
                Tok::RParen => depth += 1,
                Tok::LParen if depth == 0 => {
                    let Some(Tok::Ident(callee)) = i.checked_sub(1).map(|k| self.toks.tok(k)) else {
                        return false;
                    };
                    return self
                        .function_overloads(callee)
                        .is_some_and(|fs| fs.iter().any(|f| f.params.iter().any(|p| p.qual != ParamQual::In)));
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
        let starts_statement = matches!(self.toks.tok(last - 1), Tok::Semi | Tok::LBrace | Tok::RBrace);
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

const SPECIAL_CALLS: [SpecialCallFn; 6] = [
    call_user_handler,
    call_texture_handler,
    call_modf_handler,
    call_frexp_handler,
    call_bitfield_extract_handler,
    call_bitfield_insert_handler,
];

fn pick_overload_index(overloads: &[Function], args: &[Arg]) -> Option<usize> {
    let fits = |f: &Function, exact: bool| {
        f.params.len() == args.len()
            && f.params.iter().zip(args).all(|(p, a)| match (p.sampler, a) {
                (Some(_), Arg::Sampler(_)) => true,
                (Some(_), _) | (None, Arg::Sampler(_)) => false,
                (None, Arg::Value(v)) if !exact => coercible(&v.ty, &p.ty),
                (None, Arg::Value(v)) => v.ty == p.ty,
                (None, Arg::Place(place)) => place.ty() == p.ty,
            })
    };
    overloads
        .iter()
        .position(|f| fits(f, true))
        .or_else(|| overloads.iter().position(|f| fits(f, false)))
}

/// Whether `Builder::coerce` would accept `from` as `to`, without building a value.
fn coercible(from: &Ty, to: &Ty) -> bool {
    if same_shape(from, to) && from.kind() == to.kind() {
        return true;
    }
    let kind_ok = from.kind() == to.kind() || (from.kind() == Kind::Int && to.kind() == Kind::Float);
    kind_ok && (same_shape(from, to) || (from.is_scalar() && matches!(to, Ty::Vec(..))))
}

fn same_shape(a: &Ty, b: &Ty) -> bool {
    match (a, b) {
        (Ty::Vec(_, x), Ty::Vec(_, y)) => x == y,
        (Ty::Mat { cols: c1, rows: r1 }, Ty::Mat { cols: c2, rows: r2 }) => c1 == c2 && r1 == r2,
        (Ty::Array { elem: e1, len: l1 }, Ty::Array { elem: e2, len: l2 }) => l1 == l2 && same_shape(e1, e2),
        (Ty::Struct { id: i1, .. }, Ty::Struct { id: i2, .. }) => i1 == i2,
        _ => false,
    }
}

#[cold]
#[inline(never)]
fn unknown_identifier(name: &str) -> String {
    if name == "gl_FragColor" {
        "gl_FragColor is not available here; declare an 'out vec4'".into()
    } else if name == "gl_FragData" {
        "gl_FragData needs a constant index".into()
    } else {
        format!("unknown identifier '{name}'")
    }
}

#[cold]
#[inline(never)]
fn err_lanes_too_many(what: &str, ty: &Ty) -> String {
    format!("{what} ({ty}) needs more than {} scalar registers", u16::MAX)
}

#[cold]
#[inline(never)]
fn err_varying_es3() -> String {
    "'varying' is not available in GLSL ES 3.00; use 'in' or 'out'".into()
}

#[cold]
#[inline(never)]
fn err_attribute_es3() -> String {
    "'attribute' is not available in GLSL ES 3.00; use 'in'".into()
}

#[cold]
#[inline(never)]
fn err_type_needs_es3(name: &str) -> String {
    format!("'{name}' needs GLSL ES 3.00 (#version 300 es)")
}

#[cold]
#[inline(never)]
fn err_needs_es3(what: &str) -> String {
    format!("{what} needs GLSL ES 3.00 (#version 300 es)")
}

#[cold]
#[inline(never)]
fn err_sampler_needs_es3(type_name: &str) -> String {
    format!("the texture type '{type_name}' needs GLSL ES 3.00 (#version 300 es)")
}

#[cold]
#[inline(never)]
fn err_builtin_needs_es3(name: &str) -> String {
    format!("{name}() needs GLSL ES 3.00 (#version 300 es)")
}

#[cold]
#[inline(never)]
fn err_frag_data_unwritten(i: i64) -> String {
    format!("gl_FragData[{i}] is not written by this shader")
}

#[cold]
#[inline(never)]
fn err_ternary_condition(ty: &Ty) -> String {
    format!("'?' needs a bool condition, found {ty}")
}

#[cold]
#[inline(never)]
fn err_compare_types(a: &Ty, b: &Ty) -> String {
    format!("cannot compare {a} with {b}")
}

#[cold]
#[inline(never)]
fn err_relational_scalars() -> String {
    "'<', '>', '<=' and '>=' compare scalars; use lessThan() and friends for vectors".into()
}

#[cold]
#[inline(never)]
fn err_remainder_ints() -> String {
    "'%' needs integers; use mod() for floats".into()
}

#[cold]
#[inline(never)]
fn err_needs_writable(what: &str) -> String {
    format!("{what} needs a writable variable")
}

#[cold]
#[inline(never)]
fn err_unexpected_expr(tok: &Tok) -> String {
    format!("unexpected {} in expression", describe(tok))
}

#[cold]
#[inline(never)]
fn err_array_size(len: u32) -> String {
    format!("array size must be 1..={MAX_ARRAY_LEN}, found {len}")
}

#[cold]
#[inline(never)]
fn err_derivative_stage(name: &str) -> String {
    format!("{name}() is only available in fragment shaders")
}

#[cold]
#[inline(never)]
fn err_unknown_function(name: &str) -> String {
    format!("unknown function '{name}'")
}

#[cold]
#[inline(never)]
fn err_modf_type(ty: &Ty) -> String {
    format!("modf needs a float or float vector, found {ty}")
}

#[cold]
#[inline(never)]
fn err_frexp_type(ty: &Ty) -> String {
    format!("frexp needs a float or float vector, found {ty}")
}

#[cold]
#[inline(never)]
fn err_unknown_sampler(name: &str) -> String {
    format!("unknown sampler '{name}'")
}

#[cold]
#[inline(never)]
fn err_sampler_index(i: i64, name: &str) -> String {
    format!("sampler index {i} out of range for '{name}'")
}

#[cold]
#[inline(never)]
fn err_no_overload_arity(name: &str, count: usize) -> String {
    format!("no overload of '{name}' takes {count} argument(s)")
}

#[cold]
#[inline(never)]
fn err_no_overload_match(name: &str, args: &[Arg]) -> String {
    let types: Vec<String> = args.iter().map(|a| a.ty().to_string()).collect();
    format!("no overload of '{name}' matches ({})", types.join(", "))
}

#[cold]
#[inline(never)]
fn err_sampler_argument(index: usize, name: &str, kind: SamplerKind, found: SamplerKind) -> String {
    format!(
        "argument {index} of '{name}' must be a {}, found a {}",
        sampler_name(kind),
        sampler_name(found)
    )
}

#[cold]
#[inline(never)]
fn err_discard_stage() -> String {
    "'discard' is only allowed in fragment shaders".into()
}

#[cold]
#[inline(never)]
fn err_void_return_value(name: &str) -> String {
    format!("void function '{name}' returns a value")
}

#[cold]
#[inline(never)]
fn err_missing_return(name: &str, ty: &Ty) -> String {
    format!("'{name}' must return a {ty}")
}

#[cold]
#[inline(never)]
fn err_self_recursion(name: &str) -> String {
    format!("'{name}' calls itself; recursion is not allowed")
}

#[cold]
#[inline(never)]
fn err_call_depth() -> String {
    format!("calls nest deeper than {MAX_CALL_DEPTH}")
}

#[cold]
#[inline(never)]
fn err_out_arg_type(name: &str, fname: &str, ty: &Ty, found: &Ty) -> String {
    format!("argument '{name}' of '{fname}' must be a {ty}, found {found}")
}

#[cold]
#[inline(never)]
fn err_loop_condition(ty: &Ty) -> String {
    format!("loop condition must be a bool, found {ty}")
}

#[cold]
#[inline(never)]
fn err_loop_exit_outside(word: &str) -> String {
    format!("'{word}' outside a loop")
}

#[cold]
#[inline(never)]
fn err_loop_flag_missing(word: &str) -> String {
    format!("'{word}' flag missing")
}

#[cold]
#[inline(never)]
fn err_expected_ident(tok: &Tok) -> String {
    format!("expected an identifier, found {}", describe(tok))
}

#[cold]
#[inline(never)]
fn err_length_needs_array() -> String {
    ".length() needs an array".into()
}

// -- Statements ----------------------------------------------------------------------------

/// Most trips a constant `for` loop is unrolled for.
const MAX_UNROLL: usize = 16;
/// Most body tokens times trips every unrolled loop in one stage may compile together, so
/// nested constant loops share one budget instead of multiplying their own.
const UNROLL_TOKEN_BUDGET: usize = 16_384;

/// A constant `for` loop to compile as straight-line copies of its body.
struct Unroll {
    name: String,
    kind: Kind,
    /// Trip values as `f32` bits, inline so unrolling allocates no `Vec`.
    values: [u32; MAX_UNROLL],
    count: usize,
    /// Token index of the body statement.
    body: usize,
}

impl Compiler {
    pub(crate) fn block(&mut self) -> Result<(), String> {
        self.toks.expect(&Tok::LBrace)?;
        self.b.push_scope();
        let mut gates = Vec::new();
        while *self.toks.peek() != Tok::RBrace && !self.toks.at_end() {
            let mark = self.cleared.len();
            self.stmt()?;
            if self.cleared.len() > mark && *self.toks.peek() != Tok::RBrace {
                let live = self.live_mask(mark)?;
                gates.push(self.b.begin_if(live));
            }
        }
        for gate in gates.into_iter().rev() {
            self.b.end_if(gate);
        }
        self.toks.expect(&Tok::RBrace)?;
        self.b.pop_scope();
        Ok(())
    }

    /// Lanes for which the flags cleared since `mark` all still hold.
    fn live_mask(&mut self, mark: usize) -> Result<u16, String> {
        let mut flags = self.cleared.get(mark..).unwrap_or(&[]).to_vec();
        flags.sort_unstable();
        flags.dedup();
        // Inside a loop, a `return` also clears the loop's `looping` flag, and lanes that
        // returned before the loop are masked out by an enclosing gate.
        let loop_base = self.frames.last().map_or(0, |f| f.loop_base);
        let looping = self.loops.get(loop_base..).and_then(|l| l.last()).and_then(|l| l.looping);
        let running = self.frames.last().and_then(|f| f.running);
        if let (Some(looping), Some(running)) = (looping, running) {
            if flags.contains(&looping) {
                flags.retain(|&f| f != running);
            }
        }
        let Some((&first, rest)) = flags.split_first() else {
            return Ok(self.b.const_bool(true).lane(0));
        };
        let mut live = self.b.flag_val(first);
        for &f in rest {
            let v = self.b.flag_val(f);
            live = self.b.and(&live, &v)?;
        }
        Ok(live.lane(0))
    }

    /// Ends a loop's exits: after the loop, its flags mask nothing.
    fn pop_loop(&mut self) {
        self.break_stack.pop();
        if let Some(l) = self.loops.pop() {
            self.cleared.retain(|&f| Some(f) != l.looping && Some(f) != l.iterating);
        }
    }

    fn stmt(&mut self) -> Result<(), String> {
        self.b.check()?;
        self.enter_depth()?;
        let r = self.stmt_inner();
        self.leave_depth();
        r
    }

    fn stmt_inner(&mut self) -> Result<(), String> {
        let kind = match self.toks.peek() {
            Tok::LBrace => 1,
            Tok::Semi => 2,
            Tok::Ident(word) => match word.as_bytes() {
                b"if" => 3,
                b"for" => 4,
                b"while" => 5,
                b"do" => 6,
                b"switch" => 7,
                b"return" => 8,
                b"break" => 9,
                b"continue" => 10,
                b"discard" => 11,
                b"precision" => 12,
                b"struct" => 13,
                _ => 0,
            },
            _ => 0,
        };
        match kind {
            1 => self.block(),
            2 => {
                self.advance();
                Ok(())
            }
            3 => self.if_stmt(),
            4 => self.for_stmt(),
            5 => self.while_stmt(),
            6 => self.do_stmt(),
            7 => self.switch_stmt(),
            8 => self.return_stmt(),
            9 => self.loop_exit(true),
            10 => self.loop_exit(false),
            11 => {
                self.advance();
                self.toks.expect(&Tok::Semi)?;
                if self.stage != ShaderStage::Fragment {
                    return Err(err_discard_stage());
                }
                self.uses_discard = true;
                self.b.discard();
                Ok(())
            }
            12 => {
                self.skip_to_semi();
                Ok(())
            }
            13 => self.struct_declaration(),
            _ if self.is_declaration_start()? => self.declaration(),
            _ => self.expr_stmt(),
        }
    }

    fn expr_stmt(&mut self) -> Result<(), String> {
        self.expr()?;
        self.toks.expect(&Tok::Semi)
    }

    fn is_declaration_start(&self) -> Result<bool, String> {
        let Tok::Ident(word) = self.toks.peek() else { return Ok(false) };
        if Self::is_qualifier(word.as_bytes()) {
            return Ok(true);
        }
        Ok(matches!(self.toks.peek_at(1), Tok::Ident(_)) && self.try_type_named(word)?.is_some())
    }

    /// `[const] type name [= init] {, name [= init]};`
    pub(crate) fn declaration(&mut self) -> Result<(), String> {
        let quals = self.qualifiers()?;
        if quals.uniform || quals.input || quals.output || quals.attribute || quals.varying {
            return Err("storage qualifiers are only allowed at global scope".into());
        }
        let (base, unsigned, signed_int) = match self.toks.peek() {
            Tok::Ident(type_name) => {
                let unsigned = Self::is_unsigned_name(type_name);
                let signed_int = Self::is_signed_int_name(type_name);
                let base = match self.type_named(type_name) {
                    Ok(base) => base,
                    Err(e) => {
                        self.advance();
                        return Err(e);
                    }
                };
                self.advance();
                (base, unsigned, signed_int)
            }
            _ => return self.toks.expect_ident().map(|_| ()),
        };
        loop {
            let name = self.toks.expect_ident()?;
            let suffix = self.array_suffix()?;
            let needs_len = matches!(suffix, ArraySuffix::Unsized);
            let init = if self.toks.eat(&Tok::Eq) { Some(self.assign()?) } else { None };
            let (ty, _) = self.apply_array(&base, suffix, init.as_ref())?;
            self.check_lanes(&ty, || format!("'{name}'"))?;
            let val = match init {
                Some(v) => self.b.coerce(&v, &ty).map_err(|e| format!("initializing '{name}': {e}"))?,
                None if needs_len => return Err(format!("'{name}': an unsized array needs an initializer")),
                None if quals.constant => return Err(format!("const '{name}' needs an initializer")),
                None => self.b.zero(&ty),
            };
            // A mutable declaration copies a non-fresh initializer into private registers, so
            // only an immutable alias of a shared constant must keep its signed tag.
            let mutable = !quals.constant;
            let owned = mutable || val.origin == Origin::Fresh;
            let binding = self.b.declare(name, val, mutable);
            if unsigned {
                if owned {
                    self.mark_unsigned(&binding.val);
                }
            } else if signed_int {
                self.clear_unsigned(&binding.val);
            }
            if !self.toks.eat(&Tok::Comma) {
                return self.toks.expect(&Tok::Semi);
            }
        }
    }

    fn condition(&mut self) -> Result<u16, String> {
        self.toks.expect(&Tok::LParen)?;
        let c = self.expr()?;
        self.toks.expect(&Tok::RParen)?;
        self.b.truth(&c)
    }

    fn if_stmt(&mut self) -> Result<(), String> {
        self.advance();
        let cond = self.condition()?;
        let mut branch = self.b.begin_if(cond);
        self.scoped_stmt()?;
        if self.toks.eat_ident("else") {
            self.b.begin_else(&mut branch);
            self.scoped_stmt()?;
        }
        self.b.end_if(branch);
        Ok(())
    }

    fn scoped_stmt(&mut self) -> Result<(), String> {
        self.b.push_scope();
        let r = self.stmt();
        self.b.pop_scope();
        r
    }

    fn for_stmt(&mut self) -> Result<(), String> {
        self.advance();
        self.toks.expect(&Tok::LParen)?;
        if let Some(unroll) = self.unroll_plan() {
            return self.unrolled(unroll);
        }
        self.b.push_scope();
        if !self.toks.eat(&Tok::Semi) {
            if self.is_declaration_start()? {
                self.declaration()?;
            } else {
                self.expr_stmt()?;
            }
        }
        let cond_at = self.toks.pos;
        self.skip_to_semi();
        let step_at = self.toks.pos;
        let close = self.closing_paren(step_at)?;
        let body_at = close + 1;
        let (looping, continues) = self.loop_flags(body_at)?;

        let top = self.b.loop_top();
        self.toks.pos = cond_at;
        let cond = if *self.toks.peek() == Tok::Semi { None } else { Some(self.expr()?) };
        let l = self.begin_loop(top, cond, looping)?;
        let iterating = continues.then(|| self.b.new_flag(true));
        self.loops.push(LoopFrame { looping, iterating });
        self.break_stack.push(BreakScope::Loop);
        // Re-arm the `continue` flag every iteration: `continue` clears it for the rest of the
        // body, so a later trip would stay masked without this write at the loop's top.
        if let Some(flag) = iterating {
            self.b.rearm_flag(flag);
        }
        self.toks.pos = body_at;
        self.scoped_stmt()?;
        self.pop_loop();
        if step_at < close {
            let after_body = self.toks.pos;
            self.toks.pos = step_at;
            // Lanes that broke out skip the step, unless it only writes variables declared in
            // the header: those end with the loop, and broken lanes never test it again.
            let gate = looping.filter(|_| !self.writes_only_header_locals(step_at, close)).map(|f| self.b.begin_if(f));
            self.expr()?;
            if let Some(g) = gate {
                self.b.end_if(g);
            }
            self.toks.pos = after_body;
        }
        self.b.end_loop(l);
        self.b.pop_scope();
        Ok(())
    }

    /// Recognizes `for (T i = A; i <op> B; step)` with literal bounds and a literal step.
    fn unroll_plan(&mut self) -> Option<Unroll> {
        let at = self.toks.pos;
        let tok = |i: usize| self.toks.tok(i);
        let kind = match tok(at) {
            Tok::Ident(t) if t == "int" => Kind::Int,
            Tok::Ident(t) if t == "float" => Kind::Float,
            _ => return None,
        };
        let Tok::Ident(name) = tok(at + 1) else { return None };
        let is_name = |i: usize| matches!(tok(i), Tok::Ident(s) if s == name);
        let literal = |i: usize| -> Option<(f32, usize)> {
            let (sign, i) = if *tok(i) == Tok::Minus { (-1.0, i + 1) } else { (1.0, i) };
            let v = match (tok(i), kind) {
                (Tok::Int(n), Kind::Int) => *n as f32,
                (Tok::Float(f), Kind::Float) => *f,
                _ => return None,
            };
            Some((sign * v, i + 1))
        };

        if *tok(at + 2) != Tok::Eq {
            return None;
        }
        let (start, i) = literal(at + 3)?;
        if *tok(i) != Tok::Semi || !is_name(i + 1) {
            return None;
        }
        let cmp = match tok(i + 2) {
            Tok::Lt => 1,
            Tok::Le => 2,
            Tok::Gt => 3,
            Tok::Ge => 4,
            Tok::NotEq => 5,
            _ => return None,
        };
        let (limit, i) = literal(i + 3)?;
        if *tok(i) != Tok::Semi {
            return None;
        }
        let (step, close) = match (tok(i + 1), tok(i + 2)) {
            (Tok::Ident(_), Tok::PlusPlus) if is_name(i + 1) => (1.0, i + 3),
            (Tok::Ident(_), Tok::MinusMinus) if is_name(i + 1) => (-1.0, i + 3),
            (Tok::PlusPlus, Tok::Ident(_)) if is_name(i + 2) => (1.0, i + 3),
            (Tok::MinusMinus, Tok::Ident(_)) if is_name(i + 2) => (-1.0, i + 3),
            (Tok::Ident(_), op @ (Tok::PlusEq | Tok::MinusEq)) if is_name(i + 1) => {
                let (v, close) = literal(i + 3)?;
                (if *op == Tok::PlusEq { v } else { -v }, close)
            }
            _ => return None,
        };
        if *tok(close) != Tok::RParen || step == 0.0 {
            return None;
        }

        let mut values = [0u32; MAX_UNROLL];
        let mut count = 0usize;
        let mut v = start;
        loop {
            let enter = match cmp {
                1 => v < limit,
                2 => v <= limit,
                3 => v > limit,
                4 => v >= limit,
                5 => v != limit,
                _ => return None,
            };
            if !enter {
                break;
            }
            if count == MAX_UNROLL {
                return None;
            }
            values[count] = v.to_bits();
            count += 1;
            v += step;
        }

        let body = close + 1;
        let end = self.statement_end(body);
        let exits = (body..end).any(|i| match tok(i) {
            Tok::Ident(s) => s == "break" || s == "continue" || (s == "return" && !self.frames.is_empty()),
            _ => false,
        });
        let cost = (end - body).saturating_mul(count);
        let too_big = cost > self.unroll_tokens_remaining;
        if count == 0 || exits || too_big || self.may_write(body, end, name) {
            return None;
        }
        self.unroll_tokens_remaining -= cost;
        Some(Unroll { name: name.as_str().to_string(), kind, values, count, body })
    }

    /// Compiles the body once per trip, with the loop variable as a constant.
    fn unrolled(&mut self, mut unroll: Unroll) -> Result<(), String> {
        for i in 0..unroll.count {
            let v = f32::from_bits(unroll.values[i]);
            self.toks.pos = unroll.body;
            self.b.push_scope();
            let c = self.b.constant(unroll.kind, v);
            let name =
                if i + 1 == unroll.count { std::mem::take(&mut unroll.name) } else { unroll.name.clone() };
            self.b.declare(name, c, false);
            let r = self.scoped_stmt();
            self.b.pop_scope();
            r?;
        }
        Ok(())
    }

    fn while_stmt(&mut self) -> Result<(), String> {
        self.advance();
        let close = self.closing_paren(self.toks.pos + 1)?;
        let (looping, continues) = self.loop_flags(close + 1)?;
        let top = self.b.loop_top();
        self.toks.expect(&Tok::LParen)?;
        let cond = self.expr()?;
        self.toks.expect(&Tok::RParen)?;
        let l = self.begin_loop(top, Some(cond), looping)?;
        let iterating = continues.then(|| self.b.new_flag(true));
        self.loops.push(LoopFrame { looping, iterating });
        self.break_stack.push(BreakScope::Loop);
        if let Some(flag) = iterating {
            self.b.rearm_flag(flag);
        }
        self.scoped_stmt()?;
        self.pop_loop();
        self.b.end_loop(l);
        Ok(())
    }

    /// `do body while (cond);` runs as `go = true; while (go) { body; go = cond; }`.
    fn do_stmt(&mut self) -> Result<(), String> {
        self.advance();
        let (looping, continues) = self.loop_flags(self.toks.pos)?;
        let go = self.b.new_flag(true);
        let top = self.b.loop_top();
        let go_val = self.b.flag_val(go);
        let l = self.begin_loop(top, Some(go_val), looping)?;
        let iterating = continues.then(|| self.b.new_flag(true));
        self.loops.push(LoopFrame { looping, iterating });
        self.break_stack.push(BreakScope::Loop);
        if let Some(flag) = iterating {
            self.b.rearm_flag(flag);
        }
        self.scoped_stmt()?;
        self.pop_loop();
        if !self.toks.eat_ident("while") {
            return Err("expected 'while' after the do body".into());
        }
        let cond = self.condition()?;
        let cond_val = self.b.flag_val(cond);
        let go_val = self.b.flag_val(go);
        let place = self.b.place_of(&go_val);
        self.b.store(&place, &cond_val)?;
        self.toks.expect(&Tok::Semi)?;
        self.b.end_loop(l);
        Ok(())
    }

    /// `switch (expr) { case C: ... default: ... }` lowered to per-lane flag masks, or to an
    /// `if`/`else` chain when every group ends in a `break` (no fallthrough).
    fn switch_stmt(&mut self) -> Result<(), String> {
        self.require_es3("a switch statement")?;
        self.advance();
        self.toks.expect(&Tok::LParen)?;
        let scrutinee = self.expr()?;
        self.toks.expect(&Tok::RParen)?;
        if scrutinee.ty.kind() == Kind::Bool || !scrutinee.ty.is_scalar() {
            return Err(format!("switch needs a scalar integer, found {}", scrutinee.ty));
        }
        let open = self.toks.pos;
        if *self.toks.peek() != Tok::LBrace {
            return Err("expected '{' after 'switch (...)'".into());
        }
        let close = self.skip_balanced_toks(&Tok::LBrace, &Tok::RBrace)?;
        self.toks.pos = open + 1;
        let labels = self.scan_cases(open, close)?;
        self.toks.pos = open;
        self.toks.expect(&Tok::LBrace)?;
        self.b.push_scope();
        let result = if let Some(groups) = self.clean_switch_groups(&labels, close) {
            self.clean_switch(&labels, &scrutinee, groups, close)
        } else {
            let broken = self.b.new_flag(true);
            let entered = self.b.new_flag(false);
            self.break_stack.push(BreakScope::Switch);
            self.switch_frames.push(SwitchFrame { broken });
            let r = self.switch_groups(&labels, &scrutinee, entered, broken, open, close);
            self.switch_frames.pop();
            self.break_stack.pop();
            self.cleared.retain(|&f| f != broken);
            r
        };
        self.b.pop_scope();
        result?;
        self.toks.pos = close + 1;
        Ok(())
    }

    /// Records every `case` / `default` label.
    fn scan_cases(&mut self, open: usize, close: usize) -> Result<Vec<CaseLabel>, String> {
        let mut labels = Vec::new();
        let mut depth = 0i32;
        let mut i = open + 1;
        while i < close {
            if *self.toks.tok(i) == Tok::LBrace {
                depth += 1;
                i += 1;
            } else if *self.toks.tok(i) == Tok::RBrace {
                depth -= 1;
                i += 1;
            } else if matches!(self.toks.tok(i), Tok::Ident(s) if s == "case" || s == "default") {
                if depth != 0 {
                    // A nested switch or block owns this label; its own statement parses it.
                    i += 1;
                    continue;
                }
                let is_default = matches!(self.toks.tok(i), Tok::Ident(s) if s == "default");
                self.toks.pos = i + 1;
                let value = if is_default { None } else { Some(self.expr()?) };
                self.toks.expect(&Tok::Colon)?;
                let body_start = self.toks.pos;
                labels.push(CaseLabel { label_pos: i, body_start, value });
                i = body_start;
            } else {
                i += 1;
            }
        }
        Ok(labels)
    }

    /// Groups the labels of a `switch` that cannot fall through: each body must end with a
    /// standalone trailing `break`, or (for the last body only) have no `break` at all.
    fn clean_switch_groups(&self, labels: &[CaseLabel], close: usize) -> Option<Vec<SwitchGroup>> {
        if labels.is_empty() {
            return None;
        }
        let tok = |i: usize| self.toks.tok(i);
        let mut groups = Vec::new();
        let mut saw_default = false;
        let mut idx = 0;
        while idx < labels.len() {
            let start = idx;
            // Consecutive labels with nothing between them share one body.
            while idx + 1 < labels.len() && labels[idx].body_start == labels[idx + 1].label_pos {
                idx += 1;
            }
            let body_start = labels[idx].body_start;
            let body_end = labels.get(idx + 1).map_or(close, |next| next.label_pos);
            let defaults = labels[start..=idx].iter().filter(|l| l.value.is_none()).count();
            if defaults > 1 || (defaults == 1 && idx > start) || (defaults == 1 && saw_default) {
                return None;
            }
            let is_default = defaults == 1;
            saw_default |= is_default;
            let mut breaks = 0usize;
            let mut last_break = None;
            for i in body_start..body_end {
                if matches!(tok(i), Tok::Ident(s) if s == "break") {
                    breaks += 1;
                    last_break = Some(i);
                }
            }
            let trailing = last_break.filter(|&b| {
                Some(b + 1) == body_end.checked_sub(1)
                    && *tok(b + 1) == Tok::Semi
                    && (b == body_start
                        || matches!(tok(b - 1), Tok::Semi | Tok::LBrace | Tok::RBrace))
            });
            let break_at = if let Some(b) = trailing {
                if breaks != 1 {
                    return None;
                }
                Some(b)
            } else if body_end == close && breaks == 0 {
                None
            } else {
                return None;
            };
            groups.push(SwitchGroup {
                labels: start..idx + 1,
                body_start,
                body_end,
                break_at,
                is_default,
            });
            idx += 1;
        }
        Some(groups)
    }

    /// Lowers a fallthrough-free `switch` as `if / else if / else`, with `default` last.
    fn clean_switch(
        &mut self,
        labels: &[CaseLabel],
        scrutinee: &Val,
        groups: Vec<SwitchGroup>,
        close: usize,
    ) -> Result<(), String> {
        let mut default = None;
        let mut cases = Vec::new();
        for group in groups {
            if group.is_default {
                default = Some(group);
            } else {
                cases.push(group);
            }
        }
        if cases.is_empty() {
            return match default {
                Some(group) => self.switch_group_body(&group),
                None => Ok(()),
            };
        }
        let mut branches = Vec::with_capacity(cases.len());
        for (i, group) in cases.iter().enumerate() {
            if i > 0 {
                if let Some(parent) = branches.last_mut() {
                    self.b.begin_else(parent);
                }
            }
            let cond = self.switch_group_cond(labels, scrutinee, group)?;
            branches.push(self.b.begin_if(cond.lane(0)));
            self.switch_group_body(group)?;
        }
        if let Some(group) = &default {
            if let Some(parent) = branches.last_mut() {
                self.b.begin_else(parent);
            }
            self.switch_group_body(group)?;
        }
        for branch in branches.into_iter().rev() {
            self.b.end_if(branch);
        }
        self.toks.pos = close + 1;
        Ok(())
    }

    /// The OR of a case group's `scrutinee == value` tests.
    fn switch_group_cond(
        &mut self,
        labels: &[CaseLabel],
        scrutinee: &Val,
        group: &SwitchGroup,
    ) -> Result<Val, String> {
        let mut cond: Option<Val> = None;
        for label in labels.get(group.labels.clone()).unwrap_or(&[]) {
            let Some(value) = &label.value else { continue };
            let hit = self.b.compare(Cmp::Eq, scrutinee, value)?;
            cond = Some(match cond {
                Some(previous) => self.b.or(&previous, &hit)?,
                None => hit,
            });
        }
        cond.ok_or_else(|| "switch case group has no case".to_string())
    }

    /// Compiles one case group's statements, skipping its trailing `break`.
    fn switch_group_body(&mut self, group: &SwitchGroup) -> Result<(), String> {
        let limit = group.break_at.unwrap_or(group.body_end);
        self.toks.pos = group.body_start;
        let r = self.compile_statements(limit);
        if r.is_ok() {
            self.toks.pos = group.body_end;
        }
        r
    }

    /// Emits one gated mask per case group, with fallthrough and `break` handled by flags.
    fn switch_groups(
        &mut self,
        labels: &[CaseLabel],
        scrutinee: &Val,
        entered: u16,
        broken: u16,
        open: usize,
        close: usize,
    ) -> Result<(), String> {
        if labels.is_empty() {
            // No label can match, so the body never runs; parse it under a false mask.
            let never = self.b.const_bool(false).lane(0);
            let gate = self.b.begin_if(never);
            self.toks.pos = open + 1;
            let r = self.compile_statements(close);
            self.b.end_if(gate);
            return r;
        }
        let hits: Vec<Option<Val>> = labels
            .iter()
            .map(|label| match &label.value {
                Some(value) => self.b.compare(Cmp::Eq, scrutinee, value).map(Some),
                None => Ok(None),
            })
            .collect::<Result<_, _>>()?;
        let mut any_case: Option<Val> = None;
        if labels.iter().any(|label| label.value.is_none()) {
            for hit in hits.iter().flatten() {
                any_case = Some(match any_case {
                    Some(previous) => self.b.or(&previous, hit)?,
                    None => hit.clone(),
                });
            }
        }
        let switch_mark = self.cleared.len();
        for (i, label) in labels.iter().enumerate() {
            let limit = labels.get(i + 1).map_or(close, |next| next.label_pos);
            let case_hit = match &hits[i] {
                Some(hit) => hit.clone(),
                None => match &any_case {
                    Some(any) => self.b.not(any)?,
                    None => self.b.const_bool(true),
                },
            };
            // `live` is false for lanes that broke, returned, or discarded in earlier groups.
            let mut live = self.b.flag_val(broken);
            for &flag in self.cleared.get(switch_mark..).unwrap_or(&[]) {
                if flag != broken {
                    let still = self.b.flag_val(flag);
                    live = self.b.and(&live, &still)?;
                }
            }
            let entered_val = self.b.flag_val(entered);
            let hit = self.b.or(&entered_val, &case_hit)?;
            let enter = self.b.and(&hit, &live)?;
            let place = self.b.place_of(&entered_val);
            self.b.store(&place, &enter)?;
            let cond = self.b.flag_val(entered).lane(0);
            let branch = self.b.begin_if(cond);
            self.toks.pos = label.body_start;
            let body = self.compile_statements(limit);
            self.b.end_if(branch);
            body?;
        }
        Ok(())
    }

    /// Compiles statements up to token `limit`, gating the rest after a `break` / `return`.
    fn compile_statements(&mut self, limit: usize) -> Result<(), String> {
        let mut gates = Vec::new();
        while self.toks.pos < limit {
            let mark = self.cleared.len();
            self.stmt()?;
            if self.cleared.len() > mark && self.toks.pos < limit {
                let live = self.live_mask(mark)?;
                gates.push(self.b.begin_if(live));
            }
        }
        for gate in gates.into_iter().rev() {
            self.b.end_if(gate);
        }
        Ok(())
    }

    /// Emits the loop test: the condition (true when absent), limited to lanes still looping.
    fn begin_loop(&mut self, top: u32, cond: Option<Val>, looping: Option<u16>) -> Result<crate::shader::codegen::Loop, String> {
        let cond = match (cond, looping) {
            (Some(c), _) if c.ty.kind() != Kind::Bool => {
                return Err(err_loop_condition(&c.ty));
            }
            (Some(c), Some(f)) => {
                let flag = self.b.flag_val(f);
                self.b.and(&c, &flag)?
            }
            (Some(c), None) => c,
            (None, Some(f)) => self.b.flag_val(f),
            (None, None) => self.b.const_bool(true),
        };
        Ok(self.b.begin_loop(top, Some(cond.lane(0))))
    }

    /// The `looping` flag, if the body can `break`, and whether it can `continue`.
    fn loop_flags(&mut self, body_at: usize) -> Result<(Option<u16>, bool), String> {
        let end = self.statement_end(body_at);
        let mut has_break = false;
        let mut has_continue = false;
        let mut has_return = false;
        for i in body_at..end {
            if let Tok::Ident(s) = self.toks.tok(i) {
                match s.as_bytes() {
                    b"break" => has_break = true,
                    b"continue" => has_continue = true,
                    b"return" => has_return = true,
                    _ => {}
                }
            }
        }
        let breaks = has_break || (!self.frames.is_empty() && has_return);
        Ok((breaks.then(|| self.b.new_flag(true)), has_continue))
    }

    /// The token index just past the statement starting at `at`.
    fn statement_end(&self, at: usize) -> usize {
        let mut depth = 0i32;
        let mut i = at;
        loop {
            match self.toks.tok(i) {
                Tok::Eof => return i,
                Tok::LBrace | Tok::LParen | Tok::LBracket => depth += 1,
                Tok::RParen | Tok::RBracket => depth -= 1,
                Tok::RBrace => {
                    depth -= 1;
                    if depth <= 0 {
                        return i + 1;
                    }
                }
                Tok::Semi if depth == 0 => return i + 1,
                _ => {}
            }
            i += 1;
        }
    }

    /// True if the tokens in `from..to` call nothing and write only variables of the innermost
    /// scope (a `for` header's declarations).
    fn writes_only_header_locals(&self, from: usize, to: usize) -> bool {
        (from..to).all(|i| match self.toks.tok(i) {
            Tok::Ident(name) => {
                let written = matches!(
                    self.toks.tok(i + 1),
                    Tok::Eq
                        | Tok::PlusEq
                        | Tok::MinusEq
                        | Tok::StarEq
                        | Tok::SlashEq
                        | Tok::PercentEq
                        | Tok::PlusPlus
                        | Tok::MinusMinus
                ) || (i > from && matches!(self.toks.tok(i - 1), Tok::PlusPlus | Tok::MinusMinus));
                let called = *self.toks.tok(i + 1) == Tok::LParen;
                !called && (!written || self.b.declared_in_innermost_scope(name))
            }
            Tok::Dot | Tok::LBracket => false,
            _ => true,
        })
    }

    /// The index of the first `)` at nesting depth 0 from `from`.
    fn closing_paren(&self, from: usize) -> Result<usize, String> {
        let mut depth = 0;
        let mut i = from;
        loop {
            match self.toks.tok(i) {
                Tok::LParen => depth += 1,
                Tok::RParen if depth == 0 => return Ok(i),
                Tok::RParen => depth -= 1,
                Tok::Eof => return Err("unclosed '('".into()),
                _ => {}
            }
            i += 1;
        }
    }

    fn loop_exit(&mut self, is_break: bool) -> Result<(), String> {
        let word = if is_break { "break" } else { "continue" };
        self.advance();
        self.toks.expect(&Tok::Semi)?;
        let break_base = self.frames.last().map_or(0, |f| f.break_base);
        let top = self.break_stack.get(break_base..).and_then(|s| s.last()).copied();
        if is_break && top == Some(BreakScope::Switch) {
            let broken = self.switch_frames.last().map(|f| f.broken).ok_or("'break' flag missing")?;
            self.b.set_flag(broken, false);
            self.cleared.push(broken);
            return Ok(());
        }
        let loop_base = self.frames.last().map_or(0, |f| f.loop_base);
        let flag = {
            let l = self.loops.get(loop_base..).and_then(|l| l.last());
            let l = l.ok_or_else(|| err_loop_exit_outside(word))?;
            if is_break { l.looping } else { l.iterating }
        };
        let flag = flag.ok_or_else(|| err_loop_flag_missing(word))?;
        self.b.set_flag(flag, false);
        self.cleared.push(flag);
        Ok(())
    }

    fn return_stmt(&mut self) -> Result<(), String> {
        self.advance();
        let value = if *self.toks.peek() == Tok::Semi { None } else { Some(self.expr()?) };
        self.toks.expect(&Tok::Semi)?;
        if self.frames.is_empty() {
            // `return` from main: write the stage outputs and stop this lane.
            if value.is_some() {
                return Err("main cannot return a value".into());
            }
            self.store_stage_outputs()?;
            let single_zero = matches!(self.color_out.as_slice(), [(_, 0)]);
            let retires = self.stage == ShaderStage::Fragment
                && single_zero
                && self.frag_data.is_empty();
            if !retires {
                let flag = match self.main_live {
                    Some(f) => f,
                    None => {
                        let f = self.b.new_flag(true);
                        self.main_live = Some(f);
                        f
                    }
                };
                self.b.set_flag(flag, false);
                self.cleared.push(flag);
            }
            return Ok(());
        }
        let ret_ty = self
            .frames
            .last()
            .ok_or("missing call frame")?
            .ret_ty
            .clone();
        let value = match (value, &ret_ty) {
            (Some(v), Some(ty)) => {
                let name = self.frames.last().map_or("", |f| f.name.as_str());
                Some(self.b.coerce(&v, ty).map_err(|e| format!("returning from '{name}': {e}"))?)
            }
            (None, None) => None,
            (Some(_), None) => {
                let name = self.frames.last().map_or("", |f| f.name.as_str());
                return Err(err_void_return_value(name));
            }
            (None, Some(ty)) => {
                let name = self.frames.last().map_or("", |f| f.name.as_str());
                return Err(err_missing_return(name, ty));
            }
        };
        let Some(running) = self.frames.last().and_then(|f| f.running) else {
            // The single closing `return`: its value is the call's result, with no copy.
            if let Some(frame) = self.frames.last_mut() {
                frame.result = value;
            }
            return Ok(());
        };
        if let (Some(v), Some(slot)) = (value, self.frames.last().and_then(|f| f.slot.as_ref())) {
            let place = self.b.place_of(slot);
            self.b.store(&place, &v)?;
        }
        self.b.set_flag(running, false);
        self.cleared.push(running);
        let loop_base = self.frames.last().map_or(0, |f| f.loop_base);
        for l in self.loops.get(loop_base..).unwrap_or(&[]) {
            if let Some(f) = l.looping {
                self.b.set_flag(f, false);
                self.cleared.push(f);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::math::{Lane16, Lane4};
    use crate::shader::ir::{
        frag_out, needs_quad_neighbours, BitUnOp, CompiledShader, NullSampler, Op, TextureSampler,
        MAX_MRT_OUTPUTS,
    };
    use crate::shader::codegen::MAX_RAW_OPS;
    use crate::shader::opt::optimize_and_verify;
    use crate::shader::vm::{FragmentBuiltins, ShaderVm};

    fn compile(src: &str, stage: ShaderStage, api: GlApi) -> Result<RawShader, String> {
        compile_stage(src, stage, api)
    }

    fn ok(src: &str, stage: ShaderStage, api: GlApi) -> RawShader {
        match compile(src, stage, api) {
            Ok(s) => s,
            Err(e) => panic!("{e}\n{src}"),
        }
    }

    fn err(src: &str, stage: ShaderStage, api: GlApi) -> String {
        match compile(src, stage, api) {
            Ok(_) => panic!("expected an error:\n{src}"),
            Err(e) => e,
        }
    }

    const BLINN_VS: &str = r#"
precision highp float;
attribute vec3 a_position;
attribute vec3 a_normal;
attribute vec2 a_uv;
uniform mat4 u_model;
uniform mat4 u_viewProj;
uniform mat3 u_normalMatrix;
varying vec3 v_worldPos;
varying vec3 v_normal;
varying vec2 v_uv;
void main() {
  vec4 world = u_model * vec4(a_position, 1.0);
  v_worldPos = world.xyz;
  v_normal = normalize(u_normalMatrix * a_normal);
  v_uv = a_uv;
  gl_Position = u_viewProj * world;
}
"#;

    const BLINN_FS: &str = r#"
precision highp float;
varying vec3 v_worldPos;
varying vec3 v_normal;
varying vec2 v_uv;
uniform sampler2D u_albedo;
uniform vec3 u_eye;
uniform vec3 u_lightPos[3];
uniform vec3 u_lightColor[3];
void main() {
  vec3 n = normalize(v_normal);
  vec3 albedo = texture2D(u_albedo, v_uv).rgb;
  vec3 color = albedo * 0.05;
  for (int i = 0; i < 3; i++) {
    vec3 L = u_lightPos[i] - v_worldPos;
    float d = length(L);
    vec3 l = L / d;
    float diff = max(dot(n, l), 0.0);
    vec3 V = normalize(u_eye - v_worldPos);
    vec3 H = normalize(l + V);
    float spec = pow(max(dot(n, H), 0.0), 64.0);
    color += (albedo * diff + vec3(spec)) * u_lightColor[i] / (1.0 + 0.1 * d * d);
  }
  gl_FragColor = vec4(color, 1.0);
}
"#;

    #[test]
    fn blinn_phong_compiles_with_reflection() {
        let vs = ok(BLINN_VS, ShaderStage::Vertex, GlApi::WebGl1);
        assert_eq!(vs.stage, ShaderStage::Vertex);
        assert_eq!(vs.reflection.attributes.len(), 3);
        assert_eq!(vs.reflection.attributes[0].name, "a_position");
        assert_eq!(vs.reflection.attributes[0].ty, GlType::Vec3);
        assert_eq!(vs.reflection.varyings.len(), 3);
        assert_eq!(vs.reflection.varyings[0].slot_start, 0);
        assert_eq!(vs.reflection.varyings[1].slot_start, 3);
        assert_eq!(vs.reflection.uniform_f32_count, 16 + 16 + 9);
        assert!(vs.ops.iter().any(|op| matches!(op, Op::StoreOutput { slot: 0, .. })));

        let fs = ok(BLINN_FS, ShaderStage::Fragment, GlApi::WebGl1);
        assert_eq!(fs.reflection.sampler_count, 1);
        assert_eq!(fs.reflection.color_output_count, 1);
        assert!(!fs.reflection.uses_discard);
        let light = fs.reflection.uniforms.iter().find(|u| u.name == "u_lightPos").expect("u_lightPos");
        assert_eq!(light.array_len, 3);
        assert_eq!(light.ty, GlType::Vec3);
        let albedo = fs.reflection.uniforms.iter().find(|u| u.name == "u_albedo").expect("u_albedo");
        assert_eq!(albedo.sampler_slot, Some(0));
        assert!(fs.ops.iter().any(|op| matches!(op, Op::Sample2D { sampler: 0, .. })));
        assert!(fs.ops.iter().any(|op| matches!(op, Op::ReturnVec4 { .. })));
    }

    const MAPLIBRE_VS: &str = r#"
precision mediump float;
uniform mat4 u_matrix;uniform bool u_flat;uniform float u_size[4];
attribute vec2 a_pos;attribute float a_size;
varying vec2 v_pos;
void main(){v_pos=a_pos;gl_Position=u_matrix*vec4(a_pos,0.0,1.0);}
"#;

    const MAPLIBRE_FS: &str = r#"
precision mediump float;
uniform sampler2D u_image;uniform float u_opacity;uniform bool u_flat;
varying vec2 v_pos;
float unpack_float(vec4 v){return dot(v,vec4(1.0,1.0/255.0,1.0/65025.0,1.0/16581375.0));}
void main(){vec2 uv=v_pos;vec4 c=texture2D(u_image,uv);if(u_flat){gl_FragColor=vec4(c.rgb*u_opacity,1.0);return;}float d=unpack_float(c);vec2 p=gl_FragCoord.xy;gl_FragColor=vec4(vec3(d)*u_opacity,p.x*0.0);}
"#;

    #[test]
    fn maplibre_minified_compiles() {
        let vs = ok(MAPLIBRE_VS, ShaderStage::Vertex, GlApi::WebGl1);
        assert_eq!(vs.reflection.attributes.len(), 2);
        assert_eq!(vs.reflection.varyings.len(), 1);
        let weights = vs.reflection.uniforms.iter().find(|u| u.name == "u_size").expect("u_size");
        assert_eq!(weights.array_len, 4);

        let fs = ok(MAPLIBRE_FS, ShaderStage::Fragment, GlApi::WebGl1);
        assert_eq!(fs.reflection.uniforms.iter().filter(|u| u.sampler_slot.is_some()).count(), 1);
        // The helper's early `return` and `main`'s early `return` both lower to control flow.
        assert!(fs.ops.iter().any(|op| matches!(op, Op::MaskPush { .. })));
        assert!(fs.ops.iter().any(|op| matches!(op, Op::ReturnVec4 { .. })));
    }

    const THREE_VS: &str = r#"
precision highp float;
attribute vec3 a_position;
attribute vec3 a_normal;
uniform mat4 u_modelView;
varying vec3 v_normal;
varying vec3 v_view;
void main(){vec4 mv=u_modelView*vec4(a_position,1.0);v_view=mv.xyz;v_normal=a_normal;gl_Position=mv;}
"#;

    const THREE_FS: &str = r#"
#define PI 3.141592653589793
precision highp float;
struct Light{vec3 pos;vec3 color;};
uniform Light u_light;
uniform samplerCube u_envMap;
varying vec3 v_normal;
varying vec3 v_view;
void main(){vec3 n=normalize(v_normal);vec3 L=normalize(u_light.pos-v_view);float d=max(dot(n,L),0.0);if(d<0.001)discard;vec3 env=textureCube(u_envMap,reflect(-v_view,n)).rgb;gl_FragColor=vec4(u_light.color*d+env*PI*0.01,1.0);}
"#;

    #[test]
    fn threejs_struct_and_cube_compile() {
        ok(THREE_VS, ShaderStage::Vertex, GlApi::WebGl1);
        let fs = ok(THREE_FS, ShaderStage::Fragment, GlApi::WebGl1);
        assert!(fs.reflection.uses_discard);
        let pos = fs.reflection.uniforms.iter().find(|u| u.name == "u_light.pos").expect("u_light.pos");
        assert_eq!(pos.ty, GlType::Vec3);
        let color = fs.reflection.uniforms.iter().find(|u| u.name == "u_light.color").expect("u_light.color");
        assert_eq!(color.ty, GlType::Vec3);
        assert!(fs.reflection.uniforms.iter().any(|u| u.name == "u_envMap" && u.ty == GlType::SamplerCube));
        assert!(fs.ops.iter().any(|op| matches!(op, Op::SampleCube { .. })));
        assert!(fs.ops.iter().any(|op| matches!(op, Op::Discard)));
    }

    const ES3_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec3 a_position;
layout(location = 1) in vec3 a_normal;
uniform Scene { mat4 mvp; vec4 fog; };
flat out int v_id;
out vec3 v_normal;
void main(){v_id=gl_VertexID+gl_InstanceID;v_normal=a_normal;gl_Position=mvp*vec4(a_position,1.0);}
"#;

    const ES3_FS: &str = r#"#version 300 es
precision highp float;
precision highp sampler2D;
flat in int v_id;
in vec3 v_normal;
uniform sampler2D u_tex;
out vec4 fragColor;
void main(){vec4 c=texelFetch(u_tex,ivec2(gl_FragCoord.xy),0);vec3 n=normalize(v_normal);float edge=dFdx(n.x)+dFdy(n.y);fragColor=vec4(c.rgb*edge+vec3(float(v_id)*0.0),1.0);}
"#;

    #[test]
    fn essl300_features_compile() {
        let vs = ok(ES3_VS, ShaderStage::Vertex, GlApi::WebGl2);
        assert_eq!(vs.reflection.attributes[0].location, Some(0));
        assert_eq!(vs.reflection.attributes[1].location, Some(1));
        assert_eq!(vs.reflection.attributes[0].slot_start, 0);
        assert_eq!(vs.reflection.attributes[1].slot_start, 4);
        assert!(vs.reflection.varyings.iter().any(|v| v.name == "v_id" && v.flat));
        let mvp = vs.reflection.uniforms.iter().find(|u| u.name == "Scene.mvp").expect("Scene.mvp");
        assert_eq!(mvp.ty, GlType::Mat4);
        assert_eq!(mvp.block_name.as_deref(), Some("Scene"));
        assert!(vs.ops.iter().any(|op| matches!(op, Op::LoadBuiltin { id, .. } if *id == builtin_id::VERTEX_ID)));

        let fs = ok(ES3_FS, ShaderStage::Fragment, GlApi::WebGl2);
        assert_eq!(fs.reflection.color_output_count, 1);
        assert!(fs.reflection.varyings.iter().any(|v| v.name == "v_id" && v.flat));
        assert!(fs.ops.iter().any(|op| matches!(op, Op::TexelFetch2D { .. })));
        assert!(fs.ops.iter().any(|op| matches!(op, Op::DfDx { .. })));
        assert!(fs.ops.iter().any(|op| matches!(op, Op::DfDy { .. })));
    }

    #[test]
    fn negative_cases_return_errors() {
        let recursion = err(
            "precision highp float;\nfloat f(float x){return f(x);}\nvoid main(){gl_FragColor=vec4(f(1.0));}",
            ShaderStage::Fragment,
            GlApi::WebGl1,
        );
        assert!(recursion.contains("recursion"), "{recursion}");

        let version = err(ES3_FS, ShaderStage::Fragment, GlApi::WebGl1);
        assert!(version.contains("WebGL 1"), "{version}");

        let syntax = err("precision highp float;\nvoid main( { gl_FragColor = vec4(1.0); }", ShaderStage::Fragment, GlApi::WebGl1);
        assert!(syntax.starts_with("line "), "{syntax}");

        let vertex_discard = err("void main(){discard;}", ShaderStage::Vertex, GlApi::WebGl1);
        assert!(vertex_discard.contains("discard"), "{vertex_discard}");
    }

    #[test]
    fn overload_calling_another_overload_inlines() {
        let src = r#"
precision highp float;
float sampleLum(vec2 uv) { return uv.x + uv.y; }
float sampleLum(vec2 uv, float bias) { return sampleLum(uv) + bias; }
void main() { gl_FragColor = vec4(sampleLum(vec2(0.25, 0.5), 0.125)); }
"#;
        let (outputs, alive) = run_fragment(src, GlApi::WebGl1, &[], &NullSampler);
        assert!(alive.all_true());
        assert_eq!(outputs[0][0].to_array()[0], 0.875);
    }

    #[test]
    fn direct_recursion_still_rejected() {
        let src = concat!(
            "precision highp float;\n",
            "float f(float x){return f(x);}\n",
            "void main(){gl_FragColor=vec4(f(1.0));}"
        );
        let e = err(src, ShaderStage::Fragment, GlApi::WebGl1);
        assert!(e.contains("recursion is not allowed"), "{e}");
    }

    #[test]
    fn mutual_recursion_across_overloads_still_rejected() {
        let src = concat!(
            "precision highp float;\n",
            "float f(float x){return f(x, 1.0);}\n",
            "float f(float x, float y){return f(x);}\n",
            "void main(){gl_FragColor=vec4(f(1.0));}"
        );
        let e = err(src, ShaderStage::Fragment, GlApi::WebGl1);
        assert!(e.contains("recursion is not allowed"), "{e}");
    }

    #[test]
    fn gl_frag_data_writes_multiple_attachments() {
        let src = "precision mediump float;\nvoid main(){gl_FragData[1]=vec4(1.0);gl_FragData[0]=vec4(0.5);}\n";
        let fs = ok(src, ShaderStage::Fragment, GlApi::WebGl1);
        assert_eq!(fs.reflection.color_output_count, 2);
        let slots: Vec<u16> = fs
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::StoreOutput { slot, .. } => Some(*slot),
                _ => None,
            })
            .collect();
        assert!(slots.contains(&0) && slots.contains(&4), "{slots:?}");
    }

    #[test]
    fn struct_array_and_block_uniforms_flatten() {
        let src = r#"#version 300 es
precision highp float;
struct Light { vec3 pos; vec3 color; };
uniform Light u_lights[2];
uniform Scene { mat4 viewProj; } scene;
out vec4 fragColor;
void main() {
  vec3 c = u_lights[0].pos + u_lights[1].color + scene.viewProj[3].xyz;
  fragColor = vec4(c, 1.0);
}
"#;
        let fs = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
        let names: Vec<&str> = fs.reflection.uniforms.iter().map(|u| u.name.as_str()).collect();
        for want in ["u_lights[0].pos", "u_lights[0].color", "u_lights[1].pos", "u_lights[1].color", "Scene.viewProj"] {
            assert!(names.contains(&want), "missing {want}: {names:?}");
        }
        let block = fs.reflection.uniforms.iter().find(|u| u.name == "Scene.viewProj").expect("block");
        assert_eq!(block.block_name.as_deref(), Some("Scene"));
        assert_eq!(fs.reflection.uniform_f32_count, 12 + 16);
    }

    #[test]
    fn arrays_construct_index_and_length() {
        let src = r#"
precision highp float;
uniform float u_weights[4];
void main() {
  float k[3] = float[3](0.25, 0.5, 0.25);
  int i = 1;
  float acc = k[0] * u_weights[0] + k[i] * u_weights[1];
  float n = float(k.length());
  gl_FragColor = vec4(acc, n, k[2], 1.0);
}
"#;
        let fs = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
        let w = fs.reflection.uniforms.iter().find(|u| u.name == "u_weights").expect("u_weights");
        assert_eq!(w.array_len, 4);
        assert!(fs.ops.iter().any(|op| matches!(op, Op::Select { .. })));
    }

    /// More varying declarations than `MAX_VARYING_SLOTS` still filter by static use.
    #[test]
    fn fragment_varyings_past_the_slot_limit_filter_by_use() {
        let mut src = String::from("precision highp float;\n");
        for i in 0..70 {
            src.push_str(&format!("varying float v{i};\n"));
        }
        src.push_str("void main(){ gl_FragColor = vec4(v69, 0.0, 0.0, 1.0); }\n");
        let fs = ok(&src, ShaderStage::Fragment, GlApi::WebGl1);
        assert_eq!(fs.reflection.varyings.len(), 1);
        assert_eq!(fs.reflection.varyings[0].name, "v69");
    }

    #[test]
    fn invariant_statements_are_accepted() {
        let src = r#"
precision highp float;
varying vec2 v_pos;
invariant v_pos;
invariant gl_Position;
void main(){v_pos=vec2(0.0);gl_Position=vec4(1.0);}
"#;
        let vs = ok(src, ShaderStage::Vertex, GlApi::WebGl1);
        assert_eq!(vs.reflection.varyings.len(), 1);
    }

    #[test]
    fn repeated_swizzle_is_only_rejected_as_an_assignment_target() {
        let src = r#"
precision highp float;
void main() {
  vec4 comp = vec4(1.0);
  comp -= comp.xxyz * vec4(0.25);
  gl_FragColor = comp;
}
"#;
        ok(src, ShaderStage::Fragment, GlApi::WebGl1);

        let bad = r#"
precision highp float;
void main() {
  vec4 comp = vec4(1.0);
  comp.xxyz = vec4(0.0);
  gl_FragColor = comp;
}
"#;
        let e = err(bad, ShaderStage::Fragment, GlApi::WebGl1);
        assert!(e.contains("repeats a component"), "{e}");
    }

    fn fragment_builtins() -> FragmentBuiltins {
        FragmentBuiltins {
            frag_coord_x: Lane16::zero(),
            frag_coord_y: Lane16::zero(),
            frag_coord_z: Lane16::zero(),
            frag_coord_w: Lane16::splat_f32(1.0),
            front_facing: Lane16::all_ones(),
            point_coord_x: Lane16::zero(),
            point_coord_y: Lane16::zero(),
        }
    }

    /// Compiles, optimizes and executes a fragment shader over all 16 lanes.
    fn run_fragment(
        src: &str,
        api: GlApi,
        inputs: &[Lane16],
        samplers: &dyn TextureSampler,
    ) -> ([[Lane16; 4]; MAX_MRT_OUTPUTS], Lane16) {
        let raw = ok(src, ShaderStage::Fragment, api);
        let shader: CompiledShader = optimize_and_verify(raw).expect("optimizer accepts the shader");
        let mut vm = ShaderVm::new();
        vm.init_draw(&shader, &[], samplers);
        let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let alive = vm.exec_fragment(
            &shader,
            &[],
            samplers,
            &fragment_builtins(),
            inputs,
            Lane16::all_ones(),
            &mut outputs,
        );
        (outputs, alive)
    }

    const SAMPLE_COLOR: [f32; 4] = [0.25, 0.5, 0.75, 1.0];

    /// Records the sampler slots and explicit LODs the VM asks for.
    struct RecordingSampler {
        size: (f32, f32),
        slots: RefCell<Vec<u8>>,
        lods: RefCell<Vec<[f32; 4]>>,
        us: RefCell<Vec<[f32; 4]>>,
        fetches: RefCell<Vec<[f32; 4]>>,
    }

    impl RecordingSampler {
        fn new(size: (f32, f32)) -> Self {
            Self {
                size,
                slots: RefCell::new(Vec::new()),
                lods: RefCell::new(Vec::new()),
                us: RefCell::new(Vec::new()),
                fetches: RefCell::new(Vec::new()),
            }
        }

        fn color() -> [Lane4; 4] {
            SAMPLE_COLOR.map(Lane4::splat_f32)
        }
    }

    impl TextureSampler for RecordingSampler {
        fn sample_2d(&self, sampler: u8, u: Lane4, _v: Lane4) -> [Lane4; 4] {
            self.slots.borrow_mut().push(sampler);
            self.us.borrow_mut().push(u.to_f32s());
            Self::color()
        }

        fn sample_2d_lod(&self, _sampler: u8, _u: Lane4, _v: Lane4, lod: Lane4) -> [Lane4; 4] {
            self.lods.borrow_mut().push(lod.to_f32s());
            Self::color()
        }

        fn sample_cube(&self, _sampler: u8, _x: Lane4, _y: Lane4, _z: Lane4) -> [Lane4; 4] {
            Self::color()
        }

        fn texel_fetch_2d(&self, _sampler: u8, x: Lane4, _y: Lane4, _lod: Lane4) -> [Lane4; 4] {
            self.fetches.borrow_mut().push(x.to_f32s());
            Self::color()
        }

        fn texture_size_2d(&self, _sampler: u8, _lod: i32) -> (f32, f32) {
            self.size
        }
    }

    #[test]
    fn sampler_function_param_inlines_and_samples_correctly() {
        let src = r#"
precision highp float;
uniform sampler2D u_unused;
uniform sampler2D u_tex;
varying vec2 v_uv;
vec4 helper(sampler2D s, vec2 uv) { return texture2D(s, uv); }
vec4 outer(sampler2D t, vec2 uv) { return helper(t, uv); }
void main() { gl_FragColor = outer(u_tex, v_uv); }
"#;
        let samplers = RecordingSampler::new((1.0, 1.0));
        let inputs = vec![Lane16::splat_f32(0.5), Lane16::splat_f32(0.5)];
        let (outputs, alive) = run_fragment(src, GlApi::WebGl1, &inputs, &samplers);
        assert!(alive.all_true());
        assert_eq!(*samplers.slots.borrow(), vec![1u8; 4], "u_tex is sampler slot 1");
        for (c, want) in SAMPLE_COLOR.iter().enumerate() {
            for lane in outputs[0][c].to_array() {
                assert!((lane - want).abs() < 1e-6, "channel {c}: {lane} != {want}");
            }
        }
    }

    #[test]
    fn sampler_local_var_still_rejected() {
        let src = "precision highp float;\nvoid main(){sampler2D local_s;gl_FragColor=vec4(1.0);}";
        let e = err(src, ShaderStage::Fragment, GlApi::WebGl1);
        assert!(e.contains("can only be a uniform"), "{e}");
    }

    #[test]
    fn texture_bias_and_texture_grad_compute_lod() {
        let bias_src = r#"#version 300 es
precision highp float;
uniform sampler2D u_tex;
in vec2 v_uv;
out vec4 fragColor;
void main() { fragColor = texture(u_tex, v_uv, 2.0); }
"#;
        let uv = Lane16::from_array(core::array::from_fn(|i| i as f32 * 0.125));
        let inputs = [uv, Lane16::zero()];
        let samplers = RecordingSampler::new((8.0, 8.0));
        let (_, alive) = run_fragment(bias_src, GlApi::WebGl2, &inputs, &samplers);
        assert!(alive.all_true());
        let lods = samplers.lods.borrow();
        assert_eq!(lods.len(), 4);
        for quad in lods.iter() {
            for lod in quad {
                assert!((lod - 3.0).abs() < 1e-4, "bias lod {lod}");
            }
        }
        drop(lods);

        let grad_src = r#"#version 300 es
precision highp float;
uniform sampler2D u_tex;
in vec2 v_uv;
out vec4 fragColor;
void main() { fragColor = textureGrad(u_tex, v_uv, vec2(0.25, 0.0), vec2(0.0, 0.25)); }
"#;
        let samplers = RecordingSampler::new((8.0, 8.0));
        let (_, alive) = run_fragment(grad_src, GlApi::WebGl2, &inputs, &samplers);
        assert!(alive.all_true());
        let lods = samplers.lods.borrow();
        assert_eq!(lods.len(), 4);
        for quad in lods.iter() {
            for lod in quad {
                assert!((lod - 1.0).abs() < 1e-4, "grad lod {lod}");
            }
        }
        drop(lods);

        // The ES 1.00 spellings lower through the same bias / gradient paths.
        let es1_bias = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() { gl_FragColor = texture2D(u_tex, v_uv, 2.0); }
"#;
        let samplers = RecordingSampler::new((8.0, 8.0));
        let (_, alive) = run_fragment(es1_bias, GlApi::WebGl1, &inputs, &samplers);
        assert!(alive.all_true());
        assert_eq!(samplers.lods.borrow().len(), 4);

        let es1_grad = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() { gl_FragColor = texture2DGradEXT(u_tex, v_uv, vec2(0.25, 0.0), vec2(0.0, 0.25)); }
"#;
        let samplers = RecordingSampler::new((8.0, 8.0));
        let (_, alive) = run_fragment(es1_grad, GlApi::WebGl1, &inputs, &samplers);
        assert!(alive.all_true());
        assert_eq!(samplers.lods.borrow().len(), 4);

        ok(
            "precision highp float;\nuniform samplerCube u_c;\nvarying vec3 v_d;\nvoid main(){gl_FragColor=textureCube(u_c,v_d,1.0);}",
            ShaderStage::Fragment,
            GlApi::WebGl1,
        );
    }

    #[test]
    fn switch_case_fallthrough_default_and_nested_loop_break() {
        let src = r#"#version 300 es
precision highp float;
in float v_sel;
out vec4 fragColor;
void main() {
  int sel = int(v_sel);
  float result = -1.0;
  for (int outer = 0; outer < 2; outer++) {
    switch (sel) {
      case 0:
        result = 10.0;
        break;
        result = -5.0;
      case 1:
      case 2:
        result = 20.0;
        break;
      case 3:
        result = 0.0;
        for (int i = 0; i < 10; i++) {
          if (i == 3) break;
          result += 1.0;
        }
        break;
      default:
        result = 99.0;
    }
    result += float(outer);
  }
  fragColor = vec4(result, 0.0, 0.0, 1.0);
}
"#;
        let values: [f32; 16] = core::array::from_fn(|i| match i % 5 {
            0 => 0.0,
            1 => 1.0,
            2 => 2.0,
            3 => 3.0,
            _ => 99.0,
        });
        let (outputs, alive) = run_fragment(src, GlApi::WebGl2, &[Lane16::from_array(values)], &NullSampler);
        assert!(alive.all_true());
        let got = outputs[0][0].to_array();
        let want = values.map(|v| match v as i32 {
            0 => 11.0,
            1 | 2 => 21.0,
            3 => 4.0,
            _ => 100.0,
        });
        for lane in 0..16 {
            assert!((got[lane] - want[lane]).abs() < 1e-6, "lane {lane}: {} != {}", got[lane], want[lane]);
            assert!((outputs[0][3].to_array()[lane] - 1.0).abs() < 1e-6);
        }
    }

    #[test]
    fn struct_inline_variable_and_noperspective_compile() {
        let src = r#"#version 300 es
precision highp float;
struct Light { vec3 pos; vec3 color; } light;
out vec4 fragColor;
void main(){ fragColor = vec4(light.pos + light.color, 1.0); }
"#;
        let fs = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
        assert!(fs.ops.iter().any(|op| matches!(op, Op::ReturnVec4 { .. })));

        let vs = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 a_pos;
noperspective out vec2 v_uv;
void main(){ v_uv = a_pos; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
        ok(vs, ShaderStage::Vertex, GlApi::WebGl2);
    }

    #[test]
    fn std140_block_layout_pads_vec3_float_and_arrays() {
        let src = r#"#version 300 es
precision highp float;
uniform Block { vec3 v; float f; float arr[2]; mat3 m; } blk;
out vec4 fragColor;
void main(){ fragColor = vec4(blk.v + vec3(blk.f + blk.arr[1]) + blk.m[0], 1.0); }
"#;
        let fs = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
        let offset = |name: &str| {
            fs.reflection.uniforms.iter().find(|u| u.name == name).map(|u| u.offset).unwrap_or(u16::MAX)
        };
        assert_eq!(offset("Block.v"), 0);
        assert_eq!(offset("Block.f"), 3);
        assert_eq!(offset("Block.arr"), 4);
        assert_eq!(offset("Block.m"), 12);
        assert_eq!(fs.reflection.uniform_f32_count, 24);
    }

    #[test]
    fn fragment_output_locations_follow_layout_qualifiers() {
        let single = r#"#version 300 es
precision highp float;
layout(location = 2) out vec4 c;
void main(){ c = vec4(1.0); }
"#;
        let fs = ok(single, ShaderStage::Fragment, GlApi::WebGl2);
        assert_eq!(fs.reflection.color_output_count, 3);
        assert!(fs.ops.iter().any(|op| matches!(op, Op::StoreOutput { slot: 8, .. })), "{:?}", fs.ops);

        let spread = r#"#version 300 es
precision highp float;
layout(location = 0) out vec4 a;
layout(location = 2) out vec4 b;
void main(){ a = vec4(1.0); b = vec4(2.0); }
"#;
        let fs = ok(spread, ShaderStage::Fragment, GlApi::WebGl2);
        assert_eq!(fs.reflection.color_output_count, 3);
        let slots: Vec<u16> = fs
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::StoreOutput { slot, .. } => Some(*slot),
                _ => None,
            })
            .collect();
        assert!(slots.contains(&0) && slots.contains(&8), "{slots:?}");

        let dup = r#"#version 300 es
precision highp float;
layout(location = 1) out vec4 a;
layout(location = 1) out vec4 b;
void main(){ a = vec4(1.0); b = vec4(2.0); }
"#;
        let e = err(dup, ShaderStage::Fragment, GlApi::WebGl2);
        assert!(e.contains("share location"), "{e}");

        let gap = r#"#version 300 es
precision highp float;
layout(location = 1) out vec4 a;
out vec4 b;
void main(){ a = vec4(1.0); b = vec4(2.0); }
"#;
        let fs = ok(gap, ShaderStage::Fragment, GlApi::WebGl2);
        let slots: Vec<u16> = fs
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::StoreOutput { slot, .. } => Some(*slot),
                _ => None,
            })
            .collect();
        assert!(slots.contains(&4) && slots.contains(&0), "{slots:?}");
        assert_eq!(fs.reflection.color_output_count, 2);
    }

    /// MapLibre's prelude and body both declare `fragColor`; the second is the same variable.
    #[test]
    fn redeclared_fragment_output_reuses_its_location() {
        let maplibre = r#"#version 300 es
precision highp float;
out vec4 fragColor;
out highp vec4 fragColor;
void main(){ fragColor = vec4(1.0, 0.25, 0.5, 1.0); }
"#;
        let fs = ok(maplibre, ShaderStage::Fragment, GlApi::WebGl2);
        assert_eq!(fs.reflection.color_output_count, 1);
        assert!(fs.ops.iter().any(|op| matches!(op, Op::ReturnVec4 { .. })), "{:?}", fs.ops);
        assert!(!fs.ops.iter().any(|op| matches!(op, Op::StoreOutput { .. })), "{:?}", fs.ops);
        let (outputs, alive) = run_fragment(maplibre, GlApi::WebGl2, &[], &NullSampler);
        assert!(alive.all_true());
        for (channel, want) in [1.0, 0.25, 0.5, 1.0].into_iter().enumerate() {
            assert_eq!(outputs[0][channel].to_array()[0], want, "location 0 channel {channel}");
        }
    }

    #[test]
    fn distinct_fragment_outputs_keep_their_own_locations() {
        let distinct = r#"#version 300 es
precision highp float;
out vec4 a;
out vec4 b;
void main(){ a = vec4(1.0); b = vec4(0.5); }
"#;
        let fs = ok(distinct, ShaderStage::Fragment, GlApi::WebGl2);
        assert_eq!(fs.reflection.color_output_count, 2);
        let slots: Vec<u16> = fs
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::StoreOutput { slot, .. } => Some(*slot),
                _ => None,
            })
            .collect();
        assert!(slots.contains(&0) && slots.contains(&4), "{slots:?}");

        let explicit = r#"#version 300 es
precision highp float;
layout(location = 0) out vec4 a;
layout(location = 1) out vec4 b;
void main(){ a = vec4(1.0); b = vec4(0.5); }
"#;
        let fs = ok(explicit, ShaderStage::Fragment, GlApi::WebGl2);
        assert_eq!(fs.reflection.color_output_count, 2);

        // The same name at the same explicit location is still one variable.
        let same = r#"#version 300 es
precision highp float;
layout(location = 0) out vec4 a;
layout(location = 0) out vec4 a;
void main(){ a = vec4(1.0); }
"#;
        let fs = ok(same, ShaderStage::Fragment, GlApi::WebGl2);
        assert_eq!(fs.reflection.color_output_count, 1);

        // A redeclaration that moves the name to another location is rejected.
        let conflict = r#"#version 300 es
precision highp float;
layout(location = 0) out vec4 a;
layout(location = 1) out vec4 a;
void main(){ a = vec4(1.0); }
"#;
        let e = err(conflict, ShaderStage::Fragment, GlApi::WebGl2);
        assert!(e.contains("redeclared at location 1"), "{e}");
    }

    #[test]
    fn parse_and_array_caps_fail_cleanly() {
        let deep = format!(
            "precision highp float;\nvoid main(){{ gl_FragColor = vec4({}1.0{}); }}",
            "(".repeat(200),
            ")".repeat(200)
        );
        let e = err(&deep, ShaderStage::Fragment, GlApi::WebGl1);
        assert!(e.contains("nest"), "{e}");

        let big = "precision highp float;\nvoid main(){ float a[5000]; gl_FragColor = vec4(a[0]); }";
        let e = err(big, ShaderStage::Fragment, GlApi::WebGl1);
        assert!(e.contains("array size"), "{e}");
    }

    #[test]
    fn es3_inverse_hyperbolic_and_modf_execute() {
        let src = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){ fragColor = vec4(asinh(1.0), acosh(2.0), atanh(0.5), 1.0); }
"#;
        let (outputs, alive) = run_fragment(src, GlApi::WebGl2, &[], &NullSampler);
        assert!(alive.all_true());
        let got: Vec<f32> = (0..3).map(|c| outputs[0][c].to_array()[0]).collect();
        assert!((got[0] - 0.8813736).abs() < 1e-4, "{got:?}");
        assert!((got[1] - 1.316_958).abs() < 1e-4, "{got:?}");
        assert!((got[2] - 0.54930615).abs() < 1e-4, "{got:?}");

        let modf = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){ float ip; float frac = modf(-2.75, ip); fragColor = vec4(ip, frac, 0.0, 1.0); }
"#;
        let (outputs, alive) = run_fragment(modf, GlApi::WebGl2, &[], &NullSampler);
        assert!(alive.all_true());
        assert!((outputs[0][0].to_array()[0] + 2.0).abs() < 1e-6);
        assert!((outputs[0][1].to_array()[0] + 0.75).abs() < 1e-6);
    }

    #[test]
    fn nested_same_name_macro_evaluates() {
        let src = r#"
precision highp float;
#define MAX(a, b) ((a) > (b) ? (a) : (b))
void main(){ gl_FragColor = vec4(float(MAX(MAX(1, 2), 3))); }
"#;
        let (outputs, alive) = run_fragment(src, GlApi::WebGl1, &[], &NullSampler);
        assert!(alive.all_true());
        assert_eq!(outputs[0][0].to_array()[0], 3.0);
    }

    #[test]
    fn depth_range_and_limit_constants_compile() {
        let src = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  fragColor = vec4(gl_DepthRange.near + gl_DepthRange.far + gl_DepthRange.diff,
                   float(gl_MaxVertexAttribs + gl_MaxDrawBuffers), 0.0, 1.0);
}
"#;
        let (outputs, alive) = run_fragment(src, GlApi::WebGl2, &[], &NullSampler);
        assert!(alive.all_true());
        assert!((outputs[0][0].to_array()[0] - 2.0).abs() < 1e-6);
        assert!((outputs[0][1].to_array()[0] - 20.0).abs() < 1e-6);
    }

    #[test]
    fn pack_and_unpack_unorm2x16_round_trip() {
        let src = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  uint p = packUnorm2x16(vec2(0.25, 0.0));
  fragColor = vec4(unpackUnorm2x16(p), 0.0, 1.0);
}
"#;
        let (outputs, alive) = run_fragment(src, GlApi::WebGl2, &[], &NullSampler);
        assert!(alive.all_true());
        let x = outputs[0][0].to_array()[0];
        let y = outputs[0][1].to_array()[0];
        assert!((x - 0.25).abs() < 1e-3, "{x}");
        assert!(y.abs() < 1e-6, "{y}");
    }

    /// Compiles, optimizes and runs a fragment shader with `uniforms` bound.
    fn run_fragment_uniforms(
        src: &str,
        api: GlApi,
        uniforms: &[f32],
        samplers: &dyn TextureSampler,
    ) -> [[Lane16; 4]; MAX_MRT_OUTPUTS] {
        let raw = ok(src, ShaderStage::Fragment, api);
        let shader: CompiledShader = optimize_and_verify(raw).expect("optimizer accepts the shader");
        let mut vm = ShaderVm::new();
        vm.init_draw(&shader, uniforms, samplers);
        let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let alive = vm.exec_fragment(
            &shader,
            uniforms,
            samplers,
            &fragment_builtins(),
            &[],
            Lane16::all_ones(),
            &mut outputs,
        );
        assert!(alive.all_true());
        outputs
    }

    fn red_channel(src: &str, uniforms: &[f32]) -> f32 {
        let outputs = run_fragment_uniforms(src, GlApi::WebGl2, uniforms, &NullSampler);
        outputs[0][0].to_array()[0]
    }

    #[test]
    fn lazy_ternary_with_texture_call_skips_untaken_arm() {
        let src = r#"#version 300 es
precision highp float;
uniform bool u_flag;
uniform sampler2D u_tex;
in vec2 v_uv;
out vec4 fragColor;
float sampleShadow(vec2 uv) { return texture(u_tex, uv).r; }
void main() {
  float s = u_flag ? sampleShadow(v_uv) : 1.0;
  fragColor = vec4(vec3(s), 1.0);
}
"#;
        let raw = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
        assert!(raw.ops.iter().any(|op| matches!(op, Op::MaskPush { .. })));
        assert!(raw.ops.iter().any(|op| matches!(op, Op::MaskElse { .. })));
        assert!(raw.ops.iter().any(|op| matches!(op, Op::MaskPop)));
        let compiled = optimize_and_verify(raw).expect("optimizer accepts the shader");
        assert!(compiled.ops.iter().any(|op| matches!(op, Op::MaskPush { .. } | Op::IfCmp { .. })));
        assert!(compiled.ops.iter().any(|op| matches!(op, Op::MaskElse { .. })));
        assert!(compiled.ops.iter().any(|op| matches!(op, Op::MaskPop)));

        let samplers = RecordingSampler::new((1.0, 1.0));
        let outputs = run_fragment_uniforms(src, GlApi::WebGl2, &[0.0], &samplers);
        assert!(samplers.slots.borrow().is_empty(), "false u_flag must skip the sample");
        for lane in outputs[0][0].to_array() {
            assert!((lane - 1.0).abs() < 1e-6, "false lane {lane}");
        }

        let samplers = RecordingSampler::new((1.0, 1.0));
        let outputs =
            run_fragment_uniforms(src, GlApi::WebGl2, &[f32::from_bits(u32::MAX)], &samplers);
        assert_eq!(samplers.slots.borrow().len(), 4, "true u_flag samples each quad");
        for lane in outputs[0][0].to_array() {
            assert!((lane - SAMPLE_COLOR[0]).abs() < 1e-6, "true lane {lane}");
        }
    }

    #[test]
    fn lazy_ternary_with_texture_call_runs_only_taken_lanes() {
        let src = r#"#version 300 es
precision highp float;
uniform sampler2D u_tex;
in vec4 v_data;
out vec4 fragColor;
float sampleShadow(vec2 uv) { return texture(u_tex, uv).r; }
void main() {
  float s = v_data.w > 0.5 ? sampleShadow(v_data.xy) : 1.0;
  fragColor = vec4(vec3(s), 1.0);
}
"#;
        let flags: [f32; 16] = core::array::from_fn(|i| match i {
            4 | 8..=11 => 1.0,
            _ => 0.0,
        });
        let inputs =
            [Lane16::zero(), Lane16::zero(), Lane16::zero(), Lane16::from_array(flags)];
        let samplers = RecordingSampler::new((1.0, 1.0));
        let (outputs, alive) = run_fragment(src, GlApi::WebGl2, &inputs, &samplers);
        assert!(alive.all_true());
        // Quad 0 is all false, quad 1 has one true lane, quad 2 is all true, quad 3 is all false.
        assert_eq!(samplers.slots.borrow().len(), 2, "only active quads sample");
        let got = outputs[0][0].to_array();
        for lane in 0..16 {
            let want = if flags[lane] > 0.5 { SAMPLE_COLOR[0] } else { 1.0 };
            assert!((got[lane] - want).abs() < 1e-6, "lane {lane}: {} != {want}", got[lane]);
        }
    }

    #[test]
    fn ternary_side_effects_mutate_only_the_taken_arm() {
        let src = r#"#version 300 es
precision highp float;
in float v_flag;
out vec4 fragColor;
void main() {
  float x = 0.0;
  float y = 0.0;
  bool c = v_flag > 0.5;
  float z = c ? (x += 1.0) : (y += 1.0);
  fragColor = vec4(x, y, z, 1.0);
}
"#;
        let raw = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
        assert!(raw.ops.iter().any(|op| matches!(op, Op::MaskPush { .. })));
        assert!(raw.ops.iter().any(|op| matches!(op, Op::MaskElse { .. })));
        assert!(raw.ops.iter().any(|op| matches!(op, Op::MaskPop)));
        let flags: [f32; 16] = core::array::from_fn(|i| if i % 2 == 0 { 1.0 } else { 0.0 });
        let (outputs, alive) =
            run_fragment(src, GlApi::WebGl2, &[Lane16::from_array(flags)], &NullSampler);
        assert!(alive.all_true());
        let xs = outputs[0][0].to_array();
        let ys = outputs[0][1].to_array();
        let zs = outputs[0][2].to_array();
        for lane in 0..16 {
            let (want_x, want_y) = if flags[lane] > 0.5 { (1.0, 0.0) } else { (0.0, 1.0) };
            assert!((xs[lane] - want_x).abs() < 1e-6, "lane {lane} x={}", xs[lane]);
            assert!((ys[lane] - want_y).abs() < 1e-6, "lane {lane} y={}", ys[lane]);
            assert!((zs[lane] - 1.0).abs() < 1e-6, "lane {lane} z={}", zs[lane]);
        }
    }

    #[test]
    fn simple_math_ternary_stays_branchless_select() {
        let src = r#"#version 300 es
precision highp float;
in float a;
out vec4 fragColor;
void main() {
  vec4 c = a > 0.0 ? vec4(1.0) : vec4(0.0);
  float m = a > 0.0 ? max(a, 0.0) : 0.0;
  fragColor = c + vec4(vec3(m), 0.0);
}
"#;
        let raw = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
        assert!(raw.ops.iter().any(|op| matches!(op, Op::Select { .. })));
        assert!(!raw.ops.iter().any(|op| matches!(
            op,
            Op::MaskPush { .. } | Op::MaskElse { .. } | Op::MaskPop
        )));
        let compiled = optimize_and_verify(raw).expect("optimizer accepts the shader");
        assert!(compiled.ops.iter().any(|op| matches!(op, Op::Select { .. } | Op::VecSelect { .. })));
        assert!(!compiled.ops.iter().any(|op| matches!(
            op,
            Op::MaskPush { .. } | Op::IfCmp { .. } | Op::MaskElse { .. } | Op::MaskPop
        )));
    }

    #[test]
    fn for_continue_skips_only_the_rest_of_that_iteration() {
        let skip_tail = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){ float acc = 0.0; for (int i = 0; i < 8; i++) { if (i == 3) { continue; } acc += 1.0; } fragColor = vec4(acc, 0.0, 0.0, 1.0); }
"#;
        assert_eq!(red_channel(skip_tail, &[]), 7.0);

        let keep_head = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){ float acc = 0.0; for (int i = 0; i < 8; i++) { acc += 1.0; if (i == 3) { continue; } acc += 10.0; } fragColor = vec4(acc, 0.0, 0.0, 1.0); }
"#;
        assert_eq!(red_channel(keep_head, &[]), 78.0);

        let nested = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){ float acc = 0.0; for (int i = 0; i < 4; i++) { for (int j = 0; j < 9; j++) { if (j == 4) { continue; } acc += 1.0; } } fragColor = vec4(acc, 0.0, 0.0, 1.0); }
"#;
        assert_eq!(red_channel(nested, &[]), 32.0);
    }

    #[test]
    fn for_continue_skips_only_the_rest_of_that_iteration_dynamic_bounds() {
        let skip_tail = r#"#version 300 es
precision highp float;
uniform int u_n;
out vec4 fragColor;
void main(){ float acc = 0.0; for (int i = 0; i < u_n; i++) { if (i == 3) { continue; } acc += 1.0; } fragColor = vec4(acc, 0.0, 0.0, 1.0); }
"#;
        assert_eq!(red_channel(skip_tail, &[8.0]), 7.0);

        let keep_head = r#"#version 300 es
precision highp float;
uniform int u_n;
out vec4 fragColor;
void main(){ float acc = 0.0; for (int i = 0; i < u_n; i++) { acc += 1.0; if (i == 3) { continue; } acc += 10.0; } fragColor = vec4(acc, 0.0, 0.0, 1.0); }
"#;
        assert_eq!(red_channel(keep_head, &[8.0]), 78.0);

        let nested = r#"#version 300 es
precision highp float;
uniform int u_outer;
uniform int u_inner;
out vec4 fragColor;
void main(){ float acc = 0.0; for (int i = 0; i < u_outer; i++) { for (int j = 0; j < u_inner; j++) { if (j == 4) { continue; } acc += 1.0; } } fragColor = vec4(acc, 0.0, 0.0, 1.0); }
"#;
        assert_eq!(red_channel(nested, &[4.0, 9.0]), 32.0);
    }

    #[test]
    fn nested_constant_loops_share_one_unroll_budget() {
        let src = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  float d = 0.0;
  for (int a = 0; a < 16; a++)
  for (int b = 0; b < 16; b++)
  for (int c = 0; c < 16; c++)
  for (int e = 0; e < 16; e++)
  for (int f = 0; f < 16; f++)
    d += float(a + b + c + e + f);
  fragColor = vec4(d, 0.0, 0.0, 1.0);
}
"#;
        match compile(src, ShaderStage::Fragment, GlApi::WebGl2) {
            Ok(raw) => assert!(raw.ops.len() <= MAX_RAW_OPS, "{} ops", raw.ops.len()),
            Err(e) => assert!(e.contains("ops"), "unexpected error: {e}"),
        }
    }

    #[test]
    fn while_and_do_continue_skip_only_the_rest_of_that_iteration() {
        let while_src = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){ float acc = 0.0; int i = 0; while (i < 8) { if (i == 3) { i++; continue; } acc += 1.0; i++; } fragColor = vec4(acc, 0.0, 0.0, 1.0); }
"#;
        assert_eq!(red_channel(while_src, &[]), 7.0);

        let do_src = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){ float acc = 0.0; int i = 0; do { i++; if (i == 4) { continue; } acc += 1.0; } while (i < 8); fragColor = vec4(acc, 0.0, 0.0, 1.0); }
"#;
        assert_eq!(red_channel(do_src, &[]), 7.0);
    }

    #[test]
    fn std140_block_members_carry_offsets_strides_and_layout_flag() {
        let src = r#"#version 300 es
precision highp float;
layout(std140) uniform U {
  mat2 m2;
  mat3 m3;
  float f4[4];
  vec2 v23[3];
  vec3 v32[2];
  mat3 m32[2];
} u;
out vec4 fragColor;
void main(){
  fragColor = vec4(u.m2[0].x + u.m3[0].x + u.f4[1] + u.v23[1].x + u.v32[1].x + u.m32[1][0].x, 0.0, 0.0, 1.0);
}
"#;
        let fs = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
        let member = |name: &str| fs.reflection.uniforms.iter().find(|u| u.name == name).unwrap_or_else(|| panic!("{name}"));
        let expected = [
            ("U.m2", GlType::Mat2, 1u32, 0u16, 0u16),
            ("U.m3", GlType::Mat3, 1, 8, 0),
            ("U.f4", GlType::Float, 4, 20, 4),
            ("U.v23", GlType::Vec2, 3, 36, 4),
            ("U.v32", GlType::Vec3, 2, 48, 4),
            ("U.m32", GlType::Mat3, 2, 56, 12),
        ];
        for (name, ty, len, offset, stride) in expected {
            let u = member(name);
            assert_eq!(u.ty, ty, "{name} type");
            assert_eq!(u.array_len, len, "{name} length");
            assert_eq!(u.offset, offset, "{name} offset");
            assert_eq!(u.array_stride, stride, "{name} stride");
            assert!(u.is_std140, "{name} must be a std140 member");
        }
        assert_eq!(fs.reflection.uniform_f32_count, 80);

        let plain = r#"#version 300 es
precision highp float;
uniform vec3 u_light[2];
out vec4 fragColor;
void main(){ fragColor = vec4(u_light[1], 1.0); }
"#;
        let fs = ok(plain, ShaderStage::Fragment, GlApi::WebGl2);
        let light = fs.reflection.uniforms.iter().find(|u| u.name == "u_light").expect("u_light");
        assert_eq!(light.array_stride, 0, "a packed uniform array has no std140 stride");
        assert!(!light.is_std140);
    }

    #[test]
    fn pack_and_unpack_half2x16_use_ieee_binary16() {
        let packed = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){ fragColor = vec4(float(packHalf2x16(vec2(1.0, 0.0))), 0.0, 0.0, 1.0); }
"#;
        assert_eq!(red_channel(packed, &[]), 15360.0, "half(1.0) is 0x3C00");

        let unpacked = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){ fragColor = vec4(unpackHalf2x16(0x3C00), 0.0, 1.0); }
"#;
        let outputs = run_fragment_uniforms(unpacked, GlApi::WebGl2, &[], &NullSampler);
        assert_eq!(outputs[0][0].to_array()[0], 1.0);
        assert_eq!(outputs[0][1].to_array()[0], 0.0);

        let roundtrip = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){ fragColor = vec4(unpackHalf2x16(packHalf2x16(vec2(0.5, -2.0))), 0.0, 1.0); }
"#;
        let outputs = run_fragment_uniforms(roundtrip, GlApi::WebGl2, &[], &NullSampler);
        assert_eq!(outputs[0][0].to_array()[0], 0.5);
        assert_eq!(outputs[0][1].to_array()[0], -2.0);

        let specials = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  fragColor = vec4(
    float(packHalf2x16(vec2(0.0, 65504.0))),
    float(packHalf2x16(vec2(-0.0, 1e9))),
    unpackHalf2x16(0x7BFF).x,
    1.0);
}
"#;
        let outputs = run_fragment_uniforms(specials, GlApi::WebGl2, &[], &NullSampler);
        let max_half = outputs[0][0].to_array()[0];
        assert_eq!(max_half as u32, 0x7BFF_0000, "half(65504) is 0x7BFF in the high half");
        let signed = outputs[0][1].to_array()[0];
        assert_eq!(signed as u32, 0x7C00_8000, "half(-0.0) is 0x8000 and overflow clamps to 0x7C00");
        assert_eq!(outputs[0][2].to_array()[0], 65504.0, "0x7BFF decodes to 65504");
    }

    #[test]
    fn unsigned_right_shift_is_logical() {
        // The breaker repro: `packHalf2x16(vec2(0.0, -1.0))` is 0xBC00_0000, so `>> 16u` is
        // 0xBC00 (48128) and not the 0xFFFF_BC00 an arithmetic shift sign-extends to.
        let inline = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  fragColor = vec4(float(packHalf2x16(vec2(0.0, -1.0)) >> 16u), 0.0, 0.0, 1.0);
}
"#;
        assert_eq!(red_channel(inline, &[]), 48128.0);

        let declared = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  uint p = packHalf2x16(vec2(0.0, -1.0));
  fragColor = vec4(float(p >> 16u), 0.0, 0.0, 1.0);
}
"#;
        assert_eq!(red_channel(declared, &[]), 48128.0);

        let vector = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  uvec2 u = uvec2(0xBC000000u, 1u);
  fragColor = vec4(float(u.x >> 24u), float(u.y), 0.0, 1.0);
}
"#;
        let outputs = run_fragment_uniforms(vector, GlApi::WebGl2, &[], &NullSampler);
        assert_eq!(outputs[0][0].to_array()[0], 188.0, "0xBC000000u >> 24u is 0x00BC");
        assert_eq!(outputs[0][1].to_array()[0], 1.0);
    }

    #[test]
    fn int_right_shift_still_sign_extends() {
        // Negative control: the same syntax on a signed literal keeps arithmetic semantics.
        let src = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  int lo = -16 >> 2;
  int hi = int(0xBC000000) >> 24;
  fragColor = vec4(float(lo), float(hi), 0.0, 1.0);
}
"#;
        let outputs = run_fragment_uniforms(src, GlApi::WebGl2, &[], &NullSampler);
        assert_eq!(outputs[0][0].to_array()[0], -4.0, "int(-16) >> 2 is -4");
        assert_eq!(outputs[0][1].to_array()[0], -68.0, "int(0xBC000000) >> 24 is 0xFFFF_FFBC");
    }

    #[test]
    fn unsigned_lowering_picks_the_logical_shift_opcode() {
        // The negative control for the tag propagation: the same expression on a signed operand
        // must still lower to the arithmetic `BitOp::Shr`, and only the unsigned one is `UShr`.
        let shifts = |src: &str| -> Vec<BitOp> {
            // The frontend's lowering is what the finding is about: the value tests below run
            // the same expressions through the optimizer and the VM.
            let raw = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
            raw.ops
                .iter()
                .filter_map(|op| match op {
                    Op::BitBin { op, .. } => Some(*op),
                    _ => None,
                })
                .collect()
        };
        let unsigned = r#"#version 300 es
precision highp float;
uniform uint u_p;
out vec4 fragColor;
void main(){ fragColor = vec4(float((u_p + 0u) >> 24u), 0.0, 0.0, 1.0); }
"#;
        let found = shifts(unsigned);
        assert!(found.contains(&BitOp::UShr), "{found:?}");
        assert!(!found.contains(&BitOp::Shr), "{found:?}");

        let signed = r#"#version 300 es
precision highp float;
uniform int u_p;
out vec4 fragColor;
void main(){ fragColor = vec4(float((u_p + 0) >> 24), 0.0, 0.0, 1.0); }
"#;
        let found = shifts(signed);
        assert!(found.contains(&BitOp::Shr), "{found:?}");
        assert!(!found.contains(&BitOp::UShr), "{found:?}");

        // The uniform path runs end to end: 0xBC000000u >> 24u is 188, not the sign-extended -68.
        let uniform = r#"#version 300 es
precision highp float;
uniform uint u_p;
out vec4 fragColor;
void main(){ fragColor = vec4(float((u_p + 0u) >> 24u), 0.0, 0.0, 1.0); }
"#;
        let value = red_channel(uniform, &[0xBC00_0000u32 as f32]);
        assert_eq!(value, 188.0, "a uniform uint keeps its tag through `+`");
    }

    #[test]
    fn unsigned_tag_survives_every_integer_expression() {
        // The five breaker W1 residuals: an arithmetic producer used to lose the `uint` tag, so
        // `>>` sign-extended and `(p + 0u) >> 24u` came out 0xFFFF_FFBC instead of 0xBC.
        let arithmetic = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  uint p = 0xBC000000u;
  fragColor = vec4(float((p + 0u) >> 24u), float((p * 1u) >> 24u),
                   float((p - 0u) >> 24u), float((~0u) >> 24u));
}
"#;
        let outputs = run_fragment_uniforms(arithmetic, GlApi::WebGl2, &[], &NullSampler);
        for (channel, want) in [(0, 188.0), (1, 188.0), (2, 188.0), (3, 255.0)] {
            assert_eq!(outputs[0][channel].to_array()[0], want, "channel {channel}");
        }

        // The hash idiom `(h * K) >> k`, plus the other producers the tag must cross: a product
        // overflowing into bit 31, `u - 1u`, `-u` and `u % m`. The VM holds integers in `f32`, so
        // `K` stays exactly representable here; a 32-bit `K` would lose its low byte.
        let producers = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  uint h = 0xBC000000u;
  uint hash = (h * 3u) >> 24u;
  uint diff = 0u - 1u;
  uint negated = -1u;
  fragColor = vec4(float(hash), float((0x8000u * 0x10000u) >> 16u),
                   float(diff >> 24u), float(negated >> 24u));
}
"#;
        let outputs = run_fragment_uniforms(producers, GlApi::WebGl2, &[], &NullSampler);
        assert_eq!(outputs[0][0].to_array()[0], 52.0, "(0xBC000000u * 3u) >> 24u is 0x34");
        assert_eq!(outputs[0][1].to_array()[0], 32768.0, "0x80000000u >> 16u is 0x8000");
        assert_eq!(outputs[0][2].to_array()[0], 255.0, "(0u - 1u) >> 24u is 0xFF");
        assert_eq!(outputs[0][3].to_array()[0], 255.0, "(-1u) >> 24u is 0xFF");

        let masked_src = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  uint masked = (0xBC000000u % 0xFFFFFFFFu) >> 24u;
  fragColor = vec4(float(masked), 0.0, 0.0, 1.0);
}
"#;
        assert_eq!(red_channel(masked_src, &[]), 188.0, "u % m keeps the tag");

        // A dynamic array index load and the two `?:` forms, which each allocate fresh lanes.
        let indexed = r#"#version 300 es
precision highp float;
uniform float u_sel;
out vec4 fragColor;
void main(){
  uint a[2];
  a[0] = 0xBC000000u;
  a[1] = 0u;
  uint idx = 0u;
  uint picked = (u_sel > 0.5) ? a[0] : 0u;
  fragColor = vec4(float(a[idx] >> 24u), float(picked >> 24u),
                   float(((u_sel > 0.5) ? a[0] : 0u) >> 24u), float(a[1] >> 24u));
}
"#;
        let outputs = run_fragment_uniforms(indexed, GlApi::WebGl2, &[0.75], &NullSampler);
        assert_eq!(outputs[0][0].to_array()[0], 188.0, "a[idx] >> 24u");
        assert_eq!(outputs[0][1].to_array()[0], 188.0, "?: into a uint");
        assert_eq!(outputs[0][2].to_array()[0], 188.0, "inline ?: >> 24u");
        assert_eq!(outputs[0][3].to_array()[0], 0.0, "the other array element");

        // Constructors, compound assignment and a `uvec` component all keep the type.
        let compound = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  uint q = 0u;
  q += 0xBC000000u;
  q >>= 28u;
  uvec2 v = uvec2(0xBC000000u, 0u);
  fragColor = vec4(float(q), float(uint(0xBC000000) >> 24u),
                   float(v.x >> 24u), float(uvec4(0xBC000000u).x >> 24u));
}
"#;
        let outputs = run_fragment_uniforms(compound, GlApi::WebGl2, &[], &NullSampler);
        assert_eq!(outputs[0][0].to_array()[0], 11.0, "q >>= 28u is 0xB");
        assert_eq!(outputs[0][1].to_array()[0], 188.0, "uint(...) >> 24u");
        assert_eq!(outputs[0][2].to_array()[0], 188.0, "uvec2 component >> 24u");
        assert_eq!(outputs[0][3].to_array()[0], 188.0, "uvec4 component >> 24u");
    }

    #[test]
    fn signed_controls_keep_the_arithmetic_shift() {
        // Negative controls for the tag propagation: the same shapes on `int` stay arithmetic.
        let src = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  int p = -1140850688;
  int a[2];
  a[0] = -16;
  a[1] = 0;
  int idx = 0;
  fragColor = vec4(float((p + 0) >> 24), float((p * 1) >> 24),
                   float((-16 % 3) >> 1), float(a[idx] >> 2));
}
"#;
        let outputs = run_fragment_uniforms(src, GlApi::WebGl2, &[], &NullSampler);
        assert_eq!(outputs[0][0].to_array()[0], -68.0, "int + int >> 24 is arithmetic");
        assert_eq!(outputs[0][1].to_array()[0], -68.0, "int * int >> 24 is arithmetic");
        assert_eq!(outputs[0][2].to_array()[0], -1.0, "(-16 % 3) >> 1 is -1");
        assert_eq!(outputs[0][3].to_array()[0], -4.0, "int array element >> 2");
    }

    #[test]
    fn int_of_an_unsigned_value_wraps_to_signed() {
        // `int(0xBC000000u)` is -1140850688 per GLSL ES 3.00 §5.4.1, not +3154116608.
        let src = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  int w = int(0xBC000000u);
  ivec2 pair = ivec2(uvec2(0x80000000u, 1u));
  fragColor = vec4(w < 0 ? 1.0 : 0.0, float(w), float(pair.x < 0 ? 1.0 : 0.0), float(pair.y));
}
"#;
        let outputs = run_fragment_uniforms(src, GlApi::WebGl2, &[], &NullSampler);
        assert_eq!(outputs[0][0].to_array()[0], 1.0, "int(0xBC000000u) < 0");
        assert_eq!(outputs[0][1].to_array()[0], -1140850688.0, "the wrapped value");
        assert_eq!(outputs[0][2].to_array()[0], 1.0, "ivec2(uvec2(0x80000000u)) < 0");
        assert_eq!(outputs[0][3].to_array()[0], 1.0, "a small element is unchanged");
    }

    #[test]
    fn texture_offset_fetch_offset_and_proj_lod_lower() {
        let offset_src = r#"#version 300 es
precision highp float;
uniform sampler2D u_tex;
in vec2 v_uv;
out vec4 fragColor;
void main(){ fragColor = textureOffset(u_tex, v_uv, ivec2(1, 0)); }
"#;
        let samplers = RecordingSampler::new((8.0, 8.0));
        let inputs = [Lane16::splat_f32(0.5), Lane16::zero()];
        let (_, alive) = run_fragment(offset_src, GlApi::WebGl2, &inputs, &samplers);
        assert!(alive.all_true());
        let us = samplers.us.borrow();
        assert!((us[0][0] - 0.625).abs() < 1e-6, "{us:?}");
        drop(us);

        let fetch_src = r#"#version 300 es
precision highp float;
uniform sampler2D u_tex;
in vec2 v_uv;
out vec4 fragColor;
void main(){ fragColor = texelFetchOffset(u_tex, ivec2(1, 1), 0, ivec2(2, 0)); }
"#;
        let samplers = RecordingSampler::new((8.0, 8.0));
        let (_, alive) = run_fragment(fetch_src, GlApi::WebGl2, &inputs, &samplers);
        assert!(alive.all_true());
        let fetches = samplers.fetches.borrow();
        assert!((fetches[0][0] - 3.0).abs() < 1e-6, "{fetches:?}");
        drop(fetches);

        let proj_src = r#"#version 300 es
precision highp float;
uniform sampler2D u_tex;
in vec2 v_uv;
out vec4 fragColor;
void main(){ fragColor = textureProjLod(u_tex, vec3(1.0, 0.5, 2.0), 2.0); }
"#;
        let samplers = RecordingSampler::new((8.0, 8.0));
        let (_, alive) = run_fragment(proj_src, GlApi::WebGl2, &inputs, &samplers);
        assert!(alive.all_true());
        let lods = samplers.lods.borrow();
        assert!((lods[0][0] - 2.0).abs() < 1e-6, "{lods:?}");
    }

    #[test]
    fn loop_body_constant_reinitializes_each_iteration() {
        // `x = 1.0` at the top of the body runs every iteration, so acc = 3*1 + 2 + 4*1 = 9.
        // A dropped re-initialization would leave x = 2.0 after i == 3 and give 13.
        let uniform_for = r#"#version 300 es
precision highp float;
uniform int u_n;
out vec4 fragColor;
void main(){
  float acc = 0.0;
  for (int i = 0; i < u_n; i++) {
    float x = 1.0;
    if (i == 3) { x = 2.0; }
    acc += x;
  }
  fragColor = vec4(acc, 0.0, 0.0, 1.0);
}
"#;
        assert_eq!(red_channel(uniform_for, &[8.0]), 9.0);

        let constant_for = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  float acc = 0.0;
  for (int i = 0; i < 8; i++) {
    float x = 1.0;
    if (i == 3) { x = 2.0; }
    acc += x;
  }
  fragColor = vec4(acc, 0.0, 0.0, 1.0);
}
"#;
        assert_eq!(red_channel(constant_for, &[]), 9.0);

        let uniform_while = r#"#version 300 es
precision highp float;
uniform int u_n;
out vec4 fragColor;
void main(){
  float acc = 0.0;
  int i = 0;
  while (i < u_n) {
    float x = 1.0;
    if (i == 3) { x = 2.0; }
    acc += x;
    i++;
  }
  fragColor = vec4(acc, 0.0, 0.0, 1.0);
}
"#;
        assert_eq!(red_channel(uniform_while, &[8.0]), 9.0);

        let constant_while = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main(){
  float acc = 0.0;
  int i = 0;
  while (i < 8) {
    float x = 1.0;
    if (i == 3) { x = 2.0; }
    acc += x;
    i++;
  }
  fragColor = vec4(acc, 0.0, 0.0, 1.0);
}
"#;
        assert_eq!(red_channel(constant_while, &[]), 9.0);
    }

    #[test]
    fn loop_continue_flag_rearms_each_iteration() {
        // The optimizer must keep the loop-top `Mov` that re-arms the `continue` gate; a
        // dropped re-arm would mask every lane after the first `continue`.
        let uniform_for = r#"#version 300 es
precision highp float;
uniform int u_n;
out vec4 fragColor;
void main(){
  float acc = 0.0;
  for (int i = 0; i < u_n; i++) {
    if (i == 3) { continue; }
    acc += 1.0;
  }
  fragColor = vec4(acc, 0.0, 0.0, 1.0);
}
"#;
        assert_eq!(red_channel(uniform_for, &[8.0]), 7.0);

        let uniform_while = r#"#version 300 es
precision highp float;
uniform int u_n;
out vec4 fragColor;
void main(){
  float acc = 0.0;
  int i = 0;
  while (i < u_n) {
    if (i == 3) { i++; continue; }
    acc += 1.0;
    i++;
  }
  fragColor = vec4(acc, 0.0, 0.0, 1.0);
}
"#;
        assert_eq!(red_channel(uniform_while, &[8.0]), 7.0);
    }

    // -- Wave 34 sampler, depth and bit-intrinsic coverage ----------------------------------

    /// Register writes a `Mov`-style copy makes, for the contiguous-run assertions below.
    fn copies_into(op: &Op, reg: u16) -> bool {
        match *op {
            Op::Mov { dst, .. } | Op::VecMov { dst, .. } | Op::VecMaskedMov { dst, .. } => dst == reg,
            _ => false,
        }
    }

    const DEPTH_FS: &str = r#"#version 300 es
precision highp float;
in float v_logDepth;
out vec4 fragColor;
void main() {
  float depth = log2(max(v_logDepth, 1e-6)) * 0.5;
  gl_FragDepth = depth;
  fragColor = vec4(vec3(depth), 1.0);
}
"#;

    #[test]
    fn gl_frag_depth_is_a_writable_float_output() {
        let fs = ok(DEPTH_FS, ShaderStage::Fragment, GlApi::WebGl2);
        assert!(fs.reflection.writes_frag_depth);
        let depth = fs
            .ops
            .iter()
            .position(|op| matches!(op, Op::StoreOutput { slot, .. } if *slot == frag_out::DEPTH))
            .expect("gl_FragDepth stores to its own output slot");
        let color = fs
            .ops
            .iter()
            .position(|op| matches!(op, Op::ReturnVec4 { .. }))
            .expect("the color output retires the lanes");
        assert!(depth < color, "the depth store must precede the retiring color store");

        // Negative control: a shader that never writes the builtin reports nothing.
        let plain = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main() { fragColor = vec4(1.0); }
"#;
        let fs = ok(plain, ShaderStage::Fragment, GlApi::WebGl2);
        assert!(!fs.reflection.writes_frag_depth);
        assert!(!fs.ops.iter().any(|op| matches!(op, Op::StoreOutput { slot, .. } if *slot == frag_out::DEPTH)));

        // A read of the write-only output is not a value.
        let read = r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main() { fragColor = vec4(gl_FragDepth); }
"#;
        let message = err(read, ShaderStage::Fragment, GlApi::WebGl2);
        assert!(message.contains("gl_FragDepth"), "{message}");
    }

    #[test]
    fn frag_depth_extension_is_the_same_output() {
        let fs = ok(
            r#"#extension GL_EXT_frag_depth : enable
precision highp float;
varying vec2 v_uv;
void main() {
  gl_FragDepthEXT = 1.0 / max(v_uv.y + 0.01, 0.01) * 0.5;
  gl_FragColor = vec4(vec3(0.5), 1.0);
}
"#,
            ShaderStage::Fragment,
            GlApi::WebGl1,
        );
        assert!(fs.reflection.writes_frag_depth);
        assert!(fs.ops.iter().any(|op| matches!(op, Op::StoreOutput { slot, .. } if *slot == frag_out::DEPTH)));
    }

    #[test]
    fn cube_lod_lookups_use_the_explicit_level() {
        let fs = ok(
            r#"#version 300 es
precision highp float;
uniform samplerCube u_env;
uniform vec3 u_dir;
out vec4 fragColor;
void main() {
  fragColor = textureLod(u_env, u_dir.yxz, 2.0) + textureCubeLodEXT(u_env, u_dir.zxy, 3.0);
}
"#,
            ShaderStage::Fragment,
            GlApi::WebGl2,
        );
        let lod: Vec<(u16, u16)> = fs
            .ops
            .iter()
            .filter_map(|op| match *op {
                Op::SampleCubeLod { dir, lod, .. } => Some((dir, lod)),
                _ => None,
            })
            .collect();
        assert_eq!(lod.len(), 2, "textureLod and textureCubeLodEXT both use the LOD op");
        for &(dir, _) in &lod {
            // A swizzled direction is not already consecutive, so the lowering copies it.
            assert!(copies_into_regs(&fs.ops, dir), "the direction sits in 3 contiguous registers");
        }
        assert_ne!(lod[0].1, lod[1].1, "each call keeps its own mip level");
    }

    fn copies_into_regs(ops: &[Op], base: u16) -> bool {
        (1..3).all(|k| ops.iter().any(|op| copies_into(op, base + k)))
    }

    #[test]
    fn sampler3d_and_2darray_lookups_lower() {
        let fs = ok(
            r#"#version 300 es
precision highp float;
uniform highp sampler3D u_lut;
uniform highp sampler2DArray u_cascades;
uniform float u_size;
out vec4 fragColor;
void main() {
  vec3 uvw = clamp(vec3(u_size), 0.0, 1.0);
  vec4 lut = texture(u_lut, uvw);
  vec4 lod = textureLod(u_lut, uvw, 1.0);
  vec4 arr = texture(u_cascades, vec3(uvw.xy, 2.0));
  vec4 arrLod = textureLod(u_cascades, vec3(uvw.xy, 1.0), 0.5);
  ivec3 dims = textureSize(u_lut, 0);
  fragColor = lut + lod + arr + arrLod + vec4(vec3(dims), 1.0);
}
"#,
            ShaderStage::Fragment,
            GlApi::WebGl2,
        );
        let kinds: Vec<&str> = fs
            .reflection
            .uniforms
            .iter()
            .filter(|u| u.sampler_slot.is_some())
            .map(|u| if u.ty == GlType::Sampler3D { "3d" } else { "array" })
            .collect();
        assert_eq!(kinds, ["3d", "array"]);
        assert!(fs.ops.iter().any(|op| matches!(op, Op::Sample3D { .. })));
        assert!(fs.ops.iter().any(|op| matches!(op, Op::Sample3DLod { .. })));
        assert!(fs.ops.iter().any(|op| matches!(op, Op::Sample2DArray { .. })));
        assert!(fs.ops.iter().any(|op| matches!(op, Op::Sample2DArrayLod { .. })));
        assert!(fs.ops.iter().any(|op| matches!(op, Op::TextureSize3D { .. })));
        assert!(needs_quad_neighbours(&fs.ops), "the implicit-LOD array and 3D lookups read lanes");

        // Negative control: a 2D sampler still reports an `ivec2` size.
        let flat = ok(
            r#"#version 300 es
precision highp float;
uniform sampler2D u_tex;
out vec4 fragColor;
void main() { ivec2 d = textureSize(u_tex, 0); fragColor = vec4(vec2(d), 0.0, 1.0); }
"#,
            ShaderStage::Fragment,
            GlApi::WebGl2,
        );
        assert!(flat.ops.iter().any(|op| matches!(op, Op::TextureSize2D { .. })));
        assert!(!flat.ops.iter().any(|op| matches!(op, Op::TextureSize3D { .. })));
    }

    #[test]
    fn sampler2dshadow_compares_depth() {
        let fs = ok(
            r#"#version 300 es
precision highp float;
uniform highp sampler2DShadow u_shadow;
in vec3 v_pos;
out vec4 fragColor;
void main() {
  float a = texture(u_shadow, vec3(0.5, 0.5, v_pos.z));
  float b = textureProj(u_shadow, vec4(1.0, 1.0, v_pos.z, 2.0));
  float c = textureOffset(u_shadow, vec3(0.5, 0.5, v_pos.z), ivec2(1, -1));
  ivec2 size = textureSize(u_shadow, 0);
  fragColor = vec4(a + b + c + float(size.x), 0.0, 0.0, 1.0);
}
"#,
            ShaderStage::Fragment,
            GlApi::WebGl2,
        );
        assert_eq!(fs.reflection.uniforms[0].ty, GlType::Sampler2DShadow);
        assert_eq!(
            fs.ops.iter().filter(|op| matches!(op, Op::Sample2DShadow { .. })).count(),
            3,
            "texture, textureProj and textureOffset each compare once"
        );
        assert!(fs.ops.iter().any(|op| matches!(op, Op::TextureSize2D { .. })));
        // The projective form divides by `w` before comparing.
        assert!(fs.ops.iter().any(|op| matches!(op, Op::Div { .. })));

        // Negative control: the shadow samplers have no depth op of their own yet.
        let cube = err(
            r#"#version 300 es
precision highp float;
uniform samplerCubeShadow u_shadow;
out vec4 fragColor;
void main() { fragColor = vec4(texture(u_shadow, vec4(0.0))); }
"#,
            ShaderStage::Fragment,
            GlApi::WebGl2,
        );
        assert!(cube.contains("not supported"), "{cube}");
    }

    #[test]
    fn integer_samplers_fetch_texels() {
        let fs = ok(
            r#"#version 300 es
precision highp float;
uniform highp isampler2D u_ids;
uniform highp usampler2D u_counts;
in vec2 v_uv;
out vec4 fragColor;
void main() {
  ivec2 size = textureSize(u_ids, 0);
  ivec2 p = ivec2(v_uv * 64.0);
  ivec4 id = texelFetch(u_ids, clamp(p, ivec2(0), size - 1), 0);
  uvec4 count = texelFetch(u_counts, p, 0);
  fragColor = vec4(float(id.r & 0xFF) / 255.0, float(count.g) / 4096.0, 0.0, 1.0);
}
"#,
            ShaderStage::Fragment,
            GlApi::WebGl2,
        );
        assert_eq!(fs.reflection.uniforms[0].ty, GlType::ISampler2D);
        assert_eq!(fs.reflection.uniforms[1].ty, GlType::USampler2D);
        assert_eq!(fs.ops.iter().filter(|op| matches!(op, Op::TexelFetch2D { .. })).count(), 2);
        assert!(fs.ops.iter().any(|op| matches!(op, Op::TextureSize2D { .. })));
        assert!(!needs_quad_neighbours(&fs.ops), "a texel fetch reads no neighbouring lanes");
    }

    #[test]
    fn bit_intrinsics_lower_to_bit_ops() {
        let fs = ok(
            r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main() {
  uint bits = uint(gl_FragCoord.x) * 2654435761u;
  int ones = bitCount(bits);
  int msb = findMSB(max(bits, 1u));
  int smsb = findMSB(int(bits));
  int lsb = findLSB(max(bits, 1u));
  uint reversed = bitfieldReverse(bits);
  uint field = bitfieldExtract(bits, 8, 8);
  uint inserted = bitfieldInsert(bits, 0xABu, 4, 8);
  int packed = packSnorm4x8(vec4(0.5, -0.5, 0.0, 1.0));
  vec4 unpacked = unpackSnorm4x8(uint(packed));
  fragColor = vec4(float(ones + msb + lsb + int(reversed & 255u) + int(field) + int(inserted & 255u)),
                   unpacked.x, unpacked.y, 1.0);
}
"#,
            ShaderStage::Fragment,
            GlApi::WebGl2,
        );
        let count = |op: BitUnOp| {
            fs.ops.iter().filter(|o| matches!(o, Op::BitUn { op: found, .. } if *found == op)).count()
        };
        assert_eq!(count(BitUnOp::BitCount), 1);
        assert_eq!(count(BitUnOp::FindLsb), 1);
        assert_eq!(count(BitUnOp::FindMsbU), 1, "a uint operand uses the logical form");
        assert_eq!(count(BitUnOp::FindMsb), 1, "an int operand uses the signed form");
        assert_eq!(count(BitUnOp::BitfieldReverse), 1);
        let extract: Vec<bool> =
            fs.ops.iter().filter_map(|op| match *op { Op::BitfieldExtract { signed, .. } => Some(signed), _ => None }).collect();
        assert_eq!(extract, [false], "a uint operand extracts without sign extension");
        assert!(fs.ops.iter().any(|op| matches!(op, Op::BitfieldInsert { .. })));
        assert!(fs.ops.iter().any(|op| matches!(op, Op::FloorMod { .. })), "packSnorm4x8 wraps digits");

        // Negative control: a signed operand sign-extends.
        let signed = ok(
            r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main() { fragColor = vec4(float(bitfieldExtract(-1, 8, 8))); }
"#,
            ShaderStage::Fragment,
            GlApi::WebGl2,
        );
        let signed_flags: Vec<bool> = signed
            .ops
            .iter()
            .filter_map(|op| match *op { Op::BitfieldExtract { signed, .. } => Some(signed), _ => None })
            .collect();
        assert_eq!(signed_flags, [true]);

        // Negative control: the intrinsics need integers.
        let float_arg = err(
            r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main() { fragColor = vec4(float(bitCount(1.5))); }
"#,
            ShaderStage::Fragment,
            GlApi::WebGl2,
        );
        assert!(float_arg.contains("integer"), "{float_arg}");
    }

    #[test]
    fn frexp_and_ldexp_lower_to_exponent_math() {
        let fs = ok(
            r#"#version 300 es
precision highp float;
out vec4 fragColor;
void main() {
  int e;
  float m = frexp(8.0, e);
  fragColor = vec4(m, ldexp(0.5, e), 0.0, 1.0);
}
"#,
            ShaderStage::Fragment,
            GlApi::WebGl2,
        );
        assert!(fs.ops.iter().any(|op| matches!(op, Op::Log2 { .. })), "frexp splits at log2");
        assert_eq!(
            fs.ops.iter().filter(|op| matches!(op, Op::Exp2 { .. })).count(),
            2,
            "one exp2 scales the significand, one scales ldexp"
        );
    }

    #[test]
    fn essl100_rejects_the_new_texture_types() {
        let message = err(
            "precision highp float;\nuniform sampler3D u_lut;\nvoid main(){gl_FragColor=vec4(1.0);}",
            ShaderStage::Fragment,
            GlApi::WebGl1,
        );
        assert!(message.contains("GLSL ES 3.00"), "{message}");
    }

    /// `fN` calls `f(N-1)` twice, so a naive inliner runs 2^31 bodies. The eager inline cap must
    /// abort in milliseconds instead (audit P0-1).
    #[test]
    fn diamond_call_graph_fails_fast() {
        let mut src = String::from(
            "#version 300 es\nprecision highp float;\nout vec4 fragColor;\n\
             float f0(float x) { return x; }\n",
        );
        for n in 1..=30 {
            src.push_str(&format!("float f{n}(float x) {{ return f{}(x) + f{}(x); }}\n", n - 1, n - 1));
        }
        src.push_str("void main() { fragColor = vec4(f30(1.0)); }\n");
        let start = std::time::Instant::now();
        let message = compile(&src, ShaderStage::Fragment, GlApi::WebGl2).expect_err("must abort");
        let elapsed = start.elapsed();
        println!("aborted after {elapsed:?}: {message}");
        assert!(elapsed < std::time::Duration::from_millis(50), "took {elapsed:?}: {message}");
        assert!(message.contains("inline"), "{message}");
    }

    /// An array whose true lane count overflows the register file is rejected at its declaration
    /// instead of sliced out of bounds by `Val::part` (audit P0-2).
    #[test]
    fn oversized_local_array_is_rejected_without_panicking() {
        let direct = r#"#version 300 es
struct S { vec4 a[16]; };
void main() { S s[1025]; gl_Position = s[1024].a[0]; }
"#;
        let message = err(direct, ShaderStage::Vertex, GlApi::WebGl2);
        assert!(message.contains("needs more than 65535 scalar registers"), "{message}");

        let dynamic = r#"#version 300 es
uniform int i;
struct S { vec4 a[16]; };
void main() { S s[1025]; S t = s[i]; gl_Position = t.a[0]; }
"#;
        let message = err(dynamic, ShaderStage::Vertex, GlApi::WebGl2);
        assert!(message.contains("needs more than 65535 scalar registers"), "{message}");

        // Negative control: the largest array that still fits stays compilable.
        let fits = r#"#version 300 es
struct S { vec4 a[16]; };
void main() { S s[1023]; gl_Position = s[1022].a[0]; }
"#;
        let shader = ok(fits, ShaderStage::Vertex, GlApi::WebGl2);
        assert!(shader.num_regs >= 1023 * 64, "{} registers", shader.num_regs);
    }

    #[test]
    fn fast_path_matches_preprocessor_tokens_and_fallbacks() {
        let fast_cases = [
            "#version 300 es\nprecision highp float;\nvoid main(){gl_FragColor=vec4(1.0);}",
            concat!(
                "#version 100\n#extension GL_EXT_x : enable\n#line 7\n",
                "#pragma optimize(on)\nprecision mediump float;\nvoid main(){}"
            ),
            "precision highp float;\nvoid main(){float x=1.0;}",
            "/* a */\nvoid main(){}",
            "\n  #extension GL_EXT_x : enable\nvoid main(){}",
        ];
        for src in fast_cases {
            assert!(fast_source(src).is_some(), "{src}");
            let slow = preprocess(src, 300).expect("preprocess");
            let slow_toks = lex_sized(&slow, false).expect("slow lex");
            let (text, strip) = prepare_source(src, 300).expect("prepare");
            let fast_toks = lex_sized(&text, strip).expect("fast lex");
            assert_eq!(fast_toks.toks, slow_toks.toks, "{src}");
            assert_eq!(fast_toks.lines, slow_toks.lines, "{src}");
        }
        let slow_cases = [
            "#define X 1\nvoid main(){}",
            "#if 1\nvoid main(){}\n#endif",
            "#unknown directive\nvoid main(){}",
            "void main(){}\n#version 300 es",
            "// #define X\nvoid main(){}",
            "/* x */ #version 300 es\nvoid main(){}",
        ];
        for src in slow_cases {
            assert!(fast_source(src).is_none(), "{src}");
        }
        // `0u` is rewritten only for ES 3.00, so that version takes the preprocessor path.
        assert!(matches!(prepare_source("uint x = 0u;\n", 300).expect("prepare").0, Cow::Owned(_)));
        assert!(matches!(
            prepare_source("uint x = 0u;\n", 100).expect("prepare").0,
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn switch_without_fallthrough_lowers_to_if_chain() {
        let switch_src = r#"#version 300 es
precision highp float;
precision highp int;
in float vSel;
in vec2 vUv;
out vec4 fragColor;
void main() {
  int idx = int(vSel);
  vec3 acc = vec3(vUv, 0.0);
  switch (idx) {
    case 0:
      acc += vec3(0.1, 0.0, 0.0);
      break;
    case 1:
    case 2:
      acc *= 0.5;
      break;
    default:
      acc += vec3(0.0, 0.1, 0.0);
      break;
  }
  fragColor = vec4(acc, 1.0);
}"#;
        let chain_src = r#"#version 300 es
precision highp float;
precision highp int;
in float vSel;
in vec2 vUv;
out vec4 fragColor;
void main() {
  int idx = int(vSel);
  vec3 acc = vec3(vUv, 0.0);
  if (idx == 0) {
    acc += vec3(0.1, 0.0, 0.0);
  } else if (idx == 1 || idx == 2) {
    acc *= 0.5;
  } else {
    acc += vec3(0.0, 0.1, 0.0);
  }
  fragColor = vec4(acc, 1.0);
}"#;
        let raw = ok(switch_src, ShaderStage::Fragment, GlApi::WebGl2);
        let eq = raw.ops.iter().filter(|op| matches!(op, Op::Eq { .. })).count();
        assert_eq!(eq, 3, "one comparison per distinct case value");
        let masks = raw.ops.iter().filter(|op| matches!(op, Op::MaskPush { .. })).count();
        assert_eq!(masks, 2, "one mask per case group, with no flag lowering");
        assert!(
            !raw.ops.iter().any(|op| matches!(op, Op::And { .. } | Op::Not { .. } | Op::Select { .. })),
            "{:?}",
            raw.ops
        );
        let compiled = optimize_and_verify(raw).expect("optimizer accepts the shader");
        assert!(compiled.ops.iter().any(|op| matches!(op, Op::IfCmp { .. })));
        assert!(!compiled.ops.iter().any(|op| matches!(op, Op::Select { .. } | Op::VecSelect { .. })));

        let sel: [f32; 16] = core::array::from_fn(|i| [0.0, 1.0, 2.0, 3.0][i % 4]);
        let uv_x: [f32; 16] = core::array::from_fn(|i| i as f32 * 0.0625);
        let uv_y: [f32; 16] = core::array::from_fn(|i| 1.0 - i as f32 * 0.0625);
        let inputs = [Lane16::from_array(sel), Lane16::from_array(uv_x), Lane16::from_array(uv_y)];
        let run = |src: &str| {
            let raw = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
            let shader = optimize_and_verify(raw).expect("optimizer accepts the shader");
            let mut vm = ShaderVm::new();
            vm.init_draw(&shader, &[], &NullSampler);
            let mut outputs = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
            let alive = vm.exec_fragment(
                &shader,
                &[],
                &NullSampler,
                &fragment_builtins(),
                &inputs,
                Lane16::all_ones(),
                &mut outputs,
            );
            assert!(alive.all_true());
            outputs
        };
        let got = run(switch_src);
        let want = run(chain_src);
        for c in 0..4 {
            assert_eq!(got[0][c].to_array(), want[0][c].to_array(), "channel {c}");
        }
        for lane in 0..16 {
            let (x, y) = (uv_x[lane], uv_y[lane]);
            let (r, g) = match lane % 4 {
                0 => (x + 0.1, y),
                1 | 2 => (x * 0.5, y * 0.5),
                _ => (x, y + 0.1),
            };
            assert!((got[0][0].to_array()[lane] - r).abs() < 1e-6, "lane {lane} red");
            assert!((got[0][1].to_array()[lane] - g).abs() < 1e-6, "lane {lane} green");
        }
    }

    #[test]
    fn switch_fallthrough_and_conditional_break_keep_flag_lowering() {
        let fallthrough = r#"#version 300 es
precision highp float;
precision highp int;
in float vSel;
out vec4 fragColor;
void main() {
  int sel = int(vSel);
  float r = 0.0;
  switch (sel) {
    case 0:
      r += 1.0;
    case 1:
      r += 2.0;
      break;
    default:
      r += 4.0;
      break;
  }
  fragColor = vec4(r, 0.0, 0.0, 1.0);
}"#;
        let sel: [f32; 16] = core::array::from_fn(|i| [0.0, 1.0, 2.0, 5.0][i % 4]);
        let (outputs, alive) =
            run_fragment(fallthrough, GlApi::WebGl2, &[Lane16::from_array(sel)], &NullSampler);
        assert!(alive.all_true());
        let got = outputs[0][0].to_array();
        let want = sel.map(|s| match s as i32 {
            0 => 3.0,
            1 => 2.0,
            _ => 4.0,
        });
        for lane in 0..16 {
            assert!((got[lane] - want[lane]).abs() < 1e-6, "lane {lane}: {} != {}", got[lane], want[lane]);
        }

        let conditional_break = r#"#version 300 es
precision highp float;
precision highp int;
in float vSel;
in float vFlag;
out vec4 fragColor;
void main() {
  int sel = int(vSel);
  float r = 0.0;
  switch (sel) {
    case 0:
      if (vFlag > 0.5) break;
      r = 5.0;
      break;
    case 1:
      r = 7.0;
      break;
    default:
      r = 9.0;
  }
  fragColor = vec4(r, 0.0, 0.0, 1.0);
}"#;
        let sel: [f32; 16] = core::array::from_fn(|i| [0.0, 1.0, 2.0, 0.0][i % 4]);
        let flag: [f32; 16] = core::array::from_fn(|i| if i % 8 < 4 { 1.0 } else { 0.0 });
        let (outputs, alive) = run_fragment(
            conditional_break,
            GlApi::WebGl2,
            &[Lane16::from_array(sel), Lane16::from_array(flag)],
            &NullSampler,
        );
        assert!(alive.all_true());
        let got = outputs[0][0].to_array();
        for lane in 0..16 {
            let want = match (sel[lane] as i32, flag[lane] > 0.5) {
                (0, true) => 0.0,
                (0, false) => 5.0,
                (1, _) => 7.0,
                _ => 9.0,
            };
            assert!((got[lane] - want).abs() < 1e-6, "lane {lane}: {} != {want}", got[lane]);
        }
    }

    #[test]
    fn switch_default_order_and_last_body_without_break_lower_cleanly() {
        let middle_default = r#"#version 300 es
precision highp float;
precision highp int;
in float vSel;
out vec4 fragColor;
void main() {
  int sel = int(vSel);
  float r = 0.0;
  switch (sel) {
    case 0:
      r = 1.0;
      break;
    default:
      r = 2.0;
      break;
    case 3:
      r = 3.0;
      break;
  }
  fragColor = vec4(r, 0.0, 0.0, 1.0);
}"#;
        let sel: [f32; 16] = core::array::from_fn(|i| [0.0, 1.0, 3.0, 9.0][i % 4]);
        let (outputs, alive) =
            run_fragment(middle_default, GlApi::WebGl2, &[Lane16::from_array(sel)], &NullSampler);
        assert!(alive.all_true());
        let got = outputs[0][0].to_array();
        for lane in 0..16 {
            let want = match sel[lane] as i32 {
                0 => 1.0,
                3 => 3.0,
                _ => 2.0,
            };
            assert!((got[lane] - want).abs() < 1e-6, "lane {lane}: {} != {want}", got[lane]);
        }
        let raw = ok(middle_default, ShaderStage::Fragment, GlApi::WebGl2);
        assert_eq!(raw.ops.iter().filter(|op| matches!(op, Op::Eq { .. })).count(), 2);
        assert_eq!(raw.ops.iter().filter(|op| matches!(op, Op::MaskPush { .. })).count(), 2);
        assert!(!raw.ops.iter().any(|op| matches!(op, Op::And { .. } | Op::Not { .. })));

        let no_break_last = r#"#version 300 es
precision highp float;
precision highp int;
in float vSel;
out vec4 fragColor;
void main() {
  int sel = int(vSel);
  float r = 0.0;
  switch (sel) {
    case 0:
      r = 4.0;
      break;
    default:
      r = 8.0;
  }
  fragColor = vec4(r, 0.0, 0.0, 1.0);
}"#;
        let sel: [f32; 16] = core::array::from_fn(|i| if i % 2 == 0 { 0.0 } else { 5.0 });
        let (outputs, alive) =
            run_fragment(no_break_last, GlApi::WebGl2, &[Lane16::from_array(sel)], &NullSampler);
        assert!(alive.all_true());
        let got = outputs[0][0].to_array();
        for lane in 0..16 {
            let want = if sel[lane] == 0.0 { 4.0 } else { 8.0 };
            assert!((got[lane] - want).abs() < 1e-6, "lane {lane}: {} != {want}", got[lane]);
        }
        let raw = ok(no_break_last, ShaderStage::Fragment, GlApi::WebGl2);
        assert_eq!(raw.ops.iter().filter(|op| matches!(op, Op::Eq { .. })).count(), 1);
        assert_eq!(raw.ops.iter().filter(|op| matches!(op, Op::MaskPush { .. })).count(), 1);
    }

    #[test]
    fn switch_early_return_and_continue_in_clean_bodies_stay_gated() {
        let src = r#"#version 300 es
precision highp float;
precision highp int;
in float vSel;
out vec4 fragColor;
float pick(int x) {
  switch (x) {
    case 0:
      return 1.0;
    case 1:
      break;
    default:
      return 2.0;
  }
  return 3.0;
}
void main() {
  int sel = int(vSel);
  float acc = 0.0;
  for (int i = 0; i < 4; i++) {
    switch (sel) {
      case 0:
        continue;
      case 1:
        acc += 10.0;
        break;
      default:
        acc += 1.0;
        break;
    }
    acc += 100.0;
  }
  fragColor = vec4(pick(sel), acc, 0.0, 1.0);
}"#;
        let sel: [f32; 16] = core::array::from_fn(|i| [0.0, 1.0, 2.0, 1.0][i % 4]);
        let (outputs, alive) =
            run_fragment(src, GlApi::WebGl2, &[Lane16::from_array(sel)], &NullSampler);
        assert!(alive.all_true());
        let picked = outputs[0][0].to_array();
        let acc = outputs[0][1].to_array();
        for lane in 0..16 {
            let (want_pick, want_acc) = match sel[lane] as i32 {
                0 => (1.0, 0.0),
                1 => (3.0, 440.0),
                _ => (2.0, 404.0),
            };
            assert!((picked[lane] - want_pick).abs() < 1e-6, "lane {lane} pick");
            assert!((acc[lane] - want_acc).abs() < 1e-6, "lane {lane} acc {}", acc[lane]);
        }
    }

    #[test]
    fn constant_loop_unrolls_uniform_array_and_dynamic_index_matches() {
        let unrolled_src = r#"#version 300 es
precision highp float;
uniform vec3 uLights[4];
out vec4 fragColor;
void main() {
  vec3 acc = vec3(0.0);
  for (int i = 0; i < 4; i++) {
    acc += uLights[i];
  }
  fragColor = vec4(acc, 1.0);
}"#;
        let dynamic_src = r#"#version 300 es
precision highp float;
uniform vec3 uLights[4];
uniform int uN;
out vec4 fragColor;
void main() {
  vec3 acc = vec3(0.0);
  for (int i = 0; i < uN; i++) {
    acc += uLights[i];
  }
  fragColor = vec4(acc, 1.0);
}"#;
        let unrolled_raw = ok(unrolled_src, ShaderStage::Fragment, GlApi::WebGl2);
        assert!(!unrolled_raw.ops.iter().any(|op| matches!(op, Op::LoadUniformIndexed { .. })));
        let dynamic_raw = ok(dynamic_src, ShaderStage::Fragment, GlApi::WebGl2);
        assert!(dynamic_raw.ops.iter().any(|op| matches!(op, Op::LoadUniformIndexed { .. })));

        let lights: [f32; 12] = core::array::from_fn(|i| 0.25 + i as f32 * 0.125);
        let unrolled = run_fragment_uniforms(unrolled_src, GlApi::WebGl2, &lights, &NullSampler);
        let mut four = lights.to_vec();
        four.push(4.0);
        let dynamic = run_fragment_uniforms(dynamic_src, GlApi::WebGl2, &four, &NullSampler);
        for c in 0..4 {
            assert_eq!(dynamic[0][c].to_array(), unrolled[0][c].to_array(), "channel {c}");
        }
        let mut three = lights.to_vec();
        three.push(3.0);
        let dynamic = run_fragment_uniforms(dynamic_src, GlApi::WebGl2, &three, &NullSampler);
        let mut want = [0.0f32; 3];
        for i in 0..3 {
            for c in 0..3 {
                want[c] += lights[i * 3 + c];
            }
        }
        for c in 0..3 {
            assert!((dynamic[0][c].to_array()[0] - want[c]).abs() < 1e-6, "channel {c}");
        }

        // Negative controls: `break` and a mutated loop variable both stay rolled.
        let with_break = r#"#version 300 es
precision highp float;
uniform vec3 uLights[4];
out vec4 fragColor;
void main() {
  vec3 acc = vec3(0.0);
  for (int i = 0; i < 4; i++) {
    if (i == 2) break;
    acc += uLights[i];
  }
  fragColor = vec4(acc, 1.0);
}"#;
        let raw = ok(with_break, ShaderStage::Fragment, GlApi::WebGl2);
        assert!(raw.ops.iter().any(|op| matches!(op, Op::LoopPush { .. } | Op::LoopEnd { .. })));
        let out = run_fragment_uniforms(with_break, GlApi::WebGl2, &lights, &NullSampler);
        for c in 0..3 {
            let want = lights[c] + lights[3 + c];
            assert!((out[0][c].to_array()[0] - want).abs() < 1e-6, "break channel {c}");
        }

        let mutated = r#"#version 300 es
precision highp float;
uniform vec3 uLights[4];
out vec4 fragColor;
void main() {
  vec3 acc = vec3(0.0);
  for (int i = 0; i < 4; i++) {
    i += 1;
    acc += uLights[i];
  }
  fragColor = vec4(acc, 1.0);
}"#;
        let raw = ok(mutated, ShaderStage::Fragment, GlApi::WebGl2);
        assert!(raw.ops.iter().any(|op| matches!(op, Op::LoopPush { .. } | Op::LoopEnd { .. })));
        let out = run_fragment_uniforms(mutated, GlApi::WebGl2, &lights, &NullSampler);
        for c in 0..3 {
            let want = lights[3 + c] + lights[9 + c];
            assert!((out[0][c].to_array()[0] - want).abs() < 1e-6, "mutated channel {c}");
        }
    }

    #[test]
    fn integer_bitwise_lowering_adds_no_conversions() {
        let src = r#"#version 300 es
precision highp float;
precision highp int;
uniform int uA;
uniform int uB;
out vec4 fragColor;
void main() {
  int a = uA;
  int b = uB;
  int c = (a << 3) | (b >> 5);
  fragColor = vec4(float(c & 255), 0.0, 0.0, 1.0);
}"#;
        let raw = ok(src, ShaderStage::Fragment, GlApi::WebGl2);
        assert!(!raw.ops.iter().any(|op| matches!(op, Op::Trunc { .. } | Op::BitCast { .. })));
        let bits = raw.ops.iter().filter(|op| matches!(op, Op::BitBin { .. })).count();
        assert_eq!(bits, 4, "Shl, Shr, Or and And lower directly");
        let out = run_fragment_uniforms(src, GlApi::WebGl2, &[1.0, 64.0], &NullSampler);
        assert_eq!(out[0][0].to_array()[0], 10.0);
    }
}

