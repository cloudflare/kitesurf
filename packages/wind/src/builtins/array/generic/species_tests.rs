// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::{String, ToString};

use crate::realm::{Realm, RealmSnapshot};
use crate::{DefaultHost, Engine};

use super::{array_concat_is_default, array_species_is_default};

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("eval failed for {source}: {error}"))
}

fn eval_realm(realm: &mut Realm, source: &str) -> String {
    let mut host = DefaultHost;
    let value = realm
        .eval_value(source, &mut host)
        .unwrap_or_else(|error| panic!("eval failed for {source}: {error}"));
    let text = crate::vm::ops::to_string_value_with_host(&mut realm.vm, &mut host, value)
        .unwrap_or_else(|error| panic!("to string failed for {source}: {error}"));
    let id = text.as_string().expect("result is not a string");
    realm.vm.heap.strings.to_rust_string_lossy(id)
}

#[test]
fn dense_reads_cover_arguments_and_refuse_unwritable_lengths() {
    assert_eq!(
        eval("(function(){ return Array.prototype.slice.call(arguments, 1).join(); })(1,2,3)"),
        "2,3"
    );
    assert_eq!(
        eval(
            "(function(a,b){ var r=[arguments[0],arguments[1]]; b=7; return r.join()+'|'+[arguments[0],arguments[1]].join(); })(1,2)"
        ),
        "1,2|1,7"
    );
    assert_eq!(
        eval(
            "(function(){ var a=[1,2,3]; Object.defineProperty(a,'length',{writable:false}); try { a.push(4); return 'ok' } catch (e) { return e.name+'|'+a.length } })()"
        ),
        "TypeError|3"
    );
    assert_eq!(
        eval(
            "(function(){ var a=[1,2]; Object.freeze(a); try { a.pop(); return 'ok' } catch (e) { return e.name+'|'+a.length } })()"
        ),
        "TypeError|2"
    );
}

#[test]
fn all_seven_methods_observe_species_subclass_before_and_after_warm() {
    const BODY: &str = r#"
        class Sub extends Array {}
        const runAll = () => {
          const a = [1, 2];
          return [
            a.slice(0),
            a.concat([3]),
            a.map((x) => x + 1),
            a.filter((x) => x > 1),
            [1, 2].splice(0, 1),
            [[1], [2]].flat(1),
            a.flatMap((x) => [x]),
          ].map((r) => (r instanceof Sub ? 'S' : 'A') + ':' + r.join()).join('|');
        };
    "#;
    const BEFORE: &str = "A:1,2|A:1,2,3|A:2,3|A:2|A:1|A:1,2|A:1,2";
    const AFTER: &str = "S:1,2|S:1,2,3|S:2,3|S:2|S:1|S:1,2|S:1,2";
    let setups = [
        "Object.defineProperty(Array, Symbol.species, { value: Sub, configurable: true });",
        "Object.defineProperty(Array, Symbol.species, { \
         get() { return Sub; }, configurable: true });",
        "delete Array[Symbol.species]; Function.prototype[Symbol.species] = Sub;",
        "Array.prototype.constructor = Sub;",
        "Object.defineProperty(Array.prototype, 'constructor', { \
         value: Sub, configurable: true, writable: true });",
        "Object.defineProperty(Array.prototype, 'constructor', { \
         get() { return Sub; }, configurable: true });",
        "delete Array.prototype.constructor; Object.prototype.constructor = Sub;",
    ];
    for warm in [false, true] {
        for setup in setups {
            let script = if warm {
                format!(
                    "(() => {{ {BODY} const before = runAll(); runAll(); {setup} \
                     return [before, runAll()].join('||'); }})()"
                )
            } else {
                format!("(() => {{ {BODY} {setup} return runAll(); }})()")
            };
            let expected = if warm {
                format!("{BEFORE}||{AFTER}")
            } else {
                AFTER.to_string()
            };
            assert_eq!(eval(&script), expected, "warm={warm} setup={setup}");
        }
    }
}

