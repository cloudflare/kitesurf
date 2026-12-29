fn cache_slot(constructor: Value) -> usize {
    super::instance_of_slot(constructor.0 ^ crate::value::TAG_OBJECT)
}

        .eval_script("var F = function () {}, f = new F; 0")
    let f_val = {
        let vm = &mut engine.realm_mut().vm;
        vm.eval_source("F", &mut crate::DefaultHost).expect("F")
    };
    let c_val = (0..64)
        .find_map(|_| {
            engine
                .eval_script("var C = class {}; var c = new C; f instanceof F; c instanceof C; 0")
                .expect("setup");
            let c_val = {
                let vm = &mut engine.realm_mut().vm;
                vm.eval_source("C", &mut crate::DefaultHost).expect("C")
            };
            (cache_slot(f_val) != cache_slot(c_val)).then_some(c_val)
        })
        .expect("a class with a distinct instanceof cache slot");
    {
    }
    engine
        .eval_script(
            "function F() {} F.n = 0;
             class O { m(x) { return x + 1; } }
             var f = new F(), obj = new O(); 0",
        )
        .expect("setup");
    let f_val = {
        let vm = &mut engine.realm_mut().vm;
        vm.eval_source("F", &mut crate::DefaultHost).expect("F")
    };
    let c_val = (0..64)
        .find_map(|_| {
            engine
                .eval_script("var C = class { static n = 0; }; var c = new C; 0")
                .expect("C");
            let c_val = {
                let vm = &mut engine.realm_mut().vm;
                vm.eval_source("C", &mut crate::DefaultHost).expect("C")
            };
            (cache_slot(f_val) != cache_slot(c_val)).then_some(c_val)
        })
        .expect("a class with a distinct instanceof cache slot");
                "(() => {
                     let total = 0;
                     for (let i = 0; i < 6; i++) {
                         if (f instanceof F) total += obj.m(1);
                         if (c instanceof C) total += obj.m(2);
                     }
                     return total;
                 })()",
    let epoch_before = {
        vm.heap.shapes.global_proto_epoch()
