// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

#[test]
fn fast_sample_lod_and_texel_fetch_match_exec_sample() {
    // The direct `Tag::Sample2DLod`/`Tag::TexelFetch2D` writes must match `exec_sample` for a
    // live batch, a partially active batch, an input inside the output window, and a window
    // that does not fit the packed form.
    let cases = [
        Op::Sample2DLod {
            dst: 0,
            sampler: 0,
            u: 10,
            v: 11,
            lod: 12,
        },
        Op::Sample2DLod {
            dst: 10,
            sampler: 0,
            u: 10,
            v: 11,
            lod: 12,
        },
        Op::Sample2DLod {
            dst: 11,
            sampler: 0,
            u: 10,
            v: 11,
            lod: 12,
        },
        Op::Sample2DLod {
            dst: 253,
            sampler: 0,
            u: 10,
            v: 11,
            lod: 12,
        },
        Op::TexelFetch2D {
            dst: 0,
            sampler: 0,
            x: 10,
            y: 11,
            lod: 12,
        },
        Op::TexelFetch2D {
            dst: 12,
            sampler: 0,
            x: 10,
            y: 11,
            lod: 12,
        },
        Op::TexelFetch2D {
            dst: 0,
            sampler: 0,
            x: 253,
            y: 11,
            lod: 12,
        },
        Op::TexelFetch2D {
            dst: 253,
            sampler: 0,
            x: 10,
            y: 11,
            lod: 12,
        },
    ];
    let partial = lanes(|i| i as f32).lt(Lane16::splat_f32(7.0));
    let initial: [Lane16; FAST_REG_CAP] =
        core::array::from_fn(|r| lanes(|i| (r * 16 + i) as f32 + 0.5));
    let sampler = EchoSampler;
    let ctx = Ctx {
        uniforms: &[],
        samplers: &sampler,
        builtins: &[],
        inputs: &[],
        const_pool: &[],
        fragment: true,
        deriv_scale: 1.0,
    };
    for op in cases {
        for active in [Lane16::all_ones(), partial] {
            let mut expected = initial;
            exec_sample(&mut expected, &ctx, &active, op);
            let mut actual = initial;
            let mut compiled = Vec::new();
            assert!(fast_op::compile(&[op], &mut compiled), "{op:?}");
            let want = match op {
                Op::Sample2DLod { dst, .. } if dst < FAST_REG_CAP as u16 - 3 => {
                    fast_op::Tag::Sample2DLod
                }
                Op::TexelFetch2D { dst, .. } if dst < FAST_REG_CAP as u16 - 3 => {
                    fast_op::Tag::TexelFetch2D
                }
                _ => fast_op::Tag::Sample,
            };
            assert_eq!(compiled[0].tag(), want, "{op:?}");
            let mut vert = [Lane16::zero(); 4];
            let mut frag = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
            let mut outs = Outs {
                vert: Some(&mut vert),
                frag: Some(&mut frag),
            };
            fast_op::run(
                &compiled,
                &[op],
                FastRegs(&mut actual),
                &mut LaneMasks::new(),
                &ctx,
                &mut outs,
                active,
            );
            for (a, e) in actual.into_iter().zip(expected) {
                assert_eq!(bits(a), bits(e), "{op:?}");
            }
        }
    }
}

/// Sampler that counts 16-wide vs per-quad calls and fills active lanes from its inputs.
struct CountingSampler {
    batch_2d: core::cell::Cell<u32>,
    quad_2d: core::cell::Cell<u32>,
    batch_lod: core::cell::Cell<u32>,
    quad_lod: core::cell::Cell<u32>,
    batch_fetch: core::cell::Cell<u32>,
    quad_fetch: core::cell::Cell<u32>,
    batch_shadow: core::cell::Cell<u32>,
}

impl CountingSampler {
    fn new() -> Self {
        Self {
            batch_2d: core::cell::Cell::new(0),
            quad_2d: core::cell::Cell::new(0),
            batch_lod: core::cell::Cell::new(0),
            quad_lod: core::cell::Cell::new(0),
            batch_fetch: core::cell::Cell::new(0),
            quad_fetch: core::cell::Cell::new(0),
            batch_shadow: core::cell::Cell::new(0),
        }
    }
}

fn counted_batch(active: &Lane16, sum: Lane16) -> [Lane16; 4] {
    core::array::from_fn(|c| {
        Lane16::select(
            *active,
            sum.add(Lane16::splat_f32(c as f32)),
            Lane16::splat_f32(-999.0),
        )
    })
}

impl TextureSampler for CountingSampler {
    fn sample_2d(&self, _sampler: u8, u: Lane4, v: Lane4) -> [Lane4; 4] {
        self.quad_2d.set(self.quad_2d.get() + 1);
        [u, v, u.add(v), Lane4::splat_f32(1.0)]
    }

    fn sample_2d_lod(&self, _sampler: u8, u: Lane4, v: Lane4, lod: Lane4) -> [Lane4; 4] {
        self.quad_lod.set(self.quad_lod.get() + 1);
        [u, v, lod, Lane4::splat_f32(1.0)]
    }

    fn sample_cube(&self, _sampler: u8, x: Lane4, y: Lane4, z: Lane4) -> [Lane4; 4] {
        [x, y, z, Lane4::splat_f32(1.0)]
    }

    fn texel_fetch_2d(&self, _sampler: u8, x: Lane4, y: Lane4, lod: Lane4) -> [Lane4; 4] {
        self.quad_fetch.set(self.quad_fetch.get() + 1);
        [x, y, lod, Lane4::splat_f32(1.0)]
    }

    fn texture_size_2d(&self, _sampler: u8, _lod: i32) -> (f32, f32) {
        (1.0, 1.0)
    }

    fn sample_2d_16(
        &self,
        _sampler: u8,
        u: &Lane16,
        v: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.batch_2d.set(self.batch_2d.get() + 1);
        *out = counted_batch(active, u.add(*v));
    }

