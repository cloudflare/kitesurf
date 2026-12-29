use crate::vm::{NATIVE_WORK_PER_STEP, Vm};
        "FinalizationRegistry.prototype.cleanupSome",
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
            .and_then(|mut data| data.pop_ready())
    if let Some(mut data) = vm.heap.finalization_registries.get_raw_mut(payload) {
    use super::{cleanup_registry, run_finalization_cleanup_jobs};
    use crate::value::Value;
    fn engine() -> Engine {
        Engine::with_options(crate::realm::RealmOptions::with_proposals()).expect("engine")
    }

        let mut engine = engine();
        let mut engine = engine();
        let mut engine = engine();
        let result =
            crate::eval_fresh_with_options(source, crate::realm::RealmOptions::with_proposals())
                .expect("script");
        let mut engine = engine();
        let mut engine = engine();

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
