use crate::builtins::{Host, R, arg, err, with_roots};
use crate::host::RejectionOp;
#[inline(always)]
pub(super) fn enqueue(vm: &mut Vm, host: Host<'_>, job: Job) {
    if !vm.skip_host_microtask && enqueue_host(vm, host, job) {
        return;
    }
    if vm.microtasks.len() == vm.microtasks.capacity() {
        reserve_microtask_room(vm);
    vm.microtasks.push_back(job);
}

#[cold]
#[inline(never)]
fn enqueue_host(vm: &mut Vm, host: Host<'_>, job: Job) -> bool {
    host.queue_microtask(vm, job).is_some()
fn run_callback(vm: &mut Vm, host: Host<'_>, callback: Value) -> R<()> {
    prev_skip: bool,
        self.vm.skip_host_microtask = self.prev_skip;
    vm.check_runnable()?;
    vm.take_pending_error().map_or(Ok(()), Err)?;
    let outcome = match job.0 {
    };
    outcome?;
    vm.take_pending_error().map_or(Ok(()), Err)?;
    Ok(())
    let prev_skip = vm.skip_host_microtask;
    let guard = ActiveJobGuard {
        vm,
        prev,
        prev_skip,
    };
        vm.heap.roots.truncate(root_base);
    }
pub fn drain_microtasks(vm: &mut Vm, host: Host<'_>, max_steps: usize) -> R<usize> {
    if vm.is_poisoned() {
        vm.check_runnable()?;
    }
        let prev_skip = vm.skip_host_microtask;
        vm.skip_host_microtask = !host.queues_microtasks();
        let guard = ActiveJobGuard {
            vm,
            prev,
            prev_skip,
        };
pub(super) fn queue_microtask(vm: &mut Vm, host: Host<'_>, _: Value, args: &[Value]) -> R<Value> {
    pub fn drain_microtasks(&mut self, vm: &mut Vm, host: Host<'_>, max_steps: usize) -> R<usize> {

#[cfg(test)]
mod tests {
    use super::drain_microtasks;
    use crate::realm::Realm;
    use crate::DefaultHost;

    #[test]
    fn a_large_promise_queue_drains() {
        let mut realm = Realm::new().expect("realm");
        let host = &mut DefaultHost;
        realm
            .vm
            .eval_source(
                host,
            )
            .expect("queue jobs");
        let ran = drain_microtasks(&mut realm.vm, host, usize::MAX).expect("drain");
    }
}
