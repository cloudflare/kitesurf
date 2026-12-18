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

    /// True when any indexed binding holds a non-zero buffer.
    pub fn has_any_binding(&self) -> bool {
        self.bindings.iter().any(|binding| binding.buffer != 0)
    }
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
    let mut info = Vec::with_capacity(varyings.len());
    let mut covered: Vec<(u16, u16)> = Vec::with_capacity(varyings.len());
    let mut seen: Vec<&str> = Vec::with_capacity(varyings.len());
    let mut interleaved_floats = 0usize;
    for name in varyings {
        if seen.contains(&name.as_str()) {
            return Err(format!("duplicate transform feedback varying '{name}'"));
        }
        seen.push(name.as_str());
        let entry = match name.as_str() {
            "gl_Position" => TfVaryingInfo {
                name: name.clone(),
                ty: GlType::Vec4.gl_enum(),
                size: 1,
                clip_float: 0,
                components: 4,
                is_int: false,
            },
            "gl_PointSize" => TfVaryingInfo {
                name: name.clone(),
                ty: GlType::Float.gl_enum(),
                size: 1,
                clip_float: 4,
                components: 1,
                is_int: false,
            },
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

/// Resolves one user varying name, supporting whole arrays and `arr[i]` elements.
#[inline(never)]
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
        return Ok(TfVaryingInfo {
            name: name.to_string(),
            ty,
            size: 1,
            clip_float: base_slot.saturating_add(offset),
            components: elem_components as u8,
            is_int,
        });
    }
    let components = elem_components.saturating_mul(array_len as usize);
    if components > u8::MAX as usize {
        return Err(format!(
            "transform feedback varying '{name}' needs too many components"
        ));
    }
    Ok(TfVaryingInfo {
        name: name.to_string(),
        ty,
        size: array_len as i32,
        clip_float: base_slot,
        components: components as u8,
        is_int,
    })
}

/// Vertices one instance contributes to the capture for `primitive`.
pub(super) fn captured_vertex_count(primitive: PrimitiveMode, vertex_count: usize) -> usize {
    match primitive {
        PrimitiveMode::Points => vertex_count,
        PrimitiveMode::Lines => vertex_count / 2 * 2,
        PrimitiveMode::LineStrip | PrimitiveMode::LineLoop => {
            if vertex_count > 1 {
                match primitive {
                    PrimitiveMode::LineLoop => vertex_count.saturating_mul(2),
                    _ => (vertex_count - 1).saturating_mul(2),
                }
            } else {
                0
            }
        }
        PrimitiveMode::Triangles => vertex_count / 3 * 3,
        PrimitiveMode::TriangleStrip | PrimitiveMode::TriangleFan => {
            if vertex_count > 2 {
                (vertex_count - 2).saturating_mul(3)
            } else {
                0
            }
        }
    }
}

/// The four bindings an active layout writes, and the floats per captured vertex for each.
fn layout_writes(layout: &TfLayout) -> [(usize, usize); MAX_TF_SEPARATE_ATTRIBS] {
    let mut writes = [(0usize, 0usize); MAX_TF_SEPARATE_ATTRIBS];
    match layout.mode {
        TfBufferMode::Interleaved => {
            writes[0] = (0, layout.interleaved_floats);
        }
        TfBufferMode::Separate => {
            for (index, varying) in layout.varyings.iter().enumerate() {
                if index < MAX_TF_SEPARATE_ATTRIBS {
                    writes[index] = (index, varying.components as usize);
                }
            }
        }
    }
    writes
}

