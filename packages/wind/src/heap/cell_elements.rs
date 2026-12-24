// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Dense array descriptors stored in the array's cell with backing buffers in the cell slab.

use super::elements::ElementsKind;
use super::outside::{size_doubling, size_exact};
use super::{
    CELL_ARRAY_TAG_BASE, CELL_ELEM_F64, CELL_ELEM_I32, CELL_ELEM_SHIFT, CELL_ELEM_VALUES,
    FLAG_CELL_ELEM_MASK, FLAG_CLEAN, FLAG_SHARED_ELEMENTS, Heap, ObjHeader, ObjectKind,
};
use crate::value::{ElementsId, ObjectId, OverflowId, Value};

pub(crate) const MAX_CELL_WORDS: usize = 512;
pub(crate) const MAX_CELL_I32: usize = 1024;
pub(crate) const MAX_CELL_VALS: usize = 512;

/// Encodes a number as canonical `f64` bits so cell-slab reads need no NaN check.
#[inline(always)]
pub(crate) fn canonical_f64_bits(value: Value) -> Option<u64> {
    if value.is_f64() {
        Some(value.0)
    } else if value.is_i32() {
        Some(f64::from(value.as_i32_unchecked()).to_bits())
    } else {
        None
    }
}

#[inline(always)]
fn tag_bits(tag: u8) -> u16 {
    u16::from(tag) << CELL_ELEM_SHIFT
}

impl Heap {
    /// Returns the cell-element tag of `id`, or zero when it uses the elements arena.
    #[allow(dead_code)]
    pub(crate) fn cell_elem_tag_of(&self, id: ObjectId) -> u8 {
        self.header(id).cell_elem_tag()
    }

    /// Returns whether `id` has elements in the arena or in the cell slab.
    pub(crate) fn has_elements_of(&self, id: ObjectId) -> bool {
        self.header(id).has_elements()
    }

    /// Returns the dense length of `id` without touching the elements arena for cell arrays.
    #[inline(always)]
    pub(crate) fn elements_len(&self, id: ObjectId) -> u32 {
        if let Some([word2, word3]) = self.cells.get(id.raw() as usize + 1).copied() {
            let cell_kind =
                (((word3 as u32) >> CELL_ELEM_SHIFT) & 0x7FF).wrapping_sub(CELL_ARRAY_TAG_BASE);
            if cell_kind < 3 {
                return (word2 >> 32) as u32;
            }
        }
        self.elements_of(id)
            .map_or(0, |elements| self.elements.len(elements))
    }

    /// Reads element `index` of a cell-slab array header, including holes as `EMPTY`.
    #[inline(always)]
    pub(crate) fn get_cell_element(&self, header: ObjHeader, index: u32) -> Option<Value> {
        let tag = header.cell_elem_tag();
        let len = (header.payload >> 32) as u32;
        if tag == 0 || index >= len {
            return None;
        }
        let start = header.payload as u32 as usize;
        let words = self.cells.as_flattened();
        if tag == CELL_ELEM_I32 {
            let bits = *words.get(start + (index as usize >> 1))?;
            return Some(Value::from_i32((bits >> ((index & 1) << 5)) as i32));
        }
        let bits = *words.get(start + index as usize)?;
        if tag == CELL_ELEM_F64 {
            return Some(Value::from_f64(f64::from_bits(bits)));
        }
        Some(Value(bits))
    }

    /// Reads element `index` from either cell-slab or arena elements.
    #[inline(always)]
    pub(crate) fn get_element_raw(&self, id: ObjectId, index: u32) -> Option<Value> {
        if let Some([word2, word3]) = self.cells.get(id.raw() as usize + 1).copied() {
            let cell_kind =
                (((word3 as u32) >> CELL_ELEM_SHIFT) & 0x7FF).wrapping_sub(CELL_ARRAY_TAG_BASE);
            if cell_kind < 3 {
                if index >= (word2 >> 32) as u32 {
                    return None;
                }
                let start = word2 as u32 as usize;
                let words = self.cells.as_flattened();
                if cell_kind == 0 {
                    let bits = *words.get(start + (index as usize >> 1))?;
                    return Some(Value::from_i32((bits >> ((index & 1) << 5)) as i32));
                }
                return Some(Value(*words.get(start + index as usize)?));
            }
        }
        self.elements_of(id)
            .and_then(|elements| self.elements.get_elem(elements, index))
    }

