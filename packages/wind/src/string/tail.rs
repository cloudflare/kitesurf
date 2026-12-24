// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::super::{Pending, StringArena, StringKind};
use super::super::text::Text;
use crate::value::{StringId, Value};

pub(super) const TAIL_APPEND_MAX: u32 = 64;
const PROMOTE_ROPE_MAX: u32 = 256;

impl StringArena {
    fn buffer_slot_of(&self, parent: StringId) -> Option<u32> {
        match self.get(parent).map(|data| &data.kind) {
            Some(&StringKind::Slice {
                parent: tag, start, ..
            }) if tag == super::super::BUFFER_PARENT => Some(start),
            _ => None,
        }
    }

    #[cold]
    #[inline(never)]
    fn update_buffer_cap(&mut self, parent: StringId, slot: u32, cap: u32) {
        if let Some(raw) = Self::raw(parent) {
            self.dynamic.mutate_bytes(raw, |pdata| {
                let before = super::super::payload_bytes(&pdata.kind);
                pdata.kind = StringKind::Slice {
                    parent: super::super::BUFFER_PARENT,
                    start: slot,
                    len: cap,
                };
                ((), Some((before, cap as usize)))
            });
        }
    }

    #[inline]
    pub(super) fn append_tail_byte(&mut self, left: StringId, byte: u8) -> StringId {
        let Some(data) = self.get(left) else {
            return StringId::EMPTY;
        };
        let left_ascii = data.traits.is_ascii();
        let (parent, len) = match data.kind {
            StringKind::Slice {
                parent,
                start: 0,
                len,
            } if parent.is_gc_managed() && len < super::super::MAX_STRING_UNITS => (parent, len),
            StringKind::Rope {
                left: inner, len, ..
            } if !data.traits.is_wide()
                && len <= PROMOTE_ROPE_MAX
                && len < super::super::MAX_STRING_UNITS
                && matches!(self.pending_of(inner), Pending::Rope(..)) =>
            {
                return self.promote_rope_to_buffer(left, len, &[byte], left_ascii);
            }
            _ => return StringId::EMPTY,
        };
        let Some(slot) = self.buffer_slot_of(parent) else {
            return StringId::EMPTY;
        };
        let Some(buf) = self.buffers.get_mut(slot as usize).and_then(Option::as_mut) else {
            return StringId::EMPTY;
        };
        if buf.len() as u32 != len {
            return StringId::EMPTY;
        }
        let before = buf.capacity();
        if buf.len() == before && buf.try_reserve(1).is_err() {
            return StringId::EMPTY;
        }
        buf.push(byte);
        let after = buf.capacity();
        if after != before {
            self.update_buffer_cap(parent, slot, after as u32);
        }
        let slice = StringKind::Slice {
            parent,
            start: 0,
            len: len + 1,
        };
        self.alloc_with_ascii(slice, left_ascii)
    }

    pub(super) fn append_tail_short(
        &mut self,
        left: StringId,
        right: StringId,
        ascii: bool,
    ) -> StringId {
        let Some(Text::Latin1(src)) = self.text(right) else {
            return StringId::EMPTY;
        };
        if src.len() > TAIL_APPEND_MAX as usize {
            return StringId::EMPTY;
        }
        let mut copy = [0u8; TAIL_APPEND_MAX as usize];
        let n = src.len();
        copy[..n].copy_from_slice(src);
        let bytes = &copy[..n];
        let Some(data) = self.get(left) else {
            return StringId::EMPTY;
        };
        let left_ascii = data.traits.is_ascii();
        let (parent, len) = match data.kind {
            StringKind::Slice {
                parent,
                start: 0,
                len,
            } if parent.is_gc_managed() => (parent, len),
            StringKind::Rope {
                left: inner, len, ..
            } if !data.traits.is_wide()
                && len <= PROMOTE_ROPE_MAX
                && matches!(self.pending_of(inner), Pending::Rope(..)) =>
            {
                return self.promote_rope_to_buffer(left, len, bytes, left_ascii && ascii);
            }
            _ => return StringId::EMPTY,
        };
        let Some(slot) = self.buffer_slot_of(parent) else {
            return StringId::EMPTY;
        };
        let Some(buf) = self.buffers.get_mut(slot as usize).and_then(Option::as_mut) else {
            return StringId::EMPTY;
        };
        if buf.len() as u32 != len {
            return StringId::EMPTY;
        }
        let before = buf.capacity();
        if buf.len() + n > before && buf.try_reserve(n).is_err() {
            return StringId::EMPTY;
        }
        buf.extend_from_slice(bytes);
        let after = buf.capacity();
        if after != before {
            self.update_buffer_cap(parent, slot, after as u32);
        }
        if !ascii
            && let Some(raw) = Self::raw(parent)
            && let Some(mut pdata) = self.dynamic.get_raw_mut_storing(raw, Value::UNDEFINED)
        {
            pdata.traits = pdata.traits.with_ascii(false);
        }
        let slice = StringKind::Slice {
            parent,
            start: 0,
            len: len + n as u32,
        };
        self.alloc_with_ascii(slice, left_ascii && ascii)
    }

    #[cold]
    #[inline(never)]
    fn promote_rope_to_buffer(
        &mut self,
        left: StringId,
        len: u32,
        bytes: &[u8],
        ascii: bool,
    ) -> StringId {
        let total = len + bytes.len() as u32;
        let cap = (total as usize).next_power_of_two().max(64);
        let mut buf = Vec::new();
        if buf.try_reserve_exact(cap).is_err() {
            return StringId::EMPTY;
        }
        if !self.push_latin1_into(left, &mut buf) {
            return StringId::EMPTY;
        }
        buf.extend_from_slice(bytes);
        let alloc_cap = buf.capacity() as u32;
        let slot =
            super::super::text::alloc_buffer_slot(&mut self.buffers, &mut self.buffer_free, buf);
        let root = StringKind::Slice {
            parent: super::super::BUFFER_PARENT,
            start: slot,
            len: alloc_cap,
        };
        let parent = self.alloc_with_ascii(root, ascii);
        let slice = StringKind::Slice {
            parent,
            start: 0,
            len: total,
        };
        self.alloc_with_ascii(slice, ascii)
    }
}
