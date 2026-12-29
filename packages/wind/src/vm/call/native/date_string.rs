    if shortcut == Shortcut::JSON_STRINGIFY {
        return crate::builtins::json::json_stringify_shortcut(vm, argc, first, second);
    }
/// The magic of a stateless native getter that reads only its receiver's header or payload.
pub(crate) fn native_getter_magic(vm: &Vm, callee: ObjectId) -> Option<u16> {
        Some(Shortcut::DV_BYTE_LENGTH) => Some(crate::vm::ic::NATIVE_DV_BYTE_LENGTH),
        Some(Shortcut::AB_BYTE_LENGTH) => Some(crate::vm::ic::NATIVE_AB_BYTE_LENGTH),
        Some(Shortcut::MAP_SIZE) => Some(crate::vm::ic::NATIVE_MAP_SIZE),
        Some(Shortcut::SET_SIZE) => Some(crate::vm::ic::NATIVE_SET_SIZE),
        _ => None,
/// Runs a cached stateless native getter by the magic recorded with it.
pub(crate) fn run_fast_getter(vm: &Vm, magic: u16, id: ObjectId) -> Value {
    match magic {
        crate::vm::ic::NATIVE_DV_BYTE_LENGTH => super::data_view::dv_byte_length_id(vm, id),
        crate::vm::ic::NATIVE_AB_BYTE_LENGTH => super::data_view::ab_byte_length_id(vm, id),
        crate::vm::ic::NATIVE_MAP_SIZE => map_size_id(vm, id),
        crate::vm::ic::NATIVE_SET_SIZE => set_size_id(vm, id),
