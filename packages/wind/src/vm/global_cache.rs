// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The table of global bindings. An instruction that has resolved its name keeps the slot of
//! the binding, so a slot answers for one name only and never moves.

use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::bytecode::Opcode;
use crate::heap::{FLAG_IS_PROTO, ObjectKind};
use crate::value::{ShapeId, Value};

use super::Vm;
use super::frame::{FRAME_IS_ASYNC, FRAME_IS_ENTRY, FRAME_IS_GENERATOR, FRAME_IS_INVOKE};

/// The binding stands alone: lexical and module variables have no property on the global
/// object that would have to follow a write.
const BARE: u16 = u16::MAX;
const UNKNOWN: u16 = BARE - 1;

const _: () = assert!(core::mem::size_of::<GlobalBinding>() == 16);

/// One global environment binding. Every global access of a program goes through one, so it
/// stays small enough for four of them to share a cache line.
#[derive(Clone, Copy, Debug)]
pub struct GlobalBinding {
    /// `EMPTY` unless the binding can be read. The fast paths check nothing else, so whatever
    /// removes, shadows or uninitializes a binding has to empty its slot.
    pub value: Value,
    pub atom: Atom,
    // Where the property is in the dictionary of the global object. This is only a guess, which
    // every write checks, because properties move without telling the binding.
    place: u16,
    pub defined: bool,
    held: bool,
}

impl GlobalBinding {
    pub fn new(atom: Atom, value: Value, defined: bool) -> Self {
        Self {
            value: if defined { value } else { Value::EMPTY },
            atom,
            place: UNKNOWN,
            defined,
            held: false,
        }
    }
}

/// Slots of the global bindings, by atom. String atoms are dense, so each has a vector
/// entry; symbol atoms (lexical markers) are few and keep a small list.
#[derive(Clone, Default)]
pub struct GlobalIndex {
    slots: Vec<u32>,
    symbols: SmallVec<[(Atom, u32); 4]>,
}

const NO_SLOT: u32 = u32::MAX;

impl GlobalIndex {
    /// Returns the slot of `atom`'s binding.
    pub fn get(&self, atom: Atom) -> Option<u32> {
        if atom.is_symbol() {
            return self
                .symbols
                .iter()
                .find(|&&(a, _)| a == atom)
                .map(|&(_, slot)| slot);
        }
        let slot = *self.slots.get(atom.as_u32() as usize)?;
        (slot != NO_SLOT).then_some(slot)
    }

    /// Returns `true` when `atom` has a binding.
    pub fn contains(&self, atom: Atom) -> bool {
        self.get(atom).is_some()
    }

    /// Gives `atom` the binding in `slot`.
    pub fn insert(&mut self, atom: Atom, slot: u32) {
        if atom.is_symbol() {
            if let Some(entry) = self.symbols.iter_mut().find(|(a, _)| *a == atom) {
                entry.1 = slot;
            } else {
                self.symbols.push((atom, slot));
            }
            return;
        }
        let index = atom.as_u32() as usize;
        if self.slots.len() <= index {
            self.slots.resize(index + 1, NO_SLOT);
        }
        self.slots[index] = slot;
    }

    /// Removes the binding of `atom` and returns its slot.
    pub fn remove(&mut self, atom: Atom) -> Option<u32> {
        if atom.is_symbol() {
            let pos = self.symbols.iter().position(|&(a, _)| a == atom)?;
            return Some(self.symbols.swap_remove(pos).1);
        }
        let entry = self.slots.get_mut(atom.as_u32() as usize)?;
        let slot = *entry;
        *entry = NO_SLOT;
        (slot != NO_SLOT).then_some(slot)
    }

    /// Iterates over the slots of all bindings.
    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut u32> {
        let slots = self.slots.iter_mut().filter(|slot| **slot != NO_SLOT);
        let symbols = self.symbols.iter_mut().map(|(_, slot)| slot);
        slots.chain(symbols)
    }

    /// Drops every binding.
    pub fn clear(&mut self) {
        self.slots.clear();
        self.symbols.clear();
    }

    /// Gives back unused room.
    pub fn shrink_to_fit(&mut self) {
        self.slots.shrink_to_fit();
        self.symbols.shrink_to_fit();
    }
}

