    add_property, define_data_property, read_own_slot,
use crate::atom::Atom;
use smallvec::SmallVec;
    if count > src_cap || count > crate::heap::SlabClass::Class4.inline_slots().into() {
        return Value::EMPTY;
    // A wider source fits a larger slab class, keeping the copy inline without an outside buffer.
    let class = if count <= u16::from(class.inline_slots()) {
        class
    } else {
        crate::heap::SlabClass::for_prop_count(count)
    };
    vm.heap
        .alloc_cloned_inline_fast(class, proto, src_id, count, src_shape)
/// Copies a plain object's default data properties into an empty plain object, minus excluded keys.
    vm: &mut Vm,
    dest: ObjectId,
    source: ObjectId,
    excluded: Option<ObjectId>,
) -> bool {
    if vm.global_object == Some(dest) || vm.global_object == Some(source) {
        return false;
    }
    let Some((src_w0, src_w1, src_w3)) = vm.heap.array_header_words(source) else {
        return false;
    };
    let Some((dst_w0, dst_w1, dst_w3)) = vm.heap.array_header_words(dest) else {
        return false;
    };
    let plain = u64::from(FLAG_EXTENSIBLE) | (u64::from(ObjectKind::Ordinary.as_u8()) << 16);
    let mask = u64::from(!crate::heap::FLAG_CLEAN) | (0xFF << 16);
    if (src_w3 & mask) != plain
        || src_w1 as u32 != 0
        || (dst_w3 & mask) != plain
        || dst_w1 != 0
        || dst_w0 as u32 != ShapeId::EMPTY.0
    {
        return false;
    }
    let src_shape = ShapeId(src_w0 as u32);
    if src_shape == ShapeId::EMPTY {
        return true;
    }
    let Some(props) = crate::vm::plain_object::plain_slots(vm, src_shape) else {
        return false;
    };
    let mut skip: SmallVec<[Atom; 8]> = SmallVec::new();
    if let Some(set) = excluded {
        let Some((set_w0, set_w1, set_w3)) = vm.heap.array_header_words(set) else {
            return false;
        };
        let set_shape = ShapeId(set_w0 as u32);
        if vm.global_object == Some(set)
            || (set_w3 & mask) != plain
            || set_w1 as u32 != 0
            || (set_shape != ShapeId::EMPTY && !set_shape.is_dynamic())
        {
            return false;
        }
        let mut cursor = set_shape;
        while cursor.is_dynamic() {
            let Some(node) = vm.heap.shapes.shape(cursor) else {
                return false;
            };
            if node.last_slot().flags.is_accessor() || skip.len() == 8 {
                return false;
            }
            skip.push(node.last_atom());
            cursor = node.parent().unwrap_or(ShapeId::EMPTY);
        }
    }
    let kept = props
        .iter()
        .filter(|(atom, _)| !skip.contains(atom))
        .count();
    let cap = usize::from(((dst_w3 >> 24) & 0xFF) as u16);
    if kept > cap && vm.heap.reserve_outside_exact(dest, kept - cap).is_none() {
        return false;
    }
    let header = vm.heap.header(source);
    for &(atom, offset) in &props {
        if skip.contains(&atom) {
            continue;
        }
        let value = read_own_slot(vm, source, header, offset);
        if add_property(vm, dest, atom, PropertyFlags::DEFAULT, value).is_err() {
            return false;
        }
    }
    true
}

