// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

#[test]
fn blend_alpha_over() {
    let state = BlendState {
        enabled: true,
        src_rgb: BlendFactor::SrcAlpha,
        dst_rgb: BlendFactor::OneMinusSrcAlpha,
        src_alpha: BlendFactor::One,
        dst_alpha: BlendFactor::OneMinusSrcAlpha,
        ..BlendState::default()
    };
    let out = blend_rgba([1.0, 0.0, 0.0, 0.5], [0.0, 0.0, 1.0, 1.0], &state);
    assert_close(out, [0.5, 0.0, 0.5, 1.0]);
}

#[test]
fn blend_separate_rgb_and_alpha() {
    let state = BlendState {
        enabled: true,
        src_rgb: BlendFactor::One,
        dst_rgb: BlendFactor::Zero,
        src_alpha: BlendFactor::Zero,
        dst_alpha: BlendFactor::One,
        ..BlendState::default()
    };
    let out = blend_rgba([1.0, 0.5, 0.25, 1.0], [0.0, 0.0, 0.0, 0.25], &state);
    assert_close(out, [1.0, 0.5, 0.25, 0.25]);
}

#[test]
fn blend_subtract_variants() {
    let subtract = BlendState {
        enabled: true,
        src_rgb: BlendFactor::One,
        dst_rgb: BlendFactor::One,
        dst_alpha: BlendFactor::One,
        eq_rgb: BlendEquation::Subtract,
        eq_alpha: BlendEquation::Subtract,
        ..BlendState::default()
    };
    assert_close(
        blend_rgba([1.0; 4], [0.25, 0.5, 0.75, 0.25], &subtract),
        [0.75, 0.5, 0.25, 0.75],
    );
    let reverse = BlendState {
        eq_rgb: BlendEquation::ReverseSubtract,
        eq_alpha: BlendEquation::ReverseSubtract,
        ..subtract
    };
    assert_close(
        blend_rgba([0.25, 0.5, 0.75, 0.25], [1.0; 4], &reverse),
        [0.75, 0.5, 0.25, 0.75],
    );
}

#[test]
fn blend_min_max_ignore_factors() {
    let min = BlendState {
        enabled: true,
        src_rgb: BlendFactor::One,
        dst_rgb: BlendFactor::Zero,
        eq_rgb: BlendEquation::Min,
        eq_alpha: BlendEquation::Min,
        ..BlendState::default()
    };
    assert_close(
        blend_rgba([0.2, 0.9, 0.4, 0.6], [0.8, 0.1, 0.4, 0.3], &min),
        [0.2, 0.1, 0.4, 0.3],
    );
    let max = BlendState {
        eq_rgb: BlendEquation::Max,
        eq_alpha: BlendEquation::Max,
        ..min
    };
    assert_close(
        blend_rgba([0.2, 0.9, 0.4, 0.6], [0.8, 0.1, 0.4, 0.3], &max),
        [0.8, 0.9, 0.4, 0.6],
    );
}

#[test]
fn blend_constant_color_and_saturate() {
    let constant = BlendState {
        enabled: true,
        src_rgb: BlendFactor::ConstantColor,
        dst_rgb: BlendFactor::Zero,
        src_alpha: BlendFactor::ConstantAlpha,
        dst_alpha: BlendFactor::Zero,
        constant_color: [0.1, 0.2, 0.3, 0.4],
        ..BlendState::default()
    };
    assert_close(
        blend_rgba([1.0; 4], [0.0; 4], &constant),
        [0.1, 0.2, 0.3, 0.4],
    );
    let saturate = BlendState {
        enabled: true,
        src_rgb: BlendFactor::SrcAlphaSaturate,
        dst_rgb: BlendFactor::Zero,
        ..BlendState::default()
    };
    assert_close(
        blend_rgba([1.0, 1.0, 1.0, 0.5], [0.0, 0.0, 0.0, 0.25], &saturate),
        [0.5, 0.5, 0.5, 0.5],
    );
}

#[test]
fn blend_factor_covers_all_variants() {
    let src = [0.2, 0.4, 0.6, 0.5];
    let dst = [0.1, 0.3, 0.5, 0.25];
    let c = [0.7, 0.8, 0.9, 0.4];
    let f = |factor| blend_factor(factor, src, dst, c);
    assert_close(f(BlendFactor::Zero), [0.0; 4]);
    assert_close(f(BlendFactor::One), [1.0; 4]);
    assert_close(f(BlendFactor::SrcColor), src);
    assert_close(f(BlendFactor::OneMinusSrcColor), [0.8, 0.6, 0.4, 0.5]);
    assert_close(f(BlendFactor::DstColor), dst);
    assert_close(f(BlendFactor::OneMinusDstColor), [0.9, 0.7, 0.5, 0.75]);
    assert_close(f(BlendFactor::SrcAlpha), [0.5; 4]);
    assert_close(f(BlendFactor::OneMinusSrcAlpha), [0.5; 4]);
    assert_close(f(BlendFactor::DstAlpha), [0.25; 4]);
    assert_close(f(BlendFactor::OneMinusDstAlpha), [0.75; 4]);
    assert_close(f(BlendFactor::ConstantColor), c);
    assert_close(f(BlendFactor::OneMinusConstantColor), [0.3, 0.2, 0.1, 0.6]);
    assert_close(f(BlendFactor::ConstantAlpha), [0.4; 4]);
    assert_close(f(BlendFactor::OneMinusConstantAlpha), [0.6; 4]);
    assert_close(f(BlendFactor::SrcAlphaSaturate), [0.5, 0.5, 0.5, 1.0]);
}

#[test]
fn blend_disabled_returns_source() {
    let state = BlendState {
        enabled: false,
        ..BlendState::default()
    };
    assert_close(
        blend_rgba([0.1, 0.2, 0.3, 0.4], [0.9; 4], &state),
        [0.1, 0.2, 0.3, 0.4],
    );
}

#[test]
fn blend_fast_paths_match_general_path() {
    let samples = [
        ([1.0, 0.0, 0.0, 0.5], [0.0, 0.0, 1.0, 1.0]),
        ([0.25, 0.5, 0.75, 1.0], [0.1, 0.2, 0.3, 0.4]),
        ([0.0, 0.0, 0.0, 0.0], [1.0, 1.0, 1.0, 1.0]),
        ([0.9, 0.8, 0.7, 0.3], [0.2, 0.4, 0.6, 0.8]),
    ];
    let standard = BlendState {
        enabled: true,
        src_rgb: BlendFactor::SrcAlpha,
        dst_rgb: BlendFactor::OneMinusSrcAlpha,
        src_alpha: BlendFactor::SrcAlpha,
        dst_alpha: BlendFactor::OneMinusSrcAlpha,
        ..BlendState::default()
    };
    let premultiplied = BlendState {
        enabled: true,
        src_rgb: BlendFactor::One,
        dst_rgb: BlendFactor::OneMinusSrcAlpha,
        src_alpha: BlendFactor::One,
        dst_alpha: BlendFactor::OneMinusSrcAlpha,
        ..BlendState::default()
    };
    for (src, dst) in samples {
        assert_bits(
            blend_rgba(src, dst, &standard),
            general_blend(src, dst, &standard),
        );
        assert_bits(
            blend_rgba(src, dst, &premultiplied),
            general_blend(src, dst, &premultiplied),
        );
    }
}

#[test]
fn blend_fast_paths_require_matching_alpha_factors() {
    // RGB matches the standard fast path but alpha does not, so the general path runs.
    let mixed = BlendState {
        enabled: true,
        src_rgb: BlendFactor::SrcAlpha,
        dst_rgb: BlendFactor::OneMinusSrcAlpha,
        src_alpha: BlendFactor::One,
        dst_alpha: BlendFactor::Zero,
        ..BlendState::default()
    };
    let src = [1.0, 0.0, 0.0, 0.5];
    let dst = [0.0, 0.0, 1.0, 1.0];
    assert_bits(
        blend_rgba(src, dst, &mixed),
        general_blend(src, dst, &mixed),
    );
    // The alpha lane differs from the fast-path formula, proving the guard is load-bearing.
    let fast = BlendState {
        src_alpha: BlendFactor::SrcAlpha,
        dst_alpha: BlendFactor::OneMinusSrcAlpha,
        ..mixed
    };
    assert_ne!(
        blend_rgba(src, dst, &mixed)[3].to_bits(),
        blend_rgba(src, dst, &fast)[3].to_bits()
    );
}

