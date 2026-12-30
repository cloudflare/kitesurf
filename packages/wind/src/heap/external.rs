// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Buffers and views whose bytes live in the host.

use alloc::sync::Arc;
use alloc::vec::Vec;

use crate::collections::FxHashSet;

use crate::compiler::bytecode::{SourceText, WeakSourceText};
use crate::host::HostHandle;
use crate::value::ObjectId;
use crate::SmallMap;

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
    buffers: SmallMap<u32, ExternalBuffer>,
    views: SmallMap<u32, ExternalView>,
    bytes: usize,
    buffer_bytes: usize,
    wrappers: usize,
    dom_nodes: usize,
    code: usize,
    /// Texts in `code` that the table of chunks has not been told of yet.
    /// A collection of the heap alone cannot reach that table.
    texts: Vec<(WeakSourceText, usize)>,
}

impl ExternalBinary {
    #[inline(always)]
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    #[inline(always)]
    pub(crate) fn buffer_bytes(&self) -> usize {
        self.buffer_bytes
    }

    /// This is not part of `bytes`, because a heap with many wrappers should also have more room
    /// for new ones before the next full collection.
    #[inline(always)]
    pub(crate) fn wrapper_bytes(&self) -> usize {
        self.wrappers * WRAPPER_BYTES
    }

    pub(crate) fn has_host_objects(&self) -> bool {
        self.wrappers > 0 || !self.buffers.is_empty() || !self.views.is_empty()
    }
    pub(crate) fn add_wrapper(&mut self) {
        self.wrappers += 1;
    }

    pub(crate) fn remove_wrapper(&mut self) {
        self.wrappers = self.wrappers.saturating_sub(1);
    }

    pub(crate) fn dom_nodes(&self) -> usize {
        self.dom_nodes
    }

    pub(crate) fn has_dom_nodes(&self) -> bool {
        self.dom_nodes > 0
    }

    pub(crate) fn add_dom_node(&mut self) {
        self.dom_nodes += 1;
    }

    pub(crate) fn remove_dom_node(&mut self) {
        self.dom_nodes = self.dom_nodes.saturating_sub(1);
    }

    pub(super) fn trim(&mut self) {
        self.buffers.trim();
        self.views.trim();
    }

    /// Compiled code counts like memory of the host. New code makes a collection due, but a page
    /// with much of it gets no more room for garbage than others.
    pub(crate) fn set_code_bytes(&mut self, code: usize) {
        self.bytes = self.bytes - self.code + code;
        self.code = code;
    }

    /// Counts the text of a dead string as code, which still refers to it. This comes before the
    /// next collection is planned, or a large text would make one due at once.
    pub(crate) fn keep_text(&mut self, text: &SourceText) {
        self.bytes += text.len();
        self.code += text.len();
        self.texts.push((Arc::downgrade(text), text.len()));
    }

    pub(crate) fn take_texts(&mut self) -> Vec<(WeakSourceText, usize)> {
        core::mem::take(&mut self.texts)
    }

    pub(crate) fn buffer(&self, slot: u32) -> Option<&ExternalBuffer> {
        self.buffers.get(&slot)
    }

    pub(crate) fn view(&self, slot: u32) -> Option<&ExternalView> {
        self.views.get(&slot)
    }

    pub(crate) fn insert_buffer(&mut self, slot: u32, buffer: ExternalBuffer) {
        self.bytes += ENTRY_BYTES + buffer.len as usize;
        self.buffer_bytes += buffer.len as usize;
        if let Some(old) = self.buffers.insert(slot, buffer) {
            self.bytes -= ENTRY_BYTES + old.len as usize;
            self.buffer_bytes -= old.len as usize;
        }
    }

    pub(crate) fn remove_buffer(&mut self, slot: u32) -> Option<ExternalBuffer> {
        let old = self.buffers.remove(&slot)?;
        self.bytes -= ENTRY_BYTES + old.len as usize;
        self.buffer_bytes -= old.len as usize;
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
        self.buffer_bytes = self.buffer_bytes - buffer.len as usize + len as usize;
        buffer.len = len;
        true
    }

    pub(crate) fn link_view(&mut self, slot: u32, view: ObjectId) {
        if let Some(buffer) = self.buffers.get_mut(&slot) {
            buffer.views.insert(view);
        }
    }

    pub(crate) fn unlink_view(&mut self, slot: u32, view: ObjectId) {
        if let Some(buffer) = self.buffers.get_mut(&slot) {
            buffer.views.remove(&view);
        }
    }

    pub(super) fn recompute_bytes(&self) -> usize {
        let buffers = self.buffers.values();
        let lengths: usize = buffers.map(|buffer| buffer.len as usize).sum();
        let entries = self.buffers.len() + self.views.len();
        self.code + lengths + entries * ENTRY_BYTES
    }
}
