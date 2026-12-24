// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `instanceof` in the interpreter loop has to notice whatever can change the answer, even
//! after the same site has seen the same function many times.

use crate::counters::{Event, total};
use crate::{Engine, eval_fresh};

const SITE: &str = "
    const is = (value, right) => {
        try { return value instanceof right } catch (error) { return error.name }
    };
    const warm = (value, right) => {
        for (let i = 0; i < 5; i++) is(value, right);
        return is(value, right);
    };
";

fn check(source: &str, expected: &str) {
    let source = format!("{SITE}{source}");
    let result = eval_fresh(&source).unwrap_or_else(|error| error.to_string());
    assert_eq!(result, expected, "{source}");
}

#[test]
fn a_changed_prototype_counts_from_then_on() {
    check(
        "function F() {}
         const old = new F, seen = [warm(old, F)];
         F.prototype = {};
         seen.push(is(old, F), is(new F, F));
         F.prototype = 5;
         seen.push(is(old, F), is(1, F));
         F.prototype = old;
         seen.push(is(Object.create(old), F), is(old, F));
         seen.join()",
        "true,false,true,TypeError,false,true,false",
    );
    check(
        "function F() {}
         const value = {}, seen = [warm(value, F)];
         Object.setPrototypeOf(value, F.prototype);
         seen.push(is(value, F));
         Object.setPrototypeOf(value, null);
         seen.push(is(value, F));
         seen.join()",
        "false,true,false",
    );
}

#[test]
fn a_handler_added_later_is_called() {
    check(
        "function F() {}
         class A {}
         class B extends A {}
         const f = new F, b = new B, seen = [warm(f, F), warm(b, B), warm(b, A)];
         Object.defineProperty(F, Symbol.hasInstance, { value: () => false });
         Object.defineProperty(A, Symbol.hasInstance, { value: (value) => value === 1 });
         seen.push(is(f, F), is(b, B), is(1, B), is(b, A), is(1, A));
         seen.join()",
        "true,true,true,false,false,true,false,true",
    );
    check(
        "function F() {}
         const f = new F, seen = [warm(f, F), warm(1, F)];
         Object.setPrototypeOf(F, { [Symbol.hasInstance]: () => true });
         seen.push(is(1, F));
         Object.setPrototypeOf(F, null);
         seen.push(is(f, F), is(1, F));
         seen.join()",
        "true,false,true,true,false",
    );
}

#[test]
fn bound_functions_stand_for_their_target() {
    check(
        "function F() {}
         const f = new F, bound = F.bind(null), prototype = {};
         const seen = [warm(f, F), warm(f, bound)];
         Object.defineProperty(bound, 'prototype', { value: prototype, writable: true });
         seen.push(warm(f, bound), is(Object.create(prototype), bound));
         seen.join()",
        "true,true,true,false",
    );
}

#[test]
fn proxies_answer_for_themselves() {
    check(
        "function F() {}
         const f = new F, seen = [warm(f, F)];
         let traps = 0;
         const proxy = new Proxy({}, { getPrototypeOf() { traps++; return F.prototype } });
         const broken = new Proxy({}, { getPrototypeOf() { throw new RangeError } });
         seen.push(is(f, new Proxy(F, {})), is(proxy, F), is(Object.create(proxy), F), traps);
         seen.push(is(Object.create(broken), F));
         seen.join()",
        "true,true,true,true,2,RangeError",
    );
}

#[test]
fn a_right_side_without_a_prototype_throws_only_for_objects() {
    check(
        "let reads = 0;
         const getter = Object.defineProperty(() => 0, 'prototype', {
             get() { reads++; return Array.prototype },
         });
         [warm({}, () => 0), warm(1, () => 0), warm({}, {}), warm(1, 1), warm([], getter), reads,
             warm({}, function () {}), warm(null, Object), warm(Object.create(null), Object)].join()",
        "TypeError,false,TypeError,TypeError,true,6,false,false,false",
    );
}

/// Classes and built-in constructors are stored differently from ordinary functions, and a
/// page checks against all three.
#[test]
fn ordinary_right_sides_stay_in_the_loop() {
    let mut engine = Engine::new().expect("engine");
    let setup = "var F = function () {}, A = class {}, B = class extends A {};
        var f = new F, b = new B, bound = F.bind(null), fresh = function () {}; 0";
    engine.eval_script(setup).expect("setup");
    let mut slow = |right: &str| {
        let source = format!(
            "var found = 0;
             for (let i = 0; i < 40; i++) {{
                 found += f instanceof {right};
                 found += b instanceof {right};
                 found += 1 instanceof {right};
             }}
             found"
        );
        let before = total(Event::SlowInstanceOf);
        let found = engine.eval_script(&source).expect("script");
        (found, total(Event::SlowInstanceOf) - before)
    };
    for (right, found) in [
        ("F", "40"),
        ("A", "40"),
        ("B", "40"),
        ("Object", "80"),
        ("Array", "0"),
    ] {
        assert_eq!(slow(right), (found.to_owned(), 0), "{right}");
    }
    assert_eq!(slow("bound"), ("40".to_owned(), 120));
    let (found, misses) = slow("fresh");
    assert_eq!(found, "0");
    assert!(misses <= 1, "{misses}");
}

#[test]
fn constructor_prototype_cache_handles_many_shapes_and_non_objects() {
    let actual = eval_fresh(
        r#"(() => {
             let ok = true;
             const ctors = [];
             for (let i = 0; i < 24; i++) {
                 const f = function (x) { this.x = x; };
                 for (let j = 0; j < i; j++) f["s" + j] = j;
                 f.prototype.tag = i;
                 ctors.push(f);
             }
             for (let r = 0; r < 4; r++) {
                 for (let i = 0; i < 24; i++) {
                     const o = new ctors[i](r);
                     ok = ok && Object.getPrototypeOf(o) === ctors[i].prototype
                         && o.tag === i && o.x === r;
                 }
             }
             const Prim = function (x) { this.x = x; };
             for (let j = 0; j < 10; j++) Prim["p" + j] = j;
             Prim.prototype = 7;
             const p = new Prim(9);
             ok = ok && Object.getPrototypeOf(p) === Object.prototype && p.x === 9;
             return ok;
         })()"#,
    )
    .expect("constructor prototypes");
    assert_eq!(actual, "true");
}
