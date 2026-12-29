// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Wind alone in Wasm, for benchmarks: one realm that runs the scripts of a workload in order.

use std::cell::Cell;
use std::panic::AssertUnwindSafe;

use wasm_bindgen::prelude::*;
use wind::error::JsError as WindError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::{NativeFnPtr, Vm};

// The allocator of the shipped core, which decides peak memory and much of the speed.
// The memory profile hooks the default one instead, so it builds without this cfg.
#[cfg(shipped_allocator)]
#[allow(dead_code, unsafe_op_in_unsafe_fn, clippy::all)] // core lints it, in edition 2021
#[path = "../../core/src/small_alloc.rs"]
mod small_alloc;
#[cfg(shipped_allocator)]
#[allow(dead_code, unsafe_op_in_unsafe_fn, clippy::all)]
#[path = "../../core/src/swap_alloc.rs"]
mod swap_alloc;
#[cfg(shipped_allocator)]
#[allow(dead_code, unsafe_op_in_unsafe_fn, clippy::all)]
#[path = "../../core/src/talc_heap.rs"]
mod talc_heap;

#[cfg(shipped_allocator)]
#[global_allocator]
static ALLOCATOR: swap_alloc::SwapAlloc = swap_alloc::SwapAlloc;

// Nothing calls the setter. Core exports it too, and without it the linker would drop the
// checks of the memory budget, which every allocation of a page pays for.
#[cfg(shipped_allocator)]
mod allocator_exports {
    use super::swap_alloc;
    use wasm_bindgen::prelude::*;

    #[wasm_bindgen]
    pub fn ks_swap_alloc_stats() -> String {
        swap_alloc::stats_json()
    }

    #[wasm_bindgen]
    pub fn ks_set_swap_budget(bytes: f64) {
        swap_alloc::set_hook(Some(|| 0));
        swap_alloc::set_budget(bytes as usize);
    }
}

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = performance, js_name = now)]
    fn now() -> f64;
    #[wasm_bindgen(js_namespace = Date, js_name = now)]
    fn date_now() -> f64;
    #[wasm_bindgen(js_namespace = benchHost)]
    fn print(text: &str);
    #[wasm_bindgen(js_namespace = benchHost)]
    fn read_text(path: &str) -> String;
    #[wasm_bindgen(js_namespace = benchHost)]
    fn read_bytes(path: &str) -> Vec<u8>;
}

struct Host;

thread_local! {
    static RANDOM_STATE: Cell<u64> = const { Cell::new(0x9E37_79B9_7F4A_7C15) };
}

impl HostHooks<Vm> for Host {
    fn queues_microtasks(&self) -> bool {
        false
    }

    fn now_ms(&self) -> f64 {
        date_now()
    }

    /// xorshift64 from a fixed seed, so that every run of a workload does the same work.
    fn random_f64(&mut self) -> f64 {
        let mut state = RANDOM_STATE.get();
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        RANDOM_STATE.set(state);
        (state >> 11) as f64 / (1u64 << 53) as f64
    }
}

type Native = Result<Value, WindError>;

const BENCH_SEED: u64 = 0x57_49_4e_44_42_45_4e_43;

fn text(vm: &Vm, value: Option<&Value>) -> String {
    let id = value.and_then(|value| value.as_string());
    id.map(|id| String::from_utf16_lossy(&vm.heap.string_code_units(id)))
        .unwrap_or_default()
}

fn native_print(vm: &mut Vm, _: &mut dyn HostHooks<Vm>, _: Value, args: &[Value]) -> Native {
    print(&text(vm, args.first()));
    Ok(Value::UNDEFINED)
}

fn native_now(_: &mut Vm, _: &mut dyn HostHooks<Vm>, _: Value, _: &[Value]) -> Native {
    Ok(Value::from_number(now()))
}

fn native_read_text(vm: &mut Vm, _: &mut dyn HostHooks<Vm>, _: Value, args: &[Value]) -> Native {
    // Hands the owned String to the arena so large ASCII and mostly-ASCII files stay in place.
    // Shrinking first avoids carrying wasm-bindgen slack into the arena or pinning the heap.
    let mut content = read_text(&text(vm, args.first()));
    content.shrink_to_fit();
    let id = vm.heap.alloc_string(content);
    Ok(Value::from_string(id))
}

/// One character per byte, which the workload turns into a typed array.
fn native_read_bytes(vm: &mut Vm, _: &mut dyn HostHooks<Vm>, _: Value, args: &[Value]) -> Native {
    let content = read_bytes(&text(vm, args.first()));
    Ok(Value::from_string(vm.heap.alloc_latin1(&content)))
}

#[wasm_bindgen]
pub struct Session {
    engine: AssertUnwindSafe<wind::Engine>,
}

#[wasm_bindgen]
impl Session {
    #[allow(clippy::new_without_default)]
    #[wasm_bindgen(constructor)]
    pub fn new() -> Self {
        // A fixed seed keeps runs comparable; pages draw theirs from the platform CSPRNG.
        wind::set_seed_source(|| BENCH_SEED);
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
        // Pages defer functions above the shared threshold and preparse large sources.
        // Enabling the same threshold keeps benchmarks and nesting checks on that path.
        vm.enable_lazy_compilation(Vm::DEFAULT_LAZY_MIN_BYTES);
        Self {
            engine: AssertUnwindSafe(engine),
        }
    }

    /// Runs a script and its promise jobs. Returns the error of an uncaught exception.
    pub fn eval(&mut self, source: String, url: &str) -> Option<String> {
        let vm = &mut self.engine.realm_mut().vm;
        let result = vm
            .eval_source_named_owned(&mut Host, source, Some(url))
            .and_then(|value| wind::finish_job(vm, &mut Host, value, usize::MAX));
        let error = result.err()?;
        let stack = error.stack.as_deref().unwrap_or("").to_owned();
        Some(format!("{error}\n{stack}"))
    }

    pub fn collections(&mut self) -> f64 {
        self.engine.realm_mut().vm.heap.gc_count() as f64
    }

    pub fn lazy_compiled(&mut self) -> f64 {
        self.engine.realm_mut().vm.lazy_run_stats().1 as f64
    }
}
