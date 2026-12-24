// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Copies bytes in and out of a buffer, whose bytes are in the heap or belong to the host.

use crate::builtins::typed_array_ops::{
    TypedArrayKind as Kind, TypedElement, element_from_bits, element_to_bits, read_le, write_le,
};
use crate::builtins::{R, with_roots};
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};
use crate::vm::Vm;

use super::view::{
    ResolvedView, alloc_buffer_parts, alloc_view, buffer_mut, buffer_ref, external_buffer_handle,
    re, te,
};

type HostRef<'a> = &'a mut dyn HostHooks<Vm>;

const OUT_OF_BOUNDS: &str = "TypedArray view is out of bounds";

#[optimize(size)]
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
    let bytes = data.owned().ok_or_else(|| te(OUT_OF_BOUNDS))?;
    let end = start.checked_add(len).ok_or_else(|| te(OUT_OF_BOUNDS))?;
    let slice = bytes.get(start..end).ok_or_else(|| te(OUT_OF_BOUNDS))?;
    out.extend_from_slice(slice);
    Ok(out)
}

#[optimize(size)]
pub(super) fn store_bytes(
    vm: &mut Vm,
    host: HostRef<'_>,
    buffer: ObjectId,
    start: usize,
    bytes: &[u8],
) -> R<()> {
    if let Some(handle) = external_buffer_handle(vm, buffer) {
        let offset = u32::try_from(start).map_err(|_| te(OUT_OF_BOUNDS))?;
        if !host.host_buffer_write(vm, handle, offset, bytes) {
            return Err(te(OUT_OF_BOUNDS));
        }
        return Ok(());
    }
    let mut data = buffer_mut(vm, buffer)?;
    let owned = data.owned_mut().ok_or_else(|| te(OUT_OF_BOUNDS))?;
    let end = start
        .checked_add(bytes.len())
        .ok_or_else(|| te(OUT_OF_BOUNDS))?;
    let target = owned.get_mut(start..end).ok_or_else(|| te(OUT_OF_BOUNDS))?;
    target.copy_from_slice(bytes);
    Ok(())
}

/// Copies the elements of a view, converted to `kind`, as the bytes of a view of that kind.
#[optimize(size)]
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
#[optimize(size)]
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
    let backward = from == to && to_start > from_start;
    if backward {
        let mut remaining = len;
        while remaining > 0 {
            let step = remaining.min(CHUNK);
            let offset = remaining - step;
            let bytes = copy_bytes(vm, host, from, from_start + offset, step)?;
            store_bytes(vm, host, to, to_start + offset, &bytes)?;
            remaining = offset;
        }
        return Ok(());
    }
    let mut offset = 0;
    while offset < len {
        let step = (len - offset).min(CHUNK);
        let bytes = copy_bytes(vm, host, from, from_start + offset, step)?;
        store_bytes(vm, host, to, to_start + offset, &bytes)?;
        offset += step;
    }
    Ok(())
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
#[optimize(size)]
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
