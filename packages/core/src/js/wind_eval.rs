// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Wind evaluation context: snapshot realms, eval, microtask and fuel budgets, error text.
#![allow(dead_code)]

use std::fmt;

use wind::DefaultHost;
use wind::builtins::number_ops::number_to_string;
use wind::compiler::bytecode::source_text_from_string;
use wind::error::{ErrorKind, JsError};
use wind::host::{HostHandle, HostHooks};
use wind::realm::{Realm, RealmSnapshot};
use wind::value::{ChunkId, Value};
use wind::vm::{NativeFnPtr, PreparedScript, Vm};

/// Compiles and runs owned classic script `src` on one shared `SourceText` allocation.
/// Keeps `text` alive across the call so both compile and spanned runtime errors can read it.
pub(crate) fn eval_owned_script<H, E>(
    vm: &mut Vm,
    host: &mut H,
    src: String,
    url: Option<&str>,
    drain: impl FnOnce(&mut Vm, &mut H, Value) -> Result<(), JsError>,
    on_error: impl FnOnce(&JsError, Option<&str>) -> E,
) -> Result<Value, E>
where
    H: HostHooks<Vm>,
{
    let text = source_text_from_string(src);
    let prepared = match vm.prepare_script_shared(host, &text, url) {
        Ok(prepared) => prepared,
        Err(error) => return Err(on_error(&error, Some(&text))),
    };
    let chunk = match prepared {
        PreparedScript::Value(value) => {
            drop(text);
            return drain(vm, host, value)
                .map(|()| value)
                .map_err(|error| on_error(&error, None));
        }
        PreparedScript::Chunk(chunk) => chunk,
    };
    let outcome = vm
        .run_script_chunk(chunk, host)
        .and_then(|value| drain(vm, host, value).map(|()| value));
    outcome.map_err(|error| on_error(&error, Some(&text)))
}

/// Default maximum microtasks drained per evaluation.
pub const DEFAULT_MICROTASK_STEPS: usize = 4096;

pub use wind::vm::FUEL_EXHAUSTED_MESSAGE;

/// Error message returned when the microtask drain budget is reached.
pub const MICROTASK_BUDGET_MESSAGE: &str = "microtask budget exhausted";

/// Whether a realm is the top-level page or a lightweight same-origin iframe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RealmKind {
    /// Top-level page realm.
    Page,
    /// Lightweight same-origin iframe realm cloned from the shared snapshot.
    Iframe,
}

/// Deterministic evaluation budgets applied to forward calls of Wind's VM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EvalBudget {
    /// Native operations and backward jumps share one allowance, so calling a
    /// builtin cannot bypass it. Set to `u64::MAX` to disable fuel accounting.
    pub max_back_edge_steps: u64,
    /// Maximum microtasks drained per evaluation; reaching it reports exhaustion.
    pub max_microtask_steps: usize,
}

impl Default for EvalBudget {
    fn default() -> Self {
        Self {
            max_back_edge_steps: u64::MAX,
            max_microtask_steps: DEFAULT_MICROTASK_STEPS,
        }
    }
}

impl EvalBudget {
    /// Budget with no back-edge cap and no microtask cap.
    pub const UNLIMITED: Self = Self {
        max_back_edge_steps: u64::MAX,
        max_microtask_steps: usize::MAX,
    };

    /// Builds a bounded budget in deterministic back-edge and microtask steps.
    pub const fn limited(max_back_edge_steps: u64, max_microtask_steps: usize) -> Self {
        Self {
            max_back_edge_steps,
            max_microtask_steps,
        }
    }
}

/// Counters from the most recent evaluation or microtask drain.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EvalStats {
    /// Backward-edge fuel consumed by the last evaluation.
    pub fuel_used: u64,
    /// Microtasks drained by the last evaluation.
    pub microtask_steps: usize,
}

/// One Wind realm plus its host hooks and deterministic budget.
pub struct WindEvalContext<H: HostHooks<Vm> = DefaultHost> {
    realm: Realm,
    host: H,
    budget: EvalBudget,
    stats: EvalStats,
    kind: RealmKind,
}

impl WindEvalContext<DefaultHost> {
    /// Creates a top-level page realm from the shared snapshot.
    pub fn new() -> Result<Self, JsError> {
        Self::new_page()
    }

