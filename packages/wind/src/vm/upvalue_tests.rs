// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Closures and the variables they share, while the function that declared these still runs,
//! after it returned, and while it is suspended.

fn check(source: &str, expected: &str) {
    // The single-pass compiler rejects array spread, which selects the AST compiler.
    for prefix in ["", "[...[]]; "] {
        let source = format!("{prefix}{source}");
        let result = crate::eval_fresh(&source).unwrap_or_else(|error| error.to_string());
        assert_eq!(result, expected, "{source}");
    }
}

#[test]
fn every_level_of_a_recursion_keeps_its_own_variable() {
    check(
        "(() => {
            const kept = [];
            function walk(n) {
                let own = n;
                const add = () => ++own;
                kept.push(add);
                if (n > 0) walk(n - 1);
                add();
                return own;
            }
            const top = walk(300);
            return [top, kept[0](), kept[299](), kept[300](), kept[0]()].join();
        })()",
        "301,302,3,2,303",
    );
}

#[test]
fn closures_share_variables_captured_in_any_order() {
    check(
        "(() => {
            let a = 1, b = 2, c = 3, d = 4;
            const all = () => [a, b, c, d].join('');
            const add = [() => d++, () => a++, () => c++, () => b++];
            for (const f of add) f();
            a = 7;
            return all() + a + b + c + d;
        })()",
        "73457345",
    );
    check(
        "(() => {
            let a = 1, b = 2, c = 3, d = 4, e = 5, f = 6;
            const sum = () => a + b + c + d + e + f, none = () => 7;
            a = 10;
            return [sum(), none()].join();
        })()",
        "30,7",
    );
}

#[test]
fn a_round_of_a_loop_closes_only_its_own_variables() {
    check(
        "(() => {
            let outer = 0;
            const kept = [];
            for (let i = 0; i < 3; i++) {
                let inner = i * 10;
                kept.push(() => { outer += inner + i; inner++ });
                outer++;
            }
            for (const f of kept) f();
            kept[0]();
            return [outer, kept.length].join();
        })()",
        "37,3",
    );
}

#[test]
fn suspended_functions_find_their_variables_again() {
    check(
        "(() => {
            function* numbers() {
                let a = 1, b = 2;
                const swap = () => { const c = a; a = b; b = c };
                yield swap;
                yield a * 10 + b;
                swap();
                yield a * 10 + b;
            }
            const one = numbers(), two = numbers();
            const swap = one.next().value, other = two.next().value;
            swap();
            const seen = [one.next().value, two.next().value];
            swap(); other(); other();
            seen.push(one.next().value, two.next().value);
            return seen.join();
        })()",
        "21,12,21,21",
    );
}

#[test]
fn scopes_of_eval_and_with_stay_reachable() {
    check(
        "(() => {
            let x = 1;
            const add = eval('() => ++x');
            add();
            x += 10;
            return [add(), x].join();
        })()",
        "13,13",
    );
    check(
        "Function('o', 'with (o) { return () => x }')({ x: 5 })()",
        "5",
    );
}

#[test]
fn returning_leaves_the_last_values_in_the_closure() {
    check(
        "(() => {
            function late() { let x = 1; const read = () => x; try { return read } finally { x = 2 } }
            function mapped(a) { const read = () => a; arguments[0] = 5; return read }
            function Counter() { let count = 0; this.next = () => ++count }
            const counter = new Counter;
            return [late()(), mapped(1)(), counter.next(), counter.next()].join();
        })()",
        "2,5,1,2",
    );
}

/// Closing the variables of a function called in between used to clear the mark that sent the
/// constructor through these checks, and `new` returned an uninitialized value.
#[test]
fn a_derived_constructor_that_called_a_closure_factory_still_checks_its_result() {
    const RUN: &str = "
        const make = (x) => () => x;
        class A {}
        const run = (body) => { try { return body() } catch (error) { return error.name } };
    ";
    for (source, expected) in [
        (
            "class B extends A { constructor() { super(); make(1); return 1 } } run(() => new B)",
            "TypeError",
        ),
        (
            "class B extends A { constructor() { make(1) } } run(() => new B)",
            "ReferenceError",
        ),
        (
            "class B extends A {
                 constructor() { super(); const self = () => this; make(1); this.own = self() === this }
             }
             run(() => new B().own)",
            "true",
        ),
        (
            "class B extends A { constructor() { super(); make(1); return { other: 3 } } }
             run(() => new B().other)",
            "3",
        ),
        (
            "class B { constructor() { make(1); return 1 } } run(() => new B() instanceof B)",
            "true",
        ),
    ] {
        check(&format!("{RUN}{source}"), expected);
    }
}
