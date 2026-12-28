// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! WebGL 2 transform feedback objects, varying layouts, capture, and queries.

use super::prelude::*;
use crate::shader::link::LinkedVarying;

/// `MAX_TRANSFORM_FEEDBACK_SEPARATE_ATTRIBS`: separate-mode buffer bindings and varyings.
pub const MAX_TF_SEPARATE_ATTRIBS: usize = 4;

/// `MAX_TRANSFORM_FEEDBACK_INTERLEAVED_COMPONENTS`: interleaved floats per vertex.
pub const MAX_TF_INTERLEAVED_COMPONENTS: usize = 64;

/// `MAX_TRANSFORM_FEEDBACK_SEPARATE_COMPONENTS`: floats one separate buffer may capture.
/// Advertised at the interleaved limit so separate buffers cover whole matrices and arrays.
pub const MAX_TF_SEPARATE_COMPONENTS: usize = MAX_TF_INTERLEAVED_COMPONENTS;

/// GL enum of a varying declared `bool`/`bvec*`, encoded as 0 or 1 into the buffer.
const GL_BOOL: u32 = 0x8B56;
const GL_BOOL_VEC2: u32 = 0x8B57;
const GL_BOOL_VEC3: u32 = 0x8B58;
const GL_BOOL_VEC4: u32 = 0x8B59;
const GL_INT_VEC2: u32 = 0x8B53;
const GL_INT_VEC3: u32 = 0x8B54;
const GL_INT_VEC4: u32 = 0x8B55;
const GL_UNSIGNED_INT_VEC2: u32 = 0x8DC6;
const GL_UNSIGNED_INT_VEC3: u32 = 0x8DC7;
const GL_UNSIGNED_INT_VEC4: u32 = 0x8DC8;

/// How captured varyings pack into their bound transform feedback buffers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TfBufferMode {
    #[default]
    Interleaved,
    Separate,
}

impl TfBufferMode {
    /// Decodes `INTERLEAVED_ATTRIBS` or `SEPARATE_ATTRIBS`.
    pub fn from_gl(mode: u32) -> Option<Self> {
        match mode {
            constants::INTERLEAVED_ATTRIBS => Some(Self::Interleaved),
            constants::SEPARATE_ATTRIBS => Some(Self::Separate),
            _ => None,
        }
    }

    /// The GL enum `getProgramParameter(TRANSFORM_FEEDBACK_BUFFER_MODE)` reports.
    pub fn gl_enum(self) -> u32 {
        match self {
            Self::Interleaved => constants::INTERLEAVED_ATTRIBS,
            Self::Separate => constants::SEPARATE_ATTRIBS,
        }
    }
}

/// One captured vertex output: where it lives in the compact clip stream and its GL type.
#[derive(Clone, Debug)]
pub struct TfVaryingInfo {
    pub name: String,
    pub ty: u32,
    pub size: i32,
    /// Float offset inside one compact clip vertex (`gl_Position` is 0, `gl_PointSize` 4).
    pub clip_float: u16,
    pub components: u8,
    pub is_int: bool,
}

/// Linked transform-feedback capture layout of one program.
#[derive(Clone, Debug, Default)]
pub struct TfLayout {
    pub mode: TfBufferMode,
    pub varyings: Vec<TfVaryingInfo>,
    /// Floats one vertex writes in interleaved mode.
    pub interleaved_floats: usize,
}

/// One indexed transform feedback buffer binding.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TfBinding {
    pub buffer: u32,
    pub offset: usize,
    /// `None` for `bindBufferBase` (whole buffer from `offset`); `Some` for `bindBufferRange`.
    pub size: Option<usize>,
}

/// One transform feedback object; id `0` is the default object.
#[derive(Clone, Debug, Default)]
pub struct TfObject {
    pub active: bool,
    pub paused: bool,
    pub primitive_mode: u32,
    pub program: u32,
    pub bindings: [TfBinding; MAX_TF_SEPARATE_ATTRIBS],
    pub write_offsets: [usize; MAX_TF_SEPARATE_ATTRIBS],
    pub primitives_written: u64,
}

impl TfObject {
    /// True when a draw on this object captures every primitive it generates.
    pub fn capturing(&self) -> bool {
        self.active && !self.paused
    }
}

/// Bytes a pending varying list accounts for, including each `String` header.
fn varying_bytes(names: &[String]) -> usize {
    names
        .iter()
        .map(|name| name.len() + size_of::<String>())
        .sum()
}

/// True for an integer or boolean varying, which is written as a 32-bit int, not float bits.
fn varying_is_int(ty: GlType) -> bool {
    matches!(
        ty,
        GlType::Int
            | GlType::IVec2
            | GlType::IVec3
            | GlType::IVec4
            | GlType::UInt
            | GlType::UVec2
            | GlType::UVec3
            | GlType::UVec4
            | GlType::Bool
            | GlType::BVec2
            | GlType::BVec3
            | GlType::BVec4
    )
}

