        && let Some(entry) = vm.natives.get(native.index as usize).copied()
    let entry = *vm.natives.get(native.index as usize)?;
    Some(match entry.invoke(vm, host, receiver, &[]) {
    if vm.global_object == Some(id) {
        return Value::EMPTY;
    }
fn object_payload_of(vm: &Vm, this: Value, kind: ObjectKind) -> Option<(ObjectId, u32)> {
    let id = this.as_object()?;
    let (found, payload) = vm.heap.kind_payload_of(id);
    (found == kind).then_some((id, payload))
}

#[inline(always)]
fn payload_of(vm: &Vm, this: Value, kind: ObjectKind) -> Option<u32> {
    object_payload_of(vm, this, kind).map(|(_, p)| p)
}