    /// Creates a top-level page realm from the shared snapshot.
    pub fn new_page() -> Result<Self, JsError> {
        Self::with_kind(RealmKind::Page)
    }

    /// Creates a lightweight iframe realm from the shared snapshot.
    pub fn new_iframe() -> Result<Self, JsError> {
        Self::with_kind(RealmKind::Iframe)
    }

    /// Creates a realm of `kind` from the shared snapshot.
    pub fn with_kind(kind: RealmKind) -> Result<Self, JsError> {
        Ok(Self::from_realm_with_host(Realm::new()?, DefaultHost, kind))
    }
}

impl<H: HostHooks<Vm>> WindEvalContext<H> {
    /// Creates a realm of `kind` over `host` from the shared snapshot.
    pub fn with_host(host: H, kind: RealmKind) -> Result<Self, JsError> {
        Ok(Self::from_realm_with_host(Realm::new()?, host, kind))
    }

    /// Creates a realm of `kind` over `host` by cloning `snapshot`.
    pub fn from_snapshot_with_host(snapshot: &RealmSnapshot, host: H, kind: RealmKind) -> Self {
        Self::from_realm_with_host(snapshot.instantiate(), host, kind)
    }

    /// Creates a realm of `kind` over `host` from an existing realm.
    /// The caller owns the realm and its host hooks for this context.
    pub fn from_realm_with_host(realm: Realm, host: H, kind: RealmKind) -> Self {
        Self {
            realm,
            host,
            budget: EvalBudget::default(),
            stats: EvalStats::default(),
            kind,
        }
    }

    /// Returns whether this context is a page or iframe realm.
    pub fn kind(&self) -> RealmKind {
        self.kind
    }

    /// Borrows the underlying realm.
    pub fn realm(&self) -> &Realm {
        &self.realm
    }

    /// Mutably borrows the underlying realm.
    pub fn realm_mut(&mut self) -> &mut Realm {
        &mut self.realm
    }

    /// Borrows the underlying VM.
    pub fn vm(&self) -> &Vm {
        &self.realm.vm
    }

    /// Mutably borrows the underlying VM.
    pub fn vm_mut(&mut self) -> &mut Vm {
        &mut self.realm.vm
    }

    /// Borrows the host hooks.
    pub fn host(&self) -> &H {
        &self.host
    }

    /// Mutably borrows the host hooks.
    pub fn host_mut(&mut self) -> &mut H {
        &mut self.host
    }

    /// Returns the active evaluation budget.
    pub fn budget(&self) -> EvalBudget {
        self.budget
    }

    /// Replaces the active evaluation budget.
    pub fn set_budget(&mut self, budget: EvalBudget) {
        self.budget = budget;
    }

    /// Returns counters from the most recent evaluation or drain.
    pub fn stats(&self) -> EvalStats {
        self.stats
    }

    /// Compiles `source`, runs it, and drains microtasks under budget.
    pub fn eval_script_cached(&mut self, source: &str, is_module: bool) -> Result<Value, JsError> {
        self.stats = EvalStats::default();
        self.run_with_fuel(|ctx| ctx.eval_script_inner(source, is_module))
    }

    /// Evaluates a classic script.
    pub fn eval_script(&mut self, source: &str) -> Result<Value, JsError> {
        self.eval_script_cached(source, false)
    }

    /// Drains queued promise and `queueMicrotask` jobs under the active budget.
    pub fn drain_microtasks(&mut self) -> Result<usize, JsError> {
        self.stats = EvalStats::default();
        let outcome = self.run_with_fuel(|ctx| ctx.drain_microtasks_inner(Value::UNDEFINED));
        if let Ok(&steps) = outcome.as_ref() {
            self.stats.microtask_steps = steps;
        }
        outcome
    }

    /// Declares a global binding holding `value`.
    pub fn register_global(&mut self, name: &str, value: Value) {
        let atom = self.realm.vm.intern(name);
        self.realm.vm.declare_global_of(atom, value, true);
    }

    /// Registers a native function as a global binding and returns its callable value.
    pub fn register_native_global(&mut self, name: &str, func: NativeFnPtr) -> Value {
        let atom = self.realm.vm.intern(name);
        let native = self.realm.vm.register_native(atom, func);
        self.realm.vm.declare_global_of(atom, native, true);
        native
    }

