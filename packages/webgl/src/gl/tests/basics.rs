// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Context setup, shader basics, attribute fetch, and instanced draws.

use super::*;

pub(super) const VS: &str = r#"
        precision highp float;
        attribute vec3 a_pos;
        uniform mat4 u_mvp;
        uniform float u_weights[4];
        struct Light { vec3 pos; vec3 color; };
        uniform Light u_light;
        varying vec2 v_uv;
        void main() {
            v_uv = a_pos.xy;
            vec4 p = u_mvp * vec4(a_pos + u_light.pos * 0.0, 1.0);
            p.x += (u_weights[0] + u_weights[3]) * 0.0;
            gl_Position = p;
        }
    "#;

pub(super) const FS: &str = r#"
        precision mediump float;
        varying vec2 v_uv;
        uniform vec4 u_tint;
        void main() { gl_FragColor = vec4(v_uv, 0.0, 1.0) * u_tint; }
    "#;

/// Enables the float render-target extensions existing rendering tests assume on WebGL 2.
pub(super) fn enable_test_extensions(ctx: &mut GlContext) {
    if ctx.api == GlApi::WebGl2 {
        ctx.enable_extension("EXT_color_buffer_float");
        ctx.enable_extension("EXT_color_buffer_half_float");
        ctx.enable_extension("WEBGL_render_shared_exponent");
    }
}

pub(super) fn context(api: GlApi) -> GlContext {
    GlContext::new(ContextConfig {
        width: 8,
        height: 8,
        api,
        depth: true,
        stencil: false,
        alpha: true,
        premultiplied_alpha: false,
        preserve_drawing_buffer: false,
        max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
    })
    .expect("context")
}

/// Test-only scan of the object graph, used to prove the O(1) counter stays exact.
pub(super) fn scan_memory(ctx: &GlContext) -> usize {
    let mut total = ctx.default_target.byte_size();
    total += ctx
        .default_msaa_slices
        .iter()
        .map(RenderTarget::byte_size)
        .sum::<usize>();
    total += ctx.buffers.values().map(buffer_bytes).sum::<usize>();
    total += ctx.textures.values().map(texture_bytes).sum::<usize>();
    total += ctx.texture_zero_levels.len() * TEXTURE_ZERO_ENTRY_BYTES;
    total += ctx
        .renderbuffers
        .values()
        .map(renderbuffer_bytes)
        .sum::<usize>();
    total += ctx
        .framebuffers
        .values()
        .map(framebuffer_bytes)
        .sum::<usize>();
    total += ctx.shaders.values().map(shader_bytes).sum::<usize>();
    total += ctx
        .programs
        .values()
        .map(|program| program_bytes(program))
        .sum::<usize>();
    total += ctx.vaos.len() * size_of::<VertexArray>();
    total += ctx.samplers.len() * size_of::<SamplerState>();
    total
}

/// `link_program` recognizes the fragment kernel once, so no draw re-runs recognition.
#[test]
fn link_program_caches_the_fast_kernel() {
    const VS_TEX: &str = r#"
        precision highp float;
        attribute vec2 a_pos;
        attribute vec2 a_uv;
        varying vec2 v_uv;
        void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }
        "#;
    const FS_TEX: &str = r#"
        precision highp float;
        uniform sampler2D u_tex;
        uniform vec4 u_tint;
        varying vec2 v_uv;
        void main() { gl_FragColor = texture2D(u_tex, v_uv) * u_tint; }
        "#;
    let mut ctx = context(GlApi::WebGl2);
    let prog = link(&mut ctx, VS_TEX, FS_TEX);
    let cached = ctx
        .programs
        .get(&prog)
        .and_then(|p| p.fast_kernel.as_deref().copied());
    assert!(
        matches!(cached, Some(NativeFragKernel::TexturedModulated { .. })),
        "cached kernel: {cached:?}"
    );
    // Discard shaders cache a Micro tape so alpha cutouts skip the VM.
    const FS_DISCARD: &str = r#"
        precision highp float;
        varying vec2 v_uv;
        void main() { if (v_uv.x < 0.5) discard; gl_FragColor = vec4(v_uv, 0.0, 1.0); }
        "#;
    let discard = link(&mut ctx, VS_TEX, FS_DISCARD);
    let discard_kernel = ctx
        .programs
        .get(&discard)
        .and_then(|p| p.fast_kernel.as_deref().copied());
    assert!(
        matches!(discard_kernel, Some(NativeFragKernel::Micro(_)))
            && discard_kernel.is_some_and(|k| k.uses_discard()),
        "cached discard kernel: {discard_kernel:?}"
    );
    // gl_FragCoord.xy + discard now lowers onto the native micro-tape (deferred lighting).
    const FS_BUILTIN_DISCARD: &str = r#"
        precision highp float;
        void main() { if (gl_FragCoord.x < 0.5) discard; gl_FragColor = vec4(1.0); }
        "#;
    let builtin_discard = link(&mut ctx, VS_TEX, FS_BUILTIN_DISCARD);
    let builtin_kernel = ctx
        .programs
        .get(&builtin_discard)
        .and_then(|p| p.fast_kernel.as_deref().copied());
    assert!(
        matches!(builtin_kernel, Some(NativeFragKernel::Micro(_)))
            && builtin_kernel.is_some_and(|k| k.uses_discard() && k.needs_aux()),
        "cached builtin discard kernel: {builtin_kernel:?}"
    );
    // Negative control: gl_FragCoord.z discard stays on the VM.
    const FS_Z_DISCARD: &str = r#"
        precision highp float;
        void main() { if (gl_FragCoord.z < 0.5) discard; gl_FragColor = vec4(1.0); }
        "#;
    let z_discard = link(&mut ctx, VS_TEX, FS_Z_DISCARD);
    assert_eq!(
        ctx.programs
            .get(&z_discard)
            .and_then(|p| p.fast_kernel.as_deref().copied()),
        None
    );
}

pub(super) const FOG_VS: &str = r#"#version 300 es
precision highp float;
in vec2 a_pos;
out vec3 v_world;
void main() { v_world = vec3(a_pos, 1.0); gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;

pub(super) const FOG_FS: &str = r#"#version 300 es
precision highp float;
in vec3 v_world;
uniform float u_useFog;
uniform vec3 u_fogColor;
out vec4 fragColor;
void main() {
  vec3 color = vec3(0.25, 0.5, 0.75);
  if (u_useFog > 0.5) {
    float d = length(v_world);
    color = mix(color, u_fogColor, clamp(exp(-d), 0.0, 1.0));
  }
  fragColor = vec4(color, 1.0);
}
"#;

/// Draws the fog program with `use_fog` and returns the centre pixel.
pub(super) fn draw_fog(ctx: &mut GlContext, prog: u32, use_fog: f32) -> [u8; 4] {
    let gate = ctx.get_uniform_location(prog, "u_useFog");
    let color = ctx.get_uniform_location(prog, "u_fogColor");
    ctx.uniform1f(gate, use_fog);
    ctx.uniform3f(color, 0.9, 0.2, 0.1);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    center_pixel(ctx)
}

/// Draws with the unspecialized fragment stage, proving a variant is bit-exact.
pub(super) fn draw_fog_base(ctx: &mut GlContext, prog: u32, use_fog: f32) -> [u8; 4] {
    let saved = std::mem::take(
        &mut ctx
            .programs
            .get_mut(&prog)
            .expect("program")
            .fs_branch_slots,
    );
    let pixel = draw_fog(ctx, prog, use_fog);
    ctx.programs
        .get_mut(&prog)
        .expect("program")
        .fs_branch_slots = saved;
    pixel
}

#[test]
fn draw_time_uniform_specialization_folds_a_fog_gate() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = link(&mut ctx, FOG_VS, FOG_FS);
    let program = ctx.programs.get(&prog).expect("program");
    assert_eq!(
        program.fs_branch_slots.len(),
        1,
        "the `if` gate is the one slot"
    );
    assert!(
        program.fs_spec_source.is_some(),
        "the gate keeps the post-link fragment IR"
    );
    assert!(
        program.fs_spec_cache.is_empty(),
        "linking compiles no variant"
    );
    let base_ops = program.compiled.as_ref().expect("compiled").fs.op_count();

    covering_triangle(&mut ctx);
    ctx.use_program(prog);
    let fog_off = draw_fog(&mut ctx, prog, 0.0);
    let program = ctx.programs.get(&prog).expect("program");
    assert_eq!(
        program.fs_spec_cache.len(),
        1,
        "the off gate compiles one variant"
    );
    let off_ops = program.fs_spec_cache[0].program.fs.op_count();
    assert!(
        off_ops < base_ops,
        "fog off keeps {off_ops} ops of {base_ops}"
    );
    assert_eq!(
        fog_off,
        draw_fog_base(&mut ctx, prog, 0.0),
        "fog off is bit-exact"
    );

    let fog_on = draw_fog(&mut ctx, prog, 1.0);
    let program = ctx.programs.get(&prog).expect("program");
    assert_eq!(
        program.fs_spec_cache.len(),
        2,
        "the on gate compiles a second variant"
    );
    assert_ne!(
        fog_on, fog_off,
        "the fogged color differs from the plain color"
    );
    assert_eq!(
        fog_on,
        draw_fog_base(&mut ctx, prog, 1.0),
        "fog on is bit-exact"
    );

    // Negative control: a uniform that takes many values fills the cache once, then the
    // draw falls back to the base stage instead of recompiling on every value.
    for value in [0.0f32, 0.25, 0.5, 0.75, 0.9, 1.0] {
        let want = draw_fog_base(&mut ctx, prog, value);
        let got = draw_fog(&mut ctx, prog, value);
        assert_eq!(got, want, "u_useFog={value} is bit-exact");
        let cached = ctx
            .programs
            .get(&prog)
            .expect("program")
            .fs_spec_cache
            .len();
        assert!(cached <= MAX_FS_SPEC_VARIANTS, "cache grew to {cached}");
    }
    assert_eq!(
        ctx.programs
            .get(&prog)
            .expect("program")
            .fs_spec_cache
            .len(),
        MAX_FS_SPEC_VARIANTS,
        "six values fill the four-entry cache and stop there"
    );
    assert_eq!(
        ctx.memory_used_bytes(),
        scan_memory(&ctx),
        "each cached variant is priced into the budget"
    );
    // A uniform that never gates control flow retains no IR, so its draw pays nothing.
    let plain = link(
        &mut ctx,
        FOG_VS,
        "#version 300 es\nprecision highp float;\nin vec3 v_world;\n\
             out vec4 fragColor;\nvoid main(){fragColor=vec4(v_world*0.0,1.0);}",
    );
    let plain_program = ctx.programs.get(&plain).expect("program");
    assert!(plain_program.fs_branch_slots.is_empty());
    assert!(plain_program.fs_spec_source.is_none());
    // Negative control: a gate on a UBO member is copied at draw time, so it is never
    // specialized; only default-block uniforms are exact.
    let blocked = link(
        &mut ctx,
        FOG_VS,
        "#version 300 es\nprecision highp float;\nin vec3 v_world;\n\
             uniform Block { float u_useFog; };\nout vec4 fragColor;\n\
             void main(){vec3 c=vec3(0.25);if(u_useFog>0.5){c=vec3(0.9);}fragColor=vec4(c,1.0);}",
    );
    let blocked_program = ctx.programs.get(&blocked).expect("program");
    assert!(
        blocked_program.fs_branch_slots.is_empty(),
        "a UBO member is copied per draw"
    );
    assert!(blocked_program.fs_spec_source.is_none());
}

