// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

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
