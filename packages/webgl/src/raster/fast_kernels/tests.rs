// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::compile::*;
use super::ops::*;
use super::*;
use crate::math::Lane4;
use crate::shader::compile_and_link;
use crate::shader::ir::{GlApi, NullSampler, ShaderStage, TextureSampler};
use crate::shader::vm::{FragmentBuiltins, ShaderVm};
use crate::shader::CompiledProgram;
use crate::texture::Fast2DUnit;

fn program(vs: &str, fs: &str) -> CompiledProgram {
    compile_and_link(vs, fs, GlApi::WebGl1, &[]).expect("program links")
}

const VS_VARY: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec4 a_color;
varying vec4 v_color;
void main() { v_color = a_color; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

#[test]
fn varying_color_is_recognized_from_reflection() {
    let prog = program(
        VS_VARY,
        "precision highp float;\nvarying vec4 v_color;\nvoid main() { gl_FragColor = v_color; }",
    );
    assert_eq!(
        recognize(&prog, true),
        Some(NativeFragKernel::VaryingColor {
            slot: 0,
            has_alpha: true,
            alpha_const: 1.0
        })
    );
}

#[test]
fn masked_color_is_depth_only() {
    let prog = program(
        VS_VARY,
        "precision highp float;\nvarying vec4 v_color;\nvoid main() { gl_FragColor = v_color; }",
    );
    assert_eq!(recognize(&prog, false), Some(NativeFragKernel::DepthOnly));
}

#[test]
fn discard_and_frag_depth_are_not_native() {
    let discard = program(
        VS_VARY,
        "precision highp float;\nvarying vec4 v_color;\nvoid main() { if (v_color.a < 0.5) discard; gl_FragColor = v_color; }",
    );
    assert_eq!(recognize(&discard, false), None);
    let depth = program(
        VS_VARY,
        "#extension GL_EXT_frag_depth : enable\nprecision highp float;\nvarying vec4 v_color;\nvoid main() { gl_FragColor = v_color; gl_FragDepthEXT = 0.5; }",
    );
    assert_eq!(recognize(&depth, true), None);
}

#[test]
fn textured_modulated_is_recognized_from_the_wide_stream() {
    const VS: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec2 a_uv;
varying vec2 v_uv;
void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
    const FS: &str = r#"
precision highp float;
uniform sampler2D u_tex;
uniform vec4 u_tint;
varying vec2 v_uv;
void main() { gl_FragColor = texture2D(u_tex, v_uv) * u_tint; }
"#;
    let prog = program(VS, FS);
    assert_eq!(
        prog.fs.reflection.trivial, None,
        "modulated shader is not trivial"
    );
    assert_eq!(
        recognize(&prog, true),
        Some(NativeFragKernel::TexturedModulated {
            uv_slot: 0,
            sampler: 0,
            color: ColorMod::Uniform { offset: 0 },
        })
    );
}

const VS_VEC3: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec3 a_color;
varying vec3 v_rgb;
void main() { v_rgb = a_color; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

#[test]
fn vec3_varying_color_gets_a_constant_alpha() {
    let prog = program(
        VS_VEC3,
        "precision highp float;\nvarying vec3 v_rgb;\nvoid main() { gl_FragColor = vec4(v_rgb, 1.0); }",
    );
    assert_eq!(prog.fs.reflection.trivial, None);
    assert_eq!(
        recognize(&prog, true),
        Some(NativeFragKernel::VaryingColor {
            slot: 0,
            has_alpha: false,
            alpha_const: 1.0
        })
    );
}

#[test]
fn vec3_varying_color_evaluates_from_three_slots() {
    let prog = program(
        VS_VEC3,
        "precision highp float;\nvarying vec3 v_rgb;\nvoid main() { gl_FragColor = vec4(v_rgb, 1.0); }",
    );
    assert_eq!(
        prog.total_varying_slots, 3,
        "a vec3 varying allocates three scalar slots"
    );
    let kernel = recognize(&prog, true).expect("kernel");
    // Exactly the slots `Batch::fs_in` holds, so a fourth read would fall back to the VM.
    let inputs = [
        Lane16::splat_f32(0.25),
        Lane16::splat_f32(0.5),
        Lane16::splat_f32(0.75),
    ];
    let mut outs = [[Lane16::zero(); 4]; 1];
    let ran = kernel.eval_color(
        &inputs,
        &[],
        &NullSampler,
        Lane16::all_ones(),
        &mut outs,
        &mut [Lane16::zero(); 32],
    );
    assert!(
        ran,
        "a three-slot vec3 kernel must run instead of falling back to the VM"
    );
    assert_eq!(outs[0][0].to_array()[0], 0.25);
    assert_eq!(outs[0][1].to_array()[0], 0.5);
    assert_eq!(outs[0][2].to_array()[0], 0.75);
    assert_eq!(outs[0][3].to_array()[0], 1.0);
}

#[test]
fn vec4_varying_color_evaluates_from_four_slots() {
    let prog = program(
        VS_VARY,
        "precision highp float;\nvarying vec4 v_color;\nvoid main() { gl_FragColor = v_color; }",
    );
    let kernel = recognize(&prog, true).expect("kernel");
    let inputs = [
        Lane16::splat_f32(0.1),
        Lane16::splat_f32(0.2),
        Lane16::splat_f32(0.3),
        Lane16::splat_f32(0.4),
    ];
    let mut outs = [[Lane16::zero(); 4]; 1];
    assert!(kernel.eval_color(
        &inputs,
        &[],
        &NullSampler,
        Lane16::all_ones(),
        &mut outs,
        &mut [Lane16::zero(); 32],
    ));
    assert_eq!(
        outs[0][3].to_array()[0],
        0.4,
        "the alpha form reads the fourth slot"
    );
}

#[test]
fn plain_sample_without_reflection_falls_back_to_the_stream() {
    const VS: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec2 a_uv;
varying vec2 v_uv;
void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
    const FS: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() { gl_FragColor = texture2D(u_tex, v_uv); }
"#;
    let mut prog = program(VS, FS);
    prog.fs.reflection.trivial = None;
    assert_eq!(
        recognize(&prog, true),
        Some(NativeFragKernel::TexturedModulated {
            uv_slot: 0,
            sampler: 0,
            color: ColorMod::None,
        })
    );
}

const VS_LIT: &str = r#"
precision highp float;
attribute vec3 aPos;
attribute vec3 aNormal;
uniform mat4 uMvp;
uniform mat3 uNormalMat;
varying vec3 vNormal;
varying vec3 vWorld;
void main() {
  vNormal = uNormalMat * aNormal;
  vWorld = aPos;
  gl_Position = uMvp * vec4(aPos, 1.0);
}
"#;

const FS_LIT: &str = r#"
precision mediump float;
varying vec3 vNormal;
varying vec3 vWorld;
uniform vec3 uEye;
uniform vec3 uLightPos;
uniform vec3 uBaseColor;
uniform float uShininess;
void main() {
  vec3 N = normalize(vNormal);
  vec3 L = normalize(uLightPos - vWorld);
  vec3 V = normalize(uEye - vWorld);
  vec3 H = normalize(L + V);
  float diff = max(dot(N, L), 0.0);
  float spec = pow(max(dot(N, H), 0.0), uShininess);
  vec3 col = uBaseColor * (0.15 + 0.85 * diff) + vec3(1.0, 0.98, 0.92) * spec;
  gl_FragColor = vec4(col, 1.0);
}
"#;

/// Deterministic 2D sampler, so a differential run never depends on texture storage.
struct GradientSampler;

impl TextureSampler for GradientSampler {
    fn sample_2d(&self, _sampler: u8, u: Lane4, v: Lane4) -> [Lane4; 4] {
        let (us, vs) = (u.to_f32s(), v.to_f32s());
        let mut px = [[0.0f32; 4]; 4];
        for (l, row) in px.iter_mut().enumerate() {
            let (a, b) = (us[l], vs[l]);
            let f = |x: f32| x - x.floor();
            *row = [
                f(a * 7.0 + 0.13),
                f(b * 5.0 + 0.27),
                f(a * b * 3.0 + 0.41),
                f(a + b + 0.5),
            ];
        }
        let mut out = [Lane4::zero(); 4];
        for (ch, dst) in out.iter_mut().enumerate() {
            *dst = Lane4::from_f32s(px[0][ch], px[1][ch], px[2][ch], px[3][ch]);
        }
        out
    }

    fn sample_2d_lod(&self, s: u8, u: Lane4, v: Lane4, _lod: Lane4) -> [Lane4; 4] {
        self.sample_2d(s, u, v)
    }

    fn sample_cube(&self, s: u8, x: Lane4, y: Lane4, z: Lane4) -> [Lane4; 4] {
        self.sample_2d(s, x, y.add(z))
    }

    fn texel_fetch_2d(&self, s: u8, x: Lane4, y: Lane4, _lod: Lane4) -> [Lane4; 4] {
        self.sample_2d(s, x, y)
    }

    fn texture_size_2d(&self, _slot: u8, _lod: i32) -> (f32, f32) {
        (8.0, 8.0)
    }
}

const AQ_VS: &str = r#"
uniform mat4 viewProjection;
uniform vec3 lightWorldPos;
uniform mat4 world;
uniform mat4 viewInverse;
uniform mat4 worldInverseTranspose;
attribute vec4 position;
attribute vec3 normal;
attribute vec2 texCoord;
varying vec4 v_position;
varying vec2 v_texCoord;
varying vec3 v_normal;
varying vec3 v_surfaceToLight;
varying vec3 v_surfaceToView;
void main() {
  v_texCoord = texCoord;
  v_position = (viewProjection * world * position);
  v_normal = (worldInverseTranspose * vec4(normal, 0)).xyz;
  v_surfaceToLight = lightWorldPos - (world * position).xyz;
  v_surfaceToView = (viewInverse[3] - (world * position)).xyz;
  gl_Position = v_position;
}
"#;

const AQ_FS_NOFOG: &str = r#"
#ifdef GL_FRAGMENT_PRECISION_HIGH
  precision highp float;
#else
  precision mediump float;
#endif
uniform vec4 lightColor;
varying vec4 v_position;
varying vec2 v_texCoord;
varying vec3 v_normal;
varying vec3 v_surfaceToLight;
varying vec3 v_surfaceToView;
uniform vec4 ambient;
uniform sampler2D diffuse;
uniform vec4 specular;
uniform float shininess;
uniform float specularFactor;
vec4 lit(float l ,float h, float m) {
  return vec4(1.0,
              max(l, 0.0),
              (l > 0.0) ? pow(max(0.0, h), m) : 0.0,
              1.0);
}
void main() {
  vec4 diffuseColor = texture2D(diffuse, v_texCoord);
  vec3 normal = normalize(v_normal);
  vec3 surfaceToLight = normalize(v_surfaceToLight);
  vec3 surfaceToView = normalize(v_surfaceToView);
  vec3 halfVector = normalize(surfaceToLight + surfaceToView);
  vec4 litR = lit(dot(normal, surfaceToLight),
                    dot(normal, halfVector), shininess);
  vec4 outColor = vec4((
  lightColor * (diffuseColor * litR.y + diffuseColor * ambient +
                specular * litR.z * specularFactor)).rgb,
      diffuseColor.a);
  gl_FragColor = outColor;
}
"#;

const AQ_FS_FOG: &str = r#"
#ifdef GL_FRAGMENT_PRECISION_HIGH
  precision highp float;
#else
  precision mediump float;
#endif
uniform vec4 lightColor;
varying vec4 v_position;
varying vec2 v_texCoord;
varying vec3 v_normal;
varying vec3 v_surfaceToLight;
varying vec3 v_surfaceToView;
uniform vec4 ambient;
uniform sampler2D diffuse;
uniform vec4 specular;
uniform float shininess;
uniform float specularFactor;
uniform float fogPower;
uniform float fogMult;
uniform float fogOffset;
uniform vec4 fogColor;
vec4 lit(float l ,float h, float m) {
  return vec4(1.0,
              max(l, 0.0),
              (l > 0.0) ? pow(max(0.0, h), m) : 0.0,
              1.0);
}
void main() {
  vec4 diffuseColor = texture2D(diffuse, v_texCoord);
  vec3 normal = normalize(v_normal);
  vec3 surfaceToLight = normalize(v_surfaceToLight);
  vec3 surfaceToView = normalize(v_surfaceToView);
  vec3 halfVector = normalize(surfaceToLight + surfaceToView);
  vec4 litR = lit(dot(normal, surfaceToLight),
                    dot(normal, halfVector), shininess);
  vec4 outColor = vec4((
  lightColor * (diffuseColor * litR.y + diffuseColor * ambient +
                specular * litR.z * specularFactor)).rgb,
      diffuseColor.a);
  outColor = mix(outColor, vec4(fogColor.rgb, diffuseColor.a),
   clamp(pow((v_position.z / v_position.w), fogPower) * fogMult - fogOffset,0.0,1.0));
  gl_FragColor = outColor;
}
"#;

const THREE_VS: &str = r#"
precision highp float;
attribute vec3 position;
attribute vec3 normal;
attribute vec2 uv;
uniform mat4 modelViewMatrix;
uniform mat4 projectionMatrix;
uniform mat3 normalMatrix;
varying vec3 vNormal;
varying vec3 vViewPosition;
varying vec2 vUv;
void main() {
  vUv = uv;
  vNormal = normalize(normalMatrix * normal);
  vec4 mvPosition = modelViewMatrix * vec4(position, 1.0);
  vViewPosition = -mvPosition.xyz;
  gl_Position = projectionMatrix * mvPosition;
}
"#;

const THREE_FS: &str = r#"
precision highp float;
uniform vec3 diffuse;
uniform vec3 specular;
uniform float shininess;
uniform vec3 ambientLightColor;
uniform vec3 directionalLightColor;
uniform vec3 directionalLightDirection;
uniform sampler2D map;
varying vec3 vNormal;
varying vec3 vViewPosition;
varying vec2 vUv;
void main() {
  vec4 mapColor = texture2D(map, vUv);
  vec3 normal = normalize(vNormal);
  vec3 lightDir = normalize(-directionalLightDirection);
  float ndotl = max(dot(normal, lightDir), 0.0);
  vec3 halfDir = normalize(lightDir + normalize(vViewPosition));
  float spec = pow(max(dot(normal, halfDir), 0.0), shininess);
  vec3 outgoing = ambientLightColor * diffuse * mapColor.rgb
    + directionalLightColor * diffuse * mapColor.rgb * ndotl
    + directionalLightColor * specular * spec;
  gl_FragColor = vec4(outgoing, mapColor.a);
}
"#;

const THREE_FS_LAMBERT: &str = r#"
precision highp float;
uniform vec3 diffuse;
uniform vec3 ambientLightColor;
uniform vec3 directionalLightColor;
uniform vec3 directionalLightDirection;
uniform sampler2D map;
varying vec3 vNormal;
varying vec2 vUv;
void main() {
  vec4 mapColor = texture2D(map, vUv);
  vec3 normal = normalize(vNormal);
  vec3 lightDir = normalize(-directionalLightDirection);
  float ndotl = max(dot(normal, lightDir), 0.0);
  vec3 outgoing = ambientLightColor * diffuse * mapColor.rgb
    + directionalLightColor * diffuse * mapColor.rgb * ndotl;
  gl_FragColor = vec4(outgoing, mapColor.a);
}
"#;

/// xorshift32, so every differential run uses the same inputs.
struct Rng(u32);

impl Rng {
    fn f32(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        (self.0 >> 8) as f32 / 16_777_216.0 * 4.0 - 2.0
    }
}

fn builtins() -> FragmentBuiltins {
    let z = Lane16::zero();
    FragmentBuiltins {
        frag_coord_x: z,
        frag_coord_y: z,
        frag_coord_z: z,
        frag_coord_w: z,
        front_facing: z,
        point_coord_x: z,
        point_coord_y: z,
    }
}

/// Fills every fragment uniform with a plausible value; `shininess`/`fogPower` stay positive.
fn uniforms_for(prog: &CompiledProgram, rng: &mut Rng) -> Vec<f32> {
    let mut u = vec![0.0f32; prog.fs_uniform_f32s as usize];
    for d in &prog.uniforms {
        let Some(off) = d.fs_offset else { continue };
        if d.ty.is_sampler() {
            continue;
        }
        let per = d.ty.scalar_count();
        let elems = d.array_len.max(1) as usize;
        let stride = if d.array_stride == 0 {
            per
        } else {
            d.array_stride as usize
        };
        for e in 0..elems {
            for k in 0..per {
                let v = match d.name.as_str() {
                    "uShininess" | "shininess" => 8.0 + rng.f32().abs(),
                    "specularFactor" | "fogMult" => rng.f32().abs(),
                    "fogPower" => 1.0 + rng.f32().abs(),
                    "fogOffset" => rng.f32() * 0.25,
                    "gaussianWeights" => rng.f32().abs() + 0.01,
                    _ => rng.f32() * 0.5 + 0.5,
                };
                if let Some(slot) = u.get_mut(off as usize + e * stride + k) {
                    *slot = v;
                }
            }
        }
    }
    u
}

fn inputs_for(prog: &CompiledProgram, rng: &mut Rng) -> Vec<Lane16> {
    (0..prog.total_varying_slots as usize)
        .map(|i| {
            let mut lanes = [0.0f32; 16];
            for (l, lane) in lanes.iter_mut().enumerate() {
                // Every fourth lane is zero, which exercises zero-length normals.
                *lane = if (i + l) % 4 == 0 { 0.0 } else { rng.f32() };
            }
            Lane16::from_array(lanes)
        })
        .collect()
}

/// Bit pattern of every lane, so a differential assertion can demand exact equality.
fn bits(v: Lane16) -> [u32; 16] {
    v.to_array().map(f32::to_bits)
}

/// A 256x256 POT RGBA8 texture with a non-repeating pattern, so REPEAT and CLAMP differ.
fn blur_texture() -> crate::texture::Texture {
    use crate::texture::{TexDataType, TexFormat, Texture, TextureTarget, UnpackParams};
    let mut bytes = Vec::with_capacity(256 * 256 * 4);
    for y in 0..256u32 {
        for x in 0..256u32 {
            bytes.extend_from_slice(&[
                (x * 7 + y * 13) as u8,
                (x * 29 + y * 3) as u8,
                (x ^ (y * 5)) as u8,
                255,
            ]);
        }
    }
    let mut tex = Texture::new(TextureTarget::Tex2D);
    tex.upload_2d(
        0,
        0,
        256,
        256,
        TexFormat::Rgba8,
        TexDataType::UnsignedByte,
        Some(&bytes),
        UnpackParams::default(),
    )
    .expect("upload");
    tex
}

/// The same bound units with the resolved-unit fast path turned off, so a tape test can
/// compare direct accumulation against the scratch-array path bit for bit. Also counts
/// resolutions, which proves a tap run resolves its unit once instead of once per tap.
struct Probe<'a> {
    inner: &'a crate::texture::BoundSamplers<'a>,
    resolves: core::cell::Cell<u32>,
    disable: bool,
}

impl<'a> Probe<'a> {
    fn new(inner: &'a crate::texture::BoundSamplers<'a>, disable: bool) -> Self {
        Self {
            inner,
            resolves: core::cell::Cell::new(0),
            disable,
        }
    }
}

impl TextureSampler for Probe<'_> {
    fn fast_2d_unit(&self, sampler: u8) -> Option<Fast2DUnit<'_>> {
        self.resolves.set(self.resolves.get() + 1);
        if self.disable {
            None
        } else {
            self.inner.fast_2d_unit(sampler)
        }
    }

    fn sample_2d_16(
        &self,
        sampler: u8,
        u: &Lane16,
        v: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.inner.sample_2d_16(sampler, u, v, active, out);
    }

    fn sample_2d(&self, sampler: u8, u: Lane4, v: Lane4) -> [Lane4; 4] {
        self.inner.sample_2d(sampler, u, v)
    }

    fn sample_2d_lod(&self, sampler: u8, u: Lane4, v: Lane4, lod: Lane4) -> [Lane4; 4] {
        self.inner.sample_2d_lod(sampler, u, v, lod)
    }

    fn sample_cube(&self, sampler: u8, x: Lane4, y: Lane4, z: Lane4) -> [Lane4; 4] {
        self.inner.sample_cube(sampler, x, y, z)
    }

    fn texel_fetch_2d(&self, sampler: u8, x: Lane4, y: Lane4, lod: Lane4) -> [Lane4; 4] {
        self.inner.texel_fetch_2d(sampler, x, y, lod)
    }

    fn texture_size_2d(&self, sampler: u8, lod: i32) -> (f32, f32) {
        self.inner.texture_size_2d(sampler, lod)
    }
}

