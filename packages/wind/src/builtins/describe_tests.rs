// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::vec::Vec;

#[test]
fn builtin_error_messages_match_v8() {
    let rows: &[(&str, &str)] = &[
        (
            "Object.defineProperty({},'a',1)",
            "TypeError: Property description must be an object: 1",
        ),
        (
            "Object.defineProperty(Object.freeze({}),'a',{value:1})",
            "TypeError: Cannot define property a, object is not extensible",
        ),
        (
            "var o={};Object.defineProperty(o,'a',{value:1});Object.defineProperty(o,'a',{value:2})",
            "TypeError: Cannot redefine property: a",
        ),
        (
            "Object.setPrototypeOf({},1)",
            "TypeError: Object prototype may only be an Object or null: 1",
        ),
        (
            "Object.create(1)",
            "TypeError: Object prototype may only be an Object or null: 1",
        ),
        (
            "new Proxy({},null)",
            "TypeError: Cannot create proxy with a non-object as target or handler",
        ),
        (
            "new Proxy(1,{})",
            "TypeError: Cannot create proxy with a non-object as target or handler",
        ),
        ("new Array(-1)", "RangeError: Invalid array length"),
        ("'a'.repeat(-1)", "RangeError: Invalid count value: -1"),
        ("[].map()", "TypeError: undefined is not a function"),
        ("[].map(1)", "TypeError: number 1 is not a function"),
        ("[1].forEach({})", "TypeError: object is not a function"),
        (
            "[1].sort(1)",
            "TypeError: The comparison function must be either a function or undefined: 1",
        ),
        (
            "new Map([1])",
            "TypeError: Iterator value 1 is not an entry object",
        ),
        (
            "new Map(1)",
            "TypeError: number 1 is not iterable (cannot read property Symbol(Symbol.iterator))",
        ),
        (
            "new Set(1)",
            "TypeError: number 1 is not iterable (cannot read property Symbol(Symbol.iterator))",
        ),
        (
            "new WeakMap().set(1,1)",
            "TypeError: Invalid value used as weak map key",
        ),
        (
            "new WeakSet().add(1)",
            "TypeError: Invalid value used in weak set",
        ),
        (
            "new Promise()",
            "TypeError: Promise resolver undefined is not a function",
        ),
        (
            "new Promise(1)",
            "TypeError: Promise resolver 1 is not a function",
        ),
        (
            "Promise()",
            "TypeError: Promise constructor cannot be invoked without 'new'",
        ),
        ("Map()", "TypeError: Constructor Map requires 'new'"),
        (
            "Promise.resolve.call(1)",
            "TypeError: PromiseResolve called on non-object",
        ),
        (
            "Map.prototype.get.call({},1)",
            "TypeError: Method Map.prototype.get called on incompatible receiver #<Object>",
        ),
        (
            "Set.prototype.add.call([],1)",
            "TypeError: Method Set.prototype.add called on incompatible receiver [object Array]",
        ),
        (
            "Date.prototype.getTime.call({})",
            "TypeError: this is not a Date object.",
        ),
        (
            "RegExp('[')",
            "SyntaxError: Invalid regular expression: /[/: Unterminated character class",
        ),
        (
            "new RegExp('a','zz')",
            "SyntaxError: Invalid flags supplied to RegExp constructor 'zz'",
        ),
        (
            "'a'.matchAll(/a/)",
            "TypeError: String.prototype.matchAll called with a non-global RegExp argument",
        ),
        (
            "'a'.replaceAll(/a/,'')",
            "TypeError: String.prototype.replaceAll called with a non-global RegExp argument",
        ),
        (
            "String.fromCodePoint(-1)",
            "RangeError: Invalid code point -1",
        ),
        (
            "'a'.normalize('x')",
            "RangeError: The normalization form should be one of NFC, NFD, NFKC, NFKD.",
        ),
        (
            "Reflect.ownKeys(1)",
            "TypeError: Reflect.ownKeys called on non-object",
        ),
        (
            "Reflect.apply(1)",
            "TypeError: Function.prototype.apply was called on 1, which is a number and not a function",
        ),
        (
            "Function.prototype.call.call(1)",
            "TypeError: Function.prototype.call was called on 1, which is a number and not a function",
        ),
        (
            "Function.prototype.toString.call({})",
            "TypeError: Function.prototype.toString requires that 'this' be a Function",
        ),
        (
            "Symbol()+''",
            "TypeError: Cannot convert a Symbol value to a string",
        ),
        (
            "Symbol()+1",
            "TypeError: Cannot convert a Symbol value to a number",
        ),
        (
            "`${Symbol('q')}`",
            "TypeError: Cannot convert a Symbol value to a string",
        ),
        (
            "1n+1",
            "TypeError: Cannot mix BigInt and other types, use explicit conversions",
        ),
        (
            "BigInt(1.5)",
            "RangeError: The number 1.5 cannot be converted to a BigInt because it is not an integer",
        ),
        ("BigInt('x')", "SyntaxError: Cannot convert x to a BigInt"),
        (
            "+1n",
            "TypeError: Cannot convert a BigInt value to a number",
        ),
        (
            "({[Symbol.toPrimitive]:1})+''",
            "TypeError: number 1 is not a function",
        ),
        #[cfg(feature = "intl")]
        (
            "new Intl.NumberFormat('xx-invalid-locale-zzzzzzzzzzz')",
            "RangeError: Invalid language tag: xx-invalid-locale-zzzzzzzzzzz",
        ),
        (
            "new Uint8Array(-1)",
            "RangeError: Invalid typed array length: -1",
        ),
        (
            "new Uint16Array(new ArrayBuffer(3))",
            "RangeError: byte length of Uint16Array should be a multiple of 2",
        ),
        (
            "new Uint16Array(new ArrayBuffer(4),1)",
            "RangeError: start offset of Uint16Array should be a multiple of 2",
        ),
        (
            "new DataView(1)",
            "TypeError: First argument to DataView constructor must be an ArrayBuffer",
        ),
        (
            "new DataView(new ArrayBuffer(1)).getInt32(0)",
            "RangeError: Offset is outside the bounds of the DataView",
        ),
        (
            "new ArrayBuffer(-1)",
            "RangeError: Invalid array buffer length",
        ),
        ("Array.from(1,2)", "TypeError: number 2 is not a function"),
        (
            "Array.from({length:-1},1)",
            "TypeError: number 1 is not a function",
        ),
        (
            "Object.fromEntries(1)",
            "TypeError: number 1 is not iterable (cannot read property Symbol(Symbol.iterator))",
        ),
        (
            "Object.fromEntries([1])",
            "TypeError: Iterator value 1 is not an entry object",
        ),
        (
            "(123n)()",
            "TypeError: (intermediate value) is not a function",
        ),
        (
            "(1n << 1000000n)()",
            "TypeError: ((intermediate value) << (intermediate value)) is not a function",
        ),
        (
            "new Promise(123n)",
            "TypeError: Promise resolver 123 is not a function",
        ),
        (
            "new Promise(1n << 1000000n)",
            "TypeError: Promise resolver <a very large BigInt> is not a function",
        ),
        (
            "Function.prototype.call.call(123n)",
            "TypeError: Function.prototype.call was called on 123, which is a bigint and not a function",
        ),
        (
            "Function.prototype.call.call(1n << 1000000n)",
            "TypeError: Function.prototype.call was called on <a very large BigInt>, which is a bigint and not a function",
        ),
        (
            "[].map('abc')",
            "TypeError: string \"abc\" is not a function",
        ),
    ];
    let mut mismatches = Vec::new();
    for &(source, expected) in rows {
        let script = format!(
            "try {{ (0, eval)({source:?}); 'no error' }} catch (e) {{ e.name + ': ' + e.message }}"
        );
        let actual =
            crate::eval_fresh(&script).unwrap_or_else(|error| format!("eval error: {error}"));
        if actual != expected {
            mismatches.push(format!(
                "{source}\n  expected: {expected}\n  actual:   {actual}"
            ));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

#[test]
fn error_text_does_not_run_user_code() {
    let source = "var o={toString(){throw 1},get constructor(){throw 2}};\
        try{new Map([1,o])}catch(e){e.name}";
    assert_eq!(crate::eval_fresh(source).expect("eval"), "TypeError");
}

#[test]
fn call_site_string_text_is_bounded_without_copying_long_strings() {
    let source = format!("[].map({:?})", "a".repeat(500));
    let script =
        format!("try {{ {source}; 'no error' }} catch (e) {{ e.name + ': ' + e.message }}");
    let expected = format!(
        "TypeError: string \"{}<...>\" is not a function",
        "a".repeat(100)
    );
    assert_eq!(crate::eval_fresh(&script).expect("message"), expected);
    let short = "try { [].map('abc'); 'no error' } catch (e) { e.name + ': ' + e.message }";
    assert_eq!(
        crate::eval_fresh(short).expect("short"),
        "TypeError: string \"abc\" is not a function"
    );
}