#[test]
fn pruned_varyings_still_draw_exact_depth() {
    const VS_MANY: &str = r#"#version 300 es
precision highp float;
in vec2 a_pos;
out vec2 v_uv;
out vec3 v_color;
out vec4 v_world;
void main() {
  v_uv = a_pos * 0.5 + 0.5;
  v_color = vec3(a_pos, 1.0);
  v_world = vec4(a_pos, 0.5, 1.0);
  gl_Position = vec4(a_pos, 0.5, 1.0);
}
"#;
    const FS_DEPTH_ONLY: &str = "#version 300 es\nprecision highp float;\n\
             out vec4 fragColor;\nvoid main(){}\n";
    const FS_READS_ALL: &str = r#"#version 300 es
precision highp float;
in vec2 v_uv;
in vec3 v_color;
in vec4 v_world;
out vec4 fragColor;
void main() { fragColor = vec4(v_uv, v_color.x, v_world.w) + v_world * 0.0; }
"#;
    let mut ctx = context(GlApi::WebGl2);
    let depth_only = link(&mut ctx, VS_MANY, FS_DEPTH_ONLY);
    let reads_all = link(&mut ctx, VS_MANY, FS_READS_ALL);
    let pruned = ctx
        .programs
        .get(&depth_only)
        .expect("program")
        .compiled
        .clone()
        .expect("compiled");
    assert_eq!(
        pruned.total_varying_slots, 0,
        "no fragment load reads a varying"
    );
    assert!(pruned.varyings.is_empty(), "unread varyings are dropped");
    let kept = ctx
        .programs
        .get(&reads_all)
        .expect("program")
        .compiled
        .clone()
        .expect("compiled");
    assert!(kept.total_varying_slots > 0, "a read varying survives");

    let depth = depth_texture(&mut ctx);
    let fbo = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::DEPTH_ATTACHMENT,
        constants::TEXTURE_2D,
        depth,
        0,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );
    covering_triangle(&mut ctx);
    ctx.viewport(0, 0, 8, 8);
    ctx.enable(constants::DEPTH_TEST);
    ctx.depth_func(constants::LESS);
    let center = 4 * 8 + 4;
    let mut pixels = vec![0.0f32; 8 * 8];
    let mut draw_depth = |prog: u32, pixels: &mut Vec<f32>| {
        ctx.use_program(prog);
        ctx.clear_depth(1.0);
        ctx.clear(constants::DEPTH_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        ctx.bind_framebuffer(constants::FRAMEBUFFER, 0);
        ctx.sync_framebuffer(fbo);
        pixels.fill(0.0);
        assert!(ctx
            .textures
            .get(&depth)
            .expect("depth texture")
            .copy_level_depth_f32(0, 0, pixels));
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
    };
    draw_depth(depth_only, &mut pixels);
    let pruned_depth = pixels[center];
    draw_depth(reads_all, &mut pixels);
    let kept_depth = pixels[center];
    assert_eq!(
        pruned_depth.to_bits(),
        kept_depth.to_bits(),
        "pruning the varyings must not move the depth: {pruned_depth} vs {kept_depth}"
    );
    assert!(
        (pruned_depth - 0.75).abs() < 1e-6,
        "z=0.5 maps to window depth 0.75, got {pruned_depth}"
    );
}

pub(super) fn link(ctx: &mut GlContext, vs_src: &str, fs_src: &str) -> u32 {
    let vs = ctx.create_shader(constants::VERTEX_SHADER);
    ctx.shader_source(vs, vs_src);
    assert!(
        ctx.compile_shader(vs),
        "vertex log: {}",
        ctx.get_shader_info_log(vs)
    );
    let fs = ctx.create_shader(constants::FRAGMENT_SHADER);
    ctx.shader_source(fs, fs_src);
    assert!(
        ctx.compile_shader(fs),
        "fragment log: {}",
        ctx.get_shader_info_log(fs)
    );
    let prog = ctx.create_program();
    ctx.attach_shader(prog, vs);
    ctx.attach_shader(prog, fs);
    assert!(
        ctx.link_program(prog),
        "link log: {}",
        ctx.get_program_info_log(prog)
    );
    prog
}

pub(super) fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-5
}

pub(super) fn resolve_for_test<'a>(
    ctx: &'a GlContext,
    vao: &VertexArray,
    active: &[(u32, u32)],
) -> (
    Vec<ResolvedAttrib>,
    Vec<ResolvedAttrib>,
    [&'a [u8]; MAX_VERTEX_ATTRIBS],
) {
    let mut per_vertex = vec![ResolvedAttrib::default(); MAX_VERTEX_ATTRIBS];
    let mut per_instance = vec![ResolvedAttrib::default(); MAX_VERTEX_ATTRIBS];
    let mut data_slices: [&'a [u8]; MAX_VERTEX_ATTRIBS] = [&[]; MAX_VERTEX_ATTRIBS];
    let (vertex_count, instance_count) = GlContext::resolve_active_attribs(
        &ctx.buffers,
        &ctx.generic_attribs,
        &ctx.generic_classes,
        vao,
        active,
        0,
        &mut per_vertex,
        &mut per_instance,
        &mut data_slices,
    )
    .expect("buffers present");
    per_vertex.truncate(vertex_count);
    per_instance.truncate(instance_count);
    (per_vertex, per_instance, data_slices)
}

#[test]
fn compiles_links_reflects_and_reports_errors() {
    let mut ctx = context(GlApi::WebGl1);
    let vs = ctx.create_shader(constants::VERTEX_SHADER);
    ctx.shader_source(vs, VS);
    assert!(ctx.compile_shader(vs));
    let fs = ctx.create_shader(constants::FRAGMENT_SHADER);
    ctx.shader_source(fs, FS);
    assert!(ctx.compile_shader(fs));

    let prog = ctx.create_program();
    ctx.attach_shader(prog, vs);
    ctx.attach_shader(prog, fs);
    ctx.bind_attrib_location(prog, 2, "a_pos");
    assert!(ctx.link_program(prog), "{}", ctx.get_program_info_log(prog));
    assert!(ctx.get_program_linked(prog));

    assert_eq!(ctx.get_attrib_location(prog, "a_pos"), 2);
    assert_eq!(ctx.get_attrib_location(prog, "missing"), -1);

    let mvp = ctx.get_uniform_location(prog, "u_mvp");
    assert!(mvp >= 0);
    let weights = ctx.get_uniform_location(prog, "u_weights");
    assert!(weights >= 0);
    assert_eq!(ctx.get_uniform_location(prog, "u_weights[0]"), weights);
    let weights2 = ctx.get_uniform_location(prog, "u_weights[2]");
    assert!(weights2 >= 0);
    assert_ne!(weights2, weights);
    assert!(ctx.get_uniform_location(prog, "u_light.pos") >= 0);
    assert!(ctx.get_uniform_location(prog, "u_light.color") >= 0);
    assert!(ctx.get_uniform_location(prog, "u_tint") >= 0);
    assert_eq!(ctx.get_uniform_location(prog, "nope"), -1);

    let attribs = ctx.get_active_attribs(prog);
    assert!(attribs
        .iter()
        .any(|(name, size, ty)| name == "a_pos" && *size == 1 && *ty == 0x8B51));
    let uniforms = ctx.active_uniforms(prog);
    assert!(uniforms
        .iter()
        .any(|(name, _, ty)| name == "u_tint" && *ty == 0x8B52));
    assert!(uniforms
        .iter()
        .any(|(name, size, _)| name == "u_weights[0]" && *size == 4));

    // Uniform setters write into the flat stage buffers.
    ctx.use_program(prog);
    ctx.uniform4f(
        ctx.get_uniform_location(prog, "u_tint"),
        1.0,
        0.5,
        0.25,
        1.0,
    );
    ctx.uniform_matrix4fv(mvp, false, &[1.0; 16]);
    let program = ctx.programs.get(&prog).expect("program");
    let tint = program
        .compiled
        .as_ref()
        .expect("compiled")
        .uniforms
        .iter()
        .find(|u| u.name == "u_tint")
        .expect("u_tint");
    let offset = tint.fs_offset.expect("fs offset") as usize;
    assert_eq!(
        &program.fs_uniforms[offset..offset + 4],
        &[1.0, 0.5, 0.25, 1.0]
    );

    // Invalid enum, missing program, and compile/link failures.
    assert_eq!(ctx.create_shader(0x1234), 0);
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);

    ctx.bind_buffer(constants::ARRAY_BUFFER, 0);
    ctx.buffer_data(constants::ARRAY_BUFFER, &[1, 2, 3]);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    ctx.use_program(0);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    let bad = ctx.create_shader(constants::FRAGMENT_SHADER);
    ctx.shader_source(bad, "void main( { gl_FragColor = vec4(1.0); }");
    assert!(!ctx.compile_shader(bad));
    assert!(!ctx.get_shader_info_log(bad).is_empty());
    assert!(!ctx.get_shader_compiled(bad));

    let incomplete = ctx.create_program();
    ctx.attach_shader(incomplete, vs);
    assert!(!ctx.link_program(incomplete));
    assert!(!ctx.get_program_info_log(incomplete).is_empty());
}

#[test]
fn length_one_array_uniforms_report_and_resolve_element_zero() {
    const ARRAY_VS: &str = r#"#version 300 es
precision highp float;
in vec2 a_pos;
void main(){ gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
    let mut ctx = context(GlApi::WebGl2);
    let fs = r#"#version 300 es
precision highp float;
uniform sampler2D spotLightMap[1];
uniform mat4 spotLightMatrix[1];
uniform float plain;
uniform vec4 arr[3];
out vec4 fragColor;
void main(){
  vec4 p = spotLightMatrix[0] * vec4(1.0);
  fragColor = texture(spotLightMap[0], vec2(0.5)) + p + vec4(plain) + arr[2];
}
"#;
    let prog = link(&mut ctx, ARRAY_VS, fs);

    let uniforms = ctx.active_uniforms(prog);
    let active = |name: &str| uniforms.iter().find(|(n, _, _)| n == name);
    assert_eq!(active("spotLightMap[0]").map(|(_, size, _)| *size), Some(1));
    assert_eq!(
        active("spotLightMatrix[0]").map(|(_, size, _)| *size),
        Some(1)
    );
    assert_eq!(active("arr[0]").map(|(_, size, _)| *size), Some(3));
    assert!(
        active("plain").is_some(),
        "a scalar keeps its bare name: {uniforms:?}"
    );
    assert!(
        active("plain[0]").is_none(),
        "a scalar is never reported as an array"
    );
    assert!(
        active("spotLightMap").is_none(),
        "an array is reported as `name[0]`"
    );

    let map = ctx.get_uniform_location(prog, "spotLightMap");
    assert!(map >= 0);
    assert_eq!(ctx.get_uniform_location(prog, "spotLightMap[0]"), map);
    let matrix = ctx.get_uniform_location(prog, "spotLightMatrix[0]");
    assert!(matrix >= 0);
    assert_eq!(ctx.get_uniform_location(prog, "spotLightMatrix"), matrix);
    assert!(ctx.get_uniform_location(prog, "plain") >= 0);
    assert_eq!(
        ctx.get_uniform_location(prog, "plain[0]"),
        -1,
        "scalar[0] is not a name"
    );
    let arr = ctx.get_uniform_location(prog, "arr");
    assert!(arr >= 0);
    assert_eq!(ctx.get_uniform_location(prog, "arr[0]"), arr);
    assert!(ctx.get_uniform_location(prog, "arr[1]") > arr);
    assert!(ctx.get_uniform_location(prog, "arr[2]") > arr);
    assert_eq!(ctx.get_uniform_location(prog, "arr[3]"), -1);

    ctx.use_program(prog);
    ctx.uniform_matrix4fv(matrix, false, &[1.0; 16]);
    assert_eq!(
        ctx.get_error(),
        constants::NO_ERROR,
        "a 16-float matrix upload is clean"
    );
}

#[test]
fn length_one_struct_arrays_keep_their_field_names() {
    const STRUCT_VS: &str = r#"#version 300 es
precision highp float;
in vec2 a_pos;
void main(){ gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
    let mut ctx = context(GlApi::WebGl2);
    let fs = r#"#version 300 es
precision highp float;
struct SpotLight { vec3 color; vec3 direction; };
uniform SpotLight spotLights[1];
out vec4 fragColor;
void main(){ fragColor = vec4(spotLights[0].color * spotLights[0].direction.x, 1.0); }
"#;
    let prog = link(&mut ctx, STRUCT_VS, fs);
    let uniforms = ctx.active_uniforms(prog);
    for want in ["spotLights[0].color", "spotLights[0].direction"] {
        assert!(
            uniforms
                .iter()
                .any(|(name, size, _)| name == want && *size == 1),
            "missing {want}: {uniforms:?}"
        );
        assert!(ctx.get_uniform_location(prog, want) >= 0, "{want}");
    }
    assert!(
        uniforms
            .iter()
            .all(|(name, _, _)| !name.contains("[0][0]") && !name.contains("color[0]")),
        "a struct field must not get a second `[0]`: {uniforms:?}"
    );
}

#[test]
fn unpacks_vertex_attributes_of_every_type() {
    let mut ctx = context(GlApi::WebGl2);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);

    let mut interleaved = Vec::new();
    interleaved.extend_from_slice(&1.0f32.to_le_bytes());
    interleaved.extend_from_slice(&2.0f32.to_le_bytes());
    interleaved.extend_from_slice(&3.0f32.to_le_bytes());
    interleaved.extend_from_slice(&[128u8, 255u8, 0, 0]);
    interleaved.extend_from_slice(&(-1i16).to_le_bytes());
    interleaved.extend_from_slice(&32767i16.to_le_bytes());
    interleaved.extend_from_slice(&4.0f32.to_le_bytes());
    interleaved.extend_from_slice(&5.0f32.to_le_bytes());
    interleaved.extend_from_slice(&6.0f32.to_le_bytes());
    interleaved.extend_from_slice(&[0u8, 64u8, 0, 0]);
    interleaved.extend_from_slice(&(-32768i16).to_le_bytes());
    interleaved.extend_from_slice(&0i16.to_le_bytes());

    let floats = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, floats);
    ctx.buffer_data(constants::ARRAY_BUFFER, &interleaved);
    ctx.vertex_attrib_pointer(0, 3, constants::FLOAT, false, 20, 0);
    ctx.enable_vertex_attrib_array(0);
    ctx.vertex_attrib_pointer(1, 2, constants::UNSIGNED_BYTE, true, 20, 12);
    ctx.enable_vertex_attrib_array(1);
    ctx.vertex_attrib_pointer(2, 2, constants::SHORT, false, 20, 16);
    ctx.enable_vertex_attrib_array(2);
    ctx.vertex_attrib_4f(3, 7.0, 8.0, 9.0, 10.0);

    let halves = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, halves);
    let mut half_data = Vec::new();
    half_data.extend_from_slice(&0x3C00u16.to_le_bytes());
    half_data.extend_from_slice(&0x4000u16.to_le_bytes());
    ctx.buffer_data(constants::ARRAY_BUFFER, &half_data);
    ctx.vertex_attrib_pointer(4, 1, constants::HALF_FLOAT, false, 2, 0);
    ctx.enable_vertex_attrib_array(4);

    let instanced = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, instanced);
    let mut instance_data = Vec::new();
    for value in [10.0f32, 20.0, 30.0, 40.0] {
        instance_data.extend_from_slice(&value.to_le_bytes());
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &instance_data);
    ctx.vertex_attrib_pointer(5, 1, constants::FLOAT, false, 4, 0);
    ctx.enable_vertex_attrib_array(5);
    ctx.vertex_attrib_divisor(5, 2);

    let indices = [0u32, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1];
    let vao_copy = ctx.vaos.get(&vao).expect("vao").clone();
    let active_locs = [(0u32, 0u32), (1, 4), (2, 8), (3, 12), (4, 16), (5, 20)];
    let mut inputs = [Lane16::zero(); MAX_ATTRIB_SLOTS];
    let (per_vertex, per_instance, data_slices) = resolve_for_test(&ctx, &vao_copy, &active_locs);
    GlContext::splat_generic_attribs(&per_vertex, &mut inputs);
    GlContext::splat_generic_attribs(&per_instance, &mut inputs);
    GlContext::fetch_attrib_inputs_instanced(
        &per_vertex,
        &per_instance,
        &data_slices,
        &indices,
        &[5u32; 16],
        LaneRuns::classify(&indices),
        &mut inputs,
    );

    let pos = inputs[0].to_array();
    assert!(close(pos[0], 1.0) && close(pos[1], 4.0));
    assert!(close(inputs[1].to_array()[0], 2.0));
    assert!(close(inputs[2].to_array()[1], 6.0));
    assert!(close(inputs[3].to_array()[0], 1.0));

    assert!(close(inputs[4].to_array()[0], 128.0 / 255.0));
    assert!(close(inputs[4].to_array()[1], 0.0));
    assert!(close(inputs[5].to_array()[0], 1.0));
    assert!(close(inputs[5].to_array()[1], 64.0 / 255.0));
    assert!(close(inputs[7].to_array()[0], 1.0));

    assert!(close(inputs[8].to_array()[0], -1.0));
    assert!(close(inputs[8].to_array()[1], -32768.0));
    assert!(close(inputs[9].to_array()[0], 32767.0));

    assert!(close(inputs[12].to_array()[0], 7.0));
    assert!(close(inputs[13].to_array()[0], 8.0));
    assert!(close(inputs[14].to_array()[0], 9.0));
    assert!(close(inputs[15].to_array()[0], 10.0));

    assert!(close(inputs[16].to_array()[0], 1.0));
    assert!(close(inputs[16].to_array()[1], 2.0));

    let instanced_values = inputs[20].to_array();
    assert!(instanced_values.iter().all(|value| close(*value, 30.0)));
}

