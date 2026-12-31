// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Copies bytes in and out of a buffer, whose bytes are in the heap or belong to the host.

use alloc::vec::Vec;

use crate::builtins::typed_array_ops::{
    TypedArrayKind as Kind, TypedElement, element_from_bits, element_to_bits, read_le,
    write_element_bytes, write_le,
};
use crate::builtins::{R, with_roots};
use crate::heap::ArrayBufferData;
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};
use crate::vm::Vm;

use super::view::{
    ResolvedView, alloc_buffer_parts, alloc_view, buffer_is_immutable, buffer_mut, buffer_ref,
    external_buffer_handle, re, te,
};

type HostRef<'a> = &'a mut dyn HostHooks<Vm>;

const OUT_OF_BOUNDS: &str = "TypedArray view is out of bounds";

pub(super) fn copy_bytes(
    vm: &mut Vm,
    host: HostRef<'_>,
    buffer: ObjectId,
    start: usize,
    len: usize,
) -> R<Vec<u8>> {
    let mut out = Vec::new();
    out.try_reserve_exact(len)
        .map_err(|_| re("Array buffer allocation failed"))?;
    if let Some(handle) = external_buffer_handle(vm, buffer) {
        out.resize(len, 0);
        let offset = u32::try_from(start).map_err(|_| te(OUT_OF_BOUNDS))?;
        if !host.host_buffer_read(vm, handle, offset, &mut out) {
            return Err(te(OUT_OF_BOUNDS));
        }
        return Ok(out);
    }
    let data = buffer_ref(vm, buffer)?;
    if !data.is_local() {
        return Err(te(OUT_OF_BOUNDS));
    }
    let end = start.checked_add(len).ok_or_else(|| te(OUT_OF_BOUNDS))?;
    if end > data.len() {
        return Err(te(OUT_OF_BOUNDS));
    }
    let take = data.committed_len().saturating_sub(start).min(len);
    if take > 0 {
        let committed = data.committed().ok_or_else(|| te(OUT_OF_BOUNDS))?;
        out.extend_from_slice(&committed[start..start + take]);
    }
    out.resize(len, 0);
    Ok(out)
}

pub(super) fn store_bytes(
    vm: &mut Vm,
    host: HostRef<'_>,
    buffer: ObjectId,
    start: usize,
    bytes: &[u8],
) -> R<()> {
    if buffer_is_immutable(vm, buffer) {
        return Err(te("immutable ArrayBuffer"));
    }
    if let Some(handle) = external_buffer_handle(vm, buffer) {
        let offset = u32::try_from(start).map_err(|_| te(OUT_OF_BOUNDS))?;
        if !host.host_buffer_write(vm, handle, offset, bytes) {
            return Err(te(OUT_OF_BOUNDS));
        }
        return Ok(());
    }
    buffer_ref(vm, buffer)?;
    let slot = vm.heap.header(buffer).payload as u32;
    match vm.heap.write_array_buffer_bytes(slot, start, bytes) {
        Some(true) => Ok(()),
        Some(false) => Err(re("ArrayBuffer allocation failed")),
        None => Err(te(OUT_OF_BOUNDS)),
    }
}

/// Copies the elements of a view, converted to `kind`, as the bytes of a view of that kind.
pub(super) fn copy_view_as(
    vm: &mut Vm,
    host: HostRef<'_>,
    source: &ResolvedView,
    kind: Kind,
) -> R<Vec<u8>> {
    let from = source.kind.elem_size() as usize;
    let count = source.view.length as usize;
    let len = count.checked_mul(from).ok_or_else(|| te(OUT_OF_BOUNDS))?;
    let bytes = copy_bytes(vm, host, source.buf, source.view.byte_offset as usize, len)?;
    if source.kind == kind {
        return Ok(bytes);
    }
    let to = kind.elem_size() as usize;
    let too_long = || re("TypedArray length too large");
    let len = count.checked_mul(to).ok_or_else(too_long)?;
    let mut out = Vec::new();
    out.try_reserve_exact(len).map_err(|_| too_long())?;
    out.resize(len, 0);
    for (raw, target) in bytes.chunks_exact(from).zip(out.chunks_exact_mut(to)) {
        let element = element_from_bits(source.kind, read_le(raw));
        write_le(target, element_to_bits(kind, element)?);
    }
    Ok(out)
}