    fn sample_2d_lod_16(
        &self,
        _sampler: u8,
        u: &Lane16,
        v: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.batch_lod.set(self.batch_lod.get() + 1);
        *out = counted_batch(active, u.add(*v).add(*lod));
    }

    fn texel_fetch_2d_16(
        &self,
        _sampler: u8,
        x: &Lane16,
        y: &Lane16,
        lod: &Lane16,
        active: &Lane16,
        out: &mut [Lane16; 4],
    ) {
        self.batch_fetch.set(self.batch_fetch.get() + 1);
        *out = counted_batch(active, x.add(*y).add(*lod));
    }

    fn sample_2d_shadow_16(
        &self,
        _slot: usize,
        u: &Lane16,
        v: &Lane16,
        ref_z: &Lane16,
        active: &Lane16,
    ) -> Lane16 {
        self.batch_shadow.set(self.batch_shadow.get() + 1);
        Lane16::select(*active, u.add(*v).add(*ref_z), Lane16::splat_f32(-999.0))
    }
}

fn run_fast_sampler(
    op: Op,
    initial: &[Lane16; FAST_REG_CAP],
    active: Lane16,
    sampler: &CountingSampler,
) -> [Lane16; FAST_REG_CAP] {
    let ctx = Ctx {
        uniforms: &[],
        samplers: sampler,
        builtins: &[],
        inputs: &[],
        const_pool: &[],
        fragment: true,
        deriv_scale: 1.0,
    };
    let mut compiled = Vec::new();
    assert!(fast_op::compile(&[op], &mut compiled), "{op:?}");
    let mut actual = *initial;
    let mut vert = [Lane16::zero(); 4];
    let mut frag = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    let mut outs = Outs {
        vert: Some(&mut vert),
        frag: Some(&mut frag),
    };
    fast_op::run(
        &compiled,
        &[op],
        FastRegs(&mut actual),
        &mut LaneMasks::new(),
        &ctx,
        &mut outs,
        active,
    );
    actual
}

fn partial_sampler_state() -> ([Lane16; FAST_REG_CAP], Lane16) {
    let active_lanes = [
        true, false, true, false, false, true, false, true, false, false, false, false, true, true,
        false, false,
    ];
    let active = Lane16([
        Lane4::mask_from_bools([
            active_lanes[0],
            active_lanes[1],
            active_lanes[2],
            active_lanes[3],
        ]),
        Lane4::mask_from_bools([
            active_lanes[4],
            active_lanes[5],
            active_lanes[6],
            active_lanes[7],
        ]),
        Lane4::mask_from_bools([
            active_lanes[8],
            active_lanes[9],
            active_lanes[10],
            active_lanes[11],
        ]),
        Lane4::mask_from_bools([
            active_lanes[12],
            active_lanes[13],
            active_lanes[14],
            active_lanes[15],
        ]),
    ]);
    let initial: [Lane16; FAST_REG_CAP] = core::array::from_fn(|r| {
        Lane16::from_array(core::array::from_fn(|i| {
            let sentinel = match i % 4 {
                0 => f32::NAN,
                1 => f32::INFINITY,
                2 => 1.0e30,
                _ => -1.0e30,
            };
            let value = ((r * 13 + i) as f32) * 0.25 - 3.0;
            if active_lanes[i] {
                value
            } else {
                sentinel
            }
        }))
    });
    (initial, active)
}

#[test]
fn partial_sample_lod_and_texel_fetch_use_batch_samplers_and_keep_inactive_lanes() {
    let (initial, active) = partial_sampler_state();
    let cases = [
        (
            Op::Sample2DLod {
                dst: 0,
                sampler: 0,
                u: 10,
                v: 11,
                lod: 12,
            },
            [10u16, 11, 12],
        ),
        (
            Op::Sample2DLod {
                dst: 10,
                sampler: 0,
                u: 10,
                v: 11,
                lod: 12,
            },
            [10u16, 11, 12],
        ),
        (
            Op::TexelFetch2D {
                dst: 0,
                sampler: 0,
                x: 10,
                y: 11,
                lod: 12,
            },
            [10u16, 11, 12],
        ),
        (
            Op::TexelFetch2D {
                dst: 10,
                sampler: 0,
                x: 10,
                y: 11,
                lod: 12,
            },
            [10u16, 11, 12],
        ),
    ];
    for (op, [a, b, c]) in cases {
        let sampler = CountingSampler::new();
        let actual = run_fast_sampler(op, &initial, active, &sampler);
        let dst = match op {
            Op::Sample2DLod { dst, .. } | Op::TexelFetch2D { dst, .. } => usize::from(dst),
            _ => unreachable!(),
        };
        let sum = initial[usize::from(a)]
            .add(initial[usize::from(b)])
            .add(initial[usize::from(c)]);
        for ch in 0..4 {
            let want = Lane16::select(
                active,
                sum.add(Lane16::splat_f32(ch as f32)),
                initial[dst + ch],
            );
            assert_eq!(bits(actual[dst + ch]), bits(want), "{op:?} channel {ch}");
        }
        for r in 0..FAST_REG_CAP {
            if r < dst || r >= dst + 4 {
                assert_eq!(bits(actual[r]), bits(initial[r]), "{op:?} reg {r}");
            }
        }
        match op {
            Op::Sample2DLod { .. } => {
                assert_eq!(sampler.batch_lod.get(), 1, "{op:?}");
                assert_eq!(sampler.quad_lod.get(), 0, "{op:?}");
            }
            Op::TexelFetch2D { .. } => {
                assert_eq!(sampler.batch_fetch.get(), 1, "{op:?}");
                assert_eq!(sampler.quad_fetch.get(), 0, "{op:?}");
            }
            _ => unreachable!(),
        }
    }
}

