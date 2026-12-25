// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::compiler::bytecode::{IcKind, InlineCache, PicEntry};
use crate::value::{ChunkId, ShapeId, Value};
use crate::vm::{OpResult, Vm};

use super::may_have_accessor;
use super::proto_cache::{self, Accessor};

/// What happened when the miss path tried to run a cached accessor in the current loop.
#[derive(Clone, Copy)]
#[allow(clippy::enum_variant_names)]
pub(crate) enum Entered {
    Entered,
    Done(OpResult),
    Absent,
    Failed(Value),
}

/// Finds an `IcKind::Accessor` PIC slot in one pass using a single 64-bit shape+kind key.
/// Unrolls the first three slots where polymorphic accessor sites almost always hit.
#[inline(always)]
pub(crate) fn pic_accessor_slot(pic_index: u32, shape: ShapeId) -> Option<u32> {
    let table = crate::vm::dispatch_cold::active_chunk_body()
        .pics
        .get(pic_index as usize)?;
    let want = u64::from(shape.0) | (u64::from(IcKind::Accessor as u32) << 32);
    if table.shape_aux[0] == want {
        return Some(table.slot_or_target[0]);
    }
    if table.shape_aux[1] == want {
        return Some(table.slot_or_target[1]);
    }
    let s2 = table.shape_aux[2];
    if s2 == want {
        return Some(table.slot_or_target[2]);
    }
    if s2 == PicEntry::EMPTY_SHAPE_AUX {
        return None;
    }
    for index in 3..table.shape_aux.len() {
        let sa = table.shape_aux[index];
        if sa == want {
            return Some(table.slot_or_target[index]);
        }
        if sa == PicEntry::EMPTY_SHAPE_AUX {
            break;
        }
    }
    None
}

pub(crate) fn store_accessor_slot(
    vm: &mut Vm,
    chunk: ChunkId,
    ic_index: usize,
    cache: InlineCache,
    shape: ShapeId,
    slot: u32,
) {
    let Some(body) = vm
        .chunks
        .get_mut(chunk)
        .and_then(|entry| entry.as_resident_mut())
    else {
        return;
    };
    if cache.aux() == IcKind::Accessor as u32 {
        if let Some(ic) = body.ics.get_mut(ic_index) {
            ic.set_slot_or_pic(slot);
        }
        return;
    }
    if cache.aux() != IcKind::Polymorphic as u32 {
        return;
    }
    let Some(table) = body.pics.get_mut(cache.slot_or_pic() as usize) else {
        return;
    };
    let len = table.len();
    let found = table.shape_aux[..len].iter().position(|&shape_aux| {
        let aux = (shape_aux >> 32) as u32;
        ShapeId(shape_aux as u32) == shape && aux & 0xFF == IcKind::Accessor as u32
    });
    if let Some(index) = found {
        table.slot_or_target[index] = slot;
    }
}

/// Whether a polymorphic site holds an accessor entry for `shape`.
#[inline(never)]
fn pic_promises_accessor(vm: &Vm, cache: InlineCache, shape: ShapeId) -> bool {
    let Some(chunk) = vm.frames.last().map(|frame| frame.chunk()) else {
        return false;
    };
    let Some(body) = vm.chunks.get(chunk).and_then(|entry| entry.as_resident()) else {
        return false;
    };
    let Some(table) = body.pics.get(cache.slot_or_pic() as usize) else {
        return false;
    };
    let len = table.len();
    table.shape_aux[..len].iter().any(|&shape_aux| {
        let aux = (shape_aux >> 32) as u32;
        ShapeId(shape_aux as u32) == shape && aux & 0xFF == IcKind::Accessor as u32
    })
}

/// Returns the accessor that `cache` promises for objects like this one. The chunk of the
/// running frame has to own the cache, because that is where its table is.
fn cached_accessor(vm: &mut Vm, cache: InlineCache, object: Value) -> Option<Accessor> {
    debug_assert!(may_have_accessor(cache.aux()));
    let kind = cache.aux() & 0xFF;
    let id = object.as_object()?;
    let shape = vm.heap.shape_of(id);
    let expected = if kind == IcKind::Accessor as u32 {
        cache.shape == shape
    } else if kind == IcKind::Megamorphic as u32 {
        cache.aux_meta() != 0
    } else {
        pic_promises_accessor(vm, cache, shape)
    };
    if !expected {
        return None;
    }
    // `caller` and `arguments` of all functions share one function that throws, as getter and as
    // setter. The general path knows the functions for which it has to answer instead.
    proto_cache::accessor(vm, id, cache.atom, kind == IcKind::Megamorphic as u32)
        .filter(|found| found.getter.to_bits() != found.setter.to_bits())
}

pub(crate) fn cached_getter(vm: &mut Vm, cache: InlineCache, object: Value) -> Option<Value> {
    cached_accessor(vm, cache, object).map(|accessor| accessor.getter)
}

/// An assignment to the global object can also change a binding outside of it. The general path
/// takes care of that, so it keeps all assignments to that object.
pub(crate) fn cached_setter(vm: &mut Vm, cache: InlineCache, object: Value) -> Option<Value> {
    if object.as_object() == vm.global_object {
        return None;
    }
    cached_accessor(vm, cache, object).map(|accessor| accessor.setter)
}