/// The base identifier of `name` before any `[index]` suffix.
fn varying_base(name: &str) -> &str {
    name.split('[').next().unwrap_or(name)
}

/// Resolves `transformFeedbackVaryings` names against the linked vertex outputs.
pub fn resolve_tf_layout(
    varyings: &[String],
    mode: TfBufferMode,
    linked: &[LinkedVarying],
) -> Result<TfLayout, String> {
    let mut info: Vec<TfVaryingInfo> = Vec::with_capacity(varyings.len());
    let mut covered: Vec<(u16, u16)> = Vec::with_capacity(varyings.len());
    let mut interleaved_floats = 0usize;
    for name in varyings {
        if info.iter().any(|entry| entry.name == *name) {
            return Err(format!("duplicate transform feedback varying '{name}'"));
        }
        let entry = match name.as_str() {
            "gl_Position" => clip_varying(name, GlType::Vec4.gl_enum(), 0, 4),
            "gl_PointSize" => clip_varying(name, GlType::Float.gl_enum(), 4, 1),
            _ => resolve_user_varying(name, linked)?,
        };
        let start = entry.clip_float;
        let count = u16::from(entry.components);
        let end = start.saturating_add(count);
        if covered
            .iter()
            .any(|&(lo, hi)| start < hi && lo < end || (lo == start && hi == end))
        {
            return Err(format!(
                "transform feedback varying '{name}' captures the same output twice"
            ));
        }
        covered.push((start, end));
        interleaved_floats = interleaved_floats.saturating_add(entry.components as usize);
        info.push(entry);
    }
    match mode {
        TfBufferMode::Interleaved => {
            if interleaved_floats > MAX_TF_INTERLEAVED_COMPONENTS {
                return Err(format!(
                    "transform feedback needs {interleaved_floats} interleaved components, max {MAX_TF_INTERLEAVED_COMPONENTS}"
                ));
            }
        }
        TfBufferMode::Separate => {
            if info.len() > MAX_TF_SEPARATE_ATTRIBS {
                return Err(format!(
                    "transform feedback needs {} separate buffers, max {MAX_TF_SEPARATE_ATTRIBS}",
                    info.len()
                ));
            }
            if info
                .iter()
                .any(|entry| entry.components as usize > MAX_TF_SEPARATE_COMPONENTS)
            {
                return Err(format!(
                    "transform feedback varying exceeds {MAX_TF_SEPARATE_COMPONENTS} separate components"
                ));
            }
        }
    }
    Ok(TfLayout {
        mode,
        varyings: info,
        interleaved_floats,
    })
}

/// One built-in clip output (`gl_Position` or `gl_PointSize`) as a captured varying.
fn clip_varying(name: &str, ty: u32, clip_float: u16, components: u8) -> TfVaryingInfo {
    TfVaryingInfo {
        name: name.to_string(),
        ty,
        size: 1,
        clip_float,
        components,
        is_int: false,
    }
}

/// Resolves one user varying name, supporting whole arrays and `arr[i]` elements.
#[inline(never)]
#[optimize(size)]
fn resolve_user_varying(name: &str, linked: &[LinkedVarying]) -> Result<TfVaryingInfo, String> {
    let base = varying_base(name);
    let element = name
        .strip_prefix(base)
        .and_then(|rest| rest.strip_prefix('['))
        .and_then(|rest| rest.strip_suffix(']'));
    let Some(varying) = linked.iter().find(|v| v.name == base) else {
        return Err(format!(
            "transform feedback varying '{name}' is not a vertex shader output"
        ));
    };
    let array_len = varying.array_len.max(1);
    let elem_components = varying.ty.scalar_count();
    let ty = varying.ty.gl_enum();
    let is_int = varying_is_int(varying.ty);
    let base_slot = varying.vs_slot.saturating_add(CLIP_HEADER_FLOATS as u16);
    let info = |size: i32, clip_float: u16, components: u8| TfVaryingInfo {
        name: name.to_string(),
        ty,
        size,
        clip_float,
        components,
        is_int,
    };
    if let Some(index) = element {
        let Ok(index) = index.parse::<u32>() else {
            return Err(format!(
                "transform feedback varying '{name}' has an invalid array index"
            ));
        };
        if index >= array_len {
            return Err(format!(
                "transform feedback varying '{name}' is out of range for array length {array_len}"
            ));
        }
        let offset = index.saturating_mul(elem_components as u32) as u16;
        return Ok(info(
            1,
            base_slot.saturating_add(offset),
            elem_components as u8,
        ));
    }
    let components = elem_components.saturating_mul(array_len as usize);
    if components > u8::MAX as usize {
        return Err(format!(
            "transform feedback varying '{name}' needs too many components"
        ));
    }
    Ok(info(array_len as i32, base_slot, components as u8))
}