#[derive(Clone, Default)]
pub(crate) struct GlobalCache {
    // Names that a live module export hides. Their value comes from the namespace each time, so
    // no instruction may keep a slot for them.
    shadowed: FxHashSet<Atom>,
    // Emptied slots that instructions still hold, by name. The next binding of the name has to
    // take its old slot, or deleting and declaring it in a loop would grow the table.
    vacated: FxHashMap<Atom, u32>,
    free: Vec<u32>,
    by_name: bool,
}

impl Vm {
    /// Creates or updates a global binding.
    pub fn declare_global(&mut self, atom: Atom, value: Value, defined: bool) {
        if self.is_hidden_global_atom(atom) && self.hidden_globals_allowed() {
            self.hidden_globals.insert(atom, value);
            return;
        }
        self.declare_ordinary_global(atom, value, defined);
    }

    /// Writes only to page-visible bindings so property sync and data scripts cannot touch
    /// `hidden_globals` even when a builtin frame sits on the call stack.
    pub(crate) fn declare_ordinary_global(&mut self, atom: Atom, value: Value, defined: bool) {
        let fresh = GlobalBinding::new(atom, value, defined);
        if let Some(slot) = self.global_index.get(atom) {
            let binding = &mut self.globals[slot as usize];
            binding.value = fresh.value;
            binding.defined = defined;
            return;
        }
        let cache = &mut self.global_cache;
        let slot = if let Some(slot) = cache.vacated.remove(&atom) {
            self.globals[slot as usize] = GlobalBinding {
                held: true,
                ..fresh
            };
            slot
        } else if let Some(slot) = cache.free.pop() {
            self.globals[slot as usize] = fresh;
            slot
        } else {
            self.globals.push(fresh);
            self.globals.len() as u32 - 1
        };
        self.global_index.insert(atom, slot);
    }

    /// Reads only page-visible bindings so page lookups and declarations never observe
    /// engine-internal entries stored in `hidden_globals`.
    pub(crate) fn ordinary_global_binding(&self, atom: Atom) -> Option<GlobalBinding> {
        let slot = self.global_index.get(atom)?;
        self.globals.get(slot as usize).copied()
    }

    /// Reads only `hidden_globals` so page variables of the same name cannot spoof or
    /// shadow engine-internal values.
    pub(crate) fn hidden_global(&self, atom: Atom) -> Option<Value> {
        self.hidden_globals.get(&atom).copied()
    }

    /// Resolves a hidden global by name without interning a new atom when absent.
    /// Keeps engine lookups read-only and isolated from page globals of the same name.
    pub(crate) fn hidden_global_named(&self, name: &str) -> Option<Value> {
        let atom = self.atoms.lookup(name)?;
        self.hidden_global(atom)
    }

    /// Reports whether a bytecode global access resolves against `hidden_globals`.
    /// `\0ks` is invalid in JS syntax and compiler-only; `__ks` is hidden only in engine code.
    pub(crate) fn uses_hidden_global(&self, atom: Atom) -> bool {
        self.atoms.resolve(atom).is_some_and(|name| {
            name.starts_with("\0ks") || (name.starts_with("__ks") && self.hidden_globals_allowed())
        })
    }

    /// Removes the binding of `atom`. Other bindings stay where they are, because the code
    /// that has resolved their names would read the wrong ones.
    pub fn remove_binding(&mut self, atom: Atom) {
        let Some(slot) = self.global_index.remove(atom) else {
            return;
        };
        let binding = &mut self.globals[slot as usize];
        let held = binding.held;
        *binding = GlobalBinding {
            held,
            ..GlobalBinding::new(atom, Value::EMPTY, false)
        };
        let cache = &mut self.global_cache;
        if held {
            cache.vacated.insert(atom, slot);
        } else if !cache.by_name {
            cache.free.push(slot);
        }
    }

    /// Removes a temporary bootstrap global binding.
    pub(crate) fn remove_global(&mut self, atom: Atom) {
        if self.hidden_globals_allowed() {
            self.hidden_globals.remove(&atom);
        }
        self.remove_binding(atom);
    }

