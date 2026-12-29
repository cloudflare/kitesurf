#[optimize(size)]
fn atom_at(vm: &mut Vm, index: u16) -> Result<Atom, JsError> {
#[optimize(size)]
    let known = resolved
        .then(|| {
            vm.globals
                .get(usize::from(index))
                .map(|binding| binding.atom)
        })
        .flatten();
    let atom = match known {
        Some(atom) => Ok(atom),
        None => atom_at(vm, index),
#[optimize(size)]
#[optimize(size)]
    let bare = direct_eval::is_lexical_global(vm, atom) || vm.is_module_slot_atom(atom);
