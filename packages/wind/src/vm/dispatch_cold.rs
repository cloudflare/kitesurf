// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Hot per-opcode element, typed-array, arithmetic, compare, and upvalue helpers.
use crate::builtins::number_ops::to_int32;
use crate::compiler::bytecode::{BinaryConstOp, ChunkBody, ExtOp, InlineCache, Opcode};
use crate::heap::{ElementsKind, FLAG_EXTENSIBLE, ObjectKind};
use crate::host::HostHooks;
use crate::value::{ElementsId, ObjectId, ShapeId, Value};
use super::fast_ops::{append_array_element, overwrite_array_element};
use super::dispatch::{bool_value, cell_base};
use super::property::{is_integer_indexed, typed_numeric_index_valid};
use super::frame::CallFrame;
use super::ops::strict_eq_value;
use super::{ops, OpResult, Vm};
type Host<'a> = &'a mut dyn HostHooks<Vm>;
type Op = OpResult;
/// What the loop keeps of the running function. V8 has few registers, so anything that one read
/// can find through `vm` or `body` is not here, and rare instructions ask the frame.
#[derive(Clone, Copy)]
pub(super) struct Pin {
    body: *const ChunkBody,
    /// The first register of the function. All of them move when a call makes room for more, so
    /// this is taken again after anything that may have called a function.
    pub(super) regs: *mut Value,
    upvals: *const crate::value::UpvalId,
    upvals_len: u32,
}
/// A function and the instruction to continue with. What moves the loop returns one: a variable
/// whose address leaves the loop is in memory, and then each instruction waits for the last one.
#[derive(Clone, Copy)]
pub(super) struct Resume {
    pub(super) pin: Pin,
    pub(super) pc: *const u32,
}
impl Resume {
    /// Continues in `frame`, whose `body` must not be zero. The caller often has it at hand, and
    /// reading it back from the stack of frames would only take longer.
    #[inline(always)]
    pub(super) fn at(vm: &mut Vm, frame: &CallFrame) -> Self {
        let pin = Pin {
            body: core::ptr::with_exposed_provenance(frame.body),
            regs: vm.regs.as_mut_ptr().wrapping_add(frame.reg_base as usize),
            upvals: core::ptr::with_exposed_provenance(frame.upvals),
            upvals_len: frame.upvals_len,
        };
        let pc = pin.address(frame.pc);
        Self { pin, pc }
    }
    /// Continues in the top frame after anything but the fast paths has changed the frames: an
    /// exception, an accessor, `super()` or a call that had to prepare something.
    #[inline(never)]
    pub(super) fn top(vm: &mut Vm) -> Option<Self> {
        let frame = vm.frames.last().copied()?;
        if frame.body == 0 {
            super::exception::fetch_error(vm, frame.chunk, frame.pc);
            return None;
        }
        Some(Self::at(vm, &frame))
    }
}
impl Pin {
    /// Finds the registers of the running function again. Its frame knows where they start, so
    /// the loop does not have to.
    #[inline(always)]
    pub(super) fn registers(vm: &mut Vm) -> *mut Value {
        let base = vm.top_reg_base();
        vm.regs.as_mut_ptr().wrapping_add(base)
    }
    /// Stores what a helper returned and finds the registers again, because the helper may have
    /// moved them.
    #[inline(always)]
    pub(super) fn store_result(vm: &mut Vm, dest: u8, value: Value) -> *mut Value {
        let base = vm.top_reg_base();
        if let Some(register) = vm.regs.get_mut(base + usize::from(dest)) {
            *register = value;
        }
        vm.regs.as_mut_ptr().wrapping_add(base)
    }
    /// The address of an instruction. Frames and helpers know instructions by their numbers, and
    /// the loop by their addresses, which spares it the start of the code.
    #[inline(always)]
    pub(super) fn address(self, index: u32) -> *const u32 {
        self.body().code.as_ptr().wrapping_add(index as usize)
    }
    /// The number of the instruction at `pc`. Calls keep it in the frame, and helpers that can
    /// throw look for a handler with it.
    #[inline(always)]
    pub(super) fn index(self, pc: *const u32) -> u32 {
        let start = self.body().code.as_ptr().addr();
        (pc.addr().wrapping_sub(start) / size_of::<u32>()) as u32
    }
    #[inline(always)]
    pub(super) fn reg(self, index: usize) -> Value {
        // SAFETY: frame registers extend to reg_base + max_regs when pushed,
        // and verify_chunk bounds every operand below max_regs.
        unsafe { *self.regs.add(index) }
    }
    #[inline(always)]
    pub(super) fn set_reg(self, index: usize, value: Value) {
        // SAFETY: frame registers extend to reg_base + max_regs when pushed,
        // and verify_chunk bounds every operand below max_regs.
        unsafe { *self.regs.add(index) = value }
    }
    #[inline(always)]
    fn body<'a>(self) -> &'a ChunkBody {
        // SAFETY: the address comes from an active frame. evict_chunk spares those, and
        // lazy_op renews the frame of the stub it replaces, which is the only one of it.
        unsafe { &*self.body }
    }
    #[inline(always)]
    pub(super) fn const_at(self, index: u16) -> Value {
        // SAFETY: verify_chunk bounds every const index, and the consts slice
        // stays resident with the body.
        unsafe { *self.body().consts.as_ptr().add(usize::from(index)) }
    }
    #[inline(always)]
    pub(super) fn raw(self, vm: &mut Vm) -> super::ic::RawView {
        super::ic::RawView {
            cells: vm.heap.cells.as_mut_ptr() as *mut u64,
            pics: self.body().pics.as_ptr(),
        }
    }
    /// Refers to the cache where it is. A copy would go through memory, as some of the functions
    /// that take one are not inlined.
    #[inline(always)]
    pub(super) fn ic_at<'a>(self, index: u8) -> &'a InlineCache {
        // SAFETY: the active frame pins the chunk body, whose IC storage stays
        // fixed while resident; verify_chunk bounds every IC index.
        unsafe { &*self.body().ics.as_ptr().add(usize::from(index)) }
    }
}
/// The cells of all objects. The loop does not keep their address: V8 would put it on the stack,
/// and taking it from there costs as much as reading it from `vm`.
#[inline(always)]
fn cells(vm: &Vm) -> *const u64 {
    vm.heap.cells.as_ptr() as *const u64
}
#[derive(Clone, Copy)]
pub(super) enum CompareVerdict {
    Bool(bool),
    Caught,
    Unhandled,
}
#[inline(always)]
pub(super) fn own_inline_get(vm: &Vm, cache: &InlineCache, id: ObjectId) -> Option<Value> {
    let cells = cells(vm);
    let slot = cache.slot_or_pic & 0x7FFF;
    let base = cell_base(id);
    let word_index = base + 4 + slot;
    // SAFETY: ObjectId granules come from alloc_object cells, which never
    // shrink; the shape check and inline_cap bound the slot inside the cell.
    unsafe {
        let shape_word = *cells.add(base as usize);
        if (shape_word as u32) != cache.shape.0 {
            return None;
        }
        let word3 = *cells.add((base + 3) as usize);
        if slot >= ((word3 >> 24) & 0xFF) as u32 {
            return None;
        }
        Some(Value::from_bits(*cells.add(word_index as usize)))
    }
}
#[inline(always)]
pub(super) fn fast_get_elem(vm: &Vm, obj: Value, key: Value) -> Option<Value> {
    let cells = cells(vm);
    let id = obj.as_object()?;
    let index = super::ic::element_value_to_index(vm, key)?;
    let base = cell_base(id);
    // SAFETY: ObjectId granules come from alloc_object cells, which never
    // shrink; header words lie inside the object's cell.
    let (word1, word3) = unsafe {
        (
            *cells.add((base + 1) as usize),
            *cells.add((base + 3) as usize),
        )
    };
    let kind = (word3 >> 16) & 0xFF;
    if kind == ObjectKind::TypedArray as u64 {
        // SAFETY: same object cell as above; payload word lies in the header.
        let payload = unsafe { *cells.add((base + 2) as usize) } as u32;
        return typed_get_fast(vm, payload, index);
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
pub(super) fn fast_set_elem(vm: &mut Vm, target: Value, key: Value, value: Value) -> Option<bool> {
    let cells = cells(vm);
    let id = target.as_object()?;
    let index = super::ic::element_value_to_index(vm, key)?;
    let base = cell_base(id);
    // SAFETY: ObjectId granules come from alloc_object cells, which never
    // shrink; header words lie inside the object's cell.
    let (word1, word3) = unsafe {
        (
            *cells.add((base + 1) as usize),
            *cells.add((base + 3) as usize),
        )
    };
    let kind = (word3 >> 16) & 0xFF;
    if kind == ObjectKind::TypedArray as u64 {
        // SAFETY: same object cell as above; payload word lies in the header.
        let payload = unsafe { *cells.add((base + 2) as usize) } as u32;
        return typed_set_fast(vm, payload, index, value);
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
        if is_integer_indexed(vm, next)
            && !typed_numeric_index_valid(vm, &mut crate::DefaultHost, next, f64::from(index))
        {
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
fn typed_get_fast(vm: &Vm, payload: u32, index: u32) -> Option<Value> {
    let cells = cells(vm);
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
            *cells.add((bbase + 2) as usize) as u32,
            *cells.add((bbase + 3) as usize),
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
        Value::from_i32(i32::from(*bytes.get(offset + index as usize)?))
    } else if crate::realm::typed_elem_size(kind) == 4 {
        let start = offset + index as usize * 4;
        let raw = u32::from_le_bytes(bytes.get(start..start + 4)?.try_into().ok()?);
        if kind == crate::realm::TYPED_FLOAT32 {
            Value::from_number(f64::from(f32::from_bits(raw)))
        } else if kind == crate::realm::TYPED_INT32 || raw <= i32::MAX as u32 {
            Value::from_i32(raw as i32)
        } else {
            Value::from_f64(f64::from(raw))
        }
    } else if kind == crate::realm::TYPED_FLOAT64 {
        let start = offset + index as usize * 8;
        let bytes = bytes.get(start..start + 8)?.try_into().ok()?;
        Value::from_f64(f64::from_le_bytes(bytes))
    } else if kind == crate::realm::TYPED_INT8 {
        Value::from_i32(i32::from(*bytes.get(offset + index as usize)? as i8))
    } else if kind == crate::realm::TYPED_INT16 || kind == crate::realm::TYPED_UINT16 {
        let start = offset + index as usize * 2;
        let raw = u16::from_le_bytes(bytes.get(start..start + 2)?.try_into().ok()?);
        Value::from_i32(if kind == crate::realm::TYPED_INT16 {
            i32::from(raw as i16)
        } else {
            i32::from(raw)
        })
    } else {
        return None;
    };
    Some(value)
}
#[inline(always)]
fn typed_set_fast(vm: &mut Vm, payload: u32, index: u32, value: Value) -> Option<bool> {
    let cells = cells(vm);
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
            *cells.add((bbase + 2) as usize) as u32,
            *cells.add((bbase + 3) as usize),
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
    let dst = data.bytes.get_mut(start..start + size)?;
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
#[inline(always)]
pub(super) fn fast_read_upval(pin: Pin, vm: &Vm, index: usize) -> Option<Value> {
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
    Some(vm.regs.get(slot).copied().unwrap_or(Value::UNDEFINED))
}
/// Reads what `fast_read_upval` does not find. That is an error, unless the closure of the frame
/// has more variables than the frame says.
#[cold]
#[inline(never)]
pub(super) fn read_upval_slow(vm: &mut Vm, index: usize, pc: u32) -> Op {
    let frame = vm.frames.len() - 1;
    match super::upvalue::read_upval(vm, frame, index) {
        Some(value) => OpResult::Value(value),
        None => super::exception::upvalue_error(vm, pc),
    }
}
#[inline(always)]
pub(super) fn fast_write_upval(pin: Pin, vm: &mut Vm, index: usize, value: Value) -> bool {
    if index >= pin.upvals_len as usize {
        return false;
    }
    // SAFETY: `pin.upvals` points into the active frame's closure upvalue
    // vector, refreshed on every frame switch, and the index check bounds it.
    let raw = unsafe { (*pin.upvals.add(index)).raw() };
    let Some(mut cell) = vm.heap.upvalues.get_raw_mut_storing(raw, value) else {
        return false;
    };
    if !cell.open {
        cell.value = value;
        return true;
    }
    let slot = cell.value.as_i32_unchecked() as usize;
    if let Some(register) = vm.regs.get_mut(slot) {
        *register = value;
    }
    true
}
#[cold]
#[inline(never)]
pub(super) fn write_upval_slow(vm: &mut Vm, index: usize, value: Value, pc: u32) -> Op {
    let frame = vm.frames.len() - 1;
    if super::upvalue::write_upval(vm, frame, index, value) {
        OpResult::Value(value)
    } else {
        super::exception::upvalue_error(vm, pc)
    }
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
#[cold]
#[inline(never)]
pub(super) fn cold_compare(
    vm: &mut Vm,
    host: Host<'_>,
    op: Opcode,
    left: Value,
    right: Value,
    pc: u32,
) -> Op {
    if op == Opcode::Lt {
        ops::lt_slow(vm, host, left, right, pc)
    } else {
        ops::le_slow(vm, host, left, right, pc)
    }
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
/// The remainder of two numbers, or `EMPTY` for anything else. This is a call from the loop, and
/// an `Option` would come back through memory.
#[inline(never)]
pub(super) fn mod_numbers(left: Value, right: Value) -> Value {
    fast_mod_value(left, right).unwrap_or(Value::EMPTY)
}
/// How many rounds of a loop pass between two looks at the size of the heap. More would let a loop
/// that builds large strings go too far beyond the threshold.
const BACK_EDGES_PER_CHECK: u32 = 8;

/// The jumps back since the interpreter was entered. The loop itself only counts down what is
/// `left` until the next check, as every value that it keeps competes for a register.
pub(super) struct BackEdges {
    pub(super) left: u32,
    next_check: u32,
    threshold: u32,
}

impl BackEdges {
    /// The first one checks. A built-in can call a function with a short loop many times, and
    /// each of these calls enters the interpreter anew.
    pub(super) const fn new(threshold: u32) -> Self {
        Self {
            left: 1,
            next_check: 1,
            threshold,
        }
    }

    /// Plans the next check, and returns how many jumps there were. Without a budget of steps
    /// `left` is zero here, but the last steps of a budget are all checked.
    pub(super) fn advance(&mut self, left: u32) -> u32 {
        let count = self.next_check.wrapping_sub(left);
        let next = count.wrapping_add(BACK_EDGES_PER_CHECK).min(self.threshold);
        self.next_check = next;
        self.left = next.wrapping_sub(count);
        count
    }
}

/// Outcome of a slow backward-jump fuel or tier-up check.
pub(super) enum BackwardOutcome {
    Continue,
    Caught,
    Yield,
    Return,
}
#[cold]
#[inline(never)]
pub(super) fn backward_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    instr_pc: u32,
    target: u32,
    left: u32,
    back_edges: &mut BackEdges,
) -> BackwardOutcome {
    let count = back_edges.advance(left);
    if vm.fuel != u64::MAX {
        vm.fuel = vm.fuel.saturating_sub(1);
        if vm.fuel == 0 {
            return match super::exception::fuel_exhausted(vm, instr_pc) {
                OpResult::Caught => BackwardOutcome::Caught,
                _ => BackwardOutcome::Return,
            };
        }
    }
    if vm.heap.live_bytes() >= vm.heap.gc_threshold() {
        let _ = vm.collect_due(host);
    }
    if count >= back_edges.threshold {
        vm.tier_up.lengthen();
        vm.tier_up_yields = vm.tier_up_yields.saturating_add(1);
        if let Some(frame) = vm.frames.last_mut() {
            frame.pc = target;
        }
        return BackwardOutcome::Yield;
    }
    BackwardOutcome::Continue
}