pub(super) fn fetch_attribs(
    ctx: &GlContext,
    vao: u32,
    active_locs: &[u32],
    indices: &[u32; 16],
    instances: &[u32; 16],
) -> [Lane16; MAX_ATTRIB_SLOTS] {
    let vao = ctx.vaos.get(&vao).expect("vao").clone();
    let active: Vec<(u32, u32)> = active_locs.iter().map(|&loc| (loc, loc * 4)).collect();
    let (per_vertex, per_instance, data_slices) = resolve_for_test(ctx, &vao, &active);
    let mut inputs = [Lane16::zero(); MAX_ATTRIB_SLOTS];
    GlContext::splat_generic_attribs(&per_vertex, &mut inputs);
    GlContext::splat_generic_attribs(&per_instance, &mut inputs);
    GlContext::fetch_attrib_inputs_instanced(
        &per_vertex,
        &per_instance,
        &data_slices,
        indices,
        instances,
        LaneRuns::classify(indices),
        &mut inputs,
    );
    inputs
}

pub(super) fn assert_lane(
    inputs: &[Lane16; MAX_ATTRIB_SLOTS],
    slot: usize,
    lane: usize,
    expected: [f32; 4],
) {
    let actual = [
        inputs[slot].to_array()[lane],
        inputs[slot + 1].to_array()[lane],
        inputs[slot + 2].to_array()[lane],
        inputs[slot + 3].to_array()[lane],
    ];
    for (got, want) in actual.iter().zip(expected.iter()) {
        assert!(
            close(*got, *want),
            "slot {slot} lane {lane}: {got} != {want}"
        );
    }
}

#[test]
fn fetches_float_attributes_of_every_size() {
    let mut ctx = context(GlApi::WebGl2);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);

    let mut positions = Vec::new();
    for vertex in 0..4 {
        for comp in 0..4 {
            let value = (vertex as f32) * 10.0 + comp as f32;
            positions.extend_from_slice(&value.to_le_bytes());
        }
    }
    let buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, buffer);
    ctx.buffer_data(constants::ARRAY_BUFFER, &positions);
    for (loc, size) in [(0u32, 1i32), (1, 2), (2, 3), (3, 4)] {
        ctx.vertex_attrib_pointer(loc, size, constants::FLOAT, false, 16, 0);
        ctx.enable_vertex_attrib_array(loc);
    }

    let short = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, short);
    ctx.buffer_data(constants::ARRAY_BUFFER, &5.0f32.to_le_bytes());
    ctx.vertex_attrib_pointer(4, 3, constants::FLOAT, false, 0, 0);
    ctx.enable_vertex_attrib_array(4);
    ctx.vertex_attrib_pointer(5, 2, constants::FLOAT, false, 0, 0);
    ctx.enable_vertex_attrib_array(5);

    let indices = [0u32, 1, 2, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3];
    let inputs = fetch_attribs(&ctx, vao, &[0, 1, 2, 3], &indices, &[0u32; 16]);

    for (lane, vertex) in [0.0f32, 10.0, 20.0, 30.0].into_iter().enumerate() {
        assert_lane(&inputs, 0, lane, [vertex, 0.0, 0.0, 1.0]);
        assert_lane(&inputs, 4, lane, [vertex, vertex + 1.0, 0.0, 1.0]);
        assert_lane(&inputs, 8, lane, [vertex, vertex + 1.0, vertex + 2.0, 1.0]);
        assert_lane(
            &inputs,
            12,
            lane,
            [vertex, vertex + 1.0, vertex + 2.0, vertex + 3.0],
        );
    }

    let inputs = fetch_attribs(&ctx, vao, &[4], &[0u32; 16], &[0u32; 16]);
    assert_lane(&inputs, 16, 0, [5.0, 0.0, 0.0, 1.0]);
    let inputs = fetch_attribs(&ctx, vao, &[5], &[5u32; 16], &[0u32; 16]);
    assert_lane(&inputs, 20, 0, [0.0, 0.0, 0.0, 1.0]);
}

#[test]
fn fetches_normalized_non_float_attributes() {
    let mut ctx = context(GlApi::WebGl2);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);

    let bytes = [0u8, 128, 255, 51, 102, 204, 1, 2, 3];
    let byte_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, byte_buffer);
    ctx.buffer_data(constants::ARRAY_BUFFER, &bytes);
    ctx.vertex_attrib_pointer(0, 3, constants::UNSIGNED_BYTE, true, 3, 0);
    ctx.enable_vertex_attrib_array(0);

    let mut shorts = Vec::new();
    for value in [-32768i16, -1, 32767, 0, 16384, -16384, 100, -100, 1] {
        shorts.extend_from_slice(&value.to_le_bytes());
    }
    let short_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, short_buffer);
    ctx.buffer_data(constants::ARRAY_BUFFER, &shorts);
    ctx.vertex_attrib_pointer(1, 3, constants::SHORT, true, 6, 0);
    ctx.enable_vertex_attrib_array(1);

    let indices = [0u32, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2];
    let inputs = fetch_attribs(&ctx, vao, &[0, 1], &indices, &[0u32; 16]);

    assert_lane(&inputs, 0, 0, [0.0, 128.0 / 255.0, 255.0 / 255.0, 1.0]);
    assert_lane(
        &inputs,
        0,
        1,
        [51.0 / 255.0, 102.0 / 255.0, 204.0 / 255.0, 1.0],
    );
    assert_lane(&inputs, 0, 2, [1.0 / 255.0, 2.0 / 255.0, 3.0 / 255.0, 1.0]);
    assert_lane(&inputs, 4, 0, [-1.0, -1.0 / 32767.0, 1.0, 1.0]);
    assert_lane(
        &inputs,
        4,
        1,
        [0.0, 16384.0 / 32767.0, -16384.0 / 32767.0, 1.0],
    );
    assert_lane(
        &inputs,
        4,
        2,
        [100.0 / 32767.0, -100.0 / 32767.0, 1.0 / 32767.0, 1.0],
    );
}

#[test]
fn fetches_instanced_float_attributes() {
    let mut ctx = context(GlApi::WebGl2);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);

    let mut singles = Vec::new();
    for value in [10.0f32, 20.0, 30.0, 40.0] {
        singles.extend_from_slice(&value.to_le_bytes());
    }
    let single_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, single_buffer);
    ctx.buffer_data(constants::ARRAY_BUFFER, &singles);
    ctx.vertex_attrib_pointer(0, 1, constants::FLOAT, false, 4, 0);
    ctx.enable_vertex_attrib_array(0);
    ctx.vertex_attrib_divisor(0, 2);

    let mut triples = Vec::new();
    for instance in 0..4 {
        for comp in 0..3 {
            let value = 100.0 * (comp as f32 + 1.0) + instance as f32;
            triples.extend_from_slice(&value.to_le_bytes());
        }
    }
    let triple_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, triple_buffer);
    ctx.buffer_data(constants::ARRAY_BUFFER, &triples);
    ctx.vertex_attrib_pointer(1, 3, constants::FLOAT, false, 12, 0);
    ctx.enable_vertex_attrib_array(1);
    ctx.vertex_attrib_divisor(1, 2);

    let indices = [0u32; 16];
    let uniform = fetch_attribs(&ctx, vao, &[0, 1], &indices, &[4u32; 16]);
    for lane in 0..16 {
        assert_lane(&uniform, 0, lane, [30.0, 0.0, 0.0, 1.0]);
        assert_lane(&uniform, 4, lane, [102.0, 202.0, 302.0, 1.0]);
    }

    let mixed_instances = [0u32, 1, 2, 3, 4, 5, 6, 7, 0, 0, 0, 0, 0, 0, 0, 0];
    let mixed = fetch_attribs(&ctx, vao, &[0, 1], &indices, &mixed_instances);
    let expected_singles = [10.0f32, 10.0, 20.0, 20.0, 30.0, 30.0, 40.0, 40.0];
    for (lane, value) in expected_singles.into_iter().enumerate() {
        assert_lane(&mixed, 0, lane, [value, 0.0, 0.0, 1.0]);
    }
    for (lane, instance) in [0.0f32, 0.0, 1.0, 1.0, 2.0, 2.0, 3.0, 3.0]
        .into_iter()
        .enumerate()
    {
        let expected = [100.0 + instance, 200.0 + instance, 300.0 + instance, 1.0];
        assert_lane(&mixed, 4, lane, expected);
    }
}

