    let mut header = ObjHeader::new(ObjectKind::Generator);
    let base = vm.enter_roots();
    let value = Value::from_object(id);
    vm.root_temp(value);
    vm.exit_roots(base);
