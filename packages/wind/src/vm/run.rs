        let cold_frames_free = core::mem::take(&mut self.cold_frames_free);
            cold_frames_free,
        self.check_runnable()?;
        let mut guard = self.begin_critical_section();
        let vm = guard.vm();
        vm.collect_if_due(host, source.len());
        if let Some(result) = ext::data_script::try_eval_data_script(vm, host, source) {
            guard.disarm();
        let first = vm.chunks.mark();
        let compiled = crate::vm::lazy::compile_script_chunk(vm, source);
        if let Ok(chunk) = compiled {
            if let Some(url) = url {
                vm.set_source_url(first, url);
            }
            let limit = vm.check_limits(host);
            guard.disarm();
            if let Some(error) = limit {
                return Err(error);
            }
            return Ok(PreparedScript::Chunk(chunk));
        guard.disarm();
        Err(compiled.unwrap_err())
        self.check_runnable()?;
        let mut guard = self.begin_critical_section();
        let vm = guard.vm();
        vm.collect_if_due(host, source.len());
        if let Some(result) = ext::data_script::try_eval_data_script(vm, host, source) {
            guard.disarm();
        let first = vm.chunks.mark();
        let compiled = crate::vm::lazy::compile_script_chunk_shared(vm, source);
        if let Ok(chunk) = compiled {
            if let Some(url) = url {
                vm.set_source_url(first, url);
            }
            let limit = vm.check_limits(host);
            guard.disarm();
            if let Some(error) = limit {
                return Err(error);
            }
            return Ok(PreparedScript::Chunk(chunk));
        guard.disarm();
        Err(compiled.unwrap_err())
        self.check_runnable()?;
        self.check_runnable()?;
        self.check_runnable()?;
        self.check_runnable()?;
        #[cfg(test)]
        crate::counters::count(crate::counters::Event::NestedRun);
        self.clear_pending_thrown();
        let callers = self.frames.len().saturating_sub(1);
        let mut guard = VmRunGuard::new(self, callers);
        let result = if callers > 0 {
            let Some(native_guard) = super::stack_guard::NativeCallGuard::enter(guard.vm) else {
                call::pop_frame_for_unwind(guard.vm);
                guard.armed = false;
                return Err(crate::error::range_error(
                    "Maximum call stack size exceeded",
                ));
            };
            native_guard.vm.run_top_frame(host)
        } else {
            guard.vm.run_top_frame(host)
        };
        guard.armed = false;
        result
    }

    /// Runs the current invoke frame when the caller already holds a `NativeCallGuard`.
    pub(crate) fn run_to_completion_guarded(
        &mut self,
        host: &mut dyn HostHooks<Vm>,
    ) -> Result<Value, JsError> {
        self.check_runnable()?;
        if self.is_terminated() {
            return Err(self.take_failure(host));
        }
            if self.has_failure() {
        if let Some(error) = self.terminated_error() {
            self.pending_throw = None;
            self.pending_error = None;
            self.clear_pending_thrown();
            return error;
        }
    cold_frames_free: Vec<u16>,
        self.vm.cold_frames_free = core::mem::take(&mut self.cold_frames_free);
        self.vm.poison();
