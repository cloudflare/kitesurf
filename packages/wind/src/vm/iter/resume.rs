use crate::vm::call::{pop_frame_cleanup, push_generator, push_suspended};
mod object;
use object::save_values;
pub(crate) use object::step_object_iter;
    dest: 0,
#[inline(always)]
fn feed_value(vm: &mut Vm, dest: u16, value: Value) {
    let skip = dest >> 8;
    if skip != 0 {
        if let Some(caller) = vm.frames.last_mut() {
            if let Some(reg) = vm.regs.get_mut(slot) {
                *reg = value;
            }
        }
        return;
    }
    feed(vm, Some(value));
}

/// Copies `registers` into the saved list of a suspended generator.
#[inline(always)]
pub(super) fn save_registers(data: &mut GeneratorData, registers: &[Value]) -> bool {
    data.saved.clear();
    data.saved.resize(registers.len(), Value::UNDEFINED);
    copy_values(registers, &mut data.saved)
}

/// Writes where a suspended generator goes on. Returns whether its closure changed.
#[inline(always)]
pub(super) fn set_position(
    data: &mut GeneratorData,
    closure: ObjectId,
    pc: u32,
    argc: u16,
    reg: u16,
) -> bool {
    let changed = data.closure != Some(closure);
    data.state = GeneratorState::SuspendedYield;
    data.closure = Some(closure);
    data.pc = pc;
    data.argc = argc;
    data.reg = reg;
    changed
}

/// Clears the yielded value and the delegation of a suspended generator without allocating.
#[inline(always)]
pub(super) fn clear_extra(data: &mut GeneratorData) {
    if let Some(extra) = data.extra.as_deref_mut() {
        extra.yielded = Value::UNDEFINED;
        extra.delegate = Value::UNDEFINED;
        extra.next = Value::UNDEFINED;
    }
}

/// Writes the value a resumed generator receives, or marks a `for await` loop exhausted.
#[inline(always)]
pub(super) fn write_resume_value(
    regs: &mut [Value],
    base: usize,
    end: usize,
    reg: u16,
    value: Value,
) {
    let (offset, value) = if value.is_empty() {
        (usize::from(reg >> 8), Value::TRUE)
    } else {
        (usize::from(reg as u8), value)
    };
    let slot = base + offset;
    if slot < end
        && let Some(slot) = regs.get_mut(slot)
    {
        *slot = value;
    }
}

    if let Some(mut data) = vm
        .heap
        .generators
        .get_raw_mut_storing(payload, Value::UNDEFINED)
    {
#[inline]
        clear_extra(&mut data);
    }
        feed_value(vm, dest, value);
    if let Some(mut data) = vm
        .heap
        .generators
        .get_raw_mut_storing(payload, Value::UNDEFINED)
    {
    save_registers(&mut data, &vm.regs[base..end]);
    } else {
        clear_extra(&mut data);
        if let Some(mut data) = vm
            .heap
            .generators
            .get_raw_mut_storing(payload, Value::UNDEFINED)
        {
        if done {
            feed(vm, None);
        } else {
        }
            let frame = park(vm, waiting);
            // Leaves the step to the general path. All generators are suspended again right
            // before they call the iterator of the page, so `next` with `undefined` does the rest.
            if frame.is_invoke() {
                return ExtOutcome::Unhandled;
            }
            if frame.has_flag(FRAME_FEEDS_LOOP) {
                return ExtOutcome::Caught;
            }
            let generator = vm.regs.get(receiver).copied().unwrap_or_default();
            let result = generator_method(vm, host, generator, &[], GenOp::Next);
        return Err(stack_error());
    }
    match resume(vm, generator, sent, consumer) {
        Some(Some(delegate)) => Ok(ControlFlow::Continue(delegate)),
        Some(None) => Ok(ControlFlow::Break(Step::Running)),
        None => Ok(ControlFlow::Break(Step::Call)),
fn range_error() -> JsError {
    JsError::new(crate::error::ErrorKind::RangeError, "Invalid array length")
}

fn raise_follow(vm: &mut Vm, frame: CallFrame, first: usize, error: JsError) -> Step {
    match exception::raise_error(vm, frame.pc().saturating_sub(2), error) {
        OpResult::Unhandled => {
            vm.handle_stack.truncate(first);
            Step::Unhandled
        }
        _ => Step::Running,
    }
}

    let first = vm.handle_stack.len();
            vm.handle_stack.truncate(first);
                if vm.handle_stack.try_reserve(1).is_err() {
                    return raise_follow(vm, frame, first, range_error());
                }
            Err(error) => return raise_follow(vm, frame, first, error),
        return Err(stack_error());
    let step = match step_nested(vm, host, generator, FRAME_COLLECTS) {
        Ok(step) => step,
        Err(error) => {
            vm.handle_stack.truncate(first);
            return Err(error);
        }
    };
    let added = vm.handle_stack.len() - first;
    let copied = collect_handles(vm, first, added, out);
    copied?;
fn collect_handles(
    vm: &mut Vm,
    first: usize,
    added: usize,
    out: &mut Vec<Value>,
) -> Result<(), JsError> {
    out.try_reserve(added).map_err(|_| range_error())?;
    for index in first..first + added {
        let value = vm.handle_stack[index];
        vm.root_temp(value);
        out.push(value);
    }
    Ok(())
}