/// Vertices one instance contributes to the capture for `primitive`.
pub(super) fn captured_vertex_count(primitive: PrimitiveMode, vertex_count: usize) -> usize {
    primitive_total(primitive, vertex_count).saturating_mul(primitive_arity(primitive))
}

/// Floats per captured vertex each indexed binding of an active layout writes.
fn layout_writes(layout: &TfLayout) -> [usize; MAX_TF_SEPARATE_ATTRIBS] {
    let mut writes = [0usize; MAX_TF_SEPARATE_ATTRIBS];
    match layout.mode {
        TfBufferMode::Interleaved => writes[0] = layout.interleaved_floats,
        TfBufferMode::Separate => {
            for (slot, varying) in writes.iter_mut().zip(&layout.varyings) {
                *slot = varying.components as usize;
            }
        }
    }
    writes
}

/// Effective byte range of one binding in a buffer of `buffer_len` bytes, or `None` when the
/// `bindBufferRange` range no longer fits the live buffer.
pub(super) fn tf_binding_size(binding: &TfBinding, buffer_len: usize) -> Option<usize> {
    match binding.size {
        None => buffer_len.checked_sub(binding.offset),
        Some(size) => binding
            .offset
            .checked_add(size)
            .filter(|&end| end <= buffer_len)
            .map(|_| size),
    }
}

/// Raw 32-bit integer lane bits, as produced by the shader VM's integer lane model.
fn integer_lane_bits(value: f32) -> u32 {
    value.to_bits()
}

/// Encodes one captured component: floats keep bits, integers become 32-bit values.
fn encode_varying_component(varying: &TfVaryingInfo, value: f32, out: &mut [u8; 4]) {
    if !varying.is_int {
        *out = value.to_le_bytes();
        return;
    }
    *out = match varying.ty {
        constants::INT | GL_INT_VEC2 | GL_INT_VEC3 | GL_INT_VEC4 => {
            (integer_lane_bits(value) as i32).to_le_bytes()
        }
        constants::UNSIGNED_INT
        | GL_UNSIGNED_INT_VEC2
        | GL_UNSIGNED_INT_VEC3
        | GL_UNSIGNED_INT_VEC4 => integer_lane_bits(value).to_le_bytes(),
        GL_BOOL | GL_BOOL_VEC2 | GL_BOOL_VEC3 | GL_BOOL_VEC4 => {
            i32::from(value.to_bits() != 0).to_le_bytes()
        }
        _ => value.to_le_bytes(),
    };
}

/// True when one primitive fits every buffer binding's live range and remaining capacity.
fn primitive_fits(
    layout: &TfLayout,
    bindings: &[TfBinding; MAX_TF_SEPARATE_ATTRIBS],
    write_offsets: &[usize; MAX_TF_SEPARATE_ATTRIBS],
    vertices: usize,
    buffers: &IdMap<BufferObject>,
) -> bool {
    for (slot, floats) in layout_writes(layout).into_iter().enumerate() {
        if floats == 0 {
            continue;
        }
        let entry = bindings[slot];
        if entry.buffer == 0 {
            return false;
        }
        let Some(buffer) = buffers.get(&entry.buffer) else {
            return false;
        };
        let Some(range) = tf_binding_size(&entry, buffer.data.len()) else {
            return false;
        };
        let Some(need) = vertices
            .checked_mul(floats)
            .and_then(|floats| floats.checked_mul(size_of::<f32>()))
        else {
            return false;
        };
        let Some(offset) = write_offsets[slot].checked_add(need) else {
            return false;
        };
        if offset > range {
            return false;
        }
    }
    true
}

/// Writes one varying's captured components of one clip row into `buffer` at `at`.
fn write_varying_row(
    varying: &TfVaryingInfo,
    clip_verts: &[f32],
    row: usize,
    buffer: &mut BufferObject,
    at: &mut usize,
) -> bool {
    let first = row + varying.clip_float as usize;
    for component in 0..varying.components as usize {
        let value = clip_verts.get(first + component).copied().unwrap_or(0.0);
        let mut bytes = [0u8; 4];
        encode_varying_component(varying, value, &mut bytes);
        let Some(dst) = buffer.data.get_mut(*at..*at + 4) else {
            return false;
        };
        dst.copy_from_slice(&bytes);
        *at += 4;
    }
    true
}

