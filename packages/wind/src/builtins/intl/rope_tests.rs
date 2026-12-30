// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A rope that cannot be flattened reports a `RangeError` instead of reading as empty text.

use crate::DefaultHost;
use crate::error::ErrorKind;
use crate::realm::Realm;
use crate::value::Value;

/// Publishes a rope of `leaf` repeated `doublings` times under `name`, then lowers the string
/// limit below its length so it can no longer be flattened.
fn publish_unflattenable(realm: &mut Realm, name: &str, leaf: &[u8], doublings: usize, limit: u32) {
    let mut host = DefaultHost;
    let mut id = realm.vm.heap.strings.intern_latin1(leaf);
    for _ in 0..doublings {
        id = realm.vm.heap.strings.try_rope(id, id).expect("rope grows");
    }
    realm.vm.heap.strings.set_max_string_units(limit);
    let value = Value::from_string(id);
    let globals = realm.vm.global_object.expect("global");
    let atom = realm.vm.atoms.intern(name);
    let target = Value::from_object(globals);
    crate::vm::set_property(&mut realm.vm, &mut host, target, atom, value, false)
        .expect("publish rope");
}

fn assert_range_error(realm: &mut Realm, source: &str) {
    let mut host = DefaultHost;
    let error = realm.eval_value(source, &mut host).expect_err(source);
    assert_eq!(error.kind, ErrorKind::RangeError, "{source}");
    assert_eq!(error.message, "Invalid string length", "{source}");
}

#[test]
fn locale_case_reports_a_rope_that_cannot_be_flattened() {
    let mut realm = Realm::new().expect("realm");
    publish_unflattenable(&mut realm, "huge", b"ab", 3, 8);
    assert_range_error(&mut realm, "huge.toLocaleLowerCase()");
}

#[test]
fn list_format_reports_an_array_element_that_cannot_be_flattened() {
    let mut realm = Realm::new().expect("realm");
    publish_unflattenable(&mut realm, "huge", "\u{e9}".as_bytes(), 3, 8);
    assert_range_error(&mut realm, "new Intl.ListFormat('en').format([huge])");
}

#[test]
fn date_parse_reports_a_rope_that_cannot_be_flattened() {
    let mut realm = Realm::new().expect("realm");
    publish_unflattenable(&mut realm, "huge", "\u{e9}".as_bytes(), 3, 8);
    assert_range_error(&mut realm, "Date.parse(huge)");
}