    /// Fills a fresh empty array with `values` in the cell slab when they fit.
    pub(crate) fn init_cell_elements_from_slice(&mut self, id: ObjectId, values: &[Value]) {
        if values.is_empty() {
            return;
        }
        let all_i32 = values.iter().all(|value| value.is_i32());
        let all_number = values.iter().all(|value| value.is_number());
        if all_i32 && values.len() <= MAX_CELL_I32 {
            let words = values.len().div_ceil(2);
            let Some(size) = size_exact(words) else {
                return;
            };
            let buffer = self.take_buffer(size);
            let first = buffer.first();
            let cells = &mut self.cells.as_flattened_mut()[first..first + words];
            for (at, pair) in values.chunks(2).enumerate() {
                let lo = u64::from(pair[0].as_i32_unchecked() as u32);
                let hi = pair
                    .get(1)
                    .map_or(0, |v| u64::from(v.as_i32_unchecked() as u32));
                cells[at] = lo | (hi << 32);
            }
            self.attach_cell_buffer(id, CELL_ELEM_I32, buffer, values.len() as u32);
            return;
        }
        if all_number && values.len() <= MAX_CELL_VALS {
            let Some(size) = size_exact(values.len()) else {
                return;
            };
            let buffer = self.take_buffer(size);
            let first = buffer.first();
            let cells = &mut self.cells.as_flattened_mut()[first..first + values.len()];
            for (at, value) in values.iter().enumerate() {
                cells[at] = canonical_f64_bits(*value).unwrap_or(value.0);
            }
            self.attach_cell_buffer(id, CELL_ELEM_F64, buffer, values.len() as u32);
            return;
        }
        if values.len() <= MAX_CELL_VALS {
            let Some(size) = size_exact(values.len()) else {
                return;
            };
            let buffer = self.take_buffer(size);
            let first = buffer.first();
            let cells = &mut self.cells.as_flattened_mut()[first..first + values.len()];
            for (at, value) in values.iter().enumerate() {
                cells[at] = value.0;
            }
            self.attach_cell_buffer(id, CELL_ELEM_VALUES, buffer, values.len() as u32);
            return;
        }
        let kind = crate::builtins::elements_from_owned(values.to_vec());
        let elements = self.alloc_elements(kind);
        let mut header = self.header(id);
        header.elements = Some(elements);
        self.set_header(id, &header);
    }

    /// Fills a fresh empty array with `len` holes in the cell slab when it fits.
    pub(crate) fn init_cell_holes(&mut self, id: ObjectId, len: u32) {
        if len == 0 || len > MAX_CELL_VALS as u32 {
            return;
        }
        let Some(size) = size_exact(len as usize) else {
            return;
        };
        let buffer = self.take_buffer(size);
        let first = buffer.first();
        let cells = &mut self.cells.as_flattened_mut()[first..first + len as usize];
        cells.fill(Value::EMPTY.0);
        self.attach_cell_buffer(id, CELL_ELEM_VALUES, buffer, len);
    }

    /// Writes the cell-slab descriptor into the header of an empty array.
    fn attach_cell_buffer(&mut self, id: ObjectId, tag: u8, buffer: OverflowId, len: u32) {
        let mut header = self.header(id);
        header.elements = None;
        header.payload = buffer.first() as u64 | (u64::from(len) << 32);
        header.flags = (header.flags & !FLAG_CELL_ELEM_MASK) | tag_bits(tag);
        header.aux_u32 = buffer.raw();
        self.set_header(id, &header);
    }

