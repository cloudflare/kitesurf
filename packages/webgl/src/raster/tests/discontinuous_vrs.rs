// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::gl::GlQuality;

const VS_CTS: &str = r#"
attribute vec4 a_color;
varying vec4 color;
void main() { color = a_color; gl_Position = vec4(0.0, 0.0, 0.0, 1.0); }
"#;

const VS_UV_ES3: &str = r#"#version 300 es
precision highp float;
in vec2 a_pos;
in vec2 a_uv;
out vec2 v_uv;
void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

const FS_GTE_VEC2: &str = r#"#ifdef GL_ES
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
#endif
varying vec4 color;

void main (void)
{
	vec2 c = floor(10.0 * color.rg - 4.5);   // round to the nearest integer
	vec2 result = vec2(greaterThanEqual(c, vec2(0.0)));
	gl_FragColor = vec4(result, 0.0, 1.0);
}
"#;

const FS_GTE_VEC2_REF: &str = r#"#ifdef GL_ES
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
#endif
varying vec4 color;

bvec2 gte(in vec2 a, in vec2 b)
{
	bvec2 result;
	if(a[0] >= b[0]) result[0] = true;
	else result[0] = false;
	if(a[1] >= b[1]) result[1] = true;
	else result[1] = false;
	return result;
}

void main (void)
{
	vec2 c = floor(10.0 * color.rg - 4.5);   // round to the nearest integer
	vec2 result = vec2(gte(c, vec2(0.0)));
	gl_FragColor = vec4(result, 0.0, 1.0);
}
"#;

const FS_GTE_VEC3: &str = r#"#ifdef GL_ES
precision mediump float;
#endif
varying vec4 color;

void main (void)
{
	vec3 c = floor(10.0 * color.rgb - 4.5);   // round to the nearest integer
	vec3 result = vec3(greaterThanEqual(c, vec3(0.0)));
	gl_FragColor = vec4(result, 1.0);
}
"#;

const FS_GTE_VEC3_REF: &str = r#"#ifdef GL_ES
precision mediump float;
#endif
varying vec4 color;

bvec3 gte(in vec3 a, in vec3 b)
{
	bvec3 result;
	if(a[0] >= b[0]) result[0] = true;
	else result[0] = false;
	if(a[1] >= b[1]) result[1] = true;
	else result[1] = false;
	if(a[2] >= b[2]) result[2] = true;
	else result[2] = false;
	return result;
}

void main (void)
{
	vec3 c = floor(10.0 * color.rgb - 4.5);   // round to the nearest integer
	vec3 result = vec3(gte(c, vec3(0.0)));
	gl_FragColor = vec4(result, 1.0);
}
"#;

const FS_GTE_IVEC2: &str = r#"#ifdef GL_ES
precision mediump float;
#endif
varying vec4 color;

void main (void)
{
	vec2 c = floor(10.0 * color.rg - 4.5);   // round to the nearest integer
	vec2 result = vec2(greaterThanEqual(ivec2(c), ivec2(0)));
	gl_FragColor = vec4(result, 0.0, 1.0);
}
"#;

const FS_GTE_IVEC2_REF: &str = r#"#ifdef GL_ES
precision mediump float;
#endif
varying vec4 color;

bvec2 gte(in ivec2 a, in ivec2 b)
{
	bvec2 result;
	if(a[0] >= b[0]) result[0] = true;
	else result[0] = false;
	if(a[1] >= b[1]) result[1] = true;
	else result[1] = false;
	return result;
}

void main (void)
{
	vec2 c = floor(10.0 * color.rg - 4.5);   // round to the nearest integer
	vec2 result = vec2(gte(ivec2(c), ivec2(0)));
	gl_FragColor = vec4(result, 0.0, 1.0);
}
"#;

const FS_GTE_IVEC3: &str = r#"#ifdef GL_ES
precision mediump float;
#endif
varying vec4 color;