/// Writes one assembled primitive's captured outputs, or nothing when any binding is full.
#[allow(clippy::too_many_arguments)]
fn write_primitive(
    layout: &TfLayout,
    tf: &mut TfObject,
    buffers: &mut IdMap<BufferObject>,
    clip_verts: &[f32],
    clip_stride: usize,
    base_row: usize,
    local: &[usize],
) -> bool {
    if !primitive_fits(
        layout,
        &tf.bindings,
        &tf.write_offsets,
        local.len(),
        buffers,
    ) {
        return false;
    }
    // Interleaved mode packs every varying into binding 0; separate mode uses one each.
    let separate = layout.mode == TfBufferMode::Separate;
    let slots = if separate {
        layout.varyings.len().min(MAX_TF_SEPARATE_ATTRIBS)
    } else {
        1
    };
    for slot in 0..slots {
        let binding = tf.bindings[slot];
        let Some(buffer) = buffers.get_mut(&binding.buffer) else {
            return false;
        };
        let mut at = binding.offset + tf.write_offsets[slot];
        let varyings: &[TfVaryingInfo] = if separate {
            &layout.varyings[slot..slot + 1]
        } else {
            &layout.varyings
        };
        for &position in local {
            let Some(row) = base_row
                .checked_add(position)
                .and_then(|row| row.checked_mul(clip_stride))
            else {
                return false;
            };
            for varying in varyings {
                if !write_varying_row(varying, clip_verts, row, buffer, &mut at) {
                    return false;
                }
            }
        }
        tf.write_offsets[slot] = at - binding.offset;
    }
    tf.primitives_written = tf.primitives_written.saturating_add(1);
    true
}

/// One shaded clip-vertex stream fed into [`capture_primitives`].
pub(super) struct TfStream<'a> {
    pub(super) draw_mode: PrimitiveMode,
    pub(super) vertex_count: usize,
    pub(super) instance_count: usize,
    pub(super) clip_verts: &'a [f32],
    pub(super) clip_stride: usize,
}

/// Number of whole primitives a `draw_mode` stream of `vertex_count` vertices produces.
fn primitive_total(draw_mode: PrimitiveMode, vertex_count: usize) -> usize {
    match draw_mode {
        PrimitiveMode::Points => vertex_count,
        PrimitiveMode::Lines => vertex_count / 2,
        PrimitiveMode::LineStrip => vertex_count.saturating_sub(1),
        PrimitiveMode::LineLoop => {
            if vertex_count > 1 {
                vertex_count
            } else {
                0
            }
        }
        PrimitiveMode::Triangles => vertex_count / 3,
        PrimitiveMode::TriangleStrip | PrimitiveMode::TriangleFan => vertex_count.saturating_sub(2),
    }
}

/// Vertices one primitive of `draw_mode` consumes.
fn primitive_arity(draw_mode: PrimitiveMode) -> usize {
    match draw_mode {
        PrimitiveMode::Points => 1,
        PrimitiveMode::Lines | PrimitiveMode::LineStrip | PrimitiveMode::LineLoop => 2,
        _ => 3,
    }
}

/// The vertex offsets of primitive `index` inside a `draw_mode` stream.
fn primitive_offsets(draw_mode: PrimitiveMode, vertex_count: usize, index: usize) -> [usize; 3] {
    match draw_mode {
        PrimitiveMode::Points => [index, 0, 0],
        PrimitiveMode::Lines => [index * 2, index * 2 + 1, 0],
        PrimitiveMode::LineStrip => [index, index + 1, 0],
        PrimitiveMode::LineLoop => [index, (index + 1) % vertex_count.max(1), 0],
        PrimitiveMode::Triangles => [index * 3, index * 3 + 1, index * 3 + 2],
        PrimitiveMode::TriangleStrip => {
            if index.is_multiple_of(2) {
                [index, index + 1, index + 2]
            } else {
                [index + 1, index, index + 2]
            }
        }
        PrimitiveMode::TriangleFan => [0, index + 1, index + 2],
    }
}

/// Captures the primitives of one shaded vertex stream into the active transform feedback
/// object's bound buffers, stopping at a whole-primitive boundary when a buffer is full.
/// Returns the number of primitives written.
#[inline(never)]
pub(super) fn capture_primitives(
    stream: &TfStream<'_>,
    layout: &TfLayout,
    tf: &mut TfObject,
    buffers: &mut IdMap<BufferObject>,
) -> u64 {
    let draw_mode = stream.draw_mode;
    let vertex_count = stream.vertex_count;
    let instance_count = stream.instance_count;
    let clip_verts = stream.clip_verts;
    let clip_stride = stream.clip_stride;
    if layout.varyings.is_empty()
        || clip_stride < CLIP_HEADER_FLOATS
        || vertex_count == 0
        || instance_count == 0
    {
        return 0;
    }
    let arity = primitive_arity(draw_mode);
    let total = primitive_total(draw_mode, vertex_count);
    let mut written = 0u64;
    'instances: for instance in 0..instance_count {
        let base_row = instance.saturating_mul(vertex_count);
        for index in 0..total {
            let verts = primitive_offsets(draw_mode, vertex_count, index);
            let captured = write_primitive(
                layout,
                tf,
                buffers,
                clip_verts,
                clip_stride,
                base_row,
                &verts[..arity],
            );
            if !captured {
                break 'instances;
            }
            written += 1;
        }
    }
    written
}

