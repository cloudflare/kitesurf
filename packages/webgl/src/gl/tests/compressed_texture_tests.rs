// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compressed texture extension tests for S3TC, sRGB S3TC, and RGTC.

use super::*;

const TOL: i16 = 2;

fn rgb565(r: u8, g: u8, b: u8) -> u16 {
    let r5 = (u32::from(r) * 31 + 127) / 255;
    let g6 = (u32::from(g) * 63 + 127) / 255;
    let b5 = (u32::from(b) * 31 + 127) / 255;
    ((r5 << 11) | (g6 << 5) | b5) as u16
}

fn color_block(c0: u16, c1: u16, code: u8) -> [u8; 8] {
    let row = code | (code << 2) | (code << 4) | (code << 6);
    let [c0_lo, c0_hi] = c0.to_le_bytes();
    let [c1_lo, c1_hi] = c1.to_le_bytes();
    [c0_lo, c0_hi, c1_lo, c1_hi, row, row, row, row]
}

fn dxt1_block(c0: u16, c1: u16, code: u8) -> Vec<u8> {
    color_block(c0, c1, code).to_vec()
}

fn dxt3_block(c0: u16, c1: u16, code: u8, nibble: u8) -> Vec<u8> {
    let alpha = (nibble << 4) | nibble;
    let mut out = vec![alpha; 8];
    out.extend_from_slice(&color_block(c0, c1, code));
    out
}

fn bc4_block(a0: u8, a1: u8, code: u8) -> [u8; 8] {
    let row = u32::from(code) * 0x249;
    let pair = row | (row << 12);
    let mut out = [a0, a1, 0, 0, 0, 0, 0, 0];
    for offset in [2usize, 5] {
        out[offset] = (pair & 0xFF) as u8;
        out[offset + 1] = ((pair >> 8) & 0xFF) as u8;
        out[offset + 2] = ((pair >> 16) & 0xFF) as u8;
    }
    out
}

fn dxt5_block(a0: u8, a1: u8, alpha_code: u8, c0: u16, c1: u16, code: u8) -> Vec<u8> {
    let mut out = bc4_block(a0, a1, alpha_code).to_vec();
    out.extend_from_slice(&color_block(c0, c1, code));
    out
}

fn compressed_context(api: GlApi) -> GlContext {
    let mut ctx = context(api);
    ctx.enable_extension("WEBGL_compressed_texture_s3tc");
    ctx.enable_extension("WEBGL_compressed_texture_s3tc_srgb");
    ctx.enable_extension("EXT_texture_compression_rgtc");
    ctx
}

fn assert_pixel(actual: [u8; 4], expected: [u8; 4], context: &str) {
    for (i, (&a, &e)) in actual.iter().zip(expected.iter()).enumerate() {
        assert!(
            (i16::from(a) - i16::from(e)).abs() <= TOL,
            "{context}: channel {i} = {a}, expected {e} (actual {actual:?}, expected {expected:?})"
        );
    }
}

fn srgb_byte(encoded: u8) -> u8 {
    let c = f32::from(encoded) / 255.0;
    let linear = if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    };
    (linear * 255.0 + 0.5) as u8
}

struct Sampler2d {
    program: u32,
    uv: i32,
}

fn sampler_2d(ctx: &mut GlContext) -> Sampler2d {
    let (vs, fs) = if ctx.api == GlApi::WebGl2 {
        (
            "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "#version 300 es\nprecision mediump float;\nuniform sampler2D u_tex;\n\
             uniform vec2 u_uv;\nout vec4 fragColor;\n\
             void main(){fragColor=texture(u_tex,u_uv);}",
        )
    } else {
        (
            "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\nuniform sampler2D u_tex;\nuniform vec2 u_uv;\n\
             void main(){gl_FragColor=texture2D(u_tex,u_uv);}",
        )
    };
    let program = link(ctx, vs, fs);
    ctx.use_program(program);
    let tex = ctx.get_uniform_location(program, "u_tex");
    ctx.uniform1i(tex, 0);
    let uv = ctx.get_uniform_location(program, "u_uv");
    covering_triangle(ctx);
    Sampler2d { program, uv }
}

