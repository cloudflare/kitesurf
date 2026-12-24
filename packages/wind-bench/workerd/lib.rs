// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runs one benchmark script on Wind, built and post-processed as the shipped core is.

use wasm_bindgen::prelude::*;
use wind::error::JsError as WindError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::{NativeFnPtr, Vm};

// Copied by zoo/build.sh from the revision under test, so that peak memory is the product's.
// A revision without these files leaves the cfg unset and gets the default allocator.
#[cfg(shipped_allocator)]
mod small_alloc;
#[cfg(shipped_allocator)]
#[allow(unsafe_op_in_unsafe_fn)] // core is edition 2021, which does not lint for this
mod swap_alloc;
#[cfg(talc_heap)]
mod talc_heap;

#[cfg(shipped_allocator)]
#[global_allocator]
static ALLOCATOR: swap_alloc::SwapAlloc = swap_alloc::SwapAlloc;

// Nothing here calls these, so the budget stays off, as on a page without memory pressure.
// Core exports them too, and without them LTO could drop checks that the product pays for.
#[cfg(shipped_allocator)]
mod allocator_exports {
    use super::swap_alloc;
    use wasm_bindgen::prelude::*;

    fn no_round() -> usize {
        0
    }

    #[wasm_bindgen]
    pub fn ks_swap_alloc_stats() -> String {
        swap_alloc::stats_json()
    }

    #[wasm_bindgen]
    pub fn ks_swap_alloc_reset_peak_window() {
        swap_alloc::reset_peak_window();
    }

    #[wasm_bindgen]
    pub fn ks_set_swap_budget(bytes: f64) {
        swap_alloc::set_hook(Some(no_round));
        swap_alloc::set_budget(if bytes > 0.0 {
            bytes as usize
        } else {
            usize::MAX
        });
    }
}

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = console)]
    fn log(text: &str);
    #[wasm_bindgen(js_namespace = Date)]
    fn now() -> f64;
    #[wasm_bindgen(js_namespace = Math)]
    fn random() -> f64;
    #[wasm_bindgen(js_namespace = performance, js_name = now)]
    fn precise_now() -> f64;
    #[wasm_bindgen(js_namespace = benchHost, js_name = print)]
    fn bench_print(text: &str);
    #[wasm_bindgen(js_namespace = benchHost)]
    fn read_text(path: &str) -> String;
    #[wasm_bindgen(js_namespace = benchHost)]
    fn read_bytes(path: &str) -> Vec<u8>;
}

struct Host;

impl HostHooks<Vm> for Host {
    fn now_ms(&self) -> f64 {
        now()
    }

    fn random_f64(&mut self) -> f64 {
        random()
    }
}

fn print(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, WindError> {
    for value in args {
        if let Some(id) = value.as_string() {
            log(&String::from_utf16_lossy(&vm.heap.string_code_units(id)));
        }
    }
    Ok(Value::UNDEFINED)
}

/// Evaluates `source` in a fresh realm; the script reports through `print`.
#[wasm_bindgen]
pub fn run(source: &str) -> Option<String> {
    let mut engine = wind::Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let atom = vm.atoms.intern("print");
    let function = vm.register_native(atom, print);
    vm.declare_global(atom, function, true);
    // Pages always run with a finite budget, which adds work to every loop back edge.
    // An unlimited one would skip that work and report a speed nobody gets.
    vm.reset_fuel(1 << 60);
    // build.sh puts the LAZY_MIN_BYTES of the measured revision here (LAZY_MIN_BYTES in
    // packages/core). Without that, programs that load much code were measured as nobody runs them.
    vm.enable_lazy_compilation(512);
    vm.eval_source(source, &mut Host)
        .and_then(|_| wind::builtins::promise::drain_microtasks(vm, &mut Host, usize::MAX))
        .err()
        .map(|error| error.to_string())
}

type Native = Result<Value, WindError>;

fn text(vm: &Vm, value: Option<&Value>) -> String {
    let id = value.and_then(|value| value.as_string());
    id.map(|id| String::from_utf16_lossy(&vm.heap.string_code_units(id)))
        .unwrap_or_default()
}

fn native_print(vm: &mut Vm, _: &mut dyn HostHooks<Vm>, _: Value, args: &[Value]) -> Native {
    bench_print(&text(vm, args.first()));
    Ok(Value::UNDEFINED)
}

fn native_now(_: &mut Vm, _: &mut dyn HostHooks<Vm>, _: Value, _: &[Value]) -> Native {
    Ok(Value::from_number(precise_now()))
}

fn native_read_text(vm: &mut Vm, _: &mut dyn HostHooks<Vm>, _: Value, args: &[Value]) -> Native {
    let content = read_text(&text(vm, args.first()));
    let id = if content.is_ascii() {
        vm.heap.alloc_latin1(content.as_bytes())
    } else {
        let units: Vec<u16> = content.encode_utf16().collect();
        vm.heap.alloc_utf16(&units)
    };
    Ok(Value::from_string(id))
}

/// One character per byte, which the workload turns into a typed array.
fn native_read_bytes(vm: &mut Vm, _: &mut dyn HostHooks<Vm>, _: Value, args: &[Value]) -> Native {
    let content = read_bytes(&text(vm, args.first()));
    Ok(Value::from_string(vm.heap.alloc_latin1(&content)))
}

#[wasm_bindgen]
pub struct Session {
    engine: std::panic::AssertUnwindSafe<wind::Engine>,
}

#[wasm_bindgen]
impl Session {
    #[allow(clippy::new_without_default)]
    #[wasm_bindgen(constructor)]
    pub fn new() -> Self {
        let mut engine = wind::Engine::new().expect("engine");
        let vm = &mut engine.realm_mut().vm;
        let natives: [(&str, NativeFnPtr); 4] = [
            ("__print", native_print),
            ("__now", native_now),
            ("__readText", native_read_text),
            ("__readBytes", native_read_bytes),
        ];
        for (name, function) in natives {
            let atom = vm.atoms.intern(name);
            let function = vm.register_native(atom, function);
            vm.declare_global(atom, function, true);
        }
        // Pages run with a finite budget, which adds work to every loop back edge. Without
        // one the benchmark would report a speed that no page gets.
        vm.reset_fuel(1 << 60);
        // build.sh puts the LAZY_MIN_BYTES of the measured revision here (LAZY_MIN_BYTES in
        // packages/core). Without that, programs that load much code were measured as nobody runs them.
        vm.enable_lazy_compilation(512);
        Self { engine: std::panic::AssertUnwindSafe(engine) }
    }

    /// Runs a script and its promise jobs. Returns the error of an uncaught exception.
    pub fn eval(&mut self, source: &str, url: &str) -> Option<String> {
        let vm = &mut self.engine.realm_mut().vm;
        let result = vm
            .eval_source_named(&mut Host, source, Some(url))
            .and_then(|value| wind::finish_job(vm, &mut Host, value, usize::MAX));
        let error = result.err()?;
        let stack = error.stack.as_deref().unwrap_or("").to_owned();
        Some(format!("{error}\n{stack}"))
    }

    pub fn collections(&mut self) -> f64 {
        self.engine.realm_mut().vm.heap.gc_count() as f64
    }
}
