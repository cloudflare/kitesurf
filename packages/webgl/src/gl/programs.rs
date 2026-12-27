// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shader and program objects, linking, reflection, and uniform writes.

use super::prelude::*;

/// Which uniform setter family a `glUniform*` call belongs to, for type validation.
#[derive(Clone, Copy)]
enum UniformSetter {
    Float,
    Int,
    Uint,
    Matrix(GlType),
}

/// Writes the built-in `gl_DepthRange` uniform slots from a depth range.
fn write_depth_range_uniforms(program: &mut ProgramObject, near: f32, far: f32) {
    let offsets = {
        let Some(compiled) = program.compiled.as_ref() else {
            return;
        };
        let mut offsets = [(None, None); 3];
        for uniform in &compiled.uniforms {
            let index = match uniform.name.as_str() {
                "gl_DepthRange.near" => 0,
                "gl_DepthRange.far" => 1,
                "gl_DepthRange.diff" => 2,
                _ => continue,
            };
            offsets[index] = (uniform.vs_offset, uniform.fs_offset);
        }
        offsets
    };
    let values = [near, far, far - near];
    for (index, &(vs_offset, fs_offset)) in offsets.iter().enumerate() {
        if let Some(offset) = vs_offset {
            if let Some(slot) = program.vs_uniforms.get_mut(usize::from(offset)) {
                *slot = values[index];
            }
        }
        if let Some(offset) = fs_offset {
            if let Some(slot) = program.fs_uniforms.get_mut(usize::from(offset)) {
                *slot = values[index];
            }
        }
    }
}

impl GlContext {
    /// Shader-level extensions derived from the context's enabled extensions.
    pub(super) fn shader_extensions(&self) -> ShaderExtensions {
        let ext = &self.enabled_extensions;
        ShaderExtensions {
            oes_standard_derivatives: ext.oes_standard_derivatives,
            ext_frag_depth: ext.ext_frag_depth,
            ext_shader_texture_lod: ext.ext_shader_texture_lod,
            ext_draw_buffers: ext.webgl_draw_buffers,
        }
    }

    pub(super) fn stage_of(gl_stage: u32) -> Option<ShaderStage> {
        match gl_stage {
            constants::VERTEX_SHADER => Some(ShaderStage::Vertex),
            constants::FRAGMENT_SHADER => Some(ShaderStage::Fragment),
            _ => None,
        }
    }

    pub fn create_shader(&mut self, stage_gl: u32) -> u32 {
        if Self::stage_of(stage_gl).is_none() {
            self.set_error(constants::INVALID_ENUM);
            return 0;
        }
        if self.object_limit_reached() || !self.reserve_entry(size_of::<ShaderObject>()) {
            return 0;
        }
        let id = self.alloc_id();
        self.shaders.insert(
            id,
            ShaderObject {
                stage: stage_gl,
                source: PackedSource::Raw(Box::default()),
                compiled: false,
                log: String::new(),
                raw: None,
                deleted: false,
                attach_count: 0,
            },
        );
        id
    }

    /// Flags a shader for deletion; it is reaped now when no program still attaches it.
    pub fn delete_shader(&mut self, id: u32) {
        let Some(shader) = self.shaders.get(&id) else {
            return;
        };
        if shader.attach_count > 0 {
            if let Some(shader) = self.shaders.get_mut(&id) {
                shader.deleted = true;
            }
            return;
        }
        let removed = self.shaders.remove(&id).map_or(0, |s| shader_bytes(&s));
        self.adjust_memory(removed, 0);
    }

    /// Drops one attachment from `shader`, reaping it when it was already deleted.
    pub(super) fn release_attachment(&mut self, shader: u32) {
        let Some(entry) = self.shaders.get_mut(&shader) else {
            return;
        };
        entry.attach_count = entry.attach_count.saturating_sub(1);
        if entry.attach_count > 0 || !entry.deleted {
            return;
        }
        let removed = self.shaders.remove(&shader).map_or(0, |s| shader_bytes(&s));
        self.adjust_memory(removed, 0);
    }