    /// Allocates a host object for `handle` and declares it as `name`.
    pub fn register_host_global(
        &mut self,
        name: &str,
        handle: HostHandle,
        callable: bool,
    ) -> Value {
        let value = self.realm.vm.alloc_host_object(handle, callable);
        self.register_global(name, value);
        value
    }

    /// Looks up a global binding value by name.
    pub fn global_value(&mut self, name: &str) -> Option<Value> {
        let atom = self.realm.vm.intern(name);
        self.realm.vm.global_value_of(atom)
    }

    /// Formats a value with ECMAScript `ToString` semantics.
    pub fn value_to_string(&mut self, value: Value) -> Result<String, JsError> {
        if let Some(int) = value.as_i32() {
            return Ok(int.to_string());
        }
        if value.is_f64() {
            return Ok(number_to_string(value.as_f64_unchecked(), 10));
        }
        if let Some(flag) = value.as_bool() {
            return Ok(if flag { "true" } else { "false" }.to_owned());
        }
        if value.is_undefined() {
            return Ok("undefined".to_owned());
        }
        if value.is_null() {
            return Ok("null".to_owned());
        }
        if let Some(id) = value.as_string() {
            let units = self.realm.vm.heap.string_code_units(id);
            return Ok(String::from_utf16_lossy(&units));
        }
        self.stringify_via_builtin(value)
    }

    fn stringify_via_builtin(&mut self, value: Value) -> Result<String, JsError> {
        let Some(ctor) = self.global_value("String") else {
            return Err(JsError::new(
                ErrorKind::InternalError,
                "global String is missing",
            ));
        };
        let out = self
            .realm
            .vm
            .call_value(ctor, Value::UNDEFINED, &[value], &mut self.host)?;
        let Some(id) = out.as_string() else {
            return Err(JsError::new(
                ErrorKind::TypeError,
                "String() did not return a string",
            ));
        };
        let units = self.realm.vm.heap.string_code_units(id);
        Ok(String::from_utf16_lossy(&units))
    }

    fn eval_script_inner(&mut self, source: &str, is_module: bool) -> Result<Value, JsError> {
        let chunk = self.compile_direct(source, is_module)?;
        let this = self
            .realm
            .vm
            .global_object
            .map_or(Value::UNDEFINED, Value::from_object);
        let value = self
            .realm
            .vm
            .execute_chunk(chunk, this, &[], &mut self.host)?;
        let steps = self.drain_microtasks_inner(value)?;
        self.stats.microtask_steps = steps;
        Ok(value)
    }

    fn compile_direct(&mut self, source: &str, is_module: bool) -> Result<ChunkId, JsError> {
        let vm = &mut self.realm.vm;
        let first = vm.chunks().mark();
        let chunk = if is_module {
            let program =
                wind::parser::parse_module_with_proposals(source, &mut vm.atoms, vm.proposals)?;
            vm.compile_module(&program)?
        } else {
            let program = wind::parser::parse_script_with_proposals(
                source,
                &mut vm.atoms,
                false,
                vm.proposals,
            )?;
            vm.compile_script(&program, false)?
        };
        vm.attach_source(first, source);
        Ok(chunk)
    }

    fn drain_microtasks_inner(&mut self, result: Value) -> Result<usize, JsError> {
        let limit = self.budget.max_microtask_steps;
        let steps = wind::finish_job(&mut self.realm.vm, &mut self.host, result, limit)?;
        if steps >= limit {
            return Err(budget_error(MICROTASK_BUDGET_MESSAGE));
        }
        Ok(steps)
    }

    fn run_with_fuel<T>(
        &mut self,
        run: impl FnOnce(&mut Self) -> Result<T, JsError>,
    ) -> Result<T, JsError> {
        let saved = self.realm.vm.fuel;
        let budget = self.budget.max_back_edge_steps;
        self.realm.vm.reset_fuel(budget);
        let result = run(self);
        let remaining = self.realm.vm.fuel;
        if !self.realm.vm.is_terminated() {
            self.realm.vm.reset_fuel(saved);
        }
        self.stats.fuel_used = if budget == u64::MAX {
            0
        } else {
            budget.saturating_sub(remaining)
        };
        result
    }
}

#[cold]
fn budget_error(message: &str) -> JsError {
    JsError::new(ErrorKind::InternalError, message)
}

