use crate::builtins::proxy::{cache_trap, probe_cached_trap};
use super::ic::{inherited, may_add, place, probe_has_on_proto, probe_place};
    if let Some(&[hg0, hg1]) = vm.heap.cells.get(g..).and_then(|s| s.first_chunk::<2>())
        let shape = ShapeId(hg0[0] as u32);
        if slot < TRAP_NO_DEFINE && shape.0 == data.handler_shape.0 {
            let slot = usize::from(slot);
            let trap = vm
                .heap
                .cells
                .get(g + 2 + (slot >> 1))
                .map(|cell| Value::from_bits(cell[slot & 1]))?;
            return Some((!trap.is_nullish()).then_some(trap));
        }
        if let Some(trap) = probe_cached_trap(vm, handler_id.raw(), idx, hg0[0]) {
            return Some(trap);
        }
    let Some(mut entry) = vm.heap.proxies.get_raw_mut_same_bytes(payload) else {
        return;
    };
    if entry.handler_shape != shape {
        entry.trap_slots = [0xFF; 3];
        entry.handler_shape = shape;
    }
    entry.set_trap_slot(idx, offset);
}

    let plain_handler = hh.kind == ObjectKind::Ordinary
        && (hh.shape == ShapeId::EMPTY || hh.shape.is_dynamic())
        && hh.elements.is_none();
    if plain_handler {
        if let Some(slot) = vm.heap.shapes.lookup(hh.shape, atom) {
            let inline_ok = !slot.flags.is_accessor()
                && slot.offset < u16::from(hh.inline_cap)
                && slot.offset < u16::from(TRAP_NO_DEFINE);
            if inline_ok {
                record_handler_trap_slot(vm, payload, hh.shape, idx, slot.offset as u8);
                let trap = vm.heap.inline_value(handler_id, slot.offset as u8);
                return Some((!trap.is_nullish()).then_some(trap));
        } else if let Some(trap) = read_cached(vm, handler_id, atom) {
            let shape_proto =
                u64::from(hh.shape.0) | (u64::from(hh.proto.map_or(0, ObjectId::raw)) << 32);
            cache_trap(vm, handler_id.raw(), idx, shape_proto, trap);
            return Some((!trap.is_nullish()).then_some(trap));
pub(crate) fn has_cached(vm: &mut Vm, id: ObjectId, atom: Atom) -> Option<bool> {
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Array && header.shape == ShapeId::DENSE_ARRAY {
        if has_dense_array(vm, header, atom) {
            return Some(true);
    } else {
        if let Some((_, value)) = own_with_header_cached(vm, id, header, atom) {
    let Some(proto) = header.proto else {
        return Some(false);
    };
    probe_has_on_proto(vm, proto, atom)
    if vm.global_object == Some(id) {
        return None;
    }
/// The atom and slot offset of every property of a plain dynamic shape, oldest first.
pub(crate) fn plain_slots(vm: &Vm, shape: ShapeId) -> Option<SmallVec<[(Atom, u16); 8]>> {
    vm.heap.shapes.plain_spread_count(shape)?;
    let props = crate::vm::property_cold::shape_props(vm, shape);
    Some(
        props
            .into_iter()
            .map(|(atom, offset, _)| (atom, offset))
            .collect(),
    )
}

