    let panic_script = "function panicSite() {
        const a = 4, b = 6;
        const hit = survive(function () {
            const pad = [1, 2, 3];
            return pad.length + boom();
        });
        return hit * 100 + a * b;
    }
    panicSite()";
    let err = vm
        .eval_source(panic_script, &mut DefaultHost)
        .expect_err("poisoned eval");
    assert_eq!(err.kind, crate::error::ErrorKind::InternalError);
    assert_eq!(err.message, crate::vm::POISONED_VM_MESSAGE);
    assert!(vm.is_poisoned());
    assert!(vm.heap.gc_count() > gc_before);

    // The rest of the scenario needs a VM that was not poisoned by the caught panic.
    let mut vm = mini_vm();
    install_stress_natives(&mut vm);
    reset_stress(3, 4, &[], None);
    let gc_before = vm.heap.gc_count();