/// Returns `true` when `error` reports either deterministic budget exhaustion.
pub fn is_budget_exhausted(error: &JsError) -> bool {
    error.kind == ErrorKind::InternalError
        && (error.message == FUEL_EXHAUSTED_MESSAGE || error.message == MICROTASK_BUDGET_MESSAGE)
}

/// Returns the ECMAScript error class name for `kind`. JavaScript has no `InternalError`.
pub fn error_kind_name(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::Error | ErrorKind::InternalError => "Error",
        ErrorKind::SyntaxError => "SyntaxError",
        ErrorKind::TypeError => "TypeError",
        ErrorKind::ReferenceError => "ReferenceError",
        ErrorKind::RangeError => "RangeError",
        ErrorKind::UriError => "URIError",
        ErrorKind::EvalError => "EvalError",
        ErrorKind::AggregateError => "AggregateError",
    }
}

/// Structured name, message, and stack for a Wind error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormattedError {
    /// ECMAScript error class name.
    pub name: String,
    /// Error message text.
    pub message: String,
    /// Multi-line stack text, starting with `Name: message`.
    pub stack: String,
}

impl FormattedError {
    /// Formats `error` from its class name and message.
    pub fn from_js_error(error: &JsError) -> Self {
        let name = error_kind_name(error.kind).to_owned();
        let message = error.message.clone();
        let stack = if message.is_empty() {
            name.clone()
        } else {
            format!("{name}: {message}")
        };
        Self {
            name,
            message,
            stack,
        }
    }

    /// Formats `error` and appends the source location when `error.span` is present.
    pub fn at_source(error: &JsError, source: &str, url: &str) -> Self {
        let mut formatted = Self::from_js_error(error);
        if let Some(span) = error.span {
            let (line, column) = line_column(source, span.start as usize);
            formatted
                .stack
                .push_str(&format!("\n    at {url}:{line}:{column}"));
        }
        formatted
    }
}

impl fmt::Display for FormattedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.stack)
    }
}

/// Formats a Wind error as `Name: message`.
pub fn format_js_error(error: &JsError) -> String {
    FormattedError::from_js_error(error).stack
}

/// Formats a Wind error and appends `at <url>:<line>:<column>` for spanned errors.
pub fn format_js_error_at(error: &JsError, source: &str, url: &str) -> String {
    FormattedError::at_source(error, source, url).stack
}