    /// Allocates a small cell-slab buffer holding `value` for an empty array.
    pub(crate) fn attach_cell_first_element(&mut self, id: ObjectId, value: Value) {
        if value.is_i32() {
            let buffer = self.take_buffer(0);
            let first = buffer.first();
            let cells = &mut self.cells.as_flattened_mut()[first..first + 2];
            cells.fill(0);
            cells[0] = u64::from(value.as_i32_unchecked() as u32);
            self.attach_cell_buffer(id, CELL_ELEM_I32, buffer, 1);
            return;
        }
        let buffer = self.take_buffer(1);
        let first = buffer.first();
        self.cells.as_flattened_mut()[first] = value.0;
        let tag = if value.is_f64() {
            CELL_ELEM_F64
        } else {
            CELL_ELEM_VALUES
        };
        self.attach_cell_buffer(id, tag, buffer, 1);
    }

    /// Stores an element past the length by filling holes in a boxed cell-slab buffer.
    #[cold]
    #[inline(never)]
    pub(crate) fn cell_set_with_gap(
        &mut self,
        id: ObjectId,
        header: ObjHeader,
        len: u32,
        index: u32,
        value: Value,
    ) -> Option<bool> {
        let old_tag = header.cell_elem_tag();
        let old_start = header.payload as u32 as usize;
        let old_buf = OverflowId::from_raw(header.aux_u32);
        if old_tag == CELL_ELEM_VALUES
            && let Some(buffer) = old_buf
            && index < buffer.room() as u32
        {
            let cells = self.cells.as_flattened_mut();
            cells[old_start + len as usize..old_start + index as usize].fill(Value::EMPTY.0);
            cells[old_start + index as usize] = value.0;
            let mut next = header;
            next.payload = old_start as u64 | (u64::from(index + 1) << 32);
            next.aux_u32 = buffer.raw();
            self.set_header(id, &next);
            return Some(true);
        }
        let size = size_doubling(index as usize + 1)?;
        let new_buf = self.take_buffer(size);
        let new_start = new_buf.first();
        {
            let cells = self.cells.as_flattened_mut();
            for at in 0..len as usize {
                let bits = match old_tag {
                    CELL_ELEM_I32 => {
                        let raw = cells[old_start + (at >> 1)];
                        Value::from_i32((raw >> ((at & 1) << 5)) as i32).0
                    }
                    CELL_ELEM_F64 | CELL_ELEM_VALUES => cells[old_start + at],
                    _ => Value::EMPTY.0,
                };
                cells[new_start + at] = bits;
            }
            cells[new_start + len as usize..new_start + index as usize].fill(Value::EMPTY.0);
            cells[new_start + index as usize] = value.0;
        }
        if let Some(old) = old_buf {
            self.free_overflow(old);
        }
        let mut next = header;
        next.elements = None;
        next.payload = new_start as u64 | (u64::from(index + 1) << 32);
        next.flags = (next.flags & !FLAG_CELL_ELEM_MASK) | tag_bits(CELL_ELEM_VALUES);
        next.aux_u32 = new_buf.raw();
        self.set_header(id, &next);
        Some(true)
    }

    /// Stores an element into an array directly in the cell slab when possible.
    pub(crate) fn store_cell_element(&mut self, id: ObjectId, index: u32, value: Value) -> bool {
        let header = self.header(id);
        if header.kind != ObjectKind::Array || header.flags & FLAG_SHARED_ELEMENTS != 0 {
            return false;
        }
        if header.cell_elem_tag() != 0 {
            return self.cell_fill_or_append(id, index, value) == Some(true);
        }
        if header.has_elements() || index >= MAX_CELL_VALS as u32 {
            return false;
        }
        if index == 0 {
            self.attach_cell_first_element(id, value);
            return true;
        }
        let Some(size) = size_doubling(index as usize + 1) else {
            return false;
        };
        let buffer = self.take_buffer(size);
        let first = buffer.first();
        let cells = &mut self.cells.as_flattened_mut()[first..first + index as usize + 1];
        cells.fill(Value::EMPTY.0);
        cells[index as usize] = value.0;
        self.attach_cell_buffer(id, CELL_ELEM_VALUES, buffer, index + 1);
        true
    }

