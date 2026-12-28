// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! GLSL sources for builtins lowered by inlining instead of Rust instruction emitters.

use super::*;
/// Prefix of every prelude function, parameter and local; user identifiers cannot use `__`.
pub(super) const PREFIX: &str = "__ks_";

const PU2: &str = "highp uint __ks_pack_unorm2x16(highp vec2 __ks_v) {\
  highp vec2 __ks_c = round(min(max(__ks_v, 0.0), 1.0) * 65535.0);\
  return uint(__ks_c.x) | (uint(__ks_c.y) << 16);}";
const PS2: &str = "highp uint __ks_pack_snorm2x16(highp vec2 __ks_v) {\
  highp vec2 __ks_c = round(min(max(__ks_v, -1.0), 1.0) * 32767.0);\
  return (uint(int(__ks_c.x)) & 0xffff) | ((uint(int(__ks_c.y)) & 0xffff) << 16);}";
const PU4: &str = "highp uint __ks_pack_unorm4x8(highp vec4 __ks_v) {\
  highp vec4 __ks_c = round(min(max(__ks_v, 0.0), 1.0) * 255.0);\
  return uint(__ks_c.x) | (uint(__ks_c.y) << 8) | (uint(__ks_c.z) << 16)\
    | (uint(__ks_c.w) << 24);}";
const PS4: &str = "highp uint __ks_pack_snorm4x8(highp vec4 __ks_v) {\
  highp vec4 __ks_c = round(min(max(__ks_v, -1.0), 1.0) * 127.0);\
  return (uint(int(__ks_c.x)) & 0xff) | ((uint(int(__ks_c.y)) & 0xff) << 8)\
    | ((uint(int(__ks_c.z)) & 0xff) << 16) | ((uint(int(__ks_c.w)) & 0xff) << 24);}";
const PH2: &str = "highp float __ks_half_encode(highp float __ks_x) {\
  highp float __ks_a = abs(__ks_x);\
  highp float __ks_s = (__ks_x < 0.0 || 1.0 / __ks_x < 0.0) ? 32768.0 : 0.0;\
  highp float __ks_e = min(max(floor(log2(__ks_a)), -14.0), 15.0);\
  highp float __ks_m = __ks_a / exp2(__ks_e) - 1.0;\
  highp float __ks_n = (__ks_e + 15.0) * 1024.0 + round(__ks_m * 1024.0);\
  highp float __ks_sub = __ks_a * 16777216.0;\
  highp float __ks_b = min(__ks_a < 6.1035156e-5 ? round(__ks_sub) : __ks_n, 31744.0);\
  return __ks_b + __ks_s;}highp uint __ks_pack_half2x16(highp vec2 __ks_v) {\
  return uint(__ks_half_encode(__ks_v.x)) | (uint(__ks_half_encode(__ks_v.y)) << 16);}";
const UNPU2: &str = "highp vec2 __ks_unpack_unorm2x16(highp uint __ks_u) {\
  return vec2(float(__ks_u & 0xffff), float(__ks_u >> 16)) / 65535.0;}";
const UNPS2: &str = "highp vec2 __ks_unpack_snorm2x16(highp uint __ks_u) {\
  highp vec2 __ks_f = vec2(float(bitfieldExtract(int(__ks_u), 0, 16)),\
    float(bitfieldExtract(int(__ks_u), 16, 16))) / 32767.0;\
  return min(max(__ks_f, -1.0), 1.0);}";
const UNPU4: &str = "highp vec4 __ks_unpack_unorm4x8(highp uint __ks_u) {\
  highp vec4 __ks_f = vec4(float(__ks_u & 0xff), float((__ks_u >> 8) & 0xff),\
    float((__ks_u >> 16) & 0xff), float(__ks_u >> 24));\
  return __ks_f / 255.0;}";
const UNPS4: &str = "highp vec4 __ks_unpack_snorm4x8(highp uint __ks_u) {\
  highp vec4 __ks_f = vec4(float(bitfieldExtract(int(__ks_u), 0, 8)),\
    float(bitfieldExtract(int(__ks_u), 8, 8)),\
    float(bitfieldExtract(int(__ks_u), 16, 8)),\
    float(bitfieldExtract(int(__ks_u), 24, 8))) / 127.0;\
  return min(max(__ks_f, -1.0), 1.0);}";
const UNPH2: &str = "highp float __ks_half_decode(highp uint __ks_h) {\
  highp uint __ks_s = (__ks_h & 0x8000) << 16; highp uint __ks_e = (__ks_h >> 10) & 0x1f;\
  highp uint __ks_m = __ks_h & 0x3ff; highp uint __ks_mh = __ks_m << 13;\
  highp uint __ks_norm = __ks_s | ((__ks_e + 112) << 23) | __ks_mh;\
  highp uint __ks_inf = __ks_s | 0x7f800000 | __ks_mh;\
  highp uint __ks_sub = __ks_s | floatBitsToUint(float(__ks_m) * uintBitsToFloat(0x33800000));\
  highp uint __ks_b = __ks_e == 0 ? __ks_sub : (__ks_e == 31 ? __ks_inf : __ks_norm);\
  return uintBitsToFloat(__ks_b);}highp vec2 __ks_unpack_half2x16(highp uint __ks_u) {\
  return vec2(__ks_half_decode(__ks_u & 0xffff), __ks_half_decode(__ks_u >> 16));}";
