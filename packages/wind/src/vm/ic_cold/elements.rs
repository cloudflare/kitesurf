use crate::error::JsError;
use crate::vm::dispatch_cold::bool_value;
use crate::vm::prop_policy::{computes_properties, is_global};
        return crate::vm::keyed::read_symbol(vm, id, symbol);
    let Some(id) = object.as_object().filter(|&id| !is_global(vm, id)) else {
        return crate::vm::keyed::write_symbol(vm, id, symbol, value);
    let strict = is_strict_frame(vm);
    if crate::vm::ext::is_global_object(vm, target) {
                    crate::vm::ext::sync_global_write(vm, atom, value);
        _ => computes_properties(header) || is_global(vm, id),
