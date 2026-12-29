
#[test]
fn backtracking_stack_handles_ordinary_and_short_matches() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script("var ok='ab'.repeat(500000);")
        .expect("setup");
    // Ordinary long matches stay within the backtrack stack under default u64::MAX fuel.
    assert_eq!(
        engine
            .eval_script("/^(?:a|b)*$/.test(ok)")
            .expect("1M match"),
        "true"
    );
    assert_eq!(
        engine
            .eval_script("/(a)+b/.test('a'.repeat(20000)+'b')")
            .expect("20k capture loop"),
        "true"
    );
    // The capture-heavy pattern still answers correctly on a short input.
    assert_eq!(
        engine
            .eval_script("/(?:(a)()()()()())+b/.test('aaab')")
            .expect("short capture loop"),
        "true"
    );
}