/// Nine-tap blur tapes accumulate through the resolved unit for `REPEAT` and
/// `CLAMP_TO_EDGE`, and stay bit-identical to the scratch-array path.
#[test]
fn blur9_taps_use_the_resolved_unit_and_match_the_scratch_path() {
    use crate::texture::{resolve_fast_2d, BoundSamplers, SamplerState, WrapMode};
    const FS: &str = r#"
precision mediump float;
uniform sampler2D uTex;
uniform vec2 uTexel;
varying vec2 v_uv;
void main() {
  vec4 s = texture2D(uTex, v_uv) * 0.2;
  s += texture2D(uTex, v_uv + vec2(uTexel.x, 0.0)) * 0.1;
  s += texture2D(uTex, v_uv - vec2(uTexel.x, 0.0)) * 0.1;
  s += texture2D(uTex, v_uv + vec2(0.0, uTexel.y)) * 0.1;
  s += texture2D(uTex, v_uv - vec2(0.0, uTexel.y)) * 0.1;
  s += texture2D(uTex, v_uv + uTexel) * 0.1;
  s += texture2D(uTex, v_uv - uTexel) * 0.1;
  s += texture2D(uTex, v_uv + vec2(uTexel.x, -uTexel.y)) * 0.1;
  s += texture2D(uTex, v_uv + vec2(-uTexel.x, uTexel.y)) * 0.1;
  gl_FragColor = vec4(s.rgb, 1.0);
}
"#;
    let prog = program(VS_UV, FS);
    let kernel = recognize(&prog, true).expect("blur9 is a native kernel");
    let NativeFragKernel::Micro(tape) = kernel else {
        unreachable!("blur9 is a micro tape")
    };
    let ops = &tape.ops[..tape.len as usize];
    let taps = ops
        .iter()
        .filter(|op| matches!(op.kind() & 0x1f, K_SAMPLE2D_MULS | K_SAMPLE2D_MADD))
        .count();
    assert_eq!(taps, 9, "blur9 fuses every tap");
    let packed = ops.iter().filter(|op| op.kind() & 0x80 != 0).count();
    assert_eq!(packed, 8, "eight offset taps ride the packed-UV path");
    assert_eq!(taps - packed, 1, "the base tap has no offset to pack");

    let tex = blur_texture();
    let mut rng = Rng(0x51ed_270b);
    let mut vm = ShaderVm::new();
    for wrap in [WrapMode::Repeat, WrapMode::ClampToEdge] {
        let state = SamplerState {
            wrap_s: wrap,
            wrap_t: wrap,
            ..SamplerState::default()
        };
        assert!(
            resolve_fast_2d(&tex, &state).is_some(),
            "{wrap:?} must resolve to a fast POT unit"
        );
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, state));
        let fast = Probe::new(&bound, false);
        let plain = Probe::new(&bound, true);
        for _ in 0..24 {
            let uniforms = uniforms_for(&prog, &mut rng);
            let inputs = inputs_for(&prog, &mut rng);
            let active = Lane16::all_ones();
            let mut fast_out = [[Lane16::zero(); 4]; 1];
            let mut slow_out = [[Lane16::zero(); 4]; 1];
            let before = fast.resolves.get();
            assert!(kernel.eval_color(
                &inputs,
                &uniforms,
                &fast,
                active,
                &mut fast_out,
                &mut [Lane16::zero(); 32],
            ));
            assert_eq!(
                fast.resolves.get() - before,
                1,
                "{wrap:?} resolves one unit per tap run, not one per tap"
            );
            let slow_before = plain.resolves.get();
            assert!(kernel.eval_color(
                &inputs,
                &uniforms,
                &plain,
                active,
                &mut slow_out,
                &mut [Lane16::zero(); 32],
            ));
            assert_eq!(
                plain.resolves.get() - slow_before,
                1,
                "the control asks once per run and is told no"
            );
            for ch in 0..4 {
                assert_eq!(
                    bits(fast_out[0][ch]),
                    bits(slow_out[0][ch]),
                    "{wrap:?} channel {ch} differs from the scratch path"
                );
            }
            // The VM resolves each quad on its own, so it is the independent reference.
            vm.init_draw(&prog.fs, &uniforms, &bound);
            let mut vm_out = [[Lane16::zero(); 4]; 1];
            vm.exec_fragment(
                &prog.fs,
                &uniforms,
                &bound,
                &builtins(),
                &inputs,
                active,
                &mut vm_out,
            );
            for ch in 0..3 {
                assert_eq!(
                    bits(fast_out[0][ch]),
                    bits(vm_out[0][ch]),
                    "{wrap:?} channel {ch} differs from the VM"
                );
            }
        }
    }
}

/// Runs the native kernel and the VM on one batch and compares every output bit.
fn parity(vs: &str, fs: &str, rounds: u32) -> NativeFragKernel {
    let prog = program(vs, fs);
    parity_compiled(&prog, rounds)
}

fn parity_compiled(prog: &CompiledProgram, rounds: u32) -> NativeFragKernel {
    let kernel = parity_any_compiled(prog, rounds);
    assert!(
        matches!(kernel, NativeFragKernel::Micro(_)),
        "expected a micro tape"
    );
    kernel
}

/// Runs the native kernel and the VM on one batch and compares every output bit.
fn parity_any_compiled(prog: &CompiledProgram, rounds: u32) -> NativeFragKernel {
    let kernel = recognize(prog, true).expect("recognized");
    check_kernel_parity(prog, &kernel, rounds);
    kernel
}

fn check_kernel_parity(prog: &CompiledProgram, kernel: &NativeFragKernel, rounds: u32) {
    let sampler = GradientSampler;
    let mut rng = Rng(0x9e37_79b9);
    let mut vm = ShaderVm::new();
    let zero_quads = [Lane4::zero(); 4];
    let aux = TapeAux {
        frag_x: &zero_quads,
        frag_y: &zero_quads,
        deriv_scale: 1.0,
    };
    for _ in 0..rounds {
        let uniforms = uniforms_for(prog, &mut rng);
        let inputs = inputs_for(prog, &mut rng);
        vm.init_draw(&prog.fs, &uniforms, &sampler);
        let mut vm_out = [[Lane16::zero(); 4]; 1];
        let active = Lane16::all_ones();
        vm.exec_fragment(
            &prog.fs,
            &uniforms,
            &sampler,
            &builtins(),
            &inputs,
            active,
            &mut vm_out,
        );
        let mut native_out = [[Lane16::zero(); 4]; 1];
        assert!(kernel.eval_color_ctx(
            &inputs,
            &uniforms,
            &sampler,
            active,
            &mut native_out,
            &mut [Lane16::zero(); 32],
            Some(&aux),
        ));
        for ch in 0..4 {
            assert_eq!(
                bits(native_out[0][ch]),
                bits(vm_out[0][ch]),
                "channel {ch} differs from the VM"
            );
        }
    }
}

#[test]
fn micro_tape_tracks_temp_bounds() {
    let lit = recognize(&program(VS_LIT, FS_LIT), true).expect("lit");
    let NativeFragKernel::Micro(lit) = lit else {
        unreachable!()
    };
    assert!(
        lit.num_temps <= 16,
        "lit_sphere_3d num_temps={}",
        lit.num_temps
    );
    let fog = recognize(&program(AQ_VS, AQ_FS_FOG), true).expect("fog");
    let NativeFragKernel::Micro(fog) = fog else {
        unreachable!()
    };
    assert!(
        fog.num_temps <= 16,
        "diffuse_fog num_temps={}",
        fog.num_temps
    );
}

#[test]
fn micro_tape_stays_compact() {
    let size = core::mem::size_of::<NativeFragKernel>();
    println!("size_of::<NativeFragKernel>() = {size}");
    // 109 five-byte micro-ops plus the constant window, UV deltas and output operands.
    assert!(size <= 720, "kernel is {size} bytes");
}

#[test]
fn lit_sphere_is_a_micro_tape_and_matches_the_vm() {
    let kernel = parity(VS_LIT, FS_LIT, 64);
    let NativeFragKernel::Micro(tape) = kernel else {
        unreachable!()
    };
    assert!(!tape.has_fused(), "lit_sphere has no fused sample ops");
}

#[test]
fn aquarium_diffuse_is_a_micro_tape_and_matches_the_vm() {
    parity(AQ_VS, AQ_FS_NOFOG, 64);
    parity(AQ_VS, AQ_FS_FOG, 64);
}

#[test]
fn threejs_lambert_and_blinn_phong_are_micro_tapes() {
    parity(THREE_VS, THREE_FS_LAMBERT, 64);
    parity(THREE_VS, THREE_FS, 64);
}

#[test]
fn sqrt_and_length_are_micro_tapes_and_match_the_vm() {
    const FS_LEN: &str = r#"
precision highp float;
varying vec3 vNormal;
varying vec3 vWorld;
void main() {
  vec3 n = normalize(vNormal);
  float d = max(dot(n, vec3(0.0, 0.0, 1.0)), 0.0);
  gl_FragColor = vec4(n * d, length(vWorld));
}
"#;
    parity(VS_LIT, FS_LEN, 64);
}

#[test]
fn a_specialized_fog_stage_still_matches_the_vm() {
    // `specialize_uniforms` folds a known uniform branch into literals; the tape must
    // recognize and reproduce the folded stage as well as the raw one.
    let vs = crate::shader::glsl::compile_stage(AQ_VS, ShaderStage::Vertex, GlApi::WebGl1)
        .expect("vs compiles");
    let fs = crate::shader::glsl::compile_stage(AQ_FS_FOG, ShaderStage::Fragment, GlApi::WebGl1)
        .expect("fs compiles");
    let linked = crate::shader::link::link_raw(vs, fs, &[]).expect("links");
    let shininess = linked
        .uniforms
        .iter()
        .find(|u| u.name == "shininess")
        .and_then(|u| u.fs_offset)
        .expect("shininess offset");
    let specialized =
        crate::shader::opt::specialize_uniforms(&linked.fs, &[(u32::from(shininess), 24.0)])
            .expect("specializes");
    let prog = CompiledProgram {
        fs: specialized,
        vs: crate::shader::opt::optimize_and_verify(linked.vs).expect("vs optimizes"),
        attributes: linked.attributes,
        uniforms: linked.uniforms,
        varyings: linked.varyings,
        total_varying_slots: linked.total_varying_slots,
        vs_uniform_f32s: linked.vs_uniform_f32s,
        fs_uniform_f32s: linked.fs_uniform_f32s,
        flat_varying_mask: linked.flat_varying_mask,
    };
    let kernel = recognize(&prog, true).expect("specialized stage is recognized");
    assert!(matches!(kernel, NativeFragKernel::Micro(_)));
    let sampler = GradientSampler;
    let mut rng = Rng(0x5bd1_e995);
    let mut vm = ShaderVm::new();
    for _ in 0..32 {
        let uniforms = uniforms_for(&prog, &mut rng);
        let inputs = inputs_for(&prog, &mut rng);
        vm.init_draw(&prog.fs, &uniforms, &sampler);
        let active = Lane16::all_ones();
        let mut vm_out = [[Lane16::zero(); 4]; 1];
        vm.exec_fragment(
            &prog.fs,
            &uniforms,
            &sampler,
            &builtins(),
            &inputs,
            active,
            &mut vm_out,
        );
        let mut native_out = [[Lane16::zero(); 4]; 1];
        assert!(kernel.eval_color(
            &inputs,
            &uniforms,
            &sampler,
            active,
            &mut native_out,
            &mut [Lane16::zero(); 32],
        ));
        for ch in 0..4 {
            assert_eq!(bits(native_out[0][ch]), bits(vm_out[0][ch]), "channel {ch}");
        }
    }
}

