use wind::builtins::promise::Job;
    reflection_job: u64,
            reflection_job: 0,
    fn sync_reflection_job(&mut self, vm: &Vm) {
    fn host_call_builtin(
        &mut self,
        vm: &mut Vm,
        class: &str,
        key: &str,
        this: Value,
        args: &[Value],
    ) -> Option<Result<Value, JsError>> {
        if let Err(error) = self.flush_dirty_leases(vm) {
            return Some(Err(error));
        }
        let result = self.backend.call_builtin(vm, class, key, this, args)?;
        Some(self.finish_v8(vm, result))
    }

        self.sync_reflection_job(vm);
                        vm.keep_for_job(key);
        self.sync_reflection_job(vm);
                    vm.keep_for_job(key);
                    if let Some(prop) = desc.desc {
                        for value in [prop.value, prop.get, prop.set].into_iter().flatten() {
                            vm.keep_for_job(value);
                        }
    fn queue_microtask(&mut self, vm: &mut Vm, job: Job) -> Option<()> {
