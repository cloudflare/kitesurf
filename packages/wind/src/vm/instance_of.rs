    let shape = vm.heap.shapes.transition_engine(
    let s1 = vm
        .transition_engine(ShapeId::EMPTY, Atom::LENGTH, cfg);
    let s2 = vm.heap.shapes.transition_engine(s1, Atom::NAME, cfg);
    let s3 = vm.heap.shapes.transition_engine(
        s2,
        Atom::PROTOTYPE,
        crate::shape::PropertyFlags::WRITABLE,
    );
    vm.constructor_shapes.closure_proto_shape = Some(s3);
        .transition_engine(ShapeId::EMPTY, Atom::CONSTRUCTOR, flags);
    vm.constructor_shapes.fn_proto_shape = Some(shape);
    let s1 = vm
        .transition_engine(ShapeId::EMPTY, Atom::LENGTH, cfg);
    let s2 = vm.heap.shapes.transition_engine(s1, Atom::NAME, cfg);
    let s3 =
        vm.heap
            .shapes
            .transition_engine(s2, Atom::PROTOTYPE, crate::shape::PropertyFlags::NONE);
    vm.constructor_shapes.class_ctor_shape = Some(s3);
    if code_epoch == u32::MAX {
        return;
    }
    if vm.chunks.evictions() == u32::MAX {
        return;
    }
    if vm.chunks.evictions() == u32::MAX {
        return;
    }
pub(crate) fn constructor_prototype(vm: &mut Vm, id: ObjectId) -> Option<Option<ObjectId>> {