    /// Consumes dense elements that fit in the cell slab and returns the rest unchanged.
    pub(crate) fn init_cell_from_kind(
        &mut self,
        id: ObjectId,
        kind: ElementsKind,
    ) -> Option<ElementsKind> {
        match kind {
            ElementsKind::PackedI32(data) => {
                if data.is_empty() || data.len() > MAX_CELL_I32 {
                    return Some(ElementsKind::PackedI32(data));
                }
                let words = data.len().div_ceil(2);
                let Some(size) = size_exact(words) else {
                    return Some(ElementsKind::PackedI32(data));
                };
                let buffer = self.take_buffer(size);
                let first = buffer.first();
                let cells = &mut self.cells.as_flattened_mut()[first..first + words];
                for (at, pair) in data.chunks(2).enumerate() {
                    let lo = u64::from(pair[0] as u32);
                    let hi = pair.get(1).map_or(0, |&v| u64::from(v as u32));
                    cells[at] = lo | (hi << 32);
                }
                self.attach_cell_buffer(id, CELL_ELEM_I32, buffer, data.len() as u32);
                None
            }
            ElementsKind::InlineI32 { len, data } => {
                let count = usize::from(len);
                if count == 0 {
                    return Some(ElementsKind::InlineI32 { len, data });
                }
                let items = ElementsKind::inline_i32_slice(len, &data);
                let words = items.len().div_ceil(2);
                let Some(size) = size_exact(words) else {
                    return Some(ElementsKind::InlineI32 { len, data });
                };
                let buffer = self.take_buffer(size);
                let first = buffer.first();
                let cells = &mut self.cells.as_flattened_mut()[first..first + words];
                for (at, pair) in items.chunks(2).enumerate() {
                    let lo = u64::from(pair[0] as u32);
                    let hi = pair.get(1).map_or(0, |&v| u64::from(v as u32));
                    cells[at] = lo | (hi << 32);
                }
                self.attach_cell_buffer(id, CELL_ELEM_I32, buffer, items.len() as u32);
                None
            }
            ElementsKind::PackedF64(data) => {
                if data.is_empty() || data.len() > MAX_CELL_VALS {
                    return Some(ElementsKind::PackedF64(data));
                }
                let Some(size) = size_exact(data.len()) else {
                    return Some(ElementsKind::PackedF64(data));
                };
                let buffer = self.take_buffer(size);
                let first = buffer.first();
                let cells = &mut self.cells.as_flattened_mut()[first..first + data.len()];
                for (at, &item) in data.iter().enumerate() {
                    cells[at] = Value::from_f64(item).0;
                }
                self.attach_cell_buffer(id, CELL_ELEM_F64, buffer, data.len() as u32);
                None
            }
            ElementsKind::PackedValues(data) => {
                if data.is_empty() || data.len() > MAX_CELL_VALS {
                    return Some(ElementsKind::PackedValues(data));
                }
                let Some(size) = size_exact(data.len()) else {
                    return Some(ElementsKind::PackedValues(data));
                };
                let buffer = self.take_buffer(size);
                let first = buffer.first();
                let cells = &mut self.cells.as_flattened_mut()[first..first + data.len()];
                for (at, value) in data.iter().enumerate() {
                    cells[at] = value.0;
                }
                self.attach_cell_buffer(id, CELL_ELEM_VALUES, buffer, data.len() as u32);
                None
            }
            ElementsKind::InlineValue(value) => {
                let buffer = self.take_buffer(1);
                let first = buffer.first();
                self.cells.as_flattened_mut()[first] = value.0;
                self.attach_cell_buffer(id, CELL_ELEM_VALUES, buffer, 1);
                None
            }
            other => Some(other),
        }
    }