#[test]
fn blend_non_add_equations_bypass_fast_paths() {
    let src = [0.2, 0.9, 0.4, 0.6];
    let dst = [0.8, 0.1, 0.4, 0.3];
    let base = BlendState {
        enabled: true,
        src_rgb: BlendFactor::SrcAlpha,
        dst_rgb: BlendFactor::OneMinusSrcAlpha,
        src_alpha: BlendFactor::SrcAlpha,
        dst_alpha: BlendFactor::OneMinusSrcAlpha,
        ..BlendState::default()
    };
    for eq in [
        BlendEquation::Subtract,
        BlendEquation::Min,
        BlendEquation::Max,
    ] {
        let state = BlendState {
            eq_rgb: eq,
            eq_alpha: eq,
            ..base
        };
        assert_bits(
            blend_rgba(src, dst, &state),
            general_blend(src, dst, &state),
        );
    }
    let constant = BlendState {
        src_rgb: BlendFactor::ConstantColor,
        dst_rgb: BlendFactor::ConstantColor,
        constant_color: [0.1, 0.2, 0.3, 0.4],
        ..base
    };
    assert_bits(
        blend_rgba(src, dst, &constant),
        general_blend(src, dst, &constant),
    );
}

#[test]
fn blend_additive_and_multiply_fast_paths_match_general_path() {
    let samples = [
        ([1.0, 0.0, 0.0, 0.5], [0.0, 0.0, 1.0, 1.0]),
        ([0.25, 0.5, 0.75, 1.0], [0.1, 0.2, 0.3, 0.4]),
        ([0.0, 0.0, 0.0, 0.0], [1.0, 1.0, 1.0, 1.0]),
        ([0.9, 0.8, 0.7, 0.3], [0.2, 0.4, 0.6, 0.8]),
        // Signed zero and negative lanes pin the exact-bit contract.
        ([-0.5, 0.0, -0.0, 0.25], [-0.0, -1.0, 0.5, -0.0]),
    ];
    let states = [
        BlendState {
            enabled: true,
            src_rgb: BlendFactor::One,
            dst_rgb: BlendFactor::One,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::One,
            ..BlendState::default()
        },
        BlendState {
            enabled: true,
            src_rgb: BlendFactor::SrcAlpha,
            dst_rgb: BlendFactor::One,
            src_alpha: BlendFactor::SrcAlpha,
            dst_alpha: BlendFactor::One,
            ..BlendState::default()
        },
        BlendState {
            enabled: true,
            src_rgb: BlendFactor::DstColor,
            dst_rgb: BlendFactor::Zero,
            src_alpha: BlendFactor::DstColor,
            dst_alpha: BlendFactor::Zero,
            ..BlendState::default()
        },
        // RGB alone matches additive; the alpha factors force the general path.
        BlendState {
            enabled: true,
            src_rgb: BlendFactor::One,
            dst_rgb: BlendFactor::One,
            src_alpha: BlendFactor::SrcAlpha,
            dst_alpha: BlendFactor::OneMinusSrcAlpha,
            ..BlendState::default()
        },
    ];
    for state in states {
        for (src, dst) in samples {
            assert_bits(
                blend_rgba(src, dst, &state),
                general_blend(src, dst, &state),
            );
        }
    }
}

#[test]
fn blend_separate_alpha_fast_paths_match_general_path() {
    let samples = [
        ([1.0, 0.0, 0.0, 0.5], [0.0, 0.0, 1.0, 1.0]),
        ([0.25, 0.5, 0.75, 1.0], [0.1, 0.2, 0.3, 0.4]),
        ([0.0, 0.0, 0.0, 0.0], [1.0, 1.0, 1.0, 1.0]),
        ([0.9, 0.8, 0.7, 0.3], [0.2, 0.4, 0.6, 0.8]),
        // Signed zero and an out-of-range alpha pin the exact-bit contract.
        ([-0.5, 0.0, -0.0, -0.0], [-0.0, -1.0, 0.5, 1.0]),
        ([1.6, -0.4, 0.5, 1.3], [0.2, 0.3, 0.4, 0.0]),
    ];
    let states = [
        // RGB `SRC_ALPHA`/`ONE_MINUS_SRC_ALPHA`, alpha `ZERO`/`ONE`.
        BlendState {
            enabled: true,
            src_rgb: BlendFactor::SrcAlpha,
            dst_rgb: BlendFactor::OneMinusSrcAlpha,
            src_alpha: BlendFactor::Zero,
            dst_alpha: BlendFactor::One,
            ..BlendState::default()
        },
        // RGB Add with alpha `ONE`/`ONE_MINUS_SRC_ALPHA` and `ReverseSubtract`.
        BlendState {
            enabled: true,
            src_rgb: BlendFactor::SrcAlpha,
            dst_rgb: BlendFactor::OneMinusSrcAlpha,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::OneMinusSrcAlpha,
            eq_rgb: BlendEquation::Add,
            eq_alpha: BlendEquation::ReverseSubtract,
            ..BlendState::default()
        },
    ];
    for state in states {
        for (src, dst) in samples {
            assert_bits(
                blend_rgba(src, dst, &state),
                general_blend(src, dst, &state),
            );
        }
    }
}

#[test]
fn blend_min_max_fast_paths_match_general_path() {
    let samples = [
        ([0.2, 0.9, 0.4, 0.6], [0.8, 0.1, 0.4, 0.3]),
        ([0.0, 0.0, 0.0, 0.0], [1.0, 1.0, 1.0, 1.0]),
        ([0.9, 0.8, 0.7, 0.3], [0.2, 0.4, 0.6, 0.8]),
        // Signed zero pins the component-wise bit contract against the general path.
        ([-0.0, 0.0, -0.5, 1.5], [0.0, -0.0, 0.5, -1.0]),
    ];
    for eq in [BlendEquation::Min, BlendEquation::Max] {
        // Factors are deliberately arbitrary: MIN/MAX must ignore them.
        let state = BlendState {
            enabled: true,
            src_rgb: BlendFactor::SrcAlpha,
            dst_rgb: BlendFactor::OneMinusDstColor,
            src_alpha: BlendFactor::ConstantAlpha,
            dst_alpha: BlendFactor::SrcAlphaSaturate,
            eq_rgb: eq,
            eq_alpha: eq,
            constant_color: [0.3, 0.6, 0.9, 0.4],
        };
        for (src, dst) in samples {
            assert_bits(
                blend_rgba(src, dst, &state),
                general_blend(src, dst, &state),
            );
        }
    }
}

#[test]
fn compare_func_tests() {
    assert!(CompareFunc::Less.test_f32(0.25, 0.5));
    assert!(!CompareFunc::Less.test_f32(0.5, 0.25));
    assert!(CompareFunc::Lequal.test_f32(0.5, 0.5));
    assert!(CompareFunc::Gequal.test_f32(0.5, 0.5));
    assert!(CompareFunc::Notequal.test_u8(3, 4));
    assert!(!CompareFunc::Never.test_u8(0, 0));
    assert!(CompareFunc::Always.test_u8(0, 255));
    assert!(CompareFunc::Equal.test_u8(7, 7));
    assert!(CompareFunc::Greater.test_u8(8, 7));
}

