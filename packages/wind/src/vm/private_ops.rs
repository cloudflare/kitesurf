// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Private class members. Each evaluation of a class makes new keys for them, and an object keeps
//! them in its shape under those keys, where the caches for properties can find them.

use rustc_hash::FxHashSet;

use super::Vm;
use super::call::{enter_private, store_pc};
use super::call_cold::{PRIVATE_KEY_BIT, PRIVATE_SYMBOL_BIT, is_private_key};
use super::cold_ops::{Step, read_reg, set_dest};
use super::dispatch::bool_value;
use super::ic_cold::{add_pic_entry, describe_own_get, load_ic, store_ic};
use super::private_errors::{PrivateFailure, Verb, named};
use super::private_members::{self as members, private_owner, private_setter};
use super::property::{own_private, type_error};
use super::{ExtOutcome, OpResult, exception, upvalue};
use crate::atom::Atom;
use crate::compiler::bytecode::{
    ChunkArena, ChunkStorage, ExtOp, HAS_THROUGH_CACHE, IcKind, InlineCache, PicEntry,
};
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_IS_PROTO, ObjHeader, ObjectKind};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::SmallMap;
use crate::value::{ChunkId, ObjectId, ShapeId, SymbolId, Value};

#[cfg(test)]
mod tests;

/// How often a class can be evaluated before its instances get dictionaries. Every evaluation
/// makes new keys and with them new shapes, and a shape is never freed.
const EVALUATIONS_WITH_SHAPES: u32 = 32;
/// Set in the keys of all evaluations but the first. The methods of all evaluations share their
/// code and its caches, so a shape would not tell which class an object belongs to.
const REPEATED: u32 = 1 << 26;
/// Set in keys that are only stored in dictionaries, and at the same time the first number that
/// is too large for a key.
const WITHOUT_SHAPE: u32 = 1 << 25;

const FIELD: u8 = 0;
const METHOD: u8 = 1;
const GETTER: u8 = 2;
const SETTER: u8 = 3;

// The compiler has to name places in a way that the rest of the engine takes for private keys.
// Nothing may ever find a property under such a name.
const _: () = assert!(
    InlineCache::PRIVATE_NAME & (PRIVATE_SYMBOL_BIT | PRIVATE_KEY_BIT)
        == PRIVATE_SYMBOL_BIT | PRIVATE_KEY_BIT
        && InlineCache::PRIVATE_NAME & (REPEATED | WITHOUT_SHAPE) == 0
);

#[derive(Clone, Copy)]
struct Declared {
    first: u32,
    evaluations: u32,
}

/// The keys made so far, and which of them a cache must not rely on. Both tables grow with the
/// amount of code and not with how often it runs.
#[derive(Clone, Default)]
pub(crate) struct PrivateNames {
    last: u32,
    declared: SmallMap<(ChunkId, u32), Declared>,
    /// Keys of first evaluations that were not the only one.
    /// Nothing marks them, because objects already used them by then.
    repeated: FxHashSet<u32>,
    /// Whether any cache has been filled since all were emptied.
    /// Most classes are evaluated once, and the others rarely have filled one so early.
    cached: bool,
}

impl PrivateNames {
    /// Has to follow every collection that freed code. The next class with the same number would
    /// count as another evaluation of the old one, and no cache could rely on it.
    #[optimize(size)]
    pub(super) fn forget_freed_code(&mut self, chunks: &ChunkArena) {
        self.declared.retain(|&(id, _), _| {
            let chunk = chunks.get(id);
            chunk.is_some_and(|chunk| !matches!(chunk.storage, ChunkStorage::Freed(_)))
        });
    }
}

/// An instruction that uses a private member through the cache at `index` of its code. `place`
/// says which captured variable holds the key, and above that what the instruction does.
#[derive(Clone, Copy)]
pub(super) struct PrivateSite {
    chunk: ChunkId,
    index: usize,
    cache: InlineCache,
    place: u32,
    instr_pc: u32,
}

impl PrivateSite {
    /// Returns `None` for the cache of a public property. Every miss asks this, so it has to be
    /// quick.
    #[inline]
    #[optimize(size)]
    pub(super) fn of(
        cache: InlineCache,
        chunk: ChunkId,
        index: usize,
        instr_pc: u32,
    ) -> Option<Self> {
        let place = cache.private_place()?;
        Some(Self {
            chunk,
            index,
            cache,
            place,
            instr_pc,
        })
    }

    #[optimize(size)]
    fn key(self, vm: &Vm) -> Result<Atom, JsError> {
        let variable = usize::from(self.place as u16);
        let top = vm.frames.len().wrapping_sub(1);
        key_atom(upvalue::read_upval(vm, top, variable).unwrap_or(Value::UNDEFINED))
    }

