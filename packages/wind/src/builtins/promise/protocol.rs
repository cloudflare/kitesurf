use crate::builtins::{Host, R, err, sval};
/// Whether `then`, `constructor`, the species getter and `resolve` are the ones the realm
/// installed. Writes to both owners bump the prototype epoch, so one answer lasts until it
/// changes.
    let resolve = vm.atoms.intern("resolve");
        && holds(vm, ctor, species, promise.species)
        && holds(vm, ctor, resolve, promise.resolve);
/// The prototype that `new` on the intrinsic constructor gives. `Promise.prototype` is not
/// writable and not configurable, so only another new target can ask for a different one.
#[inline(always)]
pub(super) fn intrinsic_prototype(vm: &Vm) -> Option<ObjectId> {
    vm.intrinsics.promise.proto
}

pub(super) fn species_constructor(vm: &mut Vm, host: Host<'_>, object: Value) -> R<Value> {
    if !value_is_constructor(vm, species)? {
pub(super) fn new_capability(vm: &mut Vm, host: Host<'_>, ctor: Value) -> R<Capability> {
    if !value_is_constructor(vm, ctor)? {
    let (resolve, reject) = match slots {
        Some(NativeSlots::Executor { resolve, reject })
            if is_callable(vm, resolve) && is_callable(vm, reject) =>
        {
            (resolve, reject)
        }
        _ => {
            let message = "Promise capability resolve/reject is not callable";
            return Err(err(ErrorKind::TypeError, message));
        }
    };
    vm.root_temp(resolve);
    vm.root_temp(reject);
    let target = ReactionTarget::functions(resolve, reject);
    Ok(Capability { promise, target })
pub(super) fn settle_target(
    host: Host<'_>,
    outcome: Result<Value, Value>,
    match (target, outcome) {
        (ReactionTarget::Nothing, _) => {}
        (ReactionTarget::Promise(promise), Ok(value)) => {
            state::resolve_promise(vm, host, promise, value)
        (ReactionTarget::Promise(promise), Err(reason)) => {
            state::reject_promise(vm, host, promise, reason)
        }
        (ReactionTarget::Functions { resolve, reject }, outcome) => {
            let (callee, value) = match outcome {
                Ok(value) => (resolve, value),
                Err(reason) => (reject, reason),
            };
            vm.call_value(Value::from_object(callee), Value::UNDEFINED, &[value], host)?;
fn get_shared(vm: &mut Vm, host: Host<'_>, target: Value, atom: Atom) -> R<Value> {
pub(super) fn get_then(vm: &mut Vm, host: Host<'_>, target: Value) -> R<Value> {
pub(super) fn promise_resolve(vm: &mut Vm, host: Host<'_>, ctor: Value, value: Value) -> R<Value> {
    settle_target(vm, host, capability.target, Ok(value))?;
pub(super) fn invoke_then(vm: &mut Vm, host: Host<'_>, target: Value, args: &[Value]) -> R<Value> {
