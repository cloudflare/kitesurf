// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Hot per-opcode element, typed-array, arithmetic, compare, and upvalue helpers.
use crate::builtins::number_ops::to_int32;
use crate::compiler::bytecode::{
    BinaryConstOp, ChunkBody, ExtOp, InlineCache, Opcode, WIDE_SLOT_BASE, decode_a, decode_op,
};
use crate::error::JsError;
use crate::heap::{ElementsKind, FLAG_EXTENSIBLE, ObjectKind};
use crate::host::HostHooks;
use crate::value::{ChunkId, ElementsId, ObjectId, ShapeId, Value};
use super::fast_ops::{append_array_element, overwrite_array_element};
use super::dispatch::{bool_value, cell_base};
use super::property::{is_integer_indexed, typed_numeric_index_valid};
use super::frame::{
    CallFrame, CallFrameCold, FRAME_IS_CONSTRUCT, FRAME_IS_ENTRY, FRAME_IS_GENERATOR,
    FRAME_IS_INVOKE, FRAME_IS_SUPER,
};
use super::ops::strict_eq_value;
use super::{exception, ops, property, OpResult, RunStep, Vm};
type Host<'a> = &'a mut dyn HostHooks<Vm>;
type Op = OpResult;
/// Pinned slices for the active frame, refreshed after any helper that can
/// resize registers, allocate cells, or change the active chunk.
#[derive(Clone, Copy)]
pub(super) struct Pin {
    pub(super) body: *const ChunkBody,
    pub(super) code: *const u32,
    ics: *const crate::compiler::bytecode::InlineCache,
    regs: *mut Value,
    pub(super) cells: *mut u64,
    pub(super) upvals: *const crate::value::UpvalId,
    pub(super) upvals_len: u32,
    validated: u32,
    /// The frame has locals above the call window, so a callee has to go past them.
    pub(super) wide: bool,
}
/// Whether the last instruction of `body` leaves it. The loop relies on that instead of
/// comparing the position with the length for every instruction.
pub(super) fn ends_safely(body: &ChunkBody) -> bool {
    let code = &body.code;
    let returns = code.last().is_some_and(|w| decode_op(*w) == Opcode::Return);
    returns
        || code.len() >= 2 && {
            let header = code[code.len() - 2];
            decode_op(header) == Opcode::Ext && decode_a(header) == ExtOp::Throw as u8
        }
}
impl Pin {
    #[inline(always)]
    fn point_at(&mut self, body: &ChunkBody) {
        self.body = body as *const ChunkBody;
        self.code = body.code.as_ptr();
        self.ics = body.ics.as_ptr();
        self.wide = body.max_regs > WIDE_SLOT_BASE;
    }
    /// Points the loop at a function that the call has already looked up.
    #[inline(always)]
    pub(super) fn enter(&mut self, body: &ChunkBody, upvalues: &[crate::value::UpvalId]) {
        self.point_at(body);
        self.upvals = upvalues.as_ptr();
        self.upvals_len = upvalues.len() as u32;
    }
    #[inline]
    pub(super) fn new(vm: &mut Vm, chunk: ChunkId) -> Option<Self> {
        let mut pin = Self {
            body: core::ptr::null(),
            code: core::ptr::null(),
            ics: core::ptr::null(),
            regs: vm.regs.as_mut_ptr(),
            cells: vm.heap.cells.as_mut_ptr() as *mut u64,
            upvals: core::ptr::null(),
            upvals_len: 0,
            validated: 0,
            wide: false,
        };
        if !pin.reload_chunk(vm, chunk) {
            return None;
        }
        if let Some(frame) = vm.frames.last() {
            let closure = frame.closure;
            pin.reload_closure(vm, closure);
        }
        Some(pin)
    }
    #[inline]
    pub(super) fn reload_closure(&mut self, vm: &Vm, closure: ObjectId) {
        let base = cell_base(closure);
        // SAFETY: the closure ObjectId comes from alloc_object cells, which
        // never shrink; its payload word lies inside the cell.
        let payload = unsafe { *self.cells.add((base + 2) as usize) } as u32;
        if let Some(data) = vm.heap.closures.get_raw(payload) {
            self.upvals = data.upvalues.as_ptr();
            self.upvals_len = data.upvalues.len() as u32;
        } else {
            self.upvals = core::ptr::null();
            self.upvals_len = 0;
        }
    }
    #[inline]
    pub(super) fn reload_chunk(&mut self, vm: &Vm, chunk: ChunkId) -> bool {
        let Some(entry) = vm.chunks.get(chunk) else {
            return false;
        };
        let Some(body) = entry.as_resident() else {
            return false;
        };
        let id = chunk.0.get();
        if !entry.checked && self.validated != id {
            if !ends_safely(body) {
                return false;
            }
            self.validated = id;
        }
        self.point_at(body);
        true
    }
    /// Returns the resident body for a chunk pinned by an active frame.
    #[inline]
    fn pinned_chunk(vm: &Vm, chunk: ChunkId) -> Option<&ChunkBody> {
        vm.chunks.get(chunk)?.as_resident()
    }
    #[inline]
    pub(super) fn reload_regs(&mut self, vm: &mut Vm) {
        self.regs = vm.regs.as_mut_ptr();
    }
    #[inline]
    pub(super) fn reload_cells(&mut self, vm: &mut Vm) {
        self.cells = vm.heap.cells.as_mut_ptr() as *mut u64;
    }
    #[inline(always)]
    pub(super) fn reg(&self, index: usize) -> Value {
        // SAFETY: frame registers extend to reg_base + max_regs when pushed,
        // and verify_chunk bounds every operand below max_regs.
        unsafe { *self.regs.add(index) }
    }
    #[inline(always)]
    pub(super) fn set_reg(&self, index: usize, value: Value) {
        // SAFETY: frame registers extend to reg_base + max_regs when pushed,
        // and verify_chunk bounds every operand below max_regs.
        unsafe { *self.regs.add(index) = value }
    }
    #[inline(always)]
    pub(super) fn const_at(&self, index: u16) -> Value {
        // SAFETY: the active frame pins the chunk body, so its consts slice
        // stays resident; verify_chunk bounds every const index.
        let body = unsafe { &*self.body };
        unsafe { *body.consts.as_ptr().add(usize::from(index)) }
    }
    #[inline(always)]
    pub(super) fn raw(&self) -> super::ic::RawView {
        // SAFETY: the active frame pins the chunk body so its pics pointer
        // stays valid and current while no allocating helper runs.
        let body = unsafe { &*self.body };
        super::ic::RawView {
            cells: self.cells,
            pics: body.pics.as_ptr(),
        }
    }
    #[inline(always)]
    pub(super) fn ic_at(&self, index: u8) -> InlineCache {
        // SAFETY: the active frame pins the chunk body, whose IC storage stays
        // fixed while resident; verify_chunk bounds every IC index.
        unsafe { *self.ics.add(usize::from(index)) }
    }
}
impl Pin {
    #[cold]
    #[inline(never)]
    pub(super) fn reload_after_exception(
        &mut self,
        vm: &mut Vm,
        chunk: &mut ChunkId,
        pc: &mut u32,
        base: &mut usize,
    ) -> bool {
        let Some(frame) = vm.frames.last().copied() else {
            return false;
        };
        *pc = frame.pc;
        *chunk = frame.chunk;
        *base = frame.reg_base as usize;
        if !self.reload_chunk(vm, frame.chunk) {
            super::exception::fetch_error(vm, frame.chunk, frame.pc);
            return false;
        }
        self.reload_regs(vm);
        self.reload_cells(vm);
        self.reload_closure(vm, frame.closure);
        true
    }
}
#[derive(Clone, Copy)]
pub(super) enum CompareVerdict {
    Bool(bool),
    Caught,
    Unhandled,
}
#[inline(always)]
pub(super) fn own_inline_get(pin: &Pin, cache: InlineCache, id: ObjectId) -> Option<Value> {
    let slot = cache.slot_or_pic & 0x7FFF;
    let base = cell_base(id);
    let word_index = base + 4 + slot;
    // SAFETY: ObjectId granules come from alloc_object cells, which never
    // shrink; the shape check and inline_cap bound the slot inside the cell.
    unsafe {
        let shape_word = *pin.cells.add(base as usize);
        if (shape_word as u32) != cache.shape.0 {
            return None;
        }
        let word3 = *pin.cells.add((base + 3) as usize);
        if slot >= ((word3 >> 24) & 0xFF) as u32 {
            return None;
        }
        Some(Value::from_bits(*pin.cells.add(word_index as usize)))
    }
}
#[inline(always)]
pub(super) fn fast_get_elem(pin: &Pin, vm: &Vm, obj: Value, key: Value) -> Option<Value> {
    let id = obj.as_object()?;
    let index = super::ic::element_value_to_index(vm, key)?;
    let base = cell_base(id);
    // SAFETY: ObjectId granules come from alloc_object cells, which never
    // shrink; header words lie inside the object's cell.
    let (word1, word3) = unsafe {
        (
            *pin.cells.add((base + 1) as usize),
            *pin.cells.add((base + 3) as usize),
        )
    };
    let kind = (word3 >> 16) & 0xFF;
    if kind == ObjectKind::TypedArray as u64 {
        // SAFETY: same object cell as above; payload word lies in the header.
        let payload = unsafe { *pin.cells.add((base + 2) as usize) } as u32;
        return typed_get_fast(pin, vm, payload, index);
    }
    let elements_raw = word1 as u32;
    if elements_raw == 0 || kind == ObjectKind::Host as u64 {
        return None;
    }
    let elements = ElementsId::from_raw(elements_raw)?;
    let kind = vm.heap.elements.get(elements)?;
    let value = if let ElementsKind::PackedF64(data) = kind {
        Value::from_f64(*data.get(index as usize)?)
    } else if let ElementsKind::PackedI32(data) = kind {
        Value::from_i32(*data.get(index as usize)?)
    } else if let ElementsKind::PackedValues(data) = kind {
        *data.get(index as usize)?
    } else if let ElementsKind::Sparse(map) = kind {
        *map.get(&index)?
    } else {
        return None;
    };
    if value.is_empty() { None } else { Some(value) }
}
#[inline(always)]
pub(super) fn fast_set_elem(
    pin: &Pin,
    vm: &mut Vm,
    target: Value,
    key: Value,
    value: Value,
) -> Option<bool> {
    let id = target.as_object()?;
    let index = super::ic::element_value_to_index(vm, key)?;
    let base = cell_base(id);
    // SAFETY: ObjectId granules come from alloc_object cells, which never
    // shrink; header words lie inside the object's cell.
    let (word1, word3) = unsafe {
        (
            *pin.cells.add((base + 1) as usize),
            *pin.cells.add((base + 3) as usize),
        )
    };
    let kind = (word3 >> 16) & 0xFF;
    if kind == ObjectKind::TypedArray as u64 {
        // SAFETY: same object cell as above; payload word lies in the header.
        let payload = unsafe { *pin.cells.add((base + 2) as usize) } as u32;
        return typed_set_fast(pin, vm, payload, index, value);
    }
    let elements_raw = word1 as u32;
    if kind == ObjectKind::Array as u64 {
        return overwrite_array_element(vm, id, word3, elements_raw, index, value)
            .or_else(|| append_array_element(vm, id, index, value));
    }
    if elements_raw == 0
        || kind == ObjectKind::Host as u64
        || word3 & u64::from(FLAG_EXTENSIBLE) == 0
        || vm.heap.header(id).shape != ShapeId::EMPTY
    {
        return None;
    }
    let mut proto = vm.heap.header(id).proto;
    while let Some(next) = proto {
        if is_integer_indexed(vm, next) && !typed_numeric_index_valid(vm, next, f64::from(index)) {
            return None;
        }
        proto = vm.heap.header(next).proto;
    }
    let elements = ElementsId::from_raw(elements_raw)?;
    let Some(mut kind) = vm.heap.elements.get_mut(elements) else {
        return Some(false);
    };
    let position = index as usize;
    if let ElementsKind::PackedF64(data) = &mut *kind
        && value.is_number()
        && position <= data.len()
    {
        let number = value.as_f64().unwrap_or(f64::NAN);
        if position == data.len() {
            data.push(number);
        } else {
            data[position] = number;
        }
        Some(true)
    } else if let ElementsKind::PackedI32(data) = &mut *kind
        && value.is_i32()
        && position <= data.len()
    {
        let int = value.as_i32_unchecked();
        if position == data.len() {
            data.push(int);
        } else {
            data[position] = int;
        }
        Some(true)
    } else if let ElementsKind::PackedValues(data) = &mut *kind
        && position <= data.len()
    {
        if position == data.len() {
            data.push(value);
        } else {
            data[position] = value;
        }
        Some(true)
    } else {
        kind.set(index, value);
        Some(true)
    }
}
#[inline(always)]
fn typed_get_fast(pin: &Pin, vm: &Vm, payload: u32, index: u32) -> Option<Value> {
    let view = *vm.heap.typed_arrays.get_raw(payload)?;
    let kind = view.kind;
    if matches!(
        kind,
        crate::realm::TYPED_DATA_VIEW
            | crate::realm::TYPED_FLOAT16
            | crate::realm::TYPED_BIGINT64
            | crate::realm::TYPED_BIGUINT64
    ) {
        return None;
    }
    if index >= view.length {
        return Some(Value::UNDEFINED);
    }
    let Some(buffer) = view.buffer else {
        return Some(Value::UNDEFINED);
    };
    let bbase = cell_base(buffer);
    // SAFETY: the buffer ObjectId comes from alloc_object cells, which never
    // shrink; its header words lie inside the cell.
    let (bpayload, bword3) = unsafe {
        (
            *pin.cells.add((bbase + 2) as usize) as u32,
            *pin.cells.add((bbase + 3) as usize),
        )
    };
    if (bword3 >> 16) & 0xFF != ObjectKind::ArrayBuffer as u64 {
        return Some(Value::UNDEFINED);
    }
    let Some(data) = vm.heap.array_buffers.get_raw(bpayload) else {
        return Some(Value::UNDEFINED);
    };
    let bytes = &data.bytes;
    let offset = view.byte_offset as usize;
    let value = if kind == crate::realm::TYPED_UINT8 || kind == crate::realm::TYPED_UINT8_CLAMPED {
        match bytes.get(offset + index as usize) {
            Some(&b) => Value::from_i32(i32::from(b)),
            None => Value::UNDEFINED,
        }
    } else if crate::realm::typed_elem_size(kind) == 4 {
        let start = offset + index as usize * 4;
        match bytes.get(start..start + 4) {
            Some(slice) => {
                let raw = u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]);
                if kind == crate::realm::TYPED_FLOAT32 {
                    Value::from_number(f64::from(f32::from_bits(raw)))
                } else if kind == crate::realm::TYPED_INT32 || raw <= i32::MAX as u32 {
                    Value::from_i32(raw as i32)
                } else {
                    Value::from_f64(f64::from(raw))
                }
            }
            None => Value::UNDEFINED,
        }
    } else if kind == crate::realm::TYPED_FLOAT64 {
        let start = offset + index as usize * 8;
        match bytes.get(start..start + 8) {
            Some(slice) => Value::from_f64(f64::from_le_bytes([
                slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
            ])),
            None => Value::UNDEFINED,
        }
    } else if kind == crate::realm::TYPED_INT8 {
        match bytes.get(offset + index as usize) {
            Some(&b) => Value::from_i32(i32::from(b as i8)),
            None => Value::UNDEFINED,
        }
    } else if kind == crate::realm::TYPED_INT16 || kind == crate::realm::TYPED_UINT16 {
        let start = offset + index as usize * 2;
        match bytes.get(start..start + 2) {
            Some(slice) => {
                let raw = u16::from_le_bytes([slice[0], slice[1]]);
                Value::from_i32(if kind == crate::realm::TYPED_INT16 {
                    i32::from(raw as i16)
                } else {
                    i32::from(raw)
                })
            }
            None => Value::UNDEFINED,
        }
    } else {
        Value::UNDEFINED
    };
    Some(value)
}
#[inline(always)]
fn typed_set_fast(pin: &Pin, vm: &mut Vm, payload: u32, index: u32, value: Value) -> Option<bool> {
    let view = *vm.heap.typed_arrays.get_raw(payload)?;
    let kind = view.kind;
    if matches!(
        kind,
        crate::realm::TYPED_DATA_VIEW
            | crate::realm::TYPED_FLOAT16
            | crate::realm::TYPED_BIGINT64
            | crate::realm::TYPED_BIGUINT64
    ) {
        return None;
    }
    let size = crate::realm::typed_elem_size(kind);
    let is_float = kind == crate::realm::TYPED_FLOAT32 || kind == crate::realm::TYPED_FLOAT64;
    if (!is_float && !value.is_i32()) || (!value.is_i32() && !value.is_f64()) {
        return None;
    }
    let buffer = view.buffer?;
    if crate::builtins::typed_array::view::buffer_is_immutable(vm, buffer) {
        return Some(false);
    }
    if index >= view.length {
        return Some(true);
    }
    let bbase = cell_base(buffer);
    // SAFETY: the buffer ObjectId comes from alloc_object cells, which never
    // shrink; its header words lie inside the cell.
    let (bpayload, bword3) = unsafe {
        (
            *pin.cells.add((bbase + 2) as usize) as u32,
            *pin.cells.add((bbase + 3) as usize),
        )
    };
    if (bword3 >> 16) & 0xFF != ObjectKind::ArrayBuffer as u64 {
        return Some(true);
    }
    let Some(mut data) = vm.heap.array_buffers.get_raw_mut(bpayload) else {
        return Some(true);
    };
    let int = value.as_i32().unwrap_or(0);
    let start = view.byte_offset as usize + index as usize * size;
    let Some(dst) = data.bytes.get_mut(start..start + size) else {
        return Some(true);
    };
    if kind == crate::realm::TYPED_UINT8 {
        dst[0] = int as u8;
    } else if kind == crate::realm::TYPED_INT32 {
        dst.copy_from_slice(&int.to_le_bytes());
    } else if kind == crate::realm::TYPED_UINT32 {
        dst.copy_from_slice(&(int as u32).to_le_bytes());
    } else if is_float {
        let number = if value.is_i32() {
            f64::from(int)
        } else {
            value.as_f64_unchecked()
        };
        if kind == crate::realm::TYPED_FLOAT32 {
            dst.copy_from_slice(&(number as f32).to_le_bytes());
        } else {
            dst.copy_from_slice(&number.to_le_bytes());
        }
    } else if kind == crate::realm::TYPED_UINT8_CLAMPED {
        dst[0] = int.clamp(0, 255) as u8;
    } else if kind == crate::realm::TYPED_INT8 {
        dst[0] = int as u8;
    } else if kind == crate::realm::TYPED_INT16 || kind == crate::realm::TYPED_UINT16 {
        dst.copy_from_slice(&(int as u16).to_le_bytes());
    } else {
        return None;
    }
    Some(true)
}
#[inline(always)]
pub(super) fn fast_add(left: Value, right: Value) -> Option<Value> {
    if Value::both_i32(left, right) {
        let x = left.as_i32_unchecked();
        let y = right.as_i32_unchecked();
        return Some(match x.checked_add(y) {
            Some(sum) => Value::from_i32(sum),
            None => Value::from_f64((i64::from(x) + i64::from(y)) as f64),
        });
    }
    if left.is_number() && right.is_number() {
        let sum = left.as_f64().unwrap_or(f64::NAN) + right.as_f64().unwrap_or(f64::NAN);
        return Some(Value::from_number(sum));
    }
    None
}
#[inline(always)]
pub(super) fn fast_sub(left: Value, right: Value) -> Option<Value> {
    if Value::both_i32(left, right) {
        let x = left.as_i32_unchecked();
        let y = right.as_i32_unchecked();
        return Some(match x.checked_sub(y) {
            Some(diff) => Value::from_i32(diff),
            None => Value::from_f64((i64::from(x) - i64::from(y)) as f64),
        });
    }
    if left.is_number() && right.is_number() {
        let diff = left.as_f64().unwrap_or(f64::NAN) - right.as_f64().unwrap_or(f64::NAN);
        return Some(Value::from_number(diff));
    }
    None
}
#[inline(always)]
pub(super) fn fast_mul(left: Value, right: Value) -> Option<Value> {
    if Value::both_i32(left, right) {
        return Some(mul_i32(left.as_i32_unchecked(), right.as_i32_unchecked()));
    }
    if left.is_number() && right.is_number() {
        let product = left.as_f64().unwrap_or(f64::NAN) * right.as_f64().unwrap_or(f64::NAN);
        return Some(Value::from_number(product));
    }
    None
}
fn mul_i32(left: i32, right: i32) -> Value {
    let product = i64::from(left) * i64::from(right);
    if product == 0 {
        return match (left < 0) != (right < 0) {
            true => Value::from_f64(-0.0),
            false => Value::from_i32(0),
        };
    }
    if i32::try_from(product).is_ok() {
        Value::from_i32(product as i32)
    } else {
        Value::from_f64(product as f64)
    }
}
#[inline(always)]
fn number_to_i32(value: Value) -> i32 {
    if value.is_i32() {
        return value.as_i32_unchecked();
    }
    to_int32(value.as_f64_unchecked())
}
#[inline(always)]
pub(super) fn fast_bit_op(op: Opcode, left: Value, right: Value) -> Option<Value> {
    let (x, y) = if Value::both_i32(left, right) {
        (left.as_i32_unchecked(), right.as_i32_unchecked())
    } else if left.is_number() && right.is_number() {
        (number_to_i32(left), number_to_i32(right))
    } else {
        return None;
    };
    let value = match op {
        Opcode::BitAnd => x & y,
        Opcode::BitOr => x | y,
        Opcode::BitXor => x ^ y,
        Opcode::Shl => x.wrapping_shl(y as u32 & 31),
        Opcode::Shr => x.wrapping_shr(y as u32 & 31),
        Opcode::Ushr => return Some(Value::from_u32((x as u32) >> (y as u32 & 31))),
        _ => return None,
    };
    Some(Value::from_i32(value))
}
#[inline(always)]
pub(super) fn fast_bit_imm(op: Opcode, left: Value, imm: i32) -> Option<Value> {
    let x = if left.is_i32() {
        left.as_i32_unchecked()
    } else if left.is_number() {
        number_to_i32(left)
    } else {
        return None;
    };
    let shift = imm as u32 & 31;
    let value = match op {
        Opcode::BitAnd => x & imm,
        Opcode::BitOr => x | imm,
        Opcode::BitXor => x ^ imm,
        Opcode::Shl => x.wrapping_shl(shift),
        Opcode::Shr => x.wrapping_shr(shift),
        Opcode::Ushr => return Some(Value::from_u32((x as u32) >> shift)),
        _ => return None,
    };
    Some(Value::from_i32(value))
}
#[inline(always)]
pub(super) fn fast_mul_imm(left: Value, imm: i32) -> Option<Value> {
    if left.is_i32() {
        return Some(mul_i32(left.as_i32_unchecked(), imm));
    }
    if left.is_number() {
        let product = left.as_f64().unwrap_or(f64::NAN) * f64::from(imm);
        return Some(Value::from_number(product));
    }
    None
}
#[inline(always)]
pub(super) fn fast_binary_const(op: BinaryConstOp, left: Value, right: Value) -> Option<Value> {
    match op {
        BinaryConstOp::Add => fast_add(left, right),
        BinaryConstOp::Sub | BinaryConstOp::NumericSub => fast_sub(left, right),
        BinaryConstOp::Mul => fast_mul(left, right),
        BinaryConstOp::Div => {
            if left.is_number() && right.is_number() {
                let quotient =
                    left.as_f64().unwrap_or(f64::NAN) / right.as_f64().unwrap_or(f64::NAN);
                Some(Value::from_number(quotient))
            } else {
                None
            }
        }
        BinaryConstOp::Mod => fast_mod_value(left, right),
        BinaryConstOp::BitAnd => fast_bit_op(Opcode::BitAnd, left, right),
        BinaryConstOp::BitOr => fast_bit_op(Opcode::BitOr, left, right),
        BinaryConstOp::BitXor => fast_bit_op(Opcode::BitXor, left, right),
        BinaryConstOp::Shl => fast_bit_op(Opcode::Shl, left, right),
        BinaryConstOp::Shr => fast_bit_op(Opcode::Shr, left, right),
        BinaryConstOp::Ushr => fast_bit_op(Opcode::Ushr, left, right),
        BinaryConstOp::StrictEq => strict_eq_fast(left, right).map(bool_value),
        BinaryConstOp::Lt => compare_fast(Opcode::Lt, left, right).map(bool_value),
        BinaryConstOp::Le => compare_fast(Opcode::Le, left, right).map(bool_value),
    }
}
#[inline(never)]
#[cold]
pub(super) fn binary_const_slow(
    vm: &mut Vm,
    host: Host<'_>,
    op: BinaryConstOp,
    left: Value,
    right: Value,
    pc: u32,
) -> Op {
    match op {
        BinaryConstOp::Add => ops::add_slow(vm, host, left, right, pc),
        BinaryConstOp::Sub => ops::sub_slow(vm, host, left, right, pc),
        BinaryConstOp::NumericSub => ops::numeric_sub_slow(vm, host, left, right, pc),
        BinaryConstOp::Mul => ops::mul_slow(vm, host, left, right, pc),
        BinaryConstOp::Div => ops::div_slow(vm, host, left, right, pc),
        BinaryConstOp::Mod => ops::mod_slow(vm, host, left, right, pc),
        BinaryConstOp::BitAnd => ops::bitwise_slow(vm, host, Opcode::BitAnd, left, right, pc),
        BinaryConstOp::BitOr => ops::bitwise_slow(vm, host, Opcode::BitOr, left, right, pc),
        BinaryConstOp::BitXor => ops::bitwise_slow(vm, host, Opcode::BitXor, left, right, pc),
        BinaryConstOp::Shl => ops::bitwise_slow(vm, host, Opcode::Shl, left, right, pc),
        BinaryConstOp::Shr => ops::bitwise_slow(vm, host, Opcode::Shr, left, right, pc),
        BinaryConstOp::Ushr => ops::bitwise_slow(vm, host, Opcode::Ushr, left, right, pc),
        BinaryConstOp::StrictEq => OpResult::Value(bool_value(strict_eq_value(vm, left, right))),
        BinaryConstOp::Lt => ops::lt_slow(vm, host, left, right, pc),
        BinaryConstOp::Le => ops::le_slow(vm, host, left, right, pc),
    }
}
#[inline(always)]
pub(super) fn strict_eq_fast(left: Value, right: Value) -> Option<bool> {
    if Value::both_i32(left, right) {
        return Some(left.as_i32_unchecked() == right.as_i32_unchecked());
    }
    if left.to_bits() == right.to_bits() {
        if left.is_f64() && left.as_f64_unchecked().is_nan() {
            return Some(false);
        }
        return Some(true);
    }
    if left.is_number() && right.is_number() {
        let a = left.as_f64().unwrap_or(f64::NAN);
        let b = right.as_f64().unwrap_or(f64::NAN);
        return Some(a == b);
    }
    None
}
#[inline(always)]
pub(super) fn ext_ordered_opcode(op_byte: u8) -> Opcode {
    match op_byte {
        x if x == ExtOp::Gt as u8 => Opcode::Lt,
        _ => Opcode::Le,
    }
}
#[inline(always)]
pub(super) fn ext_strict_not_eq(vm: &Vm, left: Value, right: Value) -> bool {
    let equal = match strict_eq_fast(left, right) {
        Some(equal) => equal,
        None => super::ops::strict_eq_value(vm, left, right),
    };
    !equal
}
#[inline]
pub(super) fn fast_read_upval(pin: &Pin, vm: &Vm, index: usize) -> Option<Value> {
    if index >= pin.upvals_len as usize {
        return None;
    }
    // SAFETY: `pin.upvals` points into the active frame's closure upvalue
    // vector, refreshed on every frame switch, and the index check bounds it.
    let raw = unsafe { (*pin.upvals.add(index)).raw() };
    let cell = vm.heap.upvalues.get_raw(raw)?;
    if !cell.open {
        return Some(cell.value);
    }
    let slot = cell.value.as_i32_unchecked() as usize;
    if slot >= vm.regs.len() {
        return Some(Value::UNDEFINED);
    }
    Some(pin.reg(slot))
}
#[inline]
pub(super) fn fast_write_upval(pin: &Pin, vm: &mut Vm, index: usize, value: Value) -> bool {
    if index >= pin.upvals_len as usize {
        return false;
    }
    // SAFETY: `pin.upvals` points into the active frame's closure upvalue
    // vector, refreshed on every frame switch, and the index check bounds it.
    let raw = unsafe { (*pin.upvals.add(index)).raw() };
    let Some(mut cell) = vm.heap.upvalues.get_raw_mut_same_bytes(raw) else {
        return false;
    };
    if !cell.open {
        cell.value = value;
        return true;
    }
    let slot = cell.value.as_i32_unchecked() as usize;
    if slot < vm.regs.len() {
        pin.set_reg(slot, value);
    }
    true
}
#[inline(always)]
pub(super) fn compare_fast(op: Opcode, left: Value, right: Value) -> Option<bool> {
    if Value::both_i32(left, right) {
        let x = left.as_i32_unchecked();
        let y = right.as_i32_unchecked();
        return Some(if op == Opcode::Lt { x < y } else { x <= y });
    }
    if left.is_number() && right.is_number() {
        let x = left.as_f64().unwrap_or(f64::NAN);
        let y = right.as_f64().unwrap_or(f64::NAN);
        return Some(if op == Opcode::Lt { x < y } else { x <= y });
    }
    None
}
#[inline(never)]
#[cold]
fn cold_compare(vm: &mut Vm, host: Host<'_>, op: Opcode, left: Value, right: Value, pc: u32) -> Op {
    if op == Opcode::Lt {
        ops::lt_slow(vm, host, left, right, pc)
    } else {
        ops::le_slow(vm, host, left, right, pc)
    }
}
pub(super) fn compare_op(
    vm: &mut Vm,
    host: Host<'_>,
    op: Opcode,
    left: Value,
    right: Value,
    pc: u32,
) -> Op {
    match compare_fast(op, left, right) {
        Some(value) => OpResult::Value(bool_value(value)),
        None => cold_compare(vm, host, op, left, right, pc),
    }
}
#[inline]
pub(super) fn compare_verdict(
    vm: &mut Vm,
    host: Host<'_>,
    op: Opcode,
    left: Value,
    right: Value,
    pc: u32,
) -> CompareVerdict {
    if let Some(value) = compare_fast(op, left, right) {
        return CompareVerdict::Bool(value);
    }
    match cold_compare(vm, host, op, left, right, pc) {
        OpResult::Value(value) => CompareVerdict::Bool(ops::to_boolean(vm, value)),
        OpResult::Caught => CompareVerdict::Caught,
        OpResult::Unhandled => CompareVerdict::Unhandled,
    }
}
#[inline(always)]
pub(super) fn fast_return(
    vm: &mut Vm,
    pin: &mut Pin,
    value: Value,
    pc: &mut u32,
    chunk_id: &mut ChunkId,
    reg_base: &mut usize,
) -> bool {
    let frames_len = vm.frames.len();
    if frames_len < 2 {
        return false;
    }
    let frame = vm.frames[frames_len - 1];
    if frame.flags & (FRAME_IS_ENTRY | FRAME_IS_INVOKE | FRAME_IS_GENERATOR) != 0 {
        return false;
    }
    if frame.has_cold() {
        let Some(cold) = vm.cold_frames.get(frame.cold_idx as usize) else {
            return false;
        };
        if cold.pending_completion.is_some() {
            return false;
        }
    }
    let mut value = value;
    if frame.has_flag(FRAME_IS_CONSTRUCT) {
        let instance = pin.reg(frame.reg_base as usize);
        if !value.is_object() {
            // A subclass may return nothing else than `undefined`, and only after `super()`.
            // The slow path throws the errors for that.
            let invalid = !value.is_undefined() || instance.is_empty();
            if invalid && super::call::chunk_is_derived_ctor(vm, frame.chunk) {
                return false;
            }
            value = instance;
        }
        super::call::instance::learn(vm, instance);
    }
    let caller: CallFrame = vm.frames[frames_len - 2];
    let Some(caller_body) = Pin::pinned_chunk(vm, caller.chunk) else {
        return false;
    };
    pin.point_at(caller_body);
    let caller_has_upvals = !caller_body.upvalues.is_empty();
    let top = (caller.reg_base as usize).saturating_add(usize::from(caller_body.max_regs));
    if vm.open_upvals_top > frame.reg_base {
        super::upvalue::close_upvalues(vm, frame.reg_base);
    }
    if let Some(entry) = vm.chunks.get_mut(frame.chunk) {
        entry.active_frames = entry.active_frames.saturating_sub(1);
    }
    if frame.has_cold() {
        let index = frame.cold_idx as usize;
        if index + 1 == vm.cold_frames.len() {
            vm.cold_frames.pop();
        } else if let Some(cold) = vm.cold_frames.get_mut(index) {
            *cold = CallFrameCold::new();
        }
    }
    vm.frames.pop();
    vm.active_frames = vm.active_frames.saturating_sub(1);
    if vm.regs.len() < top {
        vm.regs.resize(top, Value::UNDEFINED);
        pin.reload_regs(vm);
    } else {
        vm.regs.truncate(top);
    }
    *pc = caller.pc;
    *chunk_id = caller.chunk;
    *reg_base = caller.reg_base as usize;
    pin.reload_cells(vm);
    if caller_has_upvals {
        pin.reload_closure(vm, caller.closure);
    } else {
        pin.upvals = core::ptr::null();
        pin.upvals_len = 0;
    }
    let dest = caller.reg_base as usize + usize::from(frame.ret_dst);
    if dest < top {
        pin.set_reg(dest, value);
    }
    if frame.has_flag(FRAME_IS_SUPER) {
        pin.set_reg(caller.reg_base as usize, value);
    }
    true
}
#[inline(always)]
pub(super) fn fast_mod_value(left: Value, right: Value) -> Option<Value> {
    if Value::both_i32(left, right) {
        let divisor = right.as_i32_unchecked();
        if divisor == 0 {
            return Some(Value::from_f64(f64::NAN));
        }
        let dividend = left.as_i32_unchecked();
        let rem = if divisor > 0 && divisor & (divisor - 1) == 0 {
            let mask = divisor - 1;
            if dividend < 0 {
                -((dividend.wrapping_neg() as u32 & mask as u32) as i32)
            } else {
                dividend & mask
            }
        } else {
            dividend.wrapping_rem(divisor)
        };
        if rem == 0 && dividend < 0 {
            return Some(Value::from_f64(-0.0));
        }
        return Some(Value::from_i32(rem));
    }
    if left.is_number() && right.is_number() {
        let rem = left.as_f64().unwrap_or(f64::NAN) % right.as_f64().unwrap_or(f64::NAN);
        return Some(Value::from_number(rem));
    }
    None
}
pub(super) fn mod_op(vm: &mut Vm, host: Host<'_>, left: Value, right: Value, pc: u32) -> Op {
    if let Some(value) = fast_mod_value(left, right) {
        return OpResult::Value(value);
    }
    ops::mod_slow(vm, host, left, right, pc)
}
/// Outcome of a slow backward-jump fuel or tier-up check.
pub(super) enum BackwardOutcome {
    Continue,
    Caught,
    Yield,
    Return,
}
/// Loop iterations between two calls of `backward_slow`. Pages always run with a step budget, and
/// charging every iteration on its own took up to a tenth of the time of numeric code.
pub(super) const CHECKED_EDGES: u32 = 4;

