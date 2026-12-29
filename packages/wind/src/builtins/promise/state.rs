use crate::builtins::{Host, R, arg, err, with_roots};
use crate::host::RejectionOp;
use crate::value::{ObjectId, ShapeId, Value};
/// Whether a reaction on `value` settles its target at once, with a value that is no object.
/// A thenable outcome would leave the target waiting, and a later item of a race could take
/// it, which the resolving functions of the general path do not allow.
#[inline(always)]
pub(super) fn settles_with_primitive(vm: &Vm, value: Value, promise_proto: ObjectId) -> bool {
    let Some(id) = value.as_object() else {
        return true;
    };
    let index = id.raw() as usize;
    let Some([first, second]) = vm.heap.cells.get(index..index + 2) else {
        return false;
    };
    let shape_proto = u64::from(ShapeId::EMPTY.0) | (u64::from(promise_proto.raw()) << 32);
    let fulfilled = first[0] == shape_proto
        && ((second[1] >> 16) & 0xFF) as u8 == ObjectKind::Promise.as_u8()
        && (second[1] >> 32) as u32 == PROMISE_INLINE_FULFILLED;
    fulfilled && !Value::from_bits(second[0]).is_object()
}

/// Reads a settled plain promise's outcome and marks it handled, as subscribing would.
/// Pending promises and other values answer `None`.
pub(super) fn settled_outcome(
    vm: &mut Vm,
    host: Host<'_>,
    promise: ObjectId,
) -> Option<Result<Value, Value>> {
    let &[payload, word] = vm.heap.cells.get(promise.raw() as usize + 1)?;
    if ((word >> 16) & 0xFF) as u8 != ObjectKind::Promise.as_u8() {
        return None;
    }
    let tag = (word >> 32) as u32;
    if tag == PROMISE_INLINE_FULFILLED {
        return Some(Ok(Value::from_bits(payload)));
    }
    if tag != PROMISE_SPILLED {
        return None;
    }
    let index = payload as u32;
    let (outcome, was_reported) = {
        let data = vm.heap.promises.slot_mut(index)?;
        let outcome = match &data.phase {
            Phase::Fulfilled(value) => Ok(*value),
            Phase::Rejected(reason) => Err(*reason),
            Phase::Pending(_) => return None,
        };
        data.handled = true;
        let was_reported = data.reported && matches!(&data.phase, Phase::Rejected(_));
        if was_reported {
            data.reported = false;
        }
        (outcome, was_reported)
    };
    vm.heap.promises.note_write(index);
    if was_reported {
        let _ = with_roots(vm, |vm| -> R<()> {
            vm.root_temp(Value::from_object(promise));
            if let Err(reason) = outcome {
                vm.root_temp(reason);
            }
            host.on_promise_rejection(vm, promise, RejectionOp::Handle);
            Ok(())
        });
    }
    Some(outcome)
}

pub(crate) fn reject_promise(vm: &mut Vm, host: Host<'_>, promise: ObjectId, reason: Value) {
pub(crate) fn resolve_promise(vm: &mut Vm, host: Host<'_>, promise: ObjectId, resolution: Value) {
        // A value that is no object can never be a thenable, so this is a plain fulfillment.
        return settle_fulfilled(vm, host, promise, resolution);
    let then = if target == promise {
        Err(err(
            ErrorKind::TypeError,
            "Chaining cycle detected for promise",
        ))
    } else {
        match protocol::plain_then(vm, target) {
            Some(then) => Ok(then),
            None => protocol::get_then(vm, host, resolution),
        }
    };
    let then = match then {
        Ok(then) => then,
        Err(error) => {
            let reason = caught_value(vm, &error);
            return reject_promise(vm, host, promise, reason);
        }
pub(super) fn react_to(vm: &mut Vm, host: Host<'_>, promise: ObjectId, reaction: Reaction) {
/// The `uses` count of a promise that is about to hand out resolving functions.
        .map_or(0, |data| data.uses)
}

    let uses = resolving_uses(vm, promise);
    resolving_functions_at(vm, promise, uses)
}

/// As `resolving_functions`, for a caller that has read `uses` already.
pub(super) fn resolving_functions_at(vm: &mut Vm, promise: ObjectId, uses: u32) -> (Value, Value) {
    let Some(&[payload, word]) = vm.heap.cells.get(promise.raw() as usize + 1) else {
        return false;
    };
    {
        return false;
        return false;
    };
        return false;
    }
    true
    host: Host<'_>,
    let uses = resolving_uses(vm, promise);
    let (resolve, reject) = resolving_functions_at(vm, promise, uses);
pub(super) fn promise_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    // `new Promise` hands the intrinsic constructor to us as the new target, which says
    // both that this is a construct call and where the prototype comes from.
    let intrinsic = matches!(
        (this.as_object(), vm.intrinsics.promise.ctor),
        (Some(id), Some(ctor)) if id == ctor
    );
    if !intrinsic && !is_construct_call(vm, this, promise_ctor) {
        let message = "Promise constructor cannot be invoked without 'new'";
        return Err(err(ErrorKind::TypeError, message));
        return Err(err(
            ErrorKind::TypeError,
            &format!(
                "Promise resolver {} is not a function",
                crate::builtins::describe::value_text(vm, executor)
            ),
        ));
        let proto = if intrinsic {
            protocol::intrinsic_prototype(vm)
        } else {
            new_target_prototype(vm, host, this, vm.intrinsics.promise.proto)?
        };