/// True when `primitive` is legal for a transform feedback begun with `begin_mode`.
pub(super) fn tf_mode_compatible(begin_mode: u32, primitive: PrimitiveMode) -> bool {
    match begin_mode {
        constants::POINTS => primitive == PrimitiveMode::Points,
        constants::LINES => matches!(
            primitive,
            PrimitiveMode::Lines | PrimitiveMode::LineStrip | PrimitiveMode::LineLoop
        ),
        constants::TRIANGLES => matches!(
            primitive,
            PrimitiveMode::Triangles | PrimitiveMode::TriangleStrip | PrimitiveMode::TriangleFan
        ),
        _ => false,
    }
}

impl GlContext {
    pub fn create_transform_feedback(&mut self) -> u32 {
        if self.object_limit_reached() || !self.reserve_entry(size_of::<TfObject>()) {
            return 0;
        }
        let id = self.alloc_id();
        self.transform_feedbacks.insert(id, TfObject::default());
        id
    }

    /// Deletes `id` unless it is active; an active object stays alive with `INVALID_OPERATION`.
    /// Returns `false` when the active object refused deletion.
    pub fn delete_transform_feedback(&mut self, id: u32) -> bool {
        if id == 0 {
            return true;
        }
        let Some(tf) = self.transform_feedbacks.get(&id) else {
            return true;
        };
        if tf.active {
            self.set_error(constants::INVALID_OPERATION);
            return false;
        }
        let tf = self.transform_feedbacks.remove(&id).unwrap_or_default();
        self.adjust_memory(size_of::<TfObject>(), 0);
        if self.bound_transform_feedback == id {
            self.bound_transform_feedback = 0;
        }
        for binding in tf.bindings {
            if binding.buffer != 0 {
                self.release_unreferenced_buffer(binding.buffer);
            }
        }
        true
    }

    /// Drops a deferred-deleted buffer after its last transform feedback reference goes.
    #[optimize(size)]
    pub(super) fn release_unreferenced_buffer(&mut self, id: u32) {
        if !self.deferred_deleted_buffers.contains(&id) {
            return;
        }
        let still_referenced = self
            .transform_feedbacks
            .values()
            .any(|tf| tf.bindings.iter().any(|binding| binding.buffer == id))
            || self
                .vaos
                .values()
                .any(|vao| Self::vao_references_buffer(vao, id));
        if still_referenced || self.buffer_has_other_binding(id) {
            return;
        }
        self.deferred_deleted_buffers.retain(|&buffer| buffer != id);
        let removed = self.buffers.remove(&id).map_or(0, |b| buffer_bytes(&b));
        self.adjust_memory(removed, 0);
    }

