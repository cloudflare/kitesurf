fn generators_engine(store: Arc<MemStore>, full_at: &'static [u32]) -> Engine {
    reset_stress(0, 0, full_at, Some(store));
    engine
}

fn eval_poisoned(engine: &mut Engine, source: &str) {
    let err = engine
        .eval_script(source)
        .expect_err("a poisoned engine must refuse the script");
    assert_eq!(err.kind, crate::error::ErrorKind::InternalError);
    assert_eq!(err.message, crate::vm::POISONED_VM_MESSAGE);
    assert!(engine.realm().vm.is_poisoned());
}

#[test]
fn full_generators() {
    let store = Arc::new(MemStore::default());
    let mut engine = generators_engine(store.clone(), &[5, 14, 24]);
    let (ticks, cell_moves, reg_moves, _, _) = stress_counts();
    assert!(ticks > 0);
    assert!(cell_moves > 0);
    assert!(reg_moves > 0);
    assert!(engine.realm().vm.heap.gc_count() > gc_before);

    // A caught host panic poisons the engine, so every panic site gets its own engine.
    eval_poisoned(
        &mut engine,
        "function* pg(x = boom()) { yield x; } survive(() => pg())",
    assert!(engine.realm().vm.frames.is_empty());

    let mut engine = generators_engine(store.clone(), &[5, 14, 24]);
    eval_poisoned(
        &mut engine,
        "function* bg() { boom(); yield 1; } survive(() => bg().next())",
    );
    assert!(engine.realm().vm.frames.is_empty());

    let mut engine = generators_engine(store.clone(), &[5, 14, 24]);
            "function* seq(n) { let acc = 1; const sc = v => acc * v; for (let i = 1; i <= n; i++) { yield sc(i); acc += 1; } } let s = 0; for (const v of seq(4)) s += tick(v); s"
        "30"
    eval_poisoned(
        &mut engine,
        "function microPanicSite() { const keep = 40; Promise.resolve().then(() => boom()); const hit = drainBoom(); let after = 0; Promise.resolve(2).then(v => { after = v; }); drainJobs(); return keep + hit + after; } microPanicSite()",
    assert!(engine.realm().vm.frames.is_empty());

    let mut engine = generators_engine(store.clone(), &[5, 14, 24]);
    assert!(engine.realm().vm.is_poisoned());
    let after_script = "let afterTop = 0; Promise.resolve(99).then(v => { afterTop = v; }); 0";
    eval_poisoned(&mut engine, after_script);

    // The follow-up scripts need an engine that was not poisoned by the caught panic.
    let mut engine = generators_engine(store, &[1]);
    let gc_before = engine.realm().vm.heap.gc_count();
    assert_eq!(eval_str(&mut engine, after_script), "0");