    /// Copies a slice of a cell-slab array into a fresh cell-slab destination array.
    pub(crate) fn slice_cell_elements(
        &mut self,
        src: ObjectId,
        dst: ObjectId,
        start: u32,
        end: u32,
    ) -> bool {
        let header = self.header(src);
        let tag = header.cell_elem_tag();
        if tag == 0 {
            return false;
        }
        let len = (header.payload >> 32) as u32;
        if start > end || end > len {
            return false;
        }
        if start == end {
            return true;
        }
        let src_start = header.payload as u32 as usize;
        if tag == CELL_ELEM_VALUES {
            let words = self.cells.as_flattened();
            let Some(slice) = words.get(src_start + start as usize..src_start + end as usize)
            else {
                return false;
            };
            if slice.iter().any(|&bits| Value(bits).is_empty()) {
                return false;
            }
        }
        let count = end - start;
        let words = if tag == CELL_ELEM_I32 {
            (count as usize).div_ceil(2)
        } else {
            count as usize
        };
        let Some(size) = size_exact(words) else {
            return false;
        };
        let buffer = self.take_buffer(size);
        let dst_start = buffer.first();
        if tag == CELL_ELEM_I32 {
            let cells = self.cells.as_flattened_mut();
            for at in 0..count as usize {
                let src_index = start as usize + at;
                let raw = cells[src_start + (src_index >> 1)];
                let int = (raw >> ((src_index & 1) << 5)) as i32;
                let word = dst_start + (at >> 1);
                let shifted = u64::from(int as u32) << ((at & 1) << 5);
                if at & 1 == 0 {
                    cells[word] = shifted;
                } else {
                    cells[word] |= shifted;
                }
            }
        } else {
            let cells = self.cells.as_flattened_mut();
            cells.copy_within(
                src_start + start as usize..src_start + end as usize,
                dst_start,
            );
        }
        self.attach_cell_buffer(dst, tag, buffer, count);
        true
    }

    /// Stores into an existing boxed cell-slab slot without materializing the array.
    #[inline(always)]
    pub(crate) fn cell_store_at(&mut self, id: ObjectId, index: u32, value: Value) -> bool {
        let Some([word2, word3]) = self.cells.get(id.raw() as usize + 1).copied() else {
            return false;
        };
        let cell_kind =
            (((word3 as u32) >> CELL_ELEM_SHIFT) & 0x7FF).wrapping_sub(CELL_ARRAY_TAG_BASE);
        let len = (word2 >> 32) as u32;
        if cell_kind != 2 || index >= len {
            return false;
        }
        let start = word2 as u32 as usize;
        let words = self.cells.as_flattened_mut();
        let Some(slot) = words.get_mut(start + index as usize) else {
            return false;
        };
        *slot = value.0;
        if value.is_gc_managed() && word3 & u64::from(FLAG_CLEAN) != 0 {
            self.record_write(id);
        }
        true
    }

    /// Writes or appends element `index` on a cell-slab array, or materializes and returns None.
    pub(crate) fn cell_fill_or_append(
        &mut self,
        id: ObjectId,
        index: u32,
        value: Value,
    ) -> Option<bool> {
        let header = self.header(id);
        let tag = header.cell_elem_tag();
        if tag == 0 {
            return None;
        }
        let len = (header.payload >> 32) as u32;
        if index > len {
            if index < MAX_CELL_VALS as u32 {
                return self.cell_set_with_gap(id, header, len, index, value);
            }
            self.materialize_cell_elements(id);
            return None;
        }
        let start = header.payload as u32 as usize;
        match tag {
            CELL_ELEM_I32 => self.cell_write_i32(id, header, start, len, index, value),
            CELL_ELEM_F64 => self.cell_write_f64(id, header, start, len, index, value),
            _ => self.cell_write_values(id, header, start, len, index, value),
        }
    }

