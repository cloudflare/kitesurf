// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

/// Clip-space `x` for the fractional top-left pixel boundary `s` of a `w`-wide target.
pub(super) fn clip_sx(s: f32, w: u32) -> f32 {
    s / w as f32 * 2.0 - 1.0
}

/// Clip-space `y` for the fractional top-left pixel boundary `s` of an `h`-tall target.
pub(super) fn clip_sy(s: f32, h: u32) -> f32 {
    1.0 - s / h as f32 * 2.0
}

/// A triangle smaller than a pixel-centre grid cell paints nothing, so `prepare` must
/// reject it before the area reciprocal and gradients; a centre-covering triangle still
/// paints its pixel exactly.
#[test]
pub(super) fn sub_pixel_micro_triangles_are_culled_before_gradients() {
    let prog = red();
    let st = state(8, 8);
    let mut raster = Rasterizer::new();
    let mut vm = ShaderVm::new();
    let mut t = target(8, 8);
    let mut verts = Vec::new();
    for i in 0..1000 {
        // A 0.1x0.1 triangle at `k + 0.05`, which misses every centre at `k + 0.5`.
        let (bx, by) = ((i % 8) as f32 + 0.05, ((i / 8) % 8) as f32 + 0.05);
        verts.push(vertex(clip_sx(bx, 8), clip_sy(by, 8), 0.0, 1.0));
        verts.push(vertex(clip_sx(bx + 0.1, 8), clip_sy(by, 8), 0.0, 1.0));
        verts.push(vertex(clip_sx(bx, 8), clip_sy(by + 0.1, 8), 0.0, 1.0));
    }
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        &verts,
        &prog,
        &[],
        &NullSampler,
        &st,
        &mut t,
        &mut vm,
    );
    assert!(
        raster.tris.is_empty(),
        "micro-triangles must not be prepared"
    );
    for y in 0..8usize {
        for x in 0..8usize {
            assert_eq!(
                pixel(&t, x, y),
                [0, 0, 0, 0],
                "micro-triangle wrote ({x}, {y})"
            );
        }
    }

    // Negative control: a triangle enclosing centre (5.5, 5.5) still paints pixel (5, 5).
    let mut raster = Rasterizer::new();
    let mut vm = ShaderVm::new();
    let mut t = target(8, 8);
    let verts = [
        vertex(clip_sx(5.0, 8), clip_sy(5.0, 8), 0.0, 1.0),
        vertex(clip_sx(6.5, 8), clip_sy(5.0, 8), 0.0, 1.0),
        vertex(clip_sx(5.0, 8), clip_sy(6.5, 8), 0.0, 1.0),
    ];
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        &verts,
        &prog,
        &[],
        &NullSampler,
        &st,
        &mut t,
        &mut vm,
    );
    assert_eq!(
        raster.tris.len(),
        1,
        "centre-covering triangle must be prepared"
    );
    assert_eq!(pixel(&t, 5, 5), [255, 0, 0, 255]);
    assert_eq!(pixel(&t, 6, 5), [0, 0, 0, 0]);
    assert_eq!(pixel(&t, 5, 6), [0, 0, 0, 0]);
}

/// Back-to-front opaque `LESS` triangles produce the same pixels as the reordered draw,
/// and the bin order leaves the nearest triangle first so the Hi-Z bound rejects the rest.
#[test]
pub(super) fn front_to_back_less_sort_matches_the_original_order() {
    let fs = program(
        VS_VARY,
        "precision highp float;\nvarying vec4 v_color;\n\
             void main(){gl_FragColor=v_color;}",
    );
    let st = DrawState {
        depth: DepthState {
            test_enabled: true,
            write_mask: true,
            func: CompareFunc::Less,
            ..DepthState::default()
        },
        ..state(8, 8)
    };
    // Eight full-target quads, farthest first: 16 triangles in back-to-front order.
    let mut verts = Vec::new();
    for layer in 0..8 {
        let z = 0.9 - layer as f32 * 0.1;
        let shade = [layer as f32 / 8.0, 0.5, 0.5, 1.0];
        let quad = [
            varying(clip_x(0, 8), clip_y(0, 8), z, 1.0, &shade),
            varying(clip_x(8, 8), clip_y(0, 8), z, 1.0, &shade),
            varying(clip_x(8, 8), clip_y(8, 8), z, 1.0, &shade),
            varying(clip_x(0, 8), clip_y(8, 8), z, 1.0, &shade),
        ];
        verts.extend_from_slice(&[quad[0], quad[1], quad[2], quad[0], quad[2], quad[3]]);
    }
    let render = |sort: bool| {
        let mut raster = Rasterizer::new();
        raster.set_front_to_back_sort(sort);
        let mut vm = ShaderVm::new();
        let mut t = target(8, 8);
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &verts,
            &fs,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        (raster, t)
    };
    let zmin = |tri: &PreparedTri| tri.z[0].min(tri.z[1]).min(tri.z[2]);
    let (sorted_raster, sorted) = render(true);
    let (reference_raster, reference) = render(false);
    assert_eq!(sorted_raster.tris.len(), 16, "every layer must be prepared");
    assert_identical(&sorted, &reference);
    assert!(sorted_raster.sort_active, "back-to-front draw must sort");
    assert!(!reference_raster.sort_active, "disabled sort must skip");
    // The nearest layer (smallest `z`) must come first in the emitted bin order.
    let order: Vec<usize> = sorted_raster
        .bin_tris
        .iter()
        .map(|&tri| tri as usize)
        .collect();
    assert_eq!(order.len(), 16, "full-target triangles land in one tile");
    assert!(
        order
            .windows(2)
            .all(|w| zmin(&sorted_raster.tris[w[0]]) <= zmin(&sorted_raster.tris[w[1]])),
        "sorted triangles must be nearest-first"
    );
    assert!(zmin(&sorted_raster.tris[order[0]]) < zmin(&sorted_raster.tris[order[15]]));
    // Negative control: the reference kept the caller's back-to-front order.
    assert!(zmin(&reference_raster.tris[0]) > zmin(&reference_raster.tris[15]));
}

