// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `FinalizationRegistry.prototype.cleanupSome` and the queued cleanup jobs a host runs
//! between jobs, so a callback never runs inside the collection that emptied its cell.

use crate::builtins::{R, arg, err};
use crate::error::ErrorKind;
use crate::heap::ObjectKind;
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::{NATIVE_WORK_PER_STEP, Vm};

use super::weak::{Host, is_callable_value, this_payload};

#[optimize(size)]
pub(super) fn cleanup_some(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let payload = this_payload(
        vm,
        this,
        ObjectKind::FinalizationRegistry,
        "FinalizationRegistry.prototype.cleanupSome",
    )?;
    let callback = arg(args, 0);
    if !callback.is_undefined() && !is_callable_value(vm, callback) {
        return Err(err(
            ErrorKind::TypeError,
            "cleanupSome callback not callable",
        ));
    }
    cleanup_registry(vm, host, payload, callback)?;
    Ok(Value::UNDEFINED)
}

#[optimize(size)]
fn cleanup_registry(vm: &mut Vm, host: Host<'_>, payload: u32, callback: Value) -> R<()> {
    let Some(data) = vm.heap.finalization_registries.get_raw(payload) else {
        return Ok(());
    };
    let callback = if callback.is_undefined() {
        data.cleanup
    } else {
        callback
    };
    // A callback can unregister the next holding or trigger another collection.
    // Take one at a time and leave newly collected batches for another job.
    let count = data.ready.len();
    for _ in 0..count {
        let has_cell = vm
            .heap
            .finalization_registries
            .get_raw(payload)
            .is_some_and(|data| !data.ready.is_empty());
        if !has_cell {
            break;
        }
        vm.charge_work(NATIVE_WORK_PER_STEP)?;
        let Some(cell) = vm
            .heap
            .finalization_registries
            .get_raw_mut(payload)
            .and_then(|mut data| data.ready.pop_front())
        else {
            break;
        };
        vm.call_value(callback, Value::UNDEFINED, &[cell.held], host)?;
    }
    Ok(())
}

#[optimize(size)]
fn run_cleanup_job(vm: &mut Vm, host: Host<'_>, job: Value) -> R<()> {
    let Some(registry) = job.as_object() else {
        return Ok(());
    };
    let payload = vm.heap.header(registry).payload as u32;
    if let Some(mut data) = vm.heap.finalization_registries.get_raw_mut(payload) {
        data.queued = false;
    }
    let outcome = cleanup_registry(vm, host, payload, Value::UNDEFINED);
    if outcome.is_err() {
        vm.heap.queue_finalization_cleanup(registry);
    }
    outcome
}