#[test]
fn stencil_ops_apply() {
    assert_eq!(StencilOp::Keep.apply(7, 42), 7);
    assert_eq!(StencilOp::Zero.apply(7, 42), 0);
    assert_eq!(StencilOp::Replace.apply(7, 42), 42);
    assert_eq!(StencilOp::Incr.apply(10, 0), 11);
    assert_eq!(StencilOp::Incr.apply(255, 0), 255);
    assert_eq!(StencilOp::IncrWrap.apply(255, 0), 0);
    assert_eq!(StencilOp::IncrWrap.apply(10, 0), 11);
    assert_eq!(StencilOp::Decr.apply(10, 0), 9);
    assert_eq!(StencilOp::Decr.apply(0, 0), 0);
    assert_eq!(StencilOp::DecrWrap.apply(0, 0), 255);
    assert_eq!(StencilOp::DecrWrap.apply(10, 0), 9);
    assert_eq!(StencilOp::Invert.apply(0b1010_1010, 0), 0b0101_0101);
}

#[test]
fn stencil_write_mask_preserves_bits() {
    assert_eq!(
        stencil_write(0b1111_0000, 0b0000_1111, 0b0000_1111),
        0b1111_1111
    );
    assert_eq!(stencil_write(0xAA, 0x55, 0x0F), 0xA5);
    assert_eq!(stencil_write(0xAA, 0x55, 0x00), 0xAA);
}

#[test]
fn stencil_test_uses_ref_and_read_mask() {
    let face = StencilFace {
        func: CompareFunc::Less,
        ref_val: 5,
        ..StencilFace::default()
    };
    assert!(stencil_test(&face, 10));
    assert!(!stencil_test(&face, 3));
    let masked = StencilFace {
        func: CompareFunc::Less,
        ref_val: 0x10,
        read_mask: 0x0F,
        ..StencilFace::default()
    };
    assert!(stencil_test(&masked, 0x1F));
    assert!(!stencil_test(&masked, 0x20));
}

#[test]
fn read_pixels_is_bottom_up_with_zero_padding() {
    let mut target = RenderTarget::new(2, 2, false, false).unwrap();
    fill(
        target.colors[0].as_mut().unwrap(),
        &[
            [1.0, 0.0, 0.0, 1.0],
            [0.0, 1.0, 0.0, 1.0],
            [0.0, 0.0, 1.0, 1.0],
            [1.0, 1.0, 1.0, 1.0],
        ],
    );
    let pixels = target.read_pixels_rgba8(0, 0, 0, 2, 2);
    assert_eq!(
        pixels,
        vec![
            0u8, 0, 255, 255, 255, 255, 255, 255, // bottom: blue, white
            255, 0, 0, 255, 0, 255, 0, 255, // top: red, green
        ]
    );
    let padded = target.read_pixels_rgba8(0, -1, -1, 2, 2);
    assert_eq!(
        padded,
        vec![
            0u8, 0, 0, 0, 0, 0, 0, 0, // GL row -1 is out of bounds
            0, 0, 0, 0, 0, 0, 255, 255, // GL row 0, x -1 zero, x 0 blue
        ]
    );
}

#[test]
fn read_pixels_rgba8_plane_copy_matches_reference() {
    let mut target = RenderTarget::new(4, 3, false, false).unwrap();
    {
        let plane = target.colors[0].as_mut().unwrap();
        for idx in 0..12 {
            let v = (idx % 5) as f32 / 5.0;
            plane.write_rgba(idx, [v, 0.2, 0.4, 1.0], [true; 4]);
        }
    }
    let (gl_x, gl_y, w, h) = (-1, 0, 3, 2);
    let actual = target.read_pixels_rgba8(0, gl_x, gl_y, w, h);
    // Reference is the old per-pixel read/convert path the bulk copy replaces.
    let mut expected = vec![0u8; (w * h * 4) as usize];
    let plane = target.colors[0].as_ref().unwrap();
    for row in 0..h {
        let ty = 3 - 1 - (gl_y + row);
        if !(0..3).contains(&ty) {
            continue;
        }
        for col in 0..w {
            let tx = gl_x + col;
            if !(0..4).contains(&tx) {
                continue;
            }
            let rgba = plane.read_rgba((ty * 4 + tx) as usize);
            let base = ((row * w + col) * 4) as usize;
            for ch in 0..4 {
                expected[base + ch] = to_u8(rgba[ch]);
            }
        }
    }
    assert_eq!(actual, expected);
}

#[test]
fn read_pixels_rgba32f_converts_with_zero_padding() {
    let mut target = RenderTarget::new(3, 2, false, false).unwrap();
    target.colors[0] = Some(ColorPlane::new_rgba32f(3, 2));
    {
        let plane = target.colors[0].as_mut().unwrap();
        for idx in 0..6 {
            let v = idx as f32 / 5.0;
            plane.write_rgba(idx, [v, 0.5, 2.0, -1.0], [true; 4]);
        }
    }
    let (gl_x, gl_y, w, h) = (-1, 0, 3, 2);
    let actual = target.read_pixels_rgba8(0, gl_x, gl_y, w, h);
    let mut expected = vec![0u8; (w * h * 4) as usize];
    let plane = target.colors[0].as_ref().unwrap();
    for row in 0..h {
        let ty = 2 - 1 - (gl_y + row);
        for col in 0..w {
            let tx = gl_x + col;
            if !(0..3).contains(&tx) {
                continue;
            }
            let rgba = plane.read_rgba((ty * 3 + tx) as usize);
            let base = ((row * w + col) * 4) as usize;
            for ch in 0..4 {
                expected[base + ch] = to_u8(rgba[ch]);
            }
        }
    }
    assert_eq!(actual, expected);
    // A rect fully outside the target still returns a zeroed buffer.
    assert_eq!(target.read_pixels_rgba8(0, 5, 5, 2, 2), vec![0u8; 16]);
    assert_eq!(target.read_pixels_rgba8(0, -4, -4, 2, 2), vec![0u8; 16]);
}

#[test]
fn blit_nearest_copies_pixels() {
    let mut src = RenderTarget::new(2, 2, false, false).unwrap();
    fill(
        src.colors[0].as_mut().unwrap(),
        &[
            [1.0, 0.0, 0.0, 1.0],
            [0.0, 1.0, 0.0, 1.0],
            [0.0, 0.0, 1.0, 1.0],
            [1.0, 1.0, 1.0, 1.0],
        ],
    );
    let mut dst = RenderTarget::new(2, 2, false, false).unwrap();
    dst.blit_color_from(&src, 0, 0, [0, 0, 2, 2], [0, 0, 2, 2], false, None);
    assert_eq!(dst.primary_rgba8().unwrap(), src.primary_rgba8().unwrap());
}

#[test]
fn blit_linear_blends_between_texels() {
    let mut src = RenderTarget::new(1, 2, false, false).unwrap();
    fill(
        src.colors[0].as_mut().unwrap(),
        &[[0.0, 0.0, 0.0, 1.0], [1.0, 1.0, 1.0, 1.0]],
    );
    let mut dst = RenderTarget::new(1, 1, false, false).unwrap();
    dst.blit_color_from(&src, 0, 0, [0, 0, 1, 2], [0, 0, 1, 1], true, None);
    assert_eq!(dst.primary_rgba8().unwrap(), &[128, 128, 128, 255][..]);
}

#[test]
fn blit_flips_when_source_rect_is_reversed() {
    let mut src = RenderTarget::new(2, 2, false, false).unwrap();
    fill(
        src.colors[0].as_mut().unwrap(),
        &[
            [1.0, 0.0, 0.0, 1.0],
            [0.0, 1.0, 0.0, 1.0],
            [0.0, 0.0, 1.0, 1.0],
            [1.0, 1.0, 1.0, 1.0],
        ],
    );
    let mut dst = RenderTarget::new(2, 2, false, false).unwrap();
    dst.blit_color_from(&src, 0, 0, [0, 2, 2, -2], [0, 0, 2, 2], false, None);
    let bytes = dst.primary_rgba8().unwrap();
    let pixel = |x: usize, y: usize| {
        let b = (y * 2 + x) * 4;
        [bytes[b], bytes[b + 1], bytes[b + 2], bytes[b + 3]]
    };
    assert_eq!(pixel(0, 0), [0, 0, 255, 255]);
    assert_eq!(pixel(1, 0), [255, 255, 255, 255]);
    assert_eq!(pixel(0, 1), [255, 0, 0, 255]);
    assert_eq!(pixel(1, 1), [0, 255, 0, 255]);
}