/// Copies `len` bytes between buffers in bounded chunks, preserving overlap.
pub(super) fn copy_between(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    from: ObjectId,
    from_start: usize,
    to: ObjectId,
    to_start: usize,
    len: usize,
) -> R<()> {
    const CHUNK: usize = 8 * 1024;
    if from != to
        && external_buffer_handle(vm, from).is_none()
        && external_buffer_handle(vm, to).is_none()
    {
        if len > 0 && buffer_is_immutable(vm, to) {
            return Err(te("immutable ArrayBuffer"));
        }
        let active = {
            let src = buffer_ref(vm, from)?;
            let dst = buffer_ref(vm, to)?;
            if !src.is_local() || !dst.is_local() {
                return Err(te(OUT_OF_BOUNDS));
            }
            let from_end = from_start
                .checked_add(len)
                .ok_or_else(|| te(OUT_OF_BOUNDS))?;
            let to_end = to_start.checked_add(len).ok_or_else(|| te(OUT_OF_BOUNDS))?;
            if from_end > src.len() || to_end > dst.len() {
                return Err(te(OUT_OF_BOUNDS));
            }
            src.committed_len().saturating_sub(from_start).min(len)
        };
        if active > 0 && active <= 512 {
            let mut scratch = [0u8; 512];
            {
                let src = buffer_ref(vm, from)?;
                let committed = src.committed().ok_or_else(|| te(OUT_OF_BOUNDS))?;
                scratch[..active].copy_from_slice(&committed[from_start..from_start + active]);
            }
            let dst_slot = vm.heap.header(to).payload as u32;
            match vm
                .heap
                .write_array_buffer_bytes(dst_slot, to_start, &scratch[..active])
            {
                Some(true) => {}
                Some(false) => return Err(re("ArrayBuffer allocation failed")),
                None => return Err(te(OUT_OF_BOUNDS)),
            }
        } else {
            let mut offset = 0;
            while offset < active {
                let step = (active - offset).min(CHUNK);
                let bytes = copy_bytes(vm, host, from, from_start + offset, step)?;
                store_bytes(vm, host, to, to_start + offset, &bytes)?;
                offset += step;
            }
        }
        let to_committed = buffer_ref(vm, to)?.committed_len();
        let zero_start = to_start + active;
        let zero_end = (to_start + len).min(to_committed);
        if zero_start < zero_end {
            let mut data = buffer_mut(vm, to)?;
            if let Some(bytes) = data.committed_mut() {
                bytes[zero_start..zero_end].fill(0);
            }
        }
        return Ok(());
    }
    let backward = from == to && to_start > from_start;
    let mut remaining = len;
    while remaining > 0 {
        let step = remaining.min(CHUNK);
        let offset = if backward {
            remaining - step
        } else {
            len - remaining
        };
        let bytes = copy_bytes(vm, host, from, from_start + offset, step)?;
        store_bytes(vm, host, to, to_start + offset, &bytes)?;
        remaining -= step;
    }
    Ok(())
}

/// Reads one element from a local buffer and counts misses past the committed prefix.
/// Promotion after enough misses moves sweeps to the fast path while OOM still yields zero.
pub(crate) fn read_typed_element_local(
    vm: &mut Vm,
    slot: u32,
    view: &crate::heap::TypedArrayData,
    index: u32,
) -> Option<TypedElement> {
    let (element, end, committed) = {
        let data = vm.heap.array_buffers.get_raw(slot)?;
        let element = crate::builtins::typed_array_ops::get_elem(data, view, index).ok()??;
        let end = Kind::from_code(view.kind).map(|kind| {
            view.byte_offset as usize + (index as usize + 1) * kind.elem_size() as usize
        });
        (element, end, data.committed_len())
    };
    if let Some(end) = end
        && end > committed
    {
        let _ = vm.heap.note_lazy_miss(slot, end);
    }
    Some(element)
}