/// `f32_sort_key` must order every sign, zero, subnormal, infinity, and NaN bit pattern
/// exactly like `f32::total_cmp`, which is what keeps the radix sort bit-identical.
#[test]
pub(super) fn f32_sort_key_matches_total_cmp() {
    let mut vals = vec![
        f32::NEG_INFINITY,
        -f32::MAX,
        -1.0,
        -f32::MIN_POSITIVE,
        -f32::from_bits(1),
        -0.0,
        0.0,
        f32::from_bits(1),
        f32::MIN_POSITIVE,
        1.0,
        f32::MAX,
        f32::INFINITY,
        f32::NAN,
        -f32::NAN,
        f32::from_bits(0x7f80_0001),
        f32::from_bits(0xff80_0001),
        f32::from_bits(0x7fc0_0001),
        f32::from_bits(0xffc0_0001),
    ];
    for e in 0..=255u32 {
        for m in [0u32, 1, 0x40_0000, 0x7f_ffff] {
            let bits = (e << 23) | m;
            vals.push(f32::from_bits(bits));
            vals.push(f32::from_bits(bits | 0x8000_0000));
        }
    }
    vals.sort_unstable_by_key(|&v| f32_sort_key(v));
    for w in vals.windows(2) {
        assert_eq!(
            f32_sort_key(w[0]).cmp(&f32_sort_key(w[1])),
            w[0].total_cmp(&w[1]),
            "{:?} vs {:?}",
            w[0],
            w[1]
        );
    }
}

/// Equal `z_min` triangles keep draw order after front-to-back sorting at both the
/// insertion-sort and radix-sort sizes, so coplanar layers still resolve first-drawn first.
#[test]
pub(super) fn front_to_back_sort_is_stable_for_coplanar_ties() {
    let fs = program(
        VS_VARY,
        "precision highp float;\nvarying vec4 v_color;\n\
             void main(){gl_FragColor=v_color;}",
    );
    let st = DrawState {
        depth: DepthState {
            test_enabled: true,
            write_mask: true,
            func: CompareFunc::Less,
            ..DepthState::default()
        },
        ..state(8, 8)
    };
    let zs = [0.5f32, 0.2, 0.5, 0.1, 0.4, 0.2, 0.5, 0.3];
    for quads in [8usize, 32] {
        let mut verts = Vec::new();
        for layer in 0..quads {
            let z = zs[layer % zs.len()];
            let shade = [layer as f32 / quads as f32, 0.5, 0.5, 1.0];
            let quad = [
                varying(clip_x(0, 8), clip_y(0, 8), z, 1.0, &shade),
                varying(clip_x(8, 8), clip_y(0, 8), z, 1.0, &shade),
                varying(clip_x(8, 8), clip_y(8, 8), z, 1.0, &shade),
                varying(clip_x(0, 8), clip_y(8, 8), z, 1.0, &shade),
            ];
            verts.extend_from_slice(&[quad[0], quad[1], quad[2], quad[0], quad[2], quad[3]]);
        }
        let mut raster = Rasterizer::new();
        let mut vm = ShaderVm::new();
        let mut t = target(8, 8);
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            &verts,
            &fs,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        let n = quads * 2;
        assert_eq!(raster.tris.len(), n);
        assert!(raster.sort_active, "unsorted draw must take the sort path");
        let zmin = |tri: &PreparedTri| tri.z[0].min(tri.z[1]).min(tri.z[2]);
        let order = raster.bin_tris.clone();
        assert_eq!(order.len(), n, "full-target triangles land in one tile");
        let original: Vec<u32> = (0..n as u32).collect();
        assert_ne!(order, original, "test draw must force a reorder");
        let mut expected = original;
        expected.sort_by(|&a, &b| {
            zmin(&raster.tris[a as usize]).total_cmp(&zmin(&raster.tris[b as usize]))
        });
        assert_eq!(
            order, expected,
            "stable sort must preserve draw order for equal z_min"
        );
    }
}

