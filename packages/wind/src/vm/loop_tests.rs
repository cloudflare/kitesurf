// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::ToString;

use super::dispatch_cold::BackEdges;

#[test]
fn a_loop_takes_exactly_the_steps_of_its_budget() {
    let run = |fuel: u64, rounds: u32| {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(fuel);
        let source = format!("let n = 0; do {{ n++ }} while (n <= {rounds}); n");
        let finished = engine.eval_script(&source).is_ok();
        (finished, engine.realm().vm.fuel)
    };
    for rounds in [1, 2, 7, 8, 9, 40, 64, 130] {
        let budget = u64::from(rounds) + 1;
        assert_eq!(run(budget, rounds), (true, 1), "{rounds} rounds");
        assert_eq!(run(budget - 1, rounds), (false, 0), "{rounds} rounds");
    }
    assert_eq!(run(u64::MAX, 40), (true, u64::MAX));
}

/// Each call from a built-in enters the interpreter anew. If only a later round looked at the
/// heap, garbage from such calls would never be collected.
#[test]
fn short_loops_in_callbacks_still_collect_garbage() {
    // The gc_zeal build collects at every allocation anyway, which takes minutes here.
    let calls = if cfg!(feature = "gc_zeal") { 4 } else { 40_000 };
    let mut engine = crate::Engine::new().expect("engine");
    let source = format!(
        "let kept; const list = Array({calls}).fill(0);
        for (let round = 0; round < 5; round++)
            list.forEach((_, at) => {{ for (let i = 0; i < 2; i++) kept = {{ at, text: 'x'.repeat(200) + i }} }});
        kept.at + 1"
    );
    assert_eq!(
        engine.eval_script(&source).expect("script"),
        calls.to_string()
    );
    let live = engine.realm().vm.heap.live_bytes();
    assert!(live < 64 << 20, "{live} bytes are live");
}

/// Every operand here calls a function that needs more registers than there are, so all of them
/// move while the instruction runs. The loop must then use the new ones, for its result too.
#[test]
fn instructions_continue_in_registers_that_have_moved() {
    let setup = "
        const deep = (n) => n === 0 ? 0 : deep(n - 1) + 1;
        function Deep(n) { this.size = deep(n) }
        const big = {
            valueOf() { return deep(3000) },
            get field() { return deep(3000) },
            set slot(value) { deep(value) },
            method(n) { return deep(n) },
            *[Symbol.iterator]() { yield deep(3000) },
        };
        function count(from, to) { let n = 0; for (let i = from; i < to; i++) n++; return n }
        function next(value) { return [++value, value].join('/') }";
    for (expression, expected) in [
        ("big + 1", "3001"),
        ("big - 1", "2999"),
        ("big * 2", "6000"),
        ("2 * big", "6000"),
        ("big / 8", "375"),
        ("big % 7", "4"),
        ("big & 255", "184"),
        ("big | 1", "3001"),
        ("big ^ 1", "3001"),
        ("big << 1", "6000"),
        ("big >> i", "93"),
        ("big >>> 1", "1500"),
        ("-big", "-3000"),
        ("~big", "-3001"),
        ("next(big)", "3001/3001"),
        ("big < 5", "false"),
        ("big <= 3000", "true"),
        ("big > i", "true"),
        ("big == 3000", "true"),
        ("big < i ? 'less' : 'more'", "more"),
        ("big >= 3000 ? 'more' : 'less'", "more"),
        ("big != 3000 ? 'other' : 'equal'", "equal"),
        ("count(2997, big)", "3"),
        ("count(big, 3002)", "2"),
        ("big.field", "3000"),
        ("big['fie' + 'ld']", "3000"),
        ("big.slot = 3000", "3000"),
        ("big['sl' + 'ot'] = 3000", "3000"),
        ("deep(3000)", "3000"),
        ("deep.apply(null, [3000])", "3000"),
        ("big.method(3000)", "3000"),
        ("new Deep(3000).size", "3000"),
        ("[3000, 2].map((n) => deep(n)).join('/')", "3000/2"),
        ("[...big].join()", "3000"),
        ("Math.max(big, 1)", "3000"),
    ] {
        let mut engine = crate::Engine::new().expect("engine");
        engine.eval_script(setup).expect("setup");
        let source = format!(
            "function run(last) {{
                const first = 'first';
                const i = 5;
                const result = {expression};
                return [first, i, result, last].join();
            }}
            run('last')"
        );
        let before = engine.realm().vm.regs.capacity();
        let actual = engine.eval_script(&source).expect(expression);
        assert_eq!(actual, format!("first,5,{expected},last"), "{expression}");
        let after = engine.realm().vm.regs.capacity();
        assert!(after > before, "{expression} moved nothing");
    }
}

