// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;

#[test]
fn unsigned_shift_results_are_unsigned() {
    let source = "((x, y, s) => { let z = x; z >>>= 0; \
        return [x >>> 0, x >>> y, x >>> 1, x >>> 32, s >>> 0, s >>> y, z, (x >>> 0) | 0].join() \
        })(-1, 0, '-2')";
    let expected =
        "4294967295,4294967295,2147483647,4294967295,4294967294,4294967294,4294967295,-1";
    for prefix in ["", "[...[]]; "] {
        let got = crate::eval_fresh(&format!("{prefix}{source}")).expect("eval");
        assert_eq!(got, expected, "{prefix:?}");
    }
}
