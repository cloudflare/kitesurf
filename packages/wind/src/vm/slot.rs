            self.slot.poison();
        }
        atoms: AtomTable::with_seed(0),
        scratch: super::ScratchPool::default(),
        cold_frames_free: Vec::new(),
        global_index: super::GlobalIndex::default(),
        module_slot_bits: Vec::new(),
        module_atoms: Vec::new(),
        skip_host_microtask: false,
        terminated: None,
        termination_error: None,
/// Non-generic outer swap path so `with_slot` callers share one `SwapGuard` frame.
fn with_slot_outer_dyn(vm: &mut Vm, body: &mut dyn FnMut(&mut Vm)) {
            body(lease.slot);
            return;
        body(vm);
    });
}

/// Outlined outer swap path for `with_slot` so nested `ptr::eq` hits add no guard frame.
/// Falls back to running directly on `vm` if another realm currently holds the slot.
#[inline(always)]
fn with_slot_outer<R>(vm: &mut Vm, body: impl FnOnce(&mut Vm) -> R) -> R {
    let mut body = Some(body);
    let mut out = None;
    with_slot_outer_dyn(vm, &mut |vm| {
        if let Some(f) = body.take() {
            out = Some(f(vm));
        }
    });
    match out {
        Some(value) => value,
        None => unreachable!(),
    }
        assert!(realm.vm.is_poisoned());
        let err = realm
            .expect_err("poisoned VM must refuse subsequent execution");
        assert_eq!(err.kind, crate::error::ErrorKind::InternalError);
        assert_eq!(err.message, crate::vm::POISONED_VM_MESSAGE);