void main (void)
{
	vec3 c = floor(10.0 * color.rgb - 4.5);   // round to the nearest integer
	vec3 result = vec3(greaterThanEqual(ivec3(c), ivec3(0)));
	gl_FragColor = vec4(result, 1.0);
}
"#;

const FS_GTE_IVEC3_REF: &str = r#"#ifdef GL_ES
precision mediump float;
#endif
varying vec4 color;

bvec3 gte(in ivec3 a, in ivec3 b)
{
	bvec3 result;
	if(a[0] >= b[0]) result[0] = true;
	else result[0] = false;
	if(a[1] >= b[1]) result[1] = true;
	else result[1] = false;
	if(a[2] >= b[2]) result[2] = true;
	else result[2] = false;
	return result;
}

void main (void)
{
	vec3 c = floor(10.0 * color.rgb - 4.5);   // round to the nearest integer
	vec3 result = vec3(gte(ivec3(c), ivec3(0)));
	gl_FragColor = vec4(result, 1.0);
}
"#;

const FS_LTE_VEC2: &str = r#"#ifdef GL_ES
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
#endif
varying vec4 color;

void main (void)
{
	vec2 c = floor(10.0 * color.rg - 4.5);   // round to the nearest integer
	vec2 result = vec2(lessThanEqual(c, vec2(0.0)));
	gl_FragColor = vec4(result, 0.0, 1.0);
}
"#;

const FS_LTE_VEC2_REF: &str = r#"#ifdef GL_ES
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
#endif
varying vec4 color;

bvec2 lte(in vec2 a, in vec2 b)
{
	bvec2 result;
	if(a[0] <= b[0]) result[0] = true;
	else result[0] = false;
	if(a[1] <= b[1]) result[1] = true;
	else result[1] = false;
	return result;
}

void main (void)
{
	vec2 c = floor(10.0 * color.rg - 4.5);   // round to the nearest integer
	vec2 result = vec2(lte(c, vec2(0.0)));
	gl_FragColor = vec4(result, 0.0, 1.0);
}
"#;

const FS_LTE_VEC3: &str = r#"#ifdef GL_ES
precision mediump float;
#endif
varying vec4 color;

void main (void)
{
	vec3 c = floor(10.0 * color.rgb - 4.5);   // round to the nearest integer
	vec3 result = vec3(lessThanEqual(c, vec3(0.0)));
	gl_FragColor = vec4(result, 1.0);
}
"#;

const FS_LTE_VEC3_REF: &str = r#"#ifdef GL_ES
precision mediump float;
#endif
varying vec4 color;

bvec3 lte(in vec3 a, in vec3 b)
{
	bvec3 result;
	if(a[0] <= b[0]) result[0] = true;
	else result[0] = false;
	if(a[1] <= b[1]) result[1] = true;
	else result[1] = false;
	if(a[2] <= b[2]) result[2] = true;
	else result[2] = false;
	return result;
}

void main (void)
{
	vec3 c = floor(10.0 * color.rgb - 4.5);   // round to the nearest integer
	vec3 result = vec3(lte(c, vec3(0.0)));
	gl_FragColor = vec4(result, 1.0);
}
"#;

const FS_LTE_IVEC2: &str = r#"#ifdef GL_ES
precision mediump float;
#endif
varying vec4 color;

void main (void)
{
	vec2 c = floor(10.0 * color.rg - 4.5);   // round to the nearest integer
	vec2 result = vec2(lessThanEqual(ivec2(c), ivec2(0)));
	gl_FragColor = vec4(result, 0.0, 1.0);
}
"#;

const FS_LTE_IVEC2_REF: &str = r#"#ifdef GL_ES
precision mediump float;
#endif
varying vec4 color;

bvec2 lte(in ivec2 a, in ivec2 b)
{
	bvec2 result;
	if(a[0] <= b[0]) result[0] = true;
	else result[0] = false;
	if(a[1] <= b[1]) result[1] = true;
	else result[1] = false;
	return result;
}