#[test]
fn fetches_instanced_attributes_across_instance_batches() {
    let mut ctx = context(GlApi::WebGl2);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);

    // Five vertices per instance, so 7 instances span three 16-lane batches.
    let mut positions = Vec::new();
    for vertex in 0..5u32 {
        positions.extend_from_slice(&(vertex as f32).to_le_bytes());
        positions.extend_from_slice(&(vertex as f32 * 2.0).to_le_bytes());
    }
    let pos_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, pos_buffer);
    ctx.buffer_data(constants::ARRAY_BUFFER, &positions);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(0);

    let mut offsets = Vec::new();
    for instance in 0..7u32 {
        offsets.extend_from_slice(&(instance as f32 * 10.0).to_le_bytes());
        offsets.extend_from_slice(&(instance as f32 * 10.0 + 1.0).to_le_bytes());
    }
    let off_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, off_buffer);
    ctx.buffer_data(constants::ARRAY_BUFFER, &offsets);
    ctx.vertex_attrib_pointer(1, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(1);
    ctx.vertex_attrib_divisor(1, 1);

    let mut ids = Vec::new();
    for element in 0..4u32 {
        for comp in 0..3 {
            ids.extend_from_slice(&(element as f32 * 100.0 + comp as f32).to_le_bytes());
        }
    }
    let id_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, id_buffer);
    ctx.buffer_data(constants::ARRAY_BUFFER, &ids);
    ctx.vertex_attrib_pointer(2, 3, constants::FLOAT, false, 12, 0);
    ctx.enable_vertex_attrib_array(2);
    ctx.vertex_attrib_divisor(2, 2);

    let vao_copy = ctx.vaos.get(&vao).expect("vao").clone();
    let active = [(0u32, 0u32), (1, 4), (2, 8)];
    let (per_vertex, per_instance, data_slices) = resolve_for_test(&ctx, &vao_copy, &active);

    let pairs: Vec<(u32, u32)> = (0..7u32)
        .flat_map(|instance| (0..5u32).map(move |vertex| (vertex, instance)))
        .collect();
    assert_eq!(pairs.len(), 35);
    assert_eq!(pairs.chunks(16).count(), 3);
    for batch in pairs.chunks(16) {
        let mut indices = [0u32; 16];
        let mut instances = [0u32; 16];
        for (lane, &(vertex, instance)) in batch.iter().enumerate() {
            indices[lane] = vertex;
            instances[lane] = instance;
        }
        let (last_vertex, last_instance) = *batch.last().expect("batch");
        for lane in batch.len()..16 {
            indices[lane] = last_vertex;
            instances[lane] = last_instance;
        }
        let mut inputs = [Lane16::zero(); MAX_ATTRIB_SLOTS];
        GlContext::fetch_attrib_inputs_instanced(
            &per_vertex,
            &per_instance,
            &data_slices,
            &indices,
            &instances,
            LaneRuns::classify(&indices),
            &mut inputs,
        );
        for lane in 0..16 {
            let vertex = indices[lane] as f32;
            let instance = instances[lane];
            let element = (instance / 2) as f32;
            assert_eq!(inputs[0].to_array()[lane].to_bits(), vertex.to_bits());
            assert_eq!(
                inputs[1].to_array()[lane].to_bits(),
                (vertex * 2.0).to_bits()
            );
            assert_eq!(inputs[2].to_array()[lane].to_bits(), 0.0f32.to_bits());
            assert_eq!(inputs[3].to_array()[lane].to_bits(), 1.0f32.to_bits());
            assert_eq!(
                inputs[4].to_array()[lane].to_bits(),
                (instance as f32 * 10.0).to_bits()
            );
            assert_eq!(
                inputs[5].to_array()[lane].to_bits(),
                (instance as f32 * 10.0 + 1.0).to_bits()
            );
            assert_eq!(inputs[6].to_array()[lane].to_bits(), 0.0f32.to_bits());
            assert_eq!(inputs[7].to_array()[lane].to_bits(), 1.0f32.to_bits());
            assert_eq!(
                inputs[8].to_array()[lane].to_bits(),
                (element * 100.0).to_bits()
            );
            assert_eq!(
                inputs[9].to_array()[lane].to_bits(),
                (element * 100.0 + 1.0).to_bits()
            );
            assert_eq!(
                inputs[10].to_array()[lane].to_bits(),
                (element * 100.0 + 2.0).to_bits()
            );
            assert_eq!(inputs[11].to_array()[lane].to_bits(), 1.0f32.to_bits());
        }
    }
}

#[test]
fn draws_arrays_and_elements_in_batches() {
    let mut ctx = context(GlApi::WebGl1);
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec3 a_pos;\nvoid main(){gl_Position=vec4(a_pos,1.0);}",
        "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
    );
    ctx.use_program(prog);

    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let vertex_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vertex_buffer);
    let mut vertices = Vec::new();
    for index in 0..33 {
        let x = (index % 3) as f32 - 1.0;
        let y = ((index / 3) % 3) as f32 - 1.0;
        vertices.extend_from_slice(&x.to_le_bytes());
        vertices.extend_from_slice(&y.to_le_bytes());
        vertices.extend_from_slice(&0.0f32.to_le_bytes());
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &vertices);
    ctx.vertex_attrib_pointer(0, 3, constants::FLOAT, false, 12, 0);
    ctx.enable_vertex_attrib_array(0);

    ctx.last_vertex_batches = 0;
    ctx.draw_arrays(constants::TRIANGLES, 0, 33);
    assert_eq!(ctx.last_vertex_batches, 3);

    ctx.last_vertex_batches = 0;
    ctx.draw_arrays(constants::TRIANGLES, 0, 20);
    assert_eq!(ctx.last_vertex_batches, 2);

    let byte_indices: Vec<u8> = (0..20u32).map(|i| (i % 33) as u8).collect();
    let byte_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, byte_buffer);
    ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &byte_indices);
    ctx.last_vertex_batches = 0;
    ctx.draw_elements(constants::TRIANGLES, 20, constants::UNSIGNED_BYTE, 0);
    assert_eq!(ctx.last_vertex_batches, 2);

    let short_indices: Vec<u16> = (0..17u32).map(|i| (i % 33) as u16).collect();
    let mut short_bytes = Vec::new();
    for index in &short_indices {
        short_bytes.extend_from_slice(&index.to_le_bytes());
    }
    let short_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, short_buffer);
    ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &short_bytes);
    ctx.last_vertex_batches = 0;
    ctx.draw_elements(constants::TRIANGLES, 17, constants::UNSIGNED_SHORT, 0);
    assert_eq!(ctx.last_vertex_batches, 2);

    let int_indices: Vec<u32> = (0..16u32).map(|i| i % 33).collect();
    let mut int_bytes = Vec::new();
    for index in &int_indices {
        int_bytes.extend_from_slice(&index.to_le_bytes());
    }
    let int_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, int_buffer);
    ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &int_bytes);
    ctx.enable_extension("OES_element_index_uint");
    ctx.last_vertex_batches = 0;
    ctx.draw_elements(constants::TRIANGLES, 16, constants::UNSIGNED_INT, 0);
    assert_eq!(ctx.last_vertex_batches, 1);

    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn enforces_memory_budget_without_destroying_data() {
    let mut ctx = GlContext::new(ContextConfig {
        width: 8,
        height: 8,
        api: GlApi::WebGl1,
        depth: false,
        stencil: false,
        alpha: true,
        premultiplied_alpha: false,
        preserve_drawing_buffer: false,
        max_memory_bytes: 4096,
    })
    .expect("context");
    let buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, buffer);
    ctx.buffer_data(constants::ARRAY_BUFFER, &[7u8; 100]);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
    let previous = ctx.buffers.get(&buffer).expect("buffer").data.clone();

    ctx.buffer_data(constants::ARRAY_BUFFER, &[0u8; 16 * 1024]);
    assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
    assert_eq!(ctx.buffers.get(&buffer).expect("buffer").data, previous);
    assert!(ctx.memory_used_bytes() <= 4096);

    ctx.buffer_data_zeroed(constants::ARRAY_BUFFER, 16 * 1024);
    assert_eq!(ctx.get_error(), constants::OUT_OF_MEMORY);
    assert_eq!(ctx.buffers.get(&buffer).expect("buffer").data, previous);
}

#[test]
fn renders_offscreen_and_syncs_color_texture() {
    let mut ctx = context(GlApi::WebGl2);
    let texture = ctx.create_texture();
    ctx.bind_texture(constants::TEXTURE_2D, texture);
    ctx.tex_image_2d(
        constants::TEXTURE_2D,
        0,
        constants::RGBA8,
        8,
        8,
        constants::RGBA,
        constants::UNSIGNED_BYTE,
        None,
    );
    let framebuffer = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, framebuffer);
    ctx.framebuffer_texture_2d(
        constants::FRAMEBUFFER,
        constants::COLOR_ATTACHMENT0,
        constants::TEXTURE_2D,
        texture,
        0,
    );
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_COMPLETE
    );

    ctx.clear_color(0.25, 0.5, 0.75, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    let pixels = ctx.read_pixels(0, 0, 8, 8);
    assert_eq!(pixels.len(), 8 * 8 * 4);
    assert_eq!(&pixels[0..4], &[64, 128, 191, 255]);

    let (width, height, data) = ctx
        .textures
        .get(&texture)
        .and_then(|texture| texture.copy_rgba8(0, 0))
        .expect("texture readback");
    assert_eq!((width, height), (8, 8));
    assert_eq!(&data[0..4], &[64, 128, 191, 255]);

    let empty = ctx.create_framebuffer();
    ctx.bind_framebuffer(constants::FRAMEBUFFER, empty);
    assert_eq!(
        ctx.check_framebuffer_status(constants::FRAMEBUFFER),
        constants::FRAMEBUFFER_INCOMPLETE_MISSING_ATTACHMENT
    );
}