    #[optimize(size)]
    fn keep(self, vm: &mut Vm, entry: PicEntry) {
        let next = add_pic_entry(vm, self.chunk, self.cache, entry);
        store_ic(vm, self.chunk, self.index, next);
        vm.private_names.cached = true;
    }

    /// Lets the next read or write of an object like `id` find the member `key` by its shape.
    /// Methods can be cached too, as a write looks at the attributes that are kept.
    #[optimize(size)]
    fn remember(self, vm: &mut Vm, id: ObjectId, key: Atom) {
        if self.cache.kind() == IcKind::Megamorphic || !is_unique(vm, key) {
            return;
        }
        let header = vm.heap.header(id);
        if let Some((kind, slot, writable)) = describe_own_get(vm, id, header, key) {
            let entry = PicEntry::new(
                header.shape,
                slot,
                InlineCache::pack_aux(kind, u32::from(writable)),
            );
            self.keep(vm, entry);
        }
    }

    /// Lets the next object that looks like `before` get the member without a check. An object
    /// that already has it has another shape, so it still gets an error.
    #[optimize(size)]
    fn remember_addition(self, vm: &mut Vm, before: ObjHeader, id: ObjectId, key: Atom) {
        let after = vm.heap.header(id);
        let from_shape = before.shape.is_dynamic()
            || matches!(before.shape, ShapeId::EMPTY | ShapeId::DENSE_ARRAY);
        if !from_shape
            || !after.shape.is_dynamic()
            || after.flags & FLAG_IS_PROTO != 0
            || self.cache.kind() == IcKind::Megamorphic
            || !is_unique(vm, key)
        {
            return;
        }
        let Some(slot) = vm.heap.shapes.lookup(after.shape, key) else {
            return;
        };
        let kind = if slot.offset < u16::from(before.inline_cap) {
            IcKind::TransitionInline
        } else if after.kind == ObjectKind::Ordinary {
            IcKind::TransitionOverflow
        } else {
            return;
        };
        let entry = PicEntry::new(
            before.shape,
            after.shape.0,
            InlineCache::pack_aux(kind, u32::from(slot.offset)),
        );
        self.keep(vm, entry);
    }
}

/// Whether the class that made `key` was evaluated once, so that whoever runs its code uses the
/// same key.
#[optimize(size)]
fn is_unique(vm: &Vm, key: Atom) -> bool {
    let Some(SymbolId(name)) = key.symbol_id() else {
        return false;
    };
    let number = name & !(PRIVATE_SYMBOL_BIT | PRIVATE_KEY_BIT);
    number & REPEATED == 0 && !vm.private_names.repeated.contains(&number)
}

/// Whether an object with the private member `key` should have a dictionary. The answer is the
/// same for the second half of an accessor.
#[optimize(size)]
pub(super) fn avoids_shapes(key: Atom) -> bool {
    is_private_key(key) && key.0 & WITHOUT_SHAPE != 0
}

#[optimize(size)]
fn finish(
    vm: &mut Vm,
    site: PrivateSite,
    verb: Verb,
    target: Value,
    result: Result<OpResult, PrivateFailure>,
) -> OpResult {
    result.unwrap_or_else(|failure| {
        let error = named(vm, site.instr_pc, failure, verb, target);
        exception::raise_error(vm, site.instr_pc, error)
    })
}

/// Reads a private member that the cache of `site` does not know. With `dest`, a getter may have
/// become the top frame, and `Caught` lets the loop continue there.
#[optimize(size)]
pub(super) fn read(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    site: PrivateSite,
    object: Value,
    dest: Option<u8>,
) -> OpResult {
    store_pc(vm, site.instr_pc + 1);
    let result = try_read(vm, host, site, object, dest);
    finish(vm, site, Verb::Read, object, result)
}

#[optimize(size)]
fn try_read(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    site: PrivateSite,
    object: Value,
    dest: Option<u8>,
) -> Result<OpResult, PrivateFailure> {
    let key = site.key(vm)?;
    let (owner, (flags, value, _)) = private_owner(vm, object, key)?;
    if flags.is_accessor() {
        if dest.is_some() && enter_private(vm, value, object, None, dest, site.instr_pc) {
            return Ok(OpResult::Caught);
        }
        return members::read_private(vm, host, object, key).map(OpResult::Value);
    }
    #[cfg(test)]
    crate::counters::count(crate::counters::Event::ReadMiss);
    if object.as_object() == Some(owner) {
        site.remember(vm, owner, key);
    }
    Ok(OpResult::Value(value))
}

/// Writes a private member that the cache of `site` does not know. A setter may have become the
/// top frame, like a getter in `read`.
#[optimize(size)]
pub(super) fn write(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    site: PrivateSite,
    target: Value,
    value: Value,
) -> OpResult {
    store_pc(vm, site.instr_pc + 1);
    let result = try_write(vm, host, site, target, value);
    finish(vm, site, Verb::Write, target, result)
}