#[test]
fn blit_respects_scissor() {
    let mut src = RenderTarget::new(2, 2, false, false).unwrap();
    fill(src.colors[0].as_mut().unwrap(), &[[1.0; 4]; 4]);
    let mut dst = RenderTarget::new(2, 2, false, false).unwrap();
    dst.blit_color_from(
        &src,
        0,
        0,
        [0, 0, 2, 2],
        [0, 0, 2, 2],
        false,
        Some(Rect {
            x: 0,
            y: 0,
            w: 1,
            h: 1,
        }),
    );
    let bytes = dst.primary_rgba8().unwrap();
    let pixel = |x: usize, y: usize| {
        let b = (y * 2 + x) * 4;
        [bytes[b], bytes[b + 1], bytes[b + 2], bytes[b + 3]]
    };
    assert_eq!(pixel(0, 1), [255, 255, 255, 255]);
    assert_eq!(pixel(1, 1), [0, 0, 0, 0]);
    assert_eq!(pixel(0, 0), [0, 0, 0, 0]);
}

#[test]
fn with_colors_builds_mrt_planes_with_exact_formats() {
    let target = RenderTarget::with_colors(
        2,
        2,
        &[ColorFormat::Rgba8, ColorFormat::Rgba32F],
        true,
        false,
    )
    .unwrap();
    assert_eq!(
        target.colors[0].as_ref().unwrap().format(),
        ColorFormat::Rgba8
    );
    assert_eq!(
        target.colors[1].as_ref().unwrap().format(),
        ColorFormat::Rgba32F
    );
    assert!(target.colors[2].is_none());
    assert_eq!(target.byte_size(), 2 * 2 * 4 + 2 * 2 * 16 + 2 * 2 * 4);
    assert!(RenderTarget::with_colors(1, 1, &[ColorFormat::Rgba8; 5], false, false).is_err());
    // A depth-only FBO allocates no color planes.
    let depth_only = RenderTarget::with_colors(1, 1, &[], true, false).unwrap();
    assert!(depth_only.colors.iter().all(Option::is_none));
    assert!(depth_only.depth.is_some());
}

#[test]
fn clear_color_clears_every_allocated_plane() {
    let mut target = RenderTarget::with_colors(
        1,
        1,
        &[ColorFormat::Rgba8, ColorFormat::Rgba32F],
        false,
        false,
    )
    .unwrap();
    target.clear_color([0.25, 0.5, 0.75, 1.0], [true; 4], None);
    assert_eq!(
        target.read_pixels_rgba8(0, 0, 0, 1, 1),
        vec![64, 128, 191, 255]
    );
    assert_eq!(
        target.colors[1].as_ref().unwrap().read_rgba(0),
        [0.25, 0.5, 0.75, 1.0]
    );
}

#[test]
fn read_pixels_alignment_pads_rows() {
    let mut target = RenderTarget::new(1, 2, false, false).unwrap();
    target.clear_color_attachment(0, [1.0, 0.0, 0.0, 1.0], [true; 4], None);
    let tight = target.read_pixels_rgba8_aligned(0, 0, 0, 1, 2, 4);
    assert_eq!(tight.len(), 8);
    let padded = target.read_pixels_rgba8_aligned(0, 0, 0, 1, 2, 8);
    assert_eq!(padded.len(), 16);
    assert_eq!(&padded[..4], &tight[..4]);
    assert_eq!(&padded[8..12], &tight[4..8]);
    assert_eq!(&padded[4..8], &[0, 0, 0, 0]);
}

#[test]
fn read_pixels_rgba32f_preserves_hdr() {
    let mut target =
        RenderTarget::with_colors(2, 1, &[ColorFormat::Rgba32F], false, false).unwrap();
    {
        let plane = target.colors[0].as_mut().unwrap();
        plane.write_rgba(0, [2.0, -1.0, 0.5, 4.0], [true; 4]);
        plane.write_rgba(1, [0.25; 4], [true; 4]);
    }
    let floats = target.read_pixels_rgba32f(0, 0, 0, 2, 1, 4);
    assert_eq!(floats, vec![2.0, -1.0, 0.5, 4.0, 0.25, 0.25, 0.25, 0.25]);
    // The RGBA8 path clamps the same values to 8-bit.
    assert_eq!(
        target.read_pixels_rgba8(0, 0, 0, 2, 1),
        vec![255, 0, 128, 255, 64, 64, 64, 64]
    );
}

#[test]
fn gl_enum_round_trips() {
    assert_eq!(BlendFactor::from_gl(0x0302), Some(BlendFactor::SrcAlpha));
    assert_eq!(
        BlendFactor::from_gl(0x8004),
        Some(BlendFactor::OneMinusConstantAlpha)
    );
    assert_eq!(BlendFactor::from_gl(0x1234), None);
    assert_eq!(
        BlendEquation::from_gl(0x800B),
        Some(BlendEquation::ReverseSubtract)
    );
    assert_eq!(BlendEquation::from_gl(0x1234), None);
    assert_eq!(CompareFunc::from_gl(0x0203), Some(CompareFunc::Lequal));
    assert_eq!(CompareFunc::from_gl(0x1234), None);
    assert_eq!(StencilOp::from_gl(0x8508), Some(StencilOp::DecrWrap));
    assert_eq!(StencilOp::from_gl(0x1234), None);
}

#[test]
fn blit_source_rect_past_plane_is_clipped_without_panicking() {
    let src = solid_rgba8(4, 4, [10, 20, 30, 255]);
    let mut dst = solid_rgba8(4, 4, [0, 0, 0, 255]);
    // An 8-wide source rect over a 4-wide plane used to index past the plane.
    dst.blit_color_from(&src, 0, 0, [0, 0, 8, 4], [0, 0, 4, 4], false, None);
    let out = dst.primary_rgba8().expect("rgba8 plane");
    assert_eq!(&out[0..4], &[10, 20, 30, 255]);
}

#[test]
fn blit_in_bounds_1to1_still_uses_the_row_copy() {
    let src = solid_rgba8(4, 4, [1, 2, 3, 4]);
    let mut dst = solid_rgba8(4, 4, [0, 0, 0, 0]);
    dst.blit_color_from(&src, 0, 0, [0, 0, 4, 4], [0, 0, 4, 4], false, None);
    let out = dst.primary_rgba8().expect("rgba8 plane");
    assert_eq!(&out[0..4], &[1, 2, 3, 4]);
    assert_eq!(&out[out.len() - 4..], &[1, 2, 3, 4]);
}

#[test]
fn snapshot_rect_clamps_to_the_source_plane() {
    let src = solid_rgba8(1, 1, [7, 8, 9, 255]);
    // A 4096x4096 request against a 1x1 plane must allocate one texel, not 67 MiB.
    assert_eq!(src.snapshot_byte_size(0, [0, 0, 4096, 4096]), Some(4));
    let (temp, _) = src.snapshot_rect(0, [0, 0, 4096, 4096]).expect("snapshot");
    assert_eq!((temp.width, temp.height), (1, 1));
}

