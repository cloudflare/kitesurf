fn resolve_vm() -> (Vm, ResolveHost) {
    (vm, ResolveHost)
}
#[test]
fn resolve_globals_nested() {
    let (mut nested_vm, mut nested_host) = resolve_vm();
        nested_vm.eval_source(
            &mut nested_host,
    assert!(nested_vm.is_poisoned());
    assert!(!nested_vm.globals_by_name());
    assert!(nested_vm.frames.is_empty());

    // The caught panic poisoned that VM, so the rest runs in a fresh one.
    let (mut vm, mut host) = resolve_vm();
    assert!(!vm.is_poisoned());