void main (void)
{
	vec2 c = floor(10.0 * color.rg - 4.5);   // round to the nearest integer
	vec2 result = vec2(lte(ivec2(c), ivec2(0)));
	gl_FragColor = vec4(result, 0.0, 1.0);
}
"#;

const FS_LTE_IVEC3: &str = r#"#ifdef GL_ES
precision mediump float;
#endif
varying vec4 color;

void main (void)
{
	vec3 c = floor(10.0 * color.rgb - 4.5);   // round to the nearest integer
	vec3 result = vec3(lessThanEqual(ivec3(c), ivec3(0)));
	gl_FragColor = vec4(result, 1.0);
}
"#;

const FS_LTE_IVEC3_REF: &str = r#"#ifdef GL_ES
precision mediump float;
#endif
varying vec4 color;

bvec3 lte(in ivec3 a, in ivec3 b)
{
	bvec3 result;
	if(a[0] <= b[0]) result[0] = true;
	else result[0] = false;
	if(a[1] <= b[1]) result[1] = true;
	else result[1] = false;
	if(a[2] <= b[2]) result[2] = true;
	else result[2] = false;
	return result;
}

void main (void)
{
	vec3 c = floor(10.0 * color.rgb - 4.5);   // round to the nearest integer
	vec3 result = vec3(lte(ivec3(c), ivec3(0)));
	gl_FragColor = vec4(result, 1.0);
}
"#;

const FS_MOD_FLOAT: &str = r#"#ifdef GL_ES
precision mediump float;
#endif
varying vec4 color;

void main (void)
{
	float c = 10.0 * 2.0 * (color.r - 0.5);
	gl_FragColor = vec4(mod(c, 1.0), 0.0, 0.0, 1.0);
}
"#;

const FS_MOD_FLOAT_REF: &str = r#"#ifdef GL_ES
precision mediump float;
#endif
varying vec4 color;

void main (void)
{
	float c = 10.0 * 2.0 * (color.r - 0.5);
	c = c - 1.0 * floor(c / 1.0);
	gl_FragColor = vec4(c, 0.0, 0.0, 1.0);
}
"#;

const FS_MOD_VEC2: &str = r#"#ifdef GL_ES
precision mediump float;
#endif
varying vec4 color;

void main (void)
{
	vec2 c = 10.0 * 2.0 * (color.rg - 0.5);
	gl_FragColor = vec4(mod(c, 1.0), 0.0, 1.0);
}
"#;

const FS_MOD_VEC2_REF: &str = r#"#ifdef GL_ES
precision mediump float;
#endif
varying vec4 color;

void main (void)
{
	vec2 c = 10.0 * 2.0 * (color.rg - 0.5);
	c = c - 1.0 * floor(c / 1.0);
	gl_FragColor = vec4(c, 0.0, 1.0);
}
"#;

const FS_MOD_VEC3: &str = r#"#ifdef GL_ES
precision mediump float;
#endif
varying vec4 color;

void main (void)
{
	vec3 c = 10.0 * 2.0 * (color.rgb - 0.5);
	gl_FragColor = vec4(mod(c, 1.0), 1.0);
}
"#;

const FS_MOD_VEC3_REF: &str = r#"#ifdef GL_ES
precision mediump float;
#endif
varying vec4 color;

void main (void)
{
	vec3 c = 10.0 * 2.0 * (color.rgb - 0.5);
	c = c - 1.0 * floor(c / 1.0);
	gl_FragColor = vec4(c, 1.0);
}
"#;

const FS_STEP_FLOAT: &str = r#"#ifdef GL_ES
precision mediump float;
#endif
varying vec4 color;

void main (void)
{
	const float edge = 0.5;
	gl_FragColor = vec4(step(edge, color.r), 0.0, 0.0, 1.0);
}
"#;

const FS_STEP_FLOAT_REF: &str = r#"#ifdef GL_ES
precision mediump float;
#endif
varying vec4 color;