#[test]
fn dead_batch_samples_skip_the_sampler_and_keep_every_register() {
    let (initial, _) = partial_sampler_state();
    let dead = Lane16::zero();
    let cases = [
        Op::Sample2DLod {
            dst: 0,
            sampler: 0,
            u: 10,
            v: 11,
            lod: 12,
        },
        Op::TexelFetch2D {
            dst: 0,
            sampler: 0,
            x: 10,
            y: 11,
            lod: 12,
        },
        Op::Sample2D {
            dst: 0,
            sampler: 0,
            u: 10,
            v: 11,
        },
        Op::Sample2DShadow {
            dst: 0,
            sampler: 0,
            u: 10,
            v: 11,
            ref_z: 12,
        },
    ];
    for op in cases {
        let sampler = CountingSampler::new();
        let actual = run_fast_sampler(op, &initial, dead, &sampler);
        assert_eq!(sampler.batch_2d.get(), 0, "{op:?}");
        assert_eq!(sampler.quad_2d.get(), 0, "{op:?}");
        assert_eq!(sampler.batch_lod.get(), 0, "{op:?}");
        assert_eq!(sampler.quad_lod.get(), 0, "{op:?}");
        assert_eq!(sampler.batch_fetch.get(), 0, "{op:?}");
        assert_eq!(sampler.quad_fetch.get(), 0, "{op:?}");
        assert_eq!(sampler.batch_shadow.get(), 0, "{op:?}");
        for r in 0..FAST_REG_CAP {
            assert_eq!(bits(actual[r]), bits(initial[r]), "{op:?} reg {r}");
        }
    }
}

#[test]
fn partial_sample_lod_16_matches_scalar_texture_reference_with_nan_inactive_lanes() {
    use crate::texture::{
        BoundSamplers, FilterMode, MipFilterMode, SamplerState, TexDataType, TexFormat, Texture,
        TextureTarget, UnpackParams, WrapMode,
    };
    let mut tex = Texture::new(TextureTarget::Tex2D);
    for (level, size) in [(0usize, 16u32), (1, 8), (2, 4)] {
        let count = (size * size * 4) as usize;
        let data: Vec<u8> = (0..count)
            .map(|i| ((i * 7 + level * 31) & 0xff) as u8)
            .collect();
        tex.upload_2d(
            0,
            level,
            size,
            size,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(&data),
            UnpackParams::default(),
        )
        .expect("upload level");
    }
    let (initial, active) = partial_sampler_state();
    let base = SamplerState {
        min_filter: FilterMode::Linear,
        mip_filter: MipFilterMode::Linear,
        mag_filter: FilterMode::Linear,
        wrap_s: WrapMode::ClampToEdge,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    let states = [
        base,
        SamplerState {
            wrap_s: WrapMode::Repeat,
            wrap_t: WrapMode::Repeat,
            ..base
        },
    ];
    for state in states {
        let samplers = BoundSamplers {
            units: [Some((&tex, state)); crate::shader::ir::MAX_SAMPLERS],
            plans: [None; crate::shader::ir::MAX_SAMPLERS],
        };
        let op = Op::Sample2DLod {
            dst: 0,
            sampler: 0,
            u: 10,
            v: 11,
            lod: 12,
        };
        let ctx = Ctx {
            uniforms: &[],
            samplers: &samplers,
            builtins: &[],
            inputs: &[],
            const_pool: &[],
            fragment: true,
            deriv_scale: 1.0,
        };
        let mut compiled = Vec::new();
        assert!(fast_op::compile(&[op], &mut compiled), "{op:?}");
        let mut actual = initial;
        let mut vert = [Lane16::zero(); 4];
        let mut frag = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
        let mut outs = Outs {
            vert: Some(&mut vert),
            frag: Some(&mut frag),
        };
        fast_op::run(
            &compiled,
            &[op],
            FastRegs(&mut actual),
            &mut LaneMasks::new(),
            &ctx,
            &mut outs,
            active,
        );
        let mut expected = initial;
        for q in 0..4 {
            if !active.0[q].mask_any() {
                continue;
            }
            let out =
                samplers.sample_2d_lod(0, initial[10].0[q], initial[11].0[q], initial[12].0[q]);
            for c in 0..4 {
                expected[c].0[q] = Lane4::select(active.0[q], out[c], expected[c].0[q]);
            }
        }
        for r in 0..FAST_REG_CAP {
            assert_eq!(bits(actual[r]), bits(expected[r]), "reg {r} {state:?}");
        }
    }
}

#[test]
fn partial_sample_2d_and_shadow_keep_inactive_lanes() {
    let (initial, active) = partial_sampler_state();
    let sum = initial[10].add(initial[11]);
    for op in [
        Op::Sample2D {
            dst: 0,
            sampler: 0,
            u: 10,
            v: 11,
        },
        Op::Sample2D {
            dst: 10,
            sampler: 0,
            u: 10,
            v: 11,
        },
    ] {
        let sampler = CountingSampler::new();
        let actual = run_fast_sampler(op, &initial, active, &sampler);
        let dst = match op {
            Op::Sample2D { dst, .. } => usize::from(dst),
            _ => unreachable!(),
        };
        for ch in 0..4 {
            let value = sum.add(Lane16::splat_f32(ch as f32));
            let want = Lane16::select(active, value, initial[dst + ch]);
            assert_eq!(bits(actual[dst + ch]), bits(want), "{op:?} channel {ch}");
        }
        assert_eq!(sampler.batch_2d.get(), 1, "{op:?}");
        assert_eq!(sampler.quad_2d.get(), 0, "{op:?}");
    }

    let op = Op::Sample2DShadow {
        dst: 0,
        sampler: 0,
        u: 10,
        v: 11,
        ref_z: 12,
    };
    let sampler = CountingSampler::new();
    let actual = run_fast_sampler(op, &initial, active, &sampler);
    let want = Lane16::select(active, sum.add(initial[12]), initial[0]);
    assert_eq!(bits(actual[0]), bits(want), "{op:?}");
    for r in 1..FAST_REG_CAP {
        assert_eq!(bits(actual[r]), bits(initial[r]), "{op:?} reg {r}");
    }
    assert_eq!(sampler.batch_shadow.get(), 1, "{op:?}");
}

#[test]
fn partial_mask_return_vec4_at_depth_zero_matches_the_wide_stream() {
    // `if (x < 8) { gl_FragColor = a; return; } gl_FragColor = b; return;`: the last return
    // sits at mask depth 0 with `active == alive`, so its direct write must match the wide
    // interpreter for a full batch and for a batch that leaves lanes outside the mask.
    let ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::Lt { dst: 1, a: 0, b: 2 },
        Op::MaskPush { cond: 1, skip: 6 },
        Op::Mov { dst: 4, src: 3 },
        Op::Mov { dst: 5, src: 3 },
        Op::ReturnVec4 { src: 4 },
        Op::MaskPop,
        Op::Mov { dst: 4, src: 6 },
        Op::Mov { dst: 5, src: 6 },
        Op::ReturnVec4 { src: 4 },
    ];
    let consts = vec![(2, 8.0), (3, 1.0), (6, 2.0)];
    let inputs = vec![lanes(|i| i as f32)];
    let fast = shader(ops.clone(), 8, consts.clone());
    let wide = shader(ops, 300, consts);
    let full = Lane16::all_ones();
    let partial = lanes(|i| i as f32).lt(Lane16::splat_f32(12.0));
    for active in [full, partial] {
        let (fast_out, fast_mask) = run_fragment(&fast, &inputs, active);
        let (wide_out, wide_mask) = run_fragment(&wide, &inputs, active);
        for slot in 0..MAX_MRT_OUTPUTS {
            for lane in 0..4usize {
                assert_eq!(bits(fast_out[slot][lane]), bits(wide_out[slot][lane]));
            }
        }
        assert_eq!(bits(fast_mask), bits(wide_mask));
        let got = fast_out[0][0].to_array();
        for (lane, value) in got.iter().enumerate() {
            let want = if lane < 8 {
                1.0
            } else if lane < 12 || active.mask_all() {
                2.0
            } else {
                0.0
            };
            assert_eq!(*value, want, "lane {lane}");
        }
    }
}