    pub fn shader_source(&mut self, id: u32, src: &str) {
        if src.len() > MAX_SHADER_SOURCE_BYTES {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let old = match self.shaders.get(&id) {
            Some(shader) => shader.source.heap_bytes(),
            None => {
                self.set_error(constants::INVALID_VALUE);
                return;
            }
        };
        let packed = PackedSource::pack(src);
        let new = packed.heap_bytes();
        let used = self.memory_used_bytes();
        if used.saturating_sub(old).saturating_add(new) > self.max_memory_bytes {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        if let Some(shader) = self.shaders.get_mut(&id) {
            shader.source = packed;
        }
        self.adjust_memory(old, new);
    }

    /// Returns the source text this shader was given, unpacked byte for byte.
    pub fn get_shader_source(&self, id: u32) -> Option<String> {
        self.shaders.get(&id).map(|shader| shader.source.unpack())
    }

    #[inline(never)]
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub fn compile_shader(&mut self, id: u32) -> bool {
        let Some(shader) = self.shaders.get(&id) else {
            self.set_error(constants::INVALID_VALUE);
            return false;
        };
        let old = shader_bytes(shader);
        let source_bytes = shader.source.heap_bytes();
        let source = shader.source.unpack();
        let api = self.api;
        let supported = self.shader_extensions();
        let stage = Self::stage_of(shader.stage);
        let compiled =
            stage.map(|stage| glsl::compile_stage_with_extensions(&source, stage, api, supported));

        let mut log = String::new();
        let mut raw = None;
        let mut ok = false;
        match compiled {
            None => log = "invalid shader stage".to_string(),
            Some(Ok(shader_ir)) => {
                raw = Some(Box::new(shader_ir));
                ok = true;
            }
            Some(Err(message)) => log = truncate_info_log(message),
        }
        // Admit the packed source, the retained log and the raw IR together, before storing it.
        let raw_bytes = raw.as_deref().map_or(0, raw_shader_bytes);
        let projected = size_of::<ShaderObject>()
            .saturating_add(source_bytes)
            .saturating_add(log.len())
            .saturating_add(raw_bytes);
        if self
            .memory_used_bytes()
            .saturating_sub(old)
            .saturating_add(projected)
            > self.max_memory_bytes
        {
            // Refuse the compile and drop the unpriced log so the counter never passes the cap.
            self.set_error(constants::OUT_OF_MEMORY);
            let refused_ir = raw.is_some();
            raw = None;
            ok = false;
            log = String::new();
            // Keep the reason only for a refused IR, and only when the reason itself fits.
            let short = size_of::<ShaderObject>()
                .saturating_add(source_bytes)
                .saturating_add(SHADER_OOM_LOG.len());
            if refused_ir
                && self
                    .memory_used_bytes()
                    .saturating_sub(old)
                    .saturating_add(short)
                    <= self.max_memory_bytes
            {
                log = SHADER_OOM_LOG.to_string();
            }
        }
        if let Some(shader) = self.shaders.get_mut(&id) {
            shader.compiled = ok;
            shader.raw = raw;
            shader.log = log;
        }
        let new = self.shaders.get(&id).map_or(0, shader_bytes);
        self.adjust_memory(old, new);
        ok
    }

    pub fn get_shader_info_log(&self, id: u32) -> &str {
        self.shaders.get(&id).map_or("", |s| s.log.as_str())
    }

    pub fn get_shader_compiled(&self, id: u32) -> bool {
        self.shaders.get(&id).is_some_and(|s| s.compiled)
    }

    /// `glGetShaderParameter`: SHADER_TYPE, COMPILE_STATUS, and DELETE_STATUS.
    pub fn get_shader_parameter(&self, id: u32, pname: u32) -> Option<i32> {
        let shader = self.shaders.get(&id)?;
        match pname {
            constants::SHADER_TYPE => Some(shader.stage as i32),
            constants::COMPILE_STATUS => Some(i32::from(shader.compiled)),
            constants::DELETE_STATUS => Some(i32::from(shader.deleted)),
            _ => None,
        }
    }

    pub fn create_program(&mut self) -> u32 {
        if self.object_limit_reached() || !self.reserve_entry(program_object_bytes()) {
            return 0;
        }
        let id = self.alloc_id();
        self.programs.insert(id, Box::new(ProgramObject::new()));
        id
    }

    /// A deleted program stays installed while it is current, so draws and uniforms still work.
    #[inline(never)]
    pub fn delete_program(&mut self, id: u32) {
        self.clip_cache.clear();
        if self.current_program == Some(id) {
            if let Some(program) = self.programs.get_mut(&id) {
                program.deleted = true;
            }
            return;
        }
        self.reap_program(id);
    }

    /// Drops one program that is not current, releasing its bytes and its shader references.
    pub(super) fn reap_program(&mut self, id: u32) {
        let Some(program) = self.programs.remove(&id) else {
            return;
        };
        let removed = program_bytes(&program);
        let attached = program.attached;
        self.adjust_memory(removed, 0);
        if self.current_program == Some(id) {
            self.current_program = None;
        }
        if self.last_vs_draw.0 == id {
            self.last_vs_draw = (0, 0);
            self.last_vs_gen = (0, 0);
        }
        // Deleting the last program that attaches a deleted shader reaps that shader.
        for shader in attached {
            self.release_attachment(shader);
        }
    }

    pub fn attach_shader(&mut self, prog: u32, shader: u32) {
        if !self.shaders.contains_key(&shader) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        match self.programs.get_mut(&prog) {
            Some(program) => {
                if !program.attached.contains(&shader) {
                    program.attached.push(shader);
                    self.memory_bytes = self.memory_bytes.saturating_add(size_of::<u32>());
                    if let Some(entry) = self.shaders.get_mut(&shader) {
                        entry.attach_count = entry.attach_count.saturating_add(1);
                    }
                }
            }
            None => self.set_error(constants::INVALID_VALUE),
        }
    }

    pub fn detach_shader(&mut self, prog: u32, shader: u32) {
        match self.programs.get_mut(&prog) {
            Some(program) => {
                let before = program.attached.len();
                program.attached.retain(|s| *s != shader);
                let dropped = before - program.attached.len();
                if dropped == 0 {
                    return;
                }
                self.memory_bytes = self.memory_bytes.saturating_sub(dropped * size_of::<u32>());
                self.release_attachment(shader);
            }
            None => self.set_error(constants::INVALID_VALUE),
        }
    }

    pub fn bind_attrib_location(&mut self, prog: u32, index: u32, name: &str) {
        if name.starts_with("gl_") || name.starts_with("webgl_") || name.starts_with("_webgl_") {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let max_name = if self.api == GlApi::WebGl2 {
            MAX_PROGRAM_IDENTIFIER_BYTES_GL2
        } else {
            MAX_PROGRAM_IDENTIFIER_BYTES
        };
        if index as usize >= MAX_VERTEX_ATTRIBS || name.len() > max_name {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        match self.programs.get(&prog) {
            Some(program) => {
                let before = program
                    .bound_attribs
                    .iter()
                    .filter(|(n, _)| n == name)
                    .map(|(n, _)| n.len() + size_of::<u32>())
                    .sum::<usize>();
                let after = name.len() + size_of::<u32>();
                // Price the replacement before mutating, so a refused bind keeps the counter.
                if self
                    .memory_bytes
                    .saturating_sub(before)
                    .saturating_add(after)
                    > self.max_memory_bytes
                {
                    self.set_error(constants::OUT_OF_MEMORY);
                    return;
                }
                if let Some(program) = self.programs.get_mut(&prog) {
                    program.bound_attribs.retain(|(n, _)| n != name);
                    program.bound_attribs.push((name.to_string(), index));
                }
                self.adjust_memory(before, after);
            }
            None => self.set_error(constants::INVALID_VALUE),
        }
    }

    pub(super) fn fail_link(&mut self, prog: u32, message: String) -> bool {
        let message = truncate_info_log(message);
        let old = self
            .programs
            .get(&prog)
            .map_or(0, |program| program_bytes(program));
        if let Some(program) = self.programs.get_mut(&prog) {
            program.linked = false;
            program.compiled = None;
            program.fast_kernel = None;
            program.vs_fast = None;
            program.vs_uniform_mask = Box::new([]);
            program.vs_reads_uniform_block = false;
            program.ubo_sync_generation = 0;
            program.fs_branch_slots = Box::new([]);
            program.fs_spec_source = None;
            program.fs_spec_cache.clear();
            program.tf_layout = None;
            program.log = String::new();
        }
        // Price the log against the failure state: a message that does not fit is dropped.
        let base = self
            .programs
            .get(&prog)
            .map_or(0, |program| program_bytes(program));
        let fits = self
            .memory_used_bytes()
            .saturating_sub(old)
            .saturating_add(base)
            .saturating_add(message.len())
            <= self.max_memory_bytes;
        if let Some(program) = self.programs.get_mut(&prog) {
            program.log = if fits { message } else { String::new() };
        }
        let new = self
            .programs
            .get(&prog)
            .map_or(0, |program| program_bytes(program));
        self.adjust_memory(old, new);
        false
    }

    #[inline(never)]
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub fn link_program(&mut self, prog: u32) -> bool {
        let Some(program) = self.programs.get(&prog) else {
            self.set_error(constants::INVALID_VALUE);
            return false;
        };
        if self.program_in_active_tf(prog) {
            self.set_error(constants::INVALID_OPERATION);
            return false;
        }
        let attached = program.attached.clone();
        let bound = program.bound_attribs.clone();
        let tf_varyings = program.pending_tf_varyings.clone();
        let tf_mode =
            TfBufferMode::from_gl(program.pending_tf_mode).unwrap_or(TfBufferMode::Interleaved);
        let api = self.api;
        let supported = self.shader_extensions();
        // Linking consumes the raw IR, so a linked program never keeps a second copy of it.
        let shader_bytes_before = self.attached_shader_bytes(&attached);
        let (vs, fs, over_budget) = take_stage_raws(
            &mut self.shaders,
            &attached,
            api,
            supported,
            self.memory_bytes,
            self.max_memory_bytes,
        );
        // The taken IR is gone even when the link fails, so reprice the shaders before returning.
        let shader_bytes_after = self.attached_shader_bytes(&attached);
        self.adjust_memory(shader_bytes_before, shader_bytes_after);
        if over_budget {
            self.set_error(constants::OUT_OF_MEMORY);
            return self.fail_link(prog, PROGRAM_OOM_LOG.to_string());
        }
        let (Some(vs), Some(fs)) = (vs, fs) else {
            return self.fail_link(
                prog,
                "program needs one compiled vertex and one compiled fragment shader".to_string(),
            );
        };
        let stages = match build_linked_stages(vs, fs, &bound, &tf_varyings, tf_mode) {
            Ok(stages) => stages,
            Err(message) => return self.fail_link(prog, message),
        };
        match build_and_commit_program(
            &mut self.programs,
            prog,
            attached,
            bound,
            stages,
            self.memory_bytes,
            self.max_memory_bytes,
        ) {
            Ok((old_total, actual)) => {
                self.adjust_memory(old_total, actual);
                if let Some(program) = self.programs.get_mut(&prog) {
                    write_depth_range_uniforms(program, self.depth_range[0], self.depth_range[1]);
                }
                self.program_link_gen = self.program_link_gen.wrapping_add(1).max(1);
                self.clip_cache.clear();
                true
            }
            Err(message) => {
                self.set_error(constants::OUT_OF_MEMORY);
                self.fail_link(prog, message)
            }
        }
    }

    /// Retained bytes of the shaders in one attachment list, for re-pricing after a link.
    pub(super) fn attached_shader_bytes(&self, attached: &[u32]) -> usize {
        attached
            .iter()
            .filter_map(|id| self.shaders.get(id))
            .map(shader_bytes)
            .sum()
    }

    pub fn get_program_info_log(&self, prog: u32) -> &str {
        self.programs.get(&prog).map_or("", |p| p.log.as_str())
    }

    pub fn get_program_linked(&self, prog: u32) -> bool {
        self.programs.get(&prog).is_some_and(|p| p.linked)
    }

    /// Every program id whose program is currently linked, in ascending order.
    pub fn linked_program_ids(&self) -> Vec<u32> {
        let mut ids: Vec<u32> = self
            .programs
            .iter()
            .filter(|(_, program)| program.linked)
            .map(|(&id, _)| id)
            .collect();
        ids.sort_unstable();
        ids
    }

    /// Deterministic digest of the linked fragment program, for WASM cache keys.
    pub fn program_digest(&self, prog: u32) -> Option<[u8; 32]> {
        let compiled = self.programs.get(&prog)?.compiled.as_ref()?;
        Some(crate::shader::gale::program_digest(compiled))
    }

    /// Emits the linked fragment program as a standalone WASM module.
    pub fn emit_program_wasm(&self, prog: u32) -> Option<crate::shader::gale::EmittedShaderModule> {
        let program = self.programs.get(&prog)?;
        let compiled = program.compiled.as_ref()?;
        if let Some(tape) = program.fast_kernel.as_deref().and_then(|k| k.micro_tape()) {
            return crate::shader::wasm_emit::emit_tape_wasm(compiled, tape);
        }
        crate::shader::gale::emit_frag_wasm(compiled)
    }

    /// Installs a compiled WASM fragment kernel on a linked program.
    pub fn attach_compiled_fs(
        &mut self,
        prog: u32,
        shader: crate::shader::gale::CompiledFragShader,
    ) -> bool {
        let Some(program) = self.programs.get_mut(&prog) else {
            return false;
        };
        if !program.linked || program.compiled.is_none() {
            return false;
        }
        program.fast_kernel = Some(Box::new(NativeFragKernel::CompiledWasm(shader)));
        program.fs_branch_slots = Box::new([]);
        program.fs_spec_cache.clear();
        true
    }

    /// Emits the specialized fragment variants recognized as WASM modules.
    pub fn emit_spec_variants(&self, prog: u32) -> Vec<crate::shader::gale::EmittedShaderModule> {
        let Some(program) = self.programs.get(&prog) else {
            return Vec::new();
        };
        program
            .fs_spec_cache
            .iter()
            .filter_map(|variant| {
                let kernel = variant.fast_kernel.as_deref()?;
                let tape = kernel.micro_tape()?;
                crate::shader::wasm_emit::emit_tape_wasm(&variant.program, tape)
            })
            .collect()
    }

    /// Digests of the specialized fragment variants, in cache order.
    pub fn spec_variant_digests(&self, prog: u32) -> Vec<[u8; 32]> {
        let Some(program) = self.programs.get(&prog) else {
            return Vec::new();
        };
        program
            .fs_spec_cache
            .iter()
            .map(|variant| crate::shader::gale::program_digest(&variant.program))
            .collect()
    }

    /// Installs a compiled WASM kernel on the specialized variant matching `digest`.
    pub fn attach_compiled_fs_variant(
        &mut self,
        prog: u32,
        digest: [u8; 32],
        shader: crate::shader::gale::CompiledFragShader,
    ) -> bool {
        let Some(program) = self.programs.get_mut(&prog) else {
            return false;
        };
        if !program.linked {
            return false;
        }
        let Some(variant) = program.fs_spec_cache.iter_mut().find(|variant| {
            crate::shader::gale::program_digest(&variant.program) == digest
                && !matches!(
                    variant.fast_kernel.as_deref(),
                    Some(NativeFragKernel::CompiledWasm(_))
                )
        }) else {
            return false;
        };
        variant.fast_kernel = Some(Box::new(NativeFragKernel::CompiledWasm(shader)));
        true
    }

    /// `glGetProgramParameter`: status flags, attached shader count, and active counts.
    pub fn get_program_parameter(&self, prog: u32, pname: u32) -> Option<i32> {
        let program = self.programs.get(&prog)?;
        match pname {
            constants::LINK_STATUS | constants::VALIDATE_STATUS => Some(i32::from(program.linked)),
            constants::DELETE_STATUS => Some(i32::from(program.deleted)),
            constants::ATTACHED_SHADERS => Some(program.attached.len() as i32),
            constants::ACTIVE_UNIFORMS => Some(self.active_uniforms(prog).len() as i32),
            constants::ACTIVE_UNIFORM_BLOCKS => Some(program.block_data_sizes.len() as i32),
            constants::ACTIVE_ATTRIBUTES => Some(self.get_active_attribs(prog).len() as i32),
            constants::TRANSFORM_FEEDBACK_VARYINGS => Some(
                program
                    .tf_layout
                    .as_ref()
                    .map_or(0, |layout| layout.varyings.len() as i32),
            ),
            constants::TRANSFORM_FEEDBACK_BUFFER_MODE => Some(
                program
                    .tf_layout
                    .as_ref()
                    .map_or(program.pending_tf_mode, |layout| layout.mode.gl_enum())
                    as i32,
            ),
            _ => None,
        }
    }

    pub fn use_program(&mut self, prog: u32) {
        if self.tf_capture_active() {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let previous = self.current_program;
        if prog == 0 {
            self.current_program = None;
            if let Some(old) = previous {
                self.reap_if_deleted(old);
            }
            return;
        }
        match self.programs.get(&prog) {
            // A deleted program stays usable while it is current, but no longer accepts a bind.
            Some(program) if program.deleted && previous != Some(prog) => {
                self.set_error(constants::INVALID_OPERATION);
            }
            Some(program) if program.linked => {
                self.current_program = Some(prog);
                self.sync_builtin_uniforms();
                if let Some(old) = previous.filter(|old| *old != prog) {
                    self.reap_if_deleted(old);
                }
            }
            Some(_) => self.set_error(constants::INVALID_OPERATION),
            None => self.set_error(constants::INVALID_OPERATION),
        }
    }

    /// Refreshes built-in uniforms that depend on pipeline state on the current program.
    pub(super) fn sync_builtin_uniforms(&mut self) {
        let [near, far] = self.depth_range;
        let Some(pid) = self.current_program else {
            return;
        };
        if let Some(program) = self.programs.get_mut(&pid) {
            write_depth_range_uniforms(program, near, far);
        }
    }

    /// Reaps a program that was deleted while current, now that the binding moved off it.
    pub(super) fn reap_if_deleted(&mut self, id: u32) {
        if self
            .programs
            .get(&id)
            .is_some_and(|program| program.deleted)
        {
            self.reap_program(id);
        }
    }

    pub fn get_attrib_location(&self, prog: u32, name: &str) -> i32 {
        let Some(compiled) = self.programs.get(&prog).and_then(|p| p.compiled.as_ref()) else {
            return -1;
        };
        compiled
            .attributes
            .iter()
            .find(|a| !a.builtin && a.name == name)
            .map_or(-1, |a| a.location as i32)
    }

    pub fn get_uniform_location(&self, prog: u32, name: &str) -> i32 {
        let Some(program) = self.programs.get(&prog) else {
            return -1;
        };
        program.slab.location(name)
    }

    pub fn get_uniform_block_index(&self, prog: u32, name: &str) -> u32 {
        let Some(program) = self.programs.get(&prog) else {
            return constants::INVALID_INDEX;
        };
        program.slab.block_index(name)
    }

    pub fn uniform_block_binding(&mut self, prog: u32, block_index: u32, binding_point: u32) {
        if binding_point as usize >= MAX_UBO_BINDINGS {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some(program) = self.programs.get_mut(&prog) else {
            self.set_error(constants::INVALID_VALUE);
            return;
        };
        match program.block_bindings.get_mut(block_index as usize) {
            Some(slot) => {
                *slot = binding_point;
                self.bump_ubo_generation();
            }
            None => self.set_error(constants::INVALID_VALUE),
        }
    }

    pub fn get_active_attribs(&self, prog: u32) -> Vec<(String, u32, u32)> {
        let Some(compiled) = self.programs.get(&prog).and_then(|p| p.compiled.as_ref()) else {
            return Vec::new();
        };
        compiled
            .attributes
            .iter()
            .map(|a| (a.name.clone(), 1, a.ty.gl_enum()))
            .collect()
    }

    pub fn active_uniforms(&self, prog: u32) -> Vec<(String, u32, u32)> {
        let Some(compiled) = self.programs.get(&prog).and_then(|p| p.compiled.as_ref()) else {
            return Vec::new();
        };
        compiled
            .uniforms
            .iter()
            .map(|u| {
                // WebGL reports every array, including a length-1 one, as `name[0]`.
                let name = if u.is_array || u.array_len > 1 {
                    format!("{}[0]", u.name)
                } else {
                    u.name.clone()
                };
                (name, u.array_len.max(1), u.ty.gl_enum())
            })
            .collect()
    }

    /// `glGetActiveUniformBlockName`: the name of block `index`, or `None` on an error.
    pub fn get_active_uniform_block_name(&mut self, prog: u32, index: u32) -> Option<String> {
        let Some(program) = self.programs.get(&prog) else {
            self.set_error(constants::INVALID_VALUE);
            return None;
        };
        if !program.linked {
            self.set_error(constants::INVALID_OPERATION);
            return None;
        }
        let name = program.slab.block_name(index).map(str::to_string);
        if name.is_none() {
            self.set_error(constants::INVALID_VALUE);
        }
        name
    }

    /// `glGetUniformIndices`: indices of active uniforms named by `names`, or `INVALID_INDEX`.
    pub fn get_uniform_indices(&mut self, prog: u32, names: &[String]) -> Option<Vec<u32>> {
        let Some(program) = self.programs.get(&prog) else {
            self.set_error(constants::INVALID_VALUE);
            return None;
        };
        if !program.linked {
            self.set_error(constants::INVALID_OPERATION);
            return None;
        }
        let Some(compiled) = program.compiled.as_ref() else {
            self.set_error(constants::INVALID_OPERATION);
            return None;
        };
        let mut indices = Vec::with_capacity(names.len());
        for name in names {
            let target = name.as_str();
            let base = target.strip_suffix("[0]");
            let found = compiled.uniforms.iter().position(|uniform| {
                uniform.name == target
                    || base.is_some_and(|base| {
                        uniform.name == base && (uniform.array_len > 1 || uniform.is_array)
                    })
            });
            indices.push(found.map_or(constants::INVALID_INDEX, |index| index as u32));
        }
        Some(indices)
    }

    /// `glGetActiveUniformBlockParameter`: reflection state of active block `block_index`.
    pub fn get_active_uniform_block_parameter(
        &mut self,
        prog: u32,
        block_index: u32,
        pname: u32,
    ) -> Option<ParameterValue> {
        let Some(program) = self.programs.get(&prog) else {
            self.set_error(constants::INVALID_VALUE);
            return None;
        };
        if !program.linked {
            self.set_error(constants::INVALID_OPERATION);
            return None;
        }
        let Some(compiled) = program.compiled.as_ref() else {
            self.set_error(constants::INVALID_OPERATION);
            return None;
        };
        let blocks = link::uniform_blocks(&compiled.uniforms);
        let Some(block) = blocks.get(block_index as usize) else {
            self.set_error(constants::INVALID_VALUE);
            return None;
        };
        let binding = program
            .block_bindings
            .get(block_index as usize)
            .copied()
            .unwrap_or(0);
        let value = match pname {
            constants::UNIFORM_BLOCK_BINDING => ParameterValue::Int(if binding == u32::MAX {
                0
            } else {
                binding as i32
            }),
            constants::UNIFORM_BLOCK_DATA_SIZE => ParameterValue::Int(block.data_size as i32),
            constants::UNIFORM_BLOCK_ACTIVE_UNIFORMS => {
                ParameterValue::Int(block.active_uniform_indices.len() as i32)
            }
            constants::UNIFORM_BLOCK_ACTIVE_UNIFORM_INDICES => {
                ParameterValue::Uints(block.active_uniform_indices.clone())
            }
            constants::UNIFORM_BLOCK_REFERENCED_BY_VERTEX_SHADER => {
                ParameterValue::Bool(block.vs_base.is_some())
            }
            constants::UNIFORM_BLOCK_REFERENCED_BY_FRAGMENT_SHADER => {
                ParameterValue::Bool(block.fs_base.is_some())
            }
            _ => {
                self.set_error(constants::INVALID_ENUM);
                return None;
            }
        };
        Some(value)
    }

    /// `glGetActiveUniforms`: one property per uniform index for a linked program.
    pub fn get_active_uniforms(
        &mut self,
        prog: u32,
        indices: &[u32],
        pname: u32,
    ) -> Option<Vec<i32>> {
        let Some(program) = self.programs.get(&prog) else {
            self.set_error(constants::INVALID_VALUE);
            return None;
        };
        if !program.linked {
            self.set_error(constants::INVALID_OPERATION);
            return None;
        }
        let Some(compiled) = program.compiled.as_ref() else {
            self.set_error(constants::INVALID_OPERATION);
            return None;
        };
        if indices
            .iter()
            .any(|&index| index as usize >= compiled.uniforms.len())
        {
            self.set_error(constants::INVALID_VALUE);
            return None;
        }
        let pname_valid = matches!(
            pname,
            constants::UNIFORM_TYPE
                | constants::UNIFORM_SIZE
                | constants::UNIFORM_BLOCK_INDEX
                | constants::UNIFORM_OFFSET
                | constants::UNIFORM_ARRAY_STRIDE
                | constants::UNIFORM_MATRIX_STRIDE
                | constants::UNIFORM_IS_ROW_MAJOR
        );
        if !pname_valid {
            self.set_error(constants::INVALID_ENUM);
            return None;
        }
        let blocks = link::uniform_blocks(&compiled.uniforms);
        let mut values = Vec::with_capacity(indices.len());
        for &index in indices {
            let uniform = &compiled.uniforms[index as usize];
            let block = uniform
                .block_name
                .as_deref()
                .and_then(|name| blocks.iter().position(|block| block.name == name));
            let offset_in_block = block.and_then(|block_index| {
                let block = &blocks[block_index];
                if let Some(stage_offset) = uniform.vs_offset {
                    block
                        .vs_base
                        .map(|base| u32::from(stage_offset).saturating_sub(u32::from(base)) * 4)
                } else {
                    uniform.fs_offset.and_then(|stage_offset| {
                        block
                            .fs_base
                            .map(|base| u32::from(stage_offset).saturating_sub(u32::from(base)) * 4)
                    })
                }
            });
            let value = match pname {
                constants::UNIFORM_TYPE => uniform.ty.gl_enum() as i32,
                constants::UNIFORM_SIZE => uniform.array_len.max(1) as i32,
                constants::UNIFORM_BLOCK_INDEX => block.map_or(-1, |index| index as i32),
                constants::UNIFORM_OFFSET => offset_in_block.map_or(-1, |offset| offset as i32),
                constants::UNIFORM_ARRAY_STRIDE => {
                    if block.is_some() {
                        i32::from(uniform.array_stride) * 4
                    } else {
                        -1
                    }
                }
                constants::UNIFORM_MATRIX_STRIDE => {
                    if block.is_some() {
                        uniform.matrix_stride as i32
                    } else {
                        -1
                    }
                }
                constants::UNIFORM_IS_ROW_MAJOR => i32::from(uniform.is_row_major),
                _ => return None,
            };
            values.push(value);
        }
        Some(values)
    }

    /// `glGetFragDataLocation`: location of fragment output `name`, or `-1` when inactive.
    pub fn get_frag_data_location(&mut self, prog: u32, name: &str) -> i32 {
        if name.starts_with("gl_") {
            return -1;
        }
        let Some(compiled) = self
            .programs
            .get(&prog)
            .and_then(|program| program.compiled.as_ref())
        else {
            return -1;
        };
        let outputs = &compiled.fs.reflection.color_outputs;
        if let Some(output) = outputs.iter().find(|output| output.name == name) {
            return output.location as i32;
        }
        let Some((base, index)) = name
            .strip_suffix(']')
            .and_then(|rest| rest.rsplit_once('['))
        else {
            return -1;
        };
        let Ok(index) = index.parse::<u32>() else {
            return -1;
        };
        outputs
            .iter()
            .find(|output| output.is_array && output.name == base && index < output.array_len)
            .map_or(-1, |output| (output.location + index) as i32)
    }

    /// `glGetVertexAttrib*`: one property of attribute `index` in the bound vertex array.
    pub fn get_vertex_attrib(&mut self, index: u32, pname: u32) -> Option<ParameterValue> {
        if index as usize >= MAX_VERTEX_ATTRIBS {
            self.set_error(constants::INVALID_VALUE);
            return None;
        }
        let attrib = self
            .vaos
            .get(&self.bound_vao)
            .map_or(VertexAttrib::default(), |vao| vao.attribs[index as usize]);
        Some(match pname {
            constants::VERTEX_ATTRIB_ARRAY_ENABLED => ParameterValue::Bool(attrib.enabled),
            constants::VERTEX_ATTRIB_ARRAY_SIZE => ParameterValue::Int(attrib.size),
            constants::VERTEX_ATTRIB_ARRAY_STRIDE => ParameterValue::Int(attrib.stride),
            constants::VERTEX_ATTRIB_ARRAY_TYPE => ParameterValue::Int(attrib.ty as i32),
            constants::VERTEX_ATTRIB_ARRAY_NORMALIZED => ParameterValue::Bool(attrib.normalized),
            constants::VERTEX_ATTRIB_ARRAY_INTEGER if self.api == GlApi::WebGl2 => {
                ParameterValue::Bool(attrib.integer)
            }
            constants::VERTEX_ATTRIB_ARRAY_DIVISOR
                if self.api == GlApi::WebGl2 || self.enabled_extensions.angle_instanced_arrays =>
            {
                ParameterValue::Int(attrib.divisor as i32)
            }
            constants::VERTEX_ATTRIB_ARRAY_BUFFER_BINDING => {
                ParameterValue::Int(attrib.buffer as i32)
            }
            constants::CURRENT_VERTEX_ATTRIB => {
                let raw = self.generic_attribs[index as usize];
                let values = match self.generic_classes[index as usize] {
                    AttribClass::Float => raw,
                    AttribClass::SignedInt => raw.map(|v| v.to_bits() as i32 as f32),
                    AttribClass::UnsignedInt => raw.map(|v| v.to_bits() as f32),
                };
                ParameterValue::Floats(values.to_vec())
            }
            _ => {
                self.set_error(constants::INVALID_ENUM);
                return None;
            }
        })
    }

    /// `glGetVertexAttribOffset`: the byte offset of attribute `index`'s data, or `0`.
    pub fn get_vertex_attrib_offset(&mut self, index: u32, pname: u32) -> u32 {
        if index as usize >= MAX_VERTEX_ATTRIBS {
            self.set_error(constants::INVALID_VALUE);
            return 0;
        }
        if pname != constants::VERTEX_ATTRIB_ARRAY_POINTER {
            self.set_error(constants::INVALID_ENUM);
            return 0;
        }
        self.vaos
            .get(&self.bound_vao)
            .map_or(0, |vao| vao.attribs[index as usize].offset as u32)
    }

    /// `glGetUniform*`: the current value of one linked uniform location.
    pub fn get_uniform(&self, prog: u32, location: i32) -> Option<ParameterValue> {
        if location < 0 {
            return None;
        }
        let program = self.programs.get(&prog)?;
        let entry = program.locations.get(location as usize)?;
        if entry.is_sampler {
            // A sampler in both stages keeps one unit per stage; either reports the same.
            let unit = entry
                .fs_sampler_slot
                .and_then(|slot| program.fs_sampler_units.get(slot as usize).copied())
                .or_else(|| {
                    entry
                        .vs_sampler_slot
                        .and_then(|slot| program.vs_sampler_units.get(slot as usize).copied())
                })
                .unwrap_or(0);
            return Some(ParameterValue::Int(unit as i32));
        }
        let (offset, source) = match (entry.fs_offset, entry.vs_offset) {
            (Some(offset), _) => (offset as usize, &program.fs_uniforms),
            (None, Some(offset)) => (offset as usize, &program.vs_uniforms),
            (None, None) => return None,
        };
        let count = entry.ty.scalar_count();
        let values = source.get(offset..offset.checked_add(count)?)?;
        if entry.is_bool {
            return Some(if count == 1 {
                ParameterValue::Bool(values[0] != 0.0)
            } else {
                ParameterValue::BoolArray(values.iter().map(|&value| value != 0.0).collect())
            });
        }
        if matches!(
            entry.ty,
            GlType::UInt | GlType::UVec2 | GlType::UVec3 | GlType::UVec4
        ) {
            return Some(if count == 1 {
                ParameterValue::Uint(values[0].to_bits())
            } else {
                ParameterValue::Uints(values.iter().map(|&value| value.to_bits()).collect())
            });
        }
        if is_integer_type(entry.ty) {
            return Some(if count == 1 {
                ParameterValue::Int(values[0].to_bits() as i32)
            } else {
                ParameterValue::Ints(values.iter().map(|&value| value.to_bits() as i32).collect())
            });
        }
        Some(if count == 1 {
            ParameterValue::Float(values[0])
        } else {
            ParameterValue::Floats(values.to_vec())
        })
    }

    /// Validates one uniform write against the active program's reflected location entry.
    fn validate_uniform_write(
        &mut self,
        location: i32,
        setter: UniformSetter,
        components: usize,
        values_len: usize,
    ) -> bool {
        if location < 0 {
            return false;
        }
        let Some(pid) = self.current_program else {
            self.set_error(constants::INVALID_OPERATION);
            return false;
        };
        let Some(program) = self.programs.get(&pid) else {
            self.set_error(constants::INVALID_OPERATION);
            return false;
        };
        let Some(entry) = program.locations.get(location as usize) else {
            return false;
        };
        let ty = entry.ty;
        if entry.is_sampler {
            if !matches!(setter, UniformSetter::Int) || components != 1 {
                self.set_error(constants::INVALID_OPERATION);
                return false;
            }
        } else {
            let same_shape = components != 0 && components == ty.scalar_count();
            let accepted = match setter {
                UniformSetter::Float => {
                    same_shape
                        && (matches!(
                            ty,
                            GlType::Float | GlType::Vec2 | GlType::Vec3 | GlType::Vec4
                        ) || is_bool_type(ty))
                }
                UniformSetter::Int => {
                    same_shape
                        && (matches!(
                            ty,
                            GlType::Int | GlType::IVec2 | GlType::IVec3 | GlType::IVec4
                        ) || is_bool_type(ty))
                }
                UniformSetter::Uint => {
                    same_shape
                        && (matches!(
                            ty,
                            GlType::UInt | GlType::UVec2 | GlType::UVec3 | GlType::UVec4
                        ) || is_bool_type(ty))
                }
                UniformSetter::Matrix(expected) => ty == expected && same_shape,
            };
            if !accepted {
                self.set_error(constants::INVALID_OPERATION);
                return false;
            }
        }
        if components == 0 || values_len == 0 || !values_len.is_multiple_of(components) {
            self.set_error(constants::INVALID_VALUE);
            return false;
        }
        if values_len > entry.remaining && !entry.is_array {
            self.set_error(constants::INVALID_OPERATION);
            return false;
        }
        true
    }

    fn commit_uniform_f32(&mut self, location: i32, values: &[f32]) {
        let Some(pid) = self.current_program else {
            return;
        };
        let Some(program) = self.programs.get_mut(&pid) else {
            return;
        };
        let Some(entry) = program.locations.get(location as usize) else {
            return;
        };
        let vs_offset = entry.vs_offset;
        let fs_offset = entry.fs_offset;
        let remaining = entry.remaining;
        let is_bool = entry.is_bool;
        let count = values.len().min(remaining);
        let mut changed = false;
        let mut vs_changed = false;
        for (i, &value) in values.iter().take(count).enumerate() {
            let value = if is_bool { bool_lane(value) } else { value };
            if let Some(off) = vs_offset {
                let slot = off as usize + i;
                let reads = program.vs_reads_slot(slot);
                if let Some(current) = program.vs_uniforms.get_mut(slot) {
                    if current.to_bits() != value.to_bits() {
                        *current = value;
                        changed = true;
                        vs_changed |= reads;
                    }
                }
            }
            if let Some(off) = fs_offset {
                if let Some(slot) = program.fs_uniforms.get_mut(off as usize + i) {
                    if slot.to_bits() != value.to_bits() {
                        *slot = value;
                        changed = true;
                    }
                }
            }
        }
        if changed {
            program.uniform_gen = program.uniform_gen.wrapping_add(1);
        }
        if vs_changed {
            program.vs_uniform_gen = program.vs_uniform_gen.wrapping_add(1);
        }
    }

    fn write_uniform_f32(
        &mut self,
        location: i32,
        setter: UniformSetter,
        components: usize,
        values: &[f32],
    ) {
        if !self.validate_uniform_write(location, setter, components, values.len()) {
            return;
        }
        self.commit_uniform_f32(location, values);
    }

    fn write_uniform_i32(
        &mut self,
        location: i32,
        setter: UniformSetter,
        components: usize,
        values: &[i32],
    ) {
        if !self.validate_uniform_write(location, setter, components, values.len()) {
            return;
        }
        let Some(pid) = self.current_program else {
            return;
        };
        let (sampler, is_bool) = {
            let Some(program) = self.programs.get(&pid) else {
                return;
            };
            let Some(entry) = program.locations.get(location as usize) else {
                return;
            };
            let sampler = if entry.is_sampler {
                Some((
                    entry.vs_sampler_slot,
                    entry.fs_sampler_slot,
                    entry.remaining,
                ))
            } else {
                None
            };
            (sampler, is_bool_type(entry.ty))
        };
        if let Some((vs_slot, fs_slot, remaining)) = sampler {
            for &value in values.iter().take(remaining) {
                if value < 0 || value as usize >= MAX_TEXTURE_UNITS {
                    self.set_error(constants::INVALID_VALUE);
                    return;
                }
            }
            let Some(program) = self.programs.get_mut(&pid) else {
                return;
            };
            for (i, &value) in values.iter().take(remaining).enumerate() {
                let unit = value as u32;
                // A sampler declared in both stages owns one slot per stage, so both update.
                if let Some(slot) = vs_slot {
                    if let Some(entry) = program.vs_sampler_units.get_mut(slot as usize + i) {
                        *entry = unit;
                    }
                }
                if let Some(slot) = fs_slot {
                    if let Some(entry) = program.fs_sampler_units.get_mut(slot as usize + i) {
                        *entry = unit;
                    }
                }
            }
            return;
        }
        let encode = |value: i32| -> f32 {
            if is_bool {
                if value != 0 {
                    1.0
                } else {
                    0.0
                }
            } else {
                f32::from_bits(value as u32)
            }
        };
        if values.len() <= 16 {
            let mut floats = [0.0f32; 16];
            for (slot, &value) in floats.iter_mut().zip(values) {
                *slot = encode(value);
            }
            self.commit_uniform_f32(location, &floats[..values.len()]);
            return;
        }
        let floats: Vec<f32> = values.iter().map(|&v| encode(v)).collect();
        self.commit_uniform_f32(location, &floats);
    }

    pub(super) fn write_uniform_matrix(
        &mut self,
        location: i32,
        transpose: bool,
        values: &[f32],
        dim: usize,
    ) {
        let expected = match dim {
            2 => GlType::Mat2,
            3 => GlType::Mat3,
            _ => GlType::Mat4,
        };
        self.write_uniform_matrix_typed(location, transpose, values, expected);
    }

    /// Shared square and non-square matrix write; WebGL 2 accepts row-major transposed input.
    pub(super) fn write_uniform_matrix_typed(
        &mut self,
        location: i32,
        transpose: bool,
        values: &[f32],
        expected: GlType,
    ) {
        if transpose && self.api != GlApi::WebGl2 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let block = expected.scalar_count();
        if !self.validate_uniform_write(
            location,
            UniformSetter::Matrix(expected),
            block,
            values.len(),
        ) {
            return;
        }
        if !transpose {
            self.commit_uniform_f32(location, values);
            return;
        }
        let cols = attribute_columns(expected);
        let rows = (block / cols).max(1);
        let mut scratch = core::mem::take(&mut self.uniform_scratch);
        scratch.clear();
        scratch.reserve(values.len());
        for chunk in values.chunks_exact(block) {
            for col in 0..cols {
                for row in 0..rows {
                    scratch.push(chunk[row * cols + col]);
                }
            }
        }
        self.commit_uniform_f32(location, &scratch);
        self.uniform_scratch = scratch;
    }

    pub fn uniform1f(&mut self, location: i32, x: f32) {
        self.write_uniform_f32(location, UniformSetter::Float, 1, &[x]);
    }

    pub fn uniform2f(&mut self, location: i32, x: f32, y: f32) {
        self.write_uniform_f32(location, UniformSetter::Float, 2, &[x, y]);
    }

    pub fn uniform3f(&mut self, location: i32, x: f32, y: f32, z: f32) {
        self.write_uniform_f32(location, UniformSetter::Float, 3, &[x, y, z]);
    }

    pub fn uniform4f(&mut self, location: i32, x: f32, y: f32, z: f32, w: f32) {
        self.write_uniform_f32(location, UniformSetter::Float, 4, &[x, y, z, w]);
    }

    pub fn uniform1i(&mut self, location: i32, x: i32) {
        self.write_uniform_i32(location, UniformSetter::Int, 1, &[x]);
    }

    pub fn uniform2i(&mut self, location: i32, x: i32, y: i32) {
        self.write_uniform_i32(location, UniformSetter::Int, 2, &[x, y]);
    }

    pub fn uniform3i(&mut self, location: i32, x: i32, y: i32, z: i32) {
        self.write_uniform_i32(location, UniformSetter::Int, 3, &[x, y, z]);
    }

    pub fn uniform4i(&mut self, location: i32, x: i32, y: i32, z: i32, w: i32) {
        self.write_uniform_i32(location, UniformSetter::Int, 4, &[x, y, z, w]);
    }

    pub fn uniform1fv(&mut self, location: i32, v: &[f32]) {
        self.write_uniform_f32(location, UniformSetter::Float, 1, v);
    }

    pub fn uniform2fv(&mut self, location: i32, v: &[f32]) {
        self.write_uniform_f32(location, UniformSetter::Float, 2, v);
    }

    pub fn uniform3fv(&mut self, location: i32, v: &[f32]) {
        self.write_uniform_f32(location, UniformSetter::Float, 3, v);
    }

    pub fn uniform4fv(&mut self, location: i32, v: &[f32]) {
        self.write_uniform_f32(location, UniformSetter::Float, 4, v);
    }

    pub fn uniform1iv(&mut self, location: i32, v: &[i32]) {
        self.write_uniform_i32(location, UniformSetter::Int, 1, v);
    }

    pub fn uniform2iv(&mut self, location: i32, v: &[i32]) {
        self.write_uniform_i32(location, UniformSetter::Int, 2, v);
    }

    pub fn uniform3iv(&mut self, location: i32, v: &[i32]) {
        self.write_uniform_i32(location, UniformSetter::Int, 3, v);
    }

    pub fn uniform4iv(&mut self, location: i32, v: &[i32]) {
        self.write_uniform_i32(location, UniformSetter::Int, 4, v);
    }

    pub fn uniform_matrix2fv(&mut self, location: i32, transpose: bool, v: &[f32]) {
        self.write_uniform_matrix(location, transpose, v, 2);
    }

    pub fn uniform_matrix3fv(&mut self, location: i32, transpose: bool, v: &[f32]) {
        self.write_uniform_matrix(location, transpose, v, 3);
    }

    pub fn uniform_matrix4fv(&mut self, location: i32, transpose: bool, v: &[f32]) {
        self.write_uniform_matrix(location, transpose, v, 4);
    }

    /// Non-square matrix writes share the square transpose rules.
    pub(super) fn write_uniform_matrix_rect(
        &mut self,
        location: i32,
        transpose: bool,
        v: &[f32],
        expected: GlType,
    ) {
        self.write_uniform_matrix_typed(location, transpose, v, expected);
    }

    pub fn uniform_matrix_2x3fv(&mut self, location: i32, transpose: bool, v: &[f32]) {
        self.write_uniform_matrix_rect(location, transpose, v, GlType::Mat2x3);
    }

    pub fn uniform_matrix_3x2fv(&mut self, location: i32, transpose: bool, v: &[f32]) {
        self.write_uniform_matrix_rect(location, transpose, v, GlType::Mat3x2);
    }

    pub fn uniform_matrix_2x4fv(&mut self, location: i32, transpose: bool, v: &[f32]) {
        self.write_uniform_matrix_rect(location, transpose, v, GlType::Mat2x4);
    }

    pub fn uniform_matrix_4x2fv(&mut self, location: i32, transpose: bool, v: &[f32]) {
        self.write_uniform_matrix_rect(location, transpose, v, GlType::Mat4x2);
    }

    pub fn uniform_matrix_3x4fv(&mut self, location: i32, transpose: bool, v: &[f32]) {
        self.write_uniform_matrix_rect(location, transpose, v, GlType::Mat3x4);
    }

    pub fn uniform_matrix_4x3fv(&mut self, location: i32, transpose: bool, v: &[f32]) {
        self.write_uniform_matrix_rect(location, transpose, v, GlType::Mat4x3);
    }

    pub fn uniform_1uiv(&mut self, location: i32, v: &[u32]) {
        self.write_uniform_u32(location, 1, v);
    }

    pub fn uniform_2uiv(&mut self, location: i32, v: &[u32]) {
        self.write_uniform_u32(location, 2, v);
    }

    pub fn uniform_3uiv(&mut self, location: i32, v: &[u32]) {
        self.write_uniform_u32(location, 3, v);
    }

    pub fn uniform_4uiv(&mut self, location: i32, v: &[u32]) {
        self.write_uniform_u32(location, 4, v);
    }

    /// Unsigned integer uniforms share the integer register layout; the bit pattern is kept.
    pub(super) fn write_uniform_u32(&mut self, location: i32, components: usize, values: &[u32]) {
        if !self.validate_uniform_write(location, UniformSetter::Uint, components, values.len()) {
            return;
        }
        let is_bool = self
            .current_program
            .and_then(|pid| self.programs.get(&pid))
            .and_then(|program| program.locations.get(location as usize))
            .is_some_and(|entry| is_bool_type(entry.ty));
        let encode = |value: u32| -> f32 {
            if is_bool {
                if value != 0 {
                    1.0
                } else {
                    0.0
                }
            } else {
                f32::from_bits(value)
            }
        };
        if values.len() <= 16 {
            let mut floats = [0.0f32; 16];
            for (slot, &value) in floats.iter_mut().zip(values) {
                *slot = encode(value);
            }
            self.commit_uniform_f32(location, &floats[..values.len()]);
            return;
        }
        let floats: Vec<f32> = values.iter().map(|&v| encode(v)).collect();
        self.commit_uniform_f32(location, &floats);
    }
}
