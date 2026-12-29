use crate::error::JsError;
use crate::value::Value;

/// Collects roots for a young collection without checking each value at every call site.
struct Roots<'a> {
    values: &'a mut Vec<Value>,
}

impl Roots<'_> {
    fn add(&mut self, value: Value) {
    }
}
    /// Returns the termination error when the VM has already stopped fatally.
    #[cold]
    #[inline(never)]
    pub(crate) fn check_limits(&mut self, _host: &mut dyn HostHooks<Vm>) -> Option<JsError> {
        if self.is_terminated() {
            return self.terminated_error();
        }
        None
    }

        let mut guard = self.begin_critical_section();
        let vm = guard.vm();
        let stats = if vm.heap.unswept.is_some() {
            vm.heap.sweep_step();
            vm.clear_collection_caches();
            GcStats::default()
        } else if !vm.heap.wants_full_collection() {
            vm.collect_young(host)
        } else {
            vm.collect_all(host, false)
        };
        guard.disarm();
        stats
        self.visit_data_roots(&mut |value| sink.add(value));
        self.chunks
            .visit_new_constants(&mut |value| sink.add(value));
            sink.add(value);

    /// All roots of a collection that does not look at code. Then every chunk counts as alive,
    /// and so do its constants.
    pub(super) fn visit_roots(&self, visit: &mut impl FnMut(Value)) {
        self.visit_data_roots(visit);
        self.chunks.visit_constants(visit);
    }

    pub(super) fn visit_data_roots(&self, visit: &mut impl FnMut(Value)) {
        for frame in &self.frames {
        }
        for &value in self.handle_stack.iter().chain(&self.kept_targets) {
            visit(value);
        }
        for cold in &self.cold_frames {
            if !cold.occupied {
                continue;
            }
            visit(cold.new_target);
            if let Some(id) = cold.arguments_obj {
                visit(Value::from_object(id));
            }
            if let Some(id) = cold.dynamic_env {
                visit(Value::from_object(id));
            }
            if let Some(PendingCompletion::Throw(value) | PendingCompletion::Return(value)) =
                &cold.pending_completion
            {
                visit(*value);
            }
        }
        if let Some(value) = self.pending_thrown_value {
            visit(value);
        }
        if let Some(value) = self.pending_throw {
            visit(value);
        }
        if let Some(global) = self.global_object {
            visit(Value::from_object(global));
        }
        for binding in &self.globals {
            visit(binding.value);
        }
        for &value in self
            .hidden_globals
            .values()
            .chain(self.type_names.iter().flatten())
        {
            visit(value);
        }
        for &value in &self.native_objects {
            visit(value);
        }
        for value in self.host_roots.iter() {
            visit(value);
        }
        for job in self.microtasks.iter().chain(&self.host_microtasks) {
            job.visit(visit);
        }
        for upvalue in &self.open_upvals {
            if let Some(&value) = self.regs.get(upvalue.slot as usize) {
                visit(value);
            }
        }
    }

    /// Collects all VM roots for an explicit GC pass.
    pub fn collect_roots(&self) -> Vec<Value> {
        let mut roots = Vec::with_capacity(
            self.regs.len() + self.frames.len() + self.handle_stack.len() + self.globals.len(),
        );
        self.visit_roots(&mut |value| roots.push(value));
        roots
    }
