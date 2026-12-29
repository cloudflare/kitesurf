// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inline-cache population, slow property reads/writes, and metadata helpers.

use crate::error::ErrorKind;
use crate::heap::{ObjectKind, ObjHeader};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, ObjectId, ShapeId, Value};

use super::ic::{Entered, Found, NO_HOLDER, describe, find, may_add, may_have_accessor, watch};
use super::call_cold::is_private_atom;
use super::prop_policy::{
    allows_accessor_receiver, allows_fast_transition, computes_properties, creates_on_first_use,
    dict_cache_allows, is_global, is_kind_computed_atom,
};
use super::upvalue;
use super::{exception, property};

const OVERFLOW_BIT: u32 = 1 << 31;
const SLOT_MASK: u32 = !OVERFLOW_BIT;
const PIC_CAPACITY: usize = 8;
use elements::set_elsewhere;

    let body = vm.chunks.get(chunk)?.as_resident()?;
    body.ics.get(index).copied()
}

    if let Some(body) = vm
        .chunks
        .get_mut(chunk)
    {
    }
}

fn store_next(vm: &mut Vm, chunk: ChunkId, ic_index: usize, cache: InlineCache) -> InlineCache {
    store_ic(vm, chunk, ic_index, cache);
    cache
}

#[optimize(size)]
fn missing_ic(vm: &mut Vm, instr_pc: u32) -> OpResult {
    exception::throw(
        vm,
        instr_pc,
        ErrorKind::InternalError,
        "inline cache index out of range",
    )
}

#[derive(Clone, Copy)]
struct IcWrite {
    chunk: ChunkId,
    index: usize,
    cache: InlineCache,
}

impl IcWrite {
    fn store(self, vm: &mut Vm, cache: InlineCache) -> InlineCache {
        store_ic(vm, self.chunk, self.index, cache);
        cache
    }

    fn once(self, vm: &mut Vm, shape: ShapeId, slot_or_pic: u32, aux: u32) {
        if self.cache.kind() == IcKind::Uninitialized {
            self.store(vm, next);
        }
    }
}

fn load_pic(vm: &Vm, chunk: ChunkId, index: u32) -> Option<PicTable> {
    let body = vm.chunks.get(chunk)?.as_resident()?;
    body.pics.get(index as usize).cloned()
}

fn store_pic(vm: &mut Vm, chunk: ChunkId, index: u32, table: &PicTable) {
    if let Some(body) = vm
        .chunks
        .get_mut(chunk)
    {
    }
}

fn alloc_pic(vm: &mut Vm, chunk: ChunkId, table: &PicTable) -> Option<u32> {
}

fn pack_kind(kind: IcKind) -> u32 {
    kind as u32
}

fn entry_kind(entry: &PicEntry) -> IcKind {
}

