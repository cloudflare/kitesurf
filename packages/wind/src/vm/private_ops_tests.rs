// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::ToString;

/// Each row is strict code and the error that V8 throws for it.
#[test]
fn private_member_errors_name_the_member() {
    let rows: &[(&str, &str)] = &[
        (
            "class A{#p;static t(o){return o.#p}};A.t({})",
            "TypeError: Cannot read private member #p from an object whose class did not declare it",
        ),
        (
            "class A{#p;static t(o){o.#p=1}};A.t({})",
            "TypeError: Cannot write private member #p to an object whose class did not declare it",
        ),
        (
            "class A{#p;static t(o){o.#p++}};A.t({})",
            "TypeError: Cannot read private member #p from an object whose class did not declare it",
        ),
        (
            "class A{#m(){};static t(o){o.#m()}};A.t({})",
            "TypeError: Cannot read private member #m from an object whose class did not declare it",
        ),
        (
            "class A{#m(){};static t(o){o.#m=1}};A.t(new A)",
            "TypeError: Private method '#m' is not writable",
        ),
        (
            "class A{get #g(){return 1};static t(o){o.#g=1}};A.t(new A)",
            "TypeError: '#g' was defined without a setter",
        ),
        (
            "class A{set #g(v){};static t(o){return o.#g}};A.t(new A)",
            "TypeError: '#g' was defined without a getter",
        ),
        (
            "class A{#p;static t(o){return #p in o}};A.t(1)",
            "TypeError: Cannot use 'in' operator to search for '#p' in 1",
        ),
    ];
    for (source, expected) in rows {
        let program = format!("'use strict';{source}");
        let error = crate::eval_fresh(&program).expect_err(source);
        assert_eq!(error.to_string(), *expected, "{source}");
    }
}

#[test]
fn private_accessor_throws_reach_the_caller_unchanged() {
    let rows: &[(&str, &str)] = &[
        (
            "class A{get #g(){throw new TypeError('mine')};static t(o){return o.#g}};A.t(new A)",
            "TypeError: mine",
        ),
        (
            "class A{set #g(v){throw new TypeError('mine')};static t(o){o.#g=1}};A.t(new A)",
            "TypeError: mine",
        ),
    ];
    for (source, expected) in rows {
        let program = format!("'use strict';{source}");
        let error = crate::eval_fresh(&program).expect_err(source);
        assert_eq!(error.to_string(), *expected, "{source}");
    }
}