void main (void)
{
	const float edge = 0.5;
	float c = color.r;
	if(c >= edge) c = 1.0;
	else c = 0.0;

	gl_FragColor = vec4(c, 0.0, 0.0, 1.0);
}
"#;

const FS_STEP_VEC2: &str = r#"#ifdef GL_ES
precision mediump float;
#endif
varying vec4 color;

void main (void)
{
	const vec2 edge = vec2(0.5, 0.5);
	gl_FragColor = vec4(step(edge, color.rg), 0.0, 1.0);
}
"#;

const FS_STEP_VEC2_REF: &str = r#"#ifdef GL_ES
precision mediump float;
#endif
varying vec4 color;

void main (void)
{
	const vec2 edge = vec2(0.5, 0.5);
	vec2 c = color.rg;
	if(c[0] >= edge[0])
	{
		c[0] = 1.0;
	}
	else
	{
		c[0] = 0.0;
	}
	if(c[1] >= edge[1])
	{
		c[1] = 1.0;
	}
	else
	{
		c[1] = 0.0;
	}

	gl_FragColor = vec4(c, 0.0, 1.0);
}
"#;

const FS_STEP_VEC3: &str = r#"#ifdef GL_ES
precision mediump float;
#endif
varying vec4 color;

void main (void)
{
	const vec3 edge = vec3(0.5, 0.5, 0.5);
	gl_FragColor = vec4(step(edge, color.rgb), 1.0);
}
"#;

const FS_STEP_VEC3_REF: &str = r#"#ifdef GL_ES
precision mediump float;
#endif
varying vec4 color;

void main (void)
{
	const vec3 edge = vec3(0.5, 0.5, 0.5);
	vec3 c = color.rgb;
	if(c[0] >= edge[0])
	{
		c[0] = 1.0;
	}
	else
	{
		c[0] = 0.0;
	}
	if(c[1] >= edge[1])
	{
		c[1] = 1.0;
	}
	else
	{
		c[1] = 0.0;
	}
	if(c[2] >= edge[2])
	{
		c[2] = 1.0;
	}
	else
	{
		c[2] = 0.0;
	}

	gl_FragColor = vec4(c, 1.0);
}
"#;

/// CTS fragment/reference pairs whose threshold steps must match under balanced VRS.
const CTS_CASES: &[(&str, &str, &str)] = &[
    ("greaterThanEqual_ivec2", FS_GTE_IVEC2, FS_GTE_IVEC2_REF),
    ("greaterThanEqual_ivec3", FS_GTE_IVEC3, FS_GTE_IVEC3_REF),
    ("greaterThanEqual_vec2", FS_GTE_VEC2, FS_GTE_VEC2_REF),
    ("greaterThanEqual_vec3", FS_GTE_VEC3, FS_GTE_VEC3_REF),
    ("lessThanEqual_ivec2", FS_LTE_IVEC2, FS_LTE_IVEC2_REF),
    ("lessThanEqual_ivec3", FS_LTE_IVEC3, FS_LTE_IVEC3_REF),
    ("lessThanEqual_vec2", FS_LTE_VEC2, FS_LTE_VEC2_REF),
    ("lessThanEqual_vec3", FS_LTE_VEC3, FS_LTE_VEC3_REF),
    ("mod_float", FS_MOD_FLOAT, FS_MOD_FLOAT_REF),
    ("mod_vec2", FS_MOD_VEC2, FS_MOD_VEC2_REF),
    ("mod_vec3", FS_MOD_VEC3, FS_MOD_VEC3_REF),
    ("step_float", FS_STEP_FLOAT, FS_STEP_FLOAT_REF),
    ("step_vec2", FS_STEP_VEC2, FS_STEP_VEC2_REF),
    ("step_vec3", FS_STEP_VEC3, FS_STEP_VEC3_REF),
];