#[test]
fn uniform_mutation_between_draws_updates_output() {
    let mut ctx = context(GlApi::WebGl1);
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\nuniform vec4 u_color;\n\
             void main(){gl_FragColor=u_color;}",
    );
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    let color = ctx.get_uniform_location(prog, "u_color");
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.uniform4f(color, 1.0, 0.0, 0.0, 1.0);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);

    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.uniform4f(color, 0.0, 1.0, 0.0, 1.0);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        center_pixel(&mut ctx),
        [0, 255, 0, 255],
        "uniform mutation was cached"
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn switching_programs_keeps_each_programs_uniforms() {
    let mut ctx = context(GlApi::WebGl1);
    let vs = "precision highp float;\nattribute vec2 a_pos;\n\
                  void main(){gl_Position=vec4(a_pos,0.0,1.0);}";
    let fs = "precision mediump float;\nuniform vec4 u_color;\n\
                  void main(){gl_FragColor=u_color;}";
    let red = link(&mut ctx, vs, fs);
    let green = link(&mut ctx, vs, fs);
    covering_triangle(&mut ctx);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);

    let red_color = ctx.get_uniform_location(red, "u_color");
    let green_color = ctx.get_uniform_location(green, "u_color");
    ctx.use_program(red);
    ctx.uniform4f(red_color, 1.0, 0.0, 0.0, 1.0);
    ctx.use_program(green);
    ctx.uniform4f(green_color, 0.0, 1.0, 0.0, 1.0);

    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.use_program(red);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);

    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.use_program(green);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(center_pixel(&mut ctx), [0, 255, 0, 255]);

    // Switching back without touching uniforms must restore the first program's value.
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.use_program(red);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        center_pixel(&mut ctx),
        [255, 0, 0, 255],
        "program uniforms were shared"
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn uniform_block_updates_between_draws_are_reflected() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = link(
        &mut ctx,
        "#version 300 es\nprecision highp float;\nin vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "#version 300 es\nprecision highp float;\nuniform Block { vec4 tint; };\n\
             out vec4 fragColor;\nvoid main(){fragColor=tint;}",
    );
    let block = ctx.get_uniform_block_index(prog, "Block");
    assert_ne!(block, constants::INVALID_INDEX);

    let red = ctx.create_buffer();
    ctx.bind_buffer(constants::UNIFORM_BUFFER, red);
    ctx.buffer_data(constants::UNIFORM_BUFFER, &rgba_bytes([1.0, 0.0, 0.0, 1.0]));
    let green = ctx.create_buffer();
    ctx.bind_buffer(constants::UNIFORM_BUFFER, green);
    ctx.buffer_data(constants::UNIFORM_BUFFER, &rgba_bytes([0.0, 1.0, 0.0, 1.0]));
    let blue = ctx.create_buffer();
    ctx.bind_buffer(constants::UNIFORM_BUFFER, blue);
    ctx.buffer_data(constants::UNIFORM_BUFFER, &rgba_bytes([0.0, 0.0, 1.0, 1.0]));
    let white = ctx.create_buffer();
    ctx.bind_buffer(constants::UNIFORM_BUFFER, white);
    ctx.buffer_data(constants::UNIFORM_BUFFER, &rgba_bytes([1.0, 1.0, 1.0, 1.0]));

    ctx.bind_buffer_base(constants::UNIFORM_BUFFER, 0, red);
    ctx.bind_buffer_base(constants::UNIFORM_BUFFER, 1, white);
    ctx.uniform_block_binding(prog, block, 0);
    ctx.use_program(prog);
    covering_triangle(&mut ctx);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);

    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(center_pixel(&mut ctx), [255, 0, 0, 255]);
    assert_eq!(ubo_sync_generation(&ctx, prog), ctx.ubo_generation);

    // `buffer_sub_data` on the bound UBO must invalidate the cached copy.
    ctx.bind_buffer(constants::UNIFORM_BUFFER, red);
    ctx.buffer_sub_data(
        constants::UNIFORM_BUFFER,
        0,
        &rgba_bytes([0.0, 1.0, 0.0, 1.0]),
    );
    assert_ne!(ubo_sync_generation(&ctx, prog), ctx.ubo_generation);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        center_pixel(&mut ctx),
        [0, 255, 0, 255],
        "UBO update was cached"
    );
    assert_eq!(ubo_sync_generation(&ctx, prog), ctx.ubo_generation);

    // Rebinding the block's binding point to another UBO must invalidate the copy too.
    ctx.bind_buffer_base(constants::UNIFORM_BUFFER, 0, blue);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        center_pixel(&mut ctx),
        [0, 0, 255, 255],
        "UBO binding switch was cached"
    );

    // Moving the program's block to a second binding point must invalidate as well.
    ctx.uniform_block_binding(prog, block, 1);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(
        center_pixel(&mut ctx),
        [255, 255, 255, 255],
        "block binding change was cached"
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn out_of_bounds_vertex_and_index_reads_do_not_panic() {
    let mut ctx = context(GlApi::WebGl1);
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
    );
    ctx.use_program(prog);
    covering_triangle(&mut ctx);

    // A 3-byte element buffer cannot supply three u16 indices.
    let short_indices = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, short_indices);
    ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &[0u8, 1, 2]);
    ctx.draw_elements(constants::TRIANGLES, 3, constants::UNSIGNED_SHORT, 0);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    // An offset past the element buffer is rejected before any read.
    ctx.draw_elements(constants::TRIANGLES, 1, constants::UNSIGNED_BYTE, 8);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);

    // Drawing vertices beyond the bound attribute buffer is INVALID_OPERATION.
    let long_indices = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, long_indices);
    ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &[0u8, 1, 100]);
    ctx.draw_elements(constants::TRIANGLES, 3, constants::UNSIGNED_BYTE, 0);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
    ctx.draw_arrays(constants::TRIANGLES, 1000, 3);
    assert_eq!(ctx.get_error(), constants::INVALID_OPERATION);
}

pub(super) fn covering_triangle(ctx: &mut GlContext) {
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    let mut vertices = Vec::new();
    for value in [-1.0f32, -1.0, 3.0, -1.0, -1.0, 3.0] {
        vertices.extend_from_slice(&value.to_le_bytes());
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &vertices);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(0);
}

pub(super) fn center_pixel(ctx: &mut GlContext) -> [u8; 4] {
    let pixels = ctx.read_pixels(4, 4, 1, 1);
    [pixels[0], pixels[1], pixels[2], pixels[3]]
}

pub(super) fn rgba_bytes(values: [f32; 4]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

pub(super) fn ubo_sync_generation(ctx: &GlContext, prog: u32) -> u64 {
    ctx.programs
        .get(&prog)
        .expect("program")
        .ubo_sync_generation
}

#[test]
fn feeds_uniform_blocks_into_stage_uniforms() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = link(
            &mut ctx,
            "#version 300 es\nprecision highp float;\nin vec2 a_pos;\nvoid main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "#version 300 es\nprecision highp float;\nuniform Block { vec4 tint; };\nout vec4 fragColor;\nvoid main(){fragColor=tint;}",
        );
    let block = ctx.get_uniform_block_index(prog, "Block");
    assert_ne!(block, constants::INVALID_INDEX);
    assert_eq!(
        ctx.get_uniform_block_index(prog, "Missing"),
        constants::INVALID_INDEX
    );

    let ubo = ctx.create_buffer();
    ctx.bind_buffer(constants::UNIFORM_BUFFER, ubo);
    let mut data = Vec::new();
    for value in [1.0f32, 0.0, 0.0, 1.0] {
        data.extend_from_slice(&value.to_le_bytes());
    }
    ctx.buffer_data(constants::UNIFORM_BUFFER, &data);
    ctx.bind_buffer_base(constants::UNIFORM_BUFFER, 3, ubo);
    ctx.uniform_block_binding(prog, block, 3);

    ctx.use_program(prog);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);

    let program = ctx.programs.get(&prog).expect("program");
    let compiled = program.compiled.as_ref().expect("compiled");
    let tint = compiled
        .uniforms
        .iter()
        .find(|uniform| uniform.name == "tint")
        .expect("unnamed block member tint");
    let offset = tint.fs_offset.expect("fs offset") as usize;
    assert_eq!(
        &program.fs_uniforms[offset..offset + 4],
        &[1.0, 0.0, 0.0, 1.0]
    );
}