#[test]
fn srgb_plane_encodes_on_write_and_decodes_on_read() {
    let mut target = srgb_target(1, 1);
    assert_eq!(
        target.colors[0].as_ref().unwrap().format(),
        ColorFormat::Srgb8Alpha8
    );
    assert_eq!(target.colors[0].as_ref().unwrap().byte_size(), 4);
    target.colors[0]
        .as_mut()
        .unwrap()
        .write_rgba(0, [0.21586, 0.21586, 0.21586, 1.0], [true; 4]);
    assert_eq!(srgb_bytes(&target), &[128, 128, 128, 255]);
    // Reading decodes back to linear light, within one byte's worth of error.
    let back = target.colors[0].as_ref().unwrap().read_rgba(0);
    assert!((back[0] - 0.21586).abs() < 1e-3, "{:?}", back);
    assert!(
        (back[3] - 1.0).abs() < 1e-6,
        "alpha stays linear: {:?}",
        back
    );

    // A clear encodes too, and the primary bytes stay readable for uploads.
    target.clear_color_attachment(0, [0.21586, 0.21586, 0.21586, 1.0], [true; 4], None);
    assert_eq!(target.primary_rgba8(), Some(&[128u8, 128, 128, 255][..]));
}

#[test]
fn srgb_plane_blends_in_linear_space() {
    let mut target = srgb_target(1, 1);
    // Store an encoded mid-dark byte, then blend a linear 0.5 over it.
    target.colors[0]
        .as_mut()
        .unwrap()
        .write_rgba(0, [0.05127; 4], [true; 4]);
    assert_eq!(srgb_bytes(&target)[0], 64);
    let state = BlendState {
        enabled: true,
        src_rgb: BlendFactor::SrcAlpha,
        dst_rgb: BlendFactor::OneMinusSrcAlpha,
        src_alpha: BlendFactor::SrcAlpha,
        dst_alpha: BlendFactor::OneMinusSrcAlpha,
        ..BlendState::default()
    };
    let plane = target.colors[0].as_mut().unwrap();
    let dst = plane.read_rgba(0);
    let out = blend_rgba([0.5, 0.5, 0.5, 0.5], dst, &state);
    plane.write_rgba(0, out, [true; 4]);
    // 0.5 * 0.5 + 0.5 * 0.05127 = 0.2756 linear, which encodes to 143.
    assert_eq!(srgb_bytes(&target)[0], 143);
    // Negative control: blending the encoded bytes would land near 96 instead.
    assert_ne!(srgb_bytes(&target)[0], 96);
}

#[test]
fn srgb_blit_converts_between_encodings() {
    let mut linear = solid_rgba8(1, 1, [55, 55, 55, 255]);
    let mut srgb = srgb_target(1, 1);
    srgb.blit_color_from(&linear, 0, 0, [0, 0, 1, 1], [0, 0, 1, 1], false, None);
    assert_eq!(srgb_bytes(&srgb), &[128, 128, 128, 255]);
    // The reverse direction decodes back to the linear byte.
    let mut back = RenderTarget::new(1, 1, false, false).expect("target");
    back.blit_color_from(&srgb, 0, 0, [0, 0, 1, 1], [0, 0, 1, 1], false, None);
    assert_eq!(back.primary_rgba8(), Some(&[55u8, 55, 55, 255][..]));
    // A same-encoding copy keeps the exact bytes and takes the 1:1 row path.
    let mut srgb_copy = srgb_target(1, 1);
    srgb_copy.blit_color_from(&srgb, 0, 0, [0, 0, 1, 1], [0, 0, 1, 1], false, None);
    assert_eq!(srgb_bytes(&srgb_copy), srgb_bytes(&srgb));
    linear.clear_color_attachment(0, [0.0; 4], [true; 4], None);
    assert_eq!(linear.primary_rgba8(), Some(&[0u8; 4][..]));
}

#[test]
fn srgb_resize_and_snapshot_keep_the_encoding() {
    let mut target = srgb_target(2, 1);
    target.resize(4, 2).expect("resize");
    assert_eq!(
        target.colors[0].as_ref().unwrap().format(),
        ColorFormat::Srgb8Alpha8
    );
    assert_eq!(target.colors[0].as_ref().unwrap().byte_size(), 4 * 2 * 4);
    let (snapshot, _) = target.snapshot_rect(0, [0, 0, 2, 1]).expect("snapshot");
    assert_eq!(
        snapshot.colors[0].as_ref().unwrap().format(),
        ColorFormat::Srgb8Alpha8
    );
    assert_eq!(snapshot.colors[0].as_ref().unwrap().byte_size(), 2 * 4);
}

#[test]
fn blit_depth_scales_nearest_neighbour() {
    let src = seeded_depth(4, 4);
    let mut dst = sentinel_depth(2, 2);
    dst.blit_depth_from(&src, [0, 0, 4, 4], [0, 0, 2, 2], None);
    assert_eq!(
        dst.depth.as_ref().unwrap().as_slice(),
        &[1.0, 3.0, 9.0, 11.0]
    );
    // A depthless target is left alone rather than trapping.
    let mut plain = RenderTarget::new(2, 2, false, false).expect("target");
    plain.blit_depth_from(&src, [0, 0, 4, 4], [0, 0, 2, 2], None);
    assert!(plain.depth.is_none());
}

#[test]
fn blit_depth_flips_when_the_source_rect_is_reversed() {
    let src = seeded_depth(4, 4);
    let mut dst = sentinel_depth(4, 4);
    dst.blit_depth_from(&src, [0, 4, 4, -4], [0, 0, 4, 4], None);
    assert_eq!(
        dst.depth.as_ref().unwrap().as_slice(),
        &[12.0, 13.0, 14.0, 15.0, 8.0, 9.0, 10.0, 11.0, 4.0, 5.0, 6.0, 7.0, 0.0, 1.0, 2.0, 3.0]
    );
}

#[test]
fn blit_depth_clamps_oob_rects_and_scissor() {
    let src = seeded_depth(4, 4);
    // A destination rect that starts past the left edge only writes its visible half.
    let mut dst = sentinel_depth(4, 4);
    dst.blit_depth_from(&src, [0, 0, 4, 4], [2, 0, 4, 4], None);
    let depth = dst.depth.as_ref().unwrap();
    assert_eq!(
        [depth[0], depth[1], depth[2], depth[3]],
        [99.0, 99.0, 0.0, 1.0]
    );
    assert_eq!(
        [depth[12], depth[13], depth[14], depth[15]],
        [99.0, 99.0, 12.0, 13.0]
    );

    // Source pixels outside the read buffer leave destination pixels untouched.
    let mut clamped = sentinel_depth(4, 4);
    clamped.blit_depth_from(&src, [0, 0, 8, 8], [0, 0, 4, 4], None);
    let depth = clamped.depth.as_ref().unwrap();
    assert_eq!(
        &depth[8..16],
        &[1.0, 3.0, 99.0, 99.0, 9.0, 11.0, 99.0, 99.0]
    );
    assert!(depth[0..8].iter().all(|&d| d == 99.0));

    // A GL scissor keeps the top-down rows 2..4 and columns 0..2 only.
    let mut scissored = sentinel_depth(4, 4);
    scissored.blit_depth_from(
        &src,
        [0, 0, 4, 4],
        [0, 0, 4, 4],
        Some(Rect {
            x: 0,
            y: 0,
            w: 2,
            h: 2,
        }),
    );
    let depth = scissored.depth.as_ref().unwrap();
    assert_eq!([depth[0], depth[1], depth[2], depth[3]], [99.0; 4]);
    assert_eq!(
        [depth[8], depth[9], depth[10], depth[11]],
        [8.0, 9.0, 99.0, 99.0]
    );
    assert_eq!(
        [depth[12], depth[13], depth[14], depth[15]],
        [12.0, 13.0, 99.0, 99.0]
    );

    // Degenerate rects and empty scissors are no-ops.
    let mut empty = sentinel_depth(4, 4);
    empty.blit_depth_from(&src, [0, 0, 4, 4], [0, 0, 0, 4], None);
    empty.blit_depth_from(&src, [0, 0, 0, 0], [0, 0, 4, 4], None);
    empty.blit_depth_from(
        &src,
        [0, 0, 4, 4],
        [0, 0, 4, 4],
        Some(Rect {
            x: 9,
            y: 9,
            w: 1,
            h: 1,
        }),
    );
    assert!(empty.depth.as_ref().unwrap().iter().all(|d| *d == 99.0));
}

