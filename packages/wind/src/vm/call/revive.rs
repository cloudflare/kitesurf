// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::sync::Arc;

use crate::atom::{Atom, AtomTable};
use crate::builtins::json_codec::MAX_JSON_DEPTH;
use crate::compiler::bytecode::Entry;
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_FROZEN, FLAG_SHARED_ELEMENTS, ElementsKind, Heap, ObjHeader, ObjectKind};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::string::StringArena;
use crate::value::{ElementsId, ObjectId, ShapeId, StringId, Value};
use crate::vm::frame::FRAME_IS_ROUND;
use crate::vm::name_lists::{NameLists, ShapeKey};
use crate::vm::{NATIVE_WORK_PER_STEP, RunStep, TIER_UP_BACK_EDGES, Vm, VmRunGuard};

use super::super::start::find_plain;
use super::{Direct, LoopGuard};

#[derive(Clone, Copy)]
enum KeySpec {
    Root,
    PlainSlot {
        orig_shape: ShapeId,
        atom: Atom,
        offset: u16,
    },
    ArrayIndex(u64),
    General(Value),
}

enum WalkKind {
    PlainObject {
        orig_shape: ShapeId,
        keys: Arc<[ShapeKey]>,
        next: usize,
    },
    DenseArray {
        len: u64,
        next: u64,
    },
    General {
        keys: Vec<Value>,
        next: usize,
    },
}

struct WalkFrame {
    holder: ObjectId,
    parent_holder: ObjectId,
    parent_key: KeySpec,
    kind: WalkKind,
}

pub(crate) struct ActiveRevive {
    pub(crate) prev: Option<Box<ActiveRevive>>,
    root_holder: ObjectId,
    cur_holder: ObjectId,
    cur_key: KeySpec,
    pending_write: bool,
    done: bool,
    frame_depth: usize,
    reg_base: usize,
    walk: Vec<WalkFrame>,
}

impl ActiveRevive {
    pub(crate) fn visit_roots(&self, visit: &mut impl FnMut(Value)) {
        if self.frame_depth == 0 {
            return;
        }
        visit(Value::from_object(self.root_holder));
        visit(Value::from_object(self.cur_holder));
        if let KeySpec::General(value) = self.cur_key {
            visit(value);
        }
        for frame in &self.walk {
            visit(Value::from_object(frame.holder));
            visit(Value::from_object(frame.parent_holder));
            if let KeySpec::General(value) = frame.parent_key {
                visit(value);
            }
            if let WalkKind::General { keys, .. } = &frame.kind {
                for &key in keys {
                    visit(key);
                }
            }
        }
    }
}

enum Child {
    Pushed,
    Leaf,
    Slow,
}

type ReviveStep = (ObjectId, KeySpec, Value, Value);

enum Top {
    Pop,
    Plain { holder: ObjectId, key_spec: KeySpec },
    Array { holder: ObjectId, idx: u64 },
    General { holder: ObjectId, key: Value },
}

pub(crate) fn reviver_needs_no_context(vm: &mut Vm, reviver: Value) -> bool {
    let Some(id) = reviver.as_object() else {
        return false;
    };
    let Some(target) = find_plain(vm, id) else {
        return false;
    };
    !target.entry.has(Entry::READS_EXTRA_ARGS) && target.entry.parameters() <= 2
}

fn read_slot(heap: &Heap, id: ObjectId, header: &ObjHeader, offset: u16) -> Value {
    if offset < u16::from(header.inline_cap) {
        return heap.inline_value(id, offset as u8);
    }
    let index = u32::from(offset) - u32::from(header.inline_cap);
    heap.outside_value(id, index).unwrap_or(Value::UNDEFINED)
}

fn dense_element_of(heap: &Heap, elements: ElementsId, index: u32) -> Option<Value> {
    let kind = heap.elements.get(elements)?;
    if matches!(kind, ElementsKind::Sparse(_)) {
        return None;
    }
    let value = kind.get(index)?;
    (!value.is_empty()).then_some(value)
}