#[test]
fn bool_uniforms_store_lane_masks() {
    let mut ctx = context(GlApi::WebGl1);
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\nuniform bool u_flag;\nuniform bvec2 u_flags;\n\
             void main(){gl_FragColor=vec4(u_flag?4.0:0.0,(!u_flag)?0.5:0.0,\
             u_flags.x?0.25:0.0,u_flags.y?0.125:0.0);}",
    );
    ctx.use_program(prog);

    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let vertex_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vertex_buffer);
    let mut vertices = Vec::new();
    for value in [-1.0f32, -1.0, 3.0, -1.0, -1.0, 3.0] {
        vertices.extend_from_slice(&value.to_le_bytes());
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &vertices);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(0);

    let flag = ctx.get_uniform_location(prog, "u_flag");
    let flags = ctx.get_uniform_location(prog, "u_flags");
    assert!(flag >= 0 && flags >= 0, "missing bool uniforms");

    // Each sample redraws the covering triangle with the current uniform values.
    let center = |ctx: &mut GlContext| {
        ctx.draw_arrays(constants::TRIANGLES, 0, 3);
        let pixels = ctx.read_pixels(4, 4, 1, 1);
        [pixels[0], pixels[1], pixels[2], pixels[3]]
    };

    // Integer setters: nonzero lanes become all-ones masks, not 1.0.
    ctx.uniform1i(flag, 1);
    ctx.uniform2i(flags, 0, 0);
    assert_eq!(center(&mut ctx), [255, 0, 0, 0], "u_flag=1");

    ctx.uniform1i(flag, 0);
    ctx.uniform2i(flags, 1, 0);
    assert_eq!(center(&mut ctx), [0, 128, 64, 0], "u_flag=0, u_flags.x=1");

    ctx.uniform2iv(flags, &[0, 1]);
    assert_eq!(center(&mut ctx), [0, 128, 0, 32], "u_flags.y=1");

    // Float setters take the same conversion, including an already-masked lane.
    ctx.uniform1f(flag, 1.0);
    ctx.uniform2fv(flags, &[1.0, 0.0]);
    assert_eq!(center(&mut ctx), [255, 0, 64, 0], "u_flag=1.0");

    ctx.uniform1fv(flag, &[f32::from_bits(u32::MAX)]);
    assert_eq!(center(&mut ctx), [255, 0, 64, 0], "u_flag already masked");

    ctx.uniform1fv(flag, &[0.0]);
    ctx.uniform2fv(flags, &[0.0, 0.0]);
    assert_eq!(center(&mut ctx), [0, 128, 0, 0], "u_flag=0.0");

    ctx.uniform1i(flag, 1);
    ctx.uniform2i(flags, 1, 1);
    assert_eq!(center(&mut ctx), [255, 0, 64, 32], "both u_flags lanes");

    // The stored lanes are the exact mask bits that And/Or/Select consume.
    let program = ctx.programs.get(&prog).expect("program");
    let compiled = program.compiled.as_ref().expect("compiled");
    let fs_offset = |name: &str| {
        compiled
            .uniforms
            .iter()
            .find(|uniform| uniform.name == name)
            .and_then(|uniform| uniform.fs_offset)
            .expect("fs offset") as usize
    };
    let flag_offset = fs_offset("u_flag");
    let flags_offset = fs_offset("u_flags");
    assert_eq!(program.fs_uniforms[flag_offset].to_bits(), u32::MAX);
    let flag_bits: Vec<u32> = program.fs_uniforms[flags_offset..flags_offset + 2]
        .iter()
        .map(|lane| lane.to_bits())
        .collect();
    assert_eq!(flag_bits, [u32::MAX, u32::MAX]);

    // Sampler uniforms keep the integer unit index untouched by bool conversion.
    let sampler_prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\nuniform sampler2D u_tex;\n\
             void main(){gl_FragColor=texture2D(u_tex,vec2(0.5));}",
    );
    ctx.use_program(sampler_prog);
    let sampler = ctx.get_uniform_location(sampler_prog, "u_tex");
    ctx.uniform1i(sampler, 3);
    let program = ctx.programs.get(&sampler_prog).expect("sampler program");
    let slot = program
        .compiled
        .as_ref()
        .expect("compiled")
        .uniforms
        .iter()
        .find(|uniform| uniform.name == "u_tex")
        .and_then(|uniform| uniform.fs_sampler.or(uniform.vs_sampler))
        .expect("sampler slot") as usize;
    assert_eq!(program.fs_sampler_units[slot], 3);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn instanced_draws_keep_vertex_uniforms_across_instances() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\nattribute vec2 a_off;\n\
             uniform vec4 u_shift;\nvarying vec2 v_uv;\nvoid main(){v_uv=a_pos;\
             gl_Position=vec4(a_pos+a_off+u_shift.xy,0.0,1.0);}",
        "precision mediump float;\nvarying vec2 v_uv;\nuniform vec4 u_tint;\n\
             void main(){gl_FragColor=u_tint*(0.5+0.5*v_uv.x);}",
    );
    ctx.use_program(prog);
    ctx.uniform4f(
        ctx.get_uniform_location(prog, "u_shift"),
        0.0,
        0.0,
        0.0,
        0.0,
    );
    ctx.uniform4f(ctx.get_uniform_location(prog, "u_tint"), 2.0, 2.0, 2.0, 2.0);

    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let pos_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, pos_buffer);
    let mut pos = Vec::new();
    for value in [-0.5f32, -0.5, 0.5, -0.5, 0.0, 0.5] {
        pos.extend_from_slice(&value.to_le_bytes());
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &pos);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(0);

    let off_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, off_buffer);
    let mut off = Vec::new();
    for value in [-0.5f32, -0.5, 0.5, 0.5] {
        off.extend_from_slice(&value.to_le_bytes());
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &off);
    ctx.vertex_attrib_pointer(1, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(1);
    ctx.vertex_attrib_divisor(1, 1);

    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays_instanced(constants::TRIANGLES, 0, 3, 2);

    let pixels = ctx.read_pixels(0, 0, 8, 8);
    let red_at = |x: usize, y: usize| pixels[(y * 8 + x) * 4];
    assert!(red_at(1, 1) > 100, "instance 0 missing: {}", red_at(1, 1));
    assert!(red_at(6, 6) > 100, "instance 1 missing: {}", red_at(6, 6));
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn instanced_triangles_drop_incomplete_trailing_vertices() {
    let mut ctx = context(GlApi::WebGl2);
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\nattribute vec2 a_off;\n\
             uniform vec4 u_shift;\nvarying vec2 v_uv;\nvoid main(){v_uv=a_pos;\
             gl_Position=vec4(a_pos+a_off+u_shift.xy,0.0,1.0);}",
        "precision mediump float;\nvarying vec2 v_uv;\n\
             void main(){gl_FragColor=vec4(v_uv*0.5+0.5,0.0,1.0);}",
    );
    ctx.use_program(prog);
    let shift = ctx.get_uniform_location(prog, "u_shift");
    ctx.uniform4f(shift, 0.0, 0.0, 0.0, 0.0);

    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let pos_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, pos_buffer);
    // Two triangles plus a seventh vertex that must not start instance 1.
    let mut pos = Vec::new();
    for value in [
        -0.3f32, -0.5, 0.3, -0.5, 0.0, 0.5, 0.3, 0.5, -0.3, 0.5, 0.0, -0.5, 0.0, -0.95,
    ] {
        pos.extend_from_slice(&value.to_le_bytes());
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &pos);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(0);

    let off_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, off_buffer);
    let mut off = Vec::new();
    for value in [-0.5f32, 0.0, 0.5, 0.0] {
        off.extend_from_slice(&value.to_le_bytes());
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &off);
    ctx.vertex_attrib_pointer(1, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(1);
    ctx.vertex_attrib_divisor(1, 1);

    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.last_vertex_batches = 0;
    ctx.draw_arrays_instanced(constants::TRIANGLES, 0, 7, 2);
    assert_eq!(
        ctx.last_vertex_batches, 1,
        "12 vertices fit one packed batch"
    );
    let batched = ctx.read_pixels(0, 0, 8, 8);

    // Reference: the same two instances drawn one at a time, without the trailing vertex.
    ctx.clear(constants::COLOR_BUFFER_BIT);
    for shift_x in [0.0f32, 1.0] {
        ctx.uniform4f(shift, shift_x, 0.0, 0.0, 0.0);
        ctx.draw_arrays_instanced(constants::TRIANGLES, 0, 6, 1);
    }
    let reference = ctx.read_pixels(0, 0, 8, 8);
    assert_eq!(batched, reference, "trailing vertex bled into instance 1");

    let painted = |pixels: &[u8], x0: usize, x1: usize| -> usize {
        (0..8)
            .flat_map(|y| (x0..x1).map(move |x| (x, y)))
            .filter(|&(x, y)| pixels[(y * 8 + x) * 4] > 20 || pixels[(y * 8 + x) * 4 + 1] > 20)
            .count()
    };
    assert!(painted(&batched, 0, 4) > 0, "instance 0 painted nothing");
    assert!(painted(&batched, 4, 8) > 0, "instance 1 painted nothing");
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn packs_small_instanced_draws_into_full_vertex_batches() {
    let mut ctx = GlContext::new(ContextConfig {
        width: 16,
        height: 16,
        api: GlApi::WebGl2,
        depth: true,
        stencil: false,
        alpha: true,
        premultiplied_alpha: false,
        preserve_drawing_buffer: false,
        max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
    })
    .expect("context");
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\nattribute vec2 a_off;\n\
             varying float v_id;\nvoid main(){v_id=float(gl_InstanceID);\
             gl_Position=vec4(a_pos+a_off,0.0,1.0);}",
        "precision mediump float;\nvarying float v_id;\n\
             void main(){gl_FragColor=vec4(v_id/15.0,0.5,0.0,1.0);}",
    );
    ctx.use_program(prog);

    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let pos_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, pos_buffer);
    let mut pos = Vec::new();
    for value in [
        -0.12f32, -0.12, 0.12, -0.12, -0.12, 0.12, -0.12, 0.12, 0.12, -0.12, 0.12, 0.12,
    ] {
        pos.extend_from_slice(&value.to_le_bytes());
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &pos);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(0);

    // A 4x4 grid of cells, one instance per cell, at 4 px per cell on a 16x16 target.
    let off_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, off_buffer);
    let mut off = Vec::new();
    for instance in 0..256u32 {
        let cell = instance % 16;
        let x = (cell % 4) as f32 * 0.5 - 0.75;
        let y = (cell / 4) as f32 * 0.5 - 0.75;
        off.extend_from_slice(&x.to_le_bytes());
        off.extend_from_slice(&y.to_le_bytes());
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &off);
    ctx.vertex_attrib_pointer(1, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(1);
    ctx.vertex_attrib_divisor(1, 1);

    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.last_vertex_batches = 0;
    ctx.draw_arrays_instanced(constants::TRIANGLES, 0, 6, 16);
    assert_eq!(
        ctx.last_vertex_batches, 6,
        "96 vertices pack into six 16-lane batches"
    );

    let pixels = ctx.read_pixels(0, 0, 16, 16);
    for instance in 0..16u32 {
        let x = (instance % 4) as usize * 4 + 2;
        let y = (instance / 4) as usize * 4 + 2;
        let pixel = &pixels[(y * 16 + x) * 4..][..4];
        let expected_red = (instance * 17) as i32;
        assert!(
            (pixel[0] as i32 - expected_red).abs() <= 1,
            "instance {instance} red {} != {expected_red}",
            pixel[0]
        );
        assert!(pixel[1] > 100, "instance {instance} missing at ({x},{y})");
    }
    // The profiled 256 x 6 quad draw is one raster pass of 96 full vertex batches.
    ctx.last_vertex_batches = 0;
    ctx.draw_arrays_instanced(constants::TRIANGLES, 0, 6, 256);
    assert_eq!(ctx.last_vertex_batches, 96);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn instanced_point_draw_packs_five_vertex_instances_across_batches() {
    let mut ctx = GlContext::new(ContextConfig {
        width: 16,
        height: 16,
        api: GlApi::WebGl2,
        depth: true,
        stencil: false,
        alpha: true,
        premultiplied_alpha: false,
        preserve_drawing_buffer: false,
        max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
    })
    .expect("context");
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\nattribute vec2 a_off;\n\
             void main(){gl_PointSize=2.0;gl_Position=vec4(a_pos+a_off,0.0,1.0);}",
        "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
    );
    ctx.use_program(prog);

    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let pos_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, pos_buffer);
    let mut pos = Vec::new();
    for (x, y) in [
        (-0.04f32, -0.04f32),
        (0.04, -0.04),
        (-0.04, 0.04),
        (0.04, 0.04),
        (0.0, 0.0),
    ] {
        pos.extend_from_slice(&x.to_le_bytes());
        pos.extend_from_slice(&y.to_le_bytes());
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &pos);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(0);

    let off_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, off_buffer);
    let mut off = Vec::new();
    for instance in 0..7u32 {
        let x = -0.75 + instance as f32 * 0.25;
        off.extend_from_slice(&x.to_le_bytes());
        off.extend_from_slice(&0.0f32.to_le_bytes());
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &off);
    ctx.vertex_attrib_pointer(1, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(1);
    ctx.vertex_attrib_divisor(1, 1);

    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.last_vertex_batches = 0;
    ctx.draw_arrays_instanced(constants::POINTS, 0, 5, 7);
    assert_eq!(
        ctx.last_vertex_batches, 3,
        "35 vertices pack into three batches"
    );
    let batched = ctx.read_pixels(0, 0, 16, 16);

    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.last_vertex_batches = 0;
    for instance in 0..7u32 {
        let offset = instance as usize * 8;
        ctx.vertex_attrib_pointer(1, 2, constants::FLOAT, false, 8, offset);
        ctx.draw_arrays_instanced(constants::POINTS, 0, 5, 1);
    }
    assert_eq!(ctx.last_vertex_batches, 7);
    assert_eq!(
        batched,
        ctx.read_pixels(0, 0, 16, 16),
        "packed instances differ"
    );
    assert!(batched.chunks_exact(4).any(|pixel| pixel[0] > 200));
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

/// Builds a 64x64 context with a 24-vertex, 36-index quad mesh and the offset buffer for
/// `instances` draws at `divisor`. Returns the context and the `u_base` uniform location.
pub(super) fn dedup_instanced_mesh(instances: u32, divisor: u32) -> (GlContext, i32) {
    let mut ctx = GlContext::new(ContextConfig {
        width: 64,
        height: 64,
        api: GlApi::WebGl2,
        depth: true,
        stencil: false,
        alpha: true,
        premultiplied_alpha: false,
        preserve_drawing_buffer: false,
        max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
    })
    .expect("context");
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\nattribute vec2 a_off;\n\
             uniform float u_base;\nvarying vec2 v_uv;\nvarying float v_id;\
             varying float v_vertex;\nvoid main(){v_uv=a_pos;v_id=u_base+float(gl_InstanceID);\
             v_vertex=float(gl_VertexID);gl_Position=vec4(a_pos+a_off,0.0,1.0);}",
        "precision mediump float;\nvarying vec2 v_uv;\nvarying float v_id;\
             varying float v_vertex;\nvoid main(){gl_FragColor=\
             vec4(v_id/16.0,v_vertex/24.0,v_uv.x+0.5,1.0);}",
    );
    ctx.use_program(prog);
    let base = ctx.get_uniform_location(prog, "u_base");
    ctx.uniform1f(base, 0.0);

    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let pos_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, pos_buffer);
    let mut pos = Vec::new();
    for quad in 0..6u32 {
        let x = -0.45 + quad as f32 * 0.15;
        for (dx, dy) in [(0.0f32, 0.0f32), (0.12, 0.0), (0.12, 0.2), (0.0, 0.2)] {
            pos.extend_from_slice(&(x + dx).to_le_bytes());
            pos.extend_from_slice(&(dy - 0.1).to_le_bytes());
        }
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &pos);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(0);

    let mut index_bytes = Vec::new();
    for quad in 0..6u16 {
        let first = quad * 4;
        for index in [first, first + 1, first + 2, first, first + 2, first + 3] {
            index_bytes.extend_from_slice(&index.to_le_bytes());
        }
    }
    let index_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, index_buffer);
    ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &index_bytes);

    let elements = instances.div_ceil(divisor);
    let mut off = Vec::new();
    for element in 0..elements {
        let x = -0.4 + (element % 5) as f32 * 0.2;
        let y = -0.2 + (element / 5) as f32 * 0.4;
        off.extend_from_slice(&x.to_le_bytes());
        off.extend_from_slice(&y.to_le_bytes());
    }
    let off_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, off_buffer);
    ctx.buffer_data(constants::ARRAY_BUFFER, &off);
    ctx.vertex_attrib_pointer(1, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(1);
    ctx.vertex_attrib_divisor(1, divisor);
    (ctx, base)
}

/// Draws `instances` one at a time, rebinding `a_off` to each instance's element and
/// passing the instance id through `u_base` since a single-instance draw reports id 0.
pub(super) fn draw_instances_separately(
    ctx: &mut GlContext,
    base: i32,
    instances: u32,
    divisor: u32,
) {
    for instance in 0..instances {
        let offset = (instance / divisor) as usize * 8;
        ctx.vertex_attrib_pointer(1, 2, constants::FLOAT, false, 8, offset);
        ctx.uniform1f(base, instance as f32);
        ctx.draw_elements_instanced(constants::TRIANGLES, 36, constants::UNSIGNED_SHORT, 0, 1);
    }
}