/// Bytes each used binding needs for `vertices` captured vertices, `None` on overflow.
pub(super) fn required_tf_bytes(
    layout: &TfLayout,
    vertices: usize,
) -> Option<[usize; MAX_TF_SEPARATE_ATTRIBS]> {
    let mut needed = [0usize; MAX_TF_SEPARATE_ATTRIBS];
    for (slot, (binding, floats)) in layout_writes(layout).into_iter().enumerate() {
        if floats == 0 {
            continue;
        }
        if binding != slot || binding >= MAX_TF_SEPARATE_ATTRIBS {
            return None;
        }
        needed[binding] = vertices
            .checked_mul(floats)?
            .checked_mul(size_of::<f32>())?;
    }
    Some(needed)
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

/// The bit pattern of one integer lane: whole finite values wrap through `i64` into 32 bits and
/// non-finite values become 0, matching the shader VM's `int_lane` model. Integer attributes
/// past f32's 24-bit precision arrive as their raw bit pattern instead.
fn integer_lane_bits(value: f32) -> u32 {
    if !value.is_finite() {
        return 0;
    }
    if value.fract() == 0.0 && value.abs() <= 4_294_967_296.0 {
        (value as i64) as u32
    } else {
        value.to_bits()
    }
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
            i32::from(value != 0.0).to_le_bytes()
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
    for (slot, (binding, floats)) in layout_writes(layout).into_iter().enumerate() {
        if floats == 0 {
            continue;
        }
        if binding != slot {
            return false;
        }
        let Some(entry) = bindings.get(binding) else {
            return false;
        };
        if entry.buffer == 0 {
            return false;
        }
        let Some(buffer) = buffers.get(&entry.buffer) else {
            return false;
        };
        let Some(range) = tf_binding_size(entry, buffer.data.len()) else {
            return false;
        };
        let Some(need) = vertices
            .checked_mul(floats)
            .and_then(|floats| floats.checked_mul(size_of::<f32>()))
        else {
            return false;
        };
        let Some(offset) = write_offsets
            .get(binding)
            .copied()
            .and_then(|written| written.checked_add(need))
        else {
            return false;
        };
        if offset > range {
            return false;
        }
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
    match layout.mode {
        TfBufferMode::Interleaved => {
            let binding = tf.bindings[0];
            let start_offset = tf.write_offsets[0];
            let Some(buffer) = buffers.get_mut(&binding.buffer) else {
                return false;
            };
            let mut at = binding.offset + start_offset;
            for &position in local {
                let Some(row) = base_row
                    .checked_add(position)
                    .and_then(|row| row.checked_mul(clip_stride))
                else {
                    return false;
                };
                for varying in &layout.varyings {
                    let first = row + varying.clip_float as usize;
                    for component in 0..varying.components as usize {
                        let value = clip_verts.get(first + component).copied().unwrap_or(0.0);
                        let mut bytes = [0u8; 4];
                        encode_varying_component(varying, value, &mut bytes);
                        let Some(dst) = buffer.data.get_mut(at..at + 4) else {
                            return false;
                        };
                        dst.copy_from_slice(&bytes);
                        at += 4;
                    }
                }
            }
            let written = at - binding.offset;
            tf.write_offsets[0] = written;
        }
        TfBufferMode::Separate => {
            for (index, varying) in layout.varyings.iter().enumerate() {
                if index >= MAX_TF_SEPARATE_ATTRIBS {
                    break;
                }
                let binding = tf.bindings[index];
                let start_offset = tf.write_offsets[index];
                let Some(buffer) = buffers.get_mut(&binding.buffer) else {
                    return false;
                };
                let mut at = binding.offset + start_offset;
                for &position in local {
                    let Some(row) = base_row
                        .checked_add(position)
                        .and_then(|row| row.checked_mul(clip_stride))
                    else {
                        return false;
                    };
                    let first = row + varying.clip_float as usize;
                    for component in 0..varying.components as usize {
                        let value = clip_verts.get(first + component).copied().unwrap_or(0.0);
                        let mut bytes = [0u8; 4];
                        encode_varying_component(varying, value, &mut bytes);
                        let Some(dst) = buffer.data.get_mut(at..at + 4) else {
                            return false;
                        };
                        dst.copy_from_slice(&bytes);
                        at += 4;
                    }
                }
                let written = at - binding.offset;
                tf.write_offsets[index] = written;
            }
        }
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
    let mut written = 0u64;
    'instances: for instance in 0..instance_count {
        let base_row = instance.saturating_mul(vertex_count);
        match draw_mode {
            PrimitiveMode::Points => {
                for i in 0..vertex_count {
                    if !write_primitive(
                        layout,
                        tf,
                        buffers,
                        clip_verts,
                        clip_stride,
                        base_row,
                        &[i],
                    ) {
                        break 'instances;
                    }
                    written += 1;
                }
            }
            PrimitiveMode::Lines => {
                for i in (0..vertex_count.saturating_sub(1)).step_by(2) {
                    if !write_primitive(
                        layout,
                        tf,
                        buffers,
                        clip_verts,
                        clip_stride,
                        base_row,
                        &[i, i + 1],
                    ) {
                        break 'instances;
                    }
                    written += 1;
                }
            }
            PrimitiveMode::LineStrip => {
                for i in 0..vertex_count.saturating_sub(1) {
                    if !write_primitive(
                        layout,
                        tf,
                        buffers,
                        clip_verts,
                        clip_stride,
                        base_row,
                        &[i, i + 1],
                    ) {
                        break 'instances;
                    }
                    written += 1;
                }
            }
            PrimitiveMode::LineLoop => {
                if vertex_count > 1 {
                    for i in 0..vertex_count {
                        let next = (i + 1) % vertex_count;
                        if !write_primitive(
                            layout,
                            tf,
                            buffers,
                            clip_verts,
                            clip_stride,
                            base_row,
                            &[i, next],
                        ) {
                            break 'instances;
                        }
                        written += 1;
                    }
                }
            }
            PrimitiveMode::Triangles => {
                for i in (0..vertex_count.saturating_sub(2)).step_by(3) {
                    if !write_primitive(
                        layout,
                        tf,
                        buffers,
                        clip_verts,
                        clip_stride,
                        base_row,
                        &[i, i + 1, i + 2],
                    ) {
                        break 'instances;
                    }
                    written += 1;
                }
            }
            PrimitiveMode::TriangleStrip => {
                for i in 0..vertex_count.saturating_sub(2) {
                    let verts = if i % 2 == 0 {
                        [i, i + 1, i + 2]
                    } else {
                        [i + 1, i, i + 2]
                    };
                    if !write_primitive(
                        layout,
                        tf,
                        buffers,
                        clip_verts,
                        clip_stride,
                        base_row,
                        &verts,
                    ) {
                        break 'instances;
                    }
                    written += 1;
                }
            }
            PrimitiveMode::TriangleFan => {
                for i in 0..vertex_count.saturating_sub(2) {
                    if !write_primitive(
                        layout,
                        tf,
                        buffers,
                        clip_verts,
                        clip_stride,
                        base_row,
                        &[0, i + 1, i + 2],
                    ) {
                        break 'instances;
                    }
                    written += 1;
                }
            }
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
        let Some(tf) = self.transform_feedbacks.remove(&id) else {
            return true;
        };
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
    pub(super) fn release_unreferenced_buffer(&mut self, id: u32) {
        if !self.deferred_deleted_buffers.contains(&id) {
            return;
        }
        let still_referenced = self
            .transform_feedbacks
            .values()
            .any(|tf| tf.bindings.iter().any(|binding| binding.buffer == id))
            || self.vaos.values().any(|vao| {
                vao.element_buffer == id || vao.attribs.iter().any(|attrib| attrib.buffer == id)
            });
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
        let added: usize = varyings
            .iter()
            .map(|name| name.len() + size_of::<String>())
            .sum();
        let replaced: usize = entry
            .pending_tf_varyings
            .iter()
            .map(|name| name.len() + size_of::<String>())
            .sum();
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
        let Some(pid) = self.current_program else {
            self.set_error(constants::INVALID_OPERATION);
            return;
        };
        let Some(layout) = self
            .programs
            .get(&pid)
            .filter(|program| program.linked)
            .and_then(|program| program.tf_layout.as_ref())
        else {
            self.set_error(constants::INVALID_OPERATION);
            return;
        };
        if layout.varyings.is_empty() {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let write = layout_writes(layout);
        let mut used_buffers = [0u32; MAX_TF_SEPARATE_ATTRIBS];
        let mut used_count = 0;
        let Some(tf) = self.transform_feedbacks.get(&self.bound_transform_feedback) else {
            return;
        };
        for (binding, floats) in write {
            if floats == 0 {
                continue;
            }
            let Some(entry) = tf.bindings.get(binding) else {
                self.set_error(constants::INVALID_OPERATION);
                return;
            };
            if entry.buffer == 0 || !self.buffers.contains_key(&entry.buffer) {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
            if used_buffers[..used_count].contains(&entry.buffer) {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
            used_buffers[used_count] = entry.buffer;
            used_count += 1;
        }
        // A buffer bound to two indexed slots of the same object is never legal.
        let mut seen = [0u32; MAX_TF_SEPARATE_ATTRIBS];
        let mut seen_count = 0;
        for binding in tf.bindings {
            if binding.buffer == 0 {
                continue;
            }
            if seen[..seen_count].contains(&binding.buffer) {
                self.set_error(constants::INVALID_OPERATION);
                return;
            }
            if let Some(slot) = seen.get_mut(seen_count) {
                *slot = binding.buffer;
                seen_count += 1;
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
        let Some(tf) = self
            .transform_feedbacks
            .get_mut(&self.bound_transform_feedback)
        else {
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
        let Some(tf) = self
            .transform_feedbacks
            .get_mut(&self.bound_transform_feedback)
        else {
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
        let Some(tf) = self
            .transform_feedbacks
            .get_mut(&self.bound_transform_feedback)
        else {
            return;
        };
        if !tf.active || !tf.paused || self.current_program != Some(tf.program) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        tf.paused = false;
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

    /// True when `id` is attached to an active transform feedback object.
    pub(super) fn buffer_in_active_tf(&self, id: u32) -> bool {
        self.transform_feedbacks
            .values()
            .any(|tf| tf.active && tf.bindings.iter().any(|binding| binding.buffer == id))
    }

    /// True when `id` is attached to the bound or an active transform feedback object.
    pub(super) fn buffer_is_tf_bound(&self, id: u32) -> bool {
        self.transform_feedbacks.iter().any(|(object, tf)| {
            (*object == self.bound_transform_feedback || tf.active)
                && tf.bindings.iter().any(|binding| binding.buffer == id)
        })
    }

    /// True when `id` is bound to any non-transform-feedback binding point.
    pub(super) fn buffer_has_other_binding(&self, id: u32) -> bool {
        if id == 0 {
            return false;
        }
        if self.bound_array_buffer == id
            || self.bound_uniform_buffer == id
            || self.bound_copy_read_buffer == id
            || self.bound_copy_write_buffer == id
            || self.bound_pixel_pack_buffer == id
            || self.bound_pixel_unpack_buffer == id
        {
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
        let any_bound = self
            .transform_feedbacks
            .get(&self.bound_transform_feedback)
            .is_some_and(TfObject::has_any_binding);
        let any_active = self
            .transform_feedbacks
            .values()
            .any(|tf| tf.active && tf.has_any_binding());
        if !any_bound && !any_active {
            return false;
        }
        let buffers = self.tf_bound_buffers();
        if let Some(vao) = self.vaos.get(&self.bound_vao) {
            for attrib in &vao.attribs {
                if attrib.enabled
                    && attrib.buffer != 0
                    && buffers[..buffers.len()].contains(&attrib.buffer)
                {
                    return true;
                }
            }
        }
        if let Some(pid) = self.current_program {
            if let Some(program) = self.programs.get(&pid) {
                for binding in program.block_bindings.iter() {
                    let point = *binding as usize;
                    if let Some(Some(ubo)) = self.ubo_bindings.get(point) {
                        if buffers[..buffers.len()].contains(&ubo.id) {
                            return true;
                        }
                    }
                }
            }
        }
        if !self.tf_capture_active() {
            return false;
        }
        let other_bindings = [
            self.bound_array_buffer,
            self.bound_uniform_buffer,
            self.bound_copy_read_buffer,
            self.bound_copy_write_buffer,
            self.bound_pixel_pack_buffer,
            self.bound_pixel_unpack_buffer,
        ];
        for id in other_bindings {
            if id != 0 && buffers[..buffers.len()].contains(&id) {
                return true;
            }
        }
        if self
            .ubo_bindings
            .iter()
            .flatten()
            .any(|binding| buffers[..buffers.len()].contains(&binding.id))
        {
            return true;
        }
        if let Some(vao) = self.vaos.get(&self.bound_vao) {
            if vao.element_buffer != 0 && buffers[..buffers.len()].contains(&vao.element_buffer) {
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
        let Some(needed) = required_tf_bytes(layout, total_vertices) else {
            self.set_error(constants::INVALID_OPERATION);
            return false;
        };
        let write = layout_writes(layout);
        for (binding, floats) in write {
            if floats == 0 {
                continue;
            }
            let entry = tf.bindings[binding];
            if entry.buffer == 0 {
                self.set_error(constants::INVALID_OPERATION);
                return false;
            }
            let Some(buffer) = self.buffers.get(&entry.buffer) else {
                self.set_error(constants::INVALID_OPERATION);
                return false;
            };
            let Some(range) = tf_binding_size(&entry, buffer.data.len()) else {
                self.set_error(constants::INVALID_OPERATION);
                return false;
            };
            let remaining = range.saturating_sub(tf.write_offsets[binding]);
            if needed[binding] > remaining {
                self.set_error(constants::INVALID_OPERATION);
                return false;
            }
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
        let tf = self.transform_feedbacks.get(&self.bound_transform_feedback);
        match target {
            constants::TRANSFORM_FEEDBACK_BUFFER_BINDING
            | constants::TRANSFORM_FEEDBACK_BUFFER_START
            | constants::TRANSFORM_FEEDBACK_BUFFER_SIZE => {
                if index as usize >= MAX_TF_SEPARATE_ATTRIBS {
                    self.set_error(constants::INVALID_VALUE);
                    return ParameterValue::Unsupported;
                }
                let binding = tf
                    .and_then(|tf| tf.bindings.get(index as usize).copied())
                    .unwrap_or_default();
                match target {
                    constants::TRANSFORM_FEEDBACK_BUFFER_BINDING => {
                        ParameterValue::Int(binding.buffer as i32)
                    }
                    constants::TRANSFORM_FEEDBACK_BUFFER_START => {
                        ParameterValue::Int(binding.offset as i32)
                    }
                    _ => ParameterValue::Int(binding.size.unwrap_or(0) as i32),
                }
            }
            constants::UNIFORM_BUFFER_BINDING
            | constants::UNIFORM_BUFFER_START
            | constants::UNIFORM_BUFFER_SIZE => {
                if index as usize >= MAX_UBO_BINDINGS {
                    self.set_error(constants::INVALID_VALUE);
                    return ParameterValue::Unsupported;
                }
                let binding = self.ubo_bindings[index as usize];
                match target {
                    constants::UNIFORM_BUFFER_BINDING => {
                        ParameterValue::Int(binding.map_or(0, |b| b.id as i32))
                    }
                    constants::UNIFORM_BUFFER_START => {
                        ParameterValue::Int(binding.map_or(0, |b| b.offset as i32))
                    }
                    _ => ParameterValue::Int(binding.and_then(|b| b.size).unwrap_or(0) as i32),
                }
            }
            _ => {
                self.set_error(constants::INVALID_ENUM);
                ParameterValue::Unsupported
            }
        }
    }
}
