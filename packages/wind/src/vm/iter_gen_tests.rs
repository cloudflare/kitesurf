// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#[cfg(test)]
mod tests {
    #[test]
    fn spread_respects_overridden_array_iterator() {
        assert_eq!(
            crate::eval_fresh(
                "const a = [1, 2]; a[Symbol.iterator] = function*() { yield 9; }; [...a].join(',')"
            )
            .expect("own iterator"),
            "9"
        );
        assert_eq!(
            crate::eval_fresh("[...[1, 2]].join(',')").expect("dense array"),
            "1,2"
        );
    }

    #[test]
    fn the_parameters_of_a_generator_are_read_at_the_call() {
        for (head, args, expected) in [
            ("{ a }", "null", "TypeError"),
            ("[a]", "{}", "TypeError"),
            ("{ a = x() }", "{}", "ReferenceError"),
            ("[{ a }] = [null]", "", "TypeError"),
            ("{ a } = null, b = log.push(1)", "", "TypeError"),
            ("...[a = x()]", "", "ReferenceError"),
            (
                "a, { b = log.push(a) }, c = (() => a)()",
                "7, {}",
                "1;7,1,7",
            ),
            (
                "[a, ...b], { c, ...d }",
                "[1, 2, 3], { c: 4, e: 5 }",
                "0;1,2,3,4,5",
            ),
        ] {
            for kind in [
                "function*",
                "async function*",
                "({ async *m",
                "class { static *m",
            ] {
                let body = "{ if (0) yield; return [a, b, c, typeof d === 'object' ? d.e : d] }";
                let (open, close) = match kind {
                    "({ async *m" => ("({ async *m", "}).m"),
                    "class { static *m" => ("(class { static *m", "}).m"),
                    _ => (kind, ""),
                };
                let source = format!(
                    "var log = [], b, c, d; const g = {open}({head}) {body}{close};
                     let it; try {{ it = g({args}) }} catch (e) {{ log = e.name }}
                     typeof log === 'string' ? log : log.length + ';'
                         + ('next' in it && !g.toString().includes('async')
                             ? it.next().value.flat().filter((x) => x !== undefined).join() : '')"
                );
                let result = crate::eval_fresh(&source).unwrap_or_else(|e| panic!("{source}: {e}"));
                let expected = match kind.contains("async") {
                    true => expected.split_inclusive(';').next().unwrap(),
                    false => expected,
                };
                assert_eq!(result, expected, "{source}");
            }
        }
    }

    #[test]
    fn an_endless_iterator_uses_up_the_fuel() {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(1_000);
        let endless = "[...{ [Symbol.iterator]: () => ({ next: () => ({}) }) }]";
        let error = engine.eval_script(endless).expect_err("endless");
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    }

    #[test]
    fn spreading_a_large_sparse_array_runs_out_of_fuel() {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(1_000);
        let source = "var a = []; a.length = 5000000; [...a].length";
        let error = engine.eval_script(source).expect_err("sparse spread");
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    }

    #[test]
    fn spreading_a_long_string_uses_up_the_fuel() {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(1_000);
        let source = "[...'x'.repeat(5000)].length";
        let error = engine.eval_script(source).expect_err("long string spread");
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
    }

    #[test]
    fn spread_reads_what_a_hole_inherits() {
        let inherited =
            "Array.prototype[1] = 'p'; const a = [0, , 2]; [...a, Math.max(...[1, , 3])].join()";
        assert_eq!(crate::eval_fresh(inherited).as_deref(), Ok("0,p,2,NaN"));
        let shrinks = "const a = [0, , 2, 3]; Object.defineProperty(Array.prototype, 1,
            { get() { a.length = 3; return 'g' } }); [...a].join()";
        assert_eq!(crate::eval_fresh(shrinks).as_deref(), Ok("0,g,2"));
        let holes = "const seen = []; for (const x of [1, , 3]) seen.push(String(x)); seen.join()";
        assert_eq!(crate::eval_fresh(holes).as_deref(), Ok("1,undefined,3"));
    }
        assert!(realm.vm.is_poisoned());
        let script = "function* ok(x = 7) { yield x + 1; } ok().next().value";
        let err = realm
            .eval_source(script, &mut crate::DefaultHost)
            .expect_err("poisoned eval");
        assert_eq!(err.kind, crate::error::ErrorKind::InternalError);
        assert_eq!(err.message, crate::vm::POISONED_VM_MESSAGE);
        let mut fresh = crate::realm::Realm::new().expect("realm");
        let value = fresh
            .vm
            .eval_source(script, &mut crate::DefaultHost)
        assert!(realm.vm.is_poisoned());
        let script = "function* ok() { yield 41; } ok().next().value + 1";
        let err = realm
            .eval_source(script, &mut crate::DefaultHost)
            .expect_err("poisoned eval");
        assert_eq!(err.kind, crate::error::ErrorKind::InternalError);
        assert_eq!(err.message, crate::vm::POISONED_VM_MESSAGE);
        let mut fresh = crate::realm::Realm::new().expect("realm");
        let value = fresh
            .vm
            .eval_source(script, &mut crate::DefaultHost)
        assert!(realm.vm.is_poisoned());
        let script = "20 + 22";
        let err = realm
            .vm
            .eval_source(script, &mut crate::DefaultHost)
            .expect_err("poisoned eval");
        assert_eq!(err.kind, crate::error::ErrorKind::InternalError);
        assert_eq!(err.message, crate::vm::POISONED_VM_MESSAGE);
        let mut fresh = crate::realm::Realm::new().expect("realm");
        let value = fresh
            .eval_source(script, &mut crate::DefaultHost)
}