#[test]
pub(super) fn depth_test_disabled_skips_depth_writes_and_takes_solid_path() {
    let prog = red();
    let mut st = state(32, 32);
    st.depth = DepthState {
        test_enabled: false,
        write_mask: true,
        func: CompareFunc::Less,
        ..DepthState::default()
    };
    let mut t = target(32, 32);
    t.clear_depth(0.75, true, None);
    let mut raster = Rasterizer::new();
    let mut vm = ShaderVm::new();
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        &fullscreen(0.0),
        &prog,
        &[],
        &NullSampler,
        &st,
        &mut t,
        &mut vm,
    );
    assert!(
        raster.solid_path_tiles > 0,
        "depth-free solid fill must use the solid path"
    );
    assert_eq!(pixel(&t, 4, 4), [255, 0, 0, 255]);
    t.materialize_depth();
    assert!(
        t.depth.as_ref().unwrap().iter().all(|&z| z == 0.75),
        "DEPTH_TEST off must ignore DEPTH_WRITEMASK"
    );

    // Negative control: with the depth test on, the same draw writes depth and leaves
    // the solid path for the generic one.
    let mut on = st;
    on.depth.test_enabled = true;
    let mut t = target(32, 32);
    t.clear_depth(0.75, true, None);
    let mut raster = Rasterizer::new();
    let mut vm = ShaderVm::new();
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        &fullscreen(0.0),
        &prog,
        &[],
        &NullSampler,
        &on,
        &mut t,
        &mut vm,
    );
    assert_eq!(
        raster.solid_path_tiles, 0,
        "a depth-tested draw is not the solid path"
    );
    t.materialize_depth();
    assert!(
        t.depth
            .as_ref()
            .unwrap()
            .iter()
            .any(|&z| (z - 0.5).abs() < 1e-6),
        "DEPTH_TEST on must write depth"
    );

    // A gl_FragDepth shader with DEPTH_TEST off still writes no depth.
    let frag_depth = program(VS_BASIC, &fs_frag_depth(0.2, [0.0, 1.0, 0.0, 1.0]));
    let mut t = target(32, 32);
    t.clear_depth(0.75, true, None);
    draw(
        PrimitiveMode::Triangles,
        &fullscreen(0.0),
        &frag_depth,
        &st,
        &mut t,
    );
    assert_eq!(pixel(&t, 4, 4), [0, 255, 0, 255]);
    t.materialize_depth();
    assert!(t.depth.as_ref().unwrap().iter().all(|&z| z == 0.75));
}

