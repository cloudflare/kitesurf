// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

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
    for rounds in [1, 2, 7, 8, 9, 40] {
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
            assert_eq!(back_edges.advance(0), count);
        }
        assert_eq!(count, threshold);
    }
    let mut back_edges = BackEdges::new(100);
    assert_eq!(back_edges.advance(0), 1);
    assert_eq!(back_edges.advance(back_edges.left - 1), 2);
    assert_eq!(back_edges.advance(back_edges.left - 3), 5);
}
