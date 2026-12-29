        let mut engine = engine_with("explode", explode);
        let err = after.expect_err("panic poisons the vm");
        assert_eq!(err.kind, crate::error::ErrorKind::InternalError, "{call}");
        assert_eq!(err.message, crate::vm::POISONED_VM_MESSAGE, "{call}");
        assert!(engine.realm().vm.is_poisoned(), "{call}");