#[optimize(size)]
fn try_write(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    site: PrivateSite,
    target: Value,
    value: Value,
) -> Result<OpResult, PrivateFailure> {
    let key = site.key(vm)?;
    let (owner, (flags, _, _)) = private_owner(vm, target, key)?;
    if flags.is_accessor() {
        let setter = private_setter(vm, owner, key);
        if enter_private(vm, setter, target, Some(value), None, site.instr_pc) {
            return Ok(OpResult::Caught);
        }
        members::assign_private(vm, host, target, key, value)?;
        return Ok(OpResult::Value(Value::TRUE));
    }
    #[cfg(test)]
    crate::counters::count(crate::counters::Event::WriteMiss);
    members::write_private(vm, owner, key, flags, value)?;
    if target.as_object() == Some(owner) {
        site.remember(vm, owner, key);
    }
    Ok(OpResult::Value(Value::TRUE))
}

/// Adds a private member to an object with a shape that the cache of `site` does not know.
/// This runs no other code, because the function or value exists already.
#[optimize(size)]
pub(super) fn define(vm: &mut Vm, site: PrivateSite, target: Value, value: Value) -> OpResult {
    let result = try_define(vm, site, target, value);
    result.unwrap_or_else(|error| exception::raise_error(vm, site.instr_pc, error))
}

#[optimize(size)]
fn try_define(
    vm: &mut Vm,
    site: PrivateSite,
    target: Value,
    value: Value,
) -> Result<OpResult, JsError> {
    #[cfg(test)]
    crate::counters::count(crate::counters::Event::WriteMiss);
    let key = site.key(vm)?;
    let id = target
        .as_object()
        .ok_or_else(|| type_error("not an object"))?;
    let mode = ((site.place >> 16) as u8).wrapping_sub(1);
    let before = vm.heap.header(id);
    add_member(vm, id, key, value, mode)?;
    if matches!(mode, FIELD | METHOD) {
        site.remember_addition(vm, before, id, key);
    }
    Ok(OpResult::Value(Value::TRUE))
}

#[optimize(size)]
fn add_member(
    vm: &mut Vm,
    id: ObjectId,
    key: Atom,
    value: Value,
    mode: u8,
) -> Result<bool, JsError> {
    let flags = match mode {
        FIELD => PropertyFlags::WRITABLE,
        METHOD => PropertyFlags::NONE,
        GETTER => return members::def_accessor(vm, id, key, value, Value::UNDEFINED),
        SETTER => return members::def_accessor(vm, id, key, Value::UNDEFINED, value),
        _ => return Err(internal("invalid private member mode")),
    };
    if own_private(vm, id, key).is_some() {
        let message = "Cannot initialize private member twice on the same object";
        return Err(type_error(message));
    }
    members::def_private(vm, id, key, value, flags)
}

#[optimize(size)]
pub(super) fn exec(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    op: ExtOp,
    arg0: u16,
    payload: u32,
    instr_pc: u32,
    base: usize,
) -> Step {
    if op == ExtOp::CreatePrivateKey {
        let value = create_key(vm, instr_pc)?;
        set_dest(vm, base + usize::from(arg0 as u8), value);
        return Ok(ExtOutcome::Continue);
    }
    let value = with_key(vm, host, op, payload, base).map_err(|failure| {
        let verb = match op {
            ExtOp::SetPrivateKey => Verb::Write,
            ExtOp::HasPrivateKey => Verb::Has,
            _ => Verb::Read,
        };
        let target = read_reg(vm, base, payload as u8);
        named(vm, instr_pc, failure, verb, target)
    })?;
    if let Some(value) = value {
        set_dest(vm, base + usize::from(arg0 as u8), value);
    }
    Ok(ExtOutcome::Continue)
}

#[cold]
#[inline(never)]
fn has_private_pic(pin: super::dispatch_cold::Pin, slot: u32, raw: u32) -> bool {
    let Some(pic) = pin.body().pics.get(slot as usize) else {
        return false;
    };
    pic.shape_aux.iter().any(|&sa| {
        let kind = ((sa >> 32) & 0xFF) as u8;
        sa as u32 == raw && (kind == IcKind::OwnInline as u8 || kind == IcKind::OwnOverflow as u8)
    })
}

