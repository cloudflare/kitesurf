use crate::builtins::{Host, R, arg, err, with_roots};
use crate::value::Value;
use crate::vm::Vm;
use super::protocol;
pub(super) fn check_receiver(this: Value, method: &str) -> R<()> {
    Err(err(
        ErrorKind::TypeError,
        &format!("{method} called on non-object"),
    ))
        return Value::from_object(super::state::new_fulfilled_promise(vm, first));
    let Some(id) = first.as_object() else {
        return Value::EMPTY;
    };
    if protocol::is_plain(vm, id) {
        return first;
    }
    if crate::vm::lookup_data(vm, id, vm.atom_then).is_some_and(|then| !then.is_object()) {
        return Value::from_object(super::state::new_fulfilled_promise(vm, first));
    host: Host<'_>,
    check_receiver(this, "PromiseResolve")?;
    let shortcut = resolve_shortcut(vm, this, value);
    if !shortcut.is_empty() {
        return Ok(shortcut);
#[optimize(size)]
fn rejected(vm: &mut Vm, host: Host<'_>, ctor: Value, reason: Value) -> R<Value> {
    protocol::settle_target(vm, host, capability.target, Err(reason))?;
pub(super) fn promise_reject(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    check_receiver(this, "PromiseReject")?;
pub(super) fn species(_vm: &mut Vm, _host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