#[test]
pub(super) fn lazy_color_load_skips_occluded_tiles_and_preserves_neighbors() {
    let prog = untested_program();
    let mut st = state(32, 32);
    st.depth = depth_state();
    let mut near = colored_quad([1.0, 0.0, 0.0, 1.0]);
    for v in &mut near {
        v.clip[2] = -0.5;
    }
    let mut far = colored_quad([0.0, 1.0, 0.0, 1.0]);
    for v in &mut far {
        v.clip[2] = 0.5;
    }
    let mut t = target(32, 32);
    let mut raster = Rasterizer::new();
    raster.set_persistent_hiz(false);
    let mut vm = ShaderVm::new();
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        &near,
        &prog,
        &[],
        &NullSampler,
        &st,
        &mut t,
        &mut vm,
    );
    assert!(
        raster.color_rows_loaded > 0,
        "the near draw loads the rows it writes"
    );
    let color = t.primary_rgba8().unwrap().to_vec();
    let depth = t.depth.clone().unwrap();
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        &far,
        &prog,
        &[],
        &NullSampler,
        &st,
        &mut t,
        &mut vm,
    );
    assert_eq!(
        raster.color_rows_loaded, 0,
        "an occluded draw must load no color rows"
    );
    assert_eq!(
        raster.cache.loaded_color, 0,
        "deferred color rows stay unloaded"
    );
    assert_eq!(
        raster.store_rows_written, 0,
        "an occluded draw stores no rows"
    );
    assert_eq!(t.primary_rgba8().unwrap(), color.as_slice());
    assert_eq!(t.depth.as_ref().unwrap(), &depth);

    // Partial-row opaque draw over a dirty tile copies only its row from the plane.
    let bg = translucent_quad(32, 32, (0, 0, 32, 32), 0.0, [0.2, 0.4, 0.6, 1.0]);
    let bg_st = state(32, 32);
    let dirty_setup = |t: &mut RenderTarget| {
        draw(PrimitiveMode::Triangles, &bg, &prog, &bg_st, t);
        t.clear_depth(0.75, true, None);
    };
    let row = translucent_quad(32, 32, (0, 4, 8, 5), -0.5, [1.0, 0.0, 0.0, 1.0]);
    let mut tiled = target(32, 32);
    dirty_setup(&mut tiled);
    let mut raster = Rasterizer::new();
    let mut vm = ShaderVm::new();
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        &row,
        &prog,
        &[],
        &NullSampler,
        &st,
        &mut tiled,
        &mut vm,
    );
    assert_eq!(raster.color_rows_loaded, 1, "only the written row loads");
    assert_eq!(raster.cache.loaded_color, 1u32 << 4);
    assert_eq!(pixel(&tiled, 0, 4), [255, 0, 0, 255]);
    assert_eq!(
        pixel(&tiled, 8, 4),
        [51, 102, 153, 255],
        "neighbor pixel preserved"
    );
    assert_eq!(
        pixel(&tiled, 0, 5),
        [51, 102, 153, 255],
        "neighbor row preserved"
    );
    let (reference, _) = render_sequence(
        32,
        32,
        true,
        dirty_setup,
        &[TestDraw {
            mode: PrimitiveMode::Triangles,
            verts: &row,
            prog: &prog,
            state: &st,
        }],
    );
    assert_identical(&tiled, &reference);

    // Partial-row blended draw over a clean tile fills only its row from the clear value.
    let blend_prog = alpha_program(false);
    let mut bst = state(32, 32);
    bst.depth = depth_state();
    bst.blend = blend_src_alpha();
    let blend_row = translucent_quad(32, 32, (0, 4, 8, 5), -0.5, [1.0, 0.0, 0.0, 0.5]);
    let clean_setup = |t: &mut RenderTarget| {
        t.clear_color_attachment(0, [0.2, 0.4, 0.6, 1.0], [true; 4], None);
        t.clear_depth(0.75, true, None);
    };
    let mut tiled = target(32, 32);
    clean_setup(&mut tiled);
    let mut raster = Rasterizer::new();
    let mut vm = ShaderVm::new();
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        &blend_row,
        &blend_prog,
        &[],
        &NullSampler,
        &bst,
        &mut tiled,
        &mut vm,
    );
    assert_eq!(raster.color_rows_loaded, 1, "the blend loads only its row");
    assert_eq!(raster.cache.loaded_color, 1u32 << 4);
    assert_eq!(
        pixel(&tiled, 8, 4),
        [51, 102, 153, 255],
        "neighbor pixel preserved"
    );
    assert_eq!(
        pixel(&tiled, 0, 5),
        [51, 102, 153, 255],
        "neighbor row preserved"
    );
    assert_ne!(
        pixel(&tiled, 0, 4),
        [51, 102, 153, 255],
        "the blended row changed"
    );
    let (reference, _) = render_sequence(
        32,
        32,
        true,
        clean_setup,
        &[TestDraw {
            mode: PrimitiveMode::Triangles,
            verts: &blend_row,
            prog: &blend_prog,
            state: &bst,
        }],
    );
    assert_identical(&tiled, &reference);
}

#[test]
pub(super) fn flush_discard_full_quad_matches_pixel_by_pixel() {
    const FS: &str = r#"
precision highp float;
void main() {
    vec2 p = floor(gl_FragCoord.xy);
    if (p.x < 2.0 && p.y < 2.0) discard;
    if (p.x > 4.0 && p.x < 6.0 && p.y > 4.0 && p.y < 6.0) discard;
    gl_FragColor = vec4(p.x / 32.0, p.y / 32.0, 0.5, 1.0);
}
"#;
    let prog = program(VS_BASIC, FS);
    assert!(prog.fs.reflection.uses_discard);
    let mut st = state(32, 32);
    st.depth = depth_state();
    let verts = fullscreen(0.0);
    let mut t = target(32, 32);
    let mut raster = Rasterizer::new();
    let mut vm = ShaderVm::new();
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        &verts,
        &prog,
        &[],
        &NullSampler,
        &st,
        &mut t,
        &mut vm,
    );
    assert!(
        raster.discard_full_quads > 0,
        "surviving full quads take the fast path"
    );
    assert_eq!(
        pixel(&t, 5, 26),
        [0, 0, 0, 0],
        "partial quad discarded pixel"
    );
    assert_ne!(
        pixel(&t, 4, 26),
        [0, 0, 0, 0],
        "partial quad surviving pixel"
    );
    assert_eq!(
        pixel(&t, 0, 31),
        [0, 0, 0, 0],
        "all-discarded quad stays clear"
    );
    assert_eq!(
        t.depth.as_ref().unwrap()[31 * 32],
        1.0,
        "discard keeps depth"
    );
    let (reference, _) = render_sequence(
        32,
        32,
        true,
        |_| {},
        &[TestDraw {
            mode: PrimitiveMode::Triangles,
            verts: &verts,
            prog: &prog,
            state: &st,
        }],
    );
    assert_identical(&t, &reference);
}

