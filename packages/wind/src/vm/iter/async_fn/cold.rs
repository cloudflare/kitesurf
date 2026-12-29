    if vm.is_terminated() {
        return promise;
    }
            let error = unpark_error(vm);
        Ok(value) => {
            let end = vm.regs.len();
            write_resume_value(&mut vm.regs, base, end, reg, value);
        }
            if !inject_throw(vm, reason) {