    /// Reads the binding in `slot`, or `EMPTY` when the name has to be looked up: it may be
    /// uninitialized, deleted, shadowed, or a getter by now.
    #[inline(always)]
    pub(super) fn global_at(&self, slot: u16) -> Value {
        self.globals
            .get(usize::from(slot))
            .map_or(Value::EMPTY, |binding| binding.value)
    }

    /// Writes the binding in `slot` and its property, or returns false when the assignment has
    /// to go the general way, which also initializes a binding.
    #[inline(always)]
    pub(super) fn set_global_at(&mut self, slot: u16, value: Value) -> bool {
        let Some(binding) = self.globals.get_mut(usize::from(slot)) else {
            return false;
        };
        if binding.value.is_empty() {
            return false;
        }
        if binding.place != BARE {
            return self.set_global_property_at(slot, value);
        }
        binding.value = value;
        true
    }

    #[inline(always)]
    fn set_global_property_at(&mut self, slot: u16, value: Value) -> bool {
        set_global_property_at_dispatch(self, slot, value)
    }

    /// Looks up where writes to the binding in `slot` go, and returns whether that is known.
    /// `bare` tells that they go to the binding alone.
    pub(super) fn locate_global(&mut self, slot: u16, bare: bool) -> bool {
        let Some(atom) = self.globals.get(usize::from(slot)).map(|b| b.atom) else {
            return false;
        };
        let place = if bare {
            Some(BARE)
        } else {
            self.global_property_place(atom)
        };
        self.globals[usize::from(slot)].place = place.unwrap_or(UNKNOWN);
        place.is_some()
    }

    fn global_property_place(&self, atom: Atom) -> Option<u16> {
        let header = self.heap.header(self.global_object?);
        if header.shape != ShapeId::DICT {
            return None;
        }
        let place = self.heap.dicts.get_raw(header.aux)?.position(atom)?;
        u16::try_from(place).ok().filter(|&place| place < UNKNOWN)
    }

    /// Forgets where writes to `atom` go. A lexical declaration can take over a name that was
    /// a property until then.
    pub(super) fn forget_place(&mut self, atom: Atom) {
        if let Some(slot) = self.global_index.get(atom) {
            self.globals[slot as usize].place = UNKNOWN;
        }
    }

    /// Returns the slot that an instruction can keep for `atom`. A binding that is missing or
    /// uninitialized has none yet.
    pub(super) fn slot_to_hold(&self, atom: Atom) -> Option<u16> {
        let cache = &self.global_cache;
        if cache.by_name || cache.shadowed.contains(&atom) || self.uses_hidden_global(atom) {
            return None;
        }
        let slot = u16::try_from(self.global_index.get(atom)?).ok()?;
        (!self.global_at(slot).is_empty()).then_some(slot)
    }

    /// Reports whether global accesses are currently resolved by name instead of quickened slots.
    /// Used by tests verifying top-level enforcement and idempotent switching.
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn globals_by_name(&self) -> bool {
        self.global_cache.by_name
    }

    /// Returns true if an outer Rust `run_frames` loop holds a live `pc` for `chunk`.
    /// Skipping quickening avoids invalidating that outer `pc` across re-entrant execution.
    fn chunk_suspended_in_outer_loop(&self, chunk: crate::value::ChunkId) -> bool {
        const BOUNDARY: u16 =
            FRAME_IS_ENTRY | FRAME_IS_INVOKE | FRAME_IS_GENERATOR | FRAME_IS_ASYNC;
        let mut in_outer_loop = false;
        for frame in self.frames.iter().rev() {
            if in_outer_loop && frame.chunk() == chunk {
                return true;
            }
            if frame.has_flag(BOUNDARY) {
                in_outer_loop = true;
            }
        }
        false
    }

    /// Quickens the running instruction at `pc` to `slot`; returns true if `body` was borrowed.
    /// Callers re-enter through `Resume::top` on `true` so `pc` is re-derived after the write.
    pub(super) fn hold_global(&mut self, pc: u32, op: Opcode, reg: u8, slot: u16) -> bool {
        let Some(chunk) = self.frames.last().map(|frame| frame.chunk()) else {
            return false;
        };
        if self.chunk_suspended_in_outer_loop(chunk) {
            return false;
        }
        let Some(body) = self
            .chunks
            .get_mut(chunk)
            .and_then(|entry| entry.as_verified_mut())
        else {
            return false;
        };
        let Some(binding) = self.globals.get_mut(usize::from(slot)) else {
            return false;
        };
        if body.hold_global_word(pc as usize, op, reg, slot) {
            binding.held = true;
        }
        true
    }

