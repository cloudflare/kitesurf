// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Hot per-opcode element, typed-array, arithmetic, compare, and upvalue helpers.
use crate::builtins::number_ops::to_int32;
use crate::compiler::bytecode::{BinaryConstOp, ChunkBody, ExtOp, InlineCache, Opcode};
use crate::heap::{ElementsKind, FLAG_EXTENSIBLE, ObjectKind, TypedArrayData};
use crate::realm;
use crate::host::HostHooks;
use crate::value::{ElementsId, ObjectId, ShapeId, Value};
use super::fast_ops::{append_array_element, overwrite_array_element, set_lone_element};
use super::frame::CallFrame;
use super::{exception, ops, slot, OpResult, Vm};
type Host<'a> = &'a mut dyn HostHooks<Vm>;
type Op = OpResult;
#[inline]
pub(super) fn bool_value(value: bool) -> Value {
    if value { Value::TRUE } else { Value::FALSE }
}
#[inline(always)]
pub(super) fn cell_base(id: ObjectId) -> u32 {
    id.raw() << 1
}
/// What the loop keeps of the running function. V8 has few registers, so anything that one read
/// can find through `vm` or `body` is not here, and rare instructions ask the frame.
#[derive(Clone, Copy)]
pub(crate) struct Pin {
    /// The first register of the function. All of them move when a call makes room for more, so
    /// this is taken again after anything that may have called a function.
    pub(crate) regs: *mut Value,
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
        let regs = vm.regs.as_mut_ptr();
        Self::at_regs(vm, regs, frame)
    }
    /// Builds a `Resume` from a pre-fetched register base so callers holding a frame reference
    /// inside `vm.frames` do not have to copy the 40-byte `CallFrame` first.
    #[inline(always)]
    pub(super) fn at_regs(vm: &Vm, regs: *mut Value, frame: &CallFrame) -> Self {
        let (ptrs, pc_upvals) = (frame.ptrs(), frame.pc_upvals());
        let regs = regs.wrapping_add(frame.reg_base() as usize);
        let pin = Pin { regs };
        slot::set_active_body(ptrs.body());
        let code = pin.body(vm).code.as_ptr();
        let (upvals, upvals_len) = (ptrs.upvals(), (pc_upvals >> 32) as u32);
        slot::set_active_rest(code.expose_provenance(), upvals, upvals_len);
        #[cfg(any(test, debug_assertions))]
        super::raw_check::set_active(vm, frame);
        let pc = code.wrapping_add(pc_upvals as u32 as usize);
        Self { pin, pc }
    }
    /// Continues in `frame` at a cached code address, skipping the body's code pointer read.
    /// Only for newly pushed frames whose `pc` is zero.
    #[inline(always)]
    pub(super) fn at_code(vm: &mut Vm, frame: &CallFrame, code: usize) -> Self {
        slot::set_active_frame(frame.body(), code, frame.upvals(), frame.upvals_len());
        #[cfg(any(test, debug_assertions))]
        super::raw_check::set_active_code(vm, frame, code);
        let regs = vm.regs.as_mut_ptr().wrapping_add(frame.reg_base() as usize);
        let pin = Pin { regs };
        let pc = core::ptr::with_exposed_provenance(code);
        Self { pin, pc }
    }
    /// Continues in the top frame after anything but the fast paths has changed the frames: an
    /// exception, an accessor, `super()` or a call that had to prepare something.
    #[inline(always)]
    pub(super) fn top(vm: &mut Vm) -> Option<Self> {
        let frame = vm.frames.last().copied()?;
        if frame.body() == 0 {
            super::exception::fetch_error(vm, frame.chunk(), frame.pc());
            return None;
        }
        Some(Self::at(vm, &frame))
    }
}
impl Pin {
    /// Finds the registers of the running function again. Its frame knows where they start, so
    /// the loop does not have to.
    #[cfg(test)]
    #[cold]
    #[inline(never)]
    pub(super) fn registers(vm: &mut Vm) -> *mut Value {
        let base = vm.top_reg_base();
        vm.regs.as_mut_ptr().wrapping_add(base)
    }
    /// The address of an instruction. Frames and helpers know instructions by their numbers, and
    /// the loop by their addresses, which spares it the start of the code.
    #[inline(always)]
    pub(super) fn address(self, index: u32) -> *const u32 {
        core::ptr::with_exposed_provenance::<u32>(slot::active_code()).wrapping_add(index as usize)
    }
    /// The number of the instruction at `pc`. Calls keep it in the frame, and helpers that can
    /// throw look for a handler with it.
    #[inline(always)]
    pub(super) fn index(self, pc: *const u32) -> u32 {
        let start = slot::active_code();
        (pc.addr().wrapping_sub(start) / size_of::<u32>()) as u32
    }
    #[inline(always)]
    #[allow(
        unsafe_code,
        reason = "reads verifier-bounded register slot through active frame pointer"
    )]
    pub(super) fn reg(self, index: usize) -> Value {
        #[cfg(any(test, debug_assertions))]
        super::raw_check::check_reg(self.regs, index);
        // SAFETY: helpers and GC re-derive `regs`, `drop_unused_registers` keeps live frames,
        // and `prepare` plus `verify_chunk` bound `index` below the active frame's `reg_end`.
        unsafe { *self.regs.add(index) }
    }
    #[inline(always)]
    #[allow(
        unsafe_code,
        reason = "writes verifier-bounded register slot through active frame pointer"
    )]
    pub(super) fn set_reg(self, index: usize, value: Value) {
        #[cfg(any(test, debug_assertions))]
        super::raw_check::check_reg(self.regs, index);
        // SAFETY: helpers and GC re-derive `regs`, `drop_unused_registers` keeps live frames,
        // and `prepare` plus `verify_chunk` bound `index` below the active frame's `reg_end`.
        unsafe { *self.regs.add(index) = value }
    }
    #[inline(always)]
    pub(super) fn body(self, vm: &Vm) -> &ChunkBody {
        active_chunk_body(vm)
    }
    #[inline(always)]
    #[allow(
        unsafe_code,
        reason = "reads verifier-bounded constant slot from active chunk"
    )]
    pub(super) fn const_at(self, vm: &Vm, index: usize) -> Value {
        // SAFETY: verify_chunk bounds every const index, and the consts slice
        // stays resident with the body.
        unsafe { *self.body(vm).consts.as_ptr().add(index) }
    }
    #[inline(always)]
    pub(super) fn raw(self, vm: &mut Vm) -> super::ic::RawView {
        let cells = vm.heap.cells.as_mut_ptr() as *mut u64;
        super::ic::RawView {
            cells,
            pics: self.body(vm).pics.as_ptr(),
        }
    }
    /// Refers to the cache where it is. A copy would go through memory, as some of the functions
    /// that take one are not inlined.
    #[inline(always)]
    pub(super) fn ic_at(self, vm: &Vm, index: u8) -> &InlineCache {
        active_ic(vm, index)
    }
}
#[inline(always)]
#[allow(
    unsafe_code,
    reason = "indexes verifier-bounded warmed inline cache slot"
)]
pub(in crate::vm) fn active_ic(vm: &Vm, index: u8) -> &InlineCache {
    // SAFETY: `active_chunk_body(vm)` pins the running frame's resident `ChunkBody`, while
    // `verify_chunk` and `warm_ics` ensure `index < body.ics.len()` before execution.
    unsafe { &*active_chunk_body(vm).ics.as_ptr().add(usize::from(index)) }
}
#[inline(always)]
#[cfg_attr(not(any(test, debug_assertions)), allow(unused_variables))]
#[allow(
    unsafe_code,
    reason = "reconstructs pinned active ChunkBody reference from exposed address"
)]
pub(in crate::vm) fn active_chunk_body(vm: &Vm) -> &ChunkBody {
    #[cfg(any(test, debug_assertions))]
    super::raw_check::check_active_body(vm, super::slot::active_body());
    // SAFETY: frame switches set `ACTIVE_BODY` from the pinned resident chunk, and
    // `VerifiedChunkBody::mutate` re-exposes `ChunkBody` and `code` after every `&mut` write.
    unsafe { &*core::ptr::with_exposed_provenance(super::slot::active_body()) }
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
pub(super) fn fast_get_elem(vm: &Vm, obj: Value, key: Value) -> Option<Value> {
    let index = super::ic::element_value_to_index(vm, key)?;
    fast_get_elem_index(vm, obj, index)
}
#[inline(always)]
#[allow(
    unsafe_code,
    reason = "reads live object header and inline dense elements through cells pointer"
)]
pub(super) fn fast_get_elem_index(vm: &Vm, obj: Value, index: u32) -> Option<Value> {
    let cells = cells(vm);
    let id = obj.as_object()?;
    let base = cell_base(id);
    // SAFETY: `id` is a live object whose 4-word header fits in `cells` (`trim_pages` drops
    // only trailing free pages), and `cells` was just taken from `&Vm` with no allocation.
    let (word1, word3) = unsafe {
        (
            *cells.add((base + 1) as usize),
            *cells.add((base + 3) as usize),
        )
    };
    let kind = (word3 >> 16) & 0xFF;
    if kind == ObjectKind::TypedArray as u64 {
        // SAFETY: same live object header as above with no intervening allocation, so word 2
        // (`payload`) lies inside the same 4-word header in `cells`.
        let payload = unsafe { *cells.add((base + 2) as usize) };
        return typed_get_fast(vm, id, payload, index);
    }
    let elements_raw = word1 as u32;
    if elements_raw == 0 || kind == ObjectKind::Host as u64 {
        if elements_raw == 0
            && kind == ObjectKind::Array as u64
            && word3 & u64::from(crate::heap::FLAG_INLINE_ELEMENTS) != 0
        {
            return vm.heap.inline_array_get(id, (word3 >> 32) as u32, index);
        }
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
    } else {
        return kind.get_unusual(index);
    };
    if value.is_empty() { None } else { Some(value) }
}
#[inline(always)]
pub(super) fn fast_set_elem(vm: &mut Vm, target: Value, key: Value, value: Value) -> bool {
    let Some(index) = super::ic::element_value_to_index(vm, key) else {
        return false;
    };
    fast_set_elem_index(vm, target, index, value)
}
#[inline(always)]
#[allow(
    unsafe_code,
    reason = "reads live object header and inline dense elements through cells pointer"
)]
pub(super) fn fast_set_elem_index(vm: &mut Vm, target: Value, index: u32, value: Value) -> bool {
    let cells = cells(vm);
    let Some(id) = target.as_object() else {
        return false;
    };
    let base = cell_base(id);
    // SAFETY: `id` is a live object whose 4-word header fits in `cells` (`trim_pages` drops
    // only trailing free pages), and no heap mutation runs between `cells(vm)` and these loads.
    let (word1, word3) = unsafe {
        (
            *cells.add((base + 1) as usize),
            *cells.add((base + 3) as usize),
        )
    };
    let kind = (word3 >> 16) & 0xFF;
    if kind == ObjectKind::TypedArray as u64 {
        // SAFETY: same live object header as above with no intervening heap mutation, so word 2
        // (`payload`) lies inside the same 4-word header in `cells`.
        let payload = unsafe { *cells.add((base + 2) as usize) };
        return typed_set_fast(vm, id, payload, index, value) == Some(true);
    }
    let elements_raw = word1 as u32;
    if kind == ObjectKind::Array as u64 {
        return overwrite_array_element(vm, id, word3, elements_raw, index, value) == Some(true)
            || append_array_element(vm, id, index, value) == Some(true);
    }
    if elements_raw == 0
        || kind == ObjectKind::Host as u64
        || word3 & u64::from(FLAG_EXTENSIBLE) == 0
        || vm.heap.header(id).shape != ShapeId::EMPTY
    {
        return false;
    }
    let Some(elements) = ElementsId::from_raw(elements_raw) else {
        return false;
    };
    set_lone_element(vm, id, elements, index, value) == Some(true)
}
/// Where an element of `N` bytes should be. The length of a view can be out of date, so the
/// buffer may have become too small for it.
#[inline(always)]
fn element_range<const N: usize>(view: &TypedArrayData, index: u32) -> core::ops::Range<usize> {
    let start = view.byte_offset as usize + index as usize * N;
    start..start + N
}
#[inline(always)]
fn load_element<const N: usize>(
    bytes: &[u8],
    view: &TypedArrayData,
    index: u32,
) -> Option<[u8; N]> {
    bytes.get(element_range::<N>(view, index))?.try_into().ok()
}
#[inline(always)]
fn store_element<const N: usize>(
    bytes: &mut [u8],
    view: &TypedArrayData,
    index: u32,
    element: [u8; N],
) -> Option<()> {
    let target = bytes.get_mut(element_range::<N>(view, index))?;
    target.copy_from_slice(&element);
    Some(())
}
#[inline(always)]
fn load_chunk<const N: usize>(bytes: &[u8], index: u32) -> Option<[u8; N]> {
    bytes.as_chunks::<N>().0.get(index as usize).copied()
}
#[inline(always)]
fn store_chunk<const N: usize>(bytes: &mut [u8], index: u32, element: [u8; N]) -> bool {
    let Some(slot) = bytes.as_chunks_mut::<N>().0.get_mut(index as usize) else {
        return false;
    };
    *slot = element;
    true
}
#[inline(always)]
fn typed_get_fast(vm: &Vm, id: ObjectId, payload_word: u64, index: u32) -> Option<Value> {
    let fast = (payload_word >> 32) as u32;
    if fast == 0 {
        let value = typed_get_view(vm, id, index);
        return (!value.is_empty()).then_some(value);
    }
    let bytes = vm.heap.array_buffers.bytes_raw(fast >> 4)?;
    let value =
        match (fast & 0xF) as u8 {
            realm::TYPED_INT8 => load_chunk(bytes, index)
                .map(|raw| Value::from_i32(i32::from(i8::from_le_bytes(raw)))),
            realm::TYPED_UINT8 | realm::TYPED_UINT8_CLAMPED => load_chunk(bytes, index)
                .map(|raw| Value::from_i32(i32::from(u8::from_le_bytes(raw)))),
            realm::TYPED_INT16 => load_chunk(bytes, index)
                .map(|raw| Value::from_i32(i32::from(i16::from_le_bytes(raw)))),
            realm::TYPED_UINT16 => load_chunk(bytes, index)
                .map(|raw| Value::from_i32(i32::from(u16::from_le_bytes(raw)))),
            realm::TYPED_INT32 => {
                load_chunk(bytes, index).map(|raw| Value::from_i32(i32::from_le_bytes(raw)))
            }
            realm::TYPED_UINT32 => {
                load_chunk(bytes, index).map(|raw| Value::from_u32(u32::from_le_bytes(raw)))
            }
            realm::TYPED_FLOAT32 => load_chunk(bytes, index)
                .map(|raw| Value::from_number(f64::from(f32::from_le_bytes(raw)))),
            realm::TYPED_FLOAT64 => {
                load_chunk(bytes, index).map(|raw| Value::from_f64(f64::from_le_bytes(raw)))
            }
            _ => return None,
        };
    if let Some(value) = value {
        return Some(value);
    }
    let miss = vm.heap.array_buffers.get_miss_raw(fast, index);
    (!miss.is_empty()).then_some(miss)
}
#[inline(always)]
fn typed_set_fast(
    vm: &mut Vm,
    id: ObjectId,
    payload_word: u64,
    index: u32,
    value: Value,
) -> Option<bool> {
    let fast = (payload_word >> 32) as u32;
    if fast == 0 {
        return match typed_set_view(vm, id, index, value) {
            1 => Some(false),
            2 => Some(true),
            _ => None,
        };
    }
    let kind = (fast & 0xF) as u8;
    let is_float = kind >= realm::TYPED_FLOAT32;
    if !(value.is_i32() || (is_float && value.is_f64())) {
        return None;
    }
    let bytes = vm.heap.array_buffers.bytes_raw_mut(fast >> 4)?;
    let stored = match kind {
        realm::TYPED_INT8 | realm::TYPED_UINT8 => {
            store_chunk(bytes, index, (value.as_i32_unchecked() as u8).to_le_bytes())
        }
        realm::TYPED_UINT8_CLAMPED => {
            let clamped = value.as_i32_unchecked().clamp(0, 255) as u8;
            store_chunk(bytes, index, clamped.to_le_bytes())
        }
        realm::TYPED_INT16 | realm::TYPED_UINT16 => {
            let raw = (value.as_i32_unchecked() as u16).to_le_bytes();
            store_chunk(bytes, index, raw)
        }
        realm::TYPED_INT32 | realm::TYPED_UINT32 => {
            store_chunk(bytes, index, value.as_i32_unchecked().to_le_bytes())
        }
        realm::TYPED_FLOAT32 => store_chunk(
            bytes,
            index,
            (value.as_number_unchecked() as f32).to_le_bytes(),
        ),
        realm::TYPED_FLOAT64 => {
            store_chunk(bytes, index, value.as_number_unchecked().to_le_bytes())
        }
        _ => return None,
    };
    if stored {
        Some(true)
    } else {
        vm.heap
            .array_buffers
            .set_miss_raw(fast, index, value)
            .then_some(true)
    }
}
#[inline(always)]
fn typed_get_view_inner(vm: &Vm, payload: u32, index: u32) -> Option<Value> {
    let view = vm.heap.typed_arrays.get_raw(payload)?;
    // The kinds after this one are half floats, BigInts and `DataView`. The general path reads
    // those, and it also decides about a view whose buffer has no bytes here.
    if view.kind > realm::TYPED_FLOAT64 {
        return None;
    }
    if index >= view.length {
        return Some(Value::UNDEFINED);
    }
    let bytes = vm.heap.array_buffers.get_raw(view.data)?.committed()?;
    let value = match view.kind {
        realm::TYPED_INT8 => load_element(bytes, view, index)
            .map(|raw| Value::from_i32(i32::from(i8::from_le_bytes(raw)))),
        realm::TYPED_UINT8 | realm::TYPED_UINT8_CLAMPED => load_element(bytes, view, index)
            .map(|raw| Value::from_i32(i32::from(u8::from_le_bytes(raw)))),
        realm::TYPED_INT16 => load_element(bytes, view, index)
            .map(|raw| Value::from_i32(i32::from(i16::from_le_bytes(raw)))),
        realm::TYPED_UINT16 => load_element(bytes, view, index)
            .map(|raw| Value::from_i32(i32::from(u16::from_le_bytes(raw)))),
        realm::TYPED_INT32 => {
            load_element(bytes, view, index).map(|raw| Value::from_i32(i32::from_le_bytes(raw)))
        }
        realm::TYPED_UINT32 => {
            load_element(bytes, view, index).map(|raw| Value::from_u32(u32::from_le_bytes(raw)))
        }
        realm::TYPED_FLOAT32 => load_element(bytes, view, index)
            .map(|raw| Value::from_number(f64::from(f32::from_le_bytes(raw)))),
        realm::TYPED_FLOAT64 => {
            load_element(bytes, view, index).map(|raw| Value::from_f64(f64::from_le_bytes(raw)))
        }
        _ => return None,
    };
    if let Some(value) = value {
        return Some(value);
    }
    let miss = vm.heap.array_buffers.get_view_miss(view, index);
    (!miss.is_empty()).then_some(miss)
}
#[inline(always)]
fn typed_set_view_inner(vm: &mut Vm, payload: u32, index: u32, value: Value) -> Option<bool> {
    let view = *vm.heap.typed_arrays.get_raw(payload)?;
    let is_float = view.kind >= realm::TYPED_FLOAT32;
    if view.kind > realm::TYPED_FLOAT64 || !(value.is_i32() || (is_float && value.is_f64())) {
        return None;
    }
    if crate::builtins::typed_array::view::buffer_is_immutable(vm, view.buffer?) {
        return Some(false);
    }
    if index >= view.length {
        return Some(true);
    }
    let stored = {
        let mut data = vm.heap.array_buffers.get_raw_mut_same_bytes(view.data)?;
        let bytes = data.committed_mut()?;
        let int = value.as_i32().unwrap_or(0);
        match view.kind {
            realm::TYPED_INT8 | realm::TYPED_UINT8 => {
                store_element(bytes, &view, index, (int as u8).to_le_bytes())
            }
            realm::TYPED_UINT8_CLAMPED => {
                store_element(bytes, &view, index, (int.clamp(0, 255) as u8).to_le_bytes())
            }
            realm::TYPED_INT16 | realm::TYPED_UINT16 => {
                store_element(bytes, &view, index, (int as u16).to_le_bytes())
            }
            realm::TYPED_INT32 | realm::TYPED_UINT32 => {
                store_element(bytes, &view, index, int.to_le_bytes())
            }
            realm::TYPED_FLOAT32 => {
                let number = value.as_number_unchecked();
                store_element(bytes, &view, index, (number as f32).to_le_bytes())
            }
            realm::TYPED_FLOAT64 => {
                let number = value.as_number_unchecked();
                store_element(bytes, &view, index, number.to_le_bytes())
            }
            _ => return None,
        }
    };
    if stored.is_some() {
        Some(true)
    } else {
        vm.heap
            .array_buffers
            .set_view_miss(&view, index, value)
            .then_some(true)
    }
}

