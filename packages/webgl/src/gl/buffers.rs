// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Buffer objects, vertex arrays, and vertex attribute pointers.

use super::prelude::*;

impl GlContext {
    pub(super) fn buffer_for_target(&self, target: u32) -> u32 {
        match target {
            constants::ARRAY_BUFFER => self.bound_array_buffer,
            constants::ELEMENT_ARRAY_BUFFER => self
                .vaos
                .get(&self.bound_vao)
                .map_or(0, |v| v.element_buffer),
            constants::UNIFORM_BUFFER => self.bound_uniform_buffer,
            constants::COPY_READ_BUFFER => self.bound_copy_read_buffer,
            constants::COPY_WRITE_BUFFER => self.bound_copy_write_buffer,
            constants::PIXEL_PACK_BUFFER => self.bound_pixel_pack_buffer,
            constants::PIXEL_UNPACK_BUFFER => self.bound_pixel_unpack_buffer,
            constants::TRANSFORM_FEEDBACK_BUFFER => self.bound_transform_feedback_buffer,
            _ => 0,
        }
    }

    pub(super) fn is_buffer_target(target: u32) -> bool {
        matches!(
            target,
            constants::ARRAY_BUFFER
                | constants::ELEMENT_ARRAY_BUFFER
                | constants::UNIFORM_BUFFER
                | constants::COPY_READ_BUFFER
                | constants::COPY_WRITE_BUFFER
                | constants::PIXEL_PACK_BUFFER
                | constants::PIXEL_UNPACK_BUFFER
                | constants::TRANSFORM_FEEDBACK_BUFFER
        )
    }

    pub fn create_buffer(&mut self) -> u32 {
        if self.object_limit_reached() || !self.reserve_entry(size_of::<BufferObject>()) {
            return 0;
        }
        let id = self.alloc_id();
        self.buffers.insert(id, BufferObject::default());
        id
    }

    #[inline(never)]
    pub fn delete_buffer(&mut self, id: u32) {
        self.clip_cache.clear();
        // A deleted name is inert: only the first delete detaches the buffer from objects
        // that remain bound; non-bound VAOs and transform feedback objects keep it alive.
        if id == 0 || self.deferred_deleted_buffers.contains(&id) || !self.buffers.contains_key(&id)
        {
            return;
        }
        if let Some(vao) = self.vaos.get_mut(&self.bound_vao) {
            let mut touched = vao.element_buffer == id;
            if touched {
                vao.element_buffer = 0;
            }
            for attrib in &mut vao.attribs {
                if attrib.buffer == id {
                    attrib.buffer = 0;
                    touched = true;
                }
            }
            if touched {
                vao.layout_gen = vao.layout_gen.wrapping_add(1);
            }
        }
        // Deleting a buffer attached to the bound transform feedback object unbinds it there;
        // an unbound object keeps the buffer alive until it is deleted or unbound.
        let bound = self.bound_transform_feedback;
        if let Some(tf) = self.transform_feedbacks.get_mut(&bound) {
            for binding in &mut tf.bindings {
                if binding.buffer == id {
                    *binding = TfBinding::default();
                }
            }
        }
        let held_by_tf = self
            .transform_feedbacks
            .values()
            .any(|tf| tf.bindings.iter().any(|binding| binding.buffer == id));
        let held_by_vao = self
            .vaos
            .values()
            .any(|vao| Self::vao_references_buffer(vao, id));
        if held_by_tf || held_by_vao {
            if !self.deferred_deleted_buffers.contains(&id) {
                self.deferred_deleted_buffers.push(id);
            }
        } else {
            let removed = self.buffers.remove(&id).map_or(0, |b| buffer_bytes(&b));
            self.adjust_memory(removed, 0);
        }
        if self.bound_array_buffer == id {
            self.bound_array_buffer = 0;
        }
        if self.bound_uniform_buffer == id {
            self.bound_uniform_buffer = 0;
        }
        if self.bound_copy_read_buffer == id {
            self.bound_copy_read_buffer = 0;
        }
        if self.bound_copy_write_buffer == id {
            self.bound_copy_write_buffer = 0;
        }
        if self.bound_pixel_pack_buffer == id {
            self.bound_pixel_pack_buffer = 0;
        }
        if self.bound_pixel_unpack_buffer == id {
            self.bound_pixel_unpack_buffer = 0;
        }
        if self.bound_transform_feedback_buffer == id {
            self.bound_transform_feedback_buffer = 0;
        }
        for binding in self.ubo_bindings.iter_mut() {
            if binding.is_some_and(|b| b.id == id) {
                *binding = None;
            }
        }
        self.bump_ubo_generation();
    }