/// Optimizes `raw`, then runs the packed path (which executes `UniformSpan` on lane 0) against
/// the wide interpreter, which ignores the marker and runs the same ops 16-wide.
fn optimized_parity(
    raw: RawShader,
    inputs: &[Lane16],
    active: Lane16,
) -> (CompiledShader, [[Lane16; 4]; MAX_MRT_OUTPUTS]) {
    let fast = crate::shader::opt::optimize_and_verify(raw).expect("optimizes");
    let mut wide = fast.clone();
    wide.num_regs = 300;
    let (fast_out, fast_mask) = run_fragment(&fast, inputs, active);
    let (wide_out, wide_mask) = run_fragment(&wide, inputs, active);
    for slot in 0..MAX_MRT_OUTPUTS {
        for lane in 0..4usize {
            assert_eq!(
                bits(fast_out[slot][lane]),
                bits(wide_out[slot][lane]),
                "slot {slot} lane {lane}"
            );
        }
    }
    assert_eq!(bits(fast_mask), bits(wide_mask), "surviving mask");
    (fast, fast_out)
}

fn raw_fragment(ops: Vec<Op>, num_regs: u16, consts: Vec<(u16, f32)>) -> RawShader {
    RawShader {
        stage: ShaderStage::Fragment,
        ops,
        num_regs,
        const_inits: consts,
        uniform_inits: Vec::new(),
        one_reg: 0,
        reflection: ShaderReflection::default(),
    }
}

fn span_count(shader: &CompiledShader) -> usize {
    shader
        .ops
        .iter()
        .filter(|op| matches!(op, Op::UniformSpan { .. }))
        .count()
}

/// The additive-particle loop's uniform `fi`/`c`/`r`/`col` chains are one big span.
#[test]
fn uniform_span_captures_the_particle_loop_and_stays_bit_exact() {
    let src = r#"#version 300 es
precision highp float;
precision highp int;
in vec2 v_uv;
out vec4 fragColor;
float h21(vec2 p){ vec3 p3=fract(vec3(p.xyx)*0.1031); p3+=dot(p3,p3.yzx+33.33); return fract((p3.x+p3.y)*p3.z); }
void main(){
  vec2 uv=v_uv;
  vec3 acc=vec3(0.02,0.02,0.04);
  for(int i=0;i<128;i++){
    float fi=float(i);
    vec2 c=vec2(fract(fi*0.618),fract(fi*0.414));
    float r=0.02+0.05*h21(vec2(fi,3.0));
    float a=smoothstep(r,0.0,length(uv-c));
    vec3 col=0.5+0.5*cos(vec3(0.0,2.0,4.0)+fi*0.3);
    acc+=col*a*0.6;
  }
  fragColor=vec4(acc,1.0);
}
"#;
    let raw = crate::shader::glsl::compile_stage(
        src,
        ShaderStage::Fragment,
        crate::shader::ir::GlApi::WebGl2,
    )
    .expect("particle shader compiles");
    let inputs = vec![
        lanes(|i| (i as f32) * 0.0625 - 0.5),
        lanes(|i| (i as f32) * 0.03125 + 0.25),
    ];
    let (shader, _) = optimized_parity(raw.clone(), &inputs, Lane16::all_ones());
    let spans: Vec<u16> = shader
        .ops
        .iter()
        .filter_map(|op| match op {
            Op::UniformSpan { len } => Some(*len),
            _ => None,
        })
        .collect();
    assert!(
        !spans.is_empty(),
        "expected a uniform span: {:?}",
        shader.ops
    );
    assert!(
        spans.iter().any(|&len| len >= 15),
        "the loop-counter chain is one big span, got {spans:?}"
    );
    // A partial batch takes the 16-wide fallback and must still match bit for bit.
    let partial = lanes(|i| i as f32).lt(Lane16::splat_f32(11.0));
    let _ = optimized_parity(raw, &inputs, partial);
}