    /// Makes every access to `atom` look the name up, now that something other than its
    /// binding can answer. The binding itself moves to a slot that no instruction holds.
    pub(crate) fn shadow_global(&mut self, atom: Atom) {
        if !self.global_cache.shadowed.insert(atom) {
            return;
        }
        let Some(slot) = self.global_index.get(atom) else {
            return;
        };
        let GlobalBinding {
            value,
            defined,
            held: true,
            ..
        } = self.globals[slot as usize]
        else {
            return;
        };
        self.remove_binding(atom);
        self.global_cache.vacated.remove(&atom);
        self.declare_ordinary_global(atom, value, defined);
    }

    /// Switches global lookups to name resolution for embedders that swap realm tables.
    /// Panics if called for the first time while JS frames are active or suspended.
    pub fn resolve_globals_by_name(&mut self) {
        if self.global_cache.by_name {
            return;
        }
        assert!(
            self.frames.is_empty() && self.suspended_exec_depth == 0,
            "resolve_globals_by_name requires no active or suspended JS frames",
        );
        self.global_cache.by_name = true;
        self.global_cache.free.clear();
        self.global_cache.vacated.clear();
        for body in self.chunks.verified_mut() {
            body.name_globals(&self.globals);
        }
        for binding in &mut self.globals {
            binding.held = false;
        }
    }

    /// Rewrites a chunk that came back from the store while globals are looked up by name.
    pub(super) fn name_restored_globals(&mut self, chunk: crate::value::ChunkId) {
        if !self.global_cache.by_name {
            return;
        }
        if let Some(body) = self
            .chunks
            .get_mut(chunk)
            .and_then(|entry| entry.as_verified_mut())
        {
            body.name_globals(&self.globals);
        }
    }
}

crate::vm::slot::slot_dispatch!(
    fn set_global_property_at_dispatch -> (
        set_global_property_at_slot,
        set_global_property_at_slow,
        set_global_property_at_body
    )(
        vm: &mut Vm,
        slot: u16,
        value: Value,
    ) -> bool
);

#[inline(always)]
fn set_global_property_at_body(vm: &mut Vm, slot: u16, value: Value) -> bool {
    let Some(global) = vm.global_object else {
        return false;
    };
    let header = vm.heap.header(global);
    // Objects that inherit from the global object may have cached its properties, and only
    // the general way tells them about a write.
    let plain = header.kind == ObjectKind::Ordinary && header.flags & FLAG_IS_PROTO == 0;
    if !plain || header.shape != ShapeId::DICT {
        return false;
    }
    let Some(binding) = vm.globals.get_mut(usize::from(slot)) else {
        return false;
    };
    let place = usize::from(binding.place);
    let dicts = &mut vm.heap.dicts;
    let dict = dicts.get_raw_mut_storing_at(header.aux, place, value);
    if !dict.is_some_and(|mut dict| dict.overwrite_at(place, binding.atom, value)) {
        return false;
    }
    binding.value = value;
    true
}

#[cfg(test)]
#[path = "global_sync_tests.rs"]
mod sync_tests;

#[cfg(test)]
mod tests {
    use crate::Engine;
    use crate::counters::{Event, total};
    use crate::error::JsError;
    use crate::host::{HostHandle, HostHooks};
    use crate::realm::Realm;
    use crate::value::Value;
    use crate::vm::Vm;