fn fast_atom_key(heap: &mut Heap, atoms: &AtomTable, atom: Atom) -> Value {
    if let Some(id) = atom.static_text() {
        return Value::from_string(id);
    }
    if let Some(&id) = heap.key_strings.get(&atom) {
        return Value::from_string(id);
    }
    let text = atoms.resolve(atom).unwrap_or("");
    let id = heap.strings.intern_name(text);
    heap.strings.remember_key(id, atom);
    heap.key_strings.insert(atom, id);
    Value::from_string(id)
}

fn array_index_key(strings: &mut StringArena, index: u64) -> Value {
    if index < 10 {
        return Value::from_string(StringId(u32::from(b'0') + index as u32 + 1));
    }
    if index < 100 {
        let b0 = b'0' + (index / 10) as u8;
        let b1 = b'0' + (index % 10) as u8;
        let key = 2u64 | (u64::from(b0) << 8) | (u64::from(b1) << 16);
        return Value::from_string(strings.intern_short_key(key));
    }
    let mut buf = [0u8; 20];
    let digits = crate::atom::format_u64(index, &mut buf);
    Value::from_string(strings.intern_known_ascii(digits.as_bytes()))
}

fn key_val_fast(heap: &mut Heap, atoms: &AtomTable, key: KeySpec) -> Value {
    match key {
        KeySpec::Root => Value::from_string(StringId::EMPTY),
        KeySpec::PlainSlot { atom, .. } => fast_atom_key(heap, atoms, atom),
        KeySpec::ArrayIndex(index) => array_index_key(&mut heap.strings, index),
        KeySpec::General(value) => value,
    }
}

fn bump_next(frame: &mut WalkFrame) {
    match &mut frame.kind {
        WalkKind::PlainObject { next, .. } | WalkKind::General { next, .. } => *next += 1,
        WalkKind::DenseArray { next, .. } => *next += 1,
    }
}

fn push_walk_frame(
    walk: &mut Vec<WalkFrame>,
    holder: ObjectId,
    parent_holder: ObjectId,
    parent_key: KeySpec,
    kind: WalkKind,
) {
    if let Some(frame) = walk.last_mut() {
        bump_next(frame);
    }
    walk.push(WalkFrame {
        holder,
        parent_holder,
        parent_key,
        kind,
    });
}

fn try_push_fast_child(
    heap: &Heap,
    name_lists: &NameLists,
    walk: &mut Vec<WalkFrame>,
    child_id: ObjectId,
    parent_holder: ObjectId,
    parent_key: KeySpec,
) -> Child {
    if walk.len() >= MAX_JSON_DEPTH {
        return Child::Slow;
    }
    let header = heap.header(child_id);
    let kind = match header.kind {
        ObjectKind::Array if header.shape == ShapeId::DENSE_ARRAY => {
            let Some(kind) = header.elements.and_then(|id| heap.elements.get(id)) else {
                return Child::Leaf;
            };
            if matches!(kind, ElementsKind::Sparse(_)) {
                return Child::Slow;
            }
            let len = kind.len();
            if len == 0 {
                return Child::Leaf;
            }
            WalkKind::DenseArray {
                len: u64::from(len),
                next: 0,
            }
        }
        ObjectKind::Ordinary if header.elements.is_none() => {
            if header.shape == ShapeId::EMPTY {
                return Child::Leaf;
            }
            let Some(keys) = name_lists.probe_shape_keys(header.shape) else {
                return Child::Slow;
            };
            if keys.is_empty() {
                return Child::Leaf;
            }
            WalkKind::PlainObject {
                orig_shape: header.shape,
                keys,
                next: 0,
            }
        }
        _ => return Child::Slow,
    };
    push_walk_frame(walk, child_id, parent_holder, parent_key, kind);
    Child::Pushed
}