const REF: &str = "\
highp float __ks_refract(highp float __ks_i, highp float __ks_n, highp float __ks_eta) {\
  highp float __ks_d = dot(__ks_n, __ks_i);\
  highp float __ks_k = 1.0 - __ks_eta * __ks_eta * (1.0 - __ks_d * __ks_d);\
  return __ks_k<0.0 ? 0.0 : __ks_eta*__ks_i-(__ks_eta*__ks_d+sqrt(__ks_k))*__ks_n;}\
highp vec2 __ks_refract(highp vec2 __ks_i, highp vec2 __ks_n, highp float __ks_eta) {\
  highp float __ks_d = dot(__ks_n, __ks_i);\
  highp float __ks_k = 1.0 - __ks_eta * __ks_eta * (1.0 - __ks_d * __ks_d);\
  return __ks_k<0.0 ? vec2(0.0) : __ks_eta*__ks_i-(__ks_eta*__ks_d+sqrt(__ks_k))*__ks_n;}\
highp vec3 __ks_refract(highp vec3 __ks_i, highp vec3 __ks_n, highp float __ks_eta) {\
  highp float __ks_d = dot(__ks_n, __ks_i);\
  highp float __ks_k = 1.0 - __ks_eta * __ks_eta * (1.0 - __ks_d * __ks_d);\
  return __ks_k<0.0 ? vec3(0.0) : __ks_eta*__ks_i-(__ks_eta*__ks_d+sqrt(__ks_k))*__ks_n;}\
highp vec4 __ks_refract(highp vec4 __ks_i, highp vec4 __ks_n, highp float __ks_eta) {\
  highp float __ks_d = dot(__ks_n, __ks_i);\
  highp float __ks_k = 1.0 - __ks_eta * __ks_eta * (1.0 - __ks_d * __ks_d);\
  return __ks_k<0.0 ? vec4(0.0) : __ks_eta*__ks_i-(__ks_eta*__ks_d+sqrt(__ks_k))*__ks_n;}";
/// `(user builtin name, internal function name, argument count, GLSL source)`.
type Entry = (&'static str, &'static str, usize, &'static str);
static PRELUDE: &[Entry] = &[
    ("packUnorm2x16", "__ks_pack_unorm2x16", 1, PU2),
    ("packSnorm2x16", "__ks_pack_snorm2x16", 1, PS2),
    ("packUnorm4x8", "__ks_pack_unorm4x8", 1, PU4),
    ("packSnorm4x8", "__ks_pack_snorm4x8", 1, PS4),
    ("packHalf2x16", "__ks_pack_half2x16", 1, PH2),
    ("unpackUnorm2x16", "__ks_unpack_unorm2x16", 1, UNPU2),
    ("unpackSnorm2x16", "__ks_unpack_snorm2x16", 1, UNPS2),
    ("unpackUnorm4x8", "__ks_unpack_unorm4x8", 1, UNPU4),
    ("unpackSnorm4x8", "__ks_unpack_snorm4x8", 1, UNPS4),
    ("unpackHalf2x16", "__ks_unpack_half2x16", 1, UNPH2),
    ("refract", "__ks_refract", 3, REF),
];
pub(super) fn entry(name: &str) -> Option<&'static Entry> {
    PRELUDE.iter().find(|e| e.0 == name)
}
/// Lexes and registers `name`'s prelude functions once, appending them after the source.
#[optimize(size)]
fn ensure_prelude(c: &mut Compiler, name: &str) -> Result<(), String> {
    let &(_, internal, _, source) = entry(name).ok_or("missing prelude")?;
    if c.function_overloads(internal).is_some() {
        return Ok(());
    }
    let tokens = super::lex_sized(source, false)?;
    let start = c.toks.token_count();
    c.toks.append(tokens);
    let saved = c.toks.pos;
    c.toks.pos = start;
    c.prelude_depth += 1;
    let result = c.collect();
    c.prelude_depth -= 1;
    c.toks.pos = saved;
    result
}
impl Compiler {
    #[optimize(size)]
    pub(super) fn resolves_user_function(&self, name: &str) -> bool {
        name.starts_with(PREFIX) == self.in_prelude() && self.function_overloads(name).is_some()
    }

    #[optimize(size)]
    pub(super) fn prelude_call(&mut self, name: &str) -> Result<Val, String> {
        let &(_, internal, arity, _) = entry(name).ok_or("missing prelude")?;
        let mut args = self.value_args()?;
        if args.len() != arity {
            return Err(format!(
                "{name}() takes {arity} argument(s), found {}",
                args.len()
            ));
        }
        if name.starts_with("unpack")
            && args[0].ty.kind() == Kind::Int
            && !self.is_unsigned(&args[0])
        {
            let copy = self.b.copy(&args[0]);
            self.mark_unsigned(&copy);
            args[0] = copy;
        }
        ensure_prelude(self, name)?;
        let f = self
            .function_overloads(internal)
            .and_then(|fs| {
                fs.iter().find(|f| {
                    f.params.len() == args.len()
                        && f.params.iter().zip(&args).all(|(p, a)| p.ty == a.ty)
                })
            })
            .cloned()
            .ok_or_else(|| format!("no matching overload for '{name}'"))?;
        let call_args = args.into_iter().map(Arg::Value).collect();
        let v = self
            .inline(&f, call_args)?
            .ok_or_else(|| format!("'{name}' must return a value"))?;
        Ok(v)
    }
}
