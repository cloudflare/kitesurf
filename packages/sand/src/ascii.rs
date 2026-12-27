// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared non-inlined ASCII case comparison helpers.

#![forbid(unsafe_code)]

/// Case-insensitive ASCII equality without inlining the byte loop.
#[inline(never)]
pub(crate) fn eq_ci(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// True when `s` matches any item in `list`, ignoring ASCII case.
#[inline(never)]
pub(crate) fn eq_ci_any(s: &str, list: &[&str]) -> bool {
    list.iter().any(|&item| s.eq_ignore_ascii_case(item))
}
