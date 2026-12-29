/// A function of an indirect eval stays in the lazy store after the script around it is freed.
/// Collections free its chunk and give its number to other code, and its first call must still
/// compile and run it.
#[test]
fn functions_of_an_eval_run_after_a_collection() {
    let mut engine = engine();
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    collect(&mut engine);
    let idle = {
        let stats = engine.realm().vm.lazy_mem_stats();
        (stats.live_entries, stats.script_bytes)
    };
    let pad = "/* pad */ ".repeat(600);
    let source = format!("var f = (0, eval)('(function () {{ {pad} return 42 }})'); 0");
    run(&mut engine, &source);
    assert!(engine.realm().vm.lazy_mem_stats().live_entries > idle.0);
    collect(&mut engine);
    collect(&mut engine);
    run(&mut engine, "var other = 7; other");
    assert_eq!(run(&mut engine, "f()"), "42");
    run(&mut engine, "f = null; 0");
    collect(&mut engine);
    let stats = engine.realm().vm.lazy_mem_stats();
    assert_eq!((stats.live_entries, stats.script_bytes), idle);
}