/// Native discard kernels must produce the same RGBA8 and depth pixels as the VM.
#[test]
pub(super) fn native_discard_kernel_matches_the_vm_bit_exactly() {
    const VS_ALPHA: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec4 a_color;
varying vec4 v_color;
void main() { v_color = a_color; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
    const FS_CUTOUT: &str = r#"
precision highp float;
varying vec4 v_color;
void main() {
    if (v_color.a < 0.5) discard;
    gl_FragColor = v_color;
}
"#;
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
    const FS_CLIP: &str = r#"
precision highp float;
varying vec3 v_normal;
varying vec3 v_local;
void main() {
    if (v_local.y > 0.25) discard;
    vec3 n = normalize(v_normal);
    float diff = max(dot(n, vec3(-0.4, 0.8, 1.0)), 0.0);
    gl_FragColor = vec4(n * diff, 1.0);
}
"#;
    let mut st = state(32, 32);
    st.depth = depth_state();
    let render = |prog: &CompiledProgram, verts: &[ClipVertex], force_vm: bool| {
        let mut t = target(32, 32);
        let mut raster = Rasterizer::new();
        raster.set_force_vm(force_vm);
        let mut vm = ShaderVm::new();
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            verts,
            prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        t
    };
    let check = |prog: &CompiledProgram, verts: &[ClipVertex], label: &str| {
        let kernel = recognize_fast_kernel(prog, true, true).expect("discard kernel");
        assert!(
            matches!(kernel, NativeFragKernel::Micro(_)),
            "{label}: {kernel:?}"
        );
        assert!(kernel.uses_discard(), "{label}: expected a discard tape");
        let native = render(prog, verts, false);
        let reference = render(prog, verts, true);
        assert_identical(&native, &reference);
        native
    };

    let cutout = program(VS_ALPHA, FS_CUTOUT);
    assert!(cutout.fs.reflection.uses_discard);
    let cutout_verts = [
        varying(-1.0, -1.0, -0.5, 1.0, &[1.0, 0.25, 0.0, 0.0]),
        varying(1.0, -1.0, -0.5, 1.0, &[0.0, 0.5, 1.0, 1.0]),
        varying(1.0, 1.0, -0.5, 1.0, &[0.0, 0.5, 1.0, 1.0]),
        varying(-1.0, -1.0, -0.5, 1.0, &[1.0, 0.25, 0.0, 0.0]),
        varying(1.0, 1.0, -0.5, 1.0, &[0.0, 0.5, 1.0, 1.0]),
        varying(-1.0, 1.0, -0.5, 1.0, &[1.0, 0.25, 0.0, 0.0]),
    ];
    let native = check(&cutout, &cutout_verts, "alpha cutout");
    assert_eq!(
        pixel(&native, 4, 16),
        [0, 0, 0, 0],
        "left alpha zero must discard"
    );
    assert!(pixel(&native, 28, 16)[3] > 128, "right alpha must survive");
    let depth = native.depth.as_ref().expect("depth attachment");
    assert_eq!(depth[16 * 32 + 4], 1.0, "discarded lane keeps clear depth");
    assert!((depth[16 * 32 + 28] - 0.25).abs() < 1e-6, "survivor depth");

    let clip = program(VS_CLIP, FS_CLIP);
    assert!(clip.fs.reflection.uses_discard);
    let clip_verts = [
        varying(-1.0, -1.0, -0.5, 1.0, &[0.0, 0.0, 1.0, 0.0, 0.0, 0.0]),
        varying(3.0, -1.0, -0.5, 1.0, &[1.0, 0.0, 0.0, 2.0, 0.0, 0.0]),
        varying(-1.0, 3.0, -0.5, 1.0, &[0.0, 1.0, 0.0, 0.0, 2.0, 0.0]),
    ];
    let native = check(&clip, &clip_verts, "clipping");
    assert_eq!(
        pixel(&native, 16, 4),
        [0, 0, 0, 0],
        "clipped lane must discard"
    );
    assert_eq!(
        pixel(&native, 16, 28)[3],
        255,
        "unclipped lane must survive"
    );
}

/// Odd scissor origins clip quads to `tile.x - 1` / `tile.y - 1`, so lazy color-row
/// loading and partial-quad lane indexing must stay in bounds in debug builds.
#[test]
pub(super) fn odd_scissor_origin_depth_and_blend_do_not_panic() {
    let prog = varying_program();
    let scissors = [
        Rect {
            x: 1,
            y: 0,
            w: 63,
            h: 64,
        },
        Rect {
            x: 0,
            y: 1,
            w: 64,
            h: 63,
        },
        Rect {
            x: 0,
            y: 1,
            w: 64,
            h: 62,
        },
    ];
    for scissor in scissors {
        let mut st = state(64, 64);
        st.scissor = Some(scissor);
        st.depth = depth_state();
        let mut t = target(64, 64);
        let verts = translucent_quad(64, 64, (0, 0, 64, 64), -0.5, [1.0, 0.0, 0.0, 1.0]);
        draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
        assert_eq!(pixel(&t, 1, 1), [255, 0, 0, 255], "depth {scissor:?}");

        let mut blend = state(64, 64);
        blend.scissor = Some(scissor);
        blend.blend = src_alpha_blend(true);
        let mut t = target(64, 64);
        t.clear_color([0.0, 0.0, 0.0, 1.0], [true; 4], None);
        let verts = translucent_quad(64, 64, (0, 0, 64, 64), 0.0, [0.0, 0.0, 1.0, 0.5]);
        draw(PrimitiveMode::Triangles, &verts, &prog, &blend, &mut t);
        assert_eq!(pixel(&t, 1, 1), [0, 0, 128, 255], "blend {scissor:?}");
    }
}

/// A quad clipped at an odd tile origin must load the real row before storing it,
/// leaving untouched neighbors outside the quad intact.
#[test]
pub(super) fn odd_scissor_origin_preserves_neighbor_pixels() {
    let prog = varying_program();
    let mut st = state(64, 64);
    st.scissor = Some(Rect {
        x: 1,
        y: 1,
        w: 63,
        h: 63,
    });
    st.depth = depth_state();
    let mut t = target(64, 64);
    t.clear_color([1.0, 0.0, 0.0, 1.0], [true; 4], None);
    let verts = translucent_quad(64, 64, (1, 2, 2, 4), -0.5, [0.0, 0.0, 1.0, 1.0]);
    draw(PrimitiveMode::Triangles, &verts, &prog, &st, &mut t);
    assert_eq!(pixel(&t, 1, 3), [0, 0, 255, 255], "blue inside quad");
    assert_eq!(
        pixel(&t, 20, 2),
        [255, 0, 0, 255],
        "row 2 neighbor must stay red"
    );
    assert_eq!(
        pixel(&t, 20, 3),
        [255, 0, 0, 255],
        "row 3 neighbor must stay red"
    );
}

/// Constant-color varying triangles match the VM and untiled paths, including the
/// interior clean-depth shortcut and a vec3 varying with a literal alpha.
#[test]
pub(super) fn opaque_const_flat_varying_matches_vm_and_untiled() {
    let prog = untested_program();
    let mut st = state(70, 50);
    st.depth = depth_state();
    let red = [1.0, 0.0, 0.0, 1.0];
    let blue = [0.0, 0.0, 1.0, 1.0];
    let quad = [
        varying(-1.0, -1.0, -0.5, 1.0, &red),
        varying(1.0, -1.0, -0.5, 1.0, &red),
        varying(1.0, 1.0, -0.5, 1.0, &red),
        varying(-1.0, -1.0, -0.5, 1.0, &blue),
        varying(1.0, 1.0, -0.5, 1.0, &blue),
        varying(-1.0, 1.0, -0.5, 1.0, &blue),
    ];
    let fast = render_program(&prog, &st, &quad, 70, 50, false);
    let vm = render_program(&prog, &st, &quad, 70, 50, true);
    assert_identical(&fast, &vm);
    let (untiled, _) = render_sequence(
        70,
        50,
        true,
        |_| {},
        &[TestDraw {
            mode: PrimitiveMode::Triangles,
            verts: &quad,
            prog: &prog,
            state: &st,
        }],
    );
    assert_identical(&fast, &untiled);
    assert_eq!(pixel(&fast, 4, 4), [0, 0, 255, 255]);
    assert_eq!(pixel(&fast, 65, 45), [255, 0, 0, 255]);

    let tri = [
        varying(-1.0, -1.0, -0.5, 1.0, &red),
        varying(3.0, -1.0, -0.5, 1.0, &red),
        varying(-1.0, 3.0, -0.5, 1.0, &red),
    ];
    let fast = render_program(&prog, &st, &tri, 70, 50, false);
    let vm = render_program(&prog, &st, &tri, 70, 50, true);
    assert_identical(&fast, &vm);
    assert_eq!(pixel(&fast, 35, 25), [255, 0, 0, 255]);

    let setup = |t: &mut RenderTarget| t.clear_depth(0.75, true, None);
    let render_z = |z: f32| {
        let verts = [
            varying(-1.0, -1.0, z, 1.0, &red),
            varying(3.0, -1.0, z, 1.0, &red),
            varying(-1.0, 3.0, z, 1.0, &red),
        ];
        let draw = [TestDraw {
            mode: PrimitiveMode::Triangles,
            verts: &verts,
            prog: &prog,
            state: &st,
        }];
        let (mut tiled, _) = render_sequence(70, 50, false, setup, &draw);
        let (mut untiled, _) = render_sequence(70, 50, true, setup, &draw);
        tiled.materialize_depth();
        untiled.materialize_depth();
        assert_identical(&tiled, &untiled);
        tiled
    };
    let passed = render_z(-0.5);
    assert_eq!(pixel(&passed, 35, 25), [255, 0, 0, 255]);
    let failed = render_z(0.8);
    assert_eq!(pixel(&failed, 35, 25), [0, 0, 0, 0]);

    const VS_RGB: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec3 a_rgb;
varying vec3 v_rgb;
void main() { v_rgb = a_rgb; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
    const FS_RGB: &str = r#"
precision mediump float;
varying vec3 v_rgb;
void main() { gl_FragColor = vec4(v_rgb, 0.5); }
"#;
    let prog_rgb = program(VS_RGB, FS_RGB);
    let rgb_quad = [
        varying(-1.0, -1.0, -0.5, 1.0, &[1.0, 0.0, 0.0]),
        varying(1.0, -1.0, -0.5, 1.0, &[1.0, 0.0, 0.0]),
        varying(1.0, 1.0, -0.5, 1.0, &[1.0, 0.0, 0.0]),
        varying(-1.0, -1.0, -0.5, 1.0, &[1.0, 0.0, 0.0]),
        varying(1.0, 1.0, -0.5, 1.0, &[1.0, 0.0, 0.0]),
        varying(-1.0, 1.0, -0.5, 1.0, &[1.0, 0.0, 0.0]),
    ];
    let fast = render_program(&prog_rgb, &st, &rgb_quad, 70, 50, false);
    let vm = render_program(&prog_rgb, &st, &rgb_quad, 70, 50, true);
    assert_identical(&fast, &vm);
    assert_eq!(pixel(&fast, 35, 25), [255, 0, 0, 128]);
}

/// Constant-color triangles with a sloped depth match the VM and untiled paths.
#[test]
pub(super) fn opaque_const_sloped_z_matches_vm_and_untiled() {
    let prog = untested_program();
    let mut st = state(64, 64);
    st.depth = depth_state();
    let c = [0.25, 0.5, 0.75, 1.0];
    let tri = [
        varying(-1.0, -1.0, -0.8, 1.0, &c),
        varying(3.0, -1.0, 0.2, 2.0, &c),
        varying(-1.0, 3.0, -0.1, 1.0, &c),
    ];
    let fast = render_program(&prog, &st, &tri, 64, 64, false);
    let vm = render_program(&prog, &st, &tri, 64, 64, true);
    assert_identical(&fast, &vm);
    let (untiled, _) = render_sequence(
        64,
        64,
        true,
        |_| {},
        &[TestDraw {
            mode: PrimitiveMode::Triangles,
            verts: &tri,
            prog: &prog,
            state: &st,
        }],
    );
    assert_identical(&fast, &untiled);
    assert_eq!(pixel(&fast, 32, 32), [64, 128, 191, 255]);

    let small = [
        varying(clip_x(8, 64), clip_y(8, 64), -0.7, 1.0, &c),
        varying(clip_x(56, 64), clip_y(12, 64), 0.1, 2.0, &c),
        varying(clip_x(12, 64), clip_y(56, 64), -0.2, 1.0, &c),
    ];
    let fast = render_program(&prog, &st, &small, 64, 64, false);
    let vm = render_program(&prog, &st, &small, 64, 64, true);
    assert_identical(&fast, &vm);
    let (untiled, _) = render_sequence(
        64,
        64,
        true,
        |_| {},
        &[TestDraw {
            mode: PrimitiveMode::Triangles,
            verts: &small,
            prog: &prog,
            state: &st,
        }],
    );
    assert_identical(&fast, &untiled);
    assert_eq!(pixel(&fast, 24, 24), [64, 128, 191, 255]);
}

/// A flat-varying opaque draw persists a tight Hi-Z bound that rejects a farther draw.
#[test]
pub(super) fn persistent_hiz_tightens_on_flat_varying_draw() {
    let prog = varying_program();
    let mut st = state(64, 64);
    st.depth = depth_state();
    let mut near = colored_quad([1.0, 0.0, 0.0, 1.0]);
    for v in &mut near {
        v.clip[2] = -0.5;
    }
    let mut far = colored_quad([0.0, 1.0, 0.0, 1.0]);
    for v in &mut far {
        v.clip[2] = 0.5;
    }
    let mut t = target(64, 64);
    let mut raster = Rasterizer::new();
    let mut vm = ShaderVm::new();
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        &near,
        &prog,
        &[],
        &NullSampler,
        &st,
        &mut t,
        &mut vm,
    );
    assert!(raster.store_rows_written > 0);
    let color = t.primary_rgba8().unwrap().to_vec();
    let depth = t.depth.clone().unwrap();
    for ty in 0..2 {
        for tx in 0..2 {
            let hiz = t.tile_hiz_max(tx, ty).expect("persisted bound");
            assert!(hiz.iter().all(|z| (*z - 0.25).abs() < 1e-6), "hiz {hiz:?}");
        }
    }
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        &far,
        &prog,
        &[],
        &NullSampler,
        &st,
        &mut t,
        &mut vm,
    );
    assert_eq!(raster.store_rows_written, 0, "far draw must store no rows");
    assert!(
        raster.hiz_tiles_skipped > 0 || raster.cache.hiz_skips > 0,
        "the bound must reject the far draw"
    );
    assert_eq!(t.primary_rgba8().unwrap(), color.as_slice());
    assert_eq!(t.depth.as_ref().unwrap(), &depth);
    let draws = [
        TestDraw {
            mode: PrimitiveMode::Triangles,
            verts: &near,
            prog: &prog,
            state: &st,
        },
        TestDraw {
            mode: PrimitiveMode::Triangles,
            verts: &far,
            prog: &prog,
            state: &st,
        },
    ];
    let (reference, _) = render_sequence(64, 64, true, |_| {}, &draws);
    assert_identical(&t, &reference);
}