    fn eval(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    fn run(engine: &mut Engine, source: &str) -> String {
        engine
            .eval_script(source)
            .unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    /// Runs a script that reads one global itself, and returns how many accesses had to look
    /// their name up.
    fn misses(engine: &mut Engine, source: &str, expected: &str) -> u32 {
        let before = total(Event::GlobalMiss);
        assert_eq!(run(engine, source), expected, "{source}");
        total(Event::GlobalMiss) - before
    }

    const COUNT_UP: &str = "var a = 1; let b = 2; c = 3; \
        function up() { for (let i = 0; i < 50; i++) { a = a + 1; b = b + 1; c += 1 } \
            return a + b + c } up()";

    #[test]
    fn a_resolved_access_needs_no_lookup() {
        let mut engine = Engine::new().expect("engine");
        assert_eq!(run(&mut engine, COUNT_UP), "156");
        assert_eq!(misses(&mut engine, "up()", "306"), 1);
        let properties = "[globalThis.a, typeof globalThis.b, globalThis.c].join()";
        assert_eq!(run(&mut engine, properties), "101,undefined,103");
    }

    #[test]
    fn an_eval_scope_costs_only_the_names_it_declares() {
        let mut engine = Engine::new().expect("engine");
        run(&mut engine, COUNT_UP);
        assert_eq!(run(&mut engine, "(0, eval)('let other = 1; other')"), "1");
        assert_eq!(misses(&mut engine, "up()", "306"), 1);
        let shadow = "(0, eval)('let a = 5; for (let i = 0; i < 3; i++) a += i; a')";
        assert_eq!(run(&mut engine, shadow), "8");
        assert_eq!(
            run(&mut engine, "[a, up(), globalThis.a].join()"),
            "101,456,151"
        );
    }

    #[test]
    fn a_resolved_write_respects_what_became_of_the_property() {
        for (source, expected) in [
            (
                "var n = 1; const set = (v) => { n = v }; set(2); set(3); \
                 Object.defineProperty(globalThis, 'n', { writable: false }); set(4); \
                 const strict = (v) => { 'use strict'; n = v }; let error; \
                 try { strict(5) } catch (e) { error = e.name } [n, globalThis.n, error].join()",
                "3,3,TypeError",
            ),
            (
                "var n = 1; const set = (v) => { n = v }; set(2); set(3); \
                 Object.freeze(globalThis); set(4); [n, globalThis.n].join()",
                "3,3",
            ),
            (
                "globalThis.s = 1; const set = (v) => { s = v }; set(2); set(3); const log = []; \
                 Object.defineProperty(globalThis, 's', \
                    { get: () => 'got', set: (v) => { log.push(v) } }); \
                 set(4); set(5); [log.join('+'), s].join()",
                "4+5,got",
            ),
            (
                "for (let i = 0; i < 200; i++) globalThis['p' + i] = i; globalThis.moved = 1; \
                 const set = (v) => { moved = v }; set(2); set(3); \
                 for (let i = 0; i < 200; i++) delete globalThis['p' + i]; \
                 set(4); [moved, globalThis.moved].join()",
                "4,4",
            ),
            (
                "var n = 1; const set = (v) => { n = v }; set(2); set(3); \
                 const heir = Object.create(globalThis); const read = () => heir.n; \
                 read(); read(); set(4); [read(), n].join()",
                "4,4",
            ),
            (
                "const set = (v) => { 'use strict'; u = v }; const log = []; \
                 const attempt = (v) => { try { set(v); log.push(globalThis.u) } \
                    catch (e) { log.push(e.name) } }; \
                 attempt(1); globalThis.u = 1; attempt(2); attempt(3); \
                 delete globalThis.u; attempt(4); log.join()",
                "ReferenceError,2,3,ReferenceError",
            ),
        ] {
            assert_eq!(eval(source), expected, "{source}");
        }
    }

    #[test]
    fn a_lexical_declaration_takes_a_name_from_the_global_object() {
        let mut engine = Engine::new().expect("engine");
        let setup = "globalThis.y = 1; function set(v) { y = v } function get() { return y } \
            set(2); set(3); get()";
        assert_eq!(run(&mut engine, setup), "3");
        let takeover = "let y = 10; set(11); [get(), y, globalThis.y].join()";
        assert_eq!(run(&mut engine, takeover), "11,11,3");
        assert_eq!(misses(&mut engine, "set(12)", "undefined"), 1);
        assert_eq!(run(&mut engine, "[get(), globalThis.y].join()"), "12,3");
    }

    #[test]
    fn deleted_names_do_not_grow_the_table() {
        let mut engine = Engine::new().expect("engine");
        run(&mut engine, "function use() { return x } 0");
        let cycle = "for (let i = 0; i < 9; i++) { globalThis.x = i; use(); delete globalThis.x; \
            globalThis['u' + i] = i; delete globalThis['u' + i] } typeof x";
        assert_eq!(run(&mut engine, cycle), "undefined");
        let size = engine.realm().vm.globals.len();
        assert_eq!(run(&mut engine, cycle), "undefined");
        assert_eq!(engine.realm().vm.globals.len(), size);
    }

    #[test]
    fn code_can_go_back_to_names_when_the_table_is_exchanged() {
        let mut engine = Engine::new().expect("engine");
        let setup = "var a = 1; let b = 2; \
            function set(v) { a = v; b = v + 1; return a + b } set(1); set(2)";
        assert_eq!(run(&mut engine, setup), "5");
        let vm = &mut engine.realm_mut().vm;
        vm.resolve_globals_by_name();
        vm.globals.reverse();
        let last = vm.globals.len() as u32 - 1;
        for slot in vm.global_index.values_mut() {
            *slot = last - *slot;
        }
        assert_eq!(run(&mut engine, "[set(3), a, b, set(4)].join()"), "7,3,4,9");
        assert_eq!(run(&mut engine, "[a, b, globalThis.a].join()"), "4,5,4");
    }

    #[test]
    fn remembered_globals_follow_writes_deletions_and_moves() {
        let source = "globalThis.a = 1; globalThis.b = 2; globalThis.c = 3; \
            const seen = []; \
            function read(f) { try { seen.push(f()) } catch (e) { seen.push(e.name) } } \
            const all = [() => a, () => b, () => c]; \
            all.forEach(read); all.forEach(read); \
            a = 4; b++; all.forEach(read); \
            delete globalThis.a; all.forEach(read); \
            globalThis.a = 5; all.forEach(read); seen.join()";
        let expected = "1,2,3,1,2,3,4,3,3,ReferenceError,3,3,5,3,3";
        assert_eq!(eval(source), expected);
    }

    #[test]
    fn remembered_globals_keep_the_temporal_dead_zone() {
        let source = "const seen = []; const read = () => late; \
            for (let i = 0; i < 2; i++) \
                try { read() } catch (e) { seen.push(e.name) } \
            let late = 7; seen.push(read(), read()); seen.join()";
        assert_eq!(eval(source), "ReferenceError,ReferenceError,7,7");
    }

    #[test]
    fn remembered_globals_yield_to_scopes_that_eval_adds() {
        let direct = "var x = 'global'; const read = () => x; read(); read(); \
            function local() { eval(\"var x = 'local'\"); return x } \
            [read(), local(), read(), typeof x].join()";
        assert_eq!(eval(direct), "global,local,global,string");
        let nested = "var x = 1; const read = () => x; read(); read(); \
            var pair = (0, eval)(\"let x = 2; [(0, eval)('let x = 3; x += 1; x'), x]\"); \
            [pair[0], pair[1], x, read()].join()";
        assert_eq!(eval(nested), "4,2,1,1");
    }

    #[test]
    fn names_sharing_a_cache_entry_do_not_mix() {
        let source = "for (let i = 0; i < 600; i++) globalThis['g' + i] = i; \
            const read = new Function('return ' + \
                Array.from({ length: 600 }, (_, i) => 'g' + i).join('+')); \
            [read(), read()].join()";
        assert_eq!(eval(source), "179700,179700");
    }

    #[test]
    fn a_name_follows_a_redefinition_of_its_global_property() {
        for (source, expected) in [
            (
                "const read = () => parseInt; read(); read(); \
                 Object.defineProperty(globalThis, 'parseInt', \
                    { value: 'x', configurable: true, writable: true }); [parseInt, read()].join()",
                "x,x",
            ),
            (
                "var v = 1; const read = () => v; read(); read(); \
                 Reflect.defineProperty(globalThis, 'v', { value: 2 }); [v, read()].join()",
                "2,2",
            ),
            (
                "globalThis.n = 0; const read = () => n; read(); read(); let calls = 0; \
                 Object.defineProperties(globalThis, { n: { get: () => ++calls } }); \
                 [read(), read(), n].join()",
                "1,2,3",
            ),
            (
                "globalThis.n = 0; const read = () => n; read(); read(); \
                 globalThis.__defineGetter__('n', () => 7); const first = read(); \
                 Object.defineProperty(globalThis, 'n', { value: 8 }); [first, read()].join()",
                "7,8",
            ),
            (
                "globalThis.n = 1; const read = () => n; read(); read(); \
                 Object.defineProperty(globalThis, 'n', { writable: false }); n = 2; read()",
                "1",
            ),
            (
                "let y = 1; const read = () => y; read(); read(); \
                 Object.defineProperty(globalThis, 'y', { value: 2, configurable: true }); \
                 [read(), globalThis.y].join()",
                "1,2",
            ),
        ] {
            assert_eq!(eval(source), expected, "{source}");
        }
    }

    #[test]
    fn a_rejected_redefinition_leaves_the_name_alone() {
        let source = "Object.defineProperty(globalThis, 'fixed', { value: 1 }); \
            const read = () => fixed; read(); read(); let failed = false; \
            try { Object.defineProperty(globalThis, 'fixed', { value: 2 }) } \
            catch (e) { failed = e instanceof TypeError } [failed, read(), fixed].join()";
        assert_eq!(eval(source), "true,1,1");
    }

    #[test]
    fn declarations_in_eval_replace_or_keep_a_defined_global() {
        let state = "const d = Object.getOwnPropertyDescriptor(globalThis, 'g'); \
            [typeof g, typeof globalThis.g, d.writable, d.enumerable].join()";
        for (property, declaration, expected) in [
            ("value: 1", "function g() {}", "function,function,true,true"),
            (
                "get: () => 7",
                "function g() {}",
                "function,function,true,true",
            ),
            ("value: 1", "var g", "number,number,false,false"),
            ("value: 1", "var g = 'x'", "number,number,false,false"),
            ("get: () => 7", "var g", "number,number,,false"),
        ] {
            let source = format!(
                "Object.defineProperty(globalThis, 'g', {{ configurable: true, {property} }}); \
                 (0, eval)(\"{declaration}\"); {state}"
            );
            assert_eq!(eval(&source), expected, "{property}: {declaration}");
        }
        assert_eq!(eval("(0, eval)('var NaN'); String(NaN)"), "NaN");
    }

    #[test]
    fn chained_global_slot_elem_at_hits_misses_and_slow_paths() {
        let source = r#"
            globalThis.heap32 = new Int32Array([10, 20, 30, 40, 50]);
            function readShifted(p) { return heap32[(p + 4) >> 2]; }
            function readCut(p) { return heap32[(p + 4) >> 2] | 0; }
            function readStep(i) { return heap32[i++] + i; }
            function readAlias(localArr, i) {
                const saved = heap32;
                const v = localArr[i + 1];
                return saved[0] + v;
            }
            for (let k = 0; k < 4; k++) {
                readShifted(4); readCut(4); readStep(1); readAlias([100, 200, 300], 1);
            }
            const out = [
                readShifted(4),
                readShifted(-12),
                readCut(8),
                readStep(1),
                readAlias([100, 200, 300], 1),
            ];
            const klog = [];
            out.push(readShifted({ valueOf() { klog.push('v'); return 8; } }), klog.length);
            const plog = [];
            heap32 = new Proxy({ 2: 99 }, { get(t, k) { plog.push(String(k)); return t[k]; } });
            out.push(readShifted(4), plog.join('+'));
            heap32 = null;
            let err = '';
            try { readShifted(4); } catch (e) { err = e.name; }
            out.push(err);
            let gcalls = 0;
            const backing = new Int32Array([5, 6, 7, 8]);
            Object.defineProperty(globalThis, 'heap32', {
                configurable: true,
                get() { gcalls++; return backing; },
            });
            out.push(readShifted(4), gcalls);
            out.map(String).join(',');
        "#;
        assert_eq!(
            eval(source),
            "30,undefined,40,22,310,40,1,99,2,TypeError,7,1"
        );
    }

    #[test]
    fn quicken_paths_resume_cleanly_across_get_set_and_ext_global() {
        let mut engine = Engine::new().expect("engine");
        let setup = "var a = 1; let b = 2; c = 3; \
            function step(k) { \
                a = a + k; b = b + k; c = c + k; \
                return [a, b, c].join(); \
            } 0";
        assert_eq!(run(&mut engine, setup), "0");
        assert_eq!(run(&mut engine, "step(1)"), "2,3,4");
        assert_eq!(
            run(&mut engine, "delete globalThis.a; globalThis.a = 10"),
            "10"
        );
        assert_eq!(run(&mut engine, "step(1)"), "11,4,5");
        assert_eq!(misses(&mut engine, "step(1)", "12,5,6"), 1);
    }

    #[test]
    fn reentrant_global_access_skips_quickening_while_outer_loop_runs_same_chunk() {
        let mut engine = Engine::new().expect("engine");
        let setup = "var g1 = 10, g2 = 20; \
            function f(x) { \
                if (x === 0) { \
                    [1].forEach(f); \
                    let o = { valueOf() { return f(2); } }; \
                    return (o + g1) + g2; \
                } \
                g2 = g2 + x; \
                return g1 + g2; \
            } 0";
        assert_eq!(run(&mut engine, setup), "0");
        assert_eq!(run(&mut engine, "f(0)"), "66");
        assert_eq!(run(&mut engine, "f(1)"), "34");
        assert_eq!(misses(&mut engine, "f(1)", "35"), 1);
    }

    struct ResolveHost;

    impl HostHooks<Vm> for ResolveHost {
        fn host_call(
            &mut self,
            vm: &mut Vm,
            _h: HostHandle,
            _this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            vm.resolve_globals_by_name();
            Ok(Value::from_i32(100))
        }
    }

    #[test]
    fn host_resolve_globals_by_name_requires_idle_vm_and_is_idempotent() {
        let mut realm = Realm::new().expect("realm");
        let callable = realm.vm.alloc_host_object(HostHandle::new(1), true);
        let atom = realm.vm.intern("flip");
        realm.vm.declare_global(atom, callable, true);
        let mut host = ResolveHost;

        let nested = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            realm.vm.eval_source(
                "var x = 1; ({ valueOf() { return flip(); } }) + 0",
                &mut host,
            )
        }));
        assert!(nested.is_err());
        assert!(!realm.vm.globals_by_name());
        assert!(realm.vm.frames.is_empty());

