// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Remembers where global bindings live, so a repeated read costs neither a hash lookup nor
//! a walk over the call stack.

use crate::atom::Atom;
use crate::value::{ChunkId, Value};

use super::Vm;

const CACHED_NAMES: usize = 256;

/// A slot is only a guess, checked against the atom stored there on every read. Bindings can
/// therefore move or disappear without telling this cache.
#[derive(Clone)]
pub(crate) struct GlobalCache {
    slots: Box<[u32; CACHED_NAMES]>,
    // Eval can add scopes between a function and the globals. Until one exists, no frame has
    // to be searched, which matters most when recursion is deep.
    pub(super) eval_scopes: bool,
}

impl Default for GlobalCache {
    fn default() -> Self {
        Self {
            slots: Box::new([u32::MAX; CACHED_NAMES]),
            eval_scopes: false,
        }
    }
}

impl Vm {
    /// Returns a global whose place is remembered, or `None` when the full lookup has to run.
    /// A binding still in its temporal dead zone is not defined, so it takes the full lookup.
    #[inline(always)]
    pub(super) fn cached_global(&self, chunk: ChunkId, atom_index: u16) -> Option<Value> {
        let body = self.chunks.get(chunk)?.as_resident()?;
        let atom = *body.atoms.get(usize::from(atom_index))?;
        if self.global_cache.eval_scopes {
            return None;
        }
        let slot = self.global_cache.slots[atom.0 as usize % CACHED_NAMES];
        let binding = self.globals.get(slot as usize)?;
        (binding.atom == atom && binding.defined).then_some(binding.value)
    }

    pub(super) fn remember_global(&mut self, atom: Atom) {
        if let Some(&slot) = self.global_index.get(&atom) {
            self.global_cache.slots[atom.0 as usize % CACHED_NAMES] = slot;
        }
    }

    /// Drops every remembered slot. A name that becomes a live module export must be read
    /// through its namespace, even if a binding with that name was read before.
    pub(crate) fn forget_globals(&mut self) {
        self.global_cache.slots.fill(u32::MAX);
    }
}

#[cfg(test)]
mod tests {
    fn eval(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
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
}