fn write_back_fast(heap: &mut Heap, holder: ObjectId, key: KeySpec, updated: Value) -> bool {
    if updated.is_undefined() {
        return false;
    }
    match key {
        KeySpec::PlainSlot {
            orig_shape,
            atom,
            offset,
        } => {
            let header = heap.header(holder);
            let same_shape = header.shape == orig_shape;
            let current = same_shape.then(|| read_slot(heap, holder, &header, offset));
            if let Some(current) = current
                && current.to_bits() == updated.to_bits()
            {
                return true;
            }
            let writable = same_shape
                && header.flags & FLAG_FROZEN == 0
                && heap.shapes.lookup(orig_shape, atom).is_some_and(|slot| {
                    slot.flags.contains(PropertyFlags::DEFAULT) && !slot.flags.is_accessor()
                });
            if !writable {
                return false;
            }
            if offset < u16::from(header.inline_cap) {
                heap.set_inline_value(holder, offset as u8, updated);
                return true;
            }
            let index = u32::from(offset) - u32::from(header.inline_cap);
            heap.set_outside_value(holder, index, updated)
        }
        KeySpec::ArrayIndex(index) => {
            let Ok(index) = u32::try_from(index) else {
                return false;
            };
            let header = heap.header(holder);
            let dense = header.kind == ObjectKind::Array && header.shape == ShapeId::DENSE_ARRAY;
            let Some(elements) = dense.then_some(header.elements).flatten() else {
                return false;
            };
            let Some(current) = dense_element_of(heap, elements, index) else {
                return false;
            };
            if current.to_bits() == updated.to_bits() {
                return true;
            }
            if header.flags & FLAG_SHARED_ELEMENTS != 0 {
                return false;
            }
            heap.elements.overwrite(elements, index, updated).is_some()
        }
        KeySpec::Root | KeySpec::General(_) => false,
    }
}

fn push_child_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    child_id: ObjectId,
    parent_holder: ObjectId,
    parent_key: KeySpec,
) -> Result<Child, JsError> {
    let value = Value::from_object(child_id);
    let kind = if crate::builtins::array::is_array_value(vm, host, value)? {
        let length = crate::builtins::json::length_of(vm, host, value)?;
        if length == 0 {
            return Ok(Child::Leaf);
        }
        WalkKind::DenseArray {
            len: length,
            next: 0,
        }
    } else {
        let header = vm.heap.header(child_id);
        let plain = header.kind == ObjectKind::Ordinary
            && header.elements.is_none()
            && header.shape != ShapeId::DICT;
        let shape_keys = if plain {
            if header.shape == ShapeId::EMPTY {
                return Ok(Child::Leaf);
            }
            crate::vm::name_lists::own_shape_keys(vm, header.shape)
        } else {
            None
        };
        match shape_keys {
            Some(keys) if keys.is_empty() => return Ok(Child::Leaf),
            Some(keys) => WalkKind::PlainObject {
                orig_shape: header.shape,
                keys,
                next: 0,
            },
            None => {
                let keys = crate::builtins::json::ordered_object_keys(vm, host, value)?;
                if keys.is_empty() {
                    return Ok(Child::Leaf);
                }
                WalkKind::General { keys, next: 0 }
            }
        }
    };
    if let Some(rev) = vm.active_revive.as_deref_mut() {
        push_walk_frame(&mut rev.walk, child_id, parent_holder, parent_key, kind);
    }
    Ok(Child::Pushed)
}

fn top_of(rev: &ActiveRevive) -> Option<Top> {
    let frame = rev.walk.last()?;
    match &frame.kind {
        WalkKind::PlainObject {
            orig_shape,
            keys,
            next,
        } if *next < keys.len() => {
            let key = keys[*next];
            Some(Top::Plain {
                holder: frame.holder,
                key_spec: KeySpec::PlainSlot {
                    orig_shape: *orig_shape,
                    atom: key.atom,
                    offset: key.offset,
                },
            })
        }
        WalkKind::DenseArray { len, next } if *next < *len => Some(Top::Array {
            holder: frame.holder,
            idx: *next,
        }),
        WalkKind::General { keys, next } if *next < keys.len() => Some(Top::General {
            holder: frame.holder,
            key: keys[*next],
        }),
        _ => Some(Top::Pop),
    }
}

