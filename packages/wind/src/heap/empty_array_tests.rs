    let vm = &mut engine.realm_mut().vm;
    let _ = crate::builtins::array_with_len_proto(vm, 100, None).expect("array");
    let vm = &mut engine.realm_mut().vm;
    let _ = crate::builtins::array_with_len_proto(vm, 20_000, None).expect("array");
#[cfg(not(feature = "gc_zeal"))]
#[test]
fn room_checks_move_cells_for_large_rope_regexp_view() {
    struct ResetForceMove;
    impl Drop for ResetForceMove {
        fn drop(&mut self) {
            room::set_force_move_cells(false);
        }
    }
    let _reset = ResetForceMove;
    room::set_force_move_cells(true);
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script("const s = 'a'.repeat(70000); globalThis.rope = s + s;")
        .expect("build rope");
    let before = engine.realm().vm.heap.cells.as_ptr();
    engine
        .eval_script("globalThis.first = /b/.test(globalThis.rope);")
        .expect("first regexp");
    assert_ne!(engine.realm().vm.heap.cells.as_ptr(), before);
    let before = engine.realm().vm.heap.cells.as_ptr();
    engine
        .eval_script("globalThis.second = /b/.test(globalThis.rope);")
        .expect("second regexp");
    assert_eq!(engine.realm().vm.heap.cells.as_ptr(), before);
}

#[test]
fn dense_array_push_and_append_preserve_values_across_large_growth() {
    let mut engine = Engine::new().expect("engine");
    let out = engine
        .eval_script(
            "const vals = []; \
             for (let i = 0; i < 16400; i++) { \
                 vals.push(i === 0 || i === 16399 ? { a: i } : null); \
             } \
             const nums = []; \
             for (let i = 0; i < 16400; i++) nums.push(i); \
             nums.push(1.5, 'x'); \
             const flts = []; \
             for (let i = 0; i < 8200; i++) flts[i] = i + 0.5; \
             flts[0] = 'y'; \
             const filtered = nums.filter((v, i) => i >= 16398); \
             const mapped = Array.from(new Set([1, 2, 3]), (x) => x * 10); \
             Reflect.set(mapped, mapped.length, 40); \
             [vals.length, vals[0].a, vals[16399].a, nums.length, nums[16399], \
              nums[16400], nums[16401], flts.length, flts[0], flts[8199], \
              filtered.join(','), mapped.join(',')].join('|')",
        )
        .expect("eval");
    assert_eq!(
        out,
        "16400|0|16399|16402|16399|1.5|x|8200|y|8199.5|16398,16399,1.5,x|10,20,30,40"
    );
}

