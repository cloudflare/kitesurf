// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Buffers and views whose bytes live in the host.

use rustc_hash::FxHashMap;
use rustc_hash::FxHashSet;

use super::trim::trim_map;
use crate::host::HostHandle;
use crate::value::ObjectId;

const ENTRY_BYTES: usize = 32;
/// An embedder has a handle for every wrapper, the way back from it, and an entry in the map from
/// its own objects. By its cell alone, three times as many dead wrappers would pile up.
const WRAPPER_BYTES: usize = 64;

/// Host handle, cached byte length, and view ids for an external ArrayBuffer.
#[derive(Clone, Debug)]
pub(crate) struct ExternalBuffer {
    pub handle: HostHandle,
    pub len: u32,
    pub views: FxHashSet<ObjectId>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ExternalView {
    pub handle: HostHandle,
    pub object: ObjectId,
    pub buffer: ObjectId,
}

/// External entries by arena slot. `bytes` includes what the host keeps alive for them, so that
/// small wrappers of large buffers still lead to a collection.
#[derive(Clone, Debug, Default)]
pub(crate) struct ExternalBinary {
    buffers: FxHashMap<u32, ExternalBuffer>,
    views: FxHashMap<u32, ExternalView>,
    bytes: usize,
    wrappers: usize,
    code: usize,
}

impl ExternalBinary {
    #[inline(always)]
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    /// This is not part of `bytes`, because a heap with many wrappers should also have more room
    /// for new ones before the next full collection.
    #[inline(always)]
    pub(crate) fn wrapper_bytes(&self) -> usize {
        self.wrappers * WRAPPER_BYTES
    }

    pub(crate) fn add_wrapper(&mut self) {
        self.wrappers += 1;
    }

    pub(crate) fn remove_wrapper(&mut self) {
        self.wrappers = self.wrappers.saturating_sub(1);
    }

    pub(super) fn trim(&mut self) {
        trim_map(&mut self.buffers);
        trim_map(&mut self.views);
    }

    /// Compiled code counts like memory of the host. New code makes a collection due, but a page
    /// with much of it gets no more room for garbage than others.
    pub(crate) fn set_code_bytes(&mut self, code: usize) {
        self.bytes = self.bytes - self.code + code;
        self.code = code;
    }

    pub(crate) fn buffer(&self, slot: u32) -> Option<&ExternalBuffer> {
        self.buffers.get(&slot)
    }

    pub(crate) fn view(&self, slot: u32) -> Option<&ExternalView> {
        self.views.get(&slot)
    }

    pub(crate) fn insert_buffer(&mut self, slot: u32, buffer: ExternalBuffer) {
        self.bytes += ENTRY_BYTES + buffer.len as usize;
        if let Some(old) = self.buffers.insert(slot, buffer) {
            self.bytes -= ENTRY_BYTES + old.len as usize;
        }
    }

    pub(crate) fn remove_buffer(&mut self, slot: u32) -> Option<ExternalBuffer> {
        let old = self.buffers.remove(&slot)?;
        self.bytes -= ENTRY_BYTES + old.len as usize;
        Some(old)
    }

    pub(crate) fn insert_view(&mut self, slot: u32, view: ExternalView) {
        if self.views.insert(slot, view).is_none() {
            self.bytes += ENTRY_BYTES;
        }
    }

    pub(crate) fn remove_view(&mut self, slot: u32) -> Option<ExternalView> {
        let old = self.views.remove(&slot)?;
        self.bytes -= ENTRY_BYTES;
        Some(old)
    }

    /// Records the current length of a buffer and returns whether it changed.
    pub(crate) fn set_len(&mut self, slot: u32, len: u32) -> bool {
        let Some(buffer) = self.buffers.get_mut(&slot) else {
            return false;
        };
        if buffer.len == len {
            return false;
        }
        self.bytes = self.bytes - buffer.len as usize + len as usize;
        buffer.len = len;
        true
    }

    pub(crate) fn link_view(&mut self, slot: u32, view: ObjectId) {
        if let Some(buffer) = self.buffers.get_mut(&slot) {
            buffer.views.insert(view);
        }
    }

    #[inline(always)]
    pub(crate) fn unlink_view(&mut self, slot: u32, view: ObjectId) {
        if let Some(buffer) = self.buffers.get_mut(&slot) {
            buffer.views.remove(&view);
        }
    }

    pub(crate) fn dead_view_objects(&self, marks: &super::bits::BitSet) -> Vec<ObjectId> {
        if self.views.is_empty() {
            return Vec::new();
        }
        self.views
            .values()
            .filter(|view| !marks.contains(view.object.raw()))
            .map(|view| view.object)
            .collect()
    }

    pub(crate) fn has_dead_buffers(
        &self,
        array_buffers: &super::Arena<super::ArrayBufferData>,
    ) -> bool {
        !self.buffers.is_empty()
            && self
                .buffers
                .keys()
                .any(|&slot| !array_buffers.is_clean(slot))
    }

    pub(super) fn recompute_bytes(&self) -> usize {
        let buffers = self.buffers.values();
        let lengths: usize = buffers.map(|buffer| buffer.len as usize).sum();
        let entries = self.buffers.len() + self.views.len();
        self.code + lengths + entries * ENTRY_BYTES
    }
}
