        ObjectKind::Array => array_to_primitive_fast(vm, value, header),
        ObjectKind::Date if hint_number => date_to_primitive_fast(vm, value),
#[cold]
#[inline(never)]
fn array_to_primitive_fast(
    vm: &mut Vm,
    value: Value,
    header: crate::heap::ObjHeader,
) -> Option<Value> {
    if header.shape != ShapeId::DENSE_ARRAY
        || header.proto != vm.intrinsics.array_proto
        || !crate::vm::name_lists::clean_to_primitive_protos(vm)
    {
        return None;
    }
    let joined = crate::builtins::array::join::join_plain(vm, value, Value::UNDEFINED);
    (!joined.is_empty()).then_some(joined)
}

#[cold]
#[inline(never)]
fn date_to_primitive_fast(vm: &mut Vm, value: Value) -> Option<Value> {
    date_time_number_fast(vm, value).map(Value::from_number)
}

