};
use super::start::{Place, Target, closure_parts, find_plain, pass, push, target_cached};

/// `with_callback_dyn`, whose guard covers every call that is made with it.
pub(super) fn missing_code(vm: &mut Vm, callee: Value) -> JsError {
    pub(super) fn push(&self, vm: &mut Vm, args: &[Value], purpose: u16) -> Result<(), JsError> {
    pub(crate) fn call(
        args: &[Value],
    fn invoke(
        args: &[Value],
    ) -> Result<Value, JsError> {
        self.invoke_direct(vm, host, args, false)
    }

    /// Calls the direct closure frame, or copies the arguments when they are bound or long.
    #[inline(always)]
    fn invoke_direct(
        &self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        args: &[Value],
        list: bool,
            return vm.call_value(self.callee, self.this, args, host);
        if list || !direct.bound.is_empty() {
            direct.push_list(vm, args)?;
        } else {
            direct.push(vm, args, 0)?;
            [text, at, input] => self.call(vm, host, &[text, at, input]),
            [text, one, at, input] => self.call(vm, host, &[text, one, at, input]),
            [text, one, two, at, input] => self.call(vm, host, &[text, one, two, at, input]),
        self.invoke_direct(vm, host, args, true)
        let value = match self.invoke(vm, host, &[left, right]) {
        if let Some(less) = negative_fast(value) {
            return if less {
/// Whether `value` is a negative number, without coercing anything else.
#[inline(always)]
fn negative_fast(value: Value) -> Option<bool> {
    if let Some(int) = value.as_i32() {
        return Some(int < 0);
    }
    value.is_f64().then(|| value.as_f64_unchecked() < 0.0)
}

        if vm.has_failure() {

/// Runs a loop that calls `callee` with the receiver `this`. When the stack is already full,
/// it is the first call that throws, so a loop without elements still succeeds.
#[inline(never)]
pub(crate) fn with_callback_dyn(
) -> Result<(), JsError> {
        })
            super::super::slot::with_active_frame_guard(|| body(vm, host, guarded))
        })
#[cold]
#[inline(never)]
fn reaction_target_cold(vm: &mut Vm, handler: ObjectId) -> Option<Target> {
    let base = vm.enter_roots();
    vm.root_temp(Value::from_object(handler));
    let target = find_plain(vm, handler);
    vm.exit_roots(base);
    target
}

/// Pushes a plain reaction handler frame when the stack and cache allow it, returning the
/// caller's frame depth so a failed run can pop the frames the handler pushed.
#[inline(always)]
fn push_reaction_handler(vm: &mut Vm, handler: ObjectId, arg0: Value) -> Option<usize> {
    if vm.frames.len() >= MAX_CALL_DEPTH {
        return None;
    }
    let (index, chunk, marks) = closure_parts(vm, handler)?;
    if marks & (FLAG_CTOR | FLAG_BOUND) != 0 {
        return None;
    }
    let target = target_cached(vm, handler, index, chunk, marks)
        .or_else(|| reaction_target_cold(vm, handler))?;
    if target.entry.has(Entry::ASYNC_SYNC) {
        return None;
    }
    if vm.parked_gen.is_some() {
        super::super::iter::spill_parked(vm);
    }
    let this = if target.entry.has(Entry::CONVERTS_THIS) {
        vm.global_object
            .map_or(Value::UNDEFINED, Value::from_object)
    } else {
        Value::UNDEFINED
    };
    let base = vm.register_top();
    let place = Place {
        flags: FRAME_IS_INVOKE | FRAME_IS_GUARDED,
        ..Place::new(base, 1)
    };
    let callers = vm.frames.len();
    push(vm, &target, place);
    pass(vm, base, this, &[arg0]);
    Some(callers)
}

    if guarded && let Some(callers) = push_reaction_handler(vm, handler, arg0) {
        return settle_reaction(vm, callers, value);
    if let Some(callers) = push_reaction_handler(vm, handler, arg0) {
        return settle_reaction(vm, callers, value);
    }
}

#[inline(always)]
fn settle_reaction(vm: &mut Vm, callers: usize, value: Value) -> Result<Value, Value> {
    if vm.has_failure() {
        return Err(take_reaction_error(vm, callers));
    }
    if vm.pending_thrown_error.is_some() {
        vm.clear_pending_thrown();
    Ok(value)
    if vm.is_terminated() {
        vm.pending_throw = None;
        vm.clear_pending_thrown();
        return Value::UNDEFINED;
    }
        })
        .map(|()| true)
        direct.push(vm, &[], FRAME_COLLECTS)?;
/// Reserves room for `added` more collected values, bounded by the array length limit.
fn reserve_out(out: &mut Vec<Value>, added: usize) -> Result<(), JsError> {
    out.try_reserve(added).map_err(|_| range_error())
}

fn append_handles(
    vm: &mut Vm,
    first: usize,
    added: usize,
    out: &mut Vec<Value>,
) -> Result<(), JsError> {
    reserve_out(out, added)?;
