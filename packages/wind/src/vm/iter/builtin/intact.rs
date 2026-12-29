        return false;
    }
    if header.shape == ShapeId::DICT {
        let len = property::current_array_length(vm, id, header, Atom::LENGTH);
        return len.as_f64().is_some_and(|len| len <= f64::from(i32::MAX));
    }
    let iter_fn =
        super::super::gen_impl::hidden_global(vm, "__ks_string_iter_fn").and_then(Value::as_object);
    let iter_next = super::super::gen_impl::hidden_global(vm, "__ks_string_iter_next")
        .and_then(Value::as_object);
    creates_iterators_with(vm, Some(string_proto), iter_fn, Some(iter_proto), iter_next)
}

fn watch_opt(vm: &mut Vm, id: Option<ObjectId>, own: bool) {
    if let Some(id) = id {
        ic::watch(vm, id, own.then_some(id));
    }
    watch_opt(vm, Some(arrays), species_flags & ARRAY_CONCAT_INTACT == 0);
    watch_opt(vm, array_ctor, true);
    watch_opt(vm, Some(array_iter), false);
    let map_proto = vm.intrinsics.map_proto;
    watch_opt(vm, map_proto, true);
    watch_opt(vm, map_iter, false);
    let set_proto = vm.intrinsics.set_proto;
    watch_opt(vm, set_proto, true);
    watch_opt(vm, set_iter, false);
    let string_proto = vm.intrinsics.string_proto;
    watch_opt(vm, string_proto, false);
    watch_opt(vm, string_iter, false);
    let ta_proto = vm.intrinsics.typed_array_proto;
    watch_opt(vm, ta_proto, false);
    watch_opt(vm, ta_base, true);
    let gen_proto = vm.intrinsics.generator.proto;
    if let Some(gen_proto) = gen_proto
        && generators_intact(vm, gen_proto)
    {
        flags |= GENERATOR_INTACT;
        if holds_method(vm, gen_proto, Atom::RETURN, vm.intrinsics.generator_return) {
            flags |= GENERATOR_RETURN_INTACT;
    watch_opt(vm, gen_proto, false);
    let async_gen_proto = vm.intrinsics.async_generator.proto;
    if let Some(async_gen_proto) = async_gen_proto
        && async_generators_intact(vm, async_gen_proto)
    {
        flags |= ASYNC_GENERATOR_INTACT;
    watch_opt(vm, async_gen_proto, false);
    let regexp_iter = vm.intrinsics.regexp_iterator.proto;
    if let Some(regexp_iter) = regexp_iter
        && holds_method(
        )
        && inherits_iterator_self(vm, regexp_iter)
        && inherits_no_return(vm, Some(regexp_iter))
    {
        flags |= REGEXP_ITER_SELF_INTACT;
    watch_opt(vm, regexp_iter, false);
fn creates_iterators_with(
    vm: &Vm,
    proto: Option<ObjectId>,
    method: Option<ObjectId>,
    iter_proto: Option<ObjectId>,
    next: Option<ObjectId>,
) -> bool {
    let Some(proto) = proto else {
    holds_method(vm, proto, iterator_atom(), method)
        && iter_proto.is_some_and(|p| holds_method(vm, p, Atom::NEXT, next))
}

pub(super) fn creates_iterators(vm: &Vm) -> bool {
    let ids = vm.intrinsics.array_iterator;
    creates_iterators_with(
        vm,
        vm.intrinsics.array_proto,
        vm.intrinsics.array_values,
        ids.proto,
        ids.next,
    )
    let ids = vm.intrinsics.map_iterator;
    creates_iterators_with(
        vm,
        vm.intrinsics.map_proto,
        vm.intrinsics.map_entries,
        ids.proto,
        ids.next,
    )
    let ids = vm.intrinsics.set_iterator;
    creates_iterators_with(
        vm,
        vm.intrinsics.set_proto,
        vm.intrinsics.set_values,
        ids.proto,
        ids.next,
    )
