// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Interner atom reclamation for an idle VM.

use super::Vm;
use crate::atom::Atom;

#[optimize(size)]
fn mark(live: &mut [bool], atom: Atom) {
    // A private text atom encodes its backing string atom's index in the symbol id,
    // so the chunk and heap scans never see the string atom itself.
    let raw = if atom.is_string() {
        Some(atom)
    } else {
        super::call_cold::private_raw_atom(atom)
    };
    if let Some(raw) = raw
        && let Some(slot) = live.get_mut(raw.0 as usize)
    {
        *slot = true;
    }
}

impl Vm {
    /// Pins the atoms present at bootstrap so later reclaims keep them.
    #[optimize(size)]
    pub fn pin_bootstrap_atoms(&mut self) {
        self.pinned_atoms_end = self.atoms.len();
        self.atoms_watermark = self.atoms.live_len();
    }

    /// Reclaims unreferenced atoms once no frame runs and growth reaches `min_growth`.
    #[optimize(size)]
    pub fn reclaim_atoms(&mut self, min_growth: usize) -> usize {
        if !self.frames.is_empty() {
            return 0;
        }
        let live_len = self.atoms.live_len();
        if live_len < self.atoms_watermark.saturating_add(min_growth) {
            return 0;
        }
        self.proto_cache.clear();
        self.name_lists.clear_root_shape_cache();
        self.heap.key_strings.clear();
        self.heap.shapes.clear_pending_computed();
        let mut live = vec![false; self.atoms.len()];
        let pinned = self.pinned_atoms_end.min(live.len());
        for slot in &mut live[..pinned] {
            *slot = true;
        }
        for name in 0..Atom::KNOWN_COUNT {
            mark(&mut live, Atom(name));
        }
        if let Some(atom) = self.heap.regexp_lookups.last_index {
            mark(&mut live, atom);
        }
        for binding in &self.globals {
            mark(&mut live, binding.atom);
        }
        for (&key, &(ns_atom, prop_atom)) in &self.live_globals {
            mark(&mut live, key);
            mark(&mut live, ns_atom);
            mark(&mut live, prop_atom);
        }
        for &atom in self.hidden_globals.keys() {
            mark(&mut live, atom);
        }
        for native in &self.natives {
            mark(&mut live, native.name);
        }
        self.heap.shapes.for_each_atom(|atom| mark(&mut live, atom));
        for (_, dict) in self.heap.dicts.iter_live() {
            for entry in dict.iter() {
                mark(&mut live, entry.atom);
            }
        }
        self.chunks.visit_atoms(|atom| mark(&mut live, atom));
        self.gale_atoms(&mut |atom| mark(&mut live, atom));
        self.lazy_store
            .visit_atoms(&mut |atom| mark(&mut live, atom));
        let freed = self.atoms.reclaim(&live);
        if freed > 0 {
            self.heap.strings.forget_keys();
        }
        if freed == 0 && (min_growth == 0 || live_len != self.atoms_watermark) {
            self.atoms.note_reclaim_pass();
        }
        self.atoms_watermark = self.atoms.live_len();
        freed
    }
}

#[cfg(test)]
mod tests {
    use crate::{Engine, atom::Atom, value::SymbolId};

    fn eval(engine: &mut Engine, source: &str) -> String {
        engine
            .eval_script(source)
            .unwrap_or_else(|error| error.to_string())
    }

    #[test]
    fn reclaim_atoms_keeps_private_class_hidden_field_atom() {
        let mut engine = Engine::new().expect("engine");
        let setup = "class N { #e; constructor(e) { this.#e = e } static read(o) { return o.#e } } \
                     globalThis.N = N; typeof N";
        assert_eq!(eval(&mut engine, setup), "function");
        assert!(engine.realm_mut().vm.reclaim_atoms(0) > 0);
        assert_eq!(eval(&mut engine, "N.read(new N(7))"), "7");
    }

    #[test]
    fn reclaim_atoms_keeps_private_method_hidden_atom() {
        let mut engine = Engine::new().expect("engine");
        let setup = "class M { #m() { return 3 } static read(o) { return o.#m() } } \
                     globalThis.M = M; typeof M";
        assert_eq!(eval(&mut engine, setup), "function");
        assert!(engine.realm_mut().vm.reclaim_atoms(0) > 0);
        assert_eq!(eval(&mut engine, "M.read(new M())"), "3");
    }

