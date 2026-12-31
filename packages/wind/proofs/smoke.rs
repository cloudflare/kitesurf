// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#[kani::proof]
fn smoke_holds() {
    let x: u8 = kani::any();
    kani::assume(x < 100);
    assert!(u16::from(x) < 100);
}

#[kani::proof]
fn smoke_fails() {
    let x: u8 = kani::any();
    kani::assume(x <= 100);
    assert!(u16::from(x) < 100);
}

#[allow(dead_code)]
fn main() {}