/// The loop only counts down to its next check, so the jumps have to add up there. A check that
/// came too late would let a loop run on in code that V8 has not optimized.
#[test]
fn checks_of_a_loop_meet_the_threshold_exactly() {
    for threshold in [1, 7, 8, 9, 13, 4096] {
        let mut back_edges = BackEdges::new(threshold);
        let mut count = 0;
        while count < threshold {
            count += back_edges.left;
            assert_eq!(back_edges.advance(0, 0, 1 << 20), count);
        }
        assert_eq!(count, threshold);
    }
    let mut back_edges = BackEdges::new(100);
    assert_eq!(back_edges.advance(0, 0, 1 << 20), 1);
    assert_eq!(back_edges.advance(back_edges.left - 1, 0, 1 << 20), 2);
    assert_eq!(back_edges.advance(back_edges.left - 3, 0, 1 << 20), 5);
}

/// A quiet loop doubles the check distance up to the cap, and large heap growth or a drop in
/// live bytes after collection keeps the distance within safe bounds without underflowing.
#[test]
fn check_distance_grows_for_quiet_loops_and_shrinks_on_growth() {
    let mb = 1usize << 20;
    let mut back_edges = BackEdges::new(4096);
    assert_eq!(back_edges.left, 1);
    assert_eq!(back_edges.advance(0, mb, 4 * mb), 1);
    assert_eq!(back_edges.left, 8);
    for (expected_count, expected_left) in [(9, 16), (25, 32), (57, 64), (121, 64)] {
        assert_eq!(back_edges.advance(0, mb, 4 * mb), expected_count);
        assert_eq!(back_edges.left, expected_left);
    }
    assert_eq!(back_edges.advance(0, 2 * mb, 4 * mb), 185);
    assert_eq!(back_edges.left, 16);
    assert_eq!(back_edges.advance(0, 4 * mb, 4 * mb), 201);
    assert_eq!(back_edges.left, 1);
    back_edges.note_live(mb);
    assert_eq!(back_edges.advance(0, mb, 4 * mb), 202);
    assert_eq!(back_edges.left, 2);
    assert_eq!(back_edges.advance(0, mb / 2, 4 * mb), 204);
    assert_eq!(back_edges.left, 4);
    back_edges.note_live(4 * mb);
    assert_eq!(back_edges.advance(0, 4 * mb, 4 * mb), 208);
    assert_eq!(back_edges.left, 4);
}

/// A quiet loop stretches the check distance, but a following loop that copies a large array
/// must still trigger collections instead of letting garbage pile up past the threshold.
#[test]
fn allocating_loop_after_quiet_loop_still_collects() {
    let rounds = if cfg!(feature = "gc_zeal") { 8 } else { 120 };
    let mut engine = crate::Engine::new().expect("engine");
    let source = format!(
        "const big = [];
        for (let i = 0; i < 50000; i++) big[i] = i + 0.5;
        let sum = 0;
        for (let i = 0; i < {rounds}; i++) {{
            const copy = [...big];
            copy[0] = i;
            sum += copy[1];
        }}
        sum"
    );
    let actual = engine.eval_script(&source).expect("script");
    assert_eq!(actual, format!("{}", rounds * 3 / 2));
    let live = engine.realm().vm.heap.live_bytes();
    let collections = engine.realm().vm.heap.gc_count();
    assert!(live < 8 << 20, "{live} bytes are live");
    if !cfg!(feature = "gc_zeal") {
        assert!(collections >= 10, "only {collections} collections");
    }
}