    #[test]
    fn mark_keeps_private_text_raw_atom_but_not_runtime_key() {
        let mut live = vec![false; 5];
        let symbol_bit = super::super::call_cold::PRIVATE_SYMBOL_BIT;
        let key_bit = super::super::call_cold::PRIVATE_KEY_BIT;
        let text = Atom::from_symbol(SymbolId(2 | symbol_bit));
        super::mark(&mut live, text);
        assert!(live[2]);
        let key = Atom::from_symbol(SymbolId(3 | symbol_bit | key_bit));
        super::mark(&mut live, key);
        assert!(!live[3]);
        super::mark(&mut live, Atom(4));
        assert!(live[4]);
    }

    #[test]
    fn reclaim_atoms_keeps_hidden_generator_slot_atoms() {
        let mut engine = Engine::new().expect("engine");
        let setup = "var it = Iterator.from([1, 2]).map(function(x) { return x; }); \
                     async function* g() { yield 3; } var ag = g(); var agValue; \
                     ag.next().then(function(r) { agValue = r.value; }); \
                     async function* h() { yield* [4]; } var ah = h(); var ahValue; \
                     ah.next().then(function(r) { ahValue = r.value; }); 'ok'";
        assert_eq!(eval(&mut engine, setup), "ok");
        assert!(engine.realm_mut().vm.reclaim_atoms(0) > 0);
        assert_eq!(eval(&mut engine, "it.next().value"), "1");
        assert_eq!(eval(&mut engine, "agValue"), "3");
        assert_eq!(eval(&mut engine, "ahValue"), "4");
        assert_eq!(
            eval(
                &mut engine,
                "var out; ag.next().then(function(r) { out = String(r.value) + ':' + r.done; }); 'armed'"
            ),
            "armed"
        );
        assert_eq!(eval(&mut engine, "out"), "undefined:true");
        assert_eq!(
            eval(
                &mut engine,
                "var hout; ah.next().then(function(r) { hout = String(r.value) + ':' + r.done; }); 'armed'"
            ),
            "armed"
        );
        assert_eq!(eval(&mut engine, "hout"), "undefined:true");
    }

    #[test]
    fn a_string_does_not_keep_an_atom_that_was_freed() {
        let mut engine = Engine::new().expect("engine");
        // Shapes keep the names of all properties that an object ever had. An object with this
        // many computed names has none, so nothing refers to the deleted name.
        let setup = "var o = {}, key = ['first', 'key'].join('_'); \
                     var alive = ['kept', 'key'].join('_'); \
                     for (let i = 0; i < 40; i++) o['many' + i] = i; \
                     o[key] = 1; delete o[key]; o[alive] = 2; typeof o[key]";
        assert_eq!(eval(&mut engine, setup), "undefined");
        let vm = &mut engine.realm_mut().vm;
        let freed = vm.atoms.intern("first_key");
        assert!(vm.reclaim_atoms(0) > 0);
        assert_eq!(vm.atoms.resolve(freed), None);
        // The names that follow take the places of the freed ones, among them that of the key.
        // A string that still trusted its old atom would now find one of them.
        let fill = "for (let i = 0; i < 500; i++) o['fill' + i] = 'wrong'; \
                    [typeof o[key], o[alive], o.hasOwnProperty(key), key in o].join()";
        assert_eq!(eval(&mut engine, fill), "undefined,2,false,false");
        assert_eq!(
            eval(&mut engine, "o[key] = 3; [o.first_key, o[key]].join()"),
            "3,3"
        );
    }

    #[test]
    fn reclaim_still_frees_unreferenced_atoms() {
        let mut engine = Engine::new().expect("engine");
        let probe = engine
            .realm_mut()
            .vm
            .atoms
            .intern("__ks_unreferenced_probe");
        assert!(engine.realm_mut().vm.atoms.resolve(probe).is_some());
        assert!(engine.realm_mut().vm.reclaim_atoms(0) > 0);
        assert!(engine.realm_mut().vm.atoms.resolve(probe).is_none());
    }
}
