use super::property::{self, Entry, find_private, own_private};
    let id = target
        .as_object()
        .ok_or(PrivateFailure::Fault(PrivateFault::NoBrand))?;
    let entry = own_private(vm, id, atom).ok_or(PrivateFailure::Fault(PrivateFault::NoBrand))?;
    Ok((id, entry))
pub(super) fn read_private(vm: &mut Vm, host: Host<'_>, recv: Value, atom: Atom) -> Checked<Value> {
    if !flags.is_accessor() {
        return Ok(value);
    }
    if !property::is_callable(vm, value) {
        return Err(PrivateFailure::Fault(PrivateFault::NoGetter));
    Ok(vm.call_value(value, recv, &[], host)?)
    if !flags.is_accessor() {
        return write_private(vm, owner, a, flags, v);
    }
    let setter = private_setter(vm, owner, a);
    if !property::is_callable(vm, setter) {
        return Err(PrivateFailure::Fault(PrivateFault::NoSetter));
    vm.call_value(setter, t, &[v], host)?;
    Ok(true)