fn advance_slow(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<Option<ReviveStep>, JsError> {
    let roots = vm.heap.roots.len();
    loop {
        let Some(top) = vm.active_revive.as_deref().and_then(top_of) else {
            return Ok(None);
        };
        let top_idx = vm
            .active_revive
            .as_ref()
            .and_then(|rev| rev.walk.len().checked_sub(1))
            .unwrap_or(0);
        let (holder, key_spec, key_val, fast_val) = match top {
            Top::Pop => {
                let finished = vm
                    .active_revive
                    .as_deref_mut()
                    .and_then(|rev| rev.walk.pop());
                let Some(finished) = finished else {
                    return Ok(None);
                };
                vm.root_temp(Value::from_object(finished.holder));
                vm.root_temp(Value::from_object(finished.parent_holder));
                let key_val = key_val_fast(&mut vm.heap, &vm.atoms, finished.parent_key);
                vm.heap.roots.truncate(roots);
                return Ok(Some((
                    finished.parent_holder,
                    finished.parent_key,
                    key_val,
                    Value::from_object(finished.holder),
                )));
            }
            Top::Plain { holder, key_spec } => {
                let KeySpec::PlainSlot {
                    orig_shape,
                    atom,
                    offset,
                } = key_spec
                else {
                    unreachable!()
                };
                let key_val = fast_atom_key(&mut vm.heap, &vm.atoms, atom);
                let header = vm.heap.header(holder);
                let fast = (header.shape == orig_shape)
                    .then(|| read_slot(&vm.heap, holder, &header, offset));
                (holder, key_spec, key_val, fast)
            }
            Top::Array { holder, idx } => (
                holder,
                KeySpec::ArrayIndex(idx),
                array_index_key(&mut vm.heap.strings, idx),
                None,
            ),
            Top::General { holder, key } => (holder, KeySpec::General(key), key, None),
        };
        vm.root_temp(Value::from_object(holder));
        vm.root_temp(key_val);
        let val = match fast_val {
            Some(val) => val,
            None => {
                crate::builtins::json::holder_get(vm, host, Value::from_object(holder), key_val)?
            }
        };
        vm.root_temp(val);
        if let Some(child_id) = val.as_object() {
            let depth = vm.active_revive.as_deref().map_or(0, |rev| rev.walk.len());
            if depth >= MAX_JSON_DEPTH {
                return Err(JsError::new(
                    ErrorKind::RangeError,
                    "Maximum call stack size exceeded",
                ));
            }
            if let Child::Pushed = push_child_slow(vm, host, child_id, holder, key_spec)? {
                vm.heap.roots.truncate(roots);
                continue;
            }
        }
        if let Some(frame) = vm
            .active_revive
            .as_deref_mut()
            .and_then(|rev| rev.walk.get_mut(top_idx))
        {
            bump_next(frame);
        }
        vm.heap.roots.truncate(roots);
        return Ok(Some((holder, key_spec, key_val, val)));
    }
}

crate::vm::slot::slot_dispatch!(
    pub(super) fn step_revive_fast -> (
        step_revive_fast_slot,
        step_revive_fast_slow,
        step_revive_fast_body
    )(
        vm: &mut Vm,
        reg_base: u32,
        value: Value,
    ) -> bool
);

fn fast_emit_or_push(
    rev: &mut ActiveRevive,
    heap: &mut Heap,
    atoms: &AtomTable,
    name_lists: &NameLists,
    holder: ObjectId,
    key_spec: KeySpec,
    val: Value,
) -> Result<Option<ReviveStep>, ()> {
    let top_idx = rev.walk.len().checked_sub(1).ok_or(())?;
    if let Some(child_id) = val.as_object() {
        match try_push_fast_child(heap, name_lists, &mut rev.walk, child_id, holder, key_spec) {
            Child::Pushed => return Ok(None),
            Child::Leaf => {}
            Child::Slow => return Err(()),
        }
    }
    bump_next(&mut rev.walk[top_idx]);
    Ok(Some((
        holder,
        key_spec,
        key_val_fast(heap, atoms, key_spec),
        val,
    )))
}

fn fast_advance(
    rev: &mut ActiveRevive,
    heap: &mut Heap,
    atoms: &AtomTable,
    name_lists: &NameLists,
) -> Option<ReviveStep> {
    loop {
        let (holder, key_spec, val) = match top_of(rev)? {
            Top::General { .. } => return None,
            Top::Pop => {
                let finished = rev.walk.pop()?;
                let key_val = key_val_fast(heap, atoms, finished.parent_key);
                return Some((
                    finished.parent_holder,
                    finished.parent_key,
                    key_val,
                    Value::from_object(finished.holder),
                ));
            }
            Top::Plain { holder, key_spec } => {
                let KeySpec::PlainSlot {
                    orig_shape, offset, ..
                } = key_spec
                else {
                    return None;
                };
                let header = heap.header(holder);
                if header.shape != orig_shape {
                    return None;
                }
                (holder, key_spec, read_slot(heap, holder, &header, offset))
            }
            Top::Array { holder, idx } => {
                let header = heap.header(holder);
                if header.kind != ObjectKind::Array || header.shape != ShapeId::DENSE_ARRAY {
                    return None;
                }
                let val = dense_element_of(heap, header.elements?, u32::try_from(idx).ok()?)?;
                (holder, KeySpec::ArrayIndex(idx), val)
            }
        };
        match fast_emit_or_push(rev, heap, atoms, name_lists, holder, key_spec, val) {
            Ok(None) => continue,
            Ok(Some(step)) => return Some(step),
            Err(()) => return None,
        }
    }
}

#[inline(always)]
fn step_revive_fast_body(vm: &mut Vm, reg_base: u32, value: Value) -> bool {
    let base = reg_base as usize;
    let frames_len = vm.frames.len();
    let regs_len = vm.regs.len();
    {
        let Some(rev) = vm.active_revive.as_deref_mut() else {
            return false;
        };
        if ((rev.frame_depth ^ frames_len) | (rev.reg_base ^ base)) != 0 || base + 3 > regs_len {
            return false;
        }
        if matches!(rev.cur_key, KeySpec::Root) {
            rev.done = true;
            rev.pending_write = false;
            return false;
        }
    }
    let rounds = vm.tier_up.rounds.wrapping_add(1);
    if (rounds & (TIER_UP_BACK_EDGES - 1)) == 0 || vm.heap.call_limit() == 0 {
        return false;
    }
    let next_fuel = if vm.fuel == u64::MAX {
        None
    } else if vm.fuel <= 1 {
        return false;
    } else {
        Some(vm.fuel - 1)
    };
    let Vm {
        active_revive,
        heap,
        atoms,
        regs,
        frames,
        tier_up,
        fuel,
        name_lists,
        ..
    } = vm;
    #[cfg(not(test))]
    let _ = frames;
    let Some(rev) = active_revive.as_deref_mut() else {
        return false;
    };
    let (holder, key_spec) = (rev.cur_holder, rev.cur_key);
    if !write_back_fast(heap, holder, key_spec, value) {
        rev.pending_write = true;
        return false;
    }
    rev.pending_write = false;
    if rev.walk.is_empty() {
        return false;
    }
    let Some((next_holder, next_key, next_key_val, next_val)) =
        fast_advance(rev, heap, atoms, name_lists)
    else {
        return false;
    };
    rev.cur_holder = next_holder;
    rev.cur_key = next_key;
    rev.pending_write = true;
    tier_up.rounds = rounds;
    if let Some(left) = next_fuel {
        *fuel = left;
    }
    let write = [Value::from_object(next_holder), next_key_val, next_val];
    for (offset, slot) in write.into_iter().enumerate() {
        if let Some(reg) = regs.get_mut(base + offset) {
            *reg = slot;
        }
    }
    #[cfg(test)]
    {
        let reg_end = frames.last().map_or(0, |frame| frame.reg_end() as usize);
        if let Some(unwritten) = regs.get_mut(base + 3..reg_end) {
            unwritten.fill(Value::from_i32(-559_038_737));
        }
    }
    true
}

struct ActiveReviveGuard<'a> {
    vm: &'a mut Vm,
    callers: usize,
    active: (usize, usize, usize, u32),
}

