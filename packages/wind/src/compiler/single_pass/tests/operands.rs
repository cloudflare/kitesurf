// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shortcuts for a name or a constant as an operand. They depend on what follows it, because
//! the operand can turn out to be only the start of a longer expression.

use super::root::assert_single;

#[test]
fn a_returned_name_can_be_the_start_of_a_longer_expression() {
    let setup = "function id(v) { return v; } function f(a, b) { return a";
    for (rest, expected) in [
        ("\n+ b", "i5"),
        ("\n- b", "i1"),
        ("\n/ b", "f3ff8000000000000"),
        ("\n&& b", "i2"),
        ("\n? b : 0", "i2"),
        ("\n, b", "i2"),
        ("\n// more\n+ b + a", "i8"),
        ("\n;", "i3"),
        ("\nb", "i3"),
        ("\n++b", "i3"),
        ("\nif (b) id(b);", "i3"),
        ("\n'text'", "i3"),
        ("", "i3"),
    ] {
        assert_single(&[(&format!("{setup}{rest} }} f(3, 2)"), expected)]);
    }
    assert_single(&[
        (
            "function f(call, v) { return call\n(v) } f((v) => v + 1, 2)",
            "i3",
        ),
        ("function f(list) { return list\n[1] } f([4, 5])", "i5"),
        ("function f(o) { return o\n.p } f({ p: 6 })", "i6"),
        (
            "function F() { this.p = 7; } F.prototype.get = function () { return this\n.p }; \
             new F().get()",
            "i7",
        ),
    ]);
}

#[test]
fn a_target_keeps_the_object_and_the_key_from_before_its_value() {
    let setup = "function next(v) { return v; } function f() { \
        var i = 0, a = [], first = {}, other = {}, o = first;";
    for (code, expected) in [
        ("a[i] = 1 + i++; a[i] = 2; return a.join();", "s1,2"),
        ("a[i] = 'n' + i++; a[i] = 'm'; return a.join();", "sn0,m"),
        ("a[i] = this.next(i++); a[i] = 2; return a.join();", "s0,2"),
        ("a[i] = null == i++; a[i] = 2; return a.join();", "sfalse,2"),
        ("a[i] = i\n+ i++; a[i] = 2; return a.join();", "s0,2"),
        ("a[i] = 5, i++; a[i] = 6; return a.join();", "s5,6"),
        (
            "o.x = 1 + (o = other, 2); return first.x + ':' + other.x;",
            "s3:undefined",
        ),
        (
            "o.x = 'v' + (o = other, 2); return first.x + ':' + other.x;",
            "sv2:undefined",
        ),
        (
            "o.x = i\n+ (o = other, 2); return first.x + ':' + other.x;",
            "s2:undefined",
        ),
    ] {
        assert_single(&[(&format!("{setup} {code} }} f()"), expected)]);
    }
}
