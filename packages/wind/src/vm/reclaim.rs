// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Interner atom reclamation for an idle VM.

use alloc::vec;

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

    /// Whether a reclaim pass would run: no frame or native call runs and growth reaches
    /// `min_growth`.
    #[optimize(size)]
    pub fn atoms_need_reclaim(&self, min_growth: usize) -> bool {
        // Text growth alone justifies a pass, since dead names can be few but large.
        const TEXT_GROWTH_BYTES: usize = 4 * 1024 * 1024;
        if !self.no_call_active() {
            return false;
        }
        self.atoms.live_len() >= self.atoms_watermark.saturating_add(min_growth)
            || self.atoms.text_growth() >= TEXT_GROWTH_BYTES
    }

    /// Reclaims unreferenced atoms once no frame runs and growth reaches `min_growth`.
    #[optimize(size)]
    pub fn reclaim_atoms(&mut self, min_growth: usize) -> usize {
        if !self.atoms_need_reclaim(min_growth) {
            return 0;
        }
        let live_len = self.atoms.live_len();
        self.proto_cache.clear();
        self.name_lists.clear_root_shape_cache();
        self.name_lists.clear_missing_atoms();
        self.heap.strings.text_places.clear();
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
        for &atom in &self.module_atoms {
            mark(&mut live, atom);
        }
        for (word, bits) in self.module_slot_bits.iter().enumerate() {
            let mut bits = *bits;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                mark(&mut live, Atom((word * 64 + bit) as u32));
                bits &= bits - 1;
            }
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
    use alloc::{format, vec};
    use alloc::string::{String, ToString};

    use crate::{Engine, atom::Atom, value::SymbolId};
    use crate::value::Value;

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

    #[test]
    fn reclaim_frees_large_dead_text() {
        let mut engine = Engine::new().expect("engine");
        for i in 0..5 {
            let name = format!("{}{}", char::from(b'a' + i), "x".repeat(1024 * 1024));
            assert!(engine.realm_mut().vm.atoms.try_intern(&name).is_ok());
        }
        let vm = &mut engine.realm_mut().vm;
        assert!(vm.reclaim_atoms(65_536) > 0);
        assert_eq!(vm.reclaim_atoms(65_536), 0);
    }

    #[test]
    fn reclaim_keeps_marked_module_slot_atoms() {
        let mut engine = Engine::new().expect("engine");
        let vm = &mut engine.realm_mut().vm;
        let slot = vm.atoms.intern("__ks_unused_slot_probe");
        vm.mark_module_slot_atom(slot);
        assert!(vm.reclaim_atoms(0) > 0);
        assert!(vm.atoms.resolve(slot).is_some());
        for i in 0..500 {
            let name = vm.atoms.intern(&format!("page_name_{i}"));
            assert!(
                !vm.is_module_slot_atom(name),
                "page name {i} took a module slot"
            );
        }
    }

    #[test]
    fn missing_atom_cache_is_invalidated_by_reclaim() {
        fn run(collect_before_restore: bool) -> String {
            let mut engine = Engine::new().expect("engine");
            let script1 = r#"var o = {}, k = ["abcdefg", "hij"].join(""), r, i, j, other;
                for (i = 0; i < 1; i++) r = (k in o); r"#;
            assert_eq!(eval(&mut engine, script1), "false");
            let vm = &mut engine.realm_mut().vm;
            let live_before = vm.atoms.live_len();
            assert!(vm.reclaim_atoms(0) > 0);
            let live_after = vm.atoms.live_len();
            if collect_before_restore {
                vm.collect_garbage(&mut crate::DefaultHost);
            }
            let deficit = live_before - live_after;
            let pad = deficit - 1;
            let script2 = format!(
                r#"for (i = 0; i < {pad}; i++) ({{}})["pad" + i] = 1;
                   other = "abcdefghij"; o[other] = 1;
                   for (j = 0; j < 1; j++) r = (k in o); r"#
            );
            eval(&mut engine, &script2)
        }
        assert_eq!(run(true), "true");
        assert_eq!(run(false), "true");
    }

    struct HeldNamesHost {
        reclaimed_in_setter: usize,
        held_unused: Option<Atom>,
    }

    impl crate::host::HostHooks<crate::vm::Vm> for HeldNamesHost {
        fn host_call(
            &mut self,
            vm: &mut crate::vm::Vm,
            handle: crate::host::HostHandle,
            this: crate::value::Value,
            _args: &[crate::value::Value],
        ) -> Result<crate::value::Value, crate::error::JsError> {
            if handle.0 == 2 {
                vm.eval_source("globalThis.ksNested = 1;", self)?;
                self.reclaimed_in_setter = vm.reclaim_atoms(0);
                for i in 0..500 {
                    vm.atoms.intern(&format!("ks_fresh_{i}"));
                }
                return Ok(crate::value::Value::UNDEFINED);
            }
            let first = vm.atoms.intern("ks_held_first");
            let second = vm.atoms.intern("ks_held_second");
            self.held_unused = Some(vm.atoms.intern("ks_held_unused"));
            let trigger = vm.atoms.intern("trigger");
            crate::vm::property::set_property(vm, self, this, trigger, Value::from_i32(1), false)?;
            crate::vm::property::set_property(vm, self, this, first, Value::from_i32(7), false)?;
            crate::vm::property::set_property(vm, self, this, second, Value::from_i32(9), false)?;
            Ok(Value::UNDEFINED)
        }
    }

    #[test]
    fn reclaim_keeps_names_held_by_an_active_native_call() {
        let mut engine = Engine::new().expect("engine");
        let mut host = HeldNamesHost {
            reclaimed_in_setter: usize::MAX,
            held_unused: None,
        };
        let vm = &mut engine.realm_mut().vm;
        let setter = vm.alloc_host_object(crate::host::HostHandle::new(2), true);
        vm.root_temp(setter);
        let outer = vm.alloc_host_object(crate::host::HostHandle::new(1), true);
        vm.root_temp(outer);
        let setter_atom = vm.atoms.intern("ksSetterHook");
        vm.declare_global(setter_atom, setter, true);
        let target = vm
            .eval_source(
                "globalThis.target = {}; \
                 Object.defineProperty(target, 'trigger', { set: ksSetterHook }); target",
                &mut host,
            )
            .expect("target");
        vm.call_value(outer, target, &[], &mut host)
            .expect("outer call");
        assert_eq!(
            host.reclaimed_in_setter, 0,
            "setter reclaim must refuse while a native call holds names"
        );
        let names = vm
            .eval_source(
                "[target.ks_held_first, target.ks_held_second].join()",
                &mut host,
            )
            .expect("read target");
        let names = crate::builtins::to_text(vm, &mut host, names).expect("names text");
        assert_eq!(names, "7,9");
        let probe = vm.atoms.intern("ks_probe_after_call");
        assert!(
            vm.reclaim_atoms(0) > 0,
            "idle reclaim must still free names"
        );
        assert!(vm.atoms.resolve(probe).is_none());
        let unused = host.held_unused.expect("held unused atom");
        assert!(
            vm.atoms.resolve(unused).is_none(),
            "held name must be freed after the call"
        );
    }
}