#[test]
fn specialized_aquarium_diffuse_fog_is_a_micro_tape_and_matches_the_vm() {
    let vs = crate::shader::glsl::compile_stage(AQ_VS, ShaderStage::Vertex, GlApi::WebGl1)
        .expect("vs compiles");
    let fs = crate::shader::glsl::compile_stage(AQ_FS_FOG, ShaderStage::Fragment, GlApi::WebGl1)
        .expect("fs compiles");
    let linked = crate::shader::link::link_raw(vs, fs, &[]).expect("links");
    let slot = |name: &str| {
        linked
            .uniforms
            .iter()
            .find(|u| u.name == name)
            .and_then(|u| u.fs_offset)
            .expect(name)
    };
    let (shininess, fog_power) = (slot("shininess"), slot("fogPower"));
    let specialized = crate::shader::opt::specialize_uniforms(
        &linked.fs,
        &[(u32::from(shininess), 50.0), (u32::from(fog_power), 14.5)],
    )
    .expect("specializes");
    let prog = CompiledProgram {
        fs: specialized,
        vs: crate::shader::opt::optimize_and_verify(linked.vs).expect("vs optimizes"),
        attributes: linked.attributes,
        uniforms: linked.uniforms,
        varyings: linked.varyings,
        total_varying_slots: linked.total_varying_slots,
        vs_uniform_f32s: linked.vs_uniform_f32s,
        fs_uniform_f32s: linked.fs_uniform_f32s,
        flat_varying_mask: linked.flat_varying_mask,
    };
    let kernel = parity_compiled(&prog, 64);
    let NativeFragKernel::Micro(tape) = kernel else {
        unreachable!()
    };
    assert!(
        usize::from(tape.len) <= MAX_TAPE_OPS,
        "tape length fits the op cap"
    );
}

#[test]
fn matcap_style_normal_mapped_tex2d_matches_the_vm() {
    const FS_MATCAP: &str = r#"
precision highp float;
uniform sampler2D u_matcap;
varying vec3 vNormal;
void main() {
  vec3 vn = normalize(vNormal);
  vec2 uv = vec2(vn.x, -vn.y) * 0.49 + vec2(0.5);
  gl_FragColor = texture2D(u_matcap, uv);
}
"#;
    let prog = program(VS_LIT, FS_MATCAP);
    assert_eq!(
        recognize(&prog, true),
        Some(NativeFragKernel::NormalMappedTex2D {
            normal_slot: 0,
            uv_scale: [0.49, 0.49],
            uv_bias: [0.5, 0.5],
            neg: [false, true],
            fused: true,
            sampler: 0,
            color: ColorMod::None,
        })
    );
    parity_any_compiled(&prog, 64);

    const FS_PLAIN: &str = r#"
precision highp float;
uniform sampler2D u_matcap;
varying vec3 vNormal;
void main() {
  vec2 uv = normalize(vNormal).xy * 0.5 + 0.5;
  gl_FragColor = texture2D(u_matcap, uv);
}
"#;
    let plain = program(VS_LIT, FS_PLAIN);
    assert_eq!(
        recognize(&plain, true),
        Some(NativeFragKernel::NormalMappedTex2D {
            normal_slot: 0,
            uv_scale: [0.5, 0.5],
            uv_bias: [0.5, 0.5],
            neg: [false, false],
            fused: false,
            sampler: 0,
            color: ColorMod::None,
        })
    );
    parity_any_compiled(&plain, 64);

    const FS_TINT: &str = r#"
precision highp float;
uniform sampler2D u_matcap;
uniform vec4 u_tint;
varying vec3 vNormal;
void main() {
  vec2 uv = normalize(vNormal).xy * vec2(0.5, -0.5) + vec2(0.5, 0.5);
  gl_FragColor = texture2D(u_matcap, uv) * u_tint;
}
"#;
    let tint = program(VS_LIT, FS_TINT);
    assert_eq!(
        recognize(&tint, true),
        Some(NativeFragKernel::NormalMappedTex2D {
            normal_slot: 0,
            uv_scale: [0.5, -0.5],
            uv_bias: [0.5, 0.5],
            neg: [false, false],
            fused: true,
            sampler: 0,
            color: ColorMod::Uniform { offset: 0 },
        })
    );
    parity_any_compiled(&tint, 64);
}

#[test]
fn textured_tape_with_a_pre_sample_temp_matches_the_vm() {
    const VS: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec3 a_normal;
attribute vec2 a_uv;
varying vec3 v_normal;
varying vec2 v_uv;
void main() {
  v_normal = a_normal;
  v_uv = a_uv;
  gl_Position = vec4(a_pos, 0.0, 1.0);
}
"#;
    const FS: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec3 v_normal;
varying vec2 v_uv;
void main() {
  vec3 n = normalize(v_normal);
  vec4 t = texture2D(u_tex, v_uv);
  gl_FragColor = t + vec4(n, 1.0);
}
"#;
    parity(VS, FS, 64);
}

#[test]
fn eval_color_discard_leaves_non_discard_kernels_unchanged() {
    let prog = program(VS_LIT, FS_LIT);
    let kernel = recognize(&prog, true).expect("recognized");
    assert!(!kernel.uses_discard());
    let sampler = GradientSampler;
    let mut rng = Rng(0x1234_5678);
    let uniforms = uniforms_for(&prog, &mut rng);
    let inputs = inputs_for(&prog, &mut rng);
    let active = Lane16::all_ones();
    let mut plain = [[Lane16::zero(); 4]; 1];
    let mut with_mask = [[Lane16::zero(); 4]; 1];
    assert!(kernel.eval_color(
        &inputs,
        &uniforms,
        &sampler,
        active,
        &mut plain,
        &mut [Lane16::zero(); 32],
    ));
    let mut discard_mask = 0xFFFF;
    assert!(kernel.eval_color_discard(
        &inputs,
        &uniforms,
        &sampler,
        active,
        &mut with_mask,
        &mut discard_mask,
        &mut [Lane16::zero(); 32],
    ));
    assert_eq!(discard_mask, 0);
    for ch in 0..4 {
        assert_eq!(bits(plain[0][ch]), bits(with_mask[0][ch]));
    }
}

const VS_CLIP: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec3 a_normal;
attribute vec3 a_local;
varying vec3 v_normal;
varying vec3 v_local;
void main() {
  v_normal = a_normal;
  v_local = a_local;
  gl_Position = vec4(a_pos, 0.0, 1.0);
}
"#;

const FS_CLIP_CAP: &str = r#"
precision highp float;
varying vec3 v_normal;
varying vec3 v_local;
uniform float u_clip;
uniform float u_cap;
void main() {
  if (u_cap < 0.5 && v_local.y > u_clip) discard;
  vec3 n = normalize(v_normal);
  float diff = max(dot(n, vec3(-0.4, 0.8, 1.0)), 0.0);
  gl_FragColor = vec4(n * diff, 1.0);
}
"#;

const FS_CLIP_CMP: &str = r#"
precision highp float;
varying vec3 v_normal;
varying vec3 v_local;
uniform float u_clip;
void main() {
  if (v_local.y > u_clip) discard;
  vec3 n = normalize(v_normal);
  float diff = max(dot(n, vec3(-0.4, 0.8, 1.0)), 0.0);
  gl_FragColor = vec4(n * diff, 1.0);
}
"#;

fn mask_from_bits(bits: u16) -> Lane16 {
    Lane16(core::array::from_fn(|q| {
        Lane4::from_bits(core::array::from_fn(|l| {
            if bits & (1 << (q * 4 + l)) != 0 {
                u32::MAX
            } else {
                0
            }
        }))
    }))
}

fn discard_parity(prog: &CompiledProgram, cap: Option<f32>, rounds: u32) {
    assert_eq!(
        recognize(prog, true),
        None,
        "default recognize must reject discard"
    );
    assert_eq!(
        recognize_opts(prog, false, true),
        None,
        "a masked-color discard shader must stay on the VM"
    );
    let kernel = recognize_opts(prog, true, true).expect("discard kernel recognized");
    assert!(
        matches!(kernel, NativeFragKernel::Micro(_)),
        "expected a micro tape"
    );
    assert!(kernel.uses_discard());
    let cap_offset = prog
        .uniforms
        .iter()
        .find(|u| u.name == "u_cap")
        .and_then(|u| u.fs_offset)
        .map(|o| o as usize);
    let sampler = GradientSampler;
    let mut rng = Rng(0x6a09_e667);
    let mut vm = ShaderVm::new();
    for round in 0..rounds {
        let mut uniforms = uniforms_for(prog, &mut rng);
        if let (Some(off), Some(value)) = (cap_offset, cap) {
            uniforms[off] = value;
        }
        let inputs = inputs_for(prog, &mut rng);
        let active = if round % 3 == 0 {
            mask_from_bits(0x3653)
        } else {
            Lane16::all_ones()
        };
        vm.init_draw(&prog.fs, &uniforms, &sampler);
        let mut vm_out = [[Lane16::zero(); 4]; 1];
        let alive = vm.exec_fragment(
            &prog.fs,
            &uniforms,
            &sampler,
            &builtins(),
            &inputs,
            active,
            &mut vm_out,
        );
        let mut native_out = [[Lane16::zero(); 4]; 1];
        let mut discard_mask = 0u16;
        assert!(kernel.eval_color_discard(
            &inputs,
            &uniforms,
            &sampler,
            active,
            &mut native_out,
            &mut discard_mask,
            &mut [Lane16::zero(); 32],
        ));
        let mut ignored = [[Lane16::zero(); 4]; 1];
        assert!(
            !kernel.eval_color(
                &inputs,
                &uniforms,
                &sampler,
                active,
                &mut ignored,
                &mut [Lane16::zero(); 32],
            ),
            "eval_color must not drop discards"
        );
        let active_bits = lane16_bits(active);
        let want_discard = active_bits & !lane16_bits(alive);
        assert_eq!(
            discard_mask, want_discard,
            "discard mask differs from the VM"
        );
        let native = [
            bits(native_out[0][0]),
            bits(native_out[0][1]),
            bits(native_out[0][2]),
            bits(native_out[0][3]),
        ];
        let expected = [
            bits(vm_out[0][0]),
            bits(vm_out[0][1]),
            bits(vm_out[0][2]),
            bits(vm_out[0][3]),
        ];
        for ch in 0..4 {
            for lane in 0..16 {
                let survivor = active_bits & (1 << lane) != 0 && discard_mask & (1 << lane) == 0;
                if survivor {
                    assert_eq!(
                        native[ch][lane], expected[ch][lane],
                        "channel {ch} lane {lane} differs from the VM"
                    );
                }
            }
        }
    }
}

#[test]
fn clipping_style_discard_matches_the_vm() {
    let prog = program(VS_CLIP, FS_CLIP_CAP);
    discard_parity(&prog, Some(0.0), 64);
    discard_parity(&prog, Some(1.0), 16);
}

#[test]
fn if_cmp_discard_matches_the_vm() {
    let prog = program(VS_CLIP, FS_CLIP_CMP);
    discard_parity(&prog, None, 64);
}

/// A batch's color must not depend on which other lanes in it are covered, because the
/// rasterizer writes only the active lanes of each batch.
#[test]
fn micro_tape_color_is_independent_of_the_active_mask() {
    let prog = program(AQ_VS, AQ_FS_FOG);
    let kernel = recognize(&prog, true).expect("recognized");
    let sampler = GradientSampler;
    let mut rng = Rng(0x1234_5678);
    let uniforms = uniforms_for(&prog, &mut rng);
    let inputs = inputs_for(&prog, &mut rng);
    let partial = Lane16::from_array([
        -1.0, -1.0, 0.0, 0.0, -1.0, 0.0, -1.0, 0.0, 0.0, -1.0, -1.0, 0.0, -1.0, -1.0, 0.0, 0.0,
    ]);
    let mut whole = [[Lane16::zero(); 4]; 1];
    assert!(kernel.eval_color(
        &inputs,
        &uniforms,
        &sampler,
        Lane16::all_ones(),
        &mut whole,
        &mut [Lane16::zero(); 32],
    ));
    let mut part = [[Lane16::zero(); 4]; 1];
    assert!(kernel.eval_color(
        &inputs,
        &uniforms,
        &sampler,
        partial,
        &mut part,
        &mut [Lane16::zero(); 32],
    ));
    for ch in 0..4 {
        assert_eq!(bits(whole[0][ch]), bits(part[0][ch]), "channel {ch}");
    }
}

const VS_UV: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec2 a_uv;
varying vec2 v_uv;
void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

const VS_FULLSCREEN: &str = r#"
precision highp float;
attribute vec2 aPos;
varying vec2 vUv;
void main() {
  vUv = aPos * 0.5 + 0.5;
  gl_Position = vec4(aPos, 0.0, 1.0);
}
"#;

const FS_BLUR9: &str = r#"precision mediump float;
varying vec2 vUv;
uniform sampler2D uTex;
uniform vec2 uTexel;
void main() {
  vec4 s = texture2D(uTex, vUv) * 0.2;
  s += texture2D(uTex, vUv + vec2(uTexel.x, 0.0)) * 0.1;
  s += texture2D(uTex, vUv - vec2(uTexel.x, 0.0)) * 0.1;
  s += texture2D(uTex, vUv + vec2(0.0, uTexel.y)) * 0.1;
  s += texture2D(uTex, vUv - vec2(0.0, uTexel.y)) * 0.1;
  s += texture2D(uTex, vUv + uTexel) * 0.1;
  s += texture2D(uTex, vUv - uTexel) * 0.1;
  s += texture2D(uTex, vUv + vec2(uTexel.x, -uTexel.y)) * 0.1;
  s += texture2D(uTex, vUv + vec2(-uTexel.x, uTexel.y)) * 0.1;
  gl_FragColor = vec4(s.rgb, 1.0);
}
"#;

#[test]
fn multi_tap_blur9_is_a_micro_tape_and_matches_the_vm() {
    let prog = program(VS_FULLSCREEN, FS_BLUR9);
    let kernel = parity_compiled(&prog, 64);
    let NativeFragKernel::Micro(tape) = kernel else {
        unreachable!()
    };
    assert_eq!(
        tape.len, 9,
        "nine-tap blur absorbs all UV offsets into nine sample ops"
    );
    assert!(tape.num_temps <= 16);
    assert!(usize::from(tape.num_temps) <= MAX_TEMPS - 4);
    assert!(tape.needs_scratch(), "fused taps reserve the scratch lanes");
    assert!(tape.has_fused());
    let ops = &tape.ops[..tape.len as usize];
    let fused_muls = ops
        .iter()
        .filter(|op| op.kind() & 0x1f == K_SAMPLE2D_MULS)
        .count();
    let fused_madd = ops
        .iter()
        .filter(|op| op.kind() & 0x1f == K_SAMPLE2D_MADD)
        .count();
    assert_eq!(
        (fused_muls, fused_madd),
        (1, 8),
        "one mul tap and eight madd taps fuse"
    );
    let uv_path = ops.iter().filter(|op| op.kind() & 0x80 != 0).count();
    assert_eq!(
        uv_path, 8,
        "the eight shifted taps take the shifted-sample path"
    );
    assert_eq!(
        tape.uv_deltas[..2].iter().filter(|&&d| d != 0).count(),
        2,
        "the two texel offsets share one delta entry each"
    );
}

const BLUR_FS_WEBGL: &str = r#"precision mediump float;
varying vec2 vUv;
uniform sampler2D uTex;
uniform vec2 uOff1;
uniform vec2 uOff2;
uniform vec2 uOff3;
uniform vec2 uOff4;
void main() {
  vec4 s = texture2D(uTex, vUv) * 0.2042;
  s += texture2D(uTex, vUv + uOff1) * 0.1802;
  s += texture2D(uTex, vUv - uOff1) * 0.1802;
  s += texture2D(uTex, vUv + uOff2) * 0.1238;
  s += texture2D(uTex, vUv - uOff2) * 0.1238;
  s += texture2D(uTex, vUv + uOff3) * 0.0663;
  s += texture2D(uTex, vUv - uOff3) * 0.0663;
  s += texture2D(uTex, vUv + uOff4) * 0.0276;
  s += texture2D(uTex, vUv - uOff4) * 0.0276;
  gl_FragColor = vec4(s.rgb, 1.0);
}
"#;

#[test]
fn webgl_blur9_case_is_a_micro_tape_and_matches_the_vm() {
    let prog = program(VS_FULLSCREEN, BLUR_FS_WEBGL);
    let kernel = parity_compiled(&prog, 64);
    let NativeFragKernel::Micro(tape) = kernel else {
        unreachable!()
    };
    let ops = &tape.ops[..tape.len as usize];
    assert_eq!(
        tape.len, 9,
        "all eight shifted taps fuse into the nine sample ops"
    );
    assert!(tape.needs_scratch());
    assert!(tape.has_fused());
    assert!(usize::from(tape.num_temps) <= MAX_TEMPS - 4);
    let fused_muls = ops
        .iter()
        .filter(|op| op.kind() & 0x1f == K_SAMPLE2D_MULS)
        .count();
    let fused_madd = ops
        .iter()
        .filter(|op| op.kind() & 0x1f == K_SAMPLE2D_MADD)
        .count();
    assert_eq!(
        (fused_muls, fused_madd),
        (1, 8),
        "one mul tap and eight madd taps fuse"
    );
    let uv_path = ops.iter().filter(|op| op.kind() & 0x80 != 0).count();
    assert_eq!(
        uv_path, 8,
        "the eight shifted taps take the shifted-sample path"
    );
    assert_eq!(tape.uv_delta_count, 8, "all eight scalar UV offsets fit");
}