    fn cell_write_i32(
        &mut self,
        id: ObjectId,
        header: ObjHeader,
        start: usize,
        len: u32,
        index: u32,
        value: Value,
    ) -> Option<bool> {
        if let Some(int) = value.as_i32() {
            let cap_words = OverflowId::from_raw(header.aux_u32)?.room();
            if index < len {
                let words = self.cells.as_flattened_mut();
                let slot = &mut words[start + (index as usize >> 1)];
                let shift = (index as usize & 1) << 5;
                *slot = (*slot & !(0xFFFF_FFFFu64 << shift)) | (u64::from(int as u32) << shift);
                return Some(true);
            }
            if len < (cap_words as u32) * 2 {
                let words = self.cells.as_flattened_mut();
                let slot = &mut words[start + (len as usize >> 1)];
                if len & 1 == 0 {
                    *slot = u64::from(int as u32);
                } else {
                    *slot = (*slot & 0xFFFF_FFFF) | (u64::from(int as u32) << 32);
                }
                self.bump_cell_len(id);
                return Some(true);
            }
            return self.grow_cell_words(id, header, len + 1, index, value);
        }
        let new_len = if index == len { len + 1 } else { len };
        if new_len > MAX_CELL_VALS as u32 {
            self.materialize_cell_elements(id);
            return None;
        }
        let tag = if value.is_number() {
            CELL_ELEM_F64
        } else {
            CELL_ELEM_VALUES
        };
        self.promote_cell_i32(id, header, start, len, index, value, tag)
    }

    fn cell_write_f64(
        &mut self,
        id: ObjectId,
        header: ObjHeader,
        start: usize,
        len: u32,
        index: u32,
        value: Value,
    ) -> Option<bool> {
        if let Some(bits) = canonical_f64_bits(value) {
            if index < len {
                self.cells.as_flattened_mut()[start + index as usize] = bits;
                return Some(true);
            }
            let cap = OverflowId::from_raw(header.aux_u32)?.room();
            if len as usize >= cap {
                return self.grow_cell_words(id, header, len + 1, index, value);
            }
            self.cells.as_flattened_mut()[start + len as usize] = bits;
            self.bump_cell_len(id);
            return Some(true);
        }
        let word3 = &mut self.cells[id.raw() as usize + 1][1];
        *word3 = (*word3 & !u64::from(FLAG_CELL_ELEM_MASK)) | u64::from(tag_bits(CELL_ELEM_VALUES));
        let mut next = header;
        next.flags = (next.flags & !FLAG_CELL_ELEM_MASK) | tag_bits(CELL_ELEM_VALUES);
        self.cell_write_values(id, next, start, len, index, value)
    }

    fn cell_write_values(
        &mut self,
        id: ObjectId,
        header: ObjHeader,
        start: usize,
        len: u32,
        index: u32,
        value: Value,
    ) -> Option<bool> {
        if index < len {
            self.cells.as_flattened_mut()[start + index as usize] = value.0;
            if value.is_gc_managed() {
                self.note_write(id);
            }
            return Some(true);
        }
        let cap = OverflowId::from_raw(header.aux_u32)?.room();
        if len as usize >= cap {
            return self.grow_cell_words(id, header, len + 1, index, value);
        }
        self.cells.as_flattened_mut()[start + len as usize] = value.0;
        self.bump_cell_len(id);
        if value.is_gc_managed() {
            self.note_write(id);
        }
        Some(true)
    }

    /// Increments the length in word 2 without touching the start word.
    fn bump_cell_len(&mut self, id: ObjectId) {
        self.cells[id.raw() as usize + 1][0] += 1u64 << 32;
    }

