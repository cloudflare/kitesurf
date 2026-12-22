// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shortcuts on the way into built-ins: methods of strings, `typeof`, appending to arrays and
//! property keys. Each case first warms its site, and then changes what the site relied on.

fn check(source: &str) {
    let result = crate::eval_fresh(source).unwrap_or_else(|error| error.to_string());
    assert_eq!(result, "true", "{source}");
}

#[test]
fn typeof_results_survive_collections() {
    check(
        "(() => { const values = [undefined, null, true, 1, 1.5, 'a', Symbol(), 1n, {}, [], () => 1, Math.max, class {}];
            const names = () => values.map((v) => typeof v).join();
            const first = names(); let garbage;
            for (let i = 0; i < 3000; i++) garbage = { i, text: 'x' + i };
            return names() === first && typeof missing === 'undefined'
                && first === 'undefined,object,boolean,number,number,string,symbol,bigint,object,object,function,function,function' })()",
    );
}

#[test]
fn own_property_checks_accept_every_kind_of_key() {
    check(
        "(() => { const o = { a: 1, 'é': 2, '取': 3, 7: 4, '07': 5, ab: 6, [Symbol.iterator]: 7 };
            const rope = (x, y) => x + y, cut = 'xaby'.slice(1, 3);
            const own = ['a', 'é', '取', '7', 7, '07', rope('a', 'b'), cut, Symbol.iterator, { toString: () => 'a' }];
            const missing = ['b', 'É', 'Ã©', '8', 8, '007', '-7', rope('b', 'a'), Symbol.asyncIterator, 'toString', null];
            return own.every((k) => o.hasOwnProperty(k) && Object.hasOwn(o, k))
                && !missing.some((k) => o.hasOwnProperty(k) || Object.hasOwn(o, k)) })()",
    );
}