/// Clips a fullscreen quad covering the viewport and sweeping `color.rg` across 0..1.
fn cts_quad() -> [ClipVertex; 6] {
    let corner = |x: f32, y: f32| {
        let r = x * 0.5 + 0.5;
        let g = y * 0.5 + 0.5;
        varying(x, y, -0.25, 1.0, &[r, g, 0.5, 1.0])
    };
    [
        corner(-1.0, -1.0),
        corner(1.0, -1.0),
        corner(1.0, 1.0),
        corner(-1.0, -1.0),
        corner(1.0, 1.0),
        corner(-1.0, 1.0),
    ]
}

/// Asserts two RGBA8 targets agree on every channel within `tolerance` bytes.
fn assert_rgba_close(actual: &RenderTarget, expected: &RenderTarget, tolerance: u8, label: &str) {
    let a = actual.primary_rgba8().expect("rgba8");
    let b = expected.primary_rgba8().expect("rgba8");
    assert_eq!(a.len(), b.len(), "{label}: byte length");
    let (mut worst, mut worst_idx) = (0u8, 0usize);
    for (i, (&x, &y)) in a.iter().zip(b).enumerate() {
        let diff = x.abs_diff(y);
        if diff > worst {
            worst = diff;
            worst_idx = i;
        }
    }
    assert!(
        worst <= tolerance,
        "{label}: channel differing by {worst} at byte {worst_idx} (actual {}, expected {})",
        a[worst_idx],
        b[worst_idx]
    );
}

/// CTS greaterThanEqual, lessThanEqual, mod, and step pairs must produce the same pixels as
/// their references under balanced VRS, in both the wide and packed fast-op forms.
#[test]
pub(super) fn cts_discontinuous_shaders_match_reference_and_skip_vrs() {
    let quality = GlQuality::balanced();
    assert!(quality.vrs_2x2, "balanced quality must enable 2x2 VRS");
    let mut st = state(64, 64);
    st.depth = depth_state();
    let verts = cts_quad();
    for (name, test_fs, ref_fs) in CTS_CASES {
        let mut test_wide = program(VS_CTS, test_fs);
        let mut ref_wide = program(VS_CTS, ref_fs);
        let mut test_packed = test_wide.clone();
        let mut ref_packed = ref_wide.clone();
        test_packed.fs.compact_for_program();
        ref_packed.fs.compact_for_program();
        assert!(
            test_packed.fs.fast_ops.is_some(),
            "{name}: test shader must compact"
        );
        assert!(
            ref_packed.fs.fast_ops.is_some(),
            "{name}: reference shader must compact"
        );
        let forms = [
            ("wide", &mut test_wide, &mut ref_wide),
            ("packed", &mut test_packed, &mut ref_packed),
        ];
        for (form, test_prog, ref_prog) in forms {
            let (test_vrs, test_pushed) = render_with_sampler(
                test_prog,
                &st,
                &verts,
                64,
                64,
                quality.vrs_2x2,
                &NullSampler,
            );
            let (ref_vrs, ref_pushed) =
                render_with_sampler(ref_prog, &st, &verts, 64, 64, quality.vrs_2x2, &NullSampler);
            assert_eq!(
                test_pushed, 0,
                "{name} ({form}): test shader must disable VRS"
            );
            assert_eq!(
                ref_pushed, 0,
                "{name} ({form}): reference shader must disable VRS"
            );
            let (test_exact, _) =
                render_with_sampler(test_prog, &st, &verts, 64, 64, false, &NullSampler);
            assert_identical(&test_exact, &test_vrs);
            assert_rgba_close(
                &test_vrs,
                &ref_vrs,
                2,
                &format!("{name} ({form}) test vs reference"),
            );
        }
    }
}

