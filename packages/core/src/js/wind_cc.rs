use wind::builtins::promise::Job;
    forward_host!(
        host_call_builtin(
            class: &str,
            key: &str,
            this: Value,
            args: &[Value],
        ) -> Option<Result<Value, JsError>>
    );
    fn queue_microtask(&mut self, vm: &mut Vm, job: Job) -> Option<()> {
