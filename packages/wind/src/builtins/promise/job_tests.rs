        ("Promise.any([no, done]);", 2),
        ("Promise.race([done, i]);", 0),
        ("Promise.all([own, done]);", 2),
        ("Promise.allSettled([own, done]);", 2),
        ("Promise.any([own, done]);", 2),
#[test]
fn all_settled_fast_path_keeps_entries_rejections_and_microtask_order() {
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    let src = r#"
        var log = [];
        var p1 = Promise.resolve(1), p2 = Promise.reject("no");
        Promise.allSettled([p1, 2, p2, Promise.resolve(3)]).then(v => log.push(JSON.stringify(v)));
        queueMicrotask(() => log.push("micro"));
        var custom = { then(resolve, reject) { log.push("then"); reject("bad"); } };
        Promise.allSettled([custom]).then(v => log.push(v[0].status + ":" + v[0].reason));
        Promise.resolve().then(() => log.push("tick"));
        0;
    "#;
    realm.vm.eval_source(src, host).expect("setup");
    drain_microtasks(&mut realm.vm, host, usize::MAX).expect("drain");
    let log = realm.vm.eval_source("log.join('|')", host).expect("log");
    let log = log.as_string().expect("string");
    assert_eq!(
        realm.vm.heap.strings.to_rust_string_lossy(log),
        "micro|then|tick|[{\"status\":\"fulfilled\",\"value\":1},{\"status\":\"fulfilled\",\"value\":2},{\"status\":\"rejected\",\"reason\":\"no\"},{\"status\":\"fulfilled\",\"value\":3}]|rejected:bad"
    );
}

#[test]
fn the_microtask_queue_has_no_length_limit() {
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    for _ in 0..262_144 {
        super::jobs::enqueue(
            &mut realm.vm,
            host,
            Job::react(
                crate::heap::Reaction::Handlers {
                    on_fulfilled: None,
                    on_rejected: None,
                    target: crate::heap::ReactionTarget::Nothing,
                },
                Ok(crate::value::Value::UNDEFINED),
            ),
        );
    }
    realm
        .vm
        .eval_source("var ran = 0; queueMicrotask(() => { ran = 1; }); 0", host)
        .expect("queue one more");
    drain_microtasks(&mut realm.vm, host, usize::MAX).expect("drain");
    let ran = realm.vm.eval_source("ran", host).expect("ran");
    assert_eq!(ran.as_i32(), Some(1));

    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var raced = ''; Promise.race([Promise.resolve('win'), 2]).then(v => { raced = v; });",
        )
        .expect("race");
    assert_eq!(engine.eval_script("raced").expect("raced"), "win");
}

#[test]
fn promise_jobs_never_vanish_when_the_queue_is_long() {
    let mut engine = Engine::new().expect("engine");
    engine
        .expect("long queue");
    let mut engine = Engine::new().expect("engine");
    engine
        .expect("pending and race");
    assert_eq!(engine.eval_script("raced").expect("raced"), "1");
}