    /// True when a vertex array stores `id` as its element buffer or any attribute buffer.
    fn vao_references_buffer(vao: &VertexArray, id: u32) -> bool {
        vao.element_buffer == id || vao.attribs.iter().any(|attrib| attrib.buffer == id)
    }

    /// True when `id` has been deleted but a non-bound object still keeps it alive.
    fn buffer_name_deleted(&self, id: u32) -> bool {
        self.deferred_deleted_buffers.contains(&id)
    }

    /// True when `id` may bind to `target` under the WebGL target restrictions.
    fn buffer_target_kind_allowed(&mut self, id: u32, target: u32) -> bool {
        if id == 0 {
            return true;
        }
        let Some(buffer) = self.buffers.get(&id) else {
            self.set_error(constants::INVALID_OPERATION);
            return false;
        };
        let is_element = target == constants::ELEMENT_ARRAY_BUFFER;
        let is_copy = matches!(
            target,
            constants::COPY_READ_BUFFER | constants::COPY_WRITE_BUFFER
        );
        match buffer.bound_kind {
            Some(BufferTargetKind::Element) if !is_element && !is_copy => {
                self.set_error(constants::INVALID_OPERATION);
                false
            }
            Some(BufferTargetKind::Other) if is_element => {
                self.set_error(constants::INVALID_OPERATION);
                false
            }
            _ => true,
        }
    }

    /// Records the target class a successful binding assigns to `id`.
    fn record_buffer_target_kind(&mut self, id: u32, target: u32) {
        if id == 0 {
            return;
        }
        let is_element = target == constants::ELEMENT_ARRAY_BUFFER;
        let is_copy = matches!(
            target,
            constants::COPY_READ_BUFFER | constants::COPY_WRITE_BUFFER
        );
        let Some(buffer) = self.buffers.get_mut(&id) else {
            return;
        };
        buffer.bound_kind = if is_element {
            Some(BufferTargetKind::Element)
        } else if is_copy {
            buffer.bound_kind.or(Some(BufferTargetKind::Other))
        } else {
            Some(BufferTargetKind::Other)
        };
    }

    pub fn bind_buffer(&mut self, target: u32, id: u32) {
        if !Self::is_buffer_target(target) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        if id != 0 && (!self.buffers.contains_key(&id) || self.buffer_name_deleted(id)) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if !self.buffer_target_kind_allowed(id, target) {
            return;
        }
        self.record_buffer_target_kind(id, target);
        match target {
            constants::ARRAY_BUFFER => self.bound_array_buffer = id,
            constants::ELEMENT_ARRAY_BUFFER => {
                let mut replaced = 0;
                if let Some(vao) = self.vaos.get_mut(&self.bound_vao) {
                    if vao.element_buffer != id {
                        replaced = vao.element_buffer;
                        vao.element_buffer = id;
                    }
                }
                if replaced != 0 {
                    self.release_unreferenced_buffer(replaced);
                }
            }
            constants::UNIFORM_BUFFER => self.bound_uniform_buffer = id,
            constants::COPY_READ_BUFFER => self.bound_copy_read_buffer = id,
            constants::COPY_WRITE_BUFFER => self.bound_copy_write_buffer = id,
            constants::PIXEL_PACK_BUFFER => self.bound_pixel_pack_buffer = id,
            constants::PIXEL_UNPACK_BUFFER => self.bound_pixel_unpack_buffer = id,
            constants::TRANSFORM_FEEDBACK_BUFFER => self.bound_transform_feedback_buffer = id,
            _ => {}
        }
    }