impl Drop for ActiveReviveGuard<'_> {
    fn drop(&mut self) {
        while self.vm.frames.len() > self.callers {
            crate::vm::call::pop_frame_for_unwind(self.vm);
        }
        let (body, code, upvals, upvals_len) = self.active;
        crate::vm::slot::set_active_frame(body, code, upvals, upvals_len);
        let Some(mut slot) = self.vm.active_revive.take() else {
            return;
        };
        slot.frame_depth = 0;
        slot.reg_base = 0;
        slot.pending_write = false;
        slot.done = false;
        slot.walk.clear();
        if slot.walk.capacity() > 64 {
            slot.walk = Vec::new();
        }
        let prev = slot.prev.take();
        if let Some(prev) = prev {
            self.vm.active_revive = Some(prev);
        } else {
            self.vm.active_revive = Some(slot);
        }
    }
}

fn sync_revive_frame(vm: &mut Vm) {
    let reg_base = vm.top_reg_base();
    let frame_depth = vm.frames.len();
    if let Some(rev) = vm.active_revive.as_deref_mut() {
        rev.reg_base = reg_base;
        rev.frame_depth = frame_depth;
    }
}

#[inline(always)]
fn sync_active_frame(vm: &mut Vm) {
    let Some(frame) = vm.frames.last().copied() else {
        return;
    };
    if frame.body() == 0 {
        return;
    }
    let _ = crate::vm::dispatch_cold::Resume::at_regs(vm.regs.as_mut_ptr(), &frame);
}