/// Eight front-to-back flat-varying layers reject every tile after the first layer.
#[test]
pub(super) fn overdraw_z_layers_rejected_by_persistent_hiz() {
    let prog = untested_program();
    let mut st = state(96, 64);
    st.depth = depth_state();
    let mut layers = Vec::new();
    for layer in 0..8 {
        let z = -0.8 + layer as f32 * 0.1;
        let color = [0.25, 0.5, 0.75, 1.0];
        layers.push([
            varying(-1.0, -1.0, z, 1.0, &color),
            varying(1.0, -1.0, z, 1.0, &color),
            varying(1.0, 1.0, z, 1.0, &color),
            varying(-1.0, -1.0, z, 1.0, &color),
            varying(1.0, 1.0, z, 1.0, &color),
            varying(-1.0, 1.0, z, 1.0, &color),
        ]);
    }
    let mut t = target(96, 64);
    let mut raster = Rasterizer::new();
    let mut vm = ShaderVm::new();
    for (layer, verts) in layers.iter().enumerate() {
        raster.draw_primitives(
            PrimitiveMode::Triangles,
            verts,
            &prog,
            &[],
            &NullSampler,
            &st,
            &mut t,
            &mut vm,
        );
        if layer == 0 {
            assert!(raster.store_rows_written > 0, "first layer must draw");
        } else {
            assert_eq!(
                raster.store_rows_written, 0,
                "layer {layer} must store no rows"
            );
            assert_eq!(
                raster.hiz_tiles_skipped, 6,
                "layer {layer} must skip every tile"
            );
        }
    }
    assert_eq!(pixel(&t, 48, 32), [64, 128, 191, 255]);
    let draws: Vec<TestDraw<'_>> = layers
        .iter()
        .map(|verts| TestDraw {
            mode: PrimitiveMode::Triangles,
            verts,
            prog: &prog,
            state: &st,
        })
        .collect();
    let (reference, _) = render_sequence(96, 64, true, |_| {}, &draws);
    assert_identical(&t, &reference);
}

