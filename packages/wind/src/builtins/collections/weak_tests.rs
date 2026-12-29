
#[test]
fn infinite_iterator_hits_the_runtime_limit() {
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.reset_fuel(1_000);
    let error = engine
        .eval_script(
            "var it={ [Symbol.iterator](){ return { next(){ return { value:{}, done:false }; } }; } }; \
             new Set(it);",
        )
        .expect_err("infinite iterator");
    assert_eq!(error.kind, crate::error::ErrorKind::InternalError);
    assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
}