#[test]
fn bit_state_for_mutations_harmless_ops_and_instance_overrides() {
    let mut engine = Engine::new().expect("engine");
    assert_eq!(
        engine
            .realm()
            .vm
            .array_iteration
            .map(|(.., f)| f & crate::vm::ARRAY_SPECIES_INTACT != 0),
        Some(true)
    );
    assert!(array_species_is_default(&mut engine.realm_mut().vm));

    let mut engine = Engine::new().expect("engine");
    assert_eq!(
        engine
            .eval_script(
                "class Sub extends Array {}; Array[Symbol.species] = Sub; \
                 ([1, 2].slice(1) instanceof Sub) + ''"
            )
            .expect("sloppy species assignment"),
        "false"
    );
    assert!(array_species_is_default(&mut engine.realm_mut().vm));

    let mut engine = Engine::new().expect("engine");
    assert_eq!(
        engine
            .eval_script(
                "'use strict'; class Sub extends Array {}; \
                 try { Array[Symbol.species] = Sub; 'ok' } catch (e) { e.name }"
            )
            .expect("strict species assignment"),
        "TypeError"
    );
    assert!(array_species_is_default(&mut engine.realm_mut().vm));

    let mut engine = Engine::new().expect("engine");
    assert_eq!(
        engine
            .eval_script(
                "Object.seal(Array); Object.seal(Array.prototype); \
                 Object.freeze(Array.prototype); [1, 2].slice(1).join()"
            )
            .expect("seal and freeze"),
        "2"
    );
    assert!(array_species_is_default(&mut engine.realm_mut().vm));

    let mut engine = Engine::new().expect("engine");
    assert_eq!(
        engine
            .eval_script("Object.freeze(Array); [1, 2].slice(1).join()")
            .expect("freeze Array"),
        "2"
    );
    assert!(array_species_is_default(&mut engine.realm_mut().vm));

    let mut engine = Engine::new().expect("engine");
    assert_eq!(
        engine
            .eval_script(
                "Object.setPrototypeOf(Array.prototype, { extra: 1 }); \
                 [1, 2].slice(1).join()"
            )
            .expect("setPrototypeOf"),
        "2"
    );
    assert!(array_species_is_default(&mut engine.realm_mut().vm));
    assert!(!array_concat_is_default(&mut engine.realm_mut().vm));

    let mut engine = Engine::new().expect("engine");
    assert_eq!(
        engine
            .eval_script(
                "Array.prototype[Symbol.isConcatSpreadable] = false; \
                 [1, 2].concat([3]).length + ':' + [1, 2].slice(1).join()"
            )
            .expect("isConcatSpreadable"),
        "2:2"
    );
    assert!(array_species_is_default(&mut engine.realm_mut().vm));
    assert!(!array_concat_is_default(&mut engine.realm_mut().vm));

    let mut engine = Engine::new().expect("engine");
    assert_eq!(
        engine
            .eval_script(
                "class Sub extends Array {}; \
                 const ownCtor = [1, 2]; ownCtor.constructor = Sub; \
                 const subProto = Object.create(Array.prototype); \
                 subProto.constructor = Sub; \
                 const changedProto = [1, 2]; \
                 Object.setPrototypeOf(changedProto, subProto); \
                 const extra = [1, 2]; extra.foo = 1; \
                 const plain = [1, 2]; \
                 [ \
                   ownCtor.slice(0) instanceof Sub, \
                   ownCtor.map((x) => x) instanceof Sub, \
                   changedProto.slice(0) instanceof Sub, \
                   changedProto.filter(() => true) instanceof Sub, \
                   extra.slice(0) instanceof Sub, \
                   plain.slice(0) instanceof Sub, \
                 ].join(',')"
            )
            .expect("instance overrides"),
        "true,true,true,true,false,false"
    );
    assert!(array_species_is_default(&mut engine.realm_mut().vm));

    for setup in [
        "Object.defineProperty(Array, Symbol.species, { value: null, configurable: true })",
        "delete Array[Symbol.species]",
        "Array.prototype.constructor = Object",
        "Object.defineProperty(Array.prototype, 'constructor', { \
         get() { return Array; }, configurable: true })",
        "delete Array.prototype.constructor",
    ] {
        let mut engine = Engine::new().expect("engine");
        engine.eval_value(setup).expect("mutation setup");
        assert!(
            !array_species_is_default(&mut engine.realm_mut().vm),
            "species bit should clear for {setup}"
        );
    }
}