#[test]
fn uniform_span_batches_loop_uniform_math_and_stays_bit_exact() {
    // `fi * 0.3 + 0.25`, then cos and a square: five uniform ops per iteration. `uv.x - 0.25`
    // stays varying, so only the uniform run may be batched. `fi` is seeded with `Mov` rather
    // than a const init, so the draw-invariant hoister sees it as loop-carried.
    let ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoadInput { dst: 1, slot: 1 },
        Op::Mov { dst: 3, src: 9 },
        Op::LoopLt {
            a: 3,
            b: 5,
            exit: 14,
        },
        Op::Mul {
            dst: 10,
            a: 3,
            b: 7,
        },
        Op::Add {
            dst: 11,
            a: 10,
            b: 2,
        },
        Op::Cos { dst: 12, src: 11 },
        Op::Mul {
            dst: 13,
            a: 12,
            b: 12,
        },
        Op::Add {
            dst: 14,
            a: 13,
            b: 12,
        },
        Op::Sub {
            dst: 15,
            a: 0,
            b: 2,
        },
        Op::Mul {
            dst: 16,
            a: 15,
            b: 14,
        },
        Op::MaskedAdd {
            dst: 20,
            a: 20,
            b: 16,
        },
        Op::MaskedAdd { dst: 3, a: 3, b: 4 },
        Op::LoopEnd { target: 3 },
        Op::StoreOutput { slot: 0, src: 20 },
        Op::StoreOutput { slot: 1, src: 12 },
    ];
    let raw = raw_fragment(
        ops,
        32,
        vec![(2, 0.25), (4, 0.125), (5, 8.0), (7, 0.3), (9, 0.0)],
    );
    let inputs = vec![lanes(|i| (i as f32) * 0.0625 - 0.5), lanes(|_| 0.75)];
    let (shader, out) = optimized_parity(raw.clone(), &inputs, Lane16::all_ones());
    // A partial batch must take the 16-wide fallback and still match.
    let partial = lanes(|i| i as f32).lt(Lane16::splat_f32(11.0));
    let _ = optimized_parity(raw, &inputs, partial);
    assert!(
        span_count(&shader) >= 1,
        "expected a uniform span: {:?}",
        shader.ops
    );
    let span = shader
        .ops
        .iter()
        .find_map(|op| match op {
            Op::UniformSpan { len } => Some(*len),
            _ => None,
        })
        .expect("a span");
    assert!(span >= 3, "spans hold at least three ops, got {span}");
    // The varying accumulator really varies, so the scalar splat did not flatten it.
    let got = out[0][0].to_array();
    assert!(
        got.windows(2).any(|w| w[0] != w[1]),
        "accumulator must stay per-lane"
    );
}

#[test]
fn uniform_span_never_covers_a_varying_branch_write() {
    // Negative control: `x` is written under `uv.x > 0.5`, so the three-op run that reads it
    // must not be batched. A wrong "uniform" verdict would show up as a parity mismatch.
    let ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::Gt { dst: 1, a: 0, b: 2 },
        Op::LoopLt {
            a: 3,
            b: 5,
            exit: 11,
        },
        Op::MaskPush { cond: 1, skip: 6 },
        Op::Mov { dst: 10, src: 4 },
        Op::MaskPop,
        Op::Add {
            dst: 11,
            a: 10,
            b: 6,
        },
        Op::Mul {
            dst: 12,
            a: 11,
            b: 6,
        },
        Op::Add {
            dst: 13,
            a: 12,
            b: 6,
        },
        Op::MaskedAdd { dst: 3, a: 3, b: 7 },
        Op::LoopEnd { target: 2 },
        Op::StoreOutput { slot: 0, src: 13 },
    ];
    let raw = raw_fragment(
        ops,
        32,
        vec![(2, 0.5), (3, 0.0), (4, 5.0), (5, 8.0), (6, 0.5), (7, 1.0)],
    );
    let inputs = vec![lanes(|i| (i as f32) * 0.125 - 0.5)];
    let (shader, _) = optimized_parity(raw, &inputs, Lane16::all_ones());
    assert_eq!(
        span_count(&shader),
        0,
        "a varying branch write is not uniform: {:?}",
        shader.ops
    );
}

#[test]
fn uniform_span_never_covers_a_loop_carried_varying_value() {
    // Negative control: `acc = acc + uv.x` on iteration 2 makes every later value per-lane,
    // so the fixed point must retract `acc` and leave the three-op run alone.
    let ops = vec![
        Op::LoadInput { dst: 0, slot: 0 },
        Op::LoopLt {
            a: 2,
            b: 3,
            exit: 9,
        },
        Op::Add { dst: 4, a: 4, b: 0 },
        Op::Add { dst: 5, a: 4, b: 6 },
        Op::Mul { dst: 6, a: 5, b: 6 },
        Op::Add { dst: 7, a: 6, b: 6 },
        Op::MaskedAdd { dst: 2, a: 2, b: 8 },
        Op::LoopEnd { target: 1 },
        Op::StoreOutput { slot: 0, src: 7 },
    ];
    let raw = raw_fragment(ops, 32, vec![(2, 0.0), (3, 8.0), (6, 0.5), (8, 1.0)]);
    let inputs = vec![lanes(|i| (i as f32) * 0.25 - 1.0)];
    let (shader, _) = optimized_parity(raw, &inputs, Lane16::all_ones());
    assert_eq!(
        span_count(&shader),
        0,
        "loop-carried varying value: {:?}",
        shader.ops
    );
}

