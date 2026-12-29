use super::{atom_index, convert_to_dict, element_flags, is_proxy_object, own_descriptor_atom};
    let header = super::super::observe_closure_meta(vm, id, vm.heap.header(id), atom)?;