    pub(super) fn reserve_buffer_growth(&mut self, id: u32, new_len: usize) -> bool {
        let (old, target) = self.buffers.get(&id).map_or((0, new_len), |b| {
            let cap = b.data.capacity();
            (cap, buffer_target_capacity(cap, new_len))
        });
        let used = self.memory_used_bytes();
        let projected = used.saturating_sub(old).saturating_add(target);
        if projected > self.max_memory_bytes {
            self.set_error(constants::OUT_OF_MEMORY);
            return false;
        }
        true
    }

    #[inline(never)]
    pub fn buffer_data(&mut self, target: u32, data: &[u8]) {
        if self.lost() {
            return;
        }
        if !Self::is_buffer_target(target) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let id = self.buffer_for_target(target);
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if self.tf_buffer_mutation_blocked(id) {
            return;
        }
        if !self.reserve_buffer_growth(id, data.len()) {
            return;
        }
        let old = self.buffers.get(&id).map_or(0, |b| b.data.capacity());
        let target_cap = buffer_target_capacity(old, data.len());
        if let Some(buffer) = self.buffers.get_mut(&id) {
            if buffer.data.capacity() != target_cap {
                buffer.data = Vec::with_capacity(target_cap);
            } else {
                buffer.data.clear();
            }
            buffer.data.extend_from_slice(data);
        }
        let new = self.buffers.get(&id).map_or(0, |b| b.data.capacity());
        self.adjust_memory(old, new);
        self.bump_buffer_version(id);
        self.note_buffer_mutation(id, target);
    }

    #[inline(never)]
    pub fn buffer_data_zeroed(&mut self, target: u32, size: usize) {
        if self.lost() {
            return;
        }
        if !Self::is_buffer_target(target) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let id = self.buffer_for_target(target);
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if self.tf_buffer_mutation_blocked(id) {
            return;
        }
        if !self.reserve_buffer_growth(id, size) {
            return;
        }
        let old = self.buffers.get(&id).map_or(0, |b| b.data.capacity());
        let target_cap = buffer_target_capacity(old, size);
        if let Some(buffer) = self.buffers.get_mut(&id) {
            if buffer.data.capacity() != target_cap {
                buffer.data = Vec::with_capacity(target_cap);
            } else {
                buffer.data.clear();
            }
            buffer.data.resize(size, 0);
        }
        let new = self.buffers.get(&id).map_or(0, |b| b.data.capacity());
        self.adjust_memory(old, new);
        self.bump_buffer_version(id);
        self.note_buffer_mutation(id, target);
    }

