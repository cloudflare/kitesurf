use crate::compiler::bytecode::{ChunkStorage, Entry};
use crate::error::{ErrorKind, JsError};
use crate::host::HostHooks;
    parent: Option<ObjectId>,
}

fn bound_parent(vm: &Vm, id: ObjectId) -> Option<ObjectId> {
    let header = vm.heap.header(id);
    let data = vm.heap.closures.get_raw(header.payload as u32)?;
    let cell = vm
        .heap
        .upval_lists
        .slice(data.upvalues)
        .get(BOUND_CELLS - 1)?;
    vm.heap.upvalues.get_raw(cell.raw())?.value().as_object()
}

/// Resolves `new.target` through the bound functions a flattened chain was built from.
pub(crate) fn resolve_bound_new_target(
    vm: &mut Vm,
    first_closure: ObjectId,
    first: &BoundFunction,
    new_target: Value,
) -> Result<Value, JsError> {
    let Some(candidate_id) = new_target.as_object() else {
        return Ok(new_target);
    };
    if candidate_id == first_closure {
        return Ok(first.target);
    }
    if !is_bound_value(vm, new_target) {
        return Ok(new_target);
    }
    let mut result = new_target;
    let mut link = Some(first_closure);
    let mut parent = first.parent;
    while let Some(current) = link {
        if result.as_object() == Some(current) {
            result = parent.map_or(first.target, Value::from_object);
        }
        link = parent;
        parent = link.and_then(|id| bound_parent(vm, id));
    }
    Ok(result)
}

/// Calls a bound function from native code. Kept apart from its caller, whose stack frame is
/// repeated for every nested callback and would otherwise have to hold the arguments.
#[inline(never)]
pub(super) fn invoke_bound(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: ObjectId,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(bound) = bound_function(vm, callee) else {
        return Err(crate::error::error(
            ErrorKind::InternalError,
            super::ERR_NO_CHUNK,
        ));
    };
    let mut all = bound.args;
    all.extend_from_slice(args);
    vm.call_value(bound.target, bound.this, &all, host)
}

pub(crate) fn is_bound_value(vm: &Vm, value: Value) -> bool {
    value.as_object().is_some_and(|id| {
        let header = vm.heap.header(id);
        header.kind == ObjectKind::Closure && header.flags & FLAG_BOUND != 0
    })
}

pub(crate) struct UnwoundBound {
    pub(crate) target: Value,
    pub(crate) new_target: Value,
    pub(crate) args: Args,
}

fn too_many_args() -> JsError {
    JsError::new(ErrorKind::RangeError, super::ERR_MAX_STACK)
}

fn add_bound_args(args: Args, levels: &mut Vec<Args>, total: &mut usize) -> Result<(), JsError> {
    if args.is_empty() {
        return Ok(());
    }
    *total = total.checked_add(args.len()).ok_or_else(too_many_args)?;
    if levels.len() == levels.capacity() && levels.try_reserve(1).is_err() {
        return Err(too_many_args());
    }
    levels.push(args);
    Ok(())
}

/// Walks the bound levels after `first`, combining their arguments in call order and
/// charging one unit of fuel per level.
pub(crate) fn unwind_bound_chain(
    vm: &mut Vm,
    first: BoundFunction,
    first_closure: ObjectId,
    mut new_target: Value,
    tail_count: usize,
    mut push_tail: impl FnMut(&mut Vm, &mut Args) -> Result<(), JsError>,
) -> Result<UnwoundBound, JsError> {
    vm.charge_work(1)?;
    new_target = resolve_bound_new_target(vm, first_closure, &first, new_target)?;
    let BoundFunction {
        mut target, args, ..
    } = first;
    if !is_bound_value(vm, target) {
        let total = args
            .len()
            .checked_add(tail_count)
            .ok_or_else(too_many_args)?;
        let mut combined = Args::new();
        combined.try_reserve(total).map_err(|_| too_many_args())?;
        combined.extend(args);
        push_tail(vm, &mut combined)?;
        return Ok(UnwoundBound {
            target,
            new_target,
            args: combined,
        });
    }
    let mut levels: Vec<Args> = Vec::new();
    let mut total = 0usize;
    add_bound_args(args, &mut levels, &mut total)?;
    while is_bound_value(vm, target) {
        let Some(id) = target.as_object() else {
            break;
        };
        let Some(next) = bound_function(vm, id) else {
            break;
        };
        vm.charge_work(1)?;
        if new_target.as_object() == Some(id) {
            new_target = next.target;
        }
        add_bound_args(next.args, &mut levels, &mut total)?;
        target = next.target;
    }
    let total = total.checked_add(tail_count).ok_or_else(too_many_args)?;
    let mut args = Args::new();
    args.try_reserve(total).map_err(|_| too_many_args())?;
    for level in levels.into_iter().rev() {
        args.extend(level);
    }
    push_tail(vm, &mut args)?;
    Ok(UnwoundBound {
        target,
        new_target,
        args,
    })
    if vm.chunks.get_mut(chunk)?.enter(Entry::BINDS).is_none() {
        let swapped = vm
            .chunks
            .get(chunk)
            .is_some_and(|entry| matches!(entry.storage, ChunkStorage::Swapped(_)));
        if !swapped {
            return None;
        }
        let _ = vm.load_chunk(chunk);
        vm.chunks.get_mut(chunk)?.enter(Entry::BINDS)?;
    }
    let parent = upvals.get(BOUND_CELLS - 1).and_then(&read);
    let parent = parent.and_then(Value::as_object);
        parent,