        let direct = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            realm.vm.eval_source("flip()", &mut host)
        }));
        assert!(direct.is_err());
        assert!(!realm.vm.globals_by_name());
        assert!(realm.vm.frames.is_empty());

        let suspended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            realm
                .vm
                .with_suspended_exec_state(|vm| vm.resolve_globals_by_name())
        }));
        assert!(suspended.is_err());
        assert_eq!(realm.vm.suspended_exec_depth, 0);
        assert!(!realm.vm.globals_by_name());

        realm.vm.resolve_globals_by_name();
        assert!(realm.vm.globals_by_name());

        let source = "var x = 1, y = 2; \
            function f(go) { \
                x = x + 1; \
                let r = go ? ({ valueOf() { return flip(); } }) + 0 : 0; \
                y = y + x; \
                return r + x + y; \
            } \
            [f(false), f(true), f(false)].join()";
        let value = realm.vm.eval_source(source, &mut host).expect("eval");
        let text = crate::vm::ops::to_string_value_with_host(&mut realm.vm, &mut host, value)
            .expect("string");
        let id = text.as_string().expect("string value");
        let result = realm.vm.heap.strings.to_rust_string_lossy(id);
        assert_eq!(result, "6,110,15");
    }

    #[test]
    fn page_declarations_do_not_overwrite_hidden_globals() {
        let mut engine = Engine::new().expect("engine");
        let atom = engine.realm_mut().vm.intern("__ks_slot_get");
        let hidden = Value::from_i32(7);
        engine.realm_mut().vm.declare_hidden(atom, hidden);
        assert!(!engine.realm().vm.installing_builtins);
        assert_eq!(
            run(&mut engine, "let __ks_slot_get = 42; __ks_slot_get"),
            "42"
        );
        assert_eq!(engine.realm().vm.hidden_global(atom), Some(hidden));
    }
}