/// Runs the cleanup jobs queued before the call; hosts call it after a microtask checkpoint.
/// A throw ends the run with the error to report and leaves the unfinished jobs queued.
#[optimize(size)]
pub fn run_finalization_cleanup_jobs(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> R<usize> {
    let jobs = core::mem::take(&mut vm.heap.pending_finalizations);
    let base = vm.enter_roots();
    for &job in &jobs {
        vm.root_temp(job);
    }
    let mut outcome = Ok(jobs.len());
    for (index, &job) in jobs.iter().enumerate() {
        if let Err(error) = run_cleanup_job(vm, host, job) {
            let mut queue = jobs[index + 1..].to_vec();
            queue.append(&mut vm.heap.pending_finalizations);
            vm.heap.pending_finalizations = queue;
            outcome = Err(error);
            break;
        }
    }
    vm.exit_roots(base);
    outcome
}

#[cfg(test)]
mod tests {
    use super::{cleanup_registry, run_finalization_cleanup_jobs};
    use crate::value::Value;
    use crate::{DefaultHost, Engine};

    fn collect_after(engine: &mut Engine, setup: &str) {
        engine.eval_value(setup).expect("setup");
        let _ = engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    }

    fn engine() -> Engine {
        Engine::with_options(crate::realm::RealmOptions::with_proposals()).expect("engine")
    }

    #[test]
    fn cleanup_runs_at_the_job_boundary_with_rooted_holdings() {
        let mut engine = engine();
        let setup = "var log = []; \
            var registry = new FinalizationRegistry(function (held) { log.push(held.name); }); \
            (function () { \
                registry.register({}, { name: 'a' }); \
                registry.register({}, { name: 'b' }); \
            })();";
        collect_after(&mut engine, setup);
        assert_eq!(engine.eval_script("log.length").expect("script"), "0");
        assert_eq!(engine.eval_script("log.join()").expect("log"), "a,b");
    }

    #[test]
    fn unregister_drops_collected_cells_before_their_job() {
        let mut engine = engine();
        let setup = "var log = []; var token = {}; \
            var registry = new FinalizationRegistry(function (held) { log.push(held); }); \
            (function () { registry.register({}, 'x', token); registry.register({}, 'y'); })();";
        collect_after(&mut engine, setup);
        let removed =
            engine.eval_script("[registry.unregister(token), registry.unregister(token)]");
        assert_eq!(removed.expect("unregister"), "true,false");
        assert_eq!(engine.eval_script("log.join()").expect("log"), "y");
    }

    #[test]
    fn cleanup_some_delivers_collected_cells_reentrantly() {
        let mut engine = engine();
        let setup = "var log = []; \
            var registry = new FinalizationRegistry(function (held) { log.push('job' + held); }); \
            (function () { \
                registry.register({}, 1); registry.register({}, 2); registry.register({}, 3); \
            })();";
        collect_after(&mut engine, setup);
        let source = "var seen = []; \
            var result = registry.cleanupSome(function (held) { \
                seen.push(held); \
                if (held === 1) registry.cleanupSome(); \
            }); \
            [String(result), seen.join(), log.join()].join('|')";
        let delivered = engine.eval_script(source).expect("cleanupSome");
        assert_eq!(delivered, "undefined|1|job2,job3");
        assert_eq!(engine.eval_script("log.length").expect("log"), "2");
    }

    #[test]
    fn cleanup_some_validates_its_receiver_and_callback() {
        let source = "var registry = new FinalizationRegistry(function () {}); \
            var proto = FinalizationRegistry.prototype; \
            var errors = [null, 1, {}].map(function (callback) { \
                try { registry.cleanupSome(callback); return false; } \
                catch (e) { return e instanceof TypeError; } \
            }); \
            try { proto.cleanupSome.call({}); } catch (e) { errors.push(e instanceof TypeError); } \
            [errors.join(), proto.cleanupSome.name, proto.cleanupSome.length, \
                Object.getOwnPropertyNames(registry).length].join('|')";
        let result =
            crate::eval_fresh_with_options(source, crate::realm::RealmOptions::with_proposals())
                .expect("script");
        assert_eq!(result, "true,true,true,true|cleanupSome|0|0");
    }

    #[test]
    fn cleanup_some_rethrows_and_keeps_the_remaining_cells() {
        let mut engine = engine();
        let setup = "var registry = new FinalizationRegistry(function () {}); \
            (function () { registry.register({}, 1); registry.register({}, 2); })();";
        collect_after(&mut engine, setup);
        let source = "var boom = {}; var caught; \
            try { registry.cleanupSome(function () { throw boom; }); } catch (e) { caught = e; } \
            var rest = []; registry.cleanupSome(function (held) { rest.push(held); }); \
            (caught === boom) + '|' + rest.join()";
        assert_eq!(engine.eval_script(source).expect("cleanupSome"), "true|2");
    }

    #[test]
    fn throwing_cleanup_job_returns_its_error_and_keeps_later_jobs_queued() {
        let mut engine = engine();
        let bad = "var log = []; \
            var bad = new FinalizationRegistry(function (held) { \
                log.push('bad' + held); \
                if (held === 1) throw new Error('boom'); \
            }); \
            (function () { bad.register({}, 1); bad.register({}, 2); })();";
        collect_after(&mut engine, bad);
        let good = "var good = new FinalizationRegistry(function (held) { \
                log.push('good' + held); \
            }); \
            (function () { good.register({}, 3); })();";
        collect_after(&mut engine, good);
        let vm = &mut engine.realm_mut().vm;
        let error = run_finalization_cleanup_jobs(vm, &mut DefaultHost).expect_err("bad throws");
        assert_eq!(error.message, "boom");
        assert_eq!(
            run_finalization_cleanup_jobs(vm, &mut DefaultHost).expect("rest"),
            2
        );
        assert_eq!(
            engine.eval_script("log.join()").expect("log"),
            "bad1,good3,bad2"
        );
    }

    #[test]
    fn cleanup_charges_fuel_for_each_callback_and_keeps_the_cell() {
        let mut engine = engine();
        let setup = "var log = []; \
            var registry = new FinalizationRegistry(function (held) { log.push(held); }); \
            (function () { \
                registry.register({}, 1); registry.register({}, 2); registry.register({}, 3); \
            })();";
        collect_after(&mut engine, setup);
        let registry = engine.eval_value("registry").expect("registry");
        let id = registry.as_object().expect("registry object");
        let payload = engine.realm().vm.heap.header(id).payload as u32;
        let mut host = DefaultHost;
        let vm = &mut engine.realm_mut().vm;
        vm.reset_fuel(2);
        let error = cleanup_registry(vm, &mut host, payload, Value::UNDEFINED).expect_err("fuel");
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
        vm.reset_fuel(u64::MAX);
        assert_eq!(engine.eval_script("log.join()").expect("log"), "1");
        let vm = &mut engine.realm_mut().vm;
        cleanup_registry(vm, &mut host, payload, Value::UNDEFINED).expect("rest");
        vm.reset_fuel(u64::MAX);
        assert_eq!(engine.eval_script("log.join()").expect("log"), "1,2,3");
    }

    #[test]
    fn registration_during_cleanup_waits_for_the_next_job() {
        let mut engine = engine();
        let setup = "var log = []; \
            var registry = new FinalizationRegistry(function (held) { \
                log.push(held); \
                if (held === 'a') registry.register({}, 'new'); \
            }); \
            (function () { registry.register({}, 'a'); registry.register({}, 'b'); })();";
        collect_after(&mut engine, setup);
        assert_eq!(
            engine
                .eval_script("registry.cleanupSome(); log.join()")
                .expect("cleanupSome"),
            "a,b"
        );
        let _ = engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
        engine.eval_script("0").expect("cleanup job");
        assert_eq!(engine.eval_script("log.join()").expect("log"), "a,b,new");
    }

    #[test]
    fn unregistering_during_cleanup_skips_the_removed_holding() {
        let mut engine = engine();
        let setup = "var log = []; var tokenB = {}; \
            var registry = new FinalizationRegistry(function (held) { \
                log.push(held); \
                if (held === 'a') log.push('unreg:' + registry.unregister(tokenB)); \
            }); \
            (function () { \
                registry.register({}, 'a'); \
                registry.register({}, 'b', tokenB); \
                registry.register({}, 'c'); \
            })();";
        collect_after(&mut engine, setup);
        assert_eq!(
            engine
                .eval_script("registry.cleanupSome(); log.join()")
                .expect("cleanupSome"),
            "a,unreg:true,c"
        );
    }
}
