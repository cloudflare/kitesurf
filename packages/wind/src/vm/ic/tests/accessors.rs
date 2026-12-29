/// A data site on a dictionary never asks for an accessor, so it reports no miss after warm-up.
#[test]
fn dictionary_data_sites_report_no_misses() {
    assert_fast(
        "var d = {}; for (let i = 0; i < 20; i++) d['k' + i] = i; d.a = 1; \
         var o = { get x() { return 1 }, a: 1 };",
        "d.a = d.a + 1; o.a; d.missing",
    );
}

#[test]
fn getter_cache_stops_answering_after_the_code_epoch_passes_the_mask() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var o = Object.defineProperty({}, 'p', { get() { return 7 }, configurable: true });
             function read() { return o.p }",
        )
        .expect("setup");
    let vm = &mut engine.realm_mut().vm;
    let mask = super::super::proto_cache::CODE_EPOCH_MASK;
    vm.chunks.set_evictions(mask);
    assert_eq!(call_global(vm, "read", &[]), Value::from_i32(7));
    assert_eq!(call_global(vm, "read", &[]), Value::from_i32(7));
    let misses = vm.proto_cache.getter_misses();
    assert_eq!(call_global(vm, "read", &[]), Value::from_i32(7));
    assert_eq!(
        vm.proto_cache.getter_misses(),
        misses,
        "cache stopped answering below the mask"
    );
    vm.chunks.set_evictions((1 << 25) - 1);
    assert_eq!(call_global(vm, "read", &[]), Value::from_i32(7));
    assert!(
        vm.proto_cache.getter_misses() > misses,
        "cache answered after the low 24 bits repeated"
    );
    let misses = vm.proto_cache.getter_misses();
    vm.chunks.set_evictions(mask + 1);
    assert_eq!(call_global(vm, "read", &[]), Value::from_i32(7));
    assert!(
        vm.proto_cache.getter_misses() > misses,
        "cache recorded a target past the mask"
    );
}

             var newDesc = { get: newGetter, set(v) {}, configurable: true };
                     set(v) {},