/// Answers `#x in obj` in the interpreter loop when the private IC holds a matching shape.
/// Misses, non-objects, repeated class evaluations, and uncached forms fall back to `exec_ext`.
#[inline(never)]
pub(super) fn has_private_in_loop(
    vm: &Vm,
    pin: super::dispatch_cold::Pin,
    word: u32,
    payload: u32,
) -> Option<core::num::NonZeroI32> {
    if (payload >> 24) as u8 != HAS_THROUGH_CACHE {
        return None;
    }
    let id = pin.reg(usize::from(payload as u8)).as_object()?;
    let cache = pin.body().ics.get(usize::from((payload >> 8) as u8))?;
    cache.private_place()?;
    let shape = vm.heap.shape_of(id);
    let kind = cache.kind();
    let hit = if matches!(kind, IcKind::OwnInline | IcKind::OwnOverflow) {
        shape == cache.shape
    } else if kind == IcKind::Polymorphic {
        has_private_pic(pin, cache.slot_or_pic(), shape.0)
    } else {
        false
    };
    if !hit {
        return None;
    }
    pin.set_reg(
        usize::from(crate::compiler::bytecode::decode_bx(word) as u8),
        Value::TRUE,
    );
    core::num::NonZeroI32::new(2)
}

#[optimize(size)]
fn with_key(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    op: ExtOp,
    payload: u32,
    base: usize,
) -> Result<Option<Value>, PrivateFailure> {
    let [object, key, value, mode] = payload.to_le_bytes();
    let object = read_reg(vm, base, object);
    if op == ExtOp::HasPrivateKey && mode == HAS_THROUGH_CACHE {
        let index = usize::from(key);
        let chunk = vm.frames.last().map(|frame| frame.chunk());
        let site = chunk
            .and_then(|chunk| PrivateSite::of(load_ic(vm, chunk, index)?, chunk, index, 0))
            .ok_or_else(|| internal("missing private cache"))?;
        let cache = site.cache;
        let own = matches!(cache.kind(), IcKind::OwnInline | IcKind::OwnOverflow);
        let id = object.as_object();
        if own && id.is_some_and(|id| vm.heap.shape_of(id) == cache.shape) {
            return Ok(Some(Value::TRUE));
        }
        let key = site.key(vm)?;
        let found = members::finds_private(vm, object, key)?;
        if let Some(id) = id.filter(|_| found) {
            site.remember(vm, id, key);
        }
        return Ok(Some(bool_value(found)));
    }
    let key = key_atom(read_reg(vm, base, key))?;
    let value = read_reg(vm, base, value);
    match op {
        ExtOp::GetPrivateKey => members::read_private(vm, host, object, key).map(Some),
        ExtOp::HasPrivateKey => {
            members::finds_private(vm, object, key).map(|found| Some(bool_value(found)))
        }
        ExtOp::SetPrivateKey => members::assign_private(vm, host, object, key, value).map(|_| None),
        ExtOp::DefinePrivateKey => {
            let id = object
                .as_object()
                .ok_or_else(|| type_error("not an object"))?;
            add_member(vm, id, key, value, mode)?;
            Ok(None)
        }
        _ => Err(internal("not a private opcode").into()),
    }
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn internal(message: &'static str) -> JsError {
    crate::error::error(ErrorKind::InternalError, message)
}

#[optimize(size)]
fn key_atom(key: Value) -> Result<Atom, JsError> {
    let number = key.as_i32().and_then(|key| u32::try_from(key).ok());
    let number = number
        .filter(|&number| number < PRIVATE_KEY_BIT)
        .ok_or_else(|| internal("invalid private key"))?;
    let name = PRIVATE_SYMBOL_BIT | PRIVATE_KEY_BIT | number;
    Ok(Atom::from_symbol(SymbolId(name)))
}

/// Makes the key of one private name for one evaluation of its class. From the second one on
/// no cache can rely on the class of an object, so those that already do have to be emptied.
#[optimize(size)]
fn create_key(vm: &mut Vm, instr_pc: u32) -> Result<Value, JsError> {
    let chunk = vm.frames.last().map(|frame| frame.chunk());
    let chunk = chunk.ok_or_else(|| internal("no class to make a private key for"))?;
    let names = &mut vm.private_names;
    let key = names.last + 1;
    if key >= WITHOUT_SHAPE {
        return Err(internal("private key space exhausted"));
    }
    names.last = key;
    let unseen = Declared {
        first: key,
        evaluations: 0,
    };
    let declared = names.declared.entry((chunk, instr_pc)).or_insert(unseen);
    declared.evaluations = declared.evaluations.saturating_add(1);
    let Declared { first, evaluations } = *declared;
    let repeats = evaluations == 2 && names.repeated.insert(first);
    if repeats && core::mem::take(&mut names.cached) {
        for body in vm.chunks.resident_mut() {
            body.ics.iter_mut().for_each(InlineCache::forget_private);
        }
    }
    let marks = match evaluations {
        1 => 0,
        2..=EVALUATIONS_WITH_SHAPES => REPEATED,
        _ => REPEATED | WITHOUT_SHAPE,
    };
    Ok(Value::from_i32((key | marks) as i32))
}