    /// Grows a cell-slab buffer in place, preserving existing words and storing `value`.
    fn grow_cell_words(
        &mut self,
        id: ObjectId,
        header: ObjHeader,
        new_len: u32,
        index: u32,
        value: Value,
    ) -> Option<bool> {
        let old = OverflowId::from_raw(header.aux_u32)?;
        let tag = header.cell_elem_tag();
        let needed = match tag {
            CELL_ELEM_I32 => new_len.div_ceil(2) as usize,
            _ => new_len as usize,
        };
        if needed > MAX_CELL_WORDS {
            self.materialize_cell_elements(id);
            return None;
        }
        let old_start = header.payload as u32 as usize;
        let used = match tag {
            CELL_ELEM_I32 => (new_len as usize - 1).div_ceil(2),
            _ => new_len as usize - 1,
        };
        let size = size_doubling(needed)?;
        let new = self.take_buffer(size);
        let new_start = new.first();
        {
            let cells = self.cells.as_flattened_mut();
            cells.copy_within(old_start..old_start + used, new_start);
            if tag == CELL_ELEM_I32 {
                let slot = new_start + (index as usize >> 1);
                let int = u64::from(value.as_i32_unchecked() as u32);
                cells[slot] = if index & 1 == 0 {
                    int
                } else {
                    (cells[slot] & 0xFFFF_FFFF) | (int << 32)
                };
            } else {
                let slot = new_start + index as usize;
                cells[slot] = if tag == CELL_ELEM_F64 {
                    canonical_f64_bits(value).unwrap_or(value.0)
                } else {
                    value.0
                };
            }
        }
        self.free_overflow(old);
        let mut next = header;
        next.payload = new_start as u64 | (u64::from(new_len) << 32);
        next.aux_u32 = new.raw();
        self.set_header(id, &next);
        Some(true)
    }

    #[allow(clippy::too_many_arguments)]
    fn promote_cell_i32(
        &mut self,
        id: ObjectId,
        header: ObjHeader,
        old_start: usize,
        len: u32,
        index: u32,
        value: Value,
        tag: u8,
    ) -> Option<bool> {
        let old = OverflowId::from_raw(header.aux_u32)?;
        let new_len = if index == len { len + 1 } else { len };
        let size = size_exact(new_len as usize)?;
        let new = self.take_buffer(size);
        let new_start = new.first();
        {
            let cells = self.cells.as_flattened_mut();
            for at in 0..len as usize {
                let bits = cells[old_start + (at >> 1)];
                let int = (bits >> ((at & 1) << 5)) as i32;
                cells[new_start + at] = if tag == CELL_ELEM_F64 {
                    f64::from(int).to_bits()
                } else {
                    Value::from_i32(int).0
                };
            }
            let slot = if index < len {
                new_start + index as usize
            } else {
                new_start + len as usize
            };
            cells[slot] = if tag == CELL_ELEM_F64 {
                canonical_f64_bits(value).unwrap_or(value.0)
            } else {
                value.0
            };
        }
        self.free_overflow(old);
        let mut next = header;
        next.payload = new_start as u64 | (u64::from(new_len) << 32);
        next.flags = (next.flags & !FLAG_CELL_ELEM_MASK) | tag_bits(tag);
        next.aux_u32 = new.raw();
        self.set_header(id, &next);
        Some(true)
    }