fn make_entry(shape: ShapeId, slot_or_target: u32, aux: u32) -> PicEntry {
}

}

    };
    }
        let named = u32::from(!is_kind_computed_atom(vm, cache.atom));
    }
    } else {
        let Some(index) = alloc_pic(vm, chunk, &table) else {
            return cache;
        };
    next
}

    vm: &Vm,
    id: ObjectId,
    header: ObjHeader,
    atom: crate::atom::Atom,
) -> Option<(IcKind, u32, bool)> {
    let slot = vm.heap.shapes.lookup(header.shape, atom)?;
    if slot.flags.is_accessor() {
        return None;
    }
    let writable = slot.flags.is_writable() && !is_global(vm, id);
    let inline = slot.offset < u16::from(header.inline_cap);
    if inline {
        Some((IcKind::OwnInline, u32::from(slot.offset), writable))
    } else {
        Some((
            IcKind::OwnOverflow,
            u32::from(slot.offset) | OVERFLOW_BIT,
            writable,
        ))
    }
}

    vm: &mut Vm,
    id: ObjectId,
    header: ObjHeader,
    }
    let own_acc_kind = allows_accessor_receiver(vm, header.kind.as_u8(), atom);
        && !is_global(vm, id)
    }
        if !dict_cache_allows(header.kind.as_u8()) {
            return None;
        }
        let by_kind = header.kind != ObjectKind::Ordinary || header.elements.is_some();
        if is_private_atom(atom) || (by_kind && is_kind_computed_atom(vm, atom)) {
    }
    if creates_on_first_use(vm, header, atom) {
#[derive(PartialEq, Eq)]
enum SetTry {
    Hit,
    Miss,
    Stop,
}

#[allow(clippy::too_many_arguments)]
fn try_set_entry(
    vm: &mut Vm,
    kind: IcKind,
    aux: u32,
    slot_or_target: u32,
    id: ObjectId,
    header: ObjHeader,
    value: Value,
    atom: Atom,
    defines: bool,
) -> SetTry {
    match kind {
        // A read can fill the entry for a property that must not be written.
        // The first metadata bit says whether this one may be.
        IcKind::OwnInline | IcKind::OwnOverflow if (aux >> 8) & 1 != 0 => {
            let offset = (slot_or_target & SLOT_MASK) as u16;
            if property::write_own_slot(vm, id, offset, value).is_ok() {
                property::bump_proto_if_needed(vm, id);
                SetTry::Hit
            } else {
                SetTry::Miss
            }
        }
        IcKind::TransitionInline => {
            let next_shape = ShapeId(slot_or_target);
            let offset = (aux >> 8) as u16;
            if header.flags & crate::heap::FLAG_EXTENSIBLE == 0
                || offset >= u16::from(header.inline_cap)
            {
                return SetTry::Miss;
            }
            if !allows_fast_transition(vm, header.kind, header.flags, atom)
                || (!defines && !may_add(vm, header.proto, atom))
            {
                return SetTry::Stop;
            }
            let mut next_header = header;
            next_header.shape = next_shape;
            vm.heap.set_header(id, &next_header);
            if vm.heap.set_inline(id, offset as u8, value) {
                property::bump_proto_if_needed(vm, id);
                SetTry::Hit
            } else {
                SetTry::Miss
            }
        }
        _ => SetTry::Miss,
    }
}

pub(super) fn is_strict_frame(vm: &Vm) -> bool {
    vm.frames
        .last()
        .is_some_and(|frame| frame.has_flag(super::frame::FRAME_IS_STRICT))
}

#[optimize(size)]
fn sync_global_write_if(vm: &mut Vm, target: Value, atom: Atom, value: Value) {
    if super::ext::is_global_object(vm, target) {
        super::ext::sync_global_write(vm, atom, value);
    }
}

fn populate_set_ic(
    vm: &mut Vm,
    chunk: ChunkId,
    ic_index: usize,
    cache: InlineCache,
    before_shape: ShapeId,
    before_inline: u8,
    id: ObjectId,
) -> InlineCache {
    let header = vm.heap.header(id);
    let atom = cache.atom;
    let can_add = vm.global_object != Some(id)
        && header.shape.is_dynamic()
        && header.flags & crate::heap::FLAG_IS_PROTO == 0
        && super::property_cold::atom_index(vm, atom).is_none();
    if can_add && let Some(shape) = vm.heap.shapes.shape(header.shape) {
        let slot = shape.last_slot();
        let added = shape.parent() == Some(before_shape)
            && shape.last_atom() == atom
            && slot.flags == PropertyFlags::DEFAULT;
        let kind = if slot.offset < u16::from(before_inline) {
            Some(IcKind::TransitionInline)
        } else if matches!(header.kind, ObjectKind::Ordinary | ObjectKind::Array) {
            Some(IcKind::TransitionOverflow)
        } else {
            None
        };
        if added && let Some(kind) = kind {
            let aux = pack_kind(kind) | (u32::from(slot.offset) << 8);
            let entry = make_entry(before_shape, header.shape.0, aux);
            let next = add_pic_entry(vm, chunk, cache, entry);
            return store_next(vm, chunk, ic_index, next);
        }
    }
    if let Some((kind, slot, writable)) = describe_own_get(vm, id, header, atom) {
        let aux = pack_kind(kind) | (u32::from(writable) << 8);
        let mono = cache.kind() == IcKind::Uninitialized
            || (cache.kind() == IcKind::TransitionInline && cache.shape == before_shape);
        if mono {
            return store_next(vm, chunk, ic_index, next);
        }
        let entry = make_entry(header.shape, slot, aux);
        let next = add_pic_entry(vm, chunk, cache, entry);
        return store_next(vm, chunk, ic_index, next);
    }
    let stored =
        property::own_private(vm, id, atom).is_some_and(|(flags, _, _)| !flags.is_accessor());
    if !stored
        && atom != Atom::LENGTH
        && vm.global_object != Some(id)
    {
        return store_next(vm, chunk, ic_index, next);
    if header.shape == ShapeId::DICT
        && dict_cache_allows(header.kind.as_u8())
        && vm.global_object != Some(id)
        && let Some(entry) = property::own_private(vm, id, atom)
        && !entry.0.is_accessor()
        && entry.0.is_writable()
    {
        return store_next(vm, chunk, ic_index, next);
    }
    cache
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn prop_ic_common(
    chunk: Option<ChunkId>,
    ic_index: usize,
    instr_pc: u32,
    super::call::store_pc(vm, instr_pc + 1);
    let chunk = match chunk {
        Some(chunk) => chunk,
        None => match vm.top_frame() {
            None => return OpResult::Unhandled,
        },
    let Some(cache) = load_ic(vm, chunk, ic_index) else {
        return missing_ic(vm, instr_pc);
    };
    if let Some(site) = PrivateSite::of(cache, chunk, ic_index, instr_pc) {
        }
    } else {
        Entered::Absent
    };
    get_prop_ic_with(
        vm,
        host,
        chunk,
        ic_index,
        cache,
        obj,
        instr_pc,
        entered,
    )
}

/// Reads a property for `GetPropIc`. A getter may have become the top frame, and `Caught` lets
/// the loop continue there.
#[inline(always)]
pub(crate) fn read_prop_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    word: u32,
    obj: Value,
    pc: u32,
) -> OpResult {
    prop_ic_common(
        vm,
        host,
        None,
        usize::from(decode_c(word)),
        obj,
        pc,
    )
pub(crate) fn get_prop_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    chunk: ChunkId,
    ic_index: usize,
    obj: Value,
) -> OpResult {
}

    if computes_properties(header) || is_global(vm, start) {
    if is_kind_computed_atom(vm, atom) {
    if kind == IcKind::Dictionary && !dict_cache_allows(header.kind.as_u8()) {
        return None;
    }
#[allow(clippy::too_many_arguments)]
fn get_prop_ic_with(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    chunk: ChunkId,
    ic_index: usize,
    cache: InlineCache,
    obj: Value,
    instr_pc: u32,
    entered: Entered,
) -> OpResult {
    #[cfg(test)]
    crate::counters::count(crate::counters::Event::ReadMiss);
    let ic = IcWrite {
        chunk,
        index: ic_index,
        cache,
    };
    if let Some(id) = obj.as_string()
    {
        let length = vm.heap.strings.len(id);
        return OpResult::Value(Value::from_number(f64::from(length)));
    }
    let id = obj.as_object();
    if let Some(id) = id {
        let header = vm.heap.header(id);
        if header.kind == ObjectKind::Host {
            ic.once(vm, header.shape, 0, pack_kind(IcKind::HostDirect));
            return match host.host_get_prop(vm, header.host_handle(), obj, cache.atom) {
                Err(error) => exception::raise_error(vm, instr_pc, error),
            };
        }
        if let Entered::Failed(getter) = entered {
    }
    match property::get_property(vm, host, obj, cache.atom) {
            if let Some(id) = id {
                let fresh = load_ic(vm, chunk, ic_index).unwrap_or(cache);
                let header = vm.heap.header(id);
                if let Some(entry) = describe_get(vm, id, header, fresh.atom) {
                }
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
}

pub(crate) fn set_prop_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    value: Value,
    instr_pc: u32,
) -> OpResult {
    super::call::store_pc(vm, instr_pc + 1);
    let Some(cache) = load_ic(vm, chunk, ic_index) else {
        return missing_ic(vm, instr_pc);
    };
            Entered::Entered => return OpResult::Caught,
            other => other,
        }
    } else {
        Entered::Absent
    };
    let target_id = target.as_object();
    let in_place = !defines || elements::defines_in_place(vm, target, cache.atom);
    if defines && !in_place {
    if let Some(id) = target_id {
        let header = vm.heap.header(id);
        }
            && let Entered::Failed(setter) = entered
        let hit = if cache.kind() != IcKind::Polymorphic {
            if cache.shape != header.shape {
                false
            } else {
                let result = try_set_entry(
                    vm,
                    cache.kind(),
                    id,
                    header,
                    value,
                    cache.atom,
                    defines,
                );
                result == SetTry::Hit
            }
            let mut hit = false;
                    continue;
                }
                let result = try_set_entry(
                    vm,
                    id,
                    header,
                    value,
                    cache.atom,
                    defines,
                );
                match result {
                    SetTry::Hit => {
                        hit = true;
                        break;
                    }
                    SetTry::Stop => break,
                    SetTry::Miss => {}
                }
            }
            hit
        } else {
            false
        };
        if hit {
            sync_global_write_if(vm, target, cache.atom, value);
            return OpResult::Value(Value::TRUE);
        }
        let before_shape = header.shape;
        let before_inline = header.inline_cap;
        let write = if defines {
            Ok(result) => result,
            Err(error) => return exception::raise_error(vm, instr_pc, error),
        };
        if result {
            sync_global_write_if(vm, target, cache.atom, value);
            let fresh = load_ic(vm, chunk, ic_index).unwrap_or(cache);
            let _ = populate_set_ic(vm, chunk, ic_index, fresh, before_shape, before_inline, id);
        }
        return OpResult::Value(if result { Value::TRUE } else { Value::FALSE });
    }
    match property::set_property(vm, host, target, cache.atom, value, strict) {
        Ok(true) => {
            sync_global_write_if(vm, target, cache.atom, value);
            OpResult::Value(Value::TRUE)
        }
        Ok(false) => OpResult::Value(Value::FALSE),
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
}

#[cfg(test)]
mod tests {
    /// Runs `body` for every ordered pair of ways to build `{ p: 1, q: 2 }`.
    fn for_each_pair(body: &str) -> String {
        let source = format!(
            "(() => {{ 'use strict'; \
             const make = [() => ({{ p: 1, q: 2 }}), () => ({{ ...{{ p: 1, q: 2 }} }}), \
                 () => {{ const o = {{}}; o.p = 1; o.q = 2; return o }}, \
                 () => Object.assign({{}}, {{ p: 1, q: 2 }}), () => JSON.parse('{{\"p\":1,\"q\":2}}'), \
                 () => {{ const {{ ...o }} = {{ p: 1, q: 2 }}; return o }}, \
                 () => new (class {{ p = 1; q = 2 }})]; \
             const bad = []; \
             make.forEach((a, i) => make.forEach((b, j) => {{ \
                 const got = (() => {{ {body} }})(); if (got !== 'ok') bad.push([i, j, got]) }})); \
             return bad.join(';') }})()"
        );
        crate::eval_fresh(&source).expect("eval")
    }

    #[test]
    fn cached_reads_find_slots_in_objects_built_another_way() {
        // A fresh function has an empty cache; `z` first makes the second one polymorphic.
        let reads = "const get = eval('(o) => o.p * 10 + o.q'); WARM get(a()); get(a()); \
                     const got = [get(b()), get(b()), get(a())].join(); \
                     return got === '12,12,12' ? 'ok' : got";
        assert_eq!(for_each_pair(&reads.replace("WARM", "")), "");
        assert_eq!(
            for_each_pair(&reads.replace("WARM", "get({ z: 0, p: 0, q: 0 });")),
            ""
        );
    }

    #[test]
    fn cached_writes_find_slots_in_objects_built_another_way() {
        let writes = "const set = eval('(o, v) => { o.p = v; o.q = v + 1 }'); WARM \
                      const x = a(), y = b(); set(x, 3); set(x, 4); set(y, 5); set(y, 6); \
                      const got = JSON.stringify([x, y]); \
                      return got === '[{\"p\":4,\"q\":5},{\"p\":6,\"q\":7}]' ? 'ok' : got";
        assert_eq!(for_each_pair(&writes.replace("WARM", "")), "");
        assert_eq!(
            for_each_pair(&writes.replace("WARM", "set({ z: 0, p: 0, q: 0 }, 1);")),
            ""
        );
    }

    #[test]
    fn cached_additions_respect_objects_that_cannot_grow() {
        let source = "(() => { const add = (o) => { o.p = 1 }; \
            for (let i = 0; i < 3; i++) { add({ a: 1 }); add({ b: 1 }) } \
            const out = []; \
            for (const o of [{ a: 1 }, { ...{ b: 1 } }]) { Object.preventExtensions(o); add(o); \
                out.push(JSON.stringify(o)) } \
            return out.join() })()";
        assert_eq!(
            crate::eval_fresh(source).expect("eval"),
            "{\"a\":1},{\"b\":1}"
        );
    }
}
