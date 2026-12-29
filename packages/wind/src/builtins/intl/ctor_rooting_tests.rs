// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Constructors keep the prototype `newTarget` gave them while option getters run page code.

use alloc::format;

use crate::eval_fresh;

/// Every `Intl` constructor, its tag argument, and an options object whose getter runs the
/// page code that collects. `$` stands for that code.
#[rustfmt::skip]
const CONSTRUCTORS: &[(&str, &str, &str)] = &[
    ("Intl.NumberFormat", "'en'", "get localeMatcher() { $ return 'best fit' }"),
    ("Intl.DateTimeFormat", "'en'", "get localeMatcher() { $ return 'best fit' }"),
    ("Intl.DurationFormat", "'en'", "get localeMatcher() { $ return 'best fit' }"),
    ("Intl.Collator", "'en'", "get localeMatcher() { $ return 'best fit' }"),
    ("Intl.ListFormat", "'en'", "get localeMatcher() { $ return 'best fit' }"),
    ("Intl.RelativeTimeFormat", "'en'", "get localeMatcher() { $ return 'best fit' }"),
    ("Intl.PluralRules", "'en'", "get localeMatcher() { $ return 'best fit' }"),
    ("Intl.Segmenter", "'en'", "get localeMatcher() { $ return 'best fit' }"),
    ("Intl.DisplayNames", "'en'", "type: 'language', get localeMatcher() { $ return 'best fit' }"),
    ("Intl.Locale", "'en'", "get language() { $ return 'en' }"),
];

#[test]
fn constructors_keep_the_prototype_new_target_gave_while_a_getter_collects() {
    let rounds = if cfg!(feature = "gc_zeal") {
        10
    } else {
        100_000
    };
    let collect = &format!("for (let i = 0; i < {rounds}; i++) ({{}});");
    for (ctor, tag, options) in CONSTRUCTORS {
        let options = options.replace('$', collect);
        let source = format!(
            "(() => {{
                const options = {{ {options} }};
                const target = (function () {{}}).bind(null);
                Object.defineProperty(target, 'prototype', {{ get() {{ return {{ tag: 'nt' }}; }} }});
                const instance = Reflect.construct({ctor}, [{tag}, options], target);
                const proto = Object.getPrototypeOf(instance);
                return proto === null ? 'null' : String(proto.tag);
            }})()"
        );
        assert_eq!(eval_fresh(&source).expect(&source), "nt", "{ctor}");
    }
}
