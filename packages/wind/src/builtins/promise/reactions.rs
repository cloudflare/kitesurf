use crate::builtins::{Host, R, arg, err, with_roots};
pub(super) fn promise_then(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
        // Resolving with a host promise finds this `then` on the shared prototype, so it has
        // to subscribe through the host: only the host can read the state of its own promise.
        let host_promise = this
            .as_object()
            .filter(|&id| vm.heap.kind_of(id) == ObjectKind::Host);
        let result =
            host_promise.and_then(|_| host.host_call_builtin(vm, "Promise", "then", this, args));
        return match result {
            Some(result) => result,
            None => Err(err(
                ErrorKind::TypeError,
                "Promise.prototype.then called on non-promise",
            )),
        };
pub(crate) fn wait_for(vm: &mut Vm, host: Host<'_>, operand: Value, reaction: Reaction) {
pub(crate) fn await_value(vm: &mut Vm, host: Host<'_>, value: Value, reaction: Reaction) -> R<()> {
pub(crate) fn resolve_intrinsic(vm: &mut Vm, host: Host<'_>, value: Value) -> R<Value> {
    host: Host<'_>,
            let outcome = match handler {
                None => outcome,
            };
            if let Some(error) = vm.terminated_error() {
                return Err(error);
            }
                    vm.root_temp(value);
                    }
                }
    host: Host<'_>,
pub(super) fn promise_catch(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    host: Host<'_>,
        return Err(err(
            ErrorKind::TypeError,
            "Promise.prototype.finally called on a non-object",
        ));
pub(super) fn react_for_prelude(vm: &mut Vm, host: Host<'_>, _: Value, args: &[Value]) -> R<Value> {