pub(crate) fn line_column(source: &str, offset: usize) -> (usize, usize) {
    let bytes = source.as_bytes();
    let end = offset.min(bytes.len());
    let mut line = 1usize;
    let mut line_start = 0usize;
    for (index, &byte) in bytes[..end].iter().enumerate() {
        if byte == b'\n' {
            line += 1;
            line_start = index + 1;
        }
    }
    let column = source
        .get(line_start..end)
        .map_or(end - line_start, |text| text.chars().count())
        + 1;
    (line, column)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wind::atom::Atom;

    fn native_increment(
        _vm: &mut Vm,
        _host: &mut dyn HostHooks<Vm>,
        _this: Value,
        args: &[Value],
    ) -> Result<Value, JsError> {
        let value = args.first().and_then(|value| value.as_i32()).unwrap_or(0);
        Ok(Value::from_i32(value + 1))
    }

    struct EchoHost {
        reads: usize,
    }

    impl HostHooks<Vm> for EchoHost {
        fn host_get_prop(
            &mut self,
            _vm: &mut Vm,
            _h: HostHandle,
            _recv: Value,
            _key: Atom,
        ) -> Result<Value, JsError> {
            self.reads += 1;
            Ok(Value::from_i32(77))
        }
    }

    #[test]
    fn page_and_iframe_realms_are_independent_and_instantiate_fast() {
        let mut page = WindEvalContext::new_page().expect("page");
        page.eval_script("var sharedName = 7; 0")
            .expect("page write");
        let mut iframe = WindEvalContext::new_iframe().expect("iframe");
        assert_eq!(iframe.kind(), RealmKind::Iframe);
        let missing = iframe.eval_script("typeof sharedName").expect("typeof");
        assert_eq!(iframe.value_to_string(missing).expect("text"), "undefined");
        let own = iframe
            .eval_script("var sharedName = 9; sharedName")
            .expect("iframe write");
        assert_eq!(own.as_i32(), Some(9));
        let see_page = page.eval_script("sharedName").expect("page read");
        assert_eq!(see_page.as_i32(), Some(7));
        let snapshot = RealmSnapshot::shared().expect("snapshot");
        let mut samples = Vec::with_capacity(51);
        for _ in 0..51 {
            let start = std::time::Instant::now();
            let realm = std::hint::black_box(snapshot.instantiate());
            samples.push(start.elapsed().as_nanos());
            drop(realm);
        }
        samples.sort_unstable();
        let median = samples[25];
        eprintln!("wind realm instantiate median {median} ns");
        assert!(median < 5_000_000, "instantiate median {median} ns");
    }

    #[test]
    fn value_to_string_formats_primitives_and_objects() {
        let mut ctx = WindEvalContext::new().expect("context");
        let cases = [
            ("1 + 1", "2"),
            ("'héllo'", "héllo"),
            ("true", "true"),
            ("null", "null"),
            ("undefined", "undefined"),
            ("({ toString() { return 'custom'; } })", "custom"),
        ];
        for (source, expected) in cases {
            let value = ctx.eval_script(source).expect("eval");
            let text = ctx.value_to_string(value).expect("string");
            assert_eq!(text, expected, "source {source}");
        }
    }

    #[test]
    fn finalizers_run_after_microtasks_and_can_queue_more() {
        let mut ctx = WindEvalContext::new().expect("context");
        ctx.eval_script(
            "var log = []; var registry = new FinalizationRegistry(held => { \
                log.push(held); queueMicrotask(() => log.push('after')); \
            }); (function () { registry.register({}, 'cleanup'); })();",
        )
        .expect("register");
        ctx.vm_mut().collect_garbage(&mut DefaultHost);
        ctx.eval_script("queueMicrotask(() => log.push('before'))")
            .expect("checkpoint");
        let value = ctx.eval_script("log.join()").expect("log");
        assert_eq!(
            ctx.value_to_string(value).expect("string"),
            "before,cleanup,after"
        );
    }

    #[test]
    fn microtasks_drain_and_respect_budget() {
        let mut ctx = WindEvalContext::new().expect("context");
        let src = "var hits = 0; \
                   for (let i = 0; i < 3; i++) { \
                     Promise.resolve(i).then(() => { hits++; }); \
                   } hits";
        let before = ctx.eval_script(src).expect("schedule");
        assert_eq!(before.as_i32(), Some(0));
        let after = ctx.eval_script("hits").expect("settled");
        assert_eq!(after.as_i32(), Some(3));
        assert_eq!(ctx.drain_microtasks().expect("empty drain"), 0);
        let mut limited = WindEvalContext::new().expect("limited");
        limited.set_budget(EvalBudget::limited(u64::MAX, 2));
        let src = "var hits = 0; \
                   for (let i = 0; i < 5; i++) { \
                     queueMicrotask(() => { hits++; }); \
                   } 0";
        let error = limited.eval_script(src).expect_err("microtask budget");
        assert_eq!(error.kind, ErrorKind::InternalError);
        assert_eq!(error.message, MICROTASK_BUDGET_MESSAGE);
        assert!(is_budget_exhausted(&error));
        assert_eq!(format_js_error(&error), "Error: microtask budget exhausted");
        limited.set_budget(EvalBudget::default());
        assert_eq!(
            limited.eval_script("1 + 1").expect("recover").as_i32(),
            Some(2)
        );
    }

    #[test]
    fn native_fuel_is_scoped_to_one_evaluation() {
        let mut ctx = WindEvalContext::new().expect("context");
        ctx.set_budget(EvalBudget::limited(1, DEFAULT_MICROTASK_STEPS));
        for _ in 0..2 {
            ctx.eval_script("'a'.repeat(31)").expect("fresh allowance");
        }
        let err = ctx
            .eval_script("'a'.repeat(16); 'x'.repeat(16)")
            .expect_err("spent");
        assert!(is_budget_exhausted(&err));
        assert_eq!(ctx.stats().fuel_used, 1);
    }

    #[test]
    fn back_edge_fuel_budget_exhausts_loops_deterministically() {
        let mut ctx = WindEvalContext::new().expect("context");
        ctx.set_budget(EvalBudget::limited(10, DEFAULT_MICROTASK_STEPS));
        let straight = ctx.eval_script("1 + 1").expect("no back edge");
        assert_eq!(straight.as_i32(), Some(2));
        let src = "{ let total = 0; for (let i = 0; i < 1000; i++) total += i; total }";
        let error = ctx.eval_script(src).expect_err("fuel budget");
        assert_eq!(error.kind, ErrorKind::InternalError);
        assert_eq!(error.message, FUEL_EXHAUSTED_MESSAGE);
        assert!(is_budget_exhausted(&error));
        assert_eq!(ctx.stats().fuel_used, 10);
        assert_eq!(
            format_js_error(&error),
            format!("Error: {FUEL_EXHAUSTED_MESSAGE}")
        );
        ctx.set_budget(EvalBudget::default());
        let done = ctx.eval_script(src).expect("unbounded loop");
        assert_eq!(done.as_i32(), Some(499_500));
    }

    #[test]
    fn host_globals_register_constants_natives_and_host_objects() {
        let mut ctx = WindEvalContext::new().expect("context");
        ctx.register_global("seed", Value::from_i32(9));
        assert_eq!(ctx.global_value("seed").and_then(|v| v.as_i32()), Some(9));
        assert!(ctx.global_value("missingGlobal").is_none());
        let native = ctx.register_native_global("inc", native_increment);
        assert!(native.is_object());
        assert_eq!(
            ctx.eval_script("inc(41)").expect("native").as_i32(),
            Some(42)
        );
        let host = ctx.register_host_global("doc", HostHandle::new(7), false);
        assert!(host.is_object());
        let kind = ctx.eval_script("typeof doc").expect("host typeof");
        assert_eq!(ctx.value_to_string(kind).expect("text"), "object");
    }

    #[test]
    fn hidden_globals_are_found_by_engine_helpers_and_ignore_page_writes() {
        let names = [
            "__ks_async_func_proto",
            "__ks_generator_func_proto",
            "__ks_async_gen_func_proto",
            "__ks_intl_number_format",
            "__ks_intl_date_time_format",
        ];
        let writers = [
            "let {name} = 1; 0",
            "var {name} = 1; 0",
            "{name} = 1; 0",
            "Object.defineProperty(globalThis, '{name}', { value: 1 }); 0",
        ];
        for (index, name) in names.into_iter().enumerate() {
            for writer in writers {
                let mut ctx = WindEvalContext::new_page().expect("page");
                if index >= 3 {
                    ctx.register_global(name, Value::from_i32(9));
                }
                let atom = ctx.vm_mut().intern(name);
                let original = ctx.vm().hidden_global(atom).expect(name);
                let found = ctx.global_value(name).expect("engine finds hidden global");
                assert_eq!(found.to_bits(), original.to_bits(), "{name}");
                let typeof_value = ctx.eval_script(&format!("typeof {name}")).expect("typeof");
                assert_eq!(
                    ctx.value_to_string(typeof_value).expect("text"),
                    "undefined",
                    "{name}"
                );
                let read = ctx
                    .eval_script(name)
                    .expect_err("page cannot read hidden name");
                assert_eq!(read.kind, ErrorKind::ReferenceError, "{name}");
                let source = writer.replace("{name}", name);
                ctx.eval_script(&source).expect("page write");
                let after = ctx.vm().hidden_global(atom).expect("hidden global kept");
                assert_eq!(after.to_bits(), original.to_bits(), "{name} after {source}");
                let still = ctx
                    .global_value(name)
                    .expect("engine still finds hidden global");
                assert_eq!(still.to_bits(), original.to_bits(), "{name} after {source}");
            }
        }
        let mut ctx = WindEvalContext::new_page().expect("page");
        let native = ctx.register_native_global("__ks_probe_native", native_increment);
        assert!(native.is_object());
        let atom = ctx.vm_mut().intern("__ks_probe_native");
        assert_eq!(
            ctx.vm().hidden_global(atom).map(Value::to_bits),
            Some(native.to_bits())
        );
        assert!(ctx.global_value("__ks_probe_native").is_some());
    }

    #[test]
    fn host_operations_route_through_custom_host() {
        let mut ctx = WindEvalContext::with_host(EchoHost { reads: 0 }, RealmKind::Page)
            .expect("host context");
        ctx.register_host_global("doc", HostHandle::new(5), false);
        let value = ctx.eval_script("doc.answer").expect("host read");
        assert_eq!(value.as_i32(), Some(77));
        assert_eq!(ctx.host().reads, 1);
        assert_eq!(ctx.host_mut().reads, 1);
        assert!(!ctx.vm().globals.is_empty());
        assert_eq!(ctx.realm().vm.globals.len(), ctx.vm().globals.len());
    }

    #[test]
    fn errors_format_name_message_and_stack_with_source_location() {
        let mut ctx = WindEvalContext::new().expect("context");
        let error = ctx
            .eval_script("throw new TypeError('boom')")
            .expect_err("throws");
        assert_eq!(error.kind, ErrorKind::TypeError);
        assert_eq!(error.message, "boom");
        assert!(!is_budget_exhausted(&error));
        let formatted = FormattedError::from_js_error(&error);
        assert_eq!(formatted.name, "TypeError");
        assert_eq!(formatted.message, "boom");
        assert_eq!(formatted.stack, "TypeError: boom");
        assert_eq!(formatted.to_string(), "TypeError: boom");
        let source = "let x = 1;\nfunction (";
        let syntax = ctx.eval_script(source).expect_err("syntax");
        assert_eq!(syntax.kind, ErrorKind::SyntaxError);
        assert!(syntax.span.is_some());
        let located = FormattedError::at_source(&syntax, source, "page.js");
        assert!(located.stack.starts_with("SyntaxError: "));
        assert!(
            located.stack.contains("\n    at page.js:2:"),
            "stack: {}",
            located.stack
        );
        assert_eq!(
            format_js_error_at(&syntax, source, "page.js"),
            located.stack
        );
        let plain = ctx.eval_script("throw 'plain'").expect_err("string throw");
        assert_eq!(plain.kind, ErrorKind::Error);
        assert_eq!(format_js_error(&plain), "Error: plain");
        assert_eq!(ctx.eval_script("2 * 3").expect("control").as_i32(), Some(6));
    }

    #[test]
    fn eval_owned_script_formats_spanned_runtime_errors_over_64kib_without_functions() {
        let mut ctx = WindEvalContext::new().expect("context");
        let pad = "// filler line for lone-source threshold\n".repeat(1700);
        let url = "https://example.test/large.js";
        let src = format!("{pad}null.x;");
        let before = ctx.vm().chunks().len();
        let formatted = eval_owned_script(
            ctx.vm_mut(),
            &mut DefaultHost,
            src,
            Some(url),
            |_, _, _| Ok(()),
            |error, source| {
                assert!(error.span.is_some());
                match source {
                    Some(text) => FormattedError::at_source(error, text, url),
                    None => FormattedError::from_js_error(error),
                }
            },
        )
        .expect_err("null dereference");
        assert_eq!(formatted.name, "TypeError");
        assert!(formatted.stack.ends_with(&format!("\n    at {url}:1701:1")));
        assert!(ctx.vm().chunks().len() > before);
        for index in before..ctx.vm().chunks().len() {
            let id = ChunkId::new(std::num::NonZeroU32::new((index + 1) as u32).unwrap());
            assert!(ctx.vm().chunk_script_source(id).is_none());
        }
        let mut src_fn = format!("function keep() {{ return 1; }}\n{pad}null.x;");
        src_fn.shrink_to_fit();
        let ptr = src_fn.as_ptr();
        let before_fn = ctx.vm().chunks().len();
        let formatted = eval_owned_script(
            ctx.vm_mut(),
            &mut DefaultHost,
            src_fn,
            Some(url),
            |_, _, _| Ok(()),
            |error, source| {
                assert!(error.span.is_some());
                match source {
                    Some(text) => FormattedError::at_source(error, text, url),
                    None => FormattedError::from_js_error(error),
                }
            },
        )
        .expect_err("null dereference with function");
        assert_eq!(formatted.name, "TypeError");
        assert!(formatted.stack.ends_with(&format!("\n    at {url}:1702:1")));
        assert!(ctx.vm().chunks().len() > before_fn);
        for index in before_fn..ctx.vm().chunks().len() {
            let id = ChunkId::new(std::num::NonZeroU32::new((index + 1) as u32).unwrap());
            assert!(ctx
                .vm()
                .chunk_script_source(id)
                .is_some_and(|text| text.as_ptr() == ptr));
        }
    }
}