#[test]
fn scalar_offset_preserves_negative_zero_and_signs() {
    let mut scalar = [0.0f32; MAX_UV_DELTAS];
    scalar[0] = -0.0;
    scalar[1] = 2.0;
    let base = Lane16::splat_f32(-0.0);
    let out = apply_scalar_offset(base, 0, &scalar);
    assert_eq!(
        bits(out),
        bits(base),
        "no-delta must not turn -0.0 into +0.0"
    );
    let plus = apply_scalar_offset(Lane16::splat_f32(1.0), 1, &scalar);
    let minus = apply_scalar_offset(Lane16::splat_f32(1.0), 1 | 8, &scalar);
    assert_eq!(plus.to_array()[0], 3.0);
    assert_eq!(minus.to_array()[0], -1.0);
}

#[test]
fn temp_uv_delta_takes_the_general_path_and_matches_the_vm() {
    const FS: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() {
  float dx = max(v_uv.x, 0.25);
  float dy = min(v_uv.y, 0.75);
  vec4 t = texture2D(u_tex, v_uv + vec2(dx, dy)) * 0.5;
  gl_FragColor = vec4(t.rgb, 1.0);
}
"#;
    let prog = program(VS_UV, FS);
    let kernel = parity_compiled(&prog, 64);
    let NativeFragKernel::Micro(tape) = kernel else {
        unreachable!()
    };
    let mut deltas = UvDeltas::none();
    deltas.resolve_into(&tape, &[0.0; 8]);
    assert!(
        !deltas.all_scalar,
        "a temp offset must not use the scalar fast path"
    );
    assert!(
        tape.uv_delta_count > 0,
        "the temp offset still fuses as a UV delta"
    );
}

#[test]
fn more_than_max_samples_stays_on_the_vm() {
    let mut fs = String::from(
        "precision mediump float;\nvarying vec2 v_uv;\nuniform sampler2D u_a;\n\
         void main() {\n  vec4 s = vec4(0.0);\n",
    );
    for k in 0..u32::from(MAX_TAPE_SAMPLES) + 1 {
        fs.push_str(&format!(
            "  s += texture2D(u_a, v_uv + vec2({:.2}, 0.0)) * 0.1;\n",
            k as f32 * 0.01
        ));
    }
    fs.push_str("  gl_FragColor = s;\n}\n");
    let prog = program(VS_UV, &fs);
    assert_eq!(
        recognize(&prog, true),
        None,
        "{} taps exceed the sample cap",
        u32::from(MAX_TAPE_SAMPLES) + 1
    );
}