/// Extra discontinuous fragment forms across the wide and packed paths, plus smooth controls
/// that must keep VRS active so real-page throughput is not lost.
#[test]
pub(super) fn discontinuous_forms_skip_vrs_and_smooth_forms_keep_it() {
    let quality = GlQuality::balanced();
    let mut st = state(64, 64);
    st.depth = depth_state();
    let verts = uv_quad();

    const BREAKING: &[(&str, &str)] = &[
        (
            "step_vec",
            "precision highp float; in vec2 v_uv; out vec4 c; void main(){ c = vec4(step(0.25, v_uv), 0.0, 1.0); }",
        ),
        (
            "mod_vec",
            "precision highp float; in vec2 v_uv; out vec4 c; void main(){ c = vec4(mod(v_uv, 0.25), 0.0, 1.0); }",
        ),
        (
            "floor_vec",
            "precision highp float; in vec2 v_uv; out vec4 c; void main(){ c = vec4(floor(v_uv), 0.0, 1.0); }",
        ),
        (
            "fract_vec",
            "precision highp float; in vec2 v_uv; out vec4 c; void main(){ c = vec4(fract(v_uv), 0.0, 1.0); }",
        ),
        (
            "ceil_vec",
            "precision highp float; in vec2 v_uv; out vec4 c; void main(){ c = vec4(ceil(v_uv), 0.0, 1.0); }",
        ),
        (
            "trunc_vec",
            "precision highp float; in vec2 v_uv; out vec4 c; void main(){ c = vec4(trunc(v_uv), 0.0, 1.0); }",
        ),
        (
            "round_vec",
            "precision highp float; in vec2 v_uv; out vec4 c; void main(){ c = vec4(round(v_uv), 0.0, 1.0); }",
        ),
        (
            "sign_vec",
            "precision highp float; in vec2 v_uv; out vec4 c; void main(){ c = vec4(sign(v_uv - 0.5), 0.0, 1.0); }",
        ),
        (
            "greater_vec",
            "precision highp float; in vec2 v_uv; out vec4 c; void main(){ c = vec4(vec2(greaterThan(v_uv, vec2(0.5))), 0.0, 1.0); }",
        ),
        (
            "less_equal_vec",
            "precision highp float; in vec2 v_uv; out vec4 c; void main(){ c = vec4(vec2(lessThanEqual(v_uv, vec2(0.5))), 0.0, 1.0); }",
        ),
        (
            "if_else_vec",
            "precision highp float; in vec2 v_uv; out vec4 c; void main(){ vec2 x = v_uv; if (x.x < 0.5) x = vec2(1.0) - x; c = vec4(x, 0.0, 1.0); }",
        ),
        (
            "step_mul_fusion",
            "precision highp float; in vec2 v_uv; out vec4 c; void main(){ c = vec4(step(0.5, v_uv.x) * v_uv.x, 0.0, 0.0, 1.0); }",
        ),
        (
            "add_step_fusion",
            "precision highp float; in vec2 v_uv; out vec4 c; void main(){ c = vec4(step(0.5, v_uv.x + 0.1), 0.0, 0.0, 1.0); }",
        ),
        (
            "mul_fract_fusion",
            "precision highp float; in vec2 v_uv; out vec4 c; void main(){ float x = 2.0 * v_uv.x; c = vec4(fract(x), 0.0, 0.0, 1.0); }",
        ),
    ];
    for (name, body) in BREAKING {
        let fs = format!("#version 300 es\n{body}");
        let mut wide = program2(VS_UV_ES3, &fs);
        let mut packed = wide.clone();
        packed.fs.compact_for_program();
        for (form, prog) in [("wide", &mut wide), ("packed", &mut packed)] {
            let (_, pushed) =
                render_with_sampler(prog, &st, &verts, 64, 64, quality.vrs_2x2, &NullSampler);
            assert_eq!(pushed, 0, "{name} ({form}) must disable VRS");
        }
    }

    const SMOOTH: &[(&str, &str)] = &[
        (
            "uv_copy",
            "precision highp float; in vec2 v_uv; out vec4 c; void main(){ c = vec4(v_uv, 0.0, 1.0); }",
        ),
        (
            "uv_square",
            "precision highp float; in vec2 v_uv; out vec4 c; void main(){ c = vec4(v_uv * v_uv, 0.0, 1.0); }",
        ),
        (
            "uv_abs",
            "precision highp float; in vec2 v_uv; out vec4 c; void main(){ c = vec4(abs(v_uv), 0.0, 1.0); }",
        ),
        (
            "uv_clamp",
            "precision highp float; in vec2 v_uv; out vec4 c; void main(){ c = vec4(clamp(v_uv, 0.2, 0.8), 0.0, 1.0); }",
        ),
        (
            "uv_sub_max",
            "precision highp float; in vec2 v_uv; out vec4 c; void main(){ c = vec4(max(v_uv.x - 0.5, 0.0), 0.0, 0.0, 1.0); }",
        ),
    ];
    for (name, body) in SMOOTH {
        let fs = format!("#version 300 es\n{body}");
        let mut prog = program2(VS_UV_ES3, &fs);
        prog.fs.compact_for_program();
        assert!(
            prog.fs.fast_ops.is_some(),
            "{name}: smooth shader must compact"
        );
        assert!(
            prog.fs.reflection.trivial.is_none(),
            "{name}: must use the VM path"
        );
        let (vrs, pushed) =
            render_with_sampler(&prog, &st, &verts, 64, 64, quality.vrs_2x2, &NullSampler);
        assert!(pushed > 0, "{name}: smooth shader must stay VRS-eligible");
        let (exact, _) = render_with_sampler(&prog, &st, &verts, 64, 64, false, &NullSampler);
        assert_ne!(
            exact.primary_rgba8(),
            vrs.primary_rgba8(),
            "{name}: VRS must shade quad centres"
        );
    }
}

