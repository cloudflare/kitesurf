// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! GLSL ES 1.00 / 3.00 vertex & fragment shader parser and lowering.
//! The frontend parses one stage, resolves globals into the reflection tables, and lowers
//! `main` through the shared `Builder`. User functions, including overloads and `out`/`inout`
//! parameters, are inlined at each call, so recursion is rejected.

mod decl;
mod expr;
mod ident;
mod prelude;
mod stmt;
#[cfg(test)]
mod tests;

use crate::shader::builtins::SamplerKind;
use crate::shader::codegen::{
    Arith, Binding, Builder, Cmp, Kind, Origin, Place, StructFieldInit, Ty, Val,
};
use crate::shader::ir::{
    builtin_id, frag_out, invariant_builtin, vert_out, AttribDesc, BitOp, FragOutputDesc, GlApi,
    GlType, LinkSignatures, Op, Precision, RawShader, ShaderReflection, ShaderStage, UniformDesc,
    VaryingDesc, MAX_ATTRIB_SLOTS, MAX_MRT_OUTPUTS, MAX_SAMPLERS, MAX_VARYING_SLOTS,
};
use std::borrow::Cow;

use crate::shader::extensions::{ExtensionTimeline, ShaderExtensions};
use crate::shader::lex::{describe, lex_into_stripping_directives, Cursor, Tok, Tokens};
use crate::shader::preprocess::{declared_version, is_global_invariant_pragma, validate_charset};
use decl::sampler_name;
pub(crate) use expr::Arg;
use ident::validate_user_ident;
use stmt::UNROLL_TOKEN_BUDGET;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Version {
    Essl100,
    Essl300,
}