#[test]
fn new_texture_ops_route_to_the_sampler_contract() {
    // The W34 ops take the shared cold sampler path; the `NullSampler` defaults pin what each
    // one writes, which also proves the arms exist and the destination windows match.
    let initial = [Lane16::zero(); FAST_REG_CAP];
    let cases = [
        (
            Op::Sample2DShadow {
                dst: 3,
                sampler: 0,
                u: 0,
                v: 1,
                ref_z: 2,
            },
            3u16,
            [1.0, 0.0, 0.0, 0.0],
        ),
        (
            Op::Sample2DArray {
                dst: 3,
                sampler: 0,
                u: 0,
                v: 1,
                layer: 2,
            },
            3u16,
            [0.0, 0.0, 0.0, 0.0],
        ),
        (
            Op::SampleCubeLod {
                dst: 3,
                sampler: 0,
                dir: 0,
                lod: 2,
            },
            3u16,
            [0.0, 0.0, 0.0, 1.0],
        ),
        (
            Op::Sample2DArrayLod {
                dst: 3,
                sampler: 0,
                uvl: 0,
                lod: 2,
            },
            3u16,
            [0.0, 0.0, 0.0, 0.0],
        ),
        (
            Op::Sample3D {
                dst: 3,
                sampler: 0,
                u: 0,
                v: 1,
                w: 2,
            },
            3u16,
            [0.0, 0.0, 0.0, 0.0],
        ),
        (
            Op::Sample3DLod {
                dst: 3,
                sampler: 0,
                uvw: 0,
                lod: 2,
            },
            3u16,
            [0.0, 0.0, 0.0, 0.0],
        ),
        (
            Op::TexelFetch2DArray {
                dst: 3,
                sampler: 0,
                xyl: 0,
                lod: 2,
            },
            3u16,
            [0.0, 0.0, 0.0, 0.0],
        ),
        (
            Op::TexelFetch3D {
                dst: 3,
                sampler: 0,
                xyz: 0,
                lod: 2,
            },
            3u16,
            [0.0, 0.0, 0.0, 0.0],
        ),
        (
            Op::TextureSize3D {
                dst: 3,
                sampler: 0,
                lod: 2,
            },
            3u16,
            [0.0, 0.0, 0.0, 0.0],
        ),
    ];
    for (op, dst, want) in cases {
        let regs = run_program(&[op], &initial, Lane16::all_ones());
        for (k, expected) in want.iter().enumerate() {
            assert_eq!(
                regs[usize::from(dst) + k].to_array()[0],
                *expected,
                "{op:?} channel {k}"
            );
        }
    }
}

#[test]
fn smoothstep_and_reflect3_match_their_unfused_chains() {
    let initial: [Lane16; FAST_REG_CAP] =
        core::array::from_fn(|r| lanes(|i| ((r * 7 + i * 3) % 23) as f32 * 0.25 - 2.0));
    let mut initial = initial;
    for (r, v) in [(10u16, 0.0), (11, 1.0), (12, 2.0), (13, 3.0)] {
        initial[usize::from(r)] = Lane16::splat_f32(v);
    }
    let active = lanes(|i| i as f32).lt(Lane16::splat_f32(13.0));
    // e0 broadcast at 0, e1 at 1..4, x at 4..7; nine unfused ops per lane.
    let mut unfused = Vec::new();
    for k in 0..3u16 {
        unfused.push(Op::Sub {
            dst: 20 + k,
            a: 4 + k,
            b: 0,
        });
        unfused.push(Op::Sub {
            dst: 23 + k,
            a: 1 + k,
            b: 0,
        });
        unfused.push(Op::Div {
            dst: 26 + k,
            a: 20 + k,
            b: 23 + k,
        });
        unfused.push(Op::Max {
            dst: 29 + k,
            a: 26 + k,
            b: 10,
        });
        unfused.push(Op::Min {
            dst: 32 + k,
            a: 29 + k,
            b: 11,
        });
        unfused.push(Op::Mul {
            dst: 35 + k,
            a: 32 + k,
            b: 32 + k,
        });
        unfused.push(Op::Mul {
            dst: 38 + k,
            a: 12,
            b: 32 + k,
        });
        unfused.push(Op::Sub {
            dst: 41 + k,
            a: 13,
            b: 38 + k,
        });
        unfused.push(Op::Mul {
            dst: 50 + k,
            a: 35 + k,
            b: 41 + k,
        });
    }
    let fused = Op::Smoothstep {
        dst: 50,
        x: 4,
        e0: 0,
        e1: 1,
        count: 3,
        flags: 0b001,
    };
    let a = run_program(&unfused, &initial, active);
    let b = run_program(&[fused], &initial, active);
    for k in 0..3u16 {
        assert_eq!(
            bits(a[usize::from(50 + k)]),
            bits(b[usize::from(50 + k)]),
            "lane {k}"
        );
    }
    // reflect(i, n) = i - 2 * dot(n, i) * n, i at 0..3 and n at 3..6.
    let unfused = vec![
        Op::Dot3 {
            dst: 20,
            a: 3,
            b: 0,
        },
        Op::Mul {
            dst: 21,
            a: 12,
            b: 20,
        },
        Op::Mul {
            dst: 22,
            a: 21,
            b: 3,
        },
        Op::Mul {
            dst: 23,
            a: 21,
            b: 4,
        },
        Op::Mul {
            dst: 24,
            a: 21,
            b: 5,
        },
        Op::Sub {
            dst: 60,
            a: 0,
            b: 22,
        },
        Op::Sub {
            dst: 61,
            a: 1,
            b: 23,
        },
        Op::Sub {
            dst: 62,
            a: 2,
            b: 24,
        },
    ];
    let fused = Op::Reflect3 {
        dst: 60,
        i: 0,
        n: 3,
    };
    let a = run_program(&unfused, &initial, active);
    let b = run_program(&[fused], &initial, active);
    for k in 0..3u16 {
        assert_eq!(
            bits(a[usize::from(60 + k)]),
            bits(b[usize::from(60 + k)]),
            "lane {k}"
        );
    }
}