#[cold]
#[inline(never)]
pub(super) fn backward_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    instr_pc: u32,
    target: u32,
    back_edges: u32,
    threshold: u32,
) -> BackwardOutcome {
    if vm.fuel != u64::MAX {
        vm.fuel = vm.fuel.saturating_sub(u64::from(CHECKED_EDGES));
        if vm.fuel == 0 {
            return match super::exception::fuel_exhausted(vm, instr_pc) {
                OpResult::Caught => BackwardOutcome::Caught,
                _ => BackwardOutcome::Return,
            };
        }
    }
    if vm.heap.live_bytes() >= vm.heap.gc_threshold() {
        let _ = vm.collect_garbage(host);
    }
    if back_edges >= threshold {
        vm.tier_up.lengthen();
        vm.tier_up_yields = vm.tier_up_yields.saturating_add(1);
        if let Some(frame) = vm.frames.last_mut() {
            frame.pc = target;
        }
        return BackwardOutcome::Yield;
    }
    BackwardOutcome::Continue
}
/// Runs an async function body to completion and settles its returned Promise.
#[allow(clippy::too_many_arguments)]
pub(super) fn call_async_closure(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: ObjectId,
    chunk: ChunkId,
    max_regs: usize,
    strict: bool,
    this: Value,
    args: &[Value],
    guarded: bool,
) -> Result<Value, JsError> {
    if let Some(res) = super::iter::call_async_fn(vm, host, callee, this, args) {
        return res;
    }
    if !guarded {
        let Some(guard) = super::NativeCallGuard::enter(vm) else {
            return Err(JsError::new(
                crate::error::ErrorKind::RangeError,
                super::call::ERR_MAX_STACK,
            ));
        };
        let vm = &mut *guard.vm;
        return run_async_closure_body(vm, host, callee, chunk, max_regs, strict, this, args);
    }
    run_async_closure_body(vm, host, callee, chunk, max_regs, strict, this, args)
}
#[allow(clippy::too_many_arguments)]
fn run_async_closure_body(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: ObjectId,
    chunk: ChunkId,
    max_regs: usize,
    strict: bool,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let frames_len = vm.frames.len();
    let handles_len = vm.handle_stack.len();
    super::call::push_invoke_frame(vm, callee, chunk, max_regs, strict, this, args)?;
    let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        loop {
            if let RunStep::Return(value) = vm.run_u32(host) {
                break value;
            }
        }
    }));
    let value = match run {
        Ok(value) => value,
        Err(payload) => {
            while vm.frames.len() > frames_len {
                super::call_cold::pop_frame_after_panic(vm);
            }
            match vm.frames.last().copied() {
                Some(caller) => super::call::restore_regs(vm, super::call::caller_top(vm, caller)),
                None => vm.regs.clear(),
            }
            vm.handle_stack.truncate(handles_len);
            vm.active_frames = vm.frames.len() as u32;
            vm.clear_pending();
            std::panic::resume_unwind(payload);
        }
    };
    if let Some(error) = vm.pending_error.take() {
        vm.pending_throw = None;
        return Err(error);
    }
    if let Some(reason) = vm.pending_throw.take() {
        return settle_async_promise(vm, host, reason, true);
    }
    settle_async_promise(vm, host, value, false)
}
fn settle_async_promise(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    rejected: bool,
) -> Result<Value, JsError> {
    let promise_atom = vm.atoms.intern("Promise");
    let Some(binding) = vm.global_binding(promise_atom) else {
        return if rejected {
            Err(exception::thrown_to_error(vm, host, value))
        } else {
            Ok(value)
        };
    };
    let method_atom = vm.atoms.intern(if rejected { "reject" } else { "resolve" });
    let base = vm.enter_roots();
    vm.root_temp(value);
    vm.root_temp(binding.value);
    let result = property::get_property(vm, host, binding.value, method_atom).and_then(|method| {
        vm.root_temp(method);
        vm.call_value(method, binding.value, &[value], host)
    });
    vm.exit_roots(base);
    result
}