/// Fast path for the common exact `#version` prefixes; unusual spacing, leading comments and
/// malformed directives fall back to the preprocessor's `declared_version`.
fn declared_version_fast(src: &str) -> Result<Option<u32>, String> {
    if let Some(rest) = src.strip_prefix("#version 300 es") {
        let line_end = rest.find('\n').unwrap_or(rest.len());
        if rest.as_bytes()[..line_end]
            .iter()
            .all(|b| b.is_ascii_whitespace())
        {
            return Ok(Some(300));
        }
        return declared_version_slow(src);
    }
    if let Some(rest) = src.strip_prefix("#version 100") {
        let line_end = rest.find('\n').unwrap_or(rest.len());
        if rest.as_bytes()[..line_end]
            .iter()
            .all(|b| b.is_ascii_whitespace())
        {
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
    compile_stage_with_extensions(src, stage, api, ShaderExtensions::default())
}

/// Compiles one shader stage with the context's supported shader extensions.
#[optimize(size)]
pub fn compile_stage_with_extensions(
    src: &str,
    stage: ShaderStage,
    api: GlApi,
    supported: ShaderExtensions,
) -> Result<RawShader, String> {
    let version = match (api, declared_version_fast(src)?) {
        (GlApi::WebGl1, Some(300)) => {
            return Err(
                "line 1: WebGL 1 compiles GLSL ES 1.00 only; '#version 300 es' needs WebGL 2"
                    .into(),
            );
        }
        (_, Some(300)) => Version::Essl300,
        _ => Version::Essl100,
    };
    let number = if version == Version::Essl300 {
        300
    } else {
        100
    };
    let token_limit = if api == GlApi::WebGl2 { 1024 } else { 256 };
    let (text, strip_directives, extensions, global_invariant) =
        prepare_source(src, number, supported, token_limit)?;
    if version == Version::Essl300 && stage == ShaderStage::Fragment && global_invariant {
        return Err("'#pragma STDGL invariant(all)' is not allowed in a fragment shader".into());
    }
    let toks = lex_sized(&text, strip_directives)?;
    let mut c = Compiler::new(
        Cursor::new(toks),
        version,
        api,
        token_limit,
        stage,
        supported,
        extensions,
        global_invariant,
    );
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
/// `#line`). Returns whether the lexer must skip those directive lines and whether the source
/// sets `#pragma STDGL invariant(all)`.
fn fast_source(src: &str) -> Option<(bool, bool)> {
    if src.contains("__") || src.contains("GL_") {
        return None;
    }
    let bytes = src.as_bytes();
    let mut saw_directive = false;
    let mut global_invariant = false;
    let mut seen_code = false;
    let mut seen_version = false;
    let mut i = 0;
    while i < bytes.len() {
        let line_start = i;
        while i < bytes.len() && bytes[i] != b'\n' {
            i += 1;
        }
        if validate_charset(&src[line_start..i]).is_err() {
            return None;
        }
        let trimmed = src[line_start..i].trim_start();
        if let Some(stripped) = trimmed.strip_prefix('#') {
            let directive = stripped.trim_start();
            let name_len = directive
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                .count();
            let name = &directive[..name_len];
            let ignorable = match name {
                "version" => {
                    if seen_code || seen_version {
                        false
                    } else {
                        seen_version = true;
                        true
                    }
                }
                "extension" => false,
                "pragma" => true,
                "line" => false,
                "" => directive[name_len..].trim().is_empty(),
                _ => false,
            };
            if !ignorable {
                return None;
            }
            if name == "pragma" && is_global_invariant_pragma(&directive[name_len..]) {
                global_invariant = true;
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
    Some((saw_directive, global_invariant))
}

/// Returns the text the lexer reads, whether it must skip ignored directive lines, the
/// `#extension` timeline, and whether `#pragma STDGL invariant(all)` appeared: `src` itself when
/// preprocessing would only copy it, otherwise the preprocessed text.
fn prepare_source(
    src: &str,
    number: u32,
    supported: ShaderExtensions,
    token_limit: usize,
) -> Result<(Cow<'_, str>, bool, ExtensionTimeline, bool), String> {
    if !src.is_ascii() {
        let (text, extensions, invariant) = preprocess_slow(src, number, supported, token_limit)?;
        return Ok((Cow::Owned(text), false, extensions, invariant));
    }
    if src.as_bytes().contains(&b'\\') {
        let (text, extensions, invariant) = preprocess_slow(src, number, supported, token_limit)?;
        return Ok((Cow::Owned(text), false, extensions, invariant));
    }
    if number >= 300 && has_unsigned_literal(src) {
        let (text, extensions, invariant) = preprocess_slow(src, number, supported, token_limit)?;
        return Ok((Cow::Owned(text), false, extensions, invariant));
    }
    match fast_source(src) {
        Some((strip_directives, invariant)) => Ok((
            Cow::Borrowed(src),
            strip_directives,
            ExtensionTimeline::default(),
            invariant,
        )),
        None => {
            let (text, extensions, invariant) =
                preprocess_slow(src, number, supported, token_limit)?;
            Ok((Cow::Owned(text), false, extensions, invariant))
        }
    }
}

/// Outlined so the preprocessor stays out of `compile_stage`'s hot path; the extra call sites
/// keep wasm-opt's single-caller inliner from folding it back in.
#[cold]
#[inline(never)]
fn preprocess_slow(
    src: &str,
    number: u32,
    supported: ShaderExtensions,
    token_limit: usize,
) -> Result<(String, ExtensionTimeline, bool), String> {
    crate::shader::preprocess::preprocess_with_token_limit(src, number, supported, token_limit)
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
    /// True when the parameter was qualified `const`.
    pub constant: bool,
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
    /// Earliest token position where this function's prototype or definition appeared.
    pub first_decl_pos: usize,
    /// Token index of the body's `{` and its matching `}`.
    pub body: usize,
    pub end: usize,
}

/// One top-level function prototype or definition, for ordering and signature checks.
#[derive(Clone)]
pub(crate) struct FunctionDecl {
    pub name: String,
    pub ret: Option<Ty>,
    pub ret_unsigned: bool,
    pub params: Vec<Param>,
    /// Token index of the function name.
    pub decl_pos: usize,
    pub has_body: bool,
}

/// An inlined call being compiled.
pub(crate) struct Frame {
    pub name: String,
    /// `Function::body` of the inlined overload: overloads share a name but not a body.
    pub body: usize,
    pub ret_ty: Option<Ty>,
    /// True when the declared return type is `uint` / `uvec*`.
    pub ret_unsigned: bool,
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
    /// Constant case value as an `i64`; `None` for `default`.
    pub value: Option<i64>,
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
    pub has_non_precision: bool,
    pub location: Option<u32>,
    /// `Some(true)` for `row_major`, `Some(false)` for `column_major`.
    pub row_major: Option<bool>,
    pub precision: Option<Precision>,
}

/// Default precision qualifiers in the current scope, copied on each nested block.
#[derive(Clone, Copy)]
pub(crate) struct PrecisionDefaults {
    pub(super) float: Option<Precision>,
    pub(super) int: Option<Precision>,
    pub(super) samplers: [Option<Precision>; 16],
}

impl PrecisionDefaults {
    fn for_stage(stage: ShaderStage) -> Self {
        let (float, int) = match stage {
            ShaderStage::Vertex => (Some(Precision::Highp), Some(Precision::Highp)),
            ShaderStage::Fragment => (None, Some(Precision::Mediump)),
        };
        let mut samplers = [None; 16];
        samplers[SamplerKind::Tex2D as usize] = Some(Precision::Lowp);
        samplers[SamplerKind::Cube as usize] = Some(Precision::Lowp);
        Self {
            float,
            int,
            samplers,
        }
    }
}

/// Canonical precision tag for cross-stage type signatures.
fn precision_tag(precision: Option<Precision>) -> &'static str {
    match precision {
        Some(Precision::Lowp) => "low",
        Some(Precision::Mediump) => "med",
        Some(Precision::Highp) => "high",
        None => "none",
    }
}

/// The suffix on a declarator: no array, a sized array, or `[]` (length from the initializer).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ArraySuffix {
    None,
    Sized(u32),
    Unsized,
}

/// One fragment color output declaration, scalar or array.
#[derive(Clone)]
pub(crate) struct ColorOutput {
    pub name: String,
    /// Base color attachment location.
    pub location: u32,
    /// Element type (scalar or vector); also the type of a non-array output.
    pub ty: Ty,
    /// True when the declaration was `uint` or `uvec*`.
    pub unsigned: bool,
    /// Array length; `1` for a non-array.
    pub array_len: u32,
    pub is_array: bool,
    /// True when the declaration had an explicit `layout(location = ...)`.
    pub explicit_location: bool,
}

impl ColorOutput {
    /// Number of consecutive color locations the declaration occupies.
    pub(crate) fn width(&self) -> u32 {
        if self.is_array {
            self.array_len
        } else {
            1
        }
    }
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
    max_vertex_texture_image_units: bool,
    max_combined_texture_image_units: bool,
    max_draw_buffers: bool,
    max_vertex_uniform_vectors: bool,
    max_fragment_uniform_vectors: bool,
    max_varying_vectors: bool,
    max_vertex_output_vectors: bool,
    max_fragment_input_vectors: bool,
    min_program_texel_offset: bool,
    max_program_texel_offset: bool,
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
    /// WebGL API version the shader compiles for.
    pub api: GlApi,
    /// Maximum GLSL token length for the compiling WebGL API.
    pub ident_limit: usize,
    pub stage: ShaderStage,
    /// Extensions the context supports for this compile.
    pub supported: ShaderExtensions,
    /// Active extension state over the source, from `#extension` directives.
    pub extensions: ExtensionTimeline,
    /// True when `gl_FragColor` broadcasts to every active draw buffer.
    pub broadcast_frag_color: bool,
    pub functions: Vec<(String, Vec<Function>)>,
    /// Every function prototype and definition in source order.
    pub function_decls: Vec<FunctionDecl>,
    /// Function bodies compiled so far, so validation skips bodies already checked.
    pub compiled_bodies: Vec<usize>,
    /// Every function name seen, including prototypes, for name-conflict checks.
    pub function_names: Vec<String>,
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
    /// Top-level struct uniform names paired with canonical signatures for linking.
    pub uniform_structs: Vec<(String, String)>,
    /// Uniform block names paired with member and layout signatures for linking.
    pub uniform_blocks: Vec<(String, String)>,
    /// Declared uniform block names, which cannot repeat in one shader.
    pub uniform_block_names: Vec<String>,
    pub varyings: Vec<VaryingDesc>,
    pub uniform_f32: u16,
    pub sampler_count: u8,
    /// Sampler uniforms: name -> (first texture unit, kind, reflection type, array length).
    pub samplers: Vec<(String, SamplerBinding)>,
    pub uses_discard: bool,
    /// Fragment color outputs with their locations, types and array lengths.
    pub color_out: Vec<ColorOutput>,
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
    /// True when `#pragma STDGL invariant(all)` set every vertex output invariant.
    pub global_invariant: bool,
    /// Bitset of builtins marked invariant (`invariant_builtin::*`).
    pub invariant_builtins: u8,
    /// Aliases mapping a struct function parameter name to its argument's sampler path.
    pub sampler_aliases: Vec<(String, String)>,
    /// Bitset of registers that hold a `uint` / `uvec*` value, so `>>` lowers to `BitOp::UShr`.
    pub unsigned: Vec<u64>,
    /// Current statement/expression nesting, capped at `MAX_PARSE_DEPTH`.
    depth: usize,
    pub prelude_depth: usize,
    /// Body tokens times trips the remaining unrolled loops may still compile.
    pub unroll_tokens_remaining: usize,
    /// Reusable call-argument buffers, one per nested call depth.
    pub(super) arg_pool: Vec<Vec<Val>>,
    /// Default precision stack; one entry for the global scope, pushed on each block.
    pub(super) precisions: Vec<PrecisionDefaults>,
    /// Registers that carry the result of a `void` function call used as an expression.
    pub(super) void_regs: Vec<u16>,
    /// True when an ESSL 3.00 sequence expression was parsed in the current initializer.
    pub(super) sequence_non_const: bool,
    /// Loop variables whose unrolled bodies are currently being compiled.
    pub(super) unrolled_loop_vars: Vec<String>,
    /// Counter for compiler-generated names of anonymous structs.
    pub(super) anon_structs: u32,
}

impl Compiler {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        toks: Cursor,
        version: Version,
        api: GlApi,
        ident_limit: usize,
        stage: ShaderStage,
        supported: ShaderExtensions,
        extensions: ExtensionTimeline,
        global_invariant: bool,
    ) -> Self {
        let invariant_builtins = if global_invariant && stage == ShaderStage::Vertex {
            invariant_builtin::POSITION | invariant_builtin::POINT_SIZE
        } else {
            0
        };
        Self {
            toks,
            b: Builder::new(),
            version,
            api,
            ident_limit,
            stage,
            supported,
            extensions,
            broadcast_frag_color: false,
            functions: Vec::new(),
            function_decls: Vec::new(),
            compiled_bodies: Vec::new(),
            function_names: Vec::new(),
            frames: Vec::new(),
            loops: Vec::new(),
            break_stack: Vec::new(),
            switch_frames: Vec::new(),
            cleared: Vec::new(),
            attribs: Vec::new(),
            uniforms: Vec::with_capacity(8),
            uniform_structs: Vec::new(),
            uniform_blocks: Vec::new(),
            uniform_block_names: Vec::new(),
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
            global_invariant,
            invariant_builtins,
            sampler_aliases: Vec::new(),
            unsigned: Vec::new(),
            depth: 0,
            prelude_depth: 0,
            unroll_tokens_remaining: UNROLL_TOKEN_BUDGET,
            arg_pool: Vec::new(),
            precisions: vec![PrecisionDefaults::for_stage(stage)],
            void_regs: Vec::new(),
            sequence_non_const: false,
            unrolled_loop_vars: Vec::new(),
            anon_structs: 0,
        }
    }

    pub(super) fn push_precision_scope(&mut self) {
        let next = *self
            .precisions
            .last()
            .expect("a compiler always has a global precision scope");
        self.precisions.push(next);
    }

    pub(super) fn pop_precision_scope(&mut self) {
        if self.precisions.len() > 1 {
            self.precisions.pop();
        }
    }

    pub(super) fn current_precision(&self) -> &PrecisionDefaults {
        self.precisions
            .last()
            .expect("a compiler always has a global precision scope")
    }

    pub(super) fn current_precision_mut(&mut self) -> &mut PrecisionDefaults {
        self.precisions
            .last_mut()
            .expect("a compiler always has a global precision scope")
    }

    pub(super) fn is_void_value(&self, v: &Val) -> bool {
        v.lanes().iter().any(|lane| self.void_regs.contains(lane))
    }
    pub(super) fn in_prelude(&self) -> bool {
        self.prelude_depth > 0
    }

    /// True when `ty` is an array or a struct containing an array field, recursively.
    pub(super) fn type_contains_array(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Array { .. } => true,
            Ty::Struct { .. } => self.b.struct_def(ty).is_some_and(|def| {
                def.fields
                    .iter()
                    .any(|field| self.type_contains_array(&field.ty))
            }),
            _ => false,
        }
    }

    /// True when `ty` is a struct or array that contains a sampler field at any depth.
    pub(super) fn type_contains_sampler(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Array { elem, .. } => self.type_contains_sampler(elem),
            Ty::Struct { .. } => self.b.struct_def(ty).is_some_and(|def| {
                def.fields
                    .iter()
                    .any(|field| field.sampler.is_some() || self.type_contains_sampler(&field.ty))
            }),
            _ => false,
        }
    }

    /// Enters one nesting level; the caller must pair it with `leave_depth`.
    pub(super) fn enter_depth(&mut self) -> Result<(), String> {
        if self.depth >= MAX_PARSE_DEPTH {
            return Err(format!(
                "statements and expressions nest deeper than {MAX_PARSE_DEPTH}"
            ));
        }
        self.depth += 1;
        Ok(())
    }

    pub(super) fn leave_depth(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    pub(super) fn check_lanes(&self, ty: &Ty, what: impl FnOnce() -> String) -> Result<(), String> {
        if ty.checked_lanes().is_none_or(|n| n > u16::MAX as usize) {
            return Err(err_lanes_too_many(&what(), ty));
        }
        Ok(())
    }

    /// `uint` / `uvec2..4`: the only type names whose right shift is logical.
    pub(super) fn is_unsigned_name(name: &str) -> bool {
        name == "uint" || matches!(name, "uvec2" | "uvec3" | "uvec4")
    }

    /// `int` / `ivec2..4`: a signed integer type that drops an unsigned tag on its registers.
    pub(super) fn is_signed_int_name(name: &str) -> bool {
        name == "int" || matches!(name, "ivec2" | "ivec3" | "ivec4")
    }

    pub(super) fn mark_unsigned(&mut self, v: &Val) {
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
    pub(super) fn mark_fresh_unsigned(&mut self, v: &Val) {
        if v.origin == Origin::Fresh {
            self.mark_unsigned(v);
        }
    }

    pub(super) fn clear_unsigned(&mut self, v: &Val) {
        for &r in v.lanes() {
            if let Some(word) = self.unsigned.get_mut(usize::from(r) >> 6) {
                *word &= !(1u64 << (r & 63));
            }
        }
    }

    pub(super) fn is_unsigned(&self, v: &Val) -> bool {
        v.lanes().iter().all(|&r| {
            self.unsigned
                .get(usize::from(r) >> 6)
                .is_some_and(|word| (word >> (r & 63)) & 1 != 0)
        })
    }

    /// Canonical type spelling used to compare struct types across shader stages.
    pub(super) fn struct_type_signature(&self, ty: &Ty, include_precision: bool) -> Option<String> {
        let base = match ty {
            Ty::Array { elem, .. } => elem.as_ref(),
            other => other,
        };
        matches!(base, Ty::Struct { .. }).then(|| self.type_signature(ty, include_precision))
    }

    #[optimize(size)]
    pub(super) fn type_signature(&self, ty: &Ty, include_precision: bool) -> String {
        match ty {
            Ty::Vec(kind, n) => {
                let base = match kind {
                    Kind::Float => "float",
                    Kind::Int => "int",
                    Kind::Bool => "bool",
                };
                if *n == 1 {
                    base.to_string()
                } else {
                    format!("{base}{n}")
                }
            }
            Ty::Mat { cols, rows } => format!("mat{cols}x{rows}"),
            Ty::Array { elem, len } => {
                format!("{}[{len}]", self.type_signature(elem, include_precision))
            }
            Ty::Struct { .. } => {
                let Some(def) = self.b.struct_def(ty) else {
                    return "struct?".to_string();
                };
                let mut sig = def.name.clone();
                sig.push('{');
                for field in &def.fields {
                    sig.push_str(&field.name);
                    sig.push(':');
                    if field.unsigned && field.ty.kind() == Kind::Int {
                        sig.push('u');
                    }
                    sig.push_str(&self.type_signature(&field.ty, include_precision));
                    if include_precision {
                        sig.push(':');
                        sig.push_str(precision_tag(field.precision));
                    }
                    sig.push(';');
                }
                sig.push('}');
                sig
            }
        }
    }

    /// Advances past a non-Eof token without cloning it.
    pub(super) fn advance(&mut self) {
        self.toks.pos += 1;
    }

    /// `Cursor::skip_balanced` without cloning every token it walks.
    pub(super) fn skip_balanced_toks(&mut self, open: &Tok, close: &Tok) -> Result<usize, String> {
        if *self.toks.peek() != *open {
            return Err(format!(
                "expected {}, found {}",
                describe(open),
                describe(self.toks.peek())
            ));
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
    pub(super) fn keep_unsigned(&mut self, v: Val, operands: &[&Val]) -> Val {
        if v.ty.kind() == Kind::Int && operands.iter().any(|o| self.is_unsigned(o)) {
            self.mark_fresh_unsigned(&v);
        }
        v
    }

    /// Lowers a bitwise op: `>>` on an unsigned left operand is logical, and the result stays
    /// unsigned because a shift's type follows its left operand while `&`, `|` and `^` are
    /// unsigned when either side is.
    pub(super) fn bitwise_typed(&mut self, op: BitOp, a: &Val, b: &Val) -> Result<Val, String> {
        let unsigned = match op {
            BitOp::Shl | BitOp::Shr => self.is_unsigned(a),
            _ => self.is_unsigned(a) || self.is_unsigned(b),
        };
        let op = if unsigned && op == BitOp::Shr {
            BitOp::UShr
        } else {
            op
        };
        let v = self.b.bitwise(op, a, b)?;
        if unsigned {
            self.mark_unsigned(&v);
        }
        Ok(v)
    }

    fn program(&mut self) -> Result<(), String> {
        // Built-in limits resolve in global initializers, which `collect` compiles first.
        let uses = self.scan_builtin_uses()?;
        self.predeclare_builtin_constants(&uses)?;
        self.collect()?;
        self.predeclare(uses)?;
        let main = self
            .find_function("main", 0)
            .ok_or("no 'void main()' found")?;
        self.toks.pos = main.body;
        self.b.push_scope();
        let r = self.block();
        self.b.pop_scope();
        r?;
        self.store_stage_outputs()?;
        self.validate_user_functions()
    }

    /// Compiles every function body not reached from `main`, so unused declarations still get
    /// full semantic validation (statement legality, parameter qualifiers, ordering).
    #[optimize(size)]
    fn validate_user_functions(&mut self) -> Result<(), String> {
        let main_body = self.find_function("main", 0).map(|f| f.body);
        let functions: Vec<Function> = self
            .functions
            .iter()
            .flat_map(|(_, overloads)| overloads.iter().cloned())
            .collect();
        let saved_b = self.b.clone();
        let saved_pos = self.toks.pos;
        let saved_uses_discard = self.uses_discard;
        let saved_writes_depth = self.writes_frag_depth;
        let saved_frag_depth = self.frag_depth;
        let saved_frag_data = self.frag_data.clone();
        let saved_unsigned = self.unsigned.clone();
        let saved_aliases = self.sampler_aliases.clone();
        let saved_void_regs = self.void_regs.clone();
        let saved_cleared = self.cleared.clone();
        let saved_main_live = self.main_live;
        let saved_unroll = self.unroll_tokens_remaining;
        let saved_anon = self.anon_structs;
        let saved_sequence = self.sequence_non_const;
        let saved_depth = self.depth;
        for f in functions {
            if Some(f.body) == main_body || self.compiled_bodies.contains(&f.body) {
                continue;
            }
            self.b = saved_b.clone();
            self.toks.pos = saved_pos;
            self.uses_discard = saved_uses_discard;
            self.writes_frag_depth = saved_writes_depth;
            self.frag_depth = saved_frag_depth;
            self.frag_data = saved_frag_data.clone();
            self.unsigned = saved_unsigned.clone();
            self.sampler_aliases = saved_aliases.clone();
            self.void_regs = saved_void_regs.clone();
            self.cleared = saved_cleared.clone();
            self.main_live = saved_main_live;
            self.unroll_tokens_remaining = saved_unroll;
            self.anon_structs = saved_anon;
            self.sequence_non_const = saved_sequence;
            self.depth = saved_depth;
            let mut args = Vec::with_capacity(f.params.len());
            for param in &f.params {
                if param.sampler.is_some() {
                    args.push(Arg::Sampler(0));
                } else if param.qual == ParamQual::In {
                    let zero = if param.unsigned {
                        let z = self.b.zero(&param.ty);
                        let copy = self.b.copy(&z);
                        self.mark_unsigned(&copy);
                        copy
                    } else {
                        self.b.zero(&param.ty)
                    };
                    args.push(Arg::Value(zero));
                } else {
                    let temp = self.b.alloc(&param.ty);
                    if param.unsigned {
                        self.mark_unsigned(&temp);
                    }
                    args.push(Arg::Place(self.b.place_of(&temp)));
                }
            }
            if let Err(e) = self.inline(&f, args) {
                self.b = saved_b;
                return Err(e);
            }
        }
        self.b = saved_b;
        self.toks.pos = saved_pos;
        self.uses_discard = saved_uses_discard;
        self.writes_frag_depth = saved_writes_depth;
        self.frag_depth = saved_frag_depth;
        self.frag_data = saved_frag_data;
        self.unsigned = saved_unsigned;
        self.sampler_aliases = saved_aliases;
        self.void_regs = saved_void_regs;
        self.cleared = saved_cleared;
        self.main_live = saved_main_live;
        self.unroll_tokens_remaining = saved_unroll;
        self.anon_structs = saved_anon;
        self.sequence_non_const = saved_sequence;
        self.depth = saved_depth;
        Ok(())
    }

    fn reflection(&mut self) -> ShaderReflection {
        let attributes = self.active_attributes();
        let varyings = self.active_varyings();
        let color_outputs = self
            .color_out
            .iter()
            .filter(|out| !out.name.starts_with("gl_"))
            .map(|out| FragOutputDesc {
                name: out.name.clone(),
                location: out.location,
                ty: gl_type_of_unsigned(&out.ty, out.unsigned),
                array_len: out.array_len,
                is_array: out.is_array,
            })
            .collect();
        let uniform_structs = std::mem::take(&mut self.uniform_structs);
        let uniform_blocks = std::mem::take(&mut self.uniform_blocks);
        let link_sigs = (!uniform_structs.is_empty() || !uniform_blocks.is_empty()).then(|| {
            Box::new(LinkSignatures {
                uniform_structs,
                uniform_blocks,
            })
        });
        ShaderReflection {
            attributes,
            uniforms: std::mem::take(&mut self.uniforms),
            link_sigs,
            varyings,
            color_outputs,
            uniform_f32_count: self.uniform_f32,
            sampler_count: self.sampler_count,
            uses_discard: self.uses_discard,
            color_output_count: self.color_output_count(),
            trivial: None,
            builtin_mask: 0,
            // Recomputed from `ops` by `optimize_and_verify` and `RawShader::unoptimized`.
            needs_quad_neighbours: false,
            writes_frag_depth: self.writes_frag_depth,
            glsl_version: if self.version == Version::Essl300 {
                300
            } else {
                100
            },
            invariant_builtins: self.invariant_builtins,
            vrs_uv_slots: None,
        }
    }

    /// Marks vertex attributes that appear only in their declaration as inactive: they do not
    /// consume attribute locations or count against the link-time attribute limit.
    fn active_attributes(&mut self) -> Vec<AttribDesc> {
        let mut attributes = std::mem::take(&mut self.attribs);
        if self.stage != ShaderStage::Vertex || attributes.is_empty() {
            return attributes;
        }
        let mut counts = vec![0u32; attributes.len()];
        let mut i = 0;
        loop {
            match self.toks.tok(i) {
                Tok::Eof => break,
                Tok::Ident(s) => {
                    for (a, count) in attributes.iter().zip(counts.iter_mut()) {
                        if a.name.as_bytes() == s.as_bytes() {
                            *count += 1;
                        }
                    }
                }
                _ => {}
            }
            i += 1;
        }
        for (a, count) in attributes.iter_mut().zip(counts) {
            a.active = count > 1;
        }
        attributes
    }

    /// Marks varyings that appear only in their declaration as inactive; fragment inputs that
    /// are not statically used need no matching vertex output.
    fn active_varyings(&mut self) -> Vec<VaryingDesc> {
        if self.stage != ShaderStage::Fragment {
            let mut varyings = std::mem::take(&mut self.varyings);
            if !varyings.is_empty() {
                let mut counts = vec![0u32; varyings.len()];
                let mut i = 0;
                loop {
                    match self.toks.tok(i) {
                        Tok::Eof => break,
                        Tok::Ident(s) => {
                            for (v, count) in varyings.iter().zip(counts.iter_mut()) {
                                if v.name.as_bytes() == s.as_bytes() {
                                    *count += 1;
                                }
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                for (v, count) in varyings.iter_mut().zip(counts) {
                    v.active = count > 1;
                }
            }
            return varyings;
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
        if self.broadcast_frag_color {
            return MAX_MRT_OUTPUTS as u8;
        }
        let from_outs = self
            .color_out
            .iter()
            .map(|out| (out.location + out.width()) as u8)
            .max()
            .unwrap_or(0);
        let from_data = self
            .frag_data
            .iter()
            .map(|(i, _)| *i as u8 + 1)
            .max()
            .unwrap_or(0);
        from_outs.max(from_data).max(1)
    }

    /// Active ESSL 1.00 extensions at a source line.
    pub(super) fn active_extensions(&self, line: u32) -> ShaderExtensions {
        self.extensions.active_at(line)
    }

    pub(crate) fn find_function(&self, name: &str, params: usize) -> Option<&Function> {
        self.function_overloads(name)?
            .iter()
            .find(|f| f.params.len() == params)
    }

    pub(super) fn function_overloads(&self, name: &str) -> Option<&[Function]> {
        self.functions
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, fs)| fs.as_slice())
    }

    pub(super) fn find_sampler(&self, name: &str) -> Option<SamplerBinding> {
        self.samplers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, binding)| *binding)
    }

    /// Replaces an existing sampler binding of `name` and returns it, or pushes a new one.
    pub(super) fn set_sampler(
        &mut self,
        name: String,
        binding: SamplerBinding,
    ) -> Option<SamplerBinding> {
        if let Some((_, existing)) = self.samplers.iter_mut().find(|(n, _)| *n == name) {
            return Some(std::mem::replace(existing, binding));
        }
        self.samplers.push((name, binding));
        None
    }

    pub(super) fn remove_sampler(&mut self, name: &str) -> Option<SamplerBinding> {
        let index = self.samplers.iter().position(|(n, _)| n == name)?;
        Some(self.samplers.remove(index).1)
    }

    /// Rewrites a sampler path through active struct-parameter aliases.
    pub(super) fn resolve_sampler_alias(&self, name: &str) -> String {
        let mut name = name.to_string();
        for _ in 0..=self.sampler_aliases.len() {
            let mut changed = false;
            for (alias, target) in self.sampler_aliases.iter().rev() {
                if let Some(rest) = name.strip_prefix(alias.as_str()) {
                    if rest.is_empty() || rest.starts_with('.') || rest.starts_with('[') {
                        name = format!("{target}{rest}");
                        changed = true;
                        break;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        name
    }

    /// Binds or replaces alias `name -> target`, returning the previous target.
    pub(super) fn set_sampler_alias(&mut self, name: String, target: String) -> Option<String> {
        if let Some((_, existing)) = self.sampler_aliases.iter_mut().find(|(n, _)| *n == name) {
            return Some(std::mem::replace(existing, target));
        }
        self.sampler_aliases.push((name, target));
        None
    }

    /// Removes alias `name`, returning its target.
    pub(super) fn remove_sampler_alias(&mut self, name: &str) -> Option<String> {
        let index = self.sampler_aliases.iter().position(|(n, _)| n == name)?;
        Some(self.sampler_aliases.remove(index).1)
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
    format!(
        "{what} ({ty}) needs more than {} scalar registers",
        u16::MAX
    )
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
fn err_logical_scalar(ty: &Ty) -> String {
    format!("logical operators need scalar bools, found {ty}")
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
fn err_loop_condition_constant() -> String {
    "GLSL ES 1.00 loop conditions must compare the loop index against a constant expression".into()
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

/// Locations a vertex attribute consumes: one per matrix column, otherwise one.
pub(crate) fn attribute_locations(ty: &Ty) -> u32 {
    match ty {
        Ty::Mat { cols, .. } => u32::from(*cols),
        _ => 1,
    }
}

/// The reflection type of `ty`, reporting unsigned integer types when `unsigned` is set.
pub(crate) fn gl_type_of_unsigned(ty: &Ty, unsigned: bool) -> GlType {
    match ty {
        Ty::Vec(Kind::Float, 1) => GlType::Float,
        Ty::Vec(Kind::Float, 2) => GlType::Vec2,
        Ty::Vec(Kind::Float, 3) => GlType::Vec3,
        Ty::Vec(Kind::Float, 4) => GlType::Vec4,
        Ty::Vec(Kind::Int, 1) if unsigned => GlType::UInt,
        Ty::Vec(Kind::Int, 2) if unsigned => GlType::UVec2,
        Ty::Vec(Kind::Int, 3) if unsigned => GlType::UVec3,
        Ty::Vec(Kind::Int, 4) if unsigned => GlType::UVec4,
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
        Ty::Array { elem, .. } => gl_type_of_unsigned(elem, unsigned),
        _ => GlType::Float,
    }
}