/// Textured cube, refract and branchless lighting shaders keep balanced VRS, while untextured
/// refract and textured control-flow, step, floor and equality shaders still disable it.
#[test]
pub(super) fn textured_cube_and_branchless_lighting_keep_vrs_with_negative_controls() {
    let quality = GlQuality::balanced();
    assert!(quality.vrs_2x2, "balanced quality must enable 2x2 VRS");
    let mut st = state(64, 64);
    st.depth = depth_state();
    let verts = uv_quad();
    let tex = linear_texture();
    let cube = rgba_cube(32);
    let mut bound = BoundSamplers::new();
    let sampler = SamplerState {
        wrap_s: WrapMode::ClampToEdge,
        wrap_t: WrapMode::ClampToEdge,
        ..SamplerState::default()
    };
    assert!(bound.bind(0, &tex, sampler));
    assert!(bound.bind(1, &cube, sampler));
    assert!(
        !bound.any_mip_or_dual_filter(),
        "linear filters need no LOD bias"
    );

    const KEEP: &[(&str, &str)] = &[
        (
            "cube_reflect",
            r#"
precision highp float;
uniform sampler2D u_tex;
uniform samplerCube u_cube;
varying vec2 v_uv;
void main() {
    vec3 n = normalize(vec3(v_uv * 2.0 - 1.0, 1.0));
    vec3 i = vec3(v_uv * 2.0 - 1.0, -1.0);
    vec3 r = reflect(i, n);
    vec3 a = texture2D(u_tex, v_uv).rgb;
    vec3 b = textureCube(u_cube, r).rgb;
    gl_FragColor = vec4(a * 0.5 + b * 0.5, 1.0);
}
"#,
        ),
        (
            "refract_cube",
            r#"
precision highp float;
uniform sampler2D u_tex;
uniform samplerCube u_cube;
varying vec2 v_uv;
void main() {
    vec3 n = normalize(vec3(v_uv * 2.0 - 1.0, 1.0));
    vec3 i = normalize(vec3(v_uv * 2.0 - 1.0, -1.0));
    vec3 r = refract(i, n, 0.8);
    vec3 a = texture2D(u_tex, v_uv).rgb;
    vec3 b = textureCube(u_cube, r).rgb;
    gl_FragColor = vec4(a * 0.5 + b * pow(max(0.0, b.r), 2.0), 1.0);
}
"#,
        ),
        (
            "lit_branchless",
            r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() {
    vec4 t = texture2D(u_tex, v_uv);
    vec3 l = normalize(vec3(v_uv * 2.0 - 1.0, 1.0));
    vec3 h = normalize(l + vec3(0.0, 0.0, 1.0));
    float m = 16.0;
    float d = (l.z > 0.0) ? pow(max(0.0, h.z), m) : 0.0;
    gl_FragColor = vec4(t.rgb * d + 0.1, 1.0);
}
"#,
        ),
    ];
    for (name, body) in KEEP {
        let mut wide = program(VS_UV, body);
        let mut packed = wide.clone();
        packed.fs.compact_for_program();
        assert!(
            wide.fs.reflection.trivial.is_none(),
            "{name}: must use the VM path"
        );
        for (form, prog) in [("wide", &mut wide), ("packed", &mut packed)] {
            let (_, pushed) =
                render_with_sampler(prog, &st, &verts, 64, 64, quality.vrs_2x2, &bound);
            assert!(pushed > 0, "{name} ({form}) must keep VRS");
        }
    }

    const SKIP: &[(&str, &str)] = &[
        (
            "discard",
            r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() {
    vec4 c = texture2D(u_tex, v_uv);
    if (c.a < 0.3) discard;
    gl_FragColor = c;
}
"#,
        ),
        (
            "if_else",
            r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() {
    vec4 c;
    if (v_uv.x < 0.5) {
        c = texture2D(u_tex, v_uv);
    } else {
        c = vec4(1.0) - texture2D(u_tex, v_uv);
    }
    gl_FragColor = c;
}
"#,
        ),
        (
            "step",
            r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() {
    vec4 c = texture2D(u_tex, v_uv);
    float s = step(0.5, v_uv.x);
    gl_FragColor = vec4(c.rgb * s, 1.0);
}
"#,
        ),
        (
            "floor",
            r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() {
    vec4 c = texture2D(u_tex, v_uv);
    float f = floor(v_uv.x * 4.0);
    gl_FragColor = vec4(c.rgb * f, 1.0);
}
"#,
        ),
        (
            "equal",
            r#"
precision highp float;
uniform sampler2D u_tex;
varying vec2 v_uv;
void main() {
    vec4 c = texture2D(u_tex, v_uv);
    float m = (v_uv.x == 0.5) ? 1.0 : 0.0;
    gl_FragColor = vec4(c.rgb * m, 1.0);
}
"#,
        ),
    ];
    for (name, body) in SKIP {
        let mut wide = program(VS_UV, body);
        let mut packed = wide.clone();
        packed.fs.compact_for_program();
        assert!(
            wide.fs.reflection.trivial.is_none(),
            "{name}: must use the VM path"
        );
        for (form, prog) in [("wide", &mut wide), ("packed", &mut packed)] {
            let (_, pushed) =
                render_with_sampler(prog, &st, &verts, 64, 64, quality.vrs_2x2, &bound);
            assert_eq!(pushed, 0, "{name} ({form}) must disable VRS");
        }
    }

    const REFRACT_UNTEXTURED: &str = r#"
precision highp float;
varying vec2 v_uv;
void main() {
    vec3 n = normalize(vec3(v_uv * 2.0 - 1.0, 1.0));
    vec3 i = normalize(vec3(v_uv * 2.0 - 1.0, -1.0));
    vec3 r = refract(i, n, 0.8);
    gl_FragColor = vec4(r * 0.5 + 0.5, 1.0);
}
"#;
    let mut wide = program(VS_UV, REFRACT_UNTEXTURED);
    let mut packed = wide.clone();
    packed.fs.compact_for_program();
    assert!(
        wide.fs.reflection.trivial.is_none(),
        "untextured refract: must use the VM path"
    );
    for (form, prog) in [("wide", &mut wide), ("packed", &mut packed)] {
        let (_, pushed) =
            render_with_sampler(prog, &st, &verts, 64, 64, quality.vrs_2x2, &NullSampler);
        assert_eq!(pushed, 0, "untextured refract ({form}) must disable VRS");
    }
}