#[test]
fn two_realms_are_isolated_and_snapshot_after_change_keeps_cleared_bit() {
    let snapshot = RealmSnapshot::shared().expect("snapshot");
    let mut r1 = snapshot.instantiate();
    let mut r2 = snapshot.instantiate();
    assert!(array_species_is_default(&mut r1.vm));
    assert!(array_species_is_default(&mut r2.vm));

    assert_eq!(
        eval_realm(
            &mut r1,
            "globalThis.Sub = class Sub extends Array {}; \
             Object.defineProperty(Array, Symbol.species, { value: Sub, configurable: true }); \
             ([1, 2].slice(0) instanceof Sub) + ''"
        ),
        "true"
    );
    assert!(!array_species_is_default(&mut r1.vm));
    assert!(array_species_is_default(&mut r2.vm));
    assert_eq!(
        eval_realm(
            &mut r2,
            "class Sub extends Array {}; \
             ([1, 2].slice(0) instanceof Sub) + ':' + [1, 2].map((x) => x + 1).join()"
        ),
        "false:2,3"
    );

    let mut base = Realm::new().expect("realm");
    let _ = eval_realm(
        &mut base,
        "[1, 2].slice(0); globalThis.Sub = class Sub extends Array {}; \
         Object.defineProperty(Array, Symbol.species, { value: Sub, configurable: true }); 'ok'",
    );
    let mut cloned = Realm {
        vm: base.vm.clone(),
        intrinsics: base.intrinsics,
    };
    assert!(!array_species_is_default(&mut cloned.vm));
    assert_eq!(
        eval_realm(
            &mut cloned,
            "([1, 2].slice(1) instanceof Sub) + ':' + ([1, 2].map((x) => x) instanceof Sub)"
        ),
        "true:true"
    );

    let mut base = Realm::new().expect("realm");
    let _ = eval_realm(
        &mut base,
        "globalThis.Sub = class Sub extends Array {}; \
         Array.prototype.constructor = Sub; 'ok'",
    );
    let mut cloned = Realm {
        vm: base.vm.clone(),
        intrinsics: base.intrinsics,
    };
    assert!(!array_species_is_default(&mut cloned.vm));
    assert_eq!(
        eval_realm(
            &mut cloned,
            "([1, 2].concat([3]) instanceof Sub) + ':' + \
             ([1, 2].filter(() => true) instanceof Sub)"
        ),
        "true:true"
    );
}

#[test]
fn slice_sets_length_on_species_target() {
    let cases: &[(&str, &str)] = &[
        (
            "(() => { \
               class A extends Array { \
                 static get [Symbol.species]() { return function(n) { this.n = n; }; } \
               } \
               var r = new A(10, 20).slice(0); \
               return [r.n, r[0], r[1], r.length].join(','); \
             })()",
            "2,10,20,2",
        ),
        (
            "(() => { \
               class A extends Array { \
                 static get [Symbol.species]() { \
                   return function() { \
                     Object.defineProperty(this, 'length', { \
                       value: 0, writable: false, configurable: false \
                     }); \
                   }; \
                 } \
               } \
               try { new A(10, 20).slice(0); return 'ok'; } catch (e) { return e.name; } \
             })()",
            "TypeError",
        ),
        (
            "(() => { \
               var log = []; \
               class A extends Array { \
                 static get [Symbol.species]() { \
                   return function(n) { \
                     log.push('ctor:' + n); \
                     return new Proxy({}, { \
                       set(t, k, v) { log.push('set:' + String(k) + '=' + v); t[k] = v; return true; } \
                     }); \
                   }; \
                 } \
               } \
               new A(10, 20).slice(0); \
               new A(10, 20).slice(2, 1); \
               return log.join(','); \
             })()",
            "ctor:2,set:length=2,ctor:0,set:length=0",
        ),
        (
            "(() => { \
               class A extends Array { \
                 static get [Symbol.species]() { return function() {}; } \
               } \
               var a = new A(3); a[0] = 'x'; \
               var r = a.slice(0); \
               return [r[0], 1 in r, r.length].join(','); \
             })()",
            "x,false,3",
        ),
    ];
    for (source, expected) in cases {
        assert_eq!(eval(source), *expected, "{source}");
    }
}
