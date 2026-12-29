pub(super) fn fail_for_await_step(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, reaction: Reaction) {
    let reason = caught_value(vm, &stack_error());