#[test]
fn micro_tape_never_matches_unsupported_bodies() {
    const VS_N: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec3 a_normal;
varying vec3 v_normal;
void main() { v_normal = a_normal; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
    // `discard` and unsupported builtins keep the VM.
    let discard = program(
        VS_N,
        "precision highp float;\nvarying vec3 v_normal;\nuniform float u_k;\nvoid main() {\n  vec3 n = normalize(v_normal);\n  float d = max(dot(n, vec3(0.0, 0.0, 1.0)), 0.0);\n  if (d * u_k < 0.2) discard;\n  gl_FragColor = vec4(n * d, 1.0);\n}",
    );
    assert_eq!(recognize(&discard, true), None, "discard must not match");
    let frag_coord = program(
        VS_N,
        "precision highp float;\nvarying vec3 v_normal;\nvoid main() {\n  vec3 n = normalize(v_normal);\n  gl_FragColor = vec4(n * gl_FragCoord.x, 1.0);\n}",
    );
    assert!(
        matches!(
            recognize(&frag_coord, true),
            Some(NativeFragKernel::Micro(_))
        ),
        "gl_FragCoord.x matches the tape"
    );
    let frag_coord_z = program(
        VS_N,
        "precision highp float;\nvarying vec3 v_normal;\nvoid main() {\n  vec3 n = normalize(v_normal);\n  gl_FragColor = vec4(n * gl_FragCoord.z, 1.0);\n}",
    );
    assert_eq!(
        recognize(&frag_coord_z, true),
        None,
        "gl_FragCoord.z must not match"
    );
    // Two taps now share the micro tape; their parity is covered by the blur9 test.
    let two_taps = program(
        VS_UV,
        "precision highp float;\nuniform sampler2D u_a;\nuniform sampler2D u_b;\nvarying vec2 v_uv;\nvoid main() { gl_FragColor = texture2D(u_a, v_uv) * texture2D(u_b, v_uv); }",
    );
    assert!(
        matches!(recognize(&two_taps, true), Some(NativeFragKernel::Micro(_))),
        "two taps match the tape"
    );
    // Math the tape cannot reproduce exactly: `tan`, `textureCube`.
    let tan = program(
        VS_N,
        "precision highp float;\nvarying vec3 v_normal;\nvoid main() {\n  vec3 n = normalize(v_normal);\n  float d = max(dot(n, vec3(0.0, 0.0, 1.0)), 0.0);\n  gl_FragColor = vec4(n * tan(d), 1.0);\n}",
    );
    assert_eq!(recognize(&tan, true), None, "tan must not match");
    let smooth = program(
        VS_N,
        "precision highp float;\nvarying vec3 v_normal;\nvoid main() {\n  vec3 n = normalize(v_normal);\n  float d = max(dot(n, vec3(0.0, 0.0, 1.0)), 0.0);\n  gl_FragColor = vec4(n * smoothstep(0.1, 0.9, d), 1.0);\n}",
    );
    let smooth_kernel = recognize(&smooth, true).expect("smoothstep matches the tape");
    assert!(matches!(smooth_kernel, NativeFragKernel::Micro(_)));
    check_kernel_parity(&smooth, &smooth_kernel, 64);
    let cube = program(
        VS_N,
        "precision highp float;\nuniform samplerCube u_c;\nvarying vec3 v_normal;\nvoid main() {\n  vec3 n = normalize(v_normal);\n  gl_FragColor = textureCube(u_c, n) * n.x;\n}",
    );
    let cube_kernel = recognize(&cube, true).expect("textureCube matches the tape");
    assert!(matches!(cube_kernel, NativeFragKernel::Micro(_)));
    check_kernel_parity(&cube, &cube_kernel, 64);
    // A body that reads a slot the batch does not carry falls back instead of reading zero.
    let prog = program(AQ_VS, AQ_FS_FOG);
    let kernel = recognize(&prog, true).expect("recognized");
    let short = vec![Lane16::zero(); 2];
    let mut outs = [[Lane16::zero(); 4]; 1];
    assert!(!kernel.eval_color(
        &short,
        &[],
        &NullSampler,
        Lane16::all_ones(),
        &mut outs,
        &mut [Lane16::zero(); 32],
    ));
}

#[test]
fn sample_temp_read_later_stays_unfused_and_matches_the_vm() {
    const FS: &str = r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() {
  vec4 t = texture2D(u_tex, v_uv);
  vec4 a = t * 0.5;
  gl_FragColor = vec4(a.rgb, t.a);
}
"#;
    let prog = program(VS_UV, FS);
    let kernel = parity_compiled(&prog, 64);
    let NativeFragKernel::Micro(tape) = kernel else {
        unreachable!()
    };
    let ops = &tape.ops[..tape.len as usize];
    assert!(
        ops.iter().any(|op| op.kind() & 0x1f == K_SAMPLE2D),
        "sample must stay unfused"
    );
    assert!(
        !ops.iter()
            .any(|op| matches!(op.kind() & 0x1f, K_SAMPLE2D_MULS | K_SAMPLE2D_MADD)),
        "a later read of the sample temp forbids fusion"
    );
}

#[test]
fn lit_sphere_fuses_norm3_and_dot3_ops() {
    let prog = program(VS_LIT, FS_LIT);
    let kernel = parity_compiled(&prog, 64);
    let NativeFragKernel::Micro(tape) = kernel else {
        unreachable!()
    };
    assert_eq!(
        tape.len, 11,
        "lit_sphere fuses sub/norm3 and dot3/max pairs"
    );
    let ops = &tape.ops[..tape.len as usize];
    let norm3_bin = ops
        .iter()
        .filter(|op| op.kind() & 0x1f == K_NORM3_BIN)
        .count();
    let dot3_max = ops
        .iter()
        .filter(|op| op.kind() & 0x1f == K_DOT3_MAX)
        .count();
    assert_eq!((norm3_bin, dot3_max), (3, 2));
}

#[test]
fn shifted_sample_matches_vm_when_offset_is_also_read() {
    const FS: &str = r#"
precision highp float;
uniform sampler2D u_tex;
uniform vec2 u_off;
varying vec2 v_uv;
void main() {
  vec2 uv = vec2(v_uv.x + u_off.x, v_uv.y + u_off.y);
  vec4 t = texture2D(u_tex, uv) * 0.5;
  gl_FragColor = vec4(t.rgb, uv.x);
}
"#;
    let prog = program(VS_UV, FS);
    let kernel = parity_compiled(&prog, 64);
    let NativeFragKernel::Micro(tape) = kernel else {
        unreachable!()
    };
    let ops = &tape.ops[..tape.len as usize];
    assert!(
        ops.iter().any(|op| op.kind() & 0x1f == K_SAMPLE2D_MULS),
        "the sample and weight still fuse when the offset temp is read later"
    );
}

fn scalar_raw(kind: u8, dst: u16, a: RVal, b: RVal) -> RawOp {
    RawOp {
        kind,
        width: 1,
        dst,
        lanes: 1,
        a: [a, RVal::Unused, RVal::Unused, RVal::Unused],
        b: [b, RVal::Unused, RVal::Unused, RVal::Unused],
        c: [RVal::Unused; 4],
        d: [RVal::Unused; 4],
        du: RVal::Unused,
        dv: RVal::Unused,
        imm: 0,
    }
}

fn fused_sample_raw(dst: u16, u: RVal, v: RVal) -> RawOp {
    RawOp {
        kind: K_SAMPLE2D_MULS,
        width: 3,
        dst,
        lanes: 3,
        a: [u, RVal::Unused, RVal::Unused, RVal::Unused],
        b: [v, RVal::Unused, RVal::Unused, RVal::Unused],
        c: [RVal::Const(0), RVal::Unused, RVal::Unused, RVal::Unused],
        d: [RVal::Unused; 4],
        du: RVal::Unused,
        dv: RVal::Unused,
        imm: 0,
    }
}

#[test]
fn single_use_uv_offset_fuses_into_the_sample() {
    let out_vals = [RVal::Unused; 4];
    let mut raw = vec![
        scalar_raw(K_ADD, 10, RVal::Input(0), RVal::Uniform(0)),
        fused_sample_raw(12, RVal::Temp(10), RVal::Input(1)),
    ];
    fuse_uv_offsets(&mut raw, &out_vals);
    assert_eq!(raw.len(), 1, "the dead offset op is dropped");
    assert_eq!(raw[0].a()[0], RVal::Input(0));
    assert_eq!(raw[0].b()[0], RVal::Input(1));
    assert_eq!(raw[0].du, RVal::Uniform(0));
    assert_eq!(raw[0].dv, RVal::Unused);
    assert_eq!(raw[0].imm & UV_PATH_BIT, UV_PATH_BIT);
    assert_eq!(raw[0].imm & 8, 0, "an add offset has no subtract bit");
}

#[test]
fn overwritten_offset_base_does_not_fuse() {
    let out_vals = [RVal::Unused; 4];
    let reload = RawOp {
        kind: K_LOAD,
        width: 1,
        dst: 5,
        lanes: 1,
        a: [RVal::Input(0), RVal::Unused, RVal::Unused, RVal::Unused],
        b: [RVal::Unused; 4],
        c: [RVal::Unused; 4],
        d: [RVal::Unused; 4],
        du: RVal::Unused,
        dv: RVal::Unused,
        imm: 0,
    };
    let mut raw = vec![
        scalar_raw(K_ADD, 10, RVal::Temp(5), RVal::Uniform(0)),
        reload,
        fused_sample_raw(12, RVal::Temp(10), RVal::Input(1)),
    ];
    fuse_uv_offsets(&mut raw, &out_vals);
    let sample = raw
        .iter()
        .find(|op| matches!(op.kind(), K_SAMPLE2D_MULS | K_SAMPLE2D_MADD))
        .expect("sample stays");
    assert_eq!(
        sample.a()[0],
        RVal::Temp(10),
        "a clobbered base forbids fusion"
    );
    assert_eq!(sample.du, RVal::Unused);
    assert_eq!(sample.imm & UV_PATH_BIT, 0);
}

#[test]
fn eight_distinct_uv_deltas_fuse_into_shifted_samples() {
    let out_vals = [RVal::Unused; 4];
    let mut raw = Vec::new();
    for k in 0..8u16 {
        let pair = k % 4;
        let kind = if k < 4 { K_ADD } else { K_SUB };
        raw.push(scalar_raw(
            kind,
            10 + 2 * k,
            RVal::Input(0),
            RVal::Uniform(2 * pair),
        ));
        raw.push(scalar_raw(
            kind,
            11 + 2 * k,
            RVal::Input(1),
            RVal::Uniform(2 * pair + 1),
        ));
        raw.push(fused_sample_raw(
            40,
            RVal::Temp(10 + 2 * k),
            RVal::Temp(11 + 2 * k),
        ));
    }
    fuse_uv_offsets(&mut raw, &out_vals);
    assert_eq!(raw.len(), 8, "all sixteen offset ops are dropped");
    assert!(
        raw.iter().all(|op| op.imm & UV_PATH_BIT != 0),
        "all eight samples fuse"
    );
    assert!(raw
        .iter()
        .all(|op| op.du != RVal::Unused && op.dv != RVal::Unused));
}

#[test]
fn more_than_eight_distinct_uv_deltas_stay_unfused() {
    let out_vals = [RVal::Unused; 4];
    let mut raw = Vec::new();
    for k in 0..8u16 {
        let pair = k % 4;
        let kind = if k < 4 { K_ADD } else { K_SUB };
        raw.push(scalar_raw(
            kind,
            10 + 2 * k,
            RVal::Input(0),
            RVal::Uniform(2 * pair),
        ));
        raw.push(scalar_raw(
            kind,
            11 + 2 * k,
            RVal::Input(1),
            RVal::Uniform(2 * pair + 1),
        ));
        raw.push(fused_sample_raw(
            40,
            RVal::Temp(10 + 2 * k),
            RVal::Temp(11 + 2 * k),
        ));
    }
    raw.push(scalar_raw(K_ADD, 30, RVal::Input(0), RVal::Uniform(8)));
    raw.push(fused_sample_raw(41, RVal::Temp(30), RVal::Input(1)));
    fuse_uv_offsets(&mut raw, &out_vals);
    let unfused = raw
        .iter()
        .filter(|op| {
            matches!(op.kind(), K_SAMPLE2D_MULS | K_SAMPLE2D_MADD) && op.imm & UV_PATH_BIT == 0
        })
        .count();
    assert_eq!(
        unfused, 1,
        "the ninth distinct delta leaves its sample unfused"
    );
}

#[test]
fn zero_delta_sentinel_shares_one_delta_slot() {
    let out_vals = [RVal::Unused; 4];
    let mut raw = Vec::new();
    for k in 0..8u16 {
        raw.push(scalar_raw(K_ADD, 10 + k, RVal::Input(0), RVal::Uniform(k)));
        raw.push(fused_sample_raw(30, RVal::Temp(10 + k), RVal::Input(1)));
    }
    fuse_uv_offsets(&mut raw, &out_vals);
    let unfused = raw
        .iter()
        .filter(|op| {
            matches!(op.kind(), K_SAMPLE2D_MULS | K_SAMPLE2D_MADD) && op.imm & UV_PATH_BIT == 0
        })
        .count();
    assert_eq!(
        unfused, 1,
        "the no-delta sentinel leaves room for seven real deltas"
    );
}

const FS_SINGLE_USE_TEX: &str = r#"precision mediump float;
varying vec2 v_uv;
uniform sampler2D uTex;
uniform vec2 uUvScale;
uniform vec4 uTint;
void main() {
  gl_FragColor = texture2D(uTex, v_uv * uUvScale) * uTint;
}
"#;

#[test]
fn single_use_sources_skip_hoist_and_match_the_vm() {
    let prog = program(VS_UV, FS_SINGLE_USE_TEX);
    let kernel = parity_compiled(&prog, 64);
    let NativeFragKernel::Micro(tape) = kernel else {
        unreachable!()
    };
    let ops = &tape.ops[..tape.len as usize];
    assert_eq!(
        ops.len(),
        3,
        "single-use textured multiply needs no hoist loads"
    );
    assert!(
        ops.iter().all(|op| op.kind() & 0x1f != K_LOAD),
        "single-use sources must not hoist"
    );
    assert!(
        tape.num_temps <= 16,
        "without hoisting the tape fits the 16-temp file"
    );
    // Negative control: repeated sources still hoist and stay bit-exact.
    const FS_REUSED: &str = r#"precision mediump float;
varying vec2 v_uv;
uniform vec4 uTint;
void main() {
  float k = v_uv.x * uTint.x + v_uv.y;
  gl_FragColor = vec4(v_uv.x * k, v_uv.y * k, uTint.y * k, uTint.w);
}
"#;
    let reused = program(VS_UV, FS_REUSED);
    let kernel = parity_compiled(&reused, 64);
    let NativeFragKernel::Micro(tape) = kernel else {
        unreachable!()
    };
    let ops = &tape.ops[..tape.len as usize];
    assert!(
        ops.iter().any(|op| op.kind() & 0x1f == K_LOAD),
        "reused sources still hoist"
    );
}

#[test]
fn aquarium_water_tape_skips_hoist_and_matches_the_vm() {
    const VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec2 aUv;
out vec2 vUv;
void main() {
  vUv = aUv;
  gl_Position = vec4(aPos.xy, 0.0, 1.0);
}
"#;
    const FS: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uWaterTex;
uniform vec4 uTint;
out vec4 fragColor;
void main() {
  vec4 t = texture(uWaterTex, vUv * vec2(4.0, 3.0));
  fragColor = vec4(t.rgb * uTint.rgb, uTint.a);
}
"#;
    let prog = compile_and_link(VS, FS, GlApi::WebGl2, &[]).expect("links");
    let kernel = parity_compiled(&prog, 64);
    let NativeFragKernel::Micro(tape) = kernel else {
        unreachable!()
    };
    let ops = &tape.ops[..tape.len as usize];
    assert!(
        ops.iter().all(|op| op.kind() & 0x1f != K_LOAD),
        "water reads each source once"
    );
    assert!(tape.num_temps <= 16);
}

#[test]
fn vector_and_scalar_arith_ops_match_the_vm() {
    const FS: &str = r#"precision highp float;
varying vec2 v_uv;
uniform vec4 u_a;
uniform vec4 u_b;
void main() {
  vec4 v = vec4(v_uv, u_a.x, 1.0);
  vec4 w = u_b - v;
  vec3 c = (v.xyz + w.xyz) * u_a.xyz;
  float k = v_uv.x - u_b.y;
  gl_FragColor = vec4(c, k);
}
"#;
    let prog = program(VS_UV, FS);
    let kernel = parity_compiled(&prog, 64);
    let NativeFragKernel::Micro(tape) = kernel else {
        unreachable!()
    };
    let ops = &tape.ops[..tape.len as usize];
    for kind in [K_VSUB, K_VADD, K_VMUL, K_SUB] {
        assert!(
            ops.iter().any(|op| op.kind() & 0x1f == kind),
            "arithmetic op {kind} must be present"
        );
    }
}

#[test]
fn scalar_add_mul_and_muladd_match_the_vm() {
    const FS: &str = r#"precision highp float;
varying vec2 v_uv;
uniform vec4 u_a;
uniform vec4 u_b;
void main() {
  float s = v_uv.x + u_a.x;
  float t = s * u_a.y;
  float u = t * u_a.z + u_b.w;
  gl_FragColor = vec4(t, u, s, 1.0);
}
"#;
    let prog = program(VS_UV, FS);
    let kernel = parity_compiled(&prog, 64);
    let NativeFragKernel::Micro(tape) = kernel else {
        unreachable!()
    };
    let ops = &tape.ops[..tape.len as usize];
    for kind in [K_ADD, K_MUL, K_MULADD] {
        assert!(
            ops.iter().any(|op| op.kind() & 0x1f == kind),
            "op {kind} must be present"
        );
    }
}

#[test]
fn norm3_and_dot3_scalar_and_temp_sources_match_the_vm() {
    const FS: &str = r#"precision mediump float;
varying vec3 vNormal;
varying vec3 vWorld;
uniform vec3 uDir;
void main() {
  vec3 n = normalize(vNormal);
  vec3 c = normalize(vec3(0.3, 0.7, 0.6));
  vec3 d = normalize(uDir - vWorld);
  float diff = max(dot(n, c), 0.0);
  float lit = max(dot(d, uDir), diff);
  gl_FragColor = vec4(n * diff + d * lit, 1.0);
}
"#;
    let prog = program(VS_LIT, FS);
    let kernel = parity_compiled(&prog, 64);
    let NativeFragKernel::Micro(tape) = kernel else {
        unreachable!()
    };
    let ops = &tape.ops[..tape.len as usize];
    for kind in [K_NORM3, K_NORM3_BIN, K_DOT3_MAX] {
        assert!(
            ops.iter().any(|op| op.kind() & 0x1f == kind),
            "normalize/dot op {kind} must be present"
        );
    }
}

const SPRITE_VS: &str = r#"precision highp float;
attribute vec2 aPos;
attribute vec2 aUv;
attribute vec4 aColor;
varying vec2 vUv;
varying vec4 vColor;
void main() {
  vUv = aUv;
  vColor = aColor;
  gl_Position = vec4(aPos, 0.0, 1.0);
}"#;

const SPRITE_FS: &str = r#"#extension GL_OES_standard_derivatives : enable
precision highp float;
varying vec2 vUv;
varying vec4 vColor;
uniform sampler2D uSprite;
void main() {
  vec2 p = vUv * 2.0 - 1.0;
  float r = length(p);
  float edge = max(fwidth(r), 0.001);
  float alpha = clamp((1.0 - r) / edge, 0.0, 1.0);
  vec4 tex = texture2D(uSprite, vUv);
  float glow = 0.8 + 0.2 * sin(gl_FragCoord.x * 0.05 + gl_FragCoord.y * 0.04);
  vec3 col = vColor.rgb * tex.rgb * glow;
  gl_FragColor = vec4(col, vColor.a) * alpha;
}"#;

/// Runs a tape carrying screen-space ops against the VM on full and partial masks at
/// both derivative scales, comparing every active lane bit for bit.
fn parity_aux_masks(
    prog: &CompiledProgram,
    frag_x: Lane16,
    frag_y: Lane16,
    masks: &[Lane16],
) -> NativeFragKernel {
    let kernel = recognize(prog, true).expect("recognized");
    assert!(
        matches!(kernel, NativeFragKernel::Micro(_)),
        "expected a micro tape"
    );
    let sampler = GradientSampler;
    let mut rng = Rng(0x51ed_270b);
    let uniforms = uniforms_for(prog, &mut rng);
    let inputs = inputs_for(prog, &mut rng);
    let builtins = FragmentBuiltins {
        frag_coord_x: frag_x,
        frag_coord_y: frag_y,
        frag_coord_z: Lane16::zero(),
        frag_coord_w: Lane16::splat_f32(1.0),
        front_facing: Lane16::all_ones(),
        point_coord_x: Lane16::zero(),
        point_coord_y: Lane16::zero(),
    };
    for deriv_scale in [1.0f32, 0.5] {
        let aux = TapeAux {
            frag_x: &frag_x.0,
            frag_y: &frag_y.0,
            deriv_scale,
        };
        for &active in masks {
            let mut vm = ShaderVm::new();
            vm.set_deriv_scale(deriv_scale);
            vm.init_draw(&prog.fs, &uniforms, &sampler);
            let mut vm_out = [[Lane16::zero(); 4]; 1];
            vm.exec_fragment(
                &prog.fs,
                &uniforms,
                &sampler,
                &builtins,
                &inputs,
                active,
                &mut vm_out,
            );
            let mut native_out = [[Lane16::zero(); 4]; 1];
            assert!(kernel.eval_color_ctx(
                &inputs,
                &uniforms,
                &sampler,
                active,
                &mut native_out,
                &mut [Lane16::zero(); 32],
                Some(&aux),
            ));
            let active_bits = lane16_bits(active);
            for ch in 0..4 {
                let native = bits(native_out[0][ch]);
                let expected = bits(vm_out[0][ch]);
                for lane in 0..16 {
                    if active_bits & (1 << lane) != 0 {
                        assert_eq!(
                            native[lane], expected[lane],
                            "channel {ch} lane {lane} scale {deriv_scale}"
                        );
                    }
                }
            }
        }
    }
    kernel
}

#[test]
fn sprite_batch_shader_is_a_micro_tape_and_matches_the_vm() {
    let prog = compile_and_link(
        SPRITE_VS,
        SPRITE_FS,
        GlApi::WebGl1,
        &[("aPos".into(), 0), ("aUv".into(), 1), ("aColor".into(), 2)],
    )
    .expect("SPRITE_FS compiles and links");
    assert!(prog.fs.uses_explicit_derivatives(), "fwidth is detected");
    assert!(prog.fs.reflection.needs_quad_neighbours);
    let frag_x = Lane16::from_array(core::array::from_fn(|i| (i % 8) as f32 + 0.5));
    let frag_y = Lane16::from_array(core::array::from_fn(|i| (i / 8) as f32 + 0.5));
    let masks = [
        Lane16::all_ones(),
        mask_from_bits(0x3653),
        mask_from_bits(0x00F0),
        mask_from_bits(0x0F0F),
    ];
    let kernel = parity_aux_masks(&prog, frag_x, frag_y, &masks);
    let NativeFragKernel::Micro(tape) = kernel else {
        unreachable!()
    };
    assert!(usize::from(tape.len) <= MAX_TAPE_OPS);
    assert!(tape.num_temps <= 16, "sprite tape temps={}", tape.num_temps);
    let ops = &tape.ops[..tape.len as usize];
    for code in [EXT_FRAG_X, EXT_FRAG_Y, EXT_FWIDTH, EXT_SIN] {
        assert!(
            ops.iter().any(|op| {
                (op.kind() & 0x80 != 0 && op.c() == code)
                    || (code == EXT_SIN && op.kind() == K_MULADD_SIN)
            }),
            "missing extension op {code}"
        );
    }
    let sampler = GradientSampler;
    let mut rng = Rng(0x1234_5678);
    let uniforms = uniforms_for(&prog, &mut rng);
    let inputs = inputs_for(&prog, &mut rng);
    let mut ignored = [[Lane16::zero(); 4]; 1];
    assert!(
        !kernel.eval_color(
            &inputs,
            &uniforms,
            &sampler,
            Lane16::all_ones(),
            &mut ignored,
            &mut [Lane16::zero(); 32],
        ),
        "a tape needing fragment builtins must reject a missing aux context"
    );
}

#[test]
fn derivative_tape_ops_match_the_vm_across_scales() {
    const VS: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec2 a_uv;
varying vec2 v_uv;
void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
    const FS: &str = r#"
#extension GL_OES_standard_derivatives : enable
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() {
  vec2 d = dFdx(v_uv) + dFdy(v_uv);
  gl_FragColor = vec4(texture2D(u_tex, v_uv).rgb + d.x, 1.0);
}
"#;
    let prog = program(VS, FS);
    assert!(prog.fs.uses_explicit_derivatives(), "dFdx must be detected");
    let frag_x = Lane16::from_array(core::array::from_fn(|i| (i % 8) as f32 + 0.5));
    let frag_y = Lane16::from_array(core::array::from_fn(|i| (i / 8) as f32 + 0.5));
    let masks = [Lane16::all_ones(), mask_from_bits(0x3653)];
    let kernel = parity_aux_masks(&prog, frag_x, frag_y, &masks);
    let NativeFragKernel::Micro(tape) = kernel else {
        unreachable!()
    };
    let ops = &tape.ops[..tape.len as usize];
    for code in [EXT_DFDX, EXT_DFDY] {
        assert!(
            ops.iter().any(|op| op.kind() & 0x80 != 0 && op.c() == code),
            "missing derivative op {code}"
        );
    }
}

const BUMP_VS: &str = r#"precision highp float;
attribute vec3 aPos;
attribute vec3 aNormal;
attribute vec3 aTangent;
attribute vec2 aUv;
uniform mat4 uMvp;
uniform mat4 uModel;
uniform mat3 uNormalMat;
varying vec3 vNormal;
varying vec3 vTangent;
varying vec3 vWorld;
varying vec2 vUv;
void main() {
  vNormal = normalize(uNormalMat * aNormal);
  vTangent = normalize(uNormalMat * aTangent);
  vWorld = (uModel * vec4(aPos, 1.0)).xyz;
  vUv = aUv * 2.0;
  gl_Position = uMvp * vec4(aPos, 1.0);
}"#;

const BUMP_FS: &str = r#"precision highp float;
varying vec3 vNormal;
varying vec3 vTangent;
varying vec3 vWorld;
varying vec2 vUv;
uniform sampler2D uAlbedo;
uniform sampler2D uNormalMap;
uniform vec3 uLightPos;
uniform vec3 uEye;
void main() {
  vec3 N = normalize(vNormal);
  vec3 T = normalize(vTangent - N * dot(N, vTangent));
  vec3 B = cross(N, T);
  vec3 nt = texture2D(uNormalMap, vUv).xyz * 2.0 - 1.0;
  vec3 Np = normalize(T * nt.x + B * nt.y + N * nt.z);
  vec3 albedo = texture2D(uAlbedo, vUv).rgb;
  vec3 L = normalize(uLightPos - vWorld);
  vec3 V = normalize(uEye - vWorld);
  vec3 H = normalize(L + V);
  float diff = max(dot(Np, L), 0.0);
  float spec = pow(max(dot(Np, H), 0.0), 64.0);
  vec3 col = albedo * (0.15 + 0.85 * diff) + vec3(1.0, 0.95, 0.85) * spec * 0.9;
  gl_FragColor = vec4(col, 1.0);
}"#;

const CLIP_FRUSTUM_VS: &str = r#"precision highp float;
attribute vec3 aPos;
attribute vec3 aNormal;
attribute vec2 aUv;
uniform mat4 uMvp;
uniform mat3 uNormalMat;
varying vec3 vWorld;
varying vec3 vNormal;
varying vec2 vUv;
void main() {
  vWorld = aPos;
  vNormal = uNormalMat * aNormal;
  vUv = aUv;
  gl_Position = uMvp * vec4(aPos, 1.0);
}"#;

const CLIP_FRUSTUM_FS: &str = r#"precision mediump float;
varying vec3 vWorld;
varying vec3 vNormal;
varying vec2 vUv;
uniform vec3 uLightPos;
uniform vec3 uBaseColor;
void main() {
  vec3 N = normalize(vNormal);
  vec3 L = normalize(uLightPos - vWorld);
  float diff = max(dot(N, L), 0.0);
  float stripe = 0.75 + 0.25 * sin(vUv.x * 20.0) * cos(vUv.y * 20.0);
  vec3 col = uBaseColor * (0.15 + 0.85 * diff) * stripe;
  gl_FragColor = vec4(col + vec3(0.05 * abs(vWorld.x), 0.0, 0.0), 1.0);
}"#;

#[test]
fn bump_pbr_with_cross3_stays_on_the_vm() {
    let prog = program(BUMP_VS, BUMP_FS);
    assert_eq!(
        recognize_opts(&prog, true, true),
        None,
        "cross3 stays on the packed VM instead of the wide outlined tape"
    );
}

#[test]
fn clip_frustum_is_a_micro_tape_and_matches_the_vm() {
    let prog = program(CLIP_FRUSTUM_VS, CLIP_FRUSTUM_FS);
    let kernel = parity_compiled(&prog, 64);
    let NativeFragKernel::Micro(tape) = kernel else {
        unreachable!()
    };
    assert!(usize::from(tape.len) <= MAX_TAPE_OPS);
    let ops = &tape.ops[..tape.len as usize];
    for code in [EXT_COS, EXT_ABS] {
        assert!(
            ops.iter().any(|op| {
                (op.kind() & 0x80 != 0 && op.c() == code)
                    || (code == EXT_COS && op.kind() == K_EXT && op.c() == EXT_MUL_COS)
            }),
            "missing extension op {code}"
        );
    }
}

#[test]
fn sprite_batch_tape_fuses_chained_ops() {
    let prog = compile_and_link(
        SPRITE_VS,
        SPRITE_FS,
        GlApi::WebGl1,
        &[("aPos".into(), 0), ("aUv".into(), 1), ("aColor".into(), 2)],
    )
    .expect("sprite links");
    let kernel = recognize(&prog, true).expect("sprite recognized");
    let NativeFragKernel::Micro(tape) = kernel else {
        unreachable!()
    };
    let ops = &tape.ops[..tape.len as usize];
    let fused = |base: u8| {
        ops.iter()
            .any(|op| op.kind() & 0x80 != 0 && op.kind() & 0x1f == base)
    };
    assert!(fused(K_VSUB), "vUv * 2.0 - 1.0 fuses into one op");
    assert!(
        fused(K_SQRT),
        "length(p) fuses the multiply, multiply-add and root"
    );
    assert!(
        fused(K_CLAMP),
        "clamp((1 - r) / edge, 0, 1) fuses into one op"
    );
    assert!(fused(K_VMUL), "the chained vector-scalar multiplies fuse");
}

#[test]
fn sin_lane16_fast_path_matches_the_reference() {
    let v = Lane16::from_array([
        0.0,
        -0.0,
        1e-8,
        -1e-8,
        0.5,
        -1.0,
        2.0,
        -2.0,
        core::f32::consts::PI,
        100.0,
        65_535.5,
        -65_535.5,
        65_536.0,
        -65_536.0,
        1.25,
        -3.5,
    ]);
    assert_eq!(
        bits(sin_lane16(v)),
        bits(v.sin()),
        "in-range lanes share the fast path"
    );
    let slow = Lane16::from_array([
        65_537.0,
        -65_537.0,
        f32::NAN,
        f32::INFINITY,
        0.0,
        -0.0,
        1.0,
        -1.0,
        2.0,
        -2.0,
        3.0,
        -3.0,
        4.0,
        -4.0,
        5.0,
        -5.0,
    ]);
    assert_eq!(
        bits(sin_lane16(slow)),
        bits(slow.sin()),
        "out-of-range lanes stay exact"
    );
    let mut rng = Rng(0x243f_6a88);
    for _ in 0..64 {
        let v = Lane16::from_array(core::array::from_fn(|_| rng.f32() * 16_384.0));
        assert_eq!(bits(sin_lane16(v)), bits(v.sin()));
    }
}

#[test]
fn cos_lane16_fast_path_matches_the_reference() {
    let v = Lane16::from_array([
        0.0,
        -0.0,
        1e-8,
        -1e-8,
        0.5,
        -1.0,
        2.0,
        -2.0,
        core::f32::consts::PI,
        100.0,
        65_535.5,
        -65_535.5,
        65_536.0,
        -65_536.0,
        1.25,
        -3.5,
    ]);
    assert_eq!(
        bits(cos_lane16(v)),
        bits(v.cos()),
        "in-range lanes share the fast path"
    );
    let slow = Lane16::from_array([
        65_537.0,
        -65_537.0,
        f32::NAN,
        f32::INFINITY,
        0.0,
        -0.0,
        1.0,
        -1.0,
        2.0,
        -2.0,
        3.0,
        -3.0,
        4.0,
        -4.0,
        5.0,
        -5.0,
    ]);
    assert_eq!(
        bits(cos_lane16(slow)),
        bits(slow.cos()),
        "out-of-range lanes stay exact"
    );
    let mut rng = Rng(0x243f_6a88);
    for _ in 0..64 {
        let v = Lane16::from_array(core::array::from_fn(|_| rng.f32() * 16_384.0));
        assert_eq!(bits(cos_lane16(v)), bits(v.cos()));
    }
}

#[test]
fn maplibre_unused_ubo_prelude_is_a_micro_tape_and_matches_the_vm() {
    const VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
void main() { gl_Position = vec4(aPos, 0.0, 1.0); }
"#;
    const FS: &str = r#"#version 300 es
precision mediump float;
layout(std140) uniform ProjectionUBO {
  highp mat4 u_projection_matrix;
  highp mat4 u_projection_fallback_matrix;
  highp vec4 u_projection_tile_mercator_coords;
  highp vec4 u_projection_clipping_plane;
  highp vec4 u_projection_tile_origin;
  highp vec2 u_projection_tile_origin_position;
  highp float u_projection_transition;
  highp int u_projection_clip_antimeridian;
};
layout(std140) uniform FrameUBO {
  highp vec2 u_units_to_pixels;
  highp vec2 u_world_size;
  highp float u_camera_to_center_distance;
  highp float u_symbol_fade_change;
  highp float u_aspect_ratio;
  highp float u_device_pixel_ratio;
  highp vec2 u_viewport_size;
  highp vec2 u_pixel_extrude_scale;
  highp float u_pitch;
};
uniform vec4 u_color;
uniform float u_opacity;
out highp vec4 fragColor;
void main() { fragColor = u_color * u_opacity; }
"#;
    let prog = compile_and_link(VS, FS, GlApi::WebGl2, &[]).expect("links");
    let offset = prog
        .uniforms
        .iter()
        .find(|u| u.name == "u_color")
        .and_then(|u| u.fs_offset)
        .expect("u_color offset");
    assert!(
        offset >= 64,
        "u_color sits at slot {offset} past the six-bit field"
    );
    let kernel = super::super::recognize_fast_kernel(&prog, true, true)
        .expect("unused std140 blocks must not block recognition");
    assert!(matches!(kernel, NativeFragKernel::Micro(_)));
    check_kernel_parity(&prog, &kernel, 64);
}

fn bloom_blur_program(pairs: u32) -> CompiledProgram {
    const VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
out vec2 vUv;
void main() { vUv = aPos * 0.5 + 0.5; gl_Position = vec4(aPos, 0.0, 1.0); }
"#;
    let fs = format!(
        r#"#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D colorTexture;
uniform vec2 invSize;
uniform vec2 direction;
uniform float centerWeight;
uniform float gaussianOffsets[{pairs}];
uniform float gaussianWeights[{pairs}];
out vec4 fragColor;
void main() {{
  vec3 diffuseSum = texture(colorTexture, vUv).rgb * centerWeight;
  for (int i = 0; i < {pairs}; i++) {{
    vec2 uvOffset = direction * invSize * gaussianOffsets[i];
    vec3 sample1 = texture(colorTexture, vUv + uvOffset).rgb;
    vec3 sample2 = texture(colorTexture, vUv - uvOffset).rgb;
    diffuseSum += (sample1 + sample2) * gaussianWeights[i];
  }}
  fragColor = vec4(diffuseSum, 1.0);
}}
"#
    );
    compile_and_link(VS, &fs, GlApi::WebGl2, &[]).expect("bloom blur links")
}

#[test]
fn threejs_unreal_bloom_blurs_are_micro_tapes_and_match_the_vm() {
    for (pairs, taps) in [(7u32, 15usize), (11u32, 23usize)] {
        let prog = bloom_blur_program(pairs);
        let kernel = super::super::recognize_fast_kernel(&prog, true, true)
            .unwrap_or_else(|| panic!("{taps}-tap blur must be recognized"));
        let NativeFragKernel::Micro(tape) = kernel else {
            unreachable!()
        };
        assert!(usize::from(tape.len) <= MAX_TAPE_OPS);
        assert!(usize::from(tape.num_temps) <= MAX_TEMPS);
        let samples = tape.ops[..usize::from(tape.len)]
            .iter()
            .filter(|op| {
                matches!(
                    op.kind() & 0x1f,
                    K_SAMPLE2D | K_SAMPLE2D_MULS | K_SAMPLE2D_MADD
                )
            })
            .count();
        assert_eq!(samples, taps, "{taps}-tap blur keeps every tap");
        check_kernel_parity(&prog, &kernel, 64);
    }
}

#[test]
fn micro_tape_benchmark() {
    if cfg!(debug_assertions) {
        return;
    }
    let cases: [(&str, &str, &str); 3] = [
        ("const_only", VS_LIT, "precision highp float;\nuniform vec3 uBaseColor;\nvoid main() { gl_FragColor = vec4(uBaseColor, 1.0); }"),
        ("lit_sphere_3d", VS_LIT, FS_LIT),
        ("diffuse_fog", AQ_VS, AQ_FS_FOG),
    ];
    for (name, vs, fs) in cases {
        let prog = program(vs, fs);
        let kernel = recognize(&prog, true).expect("recognized");
        let sampler = GradientSampler;
        let mut rng = Rng(0x2545_f491);
        let uniforms = uniforms_for(&prog, &mut rng);
        let inputs = inputs_for(&prog, &mut rng);
        let mut vm = ShaderVm::new();
        vm.init_draw(&prog.fs, &uniforms, &sampler);
        let b = builtins();
        let mut vm_out = [[Lane16::zero(); 4]; 1];
        let mut native_out = [[Lane16::zero(); 4]; 1];
        let active = Lane16::all_ones();
        const BATCHES: u32 = 200_000;
        let start = std::time::Instant::now();
        for _ in 0..BATCHES {
            vm.exec_fragment(
                &prog.fs,
                &uniforms,
                &sampler,
                &b,
                &inputs,
                active,
                &mut vm_out,
            );
        }
        let vm_time = start.elapsed();
        let start = std::time::Instant::now();
        for _ in 0..BATCHES {
            let ran = kernel.eval_color(
                &inputs,
                &uniforms,
                &sampler,
                active,
                &mut native_out,
                &mut [Lane16::zero(); 32],
            );
            core::hint::black_box(ran);
        }
        let native_time = start.elapsed();
        let ops = match kernel {
            NativeFragKernel::Micro(t) => t.len,
            _ => 0,
        };
        println!(
            "{name} ({ops} ops): vm {vm_time:?} native {native_time:?} speedup {:.2}x",
            vm_time.as_secs_f64() / native_time.as_secs_f64()
        );
    }
}

#[test]
fn corpus_target_shaders_are_micro_tapes_and_match_the_vm() {
    const VS_UV2: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
out vec2 vUv;
void main() { vUv = aPos * 0.5 + 0.5; gl_Position = vec4(aPos, 0.0, 1.0); }
"#;
    const ACES_FS: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uTex;
out vec4 fragColor;
vec3 aces(vec3 x) {
  return clamp((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14), 0.0, 1.0);
}
void main() {
  fragColor = vec4(aces(texture(uTex, vUv).rgb), 1.0);
}
"#;
    const FXAA_FS: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uScene;
uniform vec2 uTexel;
out vec4 fragColor;
float luma(vec3 c) {
  return dot(c, vec3(0.299, 0.587, 0.114));
}
vec3 aces(vec3 x) {
  return clamp((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14), 0.0, 1.0);
}
void main() {
  vec2 t = uTexel;
  vec3 rgbM = texture(uScene, vUv).rgb;
  vec3 rgbNW = texture(uScene, vUv + vec2(-t.x, -t.y)).rgb;
  vec3 rgbNE = texture(uScene, vUv + vec2(t.x, -t.y)).rgb;
  vec3 rgbSW = texture(uScene, vUv + vec2(-t.x, t.y)).rgb;
  vec3 rgbSE = texture(uScene, vUv + vec2(t.x, t.y)).rgb;
  float lM = luma(rgbM);
  float lNW = luma(rgbNW);
  float lNE = luma(rgbNE);
  float lSW = luma(rgbSW);
  float lSE = luma(rgbSE);
  float lMin = min(lM, min(min(lNW, lNE), min(lSW, lSE)));
  float lMax = max(lM, max(max(lNW, lNE), max(lSW, lSE)));
  float range = lMax - lMin;
  vec3 col = rgbM;
  if (range >= max(0.0312, lMax * 0.125)) {
    float edgeH = abs(lNW + lNE - 2.0 * lM) + abs(lNW - lNE) * 0.5;
    float edgeV = abs(lNW + lSW - 2.0 * lM) + abs(lNW - lSW) * 0.5;
    vec2 dir;
    if (edgeH > edgeV) {
      dir = vec2(0.0, 1.0);
    } else {
      dir = vec2(1.0, 0.0);
    }
    float l1 = luma(texture(uScene, vUv + dir * t * 1.5).rgb);
    float l2 = luma(texture(uScene, vUv - dir * t * 1.5).rgb);
    float toward = l1 - l2;
    float offset = clamp(toward / (abs(toward) + range + 0.0001), -1.0, 1.0) * 1.5;
    vec3 rgbA = texture(uScene, vUv + dir * t * offset).rgb;
    float edgeBlend = smoothstep(0.0, 0.25, range);
    col = mix(rgbM, rgbA, 0.75 * edgeBlend);
  }
  col = aces(col * 1.25);
  col = pow(col, vec3(1.0 / 2.2));
  fragColor = vec4(col, 1.0);
}
"#;
    const MSDF_UI_FS: &str = r#"#version 300 es
precision highp float;
in vec2 vLocal;
in vec2 vHalf;
in float vRadius;
in vec4 vColor;
out vec4 fragColor;
void main() {
  vec2 scale = vec2(800.0 / 600.0, 1.0);
  vec2 p = vLocal * vHalf * scale;
  vec2 ext = vHalf * scale;
  float r = min(vRadius, min(ext.x, ext.y));
  vec2 q = abs(p) - (ext - vec2(r));
  float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
  float aa = max(fwidth(d), 0.0005);
  float alpha = 1.0 - smoothstep(-aa, aa, d);
  float border = smoothstep(-aa * 3.0, -aa, d) * (1.0 - smoothstep(-aa, 0.0, d));
  vec3 col = vColor.rgb + vec3(0.22, 0.28, 0.38) * border;
  float a = alpha * vColor.a;
  fragColor = vec4(col * a, a);
}
"#;
    const MSDF_UI_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
layout(location = 1) in vec2 aLocal;
layout(location = 2) in vec2 aHalf;
layout(location = 3) in float aRadius;
layout(location = 4) in vec4 aColor;
out vec2 vLocal;
out vec2 vHalf;
out float vRadius;
out vec4 vColor;
void main() {
  vLocal = aLocal;
  vHalf = aHalf;
  vRadius = aRadius;
  vColor = aColor;
  gl_Position = vec4(aPos, 0.0, 1.0);
}
"#;
    const MSDF_TEXT_FS: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
in vec4 vColor;
uniform sampler2D uAtlas;
out vec4 fragColor;
float median3(vec3 c) {
  return c.r + c.g + c.b - min(c.r, min(c.g, c.b)) - max(c.r, max(c.g, c.b));
}
void main() {
  vec3 m = texture(uAtlas, vUv).rgb;
  float sd = median3(m);
  float w = max(fwidth(sd), 0.0005);
  float alpha = smoothstep(0.5 - w, 0.5 + w, sd);
  float a = alpha * vColor.a;
  fragColor = vec4(vColor.rgb * a, a);
}
"#;
    const MSDF_TEXT_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
layout(location = 1) in vec2 aUv;
layout(location = 2) in vec4 aColor;
out vec2 vUv;
out vec4 vColor;
void main() {
  vUv = aUv;
  vColor = aColor;
  gl_Position = vec4(aPos, 0.0, 1.0);
}
"#;
    const HEAT_SPLAT_FS: &str = r#"#version 300 es
precision highp float;
in vec2 vLocal;
in float vWeight;
out vec4 fragColor;
void main() {
  float r2 = dot(vLocal, vLocal);
  float g = exp(-r2 * 3.0);
  fragColor = vec4(g * vWeight, 0.0, 0.0, 0.0);
}
"#;
    const HEAT_SPLAT_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
layout(location = 1) in vec2 aLocal;
layout(location = 2) in float aWeight;
out vec2 vLocal;
out float vWeight;
void main() {
  vLocal = aLocal;
  vWeight = aWeight;
  gl_Position = vec4(aPos, 0.0, 1.0);
}
"#;
    const HEAT_DISPLAY_FS: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uHeat;
uniform sampler2D uLut;
uniform float uScale;
out vec4 fragColor;
void main() {
  float t = clamp(texture(uHeat, vUv).r * uScale, 0.0, 1.0);
  vec3 col = texture(uLut, vec2(t, 0.5)).rgb;
  fragColor = vec4(col, 1.0);
}
"#;
    const TOON_MAIN_FS: &str = r#"#version 300 es
precision highp float;
in vec3 vWorld;
in vec3 vNormal;
uniform vec3 uBaseColor;
uniform vec3 uRimColor;
uniform vec3 uLightDir;
uniform vec3 uEye;
out vec4 fragColor;
void main() {
  vec3 N = normalize(vNormal);
  vec3 L = normalize(uLightDir);
  vec3 V = normalize(uEye - vWorld);
  float ndl = max(dot(N, L), 0.0);
  float band = floor(ndl * 4.0 + 0.5) / 4.0;
  float ndv = max(dot(N, V), 0.0);
  float rim = smoothstep(0.55, 0.8, 1.0 - ndv);
  vec3 col = uBaseColor * (0.22 + 0.78 * band) + uRimColor * rim;
  fragColor = vec4(col, 1.0);
}
"#;
    const TOON_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
uniform mat4 uMvp;
uniform mat4 uModel;
uniform mat3 uNormalMat;
out vec3 vWorld;
out vec3 vNormal;
void main() {
  vec4 world = uModel * vec4(aPos, 1.0);
  vWorld = world.xyz;
  vNormal = uNormalMat * aNormal;
  gl_Position = uMvp * vec4(aPos, 1.0);
}
"#;
    const UBO_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
layout(std140) uniform Block0 {
  mat4 uMvp;
  vec4 uTint;
} b0;
layout(std140) uniform Block1 {
  mat4 uModel;
  vec4 uOffset;
} b1;
out vec4 vTint;
out vec2 vLocal;
void main() {
  vec4 world = b1.uModel * vec4(aPos, 0.0, 1.0) + b1.uOffset;
  gl_Position = b0.uMvp * world;
  vTint = b0.uTint;
  vLocal = aPos;
}
"#;
    const UBO_FS: &str = r#"#version 300 es
precision highp float;
struct Light {
  vec4 color;
  vec4 dir;
};
layout(std140) uniform Block2 {
  Light lights[2];
} b2;
layout(std140) uniform Block3 {
  vec4 weights[4];
} b3;
layout(std140) uniform Block4 {
  mat4 uProj;
} b4;
layout(std140) uniform Block5 {
  mat3 uNormalMat;
  vec4 uColor;
} b5;
layout(std140) uniform Block6 {
  vec2 uUvScale;
  vec4 uBias;
} b6;
layout(std140) uniform Block7 {
  vec4 uAccent;
} b7;
in vec4 vTint;
in vec2 vLocal;
out vec4 fragColor;
void main() {
  Light l0 = b2.lights[0];
  Light l1 = b2.lights[1];
  vec3 n = b5.uNormalMat * vec3(vLocal, 1.0);
  float wsum = b3.weights[0].x + b3.weights[1].y + b3.weights[2].z + b3.weights[3].w;
  vec3 proj = (b4.uProj * vec4(vLocal, 0.0, 1.0)).xyz;
  vec2 uv = vLocal * b6.uUvScale + b6.uBias.xy;
  float ndl = clamp(dot(n, l0.dir.xyz), 0.0, 1.0);
  float wave = fract(uv.x * 0.7 + proj.x * 0.25);
  vec3 col = vTint.rgb * b5.uColor.rgb * (0.35 + 0.65 * wsum)
           + l0.color.rgb * ndl * 0.6
           + l1.color.rgb * wave * 0.4
           + b7.uAccent.rgb * 0.25;
  fragColor = vec4(clamp(col, 0.0, 1.0), 1.0);
}
"#;
    let cases: [(&str, &str, &str); 5] = [
        ("aces", VS_UV2, ACES_FS),
        ("msdf_text", MSDF_TEXT_VS, MSDF_TEXT_FS),
        ("heat_splat", HEAT_SPLAT_VS, HEAT_SPLAT_FS),
        ("heat_display", VS_UV2, HEAT_DISPLAY_FS),
        ("toon_main", TOON_VS, TOON_MAIN_FS),
    ];
    for (name, vs, fs) in cases {
        let prog = compile_and_link(vs, fs, GlApi::WebGl2, &[]).expect("links");
        let kernel = recognize(&prog, true)
            .unwrap_or_else(|| panic!("{name} must be recognized as a native kernel"));
        assert!(
            matches!(kernel, NativeFragKernel::Micro(_)),
            "{name} must be a micro tape"
        );
        check_kernel_parity(&prog, &kernel, 64);
    }
    let ubo = compile_and_link(UBO_VS, UBO_FS, GlApi::WebGl2, &[]).expect("ubo links");
    assert_eq!(
        recognize_opts(&ubo, true, true),
        None,
        "setup-heavy UBO must stay on the VM"
    );
    let fxaa = compile_and_link(VS_UV2, FXAA_FS, GlApi::WebGl2, &[]).expect("fxaa links");
    assert_eq!(
        recognize_opts(&fxaa, true, true),
        None,
        "branching FXAA must stay on the VM"
    );
    let msdf_ui =
        compile_and_link(MSDF_UI_VS, MSDF_UI_FS, GlApi::WebGl2, &[]).expect("msdf ui links");
    assert_eq!(
        recognize_opts(&msdf_ui, true, true),
        None,
        "wide unfused MSDF UI must stay on the VM"
    );
}

#[test]
fn branching_shaders_stay_on_the_vm() {
    const VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
out vec2 vUv;
void main() { vUv = aPos * 0.5 + 0.5; gl_Position = vec4(aPos, 0.0, 1.0); }
"#;
    const TEX_FORMATS_PACKED_FS: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uT0;
uniform sampler2D uT1;
uniform sampler2D uT2;
uniform sampler2D uT3;
uniform sampler2D uT4;
uniform sampler2D uT5;
uniform sampler2D uT6;
uniform sampler2D uT7;
out vec4 fragColor;
void main() {
  vec2 tile = vUv * vec2(4.0, 2.0);
  int col = int(floor(tile.x));
  int row = int(floor(tile.y));
  vec2 uv = fract(tile) * 3.0;
  vec4 c;
  if (row == 0) {
    if (col == 0) c = texture(uT0, uv);
    else if (col == 1) c = texture(uT1, uv);
    else if (col == 2) c = texture(uT2, uv);
    else c = texture(uT3, uv);
  } else {
    if (col == 0) c = texture(uT4, uv);
    else if (col == 1) c = texture(uT5, uv);
    else if (col == 2) c = texture(uT6, uv);
    else c = texture(uT7, uv);
  }
  fragColor = vec4(c.rgb, 1.0);
}"#;
    const TEX_WRAP_MIRRORED_FS: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uS0;
uniform sampler2D uS1;
uniform sampler2D uS2;
uniform sampler2D uS3;
out vec4 fragColor;
void main() {
  vec2 uv = vUv * vec2(5.0, 4.0) + vec2(0.13, 0.27);
  vec4 c;
  if (vUv.x < 0.5) {
    if (vUv.y < 0.5) c = texture(uS0, uv);
    else c = texture(uS1, uv);
  } else {
    if (vUv.y < 0.5) c = texture(uS2, uv);
    else c = texture(uS3, uv);
  }
  fragColor = vec4(c.rgb, 1.0);
}"#;
    const FXAA_EARLY_EXIT_FS: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uScene;
uniform vec2 uTexel;
out vec4 fragColor;
void main() {
  vec3 c = texture(uScene, vUv).rgb;
  float l = dot(c, vec3(0.299, 0.587, 0.114));
  if (l < 0.05) {
    fragColor = vec4(c, 1.0);
    return;
  }
  vec3 n = texture(uScene, vUv + uTexel).rgb;
  vec3 s = texture(uScene, vUv - uTexel).rgb;
  fragColor = vec4(mix(c, (n + s) * 0.5, 0.5), 1.0);
}"#;
    for (name, fs) in [
        ("tex-formats-packed", TEX_FORMATS_PACKED_FS),
        ("tex-wrap-mirrored", TEX_WRAP_MIRRORED_FS),
        ("fxaa-early-exit", FXAA_EARLY_EXIT_FS),
    ] {
        let prog = compile_and_link(VS, fs, GlApi::WebGl2, &[]).expect("links");
        assert_eq!(
            recognize_opts(&prog, true, true),
            None,
            "{name} must stay on the VM so untaken branches skip their samples"
        );
    }
}

#[test]
fn vec_fmsub_select_un_and_scalar_transcendentals_match_the_vm() {
    const VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
out vec2 vUv;
void main() { vUv = aPos * 0.5 + 0.5; gl_Position = vec4(aPos, 0.0, 1.0); }
"#;
    const FS: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
out vec4 fragColor;
void main() {
  vec3 a = vec3(vUv, 1.0) * 2.5 - vec3(0.1, 0.2, 0.3);
  vec3 b = vec3(vUv.y, vUv.x, 0.5) * 1.5 - vec3(0.4, 0.5, 0.6);
  vec3 r = vUv.x > 0.5 ? a : b;
  vec3 p = vec3(vUv.x + 0.5, vUv.y + 0.5, 0.75);
  vec3 e = exp2(p * 0.5);
  vec3 q = fract(sqrt(e));
  float s = exp2(vUv.x) + log2(vUv.y + 1.0);
  fragColor = vec4(r * 0.5 + q * 0.25, s * 0.5);
}
"#;
    let prog = compile_and_link(VS, FS, GlApi::WebGl2, &[]).expect("links");
    let kernel = recognize(&prog, true).expect("synthetic ops recognized");
    let NativeFragKernel::Micro(tape) = kernel else {
        unreachable!()
    };
    let ops = &tape.ops[..tape.len as usize];
    let has = |kind: u8, fused: bool| {
        ops.iter()
            .any(|op| op.kind() & 0x1f == kind && (op.kind() & 0x80 != 0) == fused)
    };
    assert!(has(K_VFMADDS, true), "VecFmsubS must be present");
    assert!(has(K_SELECT, true), "VecSelect must be present");
    assert!(
        ops.iter().any(|op| {
            op.kind() & 0x80 != 0 && matches!(op.c(), EXT_VEXP2 | EXT_VFRACT | EXT_VSQRT)
        }),
        "VecUn ops must be present"
    );
    assert!(
        ops.iter()
            .any(|op| op.kind() == K_EXT && matches!(op.c(), EXT_EXP2 | EXT_LOG2)),
        "scalar Exp2/Log2 must be present"
    );
    check_kernel_parity(&prog, &kernel, 64);
}

#[test]
fn scalar_bin_helper_matches_lane16_ops_and_rejects_vectors() {
    let mut rng = Rng(0x9e37_79b9);
    let lane16 = |rng: &mut Rng| Lane16::from_array(core::array::from_fn(|_| rng.f32()));
    let mut base = [Lane16::zero(); MAX_TEMPS];
    for slot in &mut base {
        *slot = lane16(&mut rng);
    }
    let inputs = [lane16(&mut rng), lane16(&mut rng)];
    let uniforms = [rng.f32(), rng.f32()];
    let mut consts = [0.0f32; MAX_TAPE_CONSTS];
    consts[0] = rng.f32();
    consts[1] = rng.f32();
    type BinCase = (u8, fn(Lane16, Lane16) -> Lane16);
    let cases: [BinCase; 6] = [
        (K_ADD, |a, b| a.add(b)),
        (K_SUB, |a, b| a.sub(b)),
        (K_MUL, |a, b| a.mul(b)),
        (K_DIV, |a, b| a.div(b)),
        (K_MAX, |a, b| a.max(b)),
        (K_MIN, |a, b| a.min(b)),
    ];
    for (kind, op) in cases {
        let mut regs = base;
        let opcode = MicroOp::new(kind, 9, 3, 7, 0);
        assert!(tape_scalar_bin(
            &mut regs, &opcode, &inputs, &uniforms, &consts
        ));
        assert_eq!(bits(regs[9]), bits(op(base[3], base[7])));
        let mut regs = base;
        let opcode = MicroOp::new(kind, 10, 192, 7, 0);
        assert!(tape_scalar_bin(
            &mut regs, &opcode, &inputs, &uniforms, &consts
        ));
        assert_eq!(
            bits(regs[10]),
            bits(op(Lane16::splat_f32(consts[0]), base[7]))
        );
        let mut regs = base;
        let opcode = MicroOp::new(kind, 11, 64, 128, 0);
        assert!(tape_scalar_bin(
            &mut regs, &opcode, &inputs, &uniforms, &consts
        ));
        assert_eq!(
            bits(regs[11]),
            bits(op(inputs[0], Lane16::splat_f32(uniforms[0])))
        );
        let mut regs = base;
        let opcode = MicroOp::new(kind | (1 << 5), 12, 3, 7, 0);
        assert!(!tape_scalar_bin(
            &mut regs, &opcode, &inputs, &uniforms, &consts
        ));
    }
    let mut regs = base;
    let opcode = MicroOp::new(K_MOV, 12, 3, 7, 0);
    assert!(!tape_scalar_bin(
        &mut regs, &opcode, &inputs, &uniforms, &consts
    ));
}

#[test]
fn clamp_fusion_merges_max_then_min_when_the_max_dies() {
    let unused = [RVal::Unused; 4];
    let maxs = RawOp {
        kind: K_EXT,
        width: 3,
        dst: 2,
        lanes: 3,
        a: [RVal::Temp(0), RVal::Temp(1), RVal::Temp(2), RVal::Unused],
        b: [RVal::Const(0), RVal::Unused, RVal::Unused, RVal::Unused],
        c: unused,
        d: unused,
        du: RVal::Unused,
        dv: RVal::Unused,
        imm: EXT_VMAXS,
    };
    let mins = RawOp {
        kind: K_EXT,
        width: 3,
        dst: 5,
        lanes: 3,
        a: [RVal::Temp(2), RVal::Temp(3), RVal::Temp(4), RVal::Unused],
        b: [RVal::Const(1), RVal::Unused, RVal::Unused, RVal::Unused],
        c: unused,
        d: unused,
        du: RVal::Unused,
        dv: RVal::Unused,
        imm: EXT_VMINS,
    };
    let out_vals = [RVal::Temp(5), RVal::Temp(6), RVal::Temp(7), RVal::Unused];
    let mut raw = vec![maxs, mins];
    fuse_clamp_ops(&mut raw, &out_vals);
    assert_eq!(raw.len(), 1);
    let fused = raw[0];
    assert_eq!(fused.kind(), K_VCLAMPS);
    assert_eq!(fused.width, 3);
    assert_eq!(fused.lanes, 3);
    assert_eq!(fused.dst(), 5);
    assert_eq!(fused.a(), maxs.a());
    assert_eq!(fused.b(), maxs.b());
    assert_eq!(fused.c(), mins.b());
    let keep = RawOp {
        kind: K_ADD,
        width: 1,
        dst: 8,
        lanes: 1,
        a: [RVal::Temp(2), RVal::Unused, RVal::Unused, RVal::Unused],
        b: [RVal::Const(0), RVal::Unused, RVal::Unused, RVal::Unused],
        c: unused,
        d: unused,
        du: RVal::Unused,
        dv: RVal::Unused,
        imm: 0,
    };
    let mut raw = vec![maxs, mins, keep];
    fuse_clamp_ops(&mut raw, &out_vals);
    assert_eq!(raw.len(), 3);
    assert_eq!(raw[0].kind(), K_EXT);
    assert_eq!(raw[0].imm, EXT_VMAXS);
}

#[test]
fn vec_max_min_clamp_fuses_and_matches_the_vm() {
    const VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
out vec2 vUv;
void main() { vUv = aPos * 0.5 + 0.5; gl_Position = vec4(aPos, 0.0, 1.0); }
"#;
    const FS_FUSED: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uTex;
uniform float uT;
out vec4 fragColor;
void main() {
  vec3 c = texture(uTex, vUv).rgb;
  vec3 a = max(c * uT, 0.0);
  vec3 b = min(a, 1.0);
  fragColor = vec4(b, 1.0);
}
"#;
    const FS_LIVE: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uTex;
uniform float uT;
out vec4 fragColor;
void main() {
  vec3 c = texture(uTex, vUv).rgb;
  vec3 a = max(c * uT, 0.0);
  vec3 b = min(a, 1.0);
  fragColor = vec4(b + a * 0.5, 1.0);
}
"#;
    let fused = compile_and_link(VS, FS_FUSED, GlApi::WebGl2, &[]).expect("links");
    let kernel = recognize(&fused, true).expect("fused recognized");
    let NativeFragKernel::Micro(tape) = kernel else {
        unreachable!()
    };
    let ops = &tape.ops[..tape.len as usize];
    assert!(
        ops.iter().any(|op| op.kind() & 0x9f == K_VCLAMPS),
        "max+min must fuse into clamp"
    );
    assert!(
        !ops.iter()
            .any(|op| op.kind() & 0x9f == K_EXT && matches!(op.c(), EXT_VMAXS | EXT_VMINS)),
        "fused max/min must not remain"
    );
    check_kernel_parity(&fused, &kernel, 64);
    let live = compile_and_link(VS, FS_LIVE, GlApi::WebGl2, &[]).expect("links");
    let kernel = recognize(&live, true).expect("live recognized");
    let NativeFragKernel::Micro(tape) = kernel else {
        unreachable!()
    };
    let ops = &tape.ops[..tape.len as usize];
    assert!(ops
        .iter()
        .any(|op| op.kind() & 0x9f == K_EXT && op.c() == EXT_VMAXS));
    assert!(ops
        .iter()
        .any(|op| op.kind() & 0x9f == K_EXT && op.c() == EXT_VMINS));
    check_kernel_parity(&live, &kernel, 64);
}

const SKIN_PCF_GROUND_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
uniform mat4 uViewProj;
uniform mat4 uModel;
uniform mat4 uLightViewProj;
out vec3 vWorld;
out vec4 vShadowCoord;
void main() {
  vec4 world = uModel * vec4(aPos, 1.0);
  vWorld = world.xyz;
  vShadowCoord = uLightViewProj * world;
  gl_Position = uViewProj * world;
}"#;

const SKIN_PCF_GROUND_FS: &str = r#"#version 300 es
precision highp float;
in vec3 vWorld;
in vec4 vShadowCoord;
uniform sampler2D uShadowMap;
uniform vec3 uLightPos;
uniform vec3 uEye;
uniform vec3 uBaseColor;
out vec4 fragColor;
float interleavedGradientNoise(vec2 p) {
  vec3 magic = vec3(0.06711056, 0.00583715, 52.9829189);
  return fract(magic.z * fract(dot(p, magic.xy)));
}
float unpackDepth(vec4 v) {
  return dot(v, vec4(1.0, 1.0 / 255.0, 1.0 / 65025.0, 1.0 / 16581375.0));
}
float pcf5(vec3 proj, float bias, vec2 fragCoord) {
  vec2 texel = vec2(1.0 / 256.0);
  float angle = interleavedGradientNoise(fragCoord) * 6.2831853;
  float s = sin(angle);
  float c = cos(angle);
  vec2 r = vec2(c, s) * texel * 1.5;
  float sum = 0.0;
  sum += step(proj.z - bias, unpackDepth(texture(uShadowMap, proj.xy)));
  sum += step(proj.z - bias, unpackDepth(texture(uShadowMap, proj.xy + vec2(r.x, r.y))));
  sum += step(proj.z - bias, unpackDepth(texture(uShadowMap, proj.xy + vec2(-r.y, r.x))));
  sum += step(proj.z - bias, unpackDepth(texture(uShadowMap, proj.xy + vec2(-r.x, -r.y))));
  sum += step(proj.z - bias, unpackDepth(texture(uShadowMap, proj.xy + vec2(r.y, -r.x))));
  return sum * 0.2;
}
void main() {
  vec3 N = normalize(vec3(0.0, 1.0, 0.0));
  vec3 L = normalize(uLightPos - vWorld);
  vec3 V = normalize(uEye - vWorld);
  vec3 H = normalize(L + V);
  float diff = max(dot(N, L), 0.0);
  float sp = max(dot(N, H), 0.0);
  sp = sp * sp;
  sp = sp * sp;
  sp = sp * sp;
  vec3 proj = vShadowCoord.xyz / vShadowCoord.w;
  proj = proj * 0.5 + 0.5;
  float shadow = pcf5(proj, 0.003, gl_FragCoord.xy);
  vec3 col = uBaseColor * (0.15 + 0.85 * diff * shadow) + vec3(0.3, 0.32, 0.35) * sp * shadow;
  fragColor = vec4(col, 1.0);
}"#;

const DEFERRED_LIGHT_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
uniform mat4 uProj;
uniform mat4 uModel;
void main() {
  gl_Position = uProj * uModel * vec4(aPos, 1.0);
}"#;

const DEFERRED_LIGHT_FS: &str = r#"#version 300 es
precision highp float;
uniform sampler2D uAlbedo;
uniform sampler2D uNormalPos;
uniform vec2 uInvRes;
uniform vec2 uProjScale;
uniform vec3 uLightPosView;
uniform vec3 uLightDir;
uniform vec3 uLightColor;
uniform float uRange;
uniform float uCosInner;
uniform float uCosOuter;
out vec4 fragColor;
void main() {
  vec2 uv = gl_FragCoord.xy * uInvRes;
  vec4 albedo = texture(uAlbedo, uv);
  if (albedo.a < 0.5) {
    discard;
  }
  vec4 np = texture(uNormalPos, uv);
  float d = np.a;
  vec2 ndc = uv * 2.0 - 1.0;
  vec3 p = vec3(ndc.x * d / uProjScale.x, ndc.y * d / uProjScale.y, -d);
  vec3 N = normalize(np.xyz);
  vec3 toLight = uLightPosView - p;
  float dist = length(toLight);
  vec3 L = toLight / max(dist, 0.0001);
  float att = clamp(1.0 - dist / uRange, 0.0, 1.0);
  att *= att;
  vec3 fromLight = -L;
  float cosAngle = dot(fromLight, uLightDir);
  float spot = smoothstep(uCosOuter, uCosInner, cosAngle);
  float diff = max(dot(N, L), 0.0);
  float halo = max(dot(N, L) * 0.5 + 0.5, 0.0);
  vec3 contrib = albedo.rgb * uLightColor * (diff + 0.15 * halo) * att * spot;
  fragColor = vec4(contrib, 0.0);
}"#;

const GLASS_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
uniform mat4 uViewProj;
uniform mat4 uModel;
uniform mat3 uNormalMat;
out vec3 vWorld;
out vec3 vNormal;
void main() {
  vec4 world = uModel * vec4(aPos, 1.0);
  vWorld = world.xyz;
  vNormal = uNormalMat * aNormal;
  gl_Position = uViewProj * vec4(aPos, 1.0);
}"#;

const GLASS_FS: &str = r#"#version 300 es
precision highp float;
in vec3 vWorld;
in vec3 vNormal;
uniform samplerCube uEnv;
uniform vec3 uEye;
uniform vec3 uLightDir;
uniform float uIor;
out vec4 fragColor;
void main() {
  vec3 N = normalize(vNormal);
  vec3 V = normalize(uEye - vWorld);
  vec3 I = -V;
  float ndv = max(dot(N, V), 0.0);
  vec3 refrR = refract(I, N, 1.0 / (uIor - 0.06));
  vec3 refrG = refract(I, N, 1.0 / uIor);
  vec3 refrB = refract(I, N, 1.0 / (uIor + 0.06));
  vec3 refrCol = vec3(
    texture(uEnv, refrR).r,
    texture(uEnv, refrG).g,
    texture(uEnv, refrB).b
  );
  vec3 R = reflect(I, N);
  vec3 reflCol = texture(uEnv, R).rgb;
  float fresnel = 0.04 + 0.96 * pow(1.0 - ndv, 5.0);
  vec3 col = mix(refrCol * 1.15, reflCol, fresnel);
  vec3 L = normalize(uLightDir);
  vec3 H = normalize(L + V);
  float spec = pow(max(dot(N, H), 0.0), 72.0);
  col += vec3(1.0, 0.98, 0.94) * spec * 1.4;
  float alpha = clamp(0.42 + fresnel * 0.5 + spec, 0.0, 1.0);
  fragColor = vec4(col * alpha, alpha);
}"#;

fn webgl2_program(vs: &str, fs: &str, attribs: &[(&str, u32)]) -> CompiledProgram {
    let attrs: Vec<(String, u32)> = attribs
        .iter()
        .map(|&(name, loc)| (name.to_string(), loc))
        .collect();
    compile_and_link(vs, fs, GlApi::WebGl2, &attrs).expect("program links")
}

#[allow(clippy::too_many_arguments)]
fn ctx_eval_parity(
    prog: &CompiledProgram,
    kernel: &NativeFragKernel,
    vm: &mut ShaderVm,
    inputs: &[Lane16],
    uniforms: &[f32],
    frag_x: Lane16,
    frag_y: Lane16,
    active: Lane16,
) -> ([[Lane16; 4]; 1], [[Lane16; 4]; 1], u16) {
    let sampler = GradientSampler;
    let builtins = FragmentBuiltins {
        frag_coord_x: frag_x,
        frag_coord_y: frag_y,
        frag_coord_z: Lane16::splat_f32(0.5),
        frag_coord_w: Lane16::splat_f32(1.0),
        front_facing: Lane16::all_ones(),
        point_coord_x: Lane16::zero(),
        point_coord_y: Lane16::zero(),
    };
    let aux = TapeAux {
        frag_x: &frag_x.0,
        frag_y: &frag_y.0,
        deriv_scale: 1.0,
    };
    vm.init_draw(&prog.fs, uniforms, &sampler);
    let mut vm_out = [[Lane16::zero(); 4]; 1];
    let alive = vm.exec_fragment(
        &prog.fs,
        uniforms,
        &sampler,
        &builtins,
        inputs,
        active,
        &mut vm_out,
    );
    let mut native_out = [[Lane16::zero(); 4]; 1];
    let mut discard_mask = 0u16;
    let mut regs = [Lane16::zero(); 32];
    let ok = if kernel.uses_discard() {
        kernel.eval_color_discard_ctx(
            inputs,
            uniforms,
            &sampler,
            active,
            &mut native_out,
            &mut discard_mask,
            &mut regs,
            Some(&aux),
        )
    } else {
        kernel.eval_color_ctx(
            inputs,
            uniforms,
            &sampler,
            active,
            &mut native_out,
            &mut regs,
            Some(&aux),
        )
    };
    assert!(ok, "native kernel fell back to the VM");
    let active_bits = lane16_bits(active);
    if kernel.uses_discard() {
        let want = active_bits & !lane16_bits(alive);
        assert_eq!(discard_mask, want, "discard mask differs from the VM");
    }
    for ch in 0..4 {
        let native = bits(native_out[0][ch]);
        let expected = bits(vm_out[0][ch]);
        for lane in 0..16 {
            if active_bits & (1 << lane) == 0 || discard_mask & (1 << lane) != 0 {
                continue;
            }
            assert_eq!(native[lane], expected[lane], "channel {ch} lane {lane}");
        }
    }
    (vm_out, native_out, discard_mask)
}

fn ctx_parity(prog: &CompiledProgram, kernel: &NativeFragKernel, rounds: u32) -> bool {
    let mut rng = Rng(0x7f4a_7c15);
    let mut vm = ShaderVm::new();
    let mut saw_discard = false;
    for round in 0..rounds {
        let frag_x = Lane16::from_array(core::array::from_fn(|lane| {
            (round as f32 * 0.37 + lane as f32 * 1.13) % 97.0 + 0.5
        }));
        let frag_y = Lane16::from_array(core::array::from_fn(|lane| {
            (round as f32 * 0.21 + lane as f32 * 0.73) % 89.0 + 0.25
        }));
        let uniforms = uniforms_for(prog, &mut rng);
        let inputs = inputs_for(prog, &mut rng);
        let active = if round % 3 == 0 {
            mask_from_bits(0x3653)
        } else {
            Lane16::all_ones()
        };
        let (_, _, mask) = ctx_eval_parity(
            prog, kernel, &mut vm, &inputs, &uniforms, frag_x, frag_y, active,
        );
        saw_discard |= mask != 0;
    }
    saw_discard
}

#[test]
fn skinning_pcf_ground_is_a_micro_tape_and_matches_the_vm() {
    let prog = webgl2_program(SKIN_PCF_GROUND_VS, SKIN_PCF_GROUND_FS, &[("aPos", 0)]);
    let kernel = recognize(&prog, true).expect("skinning ground recognized");
    let NativeFragKernel::Micro(tape) = kernel else {
        panic!("expected a micro tape");
    };
    assert!(tape.uses_aux());
    assert!(usize::from(tape.len) <= MAX_TAPE_OPS);
    assert!(
        tape.num_temps <= 16,
        "skinning ground temps={}",
        tape.num_temps
    );
    ctx_parity(&prog, &kernel, 24);
    assert_eq!(prog.total_varying_slots, 7);
    let mut rng = Rng(0x51ed_270b);
    let uniforms = uniforms_for(&prog, &mut rng);
    let frag_x = Lane16::from_array(core::array::from_fn(|lane| 12.5 + lane as f32 * 0.75));
    let frag_y = Lane16::from_array(core::array::from_fn(|lane| 30.25 - lane as f32 * 0.5));
    let mut vm = ShaderVm::new();
    let mut colors = Vec::new();
    for z in [-2.0f32, 4.0] {
        let mut inputs = inputs_for(&prog, &mut rng);
        inputs[3] = Lane16::splat_f32(0.25);
        inputs[4] = Lane16::splat_f32(0.5);
        inputs[5] = Lane16::splat_f32(z);
        inputs[6] = Lane16::splat_f32(1.0);
        let (_, native_out, _) = ctx_eval_parity(
            &prog,
            &kernel,
            &mut vm,
            &inputs,
            &uniforms,
            frag_x,
            frag_y,
            Lane16::all_ones(),
        );
        colors.push([
            bits(native_out[0][0]),
            bits(native_out[0][1]),
            bits(native_out[0][2]),
        ]);
    }
    assert_ne!(colors[0], colors[1], "shadow hit and miss must differ");
}

#[test]
fn deferred_spotlights_light_pass_packs_16_temps_and_matches_the_vm() {
    let prog = webgl2_program(DEFERRED_LIGHT_VS, DEFERRED_LIGHT_FS, &[("aPos", 0)]);
    assert_eq!(
        recognize(&prog, true),
        None,
        "default recognize rejects discard"
    );
    let kernel = recognize_opts(&prog, true, true).expect("discard light pass recognized");
    let NativeFragKernel::Micro(tape) = kernel else {
        panic!("expected a micro tape");
    };
    assert!(tape.has_discard());
    assert!(tape.uses_aux());
    assert!(
        tape.num_temps <= 16,
        "deferred light temps={}",
        tape.num_temps
    );
    assert!(
        ctx_parity(&prog, &kernel, 24),
        "light pass must discard lanes"
    );
}

#[test]
fn env_refract_glass_is_a_micro_tape_and_matches_the_vm() {
    let prog = webgl2_program(GLASS_VS, GLASS_FS, &[("aPos", 0), ("aNormal", 1)]);
    let kernel = recognize(&prog, true).expect("glass recognized");
    let NativeFragKernel::Micro(tape) = kernel else {
        panic!("expected a micro tape");
    };
    assert!(usize::from(tape.len) <= MAX_TAPE_OPS);
    assert!(usize::from(tape.num_temps) <= MAX_TEMPS);
    ctx_parity(&prog, &kernel, 16);
}

#[test]
fn sixteen_plus_live_temps_stay_on_the_wide_tape_and_match_the_vm() {
    const VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
out vec3 vA;
out vec3 vB;
void main() {
  vA = aNormal;
  vB = aPos;
  gl_Position = vec4(aPos, 1.0);
}"#;
    const FS: &str = r#"#version 300 es
precision highp float;
in vec3 vA;
in vec3 vB;
out vec4 fragColor;
void main() {
  vec3 a0 = normalize(vA);
  vec3 a1 = normalize(vB);
  vec3 a2 = normalize(vA + vB);
  vec3 a3 = normalize(vA - vB);
  vec3 a4 = normalize(vA * 1.3 + vB * 0.7);
  vec3 a5 = normalize(vA * 0.7 - vB * 1.3);
  vec3 s = a0 * 1.0 + a1 * 2.0 + a2 * 3.0 + a3 * 4.0 + a4 * 5.0 + a5 * 6.0;
  fragColor = vec4(s, 1.0);
}"#;
    let prog = webgl2_program(VS, FS, &[("aPos", 0), ("aNormal", 1)]);
    let kernel = recognize(&prog, true).expect("wide shader recognized");
    let NativeFragKernel::Micro(tape) = kernel else {
        panic!("expected a micro tape");
    };
    assert!(
        tape.num_temps > 16,
        "negative control must need >16 live temps, got {}",
        tape.num_temps
    );
    assert!(usize::from(tape.num_temps) <= MAX_TEMPS);
    check_kernel_parity(&prog, &kernel, 32);
}