fn push_revive_frame(
    vm: &mut Vm,
    direct: &Direct,
    holder: ObjectId,
    key_val: Value,
    val: Value,
) -> Result<(), JsError> {
    direct.push(vm, [key_val, val], FRAME_IS_ROUND)?;
    let base = vm.top_reg_base();
    if let Some(slots) = vm.regs.get_mut(base..base + 3) {
        slots[0] = Value::from_object(holder);
        slots[1] = key_val;
        slots[2] = val;
    }
    sync_revive_frame(vm);
    sync_active_frame(vm);
    Ok(())
}

fn seed_revive(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    parsed: Value,
    root_holder: ObjectId,
) -> Result<Option<ReviveStep>, JsError> {
    if let Some(child_id) = parsed.as_object()
        && let Child::Pushed = push_child_slow(vm, host, child_id, root_holder, KeySpec::Root)?
    {
        return advance_slow(vm, host);
    }
    Ok(Some((
        root_holder,
        KeySpec::Root,
        Value::from_string(StringId::EMPTY),
        parsed,
    )))
}

fn install_revive(vm: &mut Vm, prev: Option<Box<ActiveRevive>>, root_holder: ObjectId) {
    if let Some(rev) = vm.active_revive.as_deref_mut() {
        rev.prev = None;
        rev.root_holder = root_holder;
        rev.cur_holder = root_holder;
        rev.cur_key = KeySpec::Root;
        rev.pending_write = true;
        rev.done = false;
        rev.frame_depth = 1;
        rev.reg_base = 0;
        rev.walk.clear();
    } else {
        vm.active_revive = Some(Box::new(ActiveRevive {
            prev,
            root_holder,
            cur_holder: root_holder,
            cur_key: KeySpec::Root,
            pending_write: true,
            done: false,
            frame_depth: 1,
            reg_base: 0,
            walk: Vec::new(),
        }));
    }
}

#[allow(clippy::too_many_arguments)]
fn step_driver_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    direct: &Direct,
    callers: usize,
    value: Value,
    pending_write: bool,
    cur_holder: ObjectId,
    cur_key: KeySpec,
) -> Result<Option<Value>, JsError> {
    if pending_write && matches!(cur_key, KeySpec::Root) {
        let rev = vm.active_revive.as_deref_mut().expect("active revive");
        rev.done = true;
        rev.pending_write = false;
        return Ok(Some(value));
    }
    while vm.frames.len() > callers {
        crate::vm::call::pop_frame_for_unwind(vm);
    }
    sync_active_frame(vm);
    if pending_write {
        let temp = vm.heap.roots.len();
        vm.root_temp(value);
        let key_val = key_val_fast(&mut vm.heap, &vm.atoms, cur_key);
        vm.root_temp(key_val);
        let holder_val = Value::from_object(cur_holder);
        let result = if value.is_undefined() {
            crate::builtins::json::delete_json_property(vm, host, holder_val, key_val)
        } else {
            crate::builtins::json::create_json_property(vm, host, holder_val, key_val, value)
        };
        vm.heap.roots.truncate(temp);
        result?;
        if let Some(rev) = vm.active_revive.as_deref_mut() {
            rev.pending_write = false;
        }
    }
    vm.safe_point(host);
    vm.tier_up.rounds = vm.tier_up.rounds.wrapping_add(1);
    vm.charge_work(NATIVE_WORK_PER_STEP)?;
    let Some((next_holder, next_key, next_key_val, next_val)) = advance_slow(vm, host)? else {
        return Ok(Some(value));
    };
    let temp = vm.heap.roots.len();
    vm.root_temp(Value::from_object(next_holder));
    vm.root_temp(next_key_val);
    vm.root_temp(next_val);
    if let Some(rev) = vm.active_revive.as_deref_mut() {
        rev.cur_holder = next_holder;
        rev.cur_key = next_key;
        rev.pending_write = true;
    }
    push_revive_frame(vm, direct, next_holder, next_key_val, next_val)?;
    vm.heap.roots.truncate(temp);
    Ok(None)
}

