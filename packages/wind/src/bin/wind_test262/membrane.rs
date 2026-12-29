    GlobalBinding, GlobalIndex, NativeFnPtr, Vm, define_own_property, get_own_property_desc,
    own_property_keys,
pub(crate) struct RealmState { pub(crate) intrinsics: Intrinsics, globals: Vec<GlobalBinding>, global_index: GlobalIndex, pub(crate) global_object: Option<ObjectId>, pub(crate) hidden_globals: FxHashMap<Atom, Value> }
    pub(crate) fn declare(&mut self, atom: Atom, value: Value) { if let Some(slot) = self.global_index.get(atom) { let b = &mut self.globals[slot as usize]; b.value = value; b.defined = true; return; } self.globals.push(GlobalBinding::new(atom, value, true)); self.global_index.insert(atom, (self.globals.len() - 1) as u32); }