#[test]
fn blit_stencil_copies_and_flips() {
    let src = seeded_depth(4, 4);
    let mut dst = sentinel_depth(4, 4);
    dst.blit_stencil_from(&src, [0, 0, 4, 4], [0, 0, 4, 4], None);
    assert_eq!(dst.stencil.as_ref().unwrap(), src.stencil.as_ref().unwrap());

    let mut flipped = sentinel_depth(4, 4);
    flipped.blit_stencil_from(&src, [0, 4, 4, -4], [0, 0, 4, 4], None);
    assert_eq!(
        flipped.stencil.as_ref().unwrap(),
        &[12u8, 13, 14, 15, 8, 9, 10, 11, 4, 5, 6, 7, 0, 1, 2, 3]
    );

    // A stencilless target ignores the blit entirely.
    let mut plain = RenderTarget::new(4, 4, false, false).expect("target");
    plain.blit_stencil_from(&src, [0, 0, 4, 4], [0, 0, 4, 4], None);
    assert!(plain.stencil.is_none());
}

#[test]
fn read_pixels_typed_keeps_exact_float_rgba() {
    let target = float_target(&[[2.0, -1.0, 0.5, 4.0], [0.25, 0.25, 0.25, 0.25]]);
    let bytes = target
        .read_pixels_typed(0, 0, 0, 2, 1, GL_RGBA, GL_FLOAT, 4, 0, 0, 0)
        .expect("readback");
    assert_eq!(bytes.len(), 32);
    assert_eq!(
        f32s(&bytes),
        vec![2.0, -1.0, 0.5, 4.0, 0.25, 0.25, 0.25, 0.25]
    );

    // `RED` takes channel 0 only, and keeps HDR values intact.
    let red = target
        .read_pixels_typed(0, 0, 0, 2, 1, GL_RED, GL_FLOAT, 4, 0, 0, 0)
        .expect("readback");
    assert_eq!(f32s(&red), vec![2.0, 0.25]);

    // `RG` takes the first two channels.
    let rg = target
        .read_pixels_typed(0, 0, 0, 1, 1, GL_RG, GL_FLOAT, 4, 0, 0, 0)
        .expect("readback");
    assert_eq!(f32s(&rg), vec![2.0, -1.0]);
}

#[test]
fn read_pixels_typed_writes_half_float() {
    let target = float_target(&[[1.0, 0.5, 2.0, -1.0]]);
    let bytes = target
        .read_pixels_typed(0, 0, 0, 1, 1, GL_RGBA, GL_HALF_FLOAT, 4, 0, 0, 0)
        .expect("readback");
    let halves: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    assert_eq!(halves, vec![0x3C00, 0x3800, 0x4000, 0xBC00]);
    // The WebGL 1 spelling of the same type is accepted.
    let oes = target
        .read_pixels_typed(0, 0, 0, 1, 1, GL_RGBA, GL_HALF_FLOAT_OES, 4, 0, 0, 0)
        .expect("readback");
    assert_eq!(oes, bytes);
}

#[test]
fn read_pixels_typed_tight_rgba8_reads_bottom_up() {
    let mut target = RenderTarget::new(2, 2, false, false).expect("target");
    if let Some(ColorPlane::Rgba8(px)) = target.colors[0].as_mut() {
        px.bytes
            .copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
    }
    let bytes = target
        .read_pixels_typed(0, 0, 0, 2, 2, GL_RGBA, GL_UNSIGNED_BYTE, 4, 0, 0, 0)
        .expect("readback");
    assert_eq!(
        bytes,
        vec![9, 10, 11, 12, 13, 14, 15, 16, 1, 2, 3, 4, 5, 6, 7, 8]
    );
}

#[test]
fn read_pixels_typed_honors_pack_row_length_and_skips() {
    let mut target = RenderTarget::new(2, 2, false, false).expect("target");
    let pixels = [
        [1u8, 2, 3, 4],
        [5, 6, 7, 8],
        [9, 10, 11, 12],
        [13, 14, 15, 16],
    ];
    for (idx, px) in pixels.iter().enumerate() {
        let rgba = px.map(|b| b as f32 / 255.0);
        target.colors[0]
            .as_mut()
            .unwrap()
            .write_rgba(idx, rgba, [true; 4]);
    }
    // Two rows of two pixels, one row skipped, one pixel skipped, four texels per row.
    let bytes = target
        .read_pixels_typed(0, 0, 0, 2, 2, GL_RGBA, GL_UNSIGNED_BYTE, 4, 4, 1, 1)
        .expect("readback");
    assert_eq!(bytes.len(), 3 * 16);
    assert_eq!(&bytes[..16], &[0u8; 16]);
    // GL row 0 is the bottom plane row, which starts at top-down row 1.
    assert_eq!(&bytes[16..20], &[0; 4]);
    assert_eq!(&bytes[20..24], &[9, 10, 11, 12]);
    assert_eq!(&bytes[24..28], &[13, 14, 15, 16]);
    assert_eq!(&bytes[28..36], &[0u8; 8]);
    assert_eq!(&bytes[36..40], &[1, 2, 3, 4]);
    assert_eq!(&bytes[40..44], &[5, 6, 7, 8]);
    assert_eq!(&bytes[44..48], &[0u8; 4]);
    // Out-of-range columns and rows stay zero instead of trapping.
    let clipped = target
        .read_pixels_typed(0, -1, -1, 2, 2, GL_RGBA, GL_UNSIGNED_BYTE, 4, 0, 0, 0)
        .expect("readback");
    assert_eq!(clipped.len(), 16);
    assert_eq!(&clipped[..12], &[0u8; 12]);
}

#[test]
fn read_pixels_typed_rgba8_row_copy_preserves_pack_layout() {
    let mut target = RenderTarget::new(4, 4, false, false).expect("target");
    if let Some(ColorPlane::Rgba8(px)) = target.colors[0].as_mut() {
        for idx in 0..16u8 {
            let at = idx as usize * 4;
            px.bytes[at..at + 4].copy_from_slice(&[idx, 100 + idx, 200 + idx, 255]);
        }
    }
    // Positive x clips the right edge, clipped y spans both edges, and PACK_* adds
    // skipped pixels/rows plus alignment padding to every stride.
    let bytes = target
        .read_pixels_typed(0, 2, -1, 3, 6, GL_RGBA, GL_UNSIGNED_BYTE, 8, 5, 1, 1)
        .expect("readback");
    let mut expected = vec![0u8; 7 * 24];
    let rows = [
        None,
        None,
        Some((14u8, 15u8)),
        Some((10, 11)),
        Some((6, 7)),
        Some((2, 3)),
        None,
    ];
    for (dest_row, cols) in rows.iter().enumerate() {
        let Some((a, b)) = cols else { continue };
        let at = dest_row * 24 + 4;
        expected[at..at + 4].copy_from_slice(&[*a, 100 + a, 200 + a, 255]);
        expected[at + 4..at + 8].copy_from_slice(&[*b, 100 + b, 200 + b, 255]);
    }
    assert_eq!(bytes, expected);
}