/// Handles non-zero offsets and non-plain views out of line with a single-word return
/// so `run_u32` never allocates a shadow-stack sret slot for `Option<Value>`.
#[cold]
#[inline(never)]
fn typed_get_view(vm: &Vm, id: ObjectId, index: u32) -> Value {
    let Some(&[payload, word3]) = vm.heap.cells.get(id.raw() as usize + 1) else {
        return Value::EMPTY;
    };
    if word3 & u64::from(crate::heap::FLAG_INLINE_TYPED) != 0 {
        let len = ((word3 >> 32) & 0xFF) as u32;
        let code = ((word3 >> 40) & 0xFF) as u8;
        return vm
            .heap
            .inline_typed_read_elem(id, code, len, index)
            .unwrap_or(Value::EMPTY);
    }
    typed_get_view_inner(vm, payload as u32, index).unwrap_or(Value::EMPTY)
}

/// Out-of-line write fallback for non-plain views; returning a single byte keeps the call
/// cold and avoids an aggregate return in `run_u32`.
#[cold]
#[inline(never)]
fn typed_set_view(vm: &mut Vm, id: ObjectId, index: u32, value: Value) -> u8 {
    let Some(&[payload, word3]) = vm.heap.cells.get(id.raw() as usize + 1) else {
        return 0;
    };
    if word3 & u64::from(crate::heap::FLAG_INLINE_TYPED) != 0 {
        let len = ((word3 >> 32) & 0xFF) as u32;
        let code = ((word3 >> 40) & 0xFF) as u8;
        return match vm.heap.inline_typed_write_elem(id, code, len, index, value) {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        };
    }
    match typed_set_view_inner(vm, payload as u32, index, value) {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    }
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
    if let Some(x) = left.as_f64()
        && let Some(y) = right.as_f64()
    {
        return Some(Value::from_f64(x + y));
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
    if let Some(x) = left.as_f64()
        && let Some(y) = right.as_f64()
    {
        return Some(Value::from_f64(x - y));
    }
    None
}
#[inline(always)]
pub(super) fn fast_mul(left: Value, right: Value) -> Option<Value> {
    if Value::both_i32(left, right) {
        return Some(mul_i32(left.as_i32_unchecked(), right.as_i32_unchecked()));
    }
    if let Some(x) = left.as_f64()
        && let Some(y) = right.as_f64()
    {
        return Some(Value::from_f64(x * y));
    }
    None
}
#[inline(always)]
pub(super) fn fast_div(left: Value, right: Value) -> Option<Value> {
    if let Some(x) = left.as_f64()
        && let Some(y) = right.as_f64()
    {
        return Some(Value::from_number(x / y));
    }
    None
}
#[inline(always)]
pub(super) fn fast_add_imm(source: Value, imm: i32, keep_neg_zero: bool) -> Option<Value> {
    if source.is_i32() {
        let x = source.as_i32_unchecked();
        return Some(match x.checked_add(imm) {
            Some(sum) => Value::from_i32(sum),
            None => Value::from_f64((i64::from(x) + i64::from(imm)) as f64),
        });
    }
    if source.is_f64() {
        if imm == 0 && keep_neg_zero {
            return Some(source);
        }
        return Some(Value::from_f64(source.as_f64_unchecked() + f64::from(imm)));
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
    } else if op == Opcode::BitOr && left.is_undefined() && right.is_i32() {
        return Some(right);
    } else if op == Opcode::BitOr && left.is_i32() && right.is_undefined() {
        return Some(left);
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
    } else if left.is_f64() {
        to_int32(left.as_f64_unchecked())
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
    if left.is_f64() {
        return Some(Value::from_f64(left.as_f64_unchecked() * f64::from(imm)));
    }
    None
}
#[inline(always)]
pub(super) fn fast_binary_const(op: BinaryConstOp, left: Value, right: Value) -> Option<Value> {
    match op {
        BinaryConstOp::Add => fast_add(left, right),
        BinaryConstOp::Sub | BinaryConstOp::NumericSub => fast_sub(left, right),
        BinaryConstOp::Mul => fast_mul(left, right),
        BinaryConstOp::Div => fast_div(left, right),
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
        _ => compare_constant(op, left, right).map(bool_value),
    }
}
/// The comparisons that the interpreter loop leaves out to stay small.
/// All arguments and the result of this call fit in machine registers.
#[inline(never)]
fn compare_constant(op: BinaryConstOp, left: Value, right: Value) -> Option<bool> {
    Some(match op {
        BinaryConstOp::Gt => compare_fast(Opcode::Lt, right, left)?,
        BinaryConstOp::Ge => compare_fast(Opcode::Le, right, left)?,
        BinaryConstOp::StrictNotEq => !strict_eq_fast(left, right)?,
        BinaryConstOp::Eq | BinaryConstOp::NotEq => {
            let equal = if left.is_loosely_nullish() || right.is_loosely_nullish() {
                left.is_loosely_nullish() && right.is_loosely_nullish()
            } else if let Some(a) = left.as_f64()
                && let Some(b) = right.as_f64()
            {
                a == b
            } else {
                return None;
            };
            equal == (op == BinaryConstOp::Eq)
        }
        _ => return None,
    })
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
        BinaryConstOp::StrictEq => match ops::strict_eq_checked(vm, left, right) {
            Ok(equal) => OpResult::Value(bool_value(equal)),
            Err(error) => exception::raise_error(vm, pc, error),
        },
        BinaryConstOp::Lt => ops::lt_slow(vm, host, left, right, pc),
        BinaryConstOp::Le => ops::le_slow(vm, host, left, right, pc),
        BinaryConstOp::Gt => ops::gt_slow(vm, host, left, right, pc),
        BinaryConstOp::Ge => ops::ge_slow(vm, host, left, right, pc),
        BinaryConstOp::StrictNotEq => match ops::strict_eq_checked(vm, left, right) {
            Ok(equal) => OpResult::Value(bool_value(!equal)),
            Err(error) => exception::raise_error(vm, pc, error),
        },
        BinaryConstOp::Eq | BinaryConstOp::NotEq => match ops::loose_eq(vm, host, left, right) {
            Ok(equal) => OpResult::Value(bool_value(equal == (op == BinaryConstOp::Eq))),
            Err(error) => exception::raise_error(vm, pc, error),
        },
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
    if let Some(a) = left.as_f64()
        && let Some(b) = right.as_f64()
    {
        return Some(a == b);
    }
    // Numbers are already handled; among other tags only TAG_STRING (0xFFFA) and
    // TAG_BIGINT (0xFFFC) have bit 48 clear, so any other unequal pair is false.
    const TAG_BIT: u64 = 1 << 48;
    if ((left.to_bits() ^ right.to_bits()) | (left.to_bits() & TAG_BIT)) >= TAG_BIT {
        return Some(false);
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
pub(super) fn ext_strict_not_eq(left: Value, right: Value) -> Option<bool> {
    strict_eq_fast(left, right).map(|equal| !equal)
}
#[inline(always)]
#[allow(
    unsafe_code,
    reason = "reads verifier-bounded upvalue id from active upvalues pointer"
)]
pub(super) fn fast_read_upval(_pin: Pin, vm: &Vm, index: usize) -> Option<Value> {
    if index >= super::slot::active_upvals_len() as usize {
        return None;
    }
    let upvals: *const crate::value::UpvalId =
        core::ptr::with_exposed_provenance(super::slot::active_upvals());
    #[cfg(any(test, debug_assertions))]
    super::raw_check::check_active_upval(vm, upvals, index);
    // SAFETY: `UpvalSlab` stores `UpvalSlot` (`AtomicU32`) chunks mutated only through `&`,
    // preserving `ACTIVE_UPVALS` provenance across sibling slab writes and frees; `index` bounds.
    let raw = unsafe { (*upvals.add(index)).raw() };
    let cell = *vm.heap.upvalues.get_raw(raw)?;
    if let Some(value) = cell.closed_value() {
        return Some(value);
    }
    let slot = cell.slot_unchecked();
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
#[allow(
    unsafe_code,
    reason = "reads verifier-bounded upvalue id from active upvalues pointer"
)]
pub(super) fn fast_write_upval(_pin: Pin, vm: &mut Vm, index: usize, value: Value) -> bool {
    if index >= super::slot::active_upvals_len() as usize {
        return false;
    }
    let upvals: *const crate::value::UpvalId =
        core::ptr::with_exposed_provenance(super::slot::active_upvals());
    #[cfg(any(test, debug_assertions))]
    super::raw_check::check_active_upval(vm, upvals, index);
    // SAFETY: `UpvalSlab` stores `UpvalSlot` (`AtomicU32`) chunks mutated only through `&`,
    // preserving `ACTIVE_UPVALS` provenance across sibling slab writes and frees; `index` bounds.
    let raw = unsafe { (*upvals.add(index)).raw() };
    let Some(mut cell) = vm.heap.upvalues.get_raw_mut_storing(raw, value) else {
        return false;
    };
    if !cell.is_open() {
        *cell = crate::heap::UpvalueCell::closed(value);
    } else if let Some(register) = vm.regs.get_mut(cell.slot_unchecked()) {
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
    if let Some(x) = left.as_f64() {
        if let Some(y) = right.as_f64() {
            return Some(if op == Opcode::Lt { x < y } else { x <= y });
        }
        return right.is_undefined().then_some(false);
    }
    if left.is_undefined() && (right.is_number() || right.is_undefined()) {
        return Some(false);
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
    if let Some(x) = left.as_f64()
        && let Some(y) = right.as_f64()
    {
        return Some(Value::from_number(x % y));
    }
    None
}
/// Starting distance between heap checks in a loop. The first backward jump always checks, then
/// this many rounds pass before the distance adapts to heap growth.
const INITIAL_BACK_EDGES_PER_CHECK: u32 = 8;
/// Longest run without a heap check. Larger strides save little dispatch time while delaying
/// reaction when a quiet loop starts allocating.
const MAX_BACK_EDGES_PER_CHECK: u32 = 64;
/// Growth over one interval that still counts as large even far below the threshold. Keeps a
/// loop that allocates hundreds of KiB per check from stretching its stride further.
const BIG_GROWTH_BYTES: usize = 256 * 1024;

/// The jumps back since the interpreter was entered. The loop itself only counts down what is
/// `left` until the next check, as every value that it keeps competes for a register.
pub(super) struct BackEdges {
    pub(super) left: u32,
    next_check: u32,
    threshold: u32,
    stride: u32,
    last_live: usize,
}

impl BackEdges {
    /// The first one checks. A built-in can call a function with a short loop many times, and
    /// each of these calls enters the interpreter anew.
    pub(super) const fn new(threshold: u32) -> Self {
        Self {
            left: 1,
            next_check: 1,
            threshold,
            stride: INITIAL_BACK_EDGES_PER_CHECK,
            last_live: 0,
        }
    }

    /// Plans the next check, and returns how many jumps there were. Without a budget of steps
    /// `left` is zero here, but the last steps of a budget are all checked.
    pub(super) fn advance(&mut self, left: u32, live: usize, gc_threshold: usize) -> u32 {
        let count = self.next_check.wrapping_sub(left);
        if count > 1 {
            let growth = live.saturating_sub(self.last_live);
            let room = gc_threshold.saturating_sub(live);
            let limit = (room / 4).min(BIG_GROWTH_BYTES);
            if growth > limit {
                let scaled = (self.stride as usize * limit / growth) as u32;
                let half = (self.stride / 2).max(1);
                self.stride = scaled.clamp(1, half);
            } else if growth.saturating_mul(2) < limit {
                self.stride = (self.stride * 2).min(MAX_BACK_EDGES_PER_CHECK);
            }
        }
        self.last_live = live;
        let next = count.saturating_add(self.stride).min(self.threshold);
        self.next_check = next;
        self.left = next.saturating_sub(count);
        count
    }

    /// Records the live bytes left after a collection so the next interval measures growth from
    /// the post-collection floor instead of comparing against the pre-collection peak.
    pub(super) fn note_live(&mut self, live: usize) {
        self.last_live = live;
    }
}

/// Outcome of a slow backward-jump fuel or tier-up check. After `Continue` the registers are
/// where they were. `Caught` goes on where the top frame says, and looks all addresses up again.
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
    if vm.is_terminated() {
        let _ = super::exception::unwind_terminated(vm);
        return BackwardOutcome::Return;
    }
    let live = vm.heap.live_bytes();
    let gc_threshold = vm.heap.effective_gc_threshold(live);
    let count = back_edges.advance(left, live, gc_threshold);
    if vm.fuel != u64::MAX {
        vm.fuel = vm.fuel.saturating_sub(1);
        if vm.fuel == 0 {
            let _ = super::exception::fuel_exhausted(vm, instr_pc);
            return BackwardOutcome::Return;
        }
    }
    let collected = if live >= gc_threshold {
        // Always re-enter through `Resume::top` after `collect_due`, because `before_gc` can
        // grow `vm.regs` in place and `drop_unused_registers` borrows `vm.regs` mutably.
        let _ = vm.collect_due(host);
        back_edges.note_live(vm.heap.live_bytes());
        true
    } else {
        false
    };
    let yields = count >= back_edges.threshold;
    if (yields || collected)
        && let Some(frame) = vm.frames.last_mut()
    {
        frame.set_pc(target);
    }
    if yields {
        vm.tier_up.lengthen();
        vm.tier_up_yields = vm.tier_up_yields.saturating_add(1);
        return BackwardOutcome::Yield;
    }
    if collected {
        return BackwardOutcome::Caught;
    }
    BackwardOutcome::Continue
}
#[cfg(test)]
#[path = "float_path_tests.rs"]
mod float_path_tests;
