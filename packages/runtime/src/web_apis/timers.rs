// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Timer, animation frame, idle callback and microtask scheduling.

use std::cell::Cell;
use std::collections::HashMap;

use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::{Vm, is_callable};

use crate::state::{TimerEntry, TimerQueue, type_error, with_state, with_state_mut};

use super::helpers::{
    arg, define_prop, get_prop_named, global_object_value, new_object_with_proto, promise_resolve,
    registry_get, value_to_number,
};
use super::platform::PERF_CLOCK_STEP_MS;

// ---------------------------------------------------------------------------
// Timers and task scheduling
// ---------------------------------------------------------------------------

pub(super) fn timer_schedule(
    vm: &mut Vm,
    delay: f64,
    interval: Option<f64>,
    callback: Value,
    args: Vec<Value>,
    is_raf: bool,
) -> Value {
    if let Some(sid) = callback.as_string() {
        let source = vm.heap.string_lossy(sid).unwrap_or_default();
        if !crate::script_gate::allowed(crate::script_gate::TIMER, &source, None) {
            return Value::from_u32(0);
        }
    }
    if is_raf {
        tick_animations();
    }
    let id = with_state_mut(|s| s.timers.schedule(delay, interval, callback, args, is_raf));
    Value::from_u32(id)
}

pub(super) fn timer_delay(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value]) -> f64 {
    let value = arg(args, 1);
    if value.is_undefined() {
        return 0.0;
    }
    value_to_number(vm, host, value).unwrap_or(0.0).max(0.0)
}

pub(super) fn timer_args(args: &[Value]) -> Vec<Value> {
    args.get(2..).unwrap_or(&[]).to_vec()
}

pub(super) fn set_timeout(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let callback = arg(args, 0);
    let delay = timer_delay(vm, host, args);
    Ok(timer_schedule(
        vm,
        delay,
        None,
        callback,
        timer_args(args),
        false,
    ))
}

pub(super) fn set_interval(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let callback = arg(args, 0);
    let delay = timer_delay(vm, host, args).max(4.0);
    Ok(timer_schedule(
        vm,
        delay,
        Some(delay),
        callback,
        timer_args(args),
        false,
    ))
}

pub(super) fn clear_timer(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if let Some(id) = arg(args, 0).as_i32() {
        if id > 0 {
            with_state_mut(|s| s.timers.cancel(id as u32));
        }
    } else if let Some(f) = arg(args, 0).as_f64()
        && f > 0.0
        && f.is_finite()
    {
        with_state_mut(|s| s.timers.cancel(f as u32));
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn request_animation_frame(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let callback = arg(args, 0);
    Ok(timer_schedule(vm, 16.0, None, callback, Vec::new(), true))
}

pub(super) fn cancel_animation_frame(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    clear_timer(vm, host, this, args)
}

pub(super) fn idle_deadline_time_remaining(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_number(50.0))
}

pub(super) fn request_idle_callback(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let callback = arg(args, 0);
    Ok(timer_schedule(
        vm,
        1.0,
        Some(-1.0),
        callback,
        Vec::new(),
        false,
    ))
}

pub(super) fn cancel_idle_callback(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    clear_timer(vm, host, this, args)
}

pub(super) fn queue_microtask_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let callback = arg(args, 0);
    if !is_callable(vm, callback) {
        return Err(type_error("queueMicrotask callback is not callable"));
    }
    let resolved = promise_resolve(vm, host, Value::UNDEFINED)?;
    let then = get_prop_named(vm, host, resolved, "then")?;
    vm.call_value(then, resolved, &[callback], host)?;
    Ok(Value::UNDEFINED)
}

/// Maximum virtual clock advance during one timer drain, so long timeouts (e.g. webpack's
/// 120 s chunk timeout) do not fire during page load.
pub const MAX_TIMER_ADVANCE_MS: f64 = 2000.0;

/// Maximum requestAnimationFrame callbacks one clock-advancing drain may run.
const MAX_RAF_PER_DRAIN: usize = 2;

/// Maximum microtasks drained in a single microtask checkpoint (bounds infinite promise loops
/// while letting large promise_test suites like WPT wasm/core drain in one turn).
const MAX_MICROTASKS_PER_CHECKPOINT: usize = 200_000;

/// Maximum requestIdleCallback callbacks one drain may run before yielding.
const MAX_IDLE_PER_DRAIN: usize = 8;

/// Maximum timer callbacks one drain may fire so self-rescheduling setTimeout(0) loops yield.
const MAX_TIMERS_PER_DRAIN: usize = 64;

/// Maximum times one repeating setInterval ID may fire in a single drain call.
/// Eight fires let a 200 ms interval finish five cycles within a 1000 ms drain while
/// still bounding 4 ms runaway intervals far below the clock budget.
const MAX_INTERVAL_FIRES_PER_DRAIN: usize = 8;

thread_local! {
    static IN_LOAD_PAGE: Cell<bool> = const { Cell::new(false) };
}

pub(crate) struct LoadPageAnimGuard {
    previous: bool,
}