    /// Pushes one value onto a cell-slab array and returns the new length.
    #[inline(always)]
    pub(crate) fn cell_push_one(&mut self, id: ObjectId, value: Value) -> Value {
        let Some([word2, word3]) = self.cells.get(id.raw() as usize + 1).copied() else {
            return self.cell_push_slow(id, value);
        };
        let cell_kind =
            (((word3 as u32) >> CELL_ELEM_SHIFT) & 0x7FF).wrapping_sub(CELL_ARRAY_TAG_BASE);
        if cell_kind >= 3 {
            return self.cell_push_slow(id, value);
        }
        let Some(buffer) = OverflowId::from_raw((word3 >> 32) as u32) else {
            return self.cell_push_slow(id, value);
        };
        let len = (word2 >> 32) as u32;
        let start = word2 as u32 as usize;
        let cap = buffer.room();
        match cell_kind {
            0 => {
                let Some(int) = value.as_i32() else {
                    return self.cell_push_slow(id, value);
                };
                if len as usize >= cap * 2 {
                    return self.cell_push_slow(id, value);
                }
                let words = self.cells.as_flattened_mut();
                let slot = &mut words[start + (len as usize >> 1)];
                if len & 1 == 0 {
                    *slot = u64::from(int as u32);
                } else {
                    *slot = (*slot & 0xFFFF_FFFF) | (u64::from(int as u32) << 32);
                }
                self.bump_cell_len(id);
                Value::from_i32((len + 1) as i32)
            }
            1 => {
                let Some(bits) = canonical_f64_bits(value) else {
                    return self.cell_push_slow(id, value);
                };
                if len as usize >= cap {
                    return self.cell_push_slow(id, value);
                }
                self.cells.as_flattened_mut()[start + len as usize] = bits;
                self.bump_cell_len(id);
                Value::from_i32((len + 1) as i32)
            }
            _ => {
                if len as usize >= cap {
                    return self.cell_push_slow(id, value);
                }
                self.cells.as_flattened_mut()[start + len as usize] = value.0;
                self.bump_cell_len(id);
                if value.is_gc_managed() && word3 & u64::from(FLAG_CLEAN) != 0 {
                    self.record_write(id);
                }
                Value::from_i32((len + 1) as i32)
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn cell_push_slow(&mut self, id: ObjectId, value: Value) -> Value {
        let header = self.header(id);
        if header.cell_elem_tag() == 0 {
            let Some(elements) = self.materialize_cell_elements(id) else {
                return Value::EMPTY;
            };
            return self.elements.push_one(elements, value);
        }
        let len = (header.payload >> 32) as u32;
        match self.cell_fill_or_append(id, len, value) {
            Some(true) => Value::from_i32((len + 1) as i32),
            Some(false) => Value::EMPTY,
            None => {
                let Some(elements) = self.materialize_cell_elements(id) else {
                    return Value::EMPTY;
                };
                self.elements.push_one(elements, value)
            }
        }
    }

    /// Pops the last element of a cell-slab array, or returns None for a hole.
    pub(crate) fn cell_pop(&mut self, id: ObjectId) -> Option<Value> {
        let header = self.header(id);
        let tag = header.cell_elem_tag();
        if tag == 0 {
            return None;
        }
        let len = (header.payload >> 32) as u32;
        if len == 0 {
            return Some(Value::UNDEFINED);
        }
        let value = self.get_cell_element(header, len - 1)?;
        if tag == CELL_ELEM_VALUES && value.is_empty() {
            return None;
        }
        self.cells[id.raw() as usize + 1][0] -= 1u64 << 32;
        Some(value)
    }

    /// Moves a cell-slab array into the elements arena and returns its new handle.
    pub(crate) fn materialize_cell_elements(&mut self, id: ObjectId) -> Option<ElementsId> {
        let header = self.header(id);
        let tag = header.cell_elem_tag();
        if tag == 0 {
            return header.elements;
        }
        let start = header.payload as u32 as usize;
        let len = (header.payload >> 32) as usize;
        let buffer = OverflowId::from_raw(header.aux_u32)?;
        let word_len = if tag == CELL_ELEM_I32 {
            len.div_ceil(2)
        } else {
            len
        };
        let words = &self.cells.as_flattened()[start..start + word_len];
        let kind = if tag == CELL_ELEM_I32 {
            let data = (0..len)
                .map(|at| (words[at >> 1] >> ((at & 1) << 5)) as i32)
                .collect();
            ElementsKind::PackedI32(data)
        } else if tag == CELL_ELEM_F64 {
            let data = words.iter().map(|&bits| f64::from_bits(bits)).collect();
            ElementsKind::PackedF64(data)
        } else {
            ElementsKind::PackedValues(words.iter().map(|&bits| Value(bits)).collect())
        };
        self.free_overflow(buffer);
        let elements = self.alloc_elements(kind);
        let mut next = header;
        next.flags &= !FLAG_CELL_ELEM_MASK;
        next.payload = 0;
        next.aux_u32 = 0;
        next.elements = Some(elements);
        self.set_header(id, &next);
        Some(elements)
    }
}