    #[inline(never)]
    pub fn buffer_sub_data(&mut self, target: u32, offset: usize, data: &[u8]) {
        if self.lost() {
            return;
        }
        if !Self::is_buffer_target(target) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let id = self.buffer_for_target(target);
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if self.tf_buffer_mutation_blocked(id) {
            return;
        }
        let Some(buffer) = self.buffers.get_mut(&id) else {
            self.set_error(constants::INVALID_OPERATION);
            return;
        };
        let end = offset.saturating_add(data.len());
        if end > buffer.data.len() {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        buffer.data[offset..end].copy_from_slice(data);
        self.bump_buffer_version(id);
        self.note_buffer_mutation(id, target);
    }

    /// `glGetBufferSubData`: copies a byte range of the bound buffer into `out`.
    pub fn get_buffer_sub_data(&mut self, target: u32, offset: usize, out: &mut [u8]) {
        if self.lost() {
            return;
        }
        if !Self::is_buffer_target(target) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let id = self.buffer_for_target(target);
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if self.tf_buffer_mutation_blocked(id) {
            return;
        }
        let Some(buffer) = self.buffers.get(&id) else {
            self.set_error(constants::INVALID_OPERATION);
            return;
        };
        let Some(end) = offset.checked_add(out.len()) else {
            self.set_error(constants::INVALID_VALUE);
            return;
        };
        if end > buffer.data.len() {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        out.copy_from_slice(&buffer.data[offset..end]);
    }

    pub fn copy_buffer_sub_data(
        &mut self,
        read_target: u32,
        write_target: u32,
        read_offset: usize,
        write_offset: usize,
        size: usize,
    ) {
        if self.lost() {
            return;
        }
        if !Self::is_buffer_target(read_target) || !Self::is_buffer_target(write_target) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let read_id = self.buffer_for_target(read_target);
        let write_id = self.buffer_for_target(write_target);
        if read_id == 0 || write_id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let read_element = self
            .buffers
            .get(&read_id)
            .is_some_and(|b| b.bound_kind == Some(BufferTargetKind::Element));
        let write_element = self
            .buffers
            .get(&write_id)
            .is_some_and(|b| b.bound_kind == Some(BufferTargetKind::Element));
        if read_element != write_element {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if self.tf_buffer_mutation_blocked(read_id) || self.tf_buffer_mutation_blocked(write_id) {
            return;
        }
        let Some(read_end) = read_offset.checked_add(size) else {
            self.set_error(constants::INVALID_VALUE);
            return;
        };
        let Some(write_end) = write_offset.checked_add(size) else {
            self.set_error(constants::INVALID_VALUE);
            return;
        };
        let read_len = self.buffers.get(&read_id).map_or(0, |b| b.data.len());
        let write_len = self.buffers.get(&write_id).map_or(0, |b| b.data.len());
        if read_end > read_len || write_end > write_len {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        if read_id == write_id {
            let overlaps = read_offset < write_end && write_offset < read_end;
            if overlaps {
                self.set_error(constants::INVALID_VALUE);
                return;
            }
            if let Some(buffer) = self.buffers.get_mut(&read_id) {
                buffer.data.copy_within(read_offset..read_end, write_offset);
            }
        } else {
            // Chunked so a large copy never allocates a second buffer-sized scratch.
            const CHUNK: usize = 64 * 1024;
            let mut scratch = [0u8; CHUNK];
            let mut copied = 0;
            while copied < size {
                let n = (size - copied).min(CHUNK);
                if let Some(buffer) = self.buffers.get(&read_id) {
                    scratch[..n].copy_from_slice(
                        &buffer.data[read_offset + copied..read_offset + copied + n],
                    );
                }
                if let Some(buffer) = self.buffers.get_mut(&write_id) {
                    buffer.data[write_offset + copied..write_offset + copied + n]
                        .copy_from_slice(&scratch[..n]);
                }
                copied += n;
            }
        }
        self.note_buffer_mutation(write_id, write_target);
        self.bump_buffer_version(write_id);
    }

    pub fn bind_buffer_base(&mut self, target: u32, index: u32, id: u32) {
        match target {
            constants::UNIFORM_BUFFER => {
                if index as usize >= MAX_UBO_BINDINGS {
                    self.set_error(constants::INVALID_VALUE);
                    return;
                }
                if id == 0 {
                    self.bound_uniform_buffer = 0;
                    self.ubo_bindings[index as usize] = None;
                    self.bump_ubo_generation();
                    return;
                }
                if !self.buffers.contains_key(&id) || self.buffer_name_deleted(id) {
                    self.set_error(constants::INVALID_OPERATION);
                    return;
                }
                if !self.buffer_target_kind_allowed(id, target) {
                    return;
                }
                self.record_buffer_target_kind(id, target);
                self.bound_uniform_buffer = id;
                // Resolve live buffer length at draw time so later `bufferData` growth is seen.
                self.ubo_bindings[index as usize] = Some(UboBinding {
                    id,
                    offset: 0,
                    size: None,
                });
                self.bump_ubo_generation();
            }
            constants::TRANSFORM_FEEDBACK_BUFFER => {
                if index as usize >= MAX_TF_SEPARATE_ATTRIBS {
                    self.set_error(constants::INVALID_VALUE);
                    return;
                }
                if self.tf_active() {
                    self.set_error(constants::INVALID_OPERATION);
                    return;
                }
                if id != 0 && (!self.buffers.contains_key(&id) || self.buffer_name_deleted(id)) {
                    self.set_error(constants::INVALID_OPERATION);
                    return;
                }
                if !self.buffer_target_kind_allowed(id, target) {
                    return;
                }
                self.record_buffer_target_kind(id, target);
                self.bound_transform_feedback_buffer = id;
                let bound = self.bound_transform_feedback;
                if let Some(tf) = self.transform_feedbacks.get_mut(&bound) {
                    tf.bindings[index as usize] = if id == 0 {
                        TfBinding::default()
                    } else {
                        TfBinding {
                            buffer: id,
                            offset: 0,
                            size: None,
                        }
                    };
                }
            }
            _ => self.set_error(constants::INVALID_ENUM),
        }
    }

    pub fn bind_buffer_range(
        &mut self,
        target: u32,
        index: u32,
        id: u32,
        offset: usize,
        size: usize,
    ) {
        match target {
            constants::UNIFORM_BUFFER => {
                if index as usize >= MAX_UBO_BINDINGS {
                    self.set_error(constants::INVALID_VALUE);
                    return;
                }
                if id == 0 {
                    self.bound_uniform_buffer = 0;
                    self.ubo_bindings[index as usize] = None;
                    self.bump_ubo_generation();
                    return;
                }
                if !self.buffers.contains_key(&id) {
                    self.set_error(constants::INVALID_OPERATION);
                    return;
                }
                if self.buffer_name_deleted(id) {
                    self.set_error(constants::INVALID_OPERATION);
                    return;
                }
                // The buffer size is resolved at draw time, so a small or empty store is legal.
                if size == 0
                    || size > i32::MAX as usize
                    || offset > i32::MAX as usize
                    || !offset.is_multiple_of(UNIFORM_BUFFER_OFFSET_ALIGNMENT as usize)
                {
                    self.set_error(constants::INVALID_VALUE);
                    return;
                }
                if !self.buffer_target_kind_allowed(id, target) {
                    return;
                }
                self.record_buffer_target_kind(id, target);
                self.bound_uniform_buffer = id;
                self.ubo_bindings[index as usize] = Some(UboBinding {
                    id,
                    offset,
                    size: Some(size),
                });
                self.bump_ubo_generation();
            }
            constants::TRANSFORM_FEEDBACK_BUFFER => {
                if index as usize >= MAX_TF_SEPARATE_ATTRIBS {
                    self.set_error(constants::INVALID_VALUE);
                    return;
                }
                if self.tf_active() {
                    self.set_error(constants::INVALID_OPERATION);
                    return;
                }
                if id == 0 {
                    self.bound_transform_feedback_buffer = 0;
                    let bound = self.bound_transform_feedback;
                    if let Some(tf) = self.transform_feedbacks.get_mut(&bound) {
                        tf.bindings[index as usize] = TfBinding::default();
                    }
                    return;
                }
                if !offset.is_multiple_of(4)
                    || !size.is_multiple_of(4)
                    || size == 0
                    || size > i32::MAX as usize
                    || offset > i32::MAX as usize
                {
                    self.set_error(constants::INVALID_VALUE);
                    return;
                }
                if !self.buffers.contains_key(&id) || self.buffer_name_deleted(id) {
                    self.set_error(constants::INVALID_OPERATION);
                    return;
                }
                if !self.buffer_target_kind_allowed(id, target) {
                    return;
                }
                self.record_buffer_target_kind(id, target);
                self.bound_transform_feedback_buffer = id;
                let bound = self.bound_transform_feedback;
                if let Some(tf) = self.transform_feedbacks.get_mut(&bound) {
                    tf.bindings[index as usize] = TfBinding {
                        buffer: id,
                        offset,
                        size: Some(size),
                    };
                }
            }
            _ => self.set_error(constants::INVALID_ENUM),
        }
    }

    pub fn create_vertex_array(&mut self) -> u32 {
        if self.object_limit_reached() || !self.reserve_entry(size_of::<VertexArray>()) {
            return 0;
        }
        let id = self.alloc_id();
        let mut vao = VertexArray::default();
        for (attrib, generic) in vao.attribs.iter_mut().zip(self.generic_attribs.iter()) {
            attrib.generic = *generic;
        }
        self.vaos.insert(id, vao);
        id
    }

    pub fn delete_vertex_array(&mut self, id: u32) {
        if id == 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if let Some(vao) = self.vaos.remove(&id) {
            self.adjust_memory(size_of::<VertexArray>(), 0);
            let mut refs = [0u32; MAX_VERTEX_ATTRIBS + 1];
            let mut count = 0usize;
            if vao.element_buffer != 0 {
                refs[count] = vao.element_buffer;
                count += 1;
            }
            for attrib in &vao.attribs {
                if attrib.buffer != 0 && !refs[..count].contains(&attrib.buffer) {
                    refs[count] = attrib.buffer;
                    count += 1;
                }
            }
            for &buffer in &refs[..count] {
                self.release_unreferenced_buffer(buffer);
            }
        }
        if self.bound_vao == id {
            self.bound_vao = 0;
        }
    }

    pub fn bind_vertex_array(&mut self, id: u32) {
        if id != 0 && !self.vaos.contains_key(&id) {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        self.bound_vao = id;
    }

    pub fn enable_vertex_attrib_array(&mut self, loc: u32) {
        match self.current_vao_attrib_mut(loc) {
            Some(attrib) => attrib.enabled = true,
            None => self.set_error(constants::INVALID_VALUE),
        }
    }

    pub fn disable_vertex_attrib_array(&mut self, loc: u32) {
        match self.current_vao_attrib_mut(loc) {
            Some(attrib) => attrib.enabled = false,
            None => self.set_error(constants::INVALID_VALUE),
        }
    }

    pub(super) fn current_vao_attrib_mut(&mut self, loc: u32) -> Option<&mut VertexAttrib> {
        if loc as usize >= MAX_VERTEX_ATTRIBS {
            return None;
        }
        let vao = self.vaos.get_mut(&self.bound_vao)?;
        vao.layout_gen = vao.layout_gen.wrapping_add(1);
        Some(&mut vao.attribs[loc as usize])
    }

    pub fn vertex_attrib_pointer(
        &mut self,
        loc: u32,
        size: i32,
        ty: u32,
        normalized: bool,
        stride: i32,
        offset: usize,
    ) {
        self.write_attrib_pointer(
            loc,
            size,
            ty,
            normalized,
            stride,
            offset,
            AttribPointer::Float,
        );
    }

    pub fn vertex_attrib_i_pointer(
        &mut self,
        loc: u32,
        size: i32,
        ty: u32,
        stride: i32,
        offset: usize,
    ) {
        self.write_attrib_pointer(loc, size, ty, false, stride, offset, AttribPointer::Integer);
    }

    /// Shared body of `vertexAttribPointer` and `vertexAttribIPointer`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn write_attrib_pointer(
        &mut self,
        loc: u32,
        size: i32,
        ty: u32,
        normalized: bool,
        stride: i32,
        offset: usize,
        kind: AttribPointer,
    ) {
        if !(1..=4).contains(&size) || !(0..=255).contains(&stride) {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        if kind == AttribPointer::Integer
            && !matches!(
                ty,
                constants::BYTE
                    | constants::UNSIGNED_BYTE
                    | constants::SHORT
                    | constants::UNSIGNED_SHORT
                    | constants::INT
                    | constants::UNSIGNED_INT
            )
        {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let Some(component_size) = type_size(ty) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if self.api == GlApi::WebGl1
            && matches!(
                ty,
                constants::INT
                    | constants::UNSIGNED_INT
                    | constants::HALF_FLOAT
                    | constants::INT_2_10_10_10_REV
                    | constants::UNSIGNED_INT_2_10_10_10_REV
            )
        {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        // Packed 2_10_10_10 attributes require a full four-component pointer.
        if matches!(
            ty,
            constants::INT_2_10_10_10_REV | constants::UNSIGNED_INT_2_10_10_10_REV
        ) && size != 4
        {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        if self.bound_array_buffer == 0 && offset != 0 {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        // An offset past the context budget can never address a live buffer; catching it also
        // rejects a negative JS offset that wrapped into a positive u32 before reaching here.
        if offset > self.max_memory_bytes {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        // WebGL spec §6.14: offset and stride must be multiples of the component size.
        if !offset.is_multiple_of(component_size)
            || !(stride as usize).is_multiple_of(component_size)
        {
            self.set_error(constants::INVALID_OPERATION);
            return;
        }
        let buffer = self.bound_array_buffer;
        let generic = self
            .generic_attribs
            .get(loc as usize)
            .copied()
            .unwrap_or(VertexAttrib::DEFAULT.generic);
        let replaced = match self.current_vao_attrib_mut(loc) {
            Some(attrib) => {
                let old = attrib.buffer;
                *attrib = VertexAttrib {
                    enabled: attrib.enabled,
                    size,
                    ty,
                    normalized,
                    stride,
                    offset,
                    divisor: attrib.divisor,
                    buffer,
                    integer: kind == AttribPointer::Integer,
                    generic,
                };
                old
            }
            None => {
                self.set_error(constants::INVALID_VALUE);
                return;
            }
        };
        if replaced != 0 && replaced != buffer {
            self.release_unreferenced_buffer(replaced);
        }
    }

    pub fn vertex_attrib_divisor(&mut self, loc: u32, divisor: u32) {
        match self.current_vao_attrib_mut(loc) {
            Some(attrib) => attrib.divisor = divisor,
            None => self.set_error(constants::INVALID_VALUE),
        }
    }

    fn set_generic_attrib(&mut self, loc: u32, value: [f32; 4], class: AttribClass) {
        if loc as usize >= MAX_VERTEX_ATTRIBS {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        self.generic_attribs[loc as usize] = value;
        self.generic_classes[loc as usize] = class;
        // Generic values are context state; keep the legacy per-VAO field readable by
        // `getVertexAttrib` in sync and invalidate resolved-attribute caches.
        for vao in self.vaos.values_mut() {
            vao.attribs[loc as usize].generic = value;
            vao.layout_gen = vao.layout_gen.wrapping_add(1);
        }
    }

    pub fn vertex_attrib_4f(&mut self, loc: u32, x: f32, y: f32, z: f32, w: f32) {
        self.set_generic_attrib(loc, [x, y, z, w], AttribClass::Float);
    }

    /// `glVertexAttribI4i`: the integer generic value is stored as raw 32-bit lane bits.
    pub fn vertex_attrib_i4i(&mut self, loc: u32, x: i32, y: i32, z: i32, w: i32) {
        self.set_generic_attrib(
            loc,
            [
                f32::from_bits(x as u32),
                f32::from_bits(y as u32),
                f32::from_bits(z as u32),
                f32::from_bits(w as u32),
            ],
            AttribClass::SignedInt,
        );
    }

    /// `glVertexAttribI4ui`: the unsigned generic value is stored as raw 32-bit lane bits.
    pub fn vertex_attrib_i4ui(&mut self, loc: u32, x: u32, y: u32, z: u32, w: u32) {
        self.set_generic_attrib(
            loc,
            [
                f32::from_bits(x),
                f32::from_bits(y),
                f32::from_bits(z),
                f32::from_bits(w),
            ],
            AttribClass::UnsignedInt,
        );
    }
}