#[test]
fn slow_path_in_nested_frame_reloads_nonzero_reg_base_after_move() {
    let setup = "
        const deep = (n) => n === 0 ? 0 : deep(n - 1) + 1;
        const Ctor = { [Symbol.hasInstance]() { return deep(3000) === 3000; } };
        const big = {
            valueOf() { return deep(3000) },
            get field() { return deep(3000) },
            set slot(value) { deep(value) },
            get 0() { return deep(3000) },
            set 1(value) { deep(value) },
        };";
    for (expression, expected) in [
        ("big + 1", "3001"),
        ("big.field", "3000"),
        ("(big.slot = 3000)", "3000"),
        ("big['fie' + 'ld']", "3000"),
        ("big < 5", "false"),
        ("big[0]", "3000"),
        ("(big[1] = 3000)", "3000"),
        ("({} instanceof Ctor)", "true"),
    ] {
        let mut engine = crate::Engine::new().expect("engine");
        engine.eval_script(setup).expect("setup");
        let source = format!(
            "function outer() {{
                const outer_local = 'outer';
                return middle(outer_local);
            }}
            function middle(outer_local) {{
                const middle_local = 'mid';
                return inner(outer_local, middle_local);
            }}
            function inner(outer_local, middle_local) {{
                const in_a = 'in_a';
                const in_b = 'in_b';
                const result = {expression};
                const in_c = 'in_c';
                return [outer_local, middle_local, in_a, in_b, result, in_c].join(':');
            }}
            outer()"
        );
        let before = engine.realm().vm.regs.capacity();
        let actual = engine.eval_script(&source).expect(expression);
        assert_eq!(
            actual,
            format!("outer:mid:in_a:in_b:{expected}:in_c"),
            "{expression}"
        );
        let after = engine.realm().vm.regs.capacity();
        assert!(after > before, "{expression} moved nothing");
    }
}

#[test]
fn slow_path_exceptions_unwind_through_with_registers_cleanly() {
    for (source, tag) in [
        (
            "({ valueOf() { throw new TypeError('boom_add'); } }) + 1",
            "boom_add",
        ),
        (
            "({ get x() { throw new RangeError('boom_get'); } }).x",
            "boom_get",
        ),
        (
            "({ set x(v) { throw new Error('boom_set'); } }).x = 1",
            "boom_set",
        ),
        (
            "({ get 0() { throw new Error('boom_elem'); } })[0]",
            "boom_elem",
        ),
        (
            "({ valueOf() { throw new Error('boom_cmp'); } }) < 1",
            "boom_cmp",
        ),
        (
            "({} instanceof { [Symbol.hasInstance]() { throw new Error('boom_inst'); } })",
            "boom_inst",
        ),
    ] {
        let mut engine = crate::Engine::new().expect("engine");
        let error = engine.eval_script(source).expect_err(source);
        assert!(error.to_string().contains(tag), "{source}: {error}");
    }

    let caught = "
        function inner(fn) {
            const nested = 'nested';
            return fn();
        }
        function outer() {
            const before = 'outer';
            const caught = [];
            const ops = [
                () => ({ valueOf() { throw new Error('boom_add'); } }) + 1,
                () => ({ get x() { throw new Error('boom_get'); } }).x,
                () => ({ set x(v) { throw new Error('boom_set'); } }).x = 1,
                () => ({ get 0() { throw new Error('boom_elem'); } })[0],
                () => ({ valueOf() { throw new Error('boom_cmp'); } }) < 1,
                () => ({} instanceof { [Symbol.hasInstance]() { throw new Error('boom_inst'); } }),
            ];
            for (const op of ops) {
                try {
                    inner(op);
                } catch (e) {
                    caught.push(e.message);
                }
            }
            const after = 'kept';
            return [before, caught.join(','), after].join(':');
        }
        outer()";
    let mut engine = crate::Engine::new().expect("engine");
    let actual = engine.eval_script(caught).expect("caught");
    assert_eq!(
        actual,
        "outer:boom_add,boom_get,boom_set,boom_elem,boom_cmp,boom_inst:kept"
    );
}