    /// `glBindTransformFeedback(target, id)`.
    pub fn bind_transform_feedback(&mut self, target: u32, id: u32) {
        if target != constants::TRANSFORM_FEEDBACK {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        if id != 0 && !self.transform_feedbacks.contains_key(&id) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if self
            .transform_feedbacks
            .get(&self.bound_transform_feedback)
            .is_some_and(|tf| tf.capturing())
        {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        self.bound_transform_feedback = id;
    }

    /// `glTransformFeedbackVaryings(program, varyings, bufferMode)`; applied at the next link.
    #[optimize(size)]
    pub fn transform_feedback_varyings(
        &mut self,
        program: u32,
        varyings: Vec<String>,
        buffer_mode: u32,
    ) {
        let Some(mode) = TfBufferMode::from_gl(buffer_mode) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if mode == TfBufferMode::Separate && varyings.len() > MAX_TF_SEPARATE_ATTRIBS {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some(entry) = self.programs.get(&program) else {
            self.set_error(constants::INVALID_VALUE);
            return;
        };
        let old = program_bytes(entry);
        let added = varying_bytes(&varyings);
        let replaced = varying_bytes(&entry.pending_tf_varyings);
        if self
            .memory_bytes
            .saturating_sub(old)
            .saturating_add(old.saturating_sub(replaced).saturating_add(added))
            > self.max_memory_bytes
        {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        }
        if let Some(program) = self.programs.get_mut(&program) {
            program.pending_tf_varyings = varyings;
            program.pending_tf_mode = buffer_mode;
            let new = program_bytes(program);
            self.adjust_memory(old, new);
        }
    }

    /// `glGetTransformFeedbackVarying`: `(name, gl_type, size)` of varying `index`.
    pub fn get_transform_feedback_varying(
        &mut self,
        program: u32,
        index: u32,
    ) -> Option<(String, u32, i32)> {
        let Some(entry) = self.programs.get(&program) else {
            self.set_error(constants::INVALID_VALUE);
            return None;
        };
        if !entry.linked {
            self.set_error(constants::INVALID_OPERATION);
            return None;
        }
        let Some(layout) = entry.tf_layout.as_ref() else {
            self.set_error(constants::INVALID_VALUE);
            return None;
        };
        let Some(varying) = layout.varyings.get(index as usize) else {
            self.set_error(constants::INVALID_VALUE);
            return None;
        };
        Some((varying.name.clone(), varying.ty, varying.size))
    }

    /// `glBeginTransformFeedback(primitiveMode)`.
    pub fn begin_transform_feedback(&mut self, primitive_mode: u32) {
        if !matches!(
            primitive_mode,
            constants::POINTS | constants::LINES | constants::TRIANGLES
        ) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        if self
            .transform_feedbacks
            .get(&self.bound_transform_feedback)
            .is_some_and(|tf| tf.active)
        {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let resolved = self.current_program.and_then(|pid| {
            let program = self.programs.get(&pid)?;
            let layout = program.tf_layout.as_ref()?;
            (program.linked && !layout.varyings.is_empty()).then_some((pid, layout))
        });
        let Some((pid, layout)) = resolved else {
            self.set_error(constants::INVALID_OPERATION);
            return;
        };
        let Some(tf) = self.transform_feedbacks.get(&self.bound_transform_feedback) else {
            return;
        };
        // Every used binding needs a live buffer, and no buffer may fill two indexed slots.
        for (slot, floats) in layout_writes(layout).into_iter().enumerate() {
            if floats == 0 {
                continue;
            }
            let buffer = tf.bindings[slot].buffer;
            if buffer == 0 || !self.buffers.contains_key(&buffer) {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
        }
        for (slot, binding) in tf.bindings.iter().enumerate() {
            if binding.buffer == 0 {
                continue;
            }
            if tf.bindings[..slot]
                .iter()
                .any(|b| b.buffer == binding.buffer)
            {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
        }
        if let Some(tf) = self
            .transform_feedbacks
            .get_mut(&self.bound_transform_feedback)
        {
            tf.active = true;
            tf.paused = false;
            tf.primitive_mode = primitive_mode;
            tf.program = pid;
            tf.write_offsets = [0; MAX_TF_SEPARATE_ATTRIBS];
            tf.primitives_written = 0;
        }
    }

    /// `glEndTransformFeedback()`.
    pub fn end_transform_feedback(&mut self) {
        let Some(tf) = self.bound_tf_mut() else {
            return;
        };
        if !tf.active {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        tf.active = false;
        tf.paused = false;
    }

    /// `glPauseTransformFeedback()`.
    pub fn pause_transform_feedback(&mut self) {
        let Some(tf) = self.bound_tf_mut() else {
            return;
        };
        if !tf.active || tf.paused {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        tf.paused = true;
    }

    /// `glResumeTransformFeedback()`.
    pub fn resume_transform_feedback(&mut self) {
        let current_program = self.current_program;
        let Some(tf) = self.bound_tf_mut() else {
            return;
        };
        if !tf.active || !tf.paused || current_program != Some(tf.program) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        tf.paused = false;
    }

    /// The bound transform feedback object for mutation, `None` when it is not an object.
    fn bound_tf_mut(&mut self) -> Option<&mut TfObject> {
        let bound = self.bound_transform_feedback;
        self.transform_feedbacks.get_mut(&bound)
    }

    /// True when the currently bound transform feedback object captures draws.
    pub(super) fn tf_capture_active(&self) -> bool {
        self.transform_feedbacks
            .get(&self.bound_transform_feedback)
            .is_some_and(TfObject::capturing)
    }

    /// True when the currently bound transform feedback object is active (paused or not).
    pub(super) fn tf_active(&self) -> bool {
        self.transform_feedbacks
            .get(&self.bound_transform_feedback)
            .is_some_and(|tf| tf.active)
    }

    /// True when `program` is the active transform feedback program of any object.
    pub(super) fn program_in_active_tf(&self, program: u32) -> bool {
        self.transform_feedbacks
            .values()
            .any(|tf| tf.active && tf.program == program)
    }

    /// Bindings of the currently bound and any active transform feedback objects.
    fn tf_bound_buffers(&self) -> [u32; MAX_TF_SEPARATE_ATTRIBS * 2] {
        let mut out = [0u32; MAX_TF_SEPARATE_ATTRIBS * 2];
        let mut count = 0;
        let mut add = |tf: &TfObject| {
            for binding in tf.bindings {
                if binding.buffer != 0
                    && !out[..count].contains(&binding.buffer)
                    && count < out.len()
                {
                    out[count] = binding.buffer;
                    count += 1;
                }
            }
        };
        if let Some(tf) = self.transform_feedbacks.get(&self.bound_transform_feedback) {
            add(tf);
        }
        for (id, tf) in &self.transform_feedbacks {
            if *id != self.bound_transform_feedback && tf.active {
                add(tf);
            }
        }
        out
    }

    /// True when any transform feedback object selected by `wanted` binds `id`.
    fn tf_binds_buffer(&self, id: u32, wanted: impl Fn(u32, &TfObject) -> bool) -> bool {
        self.transform_feedbacks.iter().any(|(object, tf)| {
            wanted(*object, tf) && tf.bindings.iter().any(|binding| binding.buffer == id)
        })
    }

    /// True when `id` is attached to an active transform feedback object.
    pub(super) fn buffer_in_active_tf(&self, id: u32) -> bool {
        self.tf_binds_buffer(id, |_, tf| tf.active)
    }

    /// True when `id` is attached to the bound or an active transform feedback object.
    pub(super) fn buffer_is_tf_bound(&self, id: u32) -> bool {
        let bound = self.bound_transform_feedback;
        self.tf_binds_buffer(id, |object, tf| object == bound || tf.active)
    }

    /// Every non-transform-feedback buffer binding point, in WebGL target order.
    fn other_buffer_bindings(&self) -> [u32; 6] {
        [
            self.bound_array_buffer,
            self.bound_uniform_buffer,
            self.bound_copy_read_buffer,
            self.bound_copy_write_buffer,
            self.bound_pixel_pack_buffer,
            self.bound_pixel_unpack_buffer,
        ]
    }

    /// True when `id` is bound to any non-transform-feedback binding point.
    pub(super) fn buffer_has_other_binding(&self, id: u32) -> bool {
        if id == 0 {
            return false;
        }
        if self.other_buffer_bindings().contains(&id) {
            return true;
        }
        if self
            .ubo_bindings
            .iter()
            .flatten()
            .any(|binding| binding.id == id)
        {
            return true;
        }
        // Only the currently bound VAO affects the current draw state; an unbound VAO
        // referencing this buffer must not block bufferData on a transform feedback target.
        self.vaos.get(&self.bound_vao).is_some_and(|vao| {
            vao.element_buffer == id
                || vao
                    .attribs
                    .iter()
                    .any(|attrib| attrib.buffer == id && attrib.enabled)
        })
    }

    /// Rejects a buffer mutation when the buffer is active in transform feedback or double-bound.
    pub(super) fn tf_buffer_mutation_blocked(&mut self, id: u32) -> bool {
        if self.buffer_in_active_tf(id)
            || (self.buffer_is_tf_bound(id) && self.buffer_has_other_binding(id))
        {
            self.set_error(constants::INVALID_OPERATION);
            return true;
        }
        false
    }

    /// True when a draw conflicts with a transform feedback buffer binding.
    fn tf_draw_conflict(&self) -> bool {
        let buffers = self.tf_bound_buffers();
        if buffers.iter().all(|&id| id == 0) {
            return false;
        }
        if let Some(vao) = self.vaos.get(&self.bound_vao) {
            for attrib in &vao.attribs {
                if attrib.enabled && attrib.buffer != 0 && buffers.contains(&attrib.buffer) {
                    return true;
                }
            }
        }
        if let Some(pid) = self.current_program {
            if let Some(program) = self.programs.get(&pid) {
                for binding in program.block_bindings.iter() {
                    let point = *binding as usize;
                    if let Some(Some(ubo)) = self.ubo_bindings.get(point) {
                        if buffers.contains(&ubo.id) {
                            return true;
                        }
                    }
                }
            }
        }
        if !self.tf_capture_active() {
            return false;
        }
        for id in self.other_buffer_bindings() {
            if id != 0 && buffers.contains(&id) {
                return true;
            }
        }
        if self
            .ubo_bindings
            .iter()
            .flatten()
            .any(|binding| buffers.contains(&binding.id))
        {
            return true;
        }
        if let Some(vao) = self.vaos.get(&self.bound_vao) {
            if vao.element_buffer != 0 && buffers.contains(&vao.element_buffer) {
                return true;
            }
        }
        false
    }

    /// Validates a draw against transform feedback and checks capture buffer capacity.
    /// Returns `false` with the GL error set when the draw must be skipped.
    pub(super) fn prepare_tf_draw(
        &mut self,
        primitive: PrimitiveMode,
        vertex_count: usize,
        instance_count: u32,
        indexed: bool,
    ) -> bool {
        if self.tf_draw_conflict() {
            self.set_error(constants::INVALID_OPERATION);
            return false;
        }
        if !self.tf_capture_active() {
            return true;
        }
        let Some(tf) = self.transform_feedbacks.get(&self.bound_transform_feedback) else {
            return true;
        };
        if indexed {
            self.set_error(constants::INVALID_OPERATION);
            return false;
        }
        if !tf_mode_compatible(tf.primitive_mode, primitive) {
            self.set_error(constants::INVALID_OPERATION);
            return false;
        }
        let Some(layout) = self
            .programs
            .get(&tf.program)
            .and_then(|program| program.tf_layout.as_ref())
        else {
            self.set_error(constants::INVALID_OPERATION);
            return false;
        };
        let per_instance = captured_vertex_count(primitive, vertex_count);
        let Some(total_vertices) = per_instance.checked_mul(instance_count as usize) else {
            self.set_error(constants::INVALID_OPERATION);
            return false;
        };
        let fits = primitive_fits(
            layout,
            &tf.bindings,
            &tf.write_offsets,
            total_vertices,
            &self.buffers,
        );
        if !fits {
            self.set_error(constants::INVALID_OPERATION);
            return false;
        }
        true
    }

    /// `glBeginQuery(target)`: starts one of the tracked query targets.
    pub fn begin_query(&mut self, target: u32) {
        match target {
            constants::TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN => {
                if self.tf_query_active {
                    self.set_error(constants::INVALID_OPERATION);
                    return;
                }
                self.tf_query_active = true;
                self.tf_primitives_written_counter = 0;
            }
            constants::ANY_SAMPLES_PASSED | constants::ANY_SAMPLES_PASSED_CONSERVATIVE => {
                if self.occlusion_query_active {
                    self.set_error(constants::INVALID_OPERATION);
                    return;
                }
                self.occlusion_query_active = true;
                self.occlusion_query_target = target;
                self.samples_passed_counter = 0;
            }
            _ => self.set_error(constants::INVALID_ENUM),
        }
    }

    /// `glEndQuery(target)`: finishes the active query for `target`.
    pub fn end_query(&mut self, target: u32) {
        match target {
            constants::TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN => {
                if !self.tf_query_active {
                    self.set_error(constants::INVALID_OPERATION);
                    return;
                }
                self.tf_query_active = false;
                self.tf_query_result = self.tf_primitives_written_counter;
            }
            constants::ANY_SAMPLES_PASSED | constants::ANY_SAMPLES_PASSED_CONSERVATIVE => {
                if !self.occlusion_query_active || self.occlusion_query_target != target {
                    self.set_error(constants::INVALID_OPERATION);
                    return;
                }
                self.occlusion_query_active = false;
                self.occlusion_query_result = u64::from(self.samples_passed_counter > 0);
            }
            _ => self.set_error(constants::INVALID_ENUM),
        }
    }

    /// Result of the last ended query for `target`.
    pub fn query_result(&self, target: u32) -> i32 {
        match target {
            constants::TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN => {
                self.tf_query_result.min(i32::MAX as u64) as i32
            }
            constants::ANY_SAMPLES_PASSED | constants::ANY_SAMPLES_PASSED_CONSERVATIVE => {
                self.occlusion_query_result as i32
            }
            _ => 0,
        }
    }

    /// `glGetIndexedParameter` for transform feedback and uniform buffer bindings.
    pub fn get_indexed_parameter(&mut self, target: u32, index: u32) -> ParameterValue {
        let (id, offset, size) = match target {
            constants::TRANSFORM_FEEDBACK_BUFFER_BINDING
            | constants::TRANSFORM_FEEDBACK_BUFFER_START
            | constants::TRANSFORM_FEEDBACK_BUFFER_SIZE => {
                if index as usize >= MAX_TF_SEPARATE_ATTRIBS {
                    self.set_error(constants::INVALID_VALUE);
                    return ParameterValue::Unsupported;
                }
                let binding = self
                    .transform_feedbacks
                    .get(&self.bound_transform_feedback)
                    .and_then(|tf| tf.bindings.get(index as usize).copied())
                    .unwrap_or_default();
                (
                    binding.buffer as usize,
                    binding.offset,
                    binding.size.unwrap_or(0),
                )
            }
            constants::UNIFORM_BUFFER_BINDING
            | constants::UNIFORM_BUFFER_START
            | constants::UNIFORM_BUFFER_SIZE => {
                if index as usize >= MAX_UBO_BINDINGS {
                    self.set_error(constants::INVALID_VALUE);
                    return ParameterValue::Unsupported;
                }
                let binding = self.ubo_bindings[index as usize];
                (
                    binding.map_or(0, |b| b.id as usize),
                    binding.map_or(0, |b| b.offset),
                    binding.and_then(|b| b.size).unwrap_or(0),
                )
            }
            _ => {
                self.set_error(constants::INVALID_ENUM);
                return ParameterValue::Unsupported;
            }
        };
        let value = match target {
            constants::TRANSFORM_FEEDBACK_BUFFER_BINDING | constants::UNIFORM_BUFFER_BINDING => id,
            constants::TRANSFORM_FEEDBACK_BUFFER_START | constants::UNIFORM_BUFFER_START => offset,
            _ => size,
        };
        ParameterValue::Int(value as i32)
    }
}