/// Writes one element to a local buffer, committing on nonzero bytes and promoting zero sweeps.
/// Zero misses count toward the threshold without throwing on OOM.
pub(crate) fn write_typed_element_local(
    vm: &mut Vm,
    slot: u32,
    view: &crate::heap::TypedArrayData,
    index: u32,
    element: TypedElement,
) -> R<()> {
    let size = Kind::from_code(view.kind)
        .map(|kind| kind.elem_size() as usize)
        .ok_or_else(|| te(OUT_OF_BOUNDS))?;
    let mut raw = [0u8; 8];
    if !write_element_bytes(view.kind, element, &mut raw[..size]) {
        return Err(te("typed array element type mismatch"));
    }
    let start = view.byte_offset as usize + index as usize * size;
    match vm
        .heap
        .write_array_buffer_element(slot, start, &raw[..size])
    {
        Some(false) => Err(re("ArrayBuffer allocation failed")),
        Some(true) => Ok(()),
        None => Err(te(OUT_OF_BOUNDS)),
    }
}

pub(super) fn reserve_lazy_budget(
    vm: &mut Vm,
    host: HostRef<'_>,
    delta: u64,
    root: Option<ObjectId>,
    shared: bool,
) -> R<()> {
    if delta > 0 && !vm.heap.array_buffers.can_add_lazy(delta) {
        with_roots(vm, |vm| {
            if let Some(root) = root {
                vm.root_temp(Value::from_object(root));
            }
            vm.collect_garbage(host);
            Ok(())
        })?;
        if !vm.heap.array_buffers.can_add_lazy(delta) {
            return Err(re(if shared {
                "SharedArrayBuffer allocation failed"
            } else {
                "Array buffer allocation failed"
            }));
        }
    }
    Ok(())
}

pub(super) fn alloc_lazy_buffer_slot(
    vm: &mut Vm,
    host: HostRef<'_>,
    len: u32,
    shared: bool,
    proto: Option<ObjectId>,
) -> R<u32> {
    reserve_lazy_budget(vm, host, u64::from(len), proto, shared)?;
    Ok(vm
        .heap
        .array_buffers
        .alloc_raw(ArrayBufferData::lazy_zero(len)))
}

pub(super) fn load_element(
    vm: &mut Vm,
    host: HostRef<'_>,
    view: &ResolvedView,
    index: u32,
) -> R<TypedElement> {
    let size = view.kind.elem_size() as usize;
    let start = view.view.byte_offset as usize + index as usize * size;
    let bytes = copy_bytes(vm, host, view.buf, start, size)?;
    Ok(element_from_bits(view.kind, read_le(&bytes)))
}

pub(super) fn store_element(
    vm: &mut Vm,
    host: HostRef<'_>,
    view: &ResolvedView,
    index: u32,
    element: TypedElement,
) -> R<()> {
    let size = view.kind.elem_size() as usize;
    let start = view.view.byte_offset as usize + index as usize * size;
    let mut bytes = [0u8; 8];
    write_le(&mut bytes[..size], element_to_bits(view.kind, element)?);
    store_bytes(vm, host, view.buf, start, &bytes[..size])
}

/// Allocates a typed array that owns `bytes`, whose length is a multiple of the element size.
pub(super) fn alloc_ta_from_bytes(
    vm: &mut Vm,
    kind: Kind,
    proto: Option<ObjectId>,
    bytes: Vec<u8>,
) -> R<Value> {
    let len = u32::try_from(bytes.len()).map_err(|_| re("TypedArray length too large"))?;
    with_roots(vm, |vm| {
        let ab_proto = vm.intrinsics.array_buffer_proto;
        let buffer = alloc_buffer_parts(vm, bytes, len, false, false, false, ab_proto);
        vm.root_temp(Value::from_object(buffer));
        let length = len / kind.elem_size();
        let view = alloc_view(vm, buffer, 0, length, kind.code(), proto);
        Ok(Value::from_object(view))
    })
}

#[cfg(test)]
#[path = "harden_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "lazy_tests.rs"]
mod lazy_tests;