/// Non-flat varyings, `alpha: false`, partial color masks, and solid depth draws stay
/// bit-identical to their references.
#[test]
pub(super) fn opaque_const_negative_controls_match_reference() {
    let prog = varying_program();
    let mut st = state(64, 64);
    st.depth = depth_state();
    let gradient = [
        varying(-1.0, -1.0, -0.5, 1.0, &[1.0, 0.0, 0.0, 1.0]),
        varying(1.0, -1.0, -0.5, 1.0, &[0.0, 1.0, 0.0, 1.0]),
        varying(-1.0, 1.0, -0.5, 1.0, &[0.0, 0.0, 1.0, 1.0]),
    ];
    let fast = render_program(&prog, &st, &gradient, 64, 64, false);
    let vm = render_program(&prog, &st, &gradient, 64, 64, true);
    assert_identical(&fast, &vm);
    let (untiled, _) = render_sequence(
        64,
        64,
        true,
        |_| {},
        &[TestDraw {
            mode: PrimitiveMode::Triangles,
            verts: &gradient,
            prog: &prog,
            state: &st,
        }],
    );
    assert_identical(&fast, &untiled);
    assert_ne!(
        pixel(&fast, 4, 10),
        pixel(&fast, 58, 4),
        "varying color must stay gradient"
    );

    let mut flat = colored_quad([1.0, 0.0, 0.0, 0.25]);
    for v in &mut flat {
        v.clip[2] = -0.5;
    }
    let mut alpha_st = st;
    alpha_st.force_opaque_alpha = true;
    let fast = render_program(&prog, &alpha_st, &flat, 64, 64, false);
    let vm = render_program(&prog, &alpha_st, &flat, 64, 64, true);
    assert_identical(&fast, &vm);
    assert_eq!(pixel(&fast, 32, 32), [255, 0, 0, 255]);

    let mut mask_st = st;
    mask_st.color_mask = [true, true, false, true];
    let setup = |t: &mut RenderTarget| {
        t.clear_color([0.0, 0.0, 1.0, 1.0], [true; 4], None);
    };
    let masked = [TestDraw {
        mode: PrimitiveMode::Triangles,
        verts: &flat,
        prog: &prog,
        state: &mask_st,
    }];
    let (tiled, _) = render_sequence(64, 64, false, setup, &masked);
    let (untiled, _) = render_sequence(64, 64, true, setup, &masked);
    assert_identical(&tiled, &untiled);
    assert_eq!(pixel(&tiled, 32, 32), [255, 0, 255, 64]);

    let solid = red();
    let verts = fullscreen(-0.5);
    let fast = render_program(&solid, &st, &verts, 64, 64, false);
    let generic = render_untested(&solid, &generic_state(st), &verts, 64, 64);
    assert_identical(&fast, &generic);
    assert_eq!(pixel(&fast, 32, 32), [255, 0, 0, 255]);
}
