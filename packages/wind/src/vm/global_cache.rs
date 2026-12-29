use smallvec::SmallVec;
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

        if let Some(slot) = self.global_index.get(atom) {
    /// `\0ks_` is invalid in JS syntax and compiler-only; `__ks` is hidden only in engine code.
        let Some(name) = self.atoms.resolve(atom) else {
            return false;
        };
        name.starts_with("\0ks_") || (name.starts_with("__ks") && self.hidden_globals_allowed())
        let Some(slot) = self.global_index.remove(atom) else {
        if let Some(slot) = self.global_index.get(atom) {
        let slot = u16::try_from(self.global_index.get(atom)?).ok()?;
        let Some(slot) = self.global_index.get(atom) else {
        self.declare_global(atom, value, defined);

    /// Rewrites a chunk that came back from the store while globals are looked up by name.
    pub(super) fn name_restored_globals(&mut self, chunk: crate::value::ChunkId) {
        if !self.global_cache.by_name {
            return;
        }
        if let Some(body) = self
            .chunks
            .get_mut(chunk)
        {
        }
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
    fn resolve_realm() -> (Realm, ResolveHost) {
        (realm, ResolveHost)
    }
    #[test]
    fn host_resolve_globals_by_name_requires_idle_vm_and_is_idempotent() {
        let (mut nested_realm, mut nested_host) = resolve_realm();
            nested_realm.vm.eval_source(
                &mut nested_host,
        assert!(nested_realm.vm.is_poisoned());
        assert_eq!(nested_realm.vm.suspended_exec_depth, 0);
        assert!(!nested_realm.vm.globals_by_name());
        assert!(nested_realm.vm.frames.is_empty());
        let (mut direct_realm, mut direct_host) = resolve_realm();
            direct_realm.vm.eval_source("flip()", &mut direct_host)
        assert!(direct_realm.vm.is_poisoned());
        assert_eq!(direct_realm.vm.suspended_exec_depth, 0);
        assert!(!direct_realm.vm.globals_by_name());
        assert!(direct_realm.vm.frames.is_empty());
        let (mut suspended_realm, suspended_host) = resolve_realm();
            suspended_realm
        assert_eq!(suspended_realm.vm.suspended_exec_depth, 0);
        assert!(!suspended_realm.vm.globals_by_name());
        // Suspended-state unwinding restores the VM without a run guard, so it stays usable.
        let mut realm = suspended_realm;
        let mut host = suspended_host;