#[test]
fn packs_deduped_instanced_draws_without_changing_pixels() {
    for divisor in [1u32, 2] {
        let (mut ctx, base) = dedup_instanced_mesh(10, divisor);
        ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        ctx.clear(constants::COLOR_BUFFER_BIT);
        ctx.last_vertex_batches = 0;
        ctx.draw_elements_instanced(constants::TRIANGLES, 36, constants::UNSIGNED_SHORT, 0, 10);
        assert_eq!(
            ctx.last_vertex_batches, 15,
            "divisor {divisor}: 240 unique vertices pack into 15 full batches"
        );
        let batched = ctx.read_pixels(0, 0, 64, 64);

        ctx.clear(constants::COLOR_BUFFER_BIT);
        draw_instances_separately(&mut ctx, base, 10, divisor);
        let reference = ctx.read_pixels(0, 0, 64, 64);

        assert_eq!(
            batched, reference,
            "divisor {divisor}: batched pixels differ"
        );
        let lit = batched
            .chunks_exact(4)
            .filter(|px| px[1] > 0 || px[2] > 0)
            .count();
        assert!(lit > 100, "divisor {divisor}: only {lit} lit pixels");
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }
}

#[test]
fn partial_deduped_instance_batch_matches_single_instances() {
    let (mut ctx, base) = dedup_instanced_mesh(5, 1);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.last_vertex_batches = 0;
    ctx.draw_elements_instanced(constants::TRIANGLES, 36, constants::UNSIGNED_SHORT, 0, 5);
    assert_eq!(
        ctx.last_vertex_batches, 8,
        "120 unique vertices pack into seven full batches and 8 lanes"
    );
    let batched = ctx.read_pixels(0, 0, 64, 64);

    ctx.clear(constants::COLOR_BUFFER_BIT);
    draw_instances_separately(&mut ctx, base, 5, 1);
    let reference = ctx.read_pixels(0, 0, 64, 64);
    assert_eq!(batched, reference, "partial final batch changed pixels");
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn indexed_draws_shade_each_unique_vertex_once() {
    let mut ctx = context(GlApi::WebGl1);
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
    );
    ctx.use_program(prog);

    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let vertex_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vertex_buffer);
    let mut vertices = Vec::new();
    for value in [-1.0f32, -1.0, 3.0, -1.0, -1.0, 3.0] {
        vertices.extend_from_slice(&value.to_le_bytes());
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &vertices);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(0);

    let mut index_bytes = Vec::new();
    for index in 0..96u16 {
        index_bytes.extend_from_slice(&(index % 3).to_le_bytes());
    }
    let index_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, index_buffer);
    ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &index_bytes);

    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.last_vertex_batches = 0;
    ctx.draw_elements(constants::TRIANGLES, 96, constants::UNSIGNED_SHORT, 0);
    assert_eq!(
        ctx.last_vertex_batches, 1,
        "three unique vertices need one batch"
    );
    let indexed_pixels = ctx.read_pixels(0, 0, 8, 8);
    assert!(indexed_pixels[(4 * 8 + 4) * 4] > 200);

    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.last_vertex_batches = 0;
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.last_vertex_batches, 1);
    assert_eq!(indexed_pixels, ctx.read_pixels(0, 0, 8, 8));
}

#[test]
fn indexed_torus_shades_unique_vertices_once() {
    let mut ctx = context(GlApi::WebGl1);
    let prog = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos,0.0,1.0);}",
        "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
    );
    ctx.use_program(prog);

    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let vertex_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vertex_buffer);
    let mut vertices = Vec::new();
    for index in 0..1089u32 {
        let x = (index % 33) as f32 / 16.0 - 1.0;
        let y = (index / 33) as f32 / 16.0 - 1.0;
        vertices.extend_from_slice(&x.to_le_bytes());
        vertices.extend_from_slice(&y.to_le_bytes());
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &vertices);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(0);

    let mut index_bytes = Vec::new();
    for index in 0..6144u32 {
        index_bytes.extend_from_slice(&((index % 1089) as u16).to_le_bytes());
    }
    let index_buffer = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, index_buffer);
    ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &index_bytes);

    ctx.last_vertex_batches = 0;
    ctx.draw_elements(constants::TRIANGLES, 6144, constants::UNSIGNED_SHORT, 0);
    assert_eq!(
        ctx.last_vertex_batches, 69,
        "1089 unique vertices in 16-lane batches"
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

#[test]
fn reuses_index_scratch_between_element_counts() {
    let mut ctx = context(GlApi::WebGl1);
    let prog = link(
            &mut ctx,
            "precision highp float;\nattribute vec2 a_pos;\nvoid main(){gl_Position=vec4(a_pos,0.0,1.0);}",
            "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
        );
    ctx.use_program(prog);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    let mut verts = Vec::new();
    // Upper-left triangle then lower-right triangle, split along the screen diagonal.
    for value in [
        -1.0f32, -1.0, 1.0, -1.0, -1.0, 1.0, 1.0, 1.0, -1.0, 1.0, 1.0, -1.0,
    ] {
        verts.extend_from_slice(&value.to_le_bytes());
    }
    ctx.buffer_data(constants::ARRAY_BUFFER, &verts);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(0);
    let mut index_bytes = Vec::new();
    for index in 0..6u16 {
        index_bytes.extend_from_slice(&index.to_le_bytes());
    }
    let ebo = ctx.create_buffer();
    ctx.bind_buffer(constants::ELEMENT_ARRAY_BUFFER, ebo);
    ctx.buffer_data(constants::ELEMENT_ARRAY_BUFFER, &index_bytes);

    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_elements(constants::TRIANGLES, 6, constants::UNSIGNED_SHORT, 0);
    let both = ctx.read_pixels(0, 0, 8, 8);

    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_elements(constants::TRIANGLES, 3, constants::UNSIGNED_SHORT, 0);
    let first_only = ctx.read_pixels(0, 0, 8, 8);

    let red_at = |pixels: &[u8], x: usize, y: usize| pixels[(y * 8 + x) * 4];
    assert!(red_at(&both, 1, 1) > 200 && red_at(&both, 6, 6) > 200);
    assert!(red_at(&first_only, 1, 1) > 200, "first triangle missing");
    assert_eq!(
        red_at(&first_only, 6, 6),
        0,
        "stale index drew the second triangle"
    );

    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_elements(constants::TRIANGLES, 6, constants::UNSIGNED_SHORT, 0);
    assert_eq!(
        both,
        ctx.read_pixels(0, 0, 8, 8),
        "scratch reuse changed the draw"
    );
}

#[test]
fn reuses_vertex_outputs_across_varying_counts() {
    const FEW_VS: &str = "precision highp float;\nattribute vec2 a_pos;\nvarying vec2 v0;\n\
            void main(){v0=a_pos;gl_Position=vec4(a_pos,0.0,1.0);}";
    const FEW_FS: &str = "precision mediump float;\nvarying vec2 v0;\n\
            void main(){gl_FragColor=vec4(0.0,0.0,1.0,1.0);}";
    const MANY_VS: &str = "precision highp float;\nattribute vec2 a_pos;\nvarying vec2 v0;\
            varying vec2 v1;varying vec2 v2;varying vec2 v3;\n\
            void main(){v0=a_pos;v1=a_pos;v2=a_pos;v3=a_pos;gl_Position=vec4(a_pos,0.0,1.0);}";
    const MANY_FS: &str = "precision mediump float;\nvarying vec2 v0;varying vec2 v1;\
            varying vec2 v2;varying vec2 v3;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}";

    let mut verts = Vec::new();
    for value in [-1.0f32, -1.0, 3.0, -1.0, -1.0, 3.0] {
        verts.extend_from_slice(&value.to_le_bytes());
    }

    let mut ctx = context(GlApi::WebGl1);
    let many = link(&mut ctx, MANY_VS, MANY_FS);
    let few = link(&mut ctx, FEW_VS, FEW_FS);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    ctx.buffer_data(constants::ARRAY_BUFFER, &verts);
    ctx.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    ctx.enable_vertex_attrib_array(0);

    ctx.use_program(many);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    ctx.use_program(few);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    let reused = ctx.read_pixels(0, 0, 8, 8);

    let mut fresh = context(GlApi::WebGl1);
    let fresh_few = link(&mut fresh, FEW_VS, FEW_FS);
    let fresh_vao = fresh.create_vertex_array();
    fresh.bind_vertex_array(fresh_vao);
    let fresh_vbo = fresh.create_buffer();
    fresh.bind_buffer(constants::ARRAY_BUFFER, fresh_vbo);
    fresh.buffer_data(constants::ARRAY_BUFFER, &verts);
    fresh.vertex_attrib_pointer(0, 2, constants::FLOAT, false, 8, 0);
    fresh.enable_vertex_attrib_array(0);
    fresh.use_program(fresh_few);
    fresh.clear_color(0.0, 0.0, 0.0, 1.0);
    fresh.clear(constants::COLOR_BUFFER_BIT);
    fresh.draw_arrays(constants::TRIANGLES, 0, 3);
    let expected = fresh.read_pixels(0, 0, 8, 8);

    assert_eq!(reused, expected, "stale varyings leaked between programs");
    assert_eq!(&reused[(4 * 8 + 4) * 4..][..4], &[0, 0, 255, 255]);
}

#[test]
fn capability_bits_match_enable_disable_semantics() {
    let mut ctx = context(GlApi::WebGl1);
    assert!(!ctx.is_enabled(constants::DEPTH_TEST));
    assert!(ctx.is_enabled(constants::DITHER));
    ctx.disable(constants::DITHER);
    assert!(!ctx.is_enabled(constants::DITHER));
    ctx.enable(constants::DEPTH_TEST);
    ctx.enable(constants::BLEND);
    assert!(ctx.is_enabled(constants::DEPTH_TEST));
    assert!(ctx.is_enabled(constants::BLEND));
    assert!(!ctx.is_enabled(constants::CULL_FACE));
    ctx.disable(constants::DEPTH_TEST);
    assert!(!ctx.is_enabled(constants::DEPTH_TEST));
    assert!(ctx.is_enabled(constants::BLEND));

    ctx.enable(0x1234);
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    ctx.disable(0x1234);
    assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
    assert!(!ctx.is_enabled(0x1234));
}

#[test]
fn is_enabled_unknown_cap_sets_invalid_enum() {
    let mut webgl1 = context(GlApi::WebGl1);
    assert!(!webgl1.is_enabled(0x1234));
    assert_eq!(webgl1.get_error(), constants::INVALID_ENUM);

    webgl1.enable(constants::RASTERIZER_DISCARD);
    assert_eq!(webgl1.get_error(), constants::INVALID_ENUM);
    assert!(!webgl1.is_enabled(constants::RASTERIZER_DISCARD));
    assert_eq!(webgl1.get_error(), constants::INVALID_ENUM);

    let mut webgl2 = context(GlApi::WebGl2);
    webgl2.enable(constants::RASTERIZER_DISCARD);
    assert_eq!(webgl2.get_error(), constants::NO_ERROR);
    assert!(webgl2.is_enabled(constants::RASTERIZER_DISCARD));
    assert_eq!(webgl2.get_error(), constants::NO_ERROR);
    webgl2.disable(constants::RASTERIZER_DISCARD);
    assert!(!webgl2.is_enabled(constants::RASTERIZER_DISCARD));
    assert_eq!(webgl2.get_error(), constants::NO_ERROR);
    assert!(!webgl2.is_enabled(0x1234));
    assert_eq!(webgl2.get_error(), constants::INVALID_ENUM);
}

#[test]
fn blits_between_default_and_framebuffers() {
    let mut ctx = context(GlApi::WebGl2);
    ctx.clear_color(0.25, 0.5, 0.75, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    let expected = [64u8, 128, 191, 255];

    let make_fbo = |ctx: &mut GlContext| -> u32 {
        let texture = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, texture);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            8,
            8,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            None,
        );
        let fbo = ctx.create_framebuffer();
        ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo);
        ctx.framebuffer_texture_2d(
            constants::FRAMEBUFFER,
            constants::COLOR_ATTACHMENT0,
            constants::TEXTURE_2D,
            texture,
            0,
        );
        fbo
    };
    let fbo_a = make_fbo(&mut ctx);
    let fbo_b = make_fbo(&mut ctx);

    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, 0);
    ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, fbo_a);
    ctx.blit_framebuffer(
        0,
        0,
        8,
        8,
        0,
        0,
        8,
        8,
        constants::COLOR_BUFFER_BIT,
        constants::NEAREST,
    );
    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, fbo_a);
    assert_eq!(&ctx.read_pixels(0, 0, 8, 8)[0..4], &expected);

    ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, 0);
    ctx.clear_color(0.0, 0.0, 0.0, 1.0);
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, fbo_a);
    ctx.blit_framebuffer(
        0,
        0,
        8,
        8,
        0,
        0,
        8,
        8,
        constants::COLOR_BUFFER_BIT,
        constants::NEAREST,
    );
    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, 0);
    assert_eq!(&ctx.read_pixels(0, 0, 8, 8)[0..4], &expected);

    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, fbo_a);
    ctx.bind_framebuffer(constants::DRAW_FRAMEBUFFER, fbo_b);
    ctx.blit_framebuffer(
        0,
        0,
        8,
        8,
        0,
        0,
        8,
        8,
        constants::COLOR_BUFFER_BIT,
        constants::NEAREST,
    );
    ctx.bind_framebuffer(constants::READ_FRAMEBUFFER, fbo_b);
    assert_eq!(&ctx.read_pixels(0, 0, 8, 8)[0..4], &expected);

    ctx.bind_framebuffer(constants::FRAMEBUFFER, fbo_a);
    ctx.blit_framebuffer(
        0,
        0,
        8,
        8,
        0,
        0,
        8,
        8,
        constants::COLOR_BUFFER_BIT,
        constants::NEAREST,
    );
    assert_eq!(
        ctx.get_error(),
        constants::INVALID_OPERATION,
        "identical read and draw color images are rejected"
    );
    assert_eq!(&ctx.read_pixels(0, 0, 8, 8)[0..4], &expected);
}