#[test]
fn read_pixels_typed_rejects_bad_requests() {
    let target = RenderTarget::new(2, 2, false, false).expect("target");
    let read = |format, ty, align, row_len, skip_px, skip_rows, w, h| {
        target.read_pixels_typed(
            0, 0, 0, w, h, format, ty, align, row_len, skip_px, skip_rows,
        )
    };
    assert_eq!(
        read(0x1234, GL_UNSIGNED_BYTE, 4, 0, 0, 0, 1, 1),
        Err(INVALID_ENUM)
    );
    assert_eq!(read(GL_RGBA, 0x1234, 4, 0, 0, 0, 1, 1), Err(INVALID_ENUM));
    // A non-integer format needs a float or byte type, and vice versa.
    assert_eq!(
        read(GL_RED, GL_UNSIGNED_INT, 4, 0, 0, 0, 1, 1),
        Err(INVALID_OPERATION)
    );
    assert_eq!(
        read(GL_RED_INTEGER, GL_FLOAT, 4, 0, 0, 0, 1, 1),
        Err(INVALID_OPERATION)
    );
    // Overflowing row or row-count arithmetic fails cleanly, never a panic.
    assert_eq!(
        read(GL_RGBA, GL_UNSIGNED_BYTE, 4, 0, 0, u32::MAX, 1, 1),
        Err(OUT_OF_MEMORY)
    );
    assert_eq!(
        read(GL_RGBA, GL_UNSIGNED_BYTE, 4, 4, 16, 0, 2, 1),
        Err(INVALID_VALUE)
    );
    // A request past the readback cap fails before allocating.
    assert_eq!(
        read(GL_RGBA, GL_UNSIGNED_BYTE, 4, 0, 0, 0, u32::MAX, 1),
        Err(OUT_OF_MEMORY)
    );
    // Zero-sized reads are legal and empty.
    assert_eq!(
        read(GL_RGBA, GL_UNSIGNED_BYTE, 4, 0, 0, 0, 0, 0),
        Ok(Vec::new())
    );
}

#[test]
fn read_pixels_typed_integer_formats_use_stored_values() {
    let mut target = RenderTarget::new(1, 1, false, false).expect("target");
    target.colors[0]
        .as_mut()
        .unwrap()
        .write_rgba(0, [1.0, 0.5, 0.0, 1.0], [true; 4]);
    let bytes = target
        .read_pixels_typed(0, 0, 0, 1, 1, GL_RGBA_INTEGER, GL_UNSIGNED_INT, 4, 0, 0, 0)
        .expect("readback");
    let ints: Vec<u32> = bytes
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    assert_eq!(ints, vec![255, 128, 0, 255]);
    let signed = target
        .read_pixels_typed(0, 0, 0, 1, 1, GL_RED_INTEGER, GL_INT, 4, 0, 0, 0)
        .expect("readback");
    assert_eq!(signed, 255i32.to_le_bytes().to_vec());
}

#[test]
fn read_pixels_typed_capped_rejects_row_length_understatement() {
    let target = RenderTarget::new(2, 2, false, false).expect("target");
    // PACK_ROW_LENGTH = 1 keeps the packed size at 4 bytes, so only the texel-count
    // guard can reject this before a million-pixel loop or a 4 MiB allocation.
    let err = target.read_pixels_typed_capped(
        0,
        0,
        0,
        1 << 20,
        1,
        GL_RGBA,
        GL_UNSIGNED_BYTE,
        4,
        1,
        0,
        0,
        4096,
    );
    assert_eq!(err, Err(OUT_OF_MEMORY));
}

#[test]
fn srgb_read_pixels_returns_stored_bytes_or_decodes_floats() {
    let mut target = srgb_target(1, 1);
    match target.colors[0].as_mut().expect("plane") {
        ColorPlane::Rgba8(px) => px.bytes.copy_from_slice(&[128, 128, 128, 255]),
        ColorPlane::Rgba16F(_) | ColorPlane::Rgba32F(_) => panic!("expected an 8-bit plane"),
    }
    // Fixed-point destinations see the stored sRGB byte, not a decoded round trip.
    let bytes = target
        .read_pixels_typed(0, 0, 0, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, 4, 0, 0, 0)
        .expect("readback");
    assert_eq!(bytes, vec![128, 128, 128, 255]);
    // Float destinations decode RGB through the sRGB table; alpha stays linear.
    let floats = target
        .read_pixels_typed(0, 0, 0, 1, 1, GL_RGBA, GL_FLOAT, 4, 0, 0, 0)
        .expect("readback");
    let rgba = f32s(&floats);
    assert!((rgba[0] - 0.21586).abs() < 1e-4, "{:?}", rgba);
    assert_eq!(rgba[0], rgba[1]);
    assert_eq!(rgba[1], rgba[2]);
    assert!((rgba[3] - 1.0).abs() < 1e-6, "{:?}", rgba);
}

