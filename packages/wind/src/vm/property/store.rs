    let next = if vm.installing_builtins {
        vm.heap.shapes.transition(shape, atom, flags)
    } else {
        vm.heap.shapes.transition_bounded(shape, atom, flags)
    };
    let next = if vm.installing_builtins {
    } else if header.flags & FLAG_IS_PROTO != 0 {
        vm.heap.shapes.transition_bounded(header.shape, atom, flags)
    let Some(shape) = vm.heap.shapes.with_attributes(header.shape, change) else {
        return false;
    };
    if shape == ShapeId::DICT {
    header.shape = shape;