impl LoadPageAnimGuard {
    pub(crate) fn enter() -> Self {
        let previous = IN_LOAD_PAGE.with(|flag| flag.replace(true));
        Self { previous }
    }
}

impl Drop for LoadPageAnimGuard {
    fn drop(&mut self) {
        IN_LOAD_PAGE.with(|flag| flag.set(self.previous));
    }
}

pub fn tick_animations() {
    if IN_LOAD_PAGE.with(Cell::get) {
        return;
    }
    with_state_mut(|s| {
        if s.ready_state != "complete" {
            return;
        }
        let now_s = s.timers.now_ms / 1000.0;
        if (now_s - s.page.animation_time_s).abs() < 1e-9 {
            return;
        }
        s.page.animation_time_s = now_s;
        if !s.page.doc.has_active_animations() {
            return;
        }
        s.page.doc.resolve_styles_at(now_s);
        s.page
            .layout
            .layout_document_incremental(&mut s.page.doc, &mut s.page.text);
        s.page.layout_dirty = false;
        s.page.layout_runs += 1;
        s.page.mark_mutated();
    });
}

fn advance_idle_clock(base_now: f64, max_advance_ms: f64) {
    with_state_mut(|s| {
        if s.page.doc.has_active_animations() {
            return;
        }
        let horizon = base_now + MAX_TIMER_ADVANCE_MS.max(max_advance_ms);
        let pending =
            s.timers.entries.iter().any(|e| {
                !e.cancelled && !e.is_raf && e.interval_ms.is_none() && e.due_ms <= horizon
            });
        if !pending {
            return;
        }
        let limit = base_now + max_advance_ms.max(0.0);
        if s.timers.now_ms < limit {
            s.timers.now_ms = limit;
        }
    });
}

/// Pops the earliest eligible timer like `TimerQueue::pop_next`, skipping deferred rAF entries,
/// rAF callbacks queued after the drain snapshot, and capped repeating intervals.
fn pop_next_drain_entry(
    timers: &mut TimerQueue,
    advance_clock: bool,
    max_advance_ms: f64,
    allow_raf: bool,
    allow_idle: bool,
    interval_fires: &HashMap<u32, usize>,
) -> Option<TimerEntry> {
    timers.entries.retain(|e| !e.cancelled);
    let now_ms = timers.now_ms;
    let limit = now_ms + max_advance_ms.max(0.0);
    let best_idx = timers
        .entries
        .iter()
        .enumerate()
        .filter(|(_, e)| {
            let due = if advance_clock {
                e.due_ms <= limit
            } else {
                e.due_ms <= now_ms
            };
            let is_idle = e.interval_ms == Some(-1.0);
            let fires = interval_fires.get(&e.id).copied().unwrap_or(0);
            due && (allow_raf || !e.is_raf)
                && (allow_idle || !is_idle)
                && fires < MAX_INTERVAL_FIRES_PER_DRAIN
        })
        .min_by(|(_, a), (_, b)| {
            a.due_ms
                .partial_cmp(&b.due_ms)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.id.cmp(&b.id))
        })
        .map(|(i, _)| i)?;
    let entry = timers.entries.remove(best_idx);
    if entry.due_ms > timers.now_ms {
        timers.now_ms = entry.due_ms;
    }
    Some(entry)
}