#[inline(never)]
fn run_revive_driver(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    direct: &Direct,
    parsed: Value,
    callers: usize,
) -> Result<Value, JsError> {
    let active = (
        crate::vm::slot::active_body(),
        crate::vm::slot::active_code(),
        crate::vm::slot::active_upvals(),
        crate::vm::slot::active_upvals_len(),
    );
    let root_holder = crate::builtins::json::root_holder(vm, parsed)?.0;
    let reuse = vm
        .active_revive
        .as_deref()
        .is_some_and(|rev| rev.frame_depth == 0 && rev.prev.is_none());
    let prev = if reuse { None } else { vm.active_revive.take() };
    install_revive(vm, prev, root_holder);
    let guard = ActiveReviveGuard {
        vm,
        callers,
        active,
    };
    let seed = seed_revive(guard.vm, host, parsed, root_holder)?;
    let Some((holder, key, key_val, val)) = seed else {
        return Ok(parsed);
    };
    {
        let temp = guard.vm.heap.roots.len();
        guard.vm.root_temp(Value::from_object(holder));
        guard.vm.root_temp(key_val);
        guard.vm.root_temp(val);
        if let Some(rev) = guard.vm.active_revive.as_deref_mut() {
            rev.cur_holder = holder;
            rev.cur_key = key;
            rev.pending_write = true;
        }
        push_revive_frame(guard.vm, direct, holder, key_val, val)?;
        guard.vm.heap.roots.truncate(temp);
    }
    let roots = guard.vm.heap.roots.len();
    loop {
        let step = guard.vm.run_bytecode(host);
        guard.vm.heap.roots.truncate(roots);
        let RunStep::Return(value) = step else {
            continue;
        };
        if guard.vm.pending_error.is_some() || guard.vm.pending_throw.is_some() {
            return Err(guard.vm.take_failure(host));
        }
        if guard.vm.pending_thrown_error.is_some() {
            guard.vm.clear_pending_thrown();
        }
        let (done, pending_write, cur_holder, cur_key) = {
            let rev = guard.vm.active_revive.as_deref().expect("active revive");
            (rev.done, rev.pending_write, rev.cur_holder, rev.cur_key)
        };
        if done {
            return Ok(value);
        }
        let step = step_driver_slow(
            guard.vm,
            host,
            direct,
            callers,
            value,
            pending_write,
            cur_holder,
            cur_key,
        )?;
        if let Some(done_value) = step {
            return Ok(done_value);
        }
    }
}

pub(crate) fn revive_in_loop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    parsed: Value,
    reviver: Value,
) -> Result<Option<Value>, JsError> {
    crate::vm::slot::with_slot(vm, |vm| {
        vm.clear_pending_thrown();
        let Some(direct) =
            Direct::new(vm, reviver, Value::UNDEFINED).filter(|direct| direct.bound.is_empty())
        else {
            return Ok(None);
        };
        if !vm.enter_stack_guard(1) {
            return Ok(None);
        }
        let base_roots = vm.enter_roots();
        vm.root_temp(reviver);
        vm.root_temp(parsed);
        let callers = vm.frames.len();
        let mut loop_guard = LoopGuard {
            run: VmRunGuard::new(vm, callers),
            entered: true,
            root_base: Some(base_roots),
        };
        let result = run_revive_driver(loop_guard.run.vm, host, &direct, parsed, callers);
        loop_guard.run.armed = false;
        drop(loop_guard);
        result.map(Some)
    })
}

#[cfg(test)]
#[path = "revive_tests.rs"]
mod tests;