#[test]
fn fused_ops_lower_from_glsl_and_stay_fast_slow_exact() {
    let src = r#"#version 300 es
precision highp float;
in vec3 v_n;
out vec4 fragColor;
void main(){
  vec3 i = normalize(vec3(0.3, -0.7, 0.5));
  vec3 r = reflect(i, normalize(v_n));
  fragColor = vec4(r, smoothstep(0.1, 0.9, r.y));
}
"#;
    let raw = crate::shader::glsl::compile_stage(
        src,
        ShaderStage::Fragment,
        crate::shader::ir::GlApi::WebGl2,
    )
    .expect("shader compiles");
    assert!(
        raw.ops
            .iter()
            .any(|op| matches!(op, Op::Smoothstep { .. } | Op::Reflect3 { .. })),
        "{:?}",
        raw.ops
    );
    let shader = crate::shader::opt::optimize_and_verify(raw).expect("optimizes");
    assert!(
        shader
            .ops
            .iter()
            .any(|op| matches!(op, Op::Smoothstep { .. } | Op::Reflect3 { .. })),
        "fused ops survive optimization: {:?}",
        shader.ops
    );
    let inputs = vec![lanes(|i| (i as f32) * 0.125 - 1.0)];
    let mut wide = shader.clone();
    wide.num_regs = 300;
    let (fast_out, fast_mask) = run_fragment(&shader, &inputs, Lane16::all_ones());
    let (wide_out, wide_mask) = run_fragment(&wide, &inputs, Lane16::all_ones());
    for slot in 0..MAX_MRT_OUTPUTS {
        for lane in 0..4usize {
            assert_eq!(bits(fast_out[slot][lane]), bits(wide_out[slot][lane]));
        }
    }
    assert_eq!(bits(fast_mask), bits(wide_mask));
}

#[test]
fn vec_mix_and_clamp_match_their_two_op_lowerings() {
    // `VecMixS` is `a + (b - a) * t` and `VecClampS` is `min(max(src, lo), hi)`; both must
    // reproduce the exact two-op sequences, including a `dst` that aliases a source.
    let initial: [Lane16; FAST_REG_CAP] =
        core::array::from_fn(|r| lanes(|i| (r * 13 + i * 7) as f32 * 0.125 - 4.0));
    let active = lanes(|i| i as f32).lt(Lane16::splat_f32(12.0));
    let pairs = [
        (
            vec![
                Op::VecBin {
                    op: VecBinOp::Sub,
                    count: 4,
                    dst: 40,
                    a: 21,
                    b: 20,
                },
                Op::VecFmaddS {
                    count: 4,
                    dst: 30,
                    a: 40,
                    s: 22,
                    c: 20,
                },
            ],
            Op::VecMixS {
                dst: 30,
                a: 20,
                b: 21,
                t: 22,
                count: 4,
            },
            30u16,
        ),
        (
            vec![
                Op::VecBinS {
                    op: VecBinOp::Max,
                    count: 4,
                    dst: 40,
                    a: 20,
                    s: 22,
                },
                Op::VecBinS {
                    op: VecBinOp::Min,
                    count: 4,
                    dst: 30,
                    a: 40,
                    s: 23,
                },
            ],
            Op::VecClampS {
                dst: 30,
                src: 20,
                lo: 22,
                hi: 23,
                count: 4,
            },
            30u16,
        ),
        // Aliasing destination: the fused op must write the same per-component value.
        (
            vec![
                Op::VecBin {
                    op: VecBinOp::Sub,
                    count: 4,
                    dst: 41,
                    a: 21,
                    b: 20,
                },
                Op::VecFmaddS {
                    count: 4,
                    dst: 20,
                    a: 41,
                    s: 22,
                    c: 20,
                },
            ],
            Op::VecMixS {
                dst: 20,
                a: 20,
                b: 21,
                t: 22,
                count: 4,
            },
            20u16,
        ),
    ];
    for (pair, fused, dst) in pairs {
        let pair_regs = run_program(&pair, &initial, active);
        let fused_regs = run_program(std::slice::from_ref(&fused), &initial, active);
        for k in 0..4u16 {
            assert_eq!(
                bits(pair_regs[usize::from(dst + k)]),
                bits(fused_regs[usize::from(dst + k)]),
                "{fused:?} vs {pair:?} channel {k}"
            );
        }
    }
}

/// Runs `ops` on the packed interpreter from `initial`, returning the register file.
fn run_program(
    ops: &[Op],
    initial: &[Lane16; FAST_REG_CAP],
    active: Lane16,
) -> [Lane16; FAST_REG_CAP] {
    let ctx = Ctx {
        uniforms: &[],
        samplers: &NullSampler,
        builtins: &[],
        inputs: &[],
        const_pool: &[],
        fragment: true,
        deriv_scale: 1.0,
    };
    let mut regs = *initial;
    let mut frag = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    let mut outs = Outs {
        vert: None,
        frag: Some(&mut frag),
    };
    let mut compiled = Vec::new();
    assert!(fast_op::compile(ops, &mut compiled), "{ops:?} encodes");
    fast_op::run(
        &compiled,
        ops,
        FastRegs(&mut regs),
        &mut LaneMasks::new(),
        &ctx,
        &mut outs,
        active,
    );
    regs
}

