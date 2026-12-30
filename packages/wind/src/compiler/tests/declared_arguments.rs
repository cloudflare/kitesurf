// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Functions that declare a variable, function or parameter called `arguments`. Only some of
//! these declarations replace the object of the call.

use alloc::format;

fn check(cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        assert_eq!(super::eval_both(source), *expected, "{source}");
    }
}

#[test]
fn a_declared_variable_starts_with_the_object_of_the_call() {
    check(&[
        (
            "function f() { var arguments; return arguments.length + ':' + arguments[0]; } f(7, 8)",
            "2:7",
        ),
        (
            "function f() { var a, arguments, b; return [a, b, ...arguments].join(); } f(1, 2, 3)",
            ",,1,2,3",
        ),
        (
            "function f(p) { var q, arguments; return [p, q, ...arguments].join(); } f(1, 2, 3)",
            "1,,1,2,3",
        ),
        (
            "function f() { var arguments = arguments[1]; return arguments; } f(1, 2)",
            "2",
        ),
        (
            "function f() { var arguments; return (() => arguments[0])(); } f(4)",
            "4",
        ),
        (
            "function* f() { var x, arguments; yield arguments[0]; } f(5).next().value",
            "5",
        ),
        (
            "function f(p = 1) { var arguments; return arguments[1]; } f(1, 6)",
            "6",
        ),
        (
            "function f(g = () => arguments) { var arguments = 1; return g()[1]; } f(void 0, 3)",
            "3",
        ),
    ]);
}

#[test]
fn a_declared_variable_shares_its_elements_with_the_parameters() {
    check(&[
        (
            "function f(p) { var arguments; p = 5; return arguments[0]; } f(1)",
            "5",
        ),
        (
            "function f(p) { var arguments; arguments[0] = 6; return p; } f(1)",
            "6",
        ),
    ]);
}

#[test]
fn a_function_in_a_block_replaces_the_object_when_it_is_reached() {
    check(&[
        (
            "function f() { var a, first = arguments[0]; { function arguments() {} } \
             return first + typeof arguments; } f(9)",
            "9function",
        ),
        (
            "function take() { return arguments.length; } \
             function f() { { function arguments() {} } return take.apply(null, arguments); } \
             f(1, 2)",
            "0",
        ),
    ]);
}

#[test]
fn assigned_variables_are_what_apply_passes_on() {
    for body in [
        "var arguments = [6];",
        "var { arguments } = { arguments: [6] };",
        "for (var arguments of [[6]]);",
        "arguments = [6];",
    ] {
        let source = format!(
            "function take(x) {{ return x; }} \
             function f() {{ {body} return take.apply(null, arguments); }} f(1)"
        );
        check(&[(&source, "6")]);
    }
}

#[test]
fn other_declarations_take_the_place_of_the_object() {
    check(&[
        (
            "function f() { function arguments() {} return typeof arguments; } f(1)",
            "function",
        ),
        (
            "function f() { var arguments; function arguments() {} return typeof arguments; } f(1)",
            "function",
        ),
        (
            "function f() { let arguments; return typeof arguments; } f(1)",
            "undefined",
        ),
        ("function f(arguments) { return arguments; } f(3)", "3"),
        (
            "function f(arguments) { var arguments; return arguments; } f(3)",
            "3",
        ),
        (
            "function f(a, ...arguments) { return arguments.join(); } f(1, 2, 3)",
            "2,3",
        ),
        (
            "function f({ arguments }) { return arguments; } f({ arguments: 4 })",
            "4",
        ),
        (
            "function f() { try { throw 5; } catch (arguments) { return arguments; } } f(1)",
            "5",
        ),
        (
            "function f() { return ((arguments) => arguments)(6); } f(1)",
            "6",
        ),
        (
            "function f() { return (() => { var arguments; return typeof arguments; })(); } f(1)",
            "undefined",
        ),
        (
            "function f() { { let arguments = 7; } return arguments[0]; } f(8)",
            "8",
        ),
    ]);
}

#[test]
fn shorthand_properties_read_the_object() {
    check(&[(
        "function f() { return { arguments }; } f(1, 2).arguments.length",
        "2",
    )]);
}