/// Drains microtasks, flushes mutation observers, runs due timers, and reschedules intervals.
pub fn drain_timers_and_microtasks(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    max_steps: usize,
    advance_clock: bool,
    max_advance_ms: f64,
) -> Result<usize, JsError> {
    tick_animations();
    let base_now = with_state(|s| s.timers.now_ms);
    let mut steps = 0usize;
    let mut timer_fires = 0usize;
    let mut raf_count = 0usize;
    let mut idle_count = 0usize;
    let mut interval_fires: HashMap<u32, usize> = HashMap::new();
    while steps < max_steps {
        match wind::builtins::promise::drain_microtasks(vm, host, MAX_MICROTASKS_PER_CHECKPOINT) {
            Ok(_) => {}
            Err(err) => {
                with_state_mut(|s| s.errors.push(format!("{err:?}")));
            }
        }
        crate::observers::flush_mutation_observers(vm, host);
        if steps >= max_steps || timer_fires >= MAX_TIMERS_PER_DRAIN {
            break;
        }
        let allow_raf = !advance_clock || raf_count < MAX_RAF_PER_DRAIN;
        let allow_idle = idle_count < MAX_IDLE_PER_DRAIN;
        let next = with_state_mut(|s| {
            let remaining = if advance_clock {
                (base_now + max_advance_ms.max(0.0) - s.timers.now_ms).max(0.0)
            } else {
                0.0
            };
            pop_next_drain_entry(
                &mut s.timers,
                advance_clock,
                remaining,
                allow_raf,
                allow_idle,
                &interval_fires,
            )
        });
        let Some(entry) = next else {
            break;
        };
        steps += 1;
        timer_fires += 1;
        if entry.is_raf {
            raf_count += 1;
            tick_animations();
        }
        let is_idle = entry.interval_ms == Some(-1.0);
        if is_idle {
            idle_count += 1;
        }
        if let Some(interval) = entry.interval_ms
            && interval > 0.0
        {
            *interval_fires.entry(entry.id).or_insert(0) += 1;
            let due = with_state(|s| s.timers.now_ms) + interval;
            with_state_mut(|s| {
                s.timers.entries.push(TimerEntry {
                    id: entry.id,
                    due_ms: due,
                    interval_ms: Some(interval),
                    callback: entry.callback,
                    args: entry.args.clone(),
                    is_raf: false,
                    cancelled: false,
                });
            });
        }
        let base = vm.enter_host_roots();
        vm.root_temp(entry.callback);
        for &arg in &entry.args {
            vm.root_temp(arg);
        }
        let mut call_args = entry.args.clone();
        if entry.is_raf && call_args.is_empty() {
            let raw = with_state(|s| s.timers.now_ms);
            let now = (raw / PERF_CLOCK_STEP_MS).round() * PERF_CLOCK_STEP_MS;
            call_args.push(Value::from_number(now));
        } else if is_idle {
            let deadline = make_idle_deadline(vm, host);
            call_args = vec![deadline];
        }
        let result = if is_callable(vm, entry.callback) {
            let this_val = global_object_value(vm);
            vm.call_value(entry.callback, this_val, &call_args, host)
        } else if let Some(sid) = entry.callback.as_string() {
            let source = vm.heap.string_lossy(sid).unwrap_or_default();
            if crate::script_gate::allowed(crate::script_gate::TIMER, &source, None) {
                vm.eval_source(&source, host)
            } else {
                Ok(Value::UNDEFINED)
            }
        } else {
            Ok(Value::UNDEFINED)
        };
        vm.exit_host_roots(base);
        if let Err(err) = result {
            with_state_mut(|s| s.errors.push(format!("{err:?}")));
        }
    }
    if advance_clock {
        tick_animations();
        crate::observers::flush_layout_observers(vm, host);
        let _ = wind::builtins::promise::drain_microtasks(vm, host, 64);
        crate::observers::flush_mutation_observers(vm, host);
        advance_idle_clock(base_now, max_advance_ms);
        tick_animations();
    }
    Ok(steps)
}

pub(super) fn make_idle_deadline(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Value {
    let proto = registry_get(vm, host, "deadlineProto")
        .ok()
        .and_then(|v| v.as_object());
    let obj = new_object_with_proto(vm, proto);
    define_prop(vm, host, obj, "didTimeout", Value::FALSE);
    Value::from_object(obj)
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;
    use crate::WaveWindEngine;
    use crate::state::{StateGuard, WaveWindHost};

    fn drain_interval_fires(delay_ms: u32) -> usize {
        let mut engine = WaveWindEngine::new(200.0, 100.0).expect("engine");
        let metrics = engine.load_page(
            "https://example.test/",
            "<!doctype html><html><body></body></html>",
            &[],
            false,
            false,
        );
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
        let mut host = WaveWindHost::new(Rc::clone(&engine.state));
        let _guard = StateGuard::enter(&engine.state);
        let source = format!(
            "globalThis.__fires = 0; \
             setInterval(function () {{ globalThis.__fires++; }}, {delay_ms});"
        );
        engine
            .realm
            .vm
            .eval_source(&source, &mut host)
            .expect("schedule interval");
        let _ = drain_timers_and_microtasks(&mut engine.realm.vm, &mut host, 2048, true, 1000.0)
            .expect("drain timers");
        let fires = engine
            .realm
            .vm
            .eval_source("globalThis.__fires", &mut host)
            .expect("read fires");
        fires.as_f64().expect("fires is a number") as usize
    }

    #[test]
    fn two_hundred_ms_interval_fires_five_times_in_1000_ms_drain() {
        assert_eq!(drain_interval_fires(200), 5);
    }

    #[test]
    fn runaway_interval_is_capped_per_drain() {
        assert_eq!(drain_interval_fires(4), MAX_INTERVAL_FIRES_PER_DRAIN);
    }

    #[test]
    fn self_rescheduling_raf_is_capped_per_drain() {
        let mut engine = WaveWindEngine::new(200.0, 100.0).expect("engine");
        let metrics = engine.load_page(
            "https://example.test/",
            "<!doctype html><html><body></body></html>",
            &[],
            false,
            false,
        );
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
        let mut host = WaveWindHost::new(Rc::clone(&engine.state));
        let _guard = StateGuard::enter(&engine.state);
        let source = "globalThis.__rafFires = 0; \
             function tick() { globalThis.__rafFires++; requestAnimationFrame(tick); } \
             requestAnimationFrame(tick);";
        engine
            .realm
            .vm
            .eval_source(source, &mut host)
            .expect("schedule raf");
        let mut counts = Vec::new();
        for _ in 0..2 {
            let _ =
                drain_timers_and_microtasks(&mut engine.realm.vm, &mut host, 2048, true, 1000.0)
                    .expect("drain timers");
            let fires = engine
                .realm
                .vm
                .eval_source("globalThis.__rafFires", &mut host)
                .expect("read fires");
            counts.push(fires.as_f64().expect("fires is a number"));
        }
        assert_eq!(counts, vec![2.0, 4.0]);
    }
}