#[test]
fn bit_intrinsics_follow_gles_edges() {
    // findLSB(0) = -1, findMSB(0) = -1, findMSB(-1) = -1, bitCount and bitfieldReverse are
    // over the raw 32-bit two's-complement pattern, and an out-of-range bitfield is safe.
    let un_cases: [(BitUnOp, i32, i32); 15] = [
        (BitUnOp::FindLsb, 0, -1),
        (BitUnOp::FindLsb, 12, 2),
        (BitUnOp::FindMsb, 0, -1),
        (BitUnOp::FindMsb, -1, -1),
        (BitUnOp::FindMsb, -2, 0),
        (BitUnOp::FindMsb, 1, 0),
        (BitUnOp::FindMsb, 1024, 10),
        // `0xFFFFFFFFu` is the `-1` bit pattern: unsigned form reports 31, signed form -1.
        (BitUnOp::FindMsbU, 0, -1),
        (BitUnOp::FindMsbU, -1, 31),
        (BitUnOp::FindMsbU, -2, 31),
        (BitUnOp::FindMsbU, 1, 0),
        (BitUnOp::FindMsbU, 1024, 10),
        (BitUnOp::BitCount, 255, 8),
        (BitUnOp::BitCount, -1, 32),
        (BitUnOp::BitfieldReverse, 1, i32::MIN),
    ];
    for (op, src, want) in un_cases {
        let (fast, slow) = bit_un_both(op, src);
        assert_eq!(fast.to_i32_array(), [want; 16], "{op:?}({src}) on FastRegs");
        assert_eq!(
            slow.to_i32_array(),
            [want; 16],
            "{op:?}({src}) on SliceRegs"
        );
    }
    let field_cases: [(Op, i32, u32); 4] = [
        (
            Op::BitfieldExtract {
                dst: 1,
                val: 0,
                offset: 4,
                bits: 8,
                signed: false,
            },
            0x1234,
            0x23,
        ),
        (
            Op::BitfieldExtract {
                dst: 1,
                val: 0,
                offset: 0,
                bits: 4,
                signed: true,
            },
            0xF8,
            (-8i32) as u32,
        ),
        (
            Op::BitfieldExtract {
                dst: 1,
                val: 0,
                offset: 30,
                bits: 4,
                signed: false,
            },
            0xF0,
            0,
        ),
        (
            Op::BitfieldExtract {
                dst: 1,
                val: 0,
                offset: 0,
                bits: 0,
                signed: false,
            },
            0xF0,
            0,
        ),
    ];
    for (op, value, want) in field_cases {
        let (fast, slow) = bitfield_both(op, value, 0);
        assert_eq!(fast.to_u32_array(), [want; 16], "{op:?} on FastRegs");
        assert_eq!(slow.to_u32_array(), [want; 16], "{op:?} on SliceRegs");
    }
    let insert = Op::BitfieldInsert {
        dst: 1,
        base: 0,
        insert: 6,
        offset: 0,
        bits: 4,
    };
    let (fast, slow) = bitfield_both(insert, 0xF0, 0x0F);
    assert_eq!(fast.to_u32_array(), [0xFF; 16], "{insert:?} on FastRegs");
    assert_eq!(slow.to_u32_array(), [0xFF; 16], "{insert:?} on SliceRegs");
}

fn bit_un_both(op: BitUnOp, src: i32) -> (Lane16, Lane16) {
    bit_op_both(
        Op::BitUn { dst: 1, op, src: 0 },
        f32::from_bits(src as u32),
        0.0,
    )
}

/// Runs `bitfieldExtract`/`bitfieldInsert` on both interpreters, with the scalar offset and
/// bits taken from the template op's literal fields.
fn bitfield_both(template: Op, value: i32, insert: i32) -> (Lane16, Lane16) {
    let (offset, bits) = match template {
        Op::BitfieldExtract { offset, bits, .. } | Op::BitfieldInsert { offset, bits, .. } => {
            (offset, bits)
        }
        _ => (0, 0),
    };
    let op = match template {
        Op::BitfieldExtract {
            dst, val, signed, ..
        } => Op::BitfieldExtract {
            dst,
            val,
            offset: 4,
            bits: 5,
            signed,
        },
        Op::BitfieldInsert {
            dst, base, insert, ..
        } => Op::BitfieldInsert {
            dst,
            base,
            insert,
            offset: 4,
            bits: 5,
        },
        other => other,
    };
    let mut fast_regs = [Lane16::zero(); FAST_REG_CAP];
    fast_regs[0] = Lane16::splat_i32(value);
    fast_regs[4] = Lane16::splat_i32(offset as i32);
    fast_regs[5] = Lane16::splat_i32(bits as i32);
    fast_regs[6] = Lane16::splat_i32(insert);
    let mut slow_regs = fast_regs;
    let mut fast_frag = [[Lane16::zero(); 4]; MAX_MRT_OUTPUTS];
    let mut slow_frag = fast_frag;
    let mut fast_out = Outs {
        vert: None,
        frag: Some(&mut fast_frag),
    };
    let mut slow_out = Outs {
        vert: None,
        frag: Some(&mut slow_frag),
    };
    let ctx = Ctx {
        uniforms: &[],
        samplers: &NullSampler,
        builtins: &[],
        inputs: &[],
        const_pool: &[],
        fragment: true,
        deriv_scale: 1.0,
    };
    let mut fast_masks = LaneMasks::new();
    let mut slow_masks = LaneMasks::new();
    let active = Lane16::all_ones();
    let mut compiled = Vec::new();
    assert!(fast_op::compile(&[op], &mut compiled), "{op:?} encodes");
    fast_op::run(
        &compiled,
        &[op],
        FastRegs(&mut fast_regs),
        &mut fast_masks,
        &ctx,
        &mut fast_out,
        active,
    );
    run_slow(
        SliceRegs(&mut slow_regs),
        &mut slow_masks,
        &ctx,
        &mut slow_out,
        &[op],
        active,
    );
    (fast_regs[1], slow_regs[1])
}