#[test]
fn fill_plane_f32_matches_reference_across_widths_and_values() {
    let values = [0.0f32, 1.0, 0.25, -0.0, f32::from_bits(0x3f80_0001)];
    for width in [1u32, 3, 5, 7, 15, 16, 17, 31, 32, 33, 63, 64, 65] {
        for height in [1u32, 3, 5] {
            let len = width as usize * height as usize;
            for value in values {
                let mut buf: Vec<f32> = (0..len).map(|i| (i as f32) * 0.001 - 0.5).collect();
                let before = buf.clone();
                let rects = [
                    Rect {
                        x: 0,
                        y: 0,
                        w: width as i32,
                        h: height as i32,
                    },
                    Rect {
                        x: 0,
                        y: 0,
                        w: width as i32,
                        h: 1,
                    },
                    Rect {
                        x: 1,
                        y: 0,
                        w: width as i32 - 1,
                        h: height as i32,
                    },
                    Rect {
                        x: (width / 3) as i32,
                        y: (height / 2) as i32,
                        w: (width / 2).max(1) as i32,
                        h: (height / 2).max(1) as i32,
                    },
                ];
                for rect in rects {
                    if rect.x + rect.w > width as i32 || rect.y + rect.h > height as i32 {
                        continue;
                    }
                    buf.copy_from_slice(&before);
                    let mut expected = before.clone();
                    for y in rect.y..rect.y + rect.h {
                        for x in rect.x..rect.x + rect.w {
                            expected[y as usize * width as usize + x as usize] = value;
                        }
                    }
                    fill_plane_f32(&mut buf, width, height, rect, value);
                    for (actual, want) in buf.iter().zip(&expected) {
                        assert_eq!(
                            actual.to_bits(),
                            want.to_bits(),
                            "w={width} h={height} rect={rect:?} value={value:?}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn clear_depth_simd_paths_match_reference() {
    let (width, height) = (37u32, 23u32);
    let mut target = RenderTarget::new(width, height, true, false).expect("target");
    let mut expected = vec![1.0f32; width as usize * height as usize];
    let full = Rect {
        x: 0,
        y: 0,
        w: width as i32,
        h: height as i32,
    };
    let rect = Rect {
        x: 3,
        y: 5,
        w: 19,
        h: 11,
    };
    let rect2 = Rect {
        x: 11,
        y: 2,
        w: 9,
        h: 7,
    };
    let check = |target: &RenderTarget, expected: &[f32], label: &str| {
        let depth = target.depth.as_ref().expect("depth");
        for (i, (actual, want)) in depth.iter().zip(expected).enumerate() {
            assert_eq!(actual.to_bits(), want.to_bits(), "{label} at {i}");
        }
    };
    let apply_rect = |expected: &mut [f32], scissor: Rect, value: f32| {
        let r = Rect {
            x: scissor.x,
            y: height as i32 - scissor.y - scissor.h,
            w: scissor.w,
            h: scissor.h,
        };
        for y in r.y..r.y + r.h {
            for x in r.x..r.x + r.w {
                expected[y as usize * width as usize + x as usize] = value;
            }
        }
    };

    target.clear_depth(0.0, true, None);
    target.materialize_depth();
    expected.fill(0.0);
    check(&target, &expected, "full zero");

    target.clear_depth(1.0, true, None);
    target.materialize_depth();
    expected.fill(1.0);
    check(&target, &expected, "full one");

    target.clear_depth(0.25, true, None);
    target.clear_depth(0.25, true, Some(rect));
    target.materialize_depth();
    expected.fill(0.25);
    check(&target, &expected, "deferred same value scissor");

    target.clear_depth(0.75, true, Some(rect2));
    target.materialize_depth();
    apply_rect(&mut expected, rect2, 0.75);
    check(&target, &expected, "scissored change");

    target.clear_depth(0.5, true, Some(full));
    target.materialize_depth();
    expected.fill(0.5);
    check(&target, &expected, "full scissor");

    target.clear_depth(1.0, true, None);
    target.clear_depth(0.5, true, Some(rect));
    target.materialize_depth();
    expected.fill(1.0);
    apply_rect(&mut expected, rect, 0.5);
    check(&target, &expected, "deferred different value scissor");
}

#[test]
fn fill_rgba8_pattern_large_spans_match_reference() {
    let threshold = PATTERN_COPY_MIN_BYTES;
    for len in [
        threshold - 17,
        threshold - 4,
        threshold - 1,
        threshold,
        threshold + 1,
        threshold + 3,
        threshold + 16,
        threshold + 65,
        threshold * 2 + 3,
    ] {
        for packed in [[1u8, 2, 3, 4], [13, 13, 26, 255], [255, 0, 128, 7]] {
            let mut buf = vec![0xA5u8; len];
            fill_rgba8_pattern(&mut buf, packed);
            for (i, byte) in buf.iter().enumerate() {
                assert_eq!(*byte, packed[i % 4], "len={len} i={i} packed={packed:?}");
            }
        }
    }
    let (width, height) = (257u32, 129u32);
    for rect in [
        Rect {
            x: 0,
            y: 0,
            w: width as i32,
            h: height as i32,
        },
        Rect {
            x: 0,
            y: 3,
            w: width as i32,
            h: 65,
        },
        Rect {
            x: 3,
            y: 2,
            w: 200,
            h: 100,
        },
    ] {
        for packed in [[9u8; 4], [13, 13, 26, 255], [1, 2, 3, 4]] {
            let mut buf: Vec<u8> = (0..width as usize * height as usize * 4)
                .map(|i| (i as u8).wrapping_mul(29).wrapping_add(7))
                .collect();
            let before = buf.clone();
            fill_rgba8_rect(&mut buf, width, height, rect, packed);
            for y in 0..height as i32 {
                for x in 0..width as i32 {
                    let base = (y as usize * width as usize + x as usize) * 4;
                    let inside =
                        x >= rect.x && x < rect.x + rect.w && y >= rect.y && y < rect.y + rect.h;
                    let want = if inside {
                        packed
                    } else {
                        [
                            before[base],
                            before[base + 1],
                            before[base + 2],
                            before[base + 3],
                        ]
                    };
                    assert_eq!(&buf[base..base + 4], &want);
                }
            }
        }
    }
}

#[test]
fn read_pixels_typed_capped_picking_subrect_and_clamping() {
    let (width, height) = (7u32, 5u32);
    let mut target = RenderTarget::new(width, height, false, false).expect("target");
    if let Some(ColorPlane::Rgba8(px)) = target.colors[0].as_mut() {
        for idx in 0..(width * height) as usize {
            let base = idx as u8;
            px.bytes[idx * 4..idx * 4 + 4].copy_from_slice(&[
                base,
                base.wrapping_add(40),
                base.wrapping_add(80),
                255,
            ]);
        }
    }
    let read = |x: i32, y: i32, w: u32, h: u32, max_bytes: usize| {
        target.read_pixels_typed_capped(
            0,
            x,
            y,
            w,
            h,
            GL_RGBA,
            GL_UNSIGNED_BYTE,
            4,
            0,
            0,
            0,
            max_bytes,
        )
    };
    let pixel = |x: usize, y: usize| -> [u8; 4] {
        let base = y * width as usize + x;
        [
            base as u8,
            (base as u8).wrapping_add(40),
            (base as u8).wrapping_add(80),
            255,
        ]
    };
    for (gx, gy) in [(0, 0), (6, 0), (0, 4), (6, 4), (3, 2)] {
        let got = read(gx, gy, 1, 1, 4).expect("1x1 picking");
        let want = pixel(gx as usize, height as usize - 1 - gy as usize);
        assert_eq!(got, want, "pick ({gx},{gy})");
    }
    assert_eq!(read(0, 0, 1, 1, 3), Err(OUT_OF_MEMORY));
    assert_eq!(read(-1, 0, 1, 1, 4), Ok(vec![0u8; 4]));
    assert_eq!(read(0, -1, 1, 1, 4), Ok(vec![0u8; 4]));

    let sub = read(2, 1, 3, 2, 64).expect("sub-rect");
    let mut want_sub = Vec::new();
    for row in 0..2u32 {
        let ty = height - 1 - (1 + row);
        for col in 0..3u32 {
            want_sub.extend_from_slice(&pixel((2 + col) as usize, ty as usize));
        }
    }
    assert_eq!(sub, want_sub);

    let clamped = read(-2, -1, 5, 4, 256).expect("clamped");
    let mut want_clamped = vec![0u8; 5 * 4 * 4];
    for row in 0..4i32 {
        let gy = -1 + row;
        let ty = height as i32 - 1 - gy;
        if !(0..height as i32).contains(&ty) {
            continue;
        }
        for col in 0..5i32 {
            let gx = -2 + col;
            if !(0..width as i32).contains(&gx) {
                continue;
            }
            let at = ((row * 5 + col) * 4) as usize;
            want_clamped[at..at + 4].copy_from_slice(&pixel(gx as usize, ty as usize));
        }
    }
    assert_eq!(clamped, want_clamped);

    let packed = target
        .read_pixels_typed_capped(0, 0, 0, 2, 2, GL_RGBA, GL_UNSIGNED_BYTE, 3, 4, 1, 1, 256)
        .expect("align 3 pack");
    // Row bytes 16 round up to 3-byte alignment as 18; 3 rows total 54 bytes.
    assert_eq!(packed.len(), 54);
    for row in 0..2usize {
        let at = (row + 1) * 18 + 4;
        let ty = height as usize - 1 - row;
        assert_eq!(
            &packed[at..at + 8],
            &[
                pixel(0, ty)[0],
                pixel(0, ty)[1],
                pixel(0, ty)[2],
                pixel(0, ty)[3],
                pixel(1, ty)[0],
                pixel(1, ty)[1],
                pixel(1, ty)[2],
                pixel(1, ty)[3],
            ]
        );
    }
}

#[test]
fn read_pixels_typed_capped_rgba32f_picking_and_subrect() {
    let (width, height) = (4u32, 3u32);
    let formats = [ColorFormat::Rgba32F];
    let mut target =
        RenderTarget::with_colors(width, height, &formats, false, false).expect("float target");
    for y in 0..height as usize {
        for x in 0..width as usize {
            let idx = y * width as usize + x;
            let color = [idx as f32 * 0.5 + 2.0, -(idx as f32), 0.25, 4.0];
            target.colors[0]
                .as_mut()
                .unwrap()
                .write_rgba(idx, color, [true; 4]);
        }
    }
    let read = |x: i32, y: i32, w: u32, h: u32, max_bytes: usize| {
        target.read_pixels_typed_capped(0, x, y, w, h, GL_RGBA, GL_FLOAT, 4, 0, 0, 0, max_bytes)
    };
    let got = read(3, 2, 1, 1, 16).expect("float pick");
    assert_eq!(f32s(&got), vec![3.5, -3.0, 0.25, 4.0]);
    assert_eq!(read(3, 2, 1, 1, 15), Err(OUT_OF_MEMORY));
    let oob = read(-1, 0, 1, 1, 16).expect("oob float pick");
    assert_eq!(oob, vec![0u8; 16]);

    let sub = read(1, 0, 2, 2, 128).expect("float sub-rect");
    let mut want = Vec::new();
    for row in 0..2usize {
        let ty = height as usize - 1 - row;
        for col in 0..2usize {
            let idx = ty * width as usize + 1 + col;
            for value in [idx as f32 * 0.5 + 2.0, -(idx as f32), 0.25, 4.0] {
                want.extend_from_slice(&value.to_le_bytes());
            }
        }
    }
    assert_eq!(sub, want);
}
