#[test]
fn for_of_loop_with_large_body_and_yield_after_delegate() {
    check(&[
        (
            "function* g(n) { for (let i = 0; i < n; i++) yield i }
             let s = 0; for (const v of g(20)) s += v; s",
            "190",
        ),
        (
            "function* inner() { yield 1 } function* outer() { yield* inner(); yield 2; yield 3 }
             const it = outer();
             [it.next().value, it.next().value, it.next().value, it.next().done].join()",
            "1,2,3,true",
        ),
        (
            "function* g() { yield 1 } g();
             g.prototype = Object.create(Object.getPrototypeOf(g).prototype);
             g.prototype.tag = 7;
             const it = g(); [it.tag, it.next().value].join()",
            "7,1",
        ),
    ]);
}


#[test]
fn yield_star_results_stay_unchanged() {
    check(&[
        (
            "function* g() { yield* [1, 2]; yield* 'ab'; const r = yield* (function* () { yield 3; return 9 })(); yield r; return r + 1 }
             const it = g(), out = []; let step; while (!(step = it.next()).done) out.push(step.value); out.push(step.value); out.join()",
            "1,2,a,b,3,9,10",
        ),
        (
            "function* g() { yield* [1, 2]; yield* (function* () { yield 3; return 4 })(); yield* 'ab' } [...g()].join()",
            "1,2,3,a,b",
        ),
    ]);
}

#[test]
fn a_failed_spread_leaves_no_handles() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var a = [1, 2, 3]; Object.defineProperty(a, '2', { get() { throw new RangeError('stop') } });
             function* g() { yield* a } 0",
        )
        .expect("setup");
    let error = engine.eval_script("[...g()]").expect_err("spread");
    assert_eq!(error.message, "stop");
    assert_eq!(engine.realm().vm.handle_stack.len(), 0);
}
