    // Warm any lazy setter/getter stub before asserting the data-script compiles 0 chunks.
    engine
        .eval_script("watchedVar = { k0: { name: 'warm' } }; watchedVar; seen.length = 0;")
        .expect("warm var setter");
    // Warm any lazy getter/trap stub before asserting the data-script compiles 0 chunks.
    engine
        .eval_script(
            "window.__WARM__ = { k0: { name: 'warm' } }; delete target.__WARM__; log.length = 0;",
        )
        .expect("warm proxy set");
    // Warm any lazy setter stub before asserting the data-script compiles 0 chunks.
    engine
        .eval_script("self.acc = { k1: { name: 'warm' } }; setterLog.length = 0;")
        .expect("warm acc setter");