pub(super) fn uniform_gen(ctx: &GlContext, prog: u32) -> u64 {
    ctx.programs.get(&prog).expect("program").uniform_gen
}

#[test]
fn uniform_generation_only_bumps_on_real_changes() {
    let mut ctx = context(GlApi::WebGl1);
    let prog = link(&mut ctx, VS, FS);
    ctx.use_program(prog);
    let tint = ctx.get_uniform_location(prog, "u_tint");
    let start = uniform_gen(&ctx, prog);
    ctx.uniform4f(tint, 1.0, 0.0, 0.0, 1.0);
    let changed = uniform_gen(&ctx, prog);
    assert_ne!(changed, start);
    ctx.uniform4f(tint, 1.0, 0.0, 0.0, 1.0);
    assert_eq!(
        uniform_gen(&ctx, prog),
        changed,
        "an identical uniform write must not invalidate the draw cache"
    );
    ctx.uniform4f(tint, 0.0, 1.0, 0.0, 1.0);
    assert_ne!(uniform_gen(&ctx, prog), changed);
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

/// The vertex kernel is recognized at link time and folded into a plan on the first draw.
#[test]
fn link_program_caches_the_vertex_kernel() {
    let mut ctx = context(GlApi::WebGl1);
    let affine = link(
        &mut ctx,
        "precision highp float;\nattribute vec3 a_pos;\nuniform mat4 u_mvp;\n\
             varying vec2 v_uv;\n\
             void main(){v_uv=a_pos.xy;gl_Position=u_mvp*vec4(a_pos,1.0);}",
        "precision mediump float;\nvarying vec2 v_uv;\n\
             void main(){gl_FragColor=vec4(v_uv,0.0,1.0);}",
    );
    assert!(
        ctx.programs
            .get(&affine)
            .expect("program")
            .vs_fast
            .is_some(),
        "no vertex kernel"
    );
    ctx.use_program(affine);
    covering_triangle(&mut ctx);
    let mvp = ctx.get_uniform_location(affine, "u_mvp");
    ctx.uniform_matrix4fv(
        mvp,
        false,
        &[
            1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ],
    );
    ctx.clear(constants::COLOR_BUFFER_BIT);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    let key = (affine, uniform_gen(&ctx, affine), 0);
    assert_eq!(ctx.vs_plan.as_ref().map(|cache| cache.key), Some(key));

    // A uniform change re-folds the plan; an unchanged draw keeps it.
    ctx.uniform_matrix4fv(
        mvp,
        false,
        &[
            2.0, 0.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ],
    );
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    let next = (affine, uniform_gen(&ctx, affine), 0);
    assert_ne!(next, key);
    assert_eq!(ctx.vs_plan.as_ref().map(|cache| cache.key), Some(next));
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert_eq!(ctx.vs_plan.as_ref().map(|cache| cache.key), Some(next));

    // Negative control: an `exp` stage has no kernel, so no plan is ever cached for it.
    let bent = link(
        &mut ctx,
        "precision highp float;\nattribute vec2 a_pos;\n\
             void main(){gl_Position=vec4(a_pos.x,exp(a_pos.y),0.0,1.0);}",
        "precision mediump float;\nvoid main(){gl_FragColor=vec4(1.0,0.0,0.0,1.0);}",
    );
    assert!(ctx.programs.get(&bent).expect("program").vs_fast.is_none());
    ctx.use_program(bent);
    covering_triangle(&mut ctx);
    ctx.draw_arrays(constants::TRIANGLES, 0, 3);
    assert!(
        ctx.vs_plan.is_none(),
        "a stage with no kernel cached a plan"
    );
    assert_eq!(ctx.get_error(), constants::NO_ERROR);
}

/// ABBA throughput of the folded plan against the VM on the release torus scene.
#[test]
#[ignore = "timing harness: run with --release --ignored --nocapture"]
fn vertex_kernel_scene_throughput() {
    use std::time::Instant;

    const VS: &str = r#"precision highp float;
            attribute vec3 a_pos;
            attribute vec3 a_normal;
            uniform mat4 u_mvp;
            uniform mat3 u_normal_mat;
            varying vec3 v_world;
            varying vec3 v_normal;
            void main() {
                v_world = a_pos;
                v_normal = u_normal_mat * a_normal;
                gl_Position = u_mvp * vec4(a_pos, 1.0);
            }"#;
    const FS: &str = r#"precision mediump float;
            varying vec3 v_world;
            varying vec3 v_normal;
            uniform vec3 u_base;
            void main() {
                vec3 n = normalize(v_normal);
                float d = max(dot(n, normalize(vec3(0.0, 0.0, 4.5) - v_world)), 0.0);
                gl_FragColor = vec4(u_base * (0.12 + d), 1.0);
            }"#;
    let mut ctx = GlContext::new(ContextConfig {
        width: 96,
        height: 96,
        api: GlApi::WebGl1,
        depth: true,
        stencil: false,
        alpha: true,
        premultiplied_alpha: false,
        preserve_drawing_buffer: false,
        max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
    })
    .expect("context");
    let prog = link(&mut ctx, VS, FS);
    ctx.use_program(prog);
    let vao = ctx.create_vertex_array();
    ctx.bind_vertex_array(vao);
    let (major, minor) = (64u32, 64u32);
    // Six vertices per quad keeps the draw non-indexed, so the timing isolates the
    // vertex stage rather than the index path.
    let mut vertices = Vec::new();
    let push = |vertices: &mut Vec<u8>, i: u32, j: u32| {
        let u = i as f32 / major as f32 * std::f32::consts::TAU;
        let (sin_u, cos_u) = u.sin_cos();
        let v = j as f32 / minor as f32 * std::f32::consts::TAU;
        let (sin_v, cos_v) = v.sin_cos();
        let ring = 1.0 + 0.42 * cos_v;
        for value in [ring * cos_u, ring * sin_u, 0.42 * sin_v] {
            vertices.extend_from_slice(&value.to_le_bytes());
        }
        for value in [cos_v * cos_u, cos_v * sin_u, sin_v] {
            vertices.extend_from_slice(&value.to_le_bytes());
        }
    };
    for i in 0..major {
        for j in 0..minor {
            let (next_i, next_j) = ((i + 1) % major, (j + 1) % minor);
            for (a, b) in [(i, j), (next_i, j), (i, next_j)] {
                push(&mut vertices, a, b);
            }
            for (a, b) in [(next_i, j), (next_i, next_j), (i, next_j)] {
                push(&mut vertices, a, b);
            }
        }
    }
    let vbo = ctx.create_buffer();
    ctx.bind_buffer(constants::ARRAY_BUFFER, vbo);
    ctx.buffer_data(constants::ARRAY_BUFFER, &vertices);
    ctx.vertex_attrib_pointer(0, 3, constants::FLOAT, false, 24, 0);
    ctx.enable_vertex_attrib_array(0);
    ctx.vertex_attrib_pointer(1, 3, constants::FLOAT, false, 24, 12);
    ctx.enable_vertex_attrib_array(1);
    ctx.uniform_matrix4fv(
        ctx.get_uniform_location(prog, "u_mvp"),
        false,
        &[
            0.9, 0.1, 0.0, 0.0, -0.1, 0.9, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ],
    );
    ctx.uniform_matrix3fv(
        ctx.get_uniform_location(prog, "u_normal_mat"),
        false,
        &[0.9, 0.1, 0.0, -0.1, 0.9, 0.0, 0.0, 0.0, 1.0],
    );
    ctx.uniform3f(ctx.get_uniform_location(prog, "u_base"), 0.35, 0.45, 0.85);
    ctx.enable(constants::DEPTH_TEST);
    ctx.clear_color(0.04, 0.05, 0.08, 1.0);
    let count = (vertices.len() / 24) as i32;
    // A per-frame uniform write invalidates the static clip cache, so every frame really
    // shades the vertices and re-folds the plan, as an animated scene does.
    let base = ctx.get_uniform_location(prog, "u_base");
    let frame = move |ctx: &mut GlContext, tint: f32| {
        ctx.uniform3f(base, 0.35 * tint, 0.45, 0.85);
        ctx.clear(constants::COLOR_BUFFER_BIT | constants::DEPTH_BUFFER_BIT);
        ctx.draw_arrays(constants::TRIANGLES, 0, count);
    };
    // The fastest frame, so a busy host does not report its own contention as a result.
    let time = |ctx: &mut GlContext| {
        for index in 0..3 {
            frame(ctx, 1.0 + index as f32 * 0.01);
        }
        let mut best = f64::INFINITY;
        for index in 0..16 {
            let start = Instant::now();
            frame(ctx, 1.0 + index as f32 * 0.01);
            best = best.min(start.elapsed().as_secs_f64() * 1e3);
        }
        best
    };
    let kernel = ctx.programs.get_mut(&prog).expect("program").vs_fast.take();
    assert!(kernel.is_some(), "torus stage must match the kernel");
    let mut on = Vec::new();
    let mut off = Vec::new();
    for round in 0..2 {
        // A B B A: the outer rounds cancel any drift between the two arms.
        let arms = if round == 0 {
            [true, false, false, true]
        } else {
            [false, true, true, false]
        };
        for arm in arms {
            if let Some(program) = ctx.programs.get_mut(&prog) {
                program.vs_fast = if arm { kernel.clone() } else { None };
            }
            ctx.vs_plan = None;
            let ms = time(&mut ctx);
            assert_eq!(
                ctx.vs_plan.is_some(),
                arm,
                "the plan was not the arm under test"
            );
            if arm {
                on.push(ms)
            } else {
                off.push(ms)
            };
        }
    }
    let best = |values: &[f64]| values.iter().copied().fold(f64::INFINITY, f64::min);
    let (on, off) = (best(&on), best(&off));
    let (width, height) = ctx.dimensions();
    // A no-op draw would make the comparison meaningless, so prove the scene covers pixels.
    let covered = ctx
        .read_pixels(0, 0, width as i32, height as i32)
        .chunks_exact(4)
        .filter(|pixel| pixel[0] != 10 && pixel[1] != 12)
        .count();
    assert!(
        covered > 100,
        "the timed draw covered {covered} pixels, err {}",
        ctx.get_error()
    );
    assert!(on > 0.0 && off > 0.0, "timed draw was empty: {on} {off}");
    println!(
        "torus {major}x{minor}, {count} verts, {width}x{height}, {covered} covered: kernel \
             {on:.3} ms/frame vs vm {off:.3} ms/frame = {:.2}x",
        off / on
    );
}
