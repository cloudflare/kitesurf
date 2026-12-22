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