fn sample_2d(
    ctx: &mut GlContext,
    sampler: &Sampler2d,
    target: u32,
    tex: u32,
    u: f32,
    v: f32,
) -> [u8; 4] {
    ctx.bind_texture(target, tex);
    ctx.tex_parameteri(
        target,
        constants::TEXTURE_MIN_FILTER,
        constants::NEAREST as i32,
    );
    ctx.tex_parameteri(
        target,
        constants::TEXTURE_MAG_FILTER,
        constants::NEAREST as i32,
    );
    ctx.use_program(sampler.program);
    ctx.uniform2f(sampler.uv, u, v);
    ctx.clear_color(0.0, 1.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    center_pixel(ctx)
}

fn upload_2d(ctx: &mut GlContext, format: u32, width: i32, height: i32, data: &[u8]) -> u32 {
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.compressed_tex_image_2d(constants::TEXTURE_2D, 0, format, width, height, 0, data);
    assert_eq!(ctx.get_error(), constants::NO_ERROR, "upload {format:#x}");
    tex
}

struct SamplerArray {
    program: u32,
    layer: i32,
}

fn sampler_array(ctx: &mut GlContext) -> SamplerArray {
    let program = link(
        ctx,
        "#version 300 es\nprecision highp float;\nin vec2 a_pos;\nout vec2 v_uv;\n\
         void main(){v_uv=a_pos*0.5+0.5;gl_Position=vec4(a_pos,0.0,1.0);}",
        "#version 300 es\nprecision mediump float;\nin vec2 v_uv;\n\
         uniform highp sampler2DArray u_arr;\nuniform float u_layer;\nout vec4 fragColor;\n\
         void main(){fragColor=texture(u_arr,vec3(v_uv,u_layer));}",
    );
    ctx.use_program(program);
    let arr = ctx.get_uniform_location(program, "u_arr");
    ctx.uniform1i(arr, 0);
    let layer = ctx.get_uniform_location(program, "u_layer");
    covering_triangle(ctx);
    SamplerArray { program, layer }
}

fn sample_array(ctx: &mut GlContext, sampler: &SamplerArray, tex: u32, layer: f32) -> [u8; 4] {
    ctx.bind_texture(constants::TEXTURE_2D_ARRAY, tex);
    ctx.tex_parameteri(
        constants::TEXTURE_2D_ARRAY,
        constants::TEXTURE_MIN_FILTER,
        constants::NEAREST as i32,
    );
    ctx.tex_parameteri(
        constants::TEXTURE_2D_ARRAY,
        constants::TEXTURE_MAG_FILTER,
        constants::NEAREST as i32,
    );
    ctx.use_program(sampler.program);
    ctx.uniform1f(sampler.layer, layer);
    ctx.clear_color(1.0, 1.0, 1.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    center_pixel(ctx)
}

#[test]
fn compressed_texture_format_query_tracks_enabled_extensions() {
    let mut ctx = context(GlApi::WebGl2);
    assert_eq!(
        ctx.get_parameter(constants::COMPRESSED_TEXTURE_FORMATS),
        ParameterValue::Uints(Vec::new())
    );
    ctx.enable_extension("WEBGL_compressed_texture_s3tc");
    assert_eq!(
        ctx.get_parameter(constants::COMPRESSED_TEXTURE_FORMATS),
        ParameterValue::Uints(vec![
            constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
            constants::COMPRESSED_RGBA_S3TC_DXT1_EXT,
            constants::COMPRESSED_RGBA_S3TC_DXT3_EXT,
            constants::COMPRESSED_RGBA_S3TC_DXT5_EXT,
        ])
    );
    ctx.enable_extension("webgl_compressed_texture_s3tc_srgb");
    assert_eq!(
        ctx.get_parameter(constants::COMPRESSED_TEXTURE_FORMATS),
        ParameterValue::Uints(vec![
            constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
            constants::COMPRESSED_RGBA_S3TC_DXT1_EXT,
            constants::COMPRESSED_RGBA_S3TC_DXT3_EXT,
            constants::COMPRESSED_RGBA_S3TC_DXT5_EXT,
            constants::COMPRESSED_SRGB_S3TC_DXT1_EXT,
            constants::COMPRESSED_SRGB_ALPHA_S3TC_DXT1_EXT,
            constants::COMPRESSED_SRGB_ALPHA_S3TC_DXT3_EXT,
            constants::COMPRESSED_SRGB_ALPHA_S3TC_DXT5_EXT,
        ])
    );
    ctx.enable_extension("ext_texture_compression_rgtc");
    assert_eq!(
        ctx.get_parameter(constants::COMPRESSED_TEXTURE_FORMATS),
        ParameterValue::Uints(vec![
            constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
            constants::COMPRESSED_RGBA_S3TC_DXT1_EXT,
            constants::COMPRESSED_RGBA_S3TC_DXT3_EXT,
            constants::COMPRESSED_RGBA_S3TC_DXT5_EXT,
            constants::COMPRESSED_SRGB_S3TC_DXT1_EXT,
            constants::COMPRESSED_SRGB_ALPHA_S3TC_DXT1_EXT,
            constants::COMPRESSED_SRGB_ALPHA_S3TC_DXT3_EXT,
            constants::COMPRESSED_SRGB_ALPHA_S3TC_DXT5_EXT,
            constants::COMPRESSED_RED_RGTC1_EXT,
            constants::COMPRESSED_SIGNED_RED_RGTC1_EXT,
            constants::COMPRESSED_RED_GREEN_RGTC2_EXT,
            constants::COMPRESSED_SIGNED_RED_GREEN_RGTC2_EXT,
        ])
    );

    let mut rgtc = context(GlApi::WebGl1);
    rgtc.enable_extension("EXT_TEXTURE_COMPRESSION_RGTC");
    assert_eq!(
        rgtc.get_parameter(constants::COMPRESSED_TEXTURE_FORMATS),
        ParameterValue::Uints(vec![
            constants::COMPRESSED_RED_RGTC1_EXT,
            constants::COMPRESSED_SIGNED_RED_RGTC1_EXT,
            constants::COMPRESSED_RED_GREEN_RGTC2_EXT,
            constants::COMPRESSED_SIGNED_RED_GREEN_RGTC2_EXT,
        ])
    );
    assert_eq!(rgtc.get_error(), constants::NO_ERROR);
}

#[test]
fn compressed_extensions_disabled_reject_formats() {
    let mut ctx = context(GlApi::WebGl2);
    assert_eq!(
        ctx.get_parameter(constants::COMPRESSED_TEXTURE_FORMATS),
        ParameterValue::Uints(Vec::new())
    );
    let block = dxt1_block(rgb565(255, 0, 0), rgb565(0, 255, 0), 0);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.compressed_tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        4,
        4,
        0,
        &block,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    ctx.compressed_tex_sub_image_2d(
        constants::TEXTURE_2D,
        0,
        0,
        0,
        4,
        4,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        &block,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    ctx.compressed_tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::COMPRESSED_RED_RGTC1_EXT,
        4,
        4,
        0,
        &bc4_block(200, 50, 0),
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    ctx.tex_storage_2d(
        constants::TEXTURE_2D,
        1,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        4,
        4,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    let arr = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D_ARRAY, arr);
    ctx.compressed_tex_image_3d(
        constants::TEXTURE_2D_ARRAY,
        0,
        constants::COMPRESSED_SRGB_S3TC_DXT1_EXT,
        4,
        4,
        1,
        0,
        &block,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    ctx.compressed_tex_sub_image_3d(
        constants::TEXTURE_2D_ARRAY,
        0,
        0,
        0,
        0,
        4,
        4,
        1,
        constants::COMPRESSED_SRGB_S3TC_DXT1_EXT,
        &block,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    ctx.tex_storage_3d(
        constants::TEXTURE_2D_ARRAY,
        1,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        4,
        4,
        1,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);

    // Enabling only S3TC still rejects sRGB and RGTC formats.
    ctx.enable_extension("WEBGL_compressed_texture_s3tc");
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.compressed_tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::COMPRESSED_SRGB_S3TC_DXT1_EXT,
        4,
        4,
        0,
        &block,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    ctx.compressed_tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::COMPRESSED_RED_RGTC1_EXT,
        4,
        4,
        0,
        &bc4_block(200, 50, 0),
    );
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
}

#[test]
fn dxt1_formats_decode_four_color_three_color_and_alpha() {
    let mut ctx = compressed_context(GlApi::WebGl2);
    let sampler = sampler_2d(&mut ctx);
    let red = rgb565(255, 0, 0);
    let green = rgb565(0, 255, 0);
    assert!(red > green);
    for (code, expected) in [
        (0u8, [255, 0, 0, 255]),
        (1, [0, 255, 0, 255]),
        (2, [170, 85, 0, 255]),
        (3, [85, 170, 0, 255]),
    ] {
        let tex = upload_2d(
            &mut ctx,
            constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
            4,
            4,
            &dxt1_block(red, green, code),
        );
        let pixel = sample_2d(&mut ctx, &sampler, constants::TEXTURE_2D, tex, 0.5, 0.5);
        assert_pixel(pixel, expected, &format!("DXT1 code {code}"));
    }

    // c0 <= c1 selects 3-color mode: code 2 blends, code 3 is black with format alpha.
    let dark = rgb565(80, 80, 80);
    let light = rgb565(180, 180, 180);
    assert!(dark < light);
    let rgb_blend = upload_2d(
        &mut ctx,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        4,
        4,
        &dxt1_block(dark, light, 2),
    );
    let pixel = sample_2d(
        &mut ctx,
        &sampler,
        constants::TEXTURE_2D,
        rgb_blend,
        0.5,
        0.5,
    );
    assert_pixel(pixel, [132, 130, 132, 255], "DXT1 RGB 3-color blend");

    let rgb_transparent = upload_2d(
        &mut ctx,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        4,
        4,
        &dxt1_block(dark, light, 3),
    );
    let pixel = sample_2d(
        &mut ctx,
        &sampler,
        constants::TEXTURE_2D,
        rgb_transparent,
        0.5,
        0.5,
    );
    assert_pixel(pixel, [0, 0, 0, 255], "DXT1 RGB 3-color code 3");

    let rgba_transparent = upload_2d(
        &mut ctx,
        constants::COMPRESSED_RGBA_S3TC_DXT1_EXT,
        4,
        4,
        &dxt1_block(dark, light, 3),
    );
    let pixel = sample_2d(
        &mut ctx,
        &sampler,
        constants::TEXTURE_2D,
        rgba_transparent,
        0.5,
        0.5,
    );
    assert_pixel(pixel, [0, 0, 0, 0], "DXT1 RGBA 3-color code 3");

    let rgba_four = upload_2d(
        &mut ctx,
        constants::COMPRESSED_RGBA_S3TC_DXT1_EXT,
        4,
        4,
        &dxt1_block(red, green, 2),
    );
    let pixel = sample_2d(
        &mut ctx,
        &sampler,
        constants::TEXTURE_2D,
        rgba_four,
        0.5,
        0.5,
    );
    assert_pixel(pixel, [170, 85, 0, 255], "DXT1 RGBA 4-color");
}

#[test]
fn dxt3_and_dxt5_decode_alpha_and_force_four_color_mode() {
    let mut ctx = compressed_context(GlApi::WebGl2);
    let sampler = sampler_2d(&mut ctx);
    let blue = rgb565(0, 0, 255);
    let red = rgb565(255, 0, 0);
    assert!(blue < red);

    let dxt3 = upload_2d(
        &mut ctx,
        constants::COMPRESSED_RGBA_S3TC_DXT3_EXT,
        4,
        4,
        &dxt3_block(blue, red, 2, 0x8),
    );
    let pixel = sample_2d(&mut ctx, &sampler, constants::TEXTURE_2D, dxt3, 0.5, 0.5);
    assert_pixel(pixel, [85, 0, 170, 136], "DXT3 4-color + alpha");

    let dxt5 = upload_2d(
        &mut ctx,
        constants::COMPRESSED_RGBA_S3TC_DXT5_EXT,
        4,
        4,
        &dxt5_block(200, 50, 2, blue, red, 2),
    );
    let pixel = sample_2d(&mut ctx, &sampler, constants::TEXTURE_2D, dxt5, 0.5, 0.5);
    assert_pixel(pixel, [85, 0, 170, 179], "DXT5 4-color + alpha blend");

    // a0 <= a1 alpha mode: code 6 is zero and code 7 is 255.
    let dxt5_zero = upload_2d(
        &mut ctx,
        constants::COMPRESSED_RGBA_S3TC_DXT5_EXT,
        4,
        4,
        &dxt5_block(20, 220, 6, blue, red, 2),
    );
    let pixel = sample_2d(
        &mut ctx,
        &sampler,
        constants::TEXTURE_2D,
        dxt5_zero,
        0.5,
        0.5,
    );
    assert_pixel(pixel, [85, 0, 170, 0], "DXT5 alpha code 6");
}

#[test]
fn srgb_dxt_formats_decode_through_the_srgb_lut() {
    let mut ctx = compressed_context(GlApi::WebGl2);
    let sampler = sampler_2d(&mut ctx);
    let gray = rgb565(128, 128, 128);
    let black = 0;
    let linear = [132u8, 130, 132];
    let expected_rgb = [
        srgb_byte(linear[0]),
        srgb_byte(linear[1]),
        srgb_byte(linear[2]),
    ];
    assert!(expected_rgb[0] + 20 < linear[0]);

    let cases: [(u32, Vec<u8>, [u8; 4]); 4] = [
        (
            constants::COMPRESSED_SRGB_S3TC_DXT1_EXT,
            dxt1_block(gray, black, 0),
            [expected_rgb[0], expected_rgb[1], expected_rgb[2], 255],
        ),
        (
            constants::COMPRESSED_SRGB_ALPHA_S3TC_DXT1_EXT,
            dxt1_block(gray, black, 0),
            [expected_rgb[0], expected_rgb[1], expected_rgb[2], 255],
        ),
        (
            constants::COMPRESSED_SRGB_ALPHA_S3TC_DXT3_EXT,
            dxt3_block(gray, black, 0, 0xF),
            [expected_rgb[0], expected_rgb[1], expected_rgb[2], 255],
        ),
        (
            constants::COMPRESSED_SRGB_ALPHA_S3TC_DXT5_EXT,
            dxt5_block(255, 0, 0, gray, black, 0),
            [expected_rgb[0], expected_rgb[1], expected_rgb[2], 255],
        ),
    ];
    for (format, data, expected) in cases {
        let tex = upload_2d(&mut ctx, format, 4, 4, &data);
        let pixel = sample_2d(&mut ctx, &sampler, constants::TEXTURE_2D, tex, 0.5, 0.5);
        assert_pixel(pixel, expected, &format!("sRGB {format:#x}"));
    }

    let plain = upload_2d(
        &mut ctx,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        4,
        4,
        &dxt1_block(gray, black, 0),
    );
    let pixel = sample_2d(&mut ctx, &sampler, constants::TEXTURE_2D, plain, 0.5, 0.5);
    assert_pixel(pixel, [132, 130, 132, 255], "non-sRGB DXT1 control");
}

#[test]
fn rgtc_formats_decode_unsigned_and_signed_channels() {
    let mut ctx = compressed_context(GlApi::WebGl2);
    let sampler = sampler_2d(&mut ctx);

    let red = upload_2d(
        &mut ctx,
        constants::COMPRESSED_RED_RGTC1_EXT,
        4,
        4,
        &bc4_block(200, 50, 2),
    );
    let pixel = sample_2d(&mut ctx, &sampler, constants::TEXTURE_2D, red, 0.5, 0.5);
    assert_pixel(pixel, [179, 0, 0, 255], "RGTC1 unsigned");

    let signed_red = upload_2d(
        &mut ctx,
        constants::COMPRESSED_SIGNED_RED_RGTC1_EXT,
        4,
        4,
        &bc4_block(100, (-50i8) as u8, 2),
    );
    let pixel = sample_2d(
        &mut ctx,
        &sampler,
        constants::TEXTURE_2D,
        signed_red,
        0.5,
        0.5,
    );
    assert_pixel(pixel, [158, 0, 0, 255], "RGTC1 signed");

    let signed_edge = upload_2d(
        &mut ctx,
        constants::COMPRESSED_SIGNED_RED_RGTC1_EXT,
        4,
        4,
        &bc4_block((-100i8) as u8, 100, 7),
    );
    let pixel = sample_2d(
        &mut ctx,
        &sampler,
        constants::TEXTURE_2D,
        signed_edge,
        0.5,
        0.5,
    );
    assert_pixel(pixel, [255, 0, 0, 255], "RGTC1 signed code 7");

    let mut rg = bc4_block(200, 50, 0).to_vec();
    rg.extend_from_slice(&bc4_block(100, 20, 1));
    let rg_tex = upload_2d(
        &mut ctx,
        constants::COMPRESSED_RED_GREEN_RGTC2_EXT,
        4,
        4,
        &rg,
    );
    let pixel = sample_2d(&mut ctx, &sampler, constants::TEXTURE_2D, rg_tex, 0.5, 0.5);
    assert_pixel(pixel, [200, 20, 0, 255], "RGTC2 unsigned");

    let mut signed_rg = bc4_block(100, (-50i8) as u8, 0).to_vec();
    signed_rg.extend_from_slice(&bc4_block(50, (-100i8) as u8, 0));
    let signed_rg_tex = upload_2d(
        &mut ctx,
        constants::COMPRESSED_SIGNED_RED_GREEN_RGTC2_EXT,
        4,
        4,
        &signed_rg,
    );
    let pixel = sample_2d(
        &mut ctx,
        &sampler,
        constants::TEXTURE_2D,
        signed_rg_tex,
        0.5,
        0.5,
    );
    assert_pixel(pixel, [201, 100, 0, 255], "RGTC2 signed");
}

#[test]
fn compressed_sub_image_updates_patch_blocks() {
    let mut ctx = compressed_context(GlApi::WebGl2);
    let sampler = sampler_2d(&mut ctx);
    let red = rgb565(255, 0, 0);
    let green = rgb565(0, 255, 0);
    let blue = rgb565(0, 0, 255);
    let black = 0;
    let mut data = dxt1_block(red, green, 0);
    data.extend_from_slice(&dxt1_block(blue, black, 0));
    let tex = upload_2d(
        &mut ctx,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        8,
        4,
        &data,
    );
    let left = sample_2d(&mut ctx, &sampler, constants::TEXTURE_2D, tex, 0.25, 0.5);
    let right = sample_2d(&mut ctx, &sampler, constants::TEXTURE_2D, tex, 0.75, 0.5);
    assert!(ctx
        .textures
        .get(&tex)
        .is_some_and(|texture| texture.is_complete(true)));
    assert_pixel(left, [255, 0, 0, 255], "left block before patch");
    assert_pixel(right, [0, 0, 255, 255], "right block before patch");

    ctx.compressed_tex_sub_image_2d(
        constants::TEXTURE_2D,
        0,
        4,
        0,
        4,
        4,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        &dxt1_block(green, black, 0),
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let left = sample_2d(&mut ctx, &sampler, constants::TEXTURE_2D, tex, 0.25, 0.5);
    let right = sample_2d(&mut ctx, &sampler, constants::TEXTURE_2D, tex, 0.75, 0.5);
    assert_pixel(left, [255, 0, 0, 255], "left block after patch");
    assert_pixel(right, [0, 255, 0, 255], "right block after patch");
}

#[test]
fn compressed_cube_map_faces_upload_and_sample() {
    let mut ctx = compressed_context(GlApi::WebGl2);
    let cube = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_CUBE_MAP, cube);
    let block = dxt1_block(rgb565(255, 0, 0), rgb565(0, 255, 0), 0);
    for face in 0..6u32 {
        let target = constants::TEXTURE_CUBE_MAP_POSITIVE_X + face;
        ctx.compressed_tex_image_2d(
            target,
            0,
            constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
            4,
            4,
            0,
            &block,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR, "cube face {face}");
    }
    ctx.tex_parameteri(
        constants::TEXTURE_CUBE_MAP,
        constants::TEXTURE_MIN_FILTER,
        constants::NEAREST as i32,
    );
    ctx.tex_parameteri(
        constants::TEXTURE_CUBE_MAP,
        constants::TEXTURE_MAG_FILTER,
        constants::NEAREST as i32,
    );
    assert!(ctx
        .textures
        .get(&cube)
        .is_some_and(|tex| tex.is_cube_complete()));
    let program = link(
        &mut ctx,
        "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
         void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "#version 300 es\nprecision mediump float;\nuniform samplerCube u_cube;\n\
         out vec4 fragColor;\nvoid main(){fragColor=texture(u_cube,vec3(0.0,0.0,1.0));}",
    );
    ctx.use_program(program);
    let loc = ctx.get_uniform_location(program, "u_cube");
    ctx.uniform1i(loc, 0);
    covering_triangle(&mut ctx);
    ctx.clear_color(0.0, 1.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    let pixel = center_pixel(&mut ctx);
    assert_pixel(pixel, [255, 0, 0, 255], "cube face sample");

    let cube_tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_CUBE_MAP, cube_tex);
    ctx.compressed_tex_image_2d(
        constants::TEXTURE_CUBE_MAP_POSITIVE_X,
        0,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        4,
        8,
        0,
        &block,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
}

#[test]
fn compressed_pbo_uploads_and_errors() {
    let mut ctx = compressed_context(GlApi::WebGl2);
    let sampler = sampler_2d(&mut ctx);
    let red = rgb565(255, 0, 0);
    let green = rgb565(0, 255, 0);
    let blue = rgb565(0, 0, 255);
    let black = 0;

    let pbo = ctx.create_buffer();
    ctx.bind_buffer(constants::PIXEL_UNPACK_BUFFER, pbo);
    let mut bytes = vec![0xAAu8; 4];
    bytes.extend_from_slice(&dxt1_block(red, green, 0));
    bytes.extend_from_slice(&dxt1_block(green, black, 0));
    bytes.extend_from_slice(&dxt1_block(blue, black, 0));
    ctx.buffer_data(constants::PIXEL_UNPACK_BUFFER, &bytes);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.compressed_tex_image_2d_pbo(
        constants::TEXTURE_2D,
        0,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        4,
        4,
        0,
        8,
        4,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.bind_buffer(constants::PIXEL_UNPACK_BUFFER, 0);
    let pixel = sample_2d(&mut ctx, &sampler, constants::TEXTURE_2D, tex, 0.5, 0.5);
    assert_pixel(pixel, [255, 0, 0, 255], "PBO compressed image");

    let mut two = dxt1_block(red, green, 0);
    two.extend_from_slice(&dxt1_block(blue, black, 0));
    let sub_tex = upload_2d(
        &mut ctx,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        8,
        4,
        &two,
    );
    ctx.bind_buffer(constants::PIXEL_UNPACK_BUFFER, pbo);
    ctx.buffer_data(
        constants::PIXEL_UNPACK_BUFFER,
        &[0xAAu8, 0xAA, 0xAA, 0xAA]
            .iter()
            .chain(dxt1_block(green, black, 0).iter())
            .copied()
            .collect::<Vec<u8>>(),
    );
    ctx.bind_texture(constants::TEXTURE_2D, sub_tex);
    ctx.compressed_tex_sub_image_2d_pbo(
        constants::TEXTURE_2D,
        0,
        4,
        0,
        4,
        4,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        8,
        4,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.bind_buffer(constants::PIXEL_UNPACK_BUFFER, 0);
    let left = sample_2d(
        &mut ctx,
        &sampler,
        constants::TEXTURE_2D,
        sub_tex,
        0.25,
        0.5,
    );
    let right = sample_2d(
        &mut ctx,
        &sampler,
        constants::TEXTURE_2D,
        sub_tex,
        0.75,
        0.5,
    );
    assert_pixel(left, [255, 0, 0, 255], "PBO subrange left");
    assert_pixel(right, [0, 255, 0, 255], "PBO subrange right");

    ctx.bind_buffer(constants::PIXEL_UNPACK_BUFFER, pbo);
    ctx.compressed_tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        4,
        4,
        0,
        &dxt1_block(red, green, 0),
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.compressed_tex_image_2d_pbo(
        constants::TEXTURE_2D,
        0,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        4,
        4,
        0,
        -1,
        4,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.compressed_tex_image_2d_pbo(
        constants::TEXTURE_2D,
        0,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        4,
        4,
        0,
        8,
        bytes.len() as i64 - 4,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.bind_buffer(constants::PIXEL_UNPACK_BUFFER, 0);
    ctx.compressed_tex_image_2d_pbo(
        constants::TEXTURE_2D,
        0,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        4,
        4,
        0,
        8,
        0,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
}

#[test]
fn compressed_tex_storage_2d_npot_mip_chain_works() {
    let mut ctx = compressed_context(GlApi::WebGl2);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.tex_storage_2d(
        constants::TEXTURE_2D,
        4,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        12,
        12,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    {
        let texture = ctx.textures.get(&tex).expect("texture");
        assert_eq!(texture.level_dims(0, 0), Some((12, 12)));
        assert_eq!(texture.level_dims(0, 1), Some((6, 6)));
        assert_eq!(texture.level_dims(0, 2), Some((3, 3)));
        assert_eq!(texture.level_dims(0, 3), Some((1, 1)));
        assert_eq!(texture.level_bytes(0, 0), 72);
        assert_eq!(texture.level_bytes(0, 1), 32);
        assert_eq!(texture.level_bytes(0, 2), 8);
        assert_eq!(texture.level_bytes(0, 3), 8);
        assert_eq!(
            texture.level_gl_format(0, 0),
            Some((constants::COMPRESSED_RGB_S3TC_DXT1_EXT, 0))
        );
        assert!(texture.is_complete(true));
    }
    let red = dxt1_block(rgb565(255, 0, 0), 0, 0);
    let green = dxt1_block(rgb565(0, 255, 0), 0, 0);
    let blue = dxt1_block(rgb565(0, 0, 255), 0, 0);
    let white = dxt1_block(rgb565(255, 255, 255), 0, 0);
    let level_data = [
        (0, 12, 12, vec![red[0..8].to_vec(); 9]),
        (1, 6, 6, vec![green[0..8].to_vec(); 4]),
        (2, 3, 3, vec![blue[0..8].to_vec(); 1]),
        (3, 1, 1, vec![white[0..8].to_vec(); 1]),
    ];
    for (level_index, w, h, blocks) in level_data {
        let data: Vec<u8> = blocks.concat();
        ctx.compressed_tex_sub_image_2d(
            constants::TEXTURE_2D,
            level_index,
            0,
            0,
            w,
            h,
            constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
            &data,
        );
        assert_eq!(
            ctx.get_error(),
            constants::NO_ERROR,
            "level {level_index} sub upload"
        );
    }
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));

    let sampler = sampler_2d(&mut ctx);
    let level0 = sample_2d(&mut ctx, &sampler, constants::TEXTURE_2D, tex, 0.5, 0.5);
    assert_pixel(level0, [255, 0, 0, 255], "NPOT level 0");
    ctx.tex_parameteri(constants::TEXTURE_2D, constants::TEXTURE_BASE_LEVEL, 2);
    let level2 = sample_2d(&mut ctx, &sampler, constants::TEXTURE_2D, tex, 0.5, 0.5);
    assert_pixel(level2, [0, 0, 255, 255], "NPOT level 2");
    ctx.tex_parameteri(constants::TEXTURE_2D, constants::TEXTURE_BASE_LEVEL, 3);
    let level3 = sample_2d(&mut ctx, &sampler, constants::TEXTURE_2D, tex, 0.5, 0.5);
    assert_pixel(level3, [255, 255, 255, 255], "NPOT level 3");

    // Partial-edge block widths are allowed at the level edge, not before it.
    ctx.compressed_tex_sub_image_2d(
        constants::TEXTURE_2D,
        1,
        0,
        0,
        2,
        4,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        &[0u8; 8],
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    let bad = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, bad);
    ctx.tex_storage_2d(
        constants::TEXTURE_2D,
        1,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        6,
        4,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    let cube = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_CUBE_MAP, cube);
    ctx.tex_storage_2d(
        constants::TEXTURE_CUBE_MAP,
        2,
        constants::COMPRESSED_RGBA_S3TC_DXT5_EXT,
        4,
        4,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert!(ctx
        .textures
        .get(&cube)
        .is_some_and(|texture| texture.is_cube_complete()));
}

#[test]
fn compressed_tex_storage_3d_array_succeeds_and_3d_rejected() {
    let mut ctx = compressed_context(GlApi::WebGl2);
    let array = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D_ARRAY, array);
    ctx.tex_storage_3d(
        constants::TEXTURE_2D_ARRAY,
        2,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        8,
        8,
        2,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    {
        let texture = ctx.textures.get(&array).expect("array texture");
        assert_eq!(texture.level_dims(0, 0), Some((8, 8)));
        assert_eq!(texture.level_depth(0, 0), 2);
        assert_eq!(texture.level_bytes(0, 0), 64);
        assert_eq!(texture.level_dims(0, 1), Some((4, 4)));
        assert_eq!(texture.level_depth(0, 1), 2);
        assert_eq!(texture.level_bytes(0, 1), 16);
    }
    let sampler = sampler_array(&mut ctx);
    let black = sample_array(&mut ctx, &sampler, array, 0.0);
    assert_pixel(black, [0, 0, 0, 255], "zeroed array layer 0");
    let black1 = sample_array(&mut ctx, &sampler, array, 1.0);
    assert_pixel(black1, [0, 0, 0, 255], "zeroed array layer 1");

    let red = dxt1_block(rgb565(255, 0, 0), 0, 0);
    let layer_data = vec![red[0..8].to_vec(); 4].concat();
    ctx.compressed_tex_sub_image_3d(
        constants::TEXTURE_2D_ARRAY,
        0,
        0,
        0,
        1,
        8,
        8,
        1,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        &layer_data,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let layer0 = sample_array(&mut ctx, &sampler, array, 0.0);
    let layer1 = sample_array(&mut ctx, &sampler, array, 1.0);
    assert_pixel(layer0, [0, 0, 0, 255], "array layer 0 stays black");
    assert_pixel(layer1, [255, 0, 0, 255], "array layer 1 patched red");

    // compressedTexImage3D on a mutable 2D array uploads every layer at once.
    let mutable = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D_ARRAY, mutable);
    let two_layers = vec![red[0..8].to_vec(); 2].concat();
    ctx.compressed_tex_image_3d(
        constants::TEXTURE_2D_ARRAY,
        0,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        4,
        4,
        2,
        0,
        &two_layers,
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let mutable_pixel = sample_array(&mut ctx, &sampler, mutable, 1.0);
    assert_pixel(mutable_pixel, [255, 0, 0, 255], "mutable array upload");

    let volume = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_3D, volume);
    ctx.tex_storage_3d(
        constants::TEXTURE_3D,
        1,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        4,
        4,
        4,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.compressed_tex_image_3d(
        constants::TEXTURE_3D,
        0,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        4,
        4,
        4,
        0,
        &[0u8; 64],
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.compressed_tex_sub_image_3d(
        constants::TEXTURE_3D,
        0,
        0,
        0,
        0,
        4,
        4,
        1,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        &red,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    ctx.bind_texture(constants::TEXTURE_2D_ARRAY, array);
    ctx.compressed_tex_image_3d(
        constants::TEXTURE_2D_ARRAY,
        0,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        4,
        4,
        1,
        0,
        &red,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    let bad_array = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D_ARRAY, bad_array);
    ctx.tex_storage_3d(
        constants::TEXTURE_2D_ARRAY,
        1,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        6,
        4,
        1,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.tex_storage_3d(
        constants::TEXTURE_2D_ARRAY,
        1,
        constants::COMPRESSED_RGB_S3TC_DXT1_EXT,
        4,
        4,
        MAX_ARRAY_TEXTURE_LAYERS as i32 + 1,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
}

#[test]
fn compressed_tex_image_2d_validation_matches_cts_order() {
    let mut ctx = compressed_context(GlApi::WebGl2);
    let format = constants::COMPRESSED_RGB_S3TC_DXT1_EXT;
    let block = dxt1_block(rgb565(255, 0, 0), 0, 0);
    let tex = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, tex);

    ctx.compressed_tex_image_2d(constants::TEXTURE_3D, 0, format, 4, 4, 0, &block);
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    ctx.bind_texture(constants::TEXTURE_2D, 0);
    ctx.compressed_tex_image_2d(constants::TEXTURE_2D, 0, format, 4, 4, 0, &block);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    let immutable = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, immutable);
    ctx.tex_storage_2d(constants::TEXTURE_2D, 1, format, 4, 4);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.compressed_tex_image_2d(constants::TEXTURE_2D, 0, format, 4, 4, 0, &block);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.compressed_tex_image_2d(constants::TEXTURE_2D, 0, format, 4, 4, 1, &block);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.compressed_tex_image_2d(constants::TEXTURE_2D, -1, format, 4, 4, 0, &block);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.compressed_tex_image_2d(constants::TEXTURE_2D, 0, format, -4, 4, 0, &block);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);

    let cube = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_CUBE_MAP, cube);
    ctx.compressed_tex_image_2d(
        constants::TEXTURE_CUBE_MAP_POSITIVE_X,
        0,
        format,
        4,
        8,
        0,
        &block,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);

    ctx.bind_texture(constants::TEXTURE_2D, tex);
    ctx.compressed_tex_image_2d(constants::TEXTURE_2D, 31, format, 1, 1, 0, &block);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.compressed_tex_image_2d(constants::TEXTURE_2D, 0, format, 8192, 4, 0, &block);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.compressed_tex_image_2d(constants::TEXTURE_2D, 0, format, 4, 4, 0, &block[..7]);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    let odd = vec![0u8; 16];
    ctx.compressed_tex_image_2d(constants::TEXTURE_2D, 0, format, 5, 4, 0, &odd);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.compressed_tex_image_2d(
        constants::TEXTURE_2D,
        1,
        format,
        3,
        3,
        0,
        &dxt1_block(rgb565(255, 0, 0), 0, 0),
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    // WebGL 1 rejects a non-power-of-two base size above level 0 with INVALID_VALUE.
    let mut gl1 = compressed_context(GlApi::WebGl1);
    let tex1 = gl1.create_texture();
    gl1.bind_texture(constants::TEXTURE_2D, tex1);
    gl1.compressed_tex_image_2d(
        constants::TEXTURE_2D,
        1,
        format,
        3,
        3,
        0,
        &dxt1_block(rgb565(255, 0, 0), 0, 0),
    );
    assert_eq!(gl1.get_error(), constants::INVALID_VALUE);
}

#[test]
fn compressed_tex_sub_image_2d_validation_matches_cts_order() {
    let mut ctx = compressed_context(GlApi::WebGl2);
    let format = constants::COMPRESSED_RGB_S3TC_DXT1_EXT;
    let red = dxt1_block(rgb565(255, 0, 0), 0, 0);
    let mut data = Vec::new();
    for _ in 0..4 {
        data.extend_from_slice(&red);
    }
    let tex = upload_2d(&mut ctx, format, 8, 8, &data);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);

    ctx.compressed_tex_sub_image_2d(constants::TEXTURE_2D, 1, 0, 0, 4, 4, format, &red);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.compressed_tex_sub_image_2d(
        constants::TEXTURE_2D,
        0,
        0,
        0,
        4,
        4,
        constants::COMPRESSED_RGBA_S3TC_DXT1_EXT,
        &[0u8; 1],
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.compressed_tex_sub_image_2d(constants::TEXTURE_2D, 0, 4, 0, 8, 4, format, &red);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.compressed_tex_sub_image_2d(constants::TEXTURE_2D, 0, 0, 0, 4, 4, format, &red[..7]);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.compressed_tex_sub_image_2d(constants::TEXTURE_2D, 0, 2, 0, 4, 4, format, &red);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    let two_blocks = [red.clone(), red.clone()].concat();
    ctx.compressed_tex_sub_image_2d(constants::TEXTURE_2D, 0, 0, 0, 6, 4, format, &two_blocks);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    // Negative control: a valid block patch succeeds without touching other blocks.
    ctx.compressed_tex_sub_image_2d(constants::TEXTURE_2D, 0, 4, 4, 4, 4, format, &red);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
    assert_eq!(
        ctx.textures.get(&tex).and_then(|t| t.level_dims(0, 0)),
        Some((8, 8))
    );
}

#[test]
fn compressed_tex_image_3d_validation_matches_cts_order() {
    let mut ctx = compressed_context(GlApi::WebGl2);
    let format = constants::COMPRESSED_RGB_S3TC_DXT1_EXT;
    let red = dxt1_block(rgb565(255, 0, 0), 0, 0);
    let array = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D_ARRAY, array);

    ctx.compressed_tex_image_3d(constants::TEXTURE_2D, 0, format, 4, 4, 1, 0, &red);
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    ctx.compressed_tex_image_3d(constants::TEXTURE_2D_ARRAY, 0, format, 4, 4, 1, 1, &red);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.compressed_tex_image_3d(
        constants::TEXTURE_2D_ARRAY,
        0,
        format,
        4,
        4,
        MAX_ARRAY_TEXTURE_LAYERS as i32 + 1,
        0,
        &red,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.compressed_tex_image_3d(constants::TEXTURE_2D_ARRAY, 0, format, 4, 4, 2, 0, &red);
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    let odd = vec![0u8; 16];
    ctx.compressed_tex_image_3d(constants::TEXTURE_2D_ARRAY, 0, format, 5, 4, 1, 0, &odd);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    ctx.compressed_tex_image_3d(constants::TEXTURE_2D_ARRAY, 0, format, 4, 4, 1, 0, &red);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let two_layers = [red.clone(), red.clone()].concat();

    ctx.compressed_tex_sub_image_3d(
        constants::TEXTURE_2D_ARRAY,
        0,
        0,
        0,
        0,
        4,
        4,
        2,
        format,
        &two_layers,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    ctx.compressed_tex_sub_image_3d(
        constants::TEXTURE_2D_ARRAY,
        0,
        0,
        0,
        0,
        4,
        4,
        1,
        constants::COMPRESSED_RGBA_S3TC_DXT1_EXT,
        &red[..7],
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.compressed_tex_sub_image_3d(
        constants::TEXTURE_2D_ARRAY,
        0,
        2,
        0,
        0,
        2,
        4,
        1,
        format,
        &red,
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.compressed_tex_sub_image_3d(
        constants::TEXTURE_2D_ARRAY,
        0,
        0,
        0,
        0,
        4,
        4,
        1,
        format,
        &red[..7],
    );
    assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    assert_eq!(ctx.memory_used_bytes(), scan_memory(&ctx));
}

#[test]
fn compressed_levels_reject_uncompressed_writes_and_mipmaps() {
    let mut ctx = compressed_context(GlApi::WebGl2);
    let format = constants::COMPRESSED_RGB_S3TC_DXT1_EXT;
    let red = dxt1_block(rgb565(255, 0, 0), 0, 0);
    let _tex = upload_2d(&mut ctx, format, 4, 4, &red);

    ctx.generate_mipmap(constants::TEXTURE_2D);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.tex_sub_image_2d(
        constants::TEXTURE_2D,
        0,
        0,
        0,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        &[1, 2, 3, 4],
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.copy_tex_sub_image_2d(constants::TEXTURE_2D, 0, 0, 0, 0, 0, 1, 1);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    let stored = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, stored);
    ctx.tex_storage_2d(constants::TEXTURE_2D, 1, format, 4, 4);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.generate_mipmap(constants::TEXTURE_2D);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    let array = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D_ARRAY, array);
    ctx.compressed_tex_image_3d(constants::TEXTURE_2D_ARRAY, 0, format, 4, 4, 1, 0, &red);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    ctx.tex_sub_image_3d(
        constants::TEXTURE_2D_ARRAY,
        0,
        0,
        0,
        0,
        1,
        1,
        1,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        &[1, 2, 3, 4],
    );
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.copy_tex_sub_image_3d(constants::TEXTURE_2D_ARRAY, 0, 0, 0, 0, 0, 0, 1, 1);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
}
