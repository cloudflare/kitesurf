// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::borrow::Cow;
use alloc::vec;

use super::super::view::{alloc_buffer_parts, alloc_immutable_buffer_parts, alloc_view, buffer_mut};
use super::*;
use crate::DefaultHost;
use crate::heap::data::LAZY_BUFFER_MIN;
use crate::realm::Realm;

#[test]
fn write_view_bytes_writes_views_and_array_buffers() {
    let mut realm = Realm::new().expect("realm");
    let vm = &mut realm.vm;
    let buf = alloc_buffer_parts(vm, vec![0u8; 16], 16, false, false, false, None);
    vm.heap.roots.push(Value::from_object(buf));
    let view = alloc_view(vm, buf, 2, 4, Kind::Uint16.code(), None);
    vm.heap.roots.push(Value::from_object(view));
    let src = [1u8, 2, 3, 4];
    assert!(write_view_bytes(vm, Value::from_object(view), 2, &src));
    assert_eq!(&buffer_bytes(vm, buf).expect("bytes")[4..8], &src[..]);
    assert!(!write_view_bytes(vm, Value::from_object(view), 5, &src));
    let dv = alloc_view(vm, buf, 4, 8, VIEW_KIND, None);
    vm.heap.roots.push(Value::from_object(dv));
    assert!(write_view_bytes(vm, Value::from_object(dv), 2, &src));
    assert_eq!(&buffer_bytes(vm, buf).expect("bytes")[6..10], &src[..]);
    assert!(write_view_bytes(vm, Value::from_object(buf), 12, &src));
    assert_eq!(&buffer_bytes(vm, buf).expect("bytes")[12..16], &src[..]);
    assert!(!write_view_bytes(vm, Value::from_object(buf), 13, &src));
    assert!(!write_view_bytes(vm, Value::NULL, 0, &src));
    let expected = buffer_bytes(vm, buf).expect("bytes");
    assert!(
        matches!(buffer_slice(vm, buf, 0..16), Some(Cow::Borrowed(slice)) if slice == expected.as_slice())
    );
}

#[test]
fn write_view_bytes_rejects_immutable_and_detached_buffers() {
    let mut realm = Realm::new().expect("realm");
    let vm = &mut realm.vm;
    let fixed = alloc_immutable_buffer_parts(vm, vec![0u8; 8], 8, None);
    vm.heap.roots.push(Value::from_object(fixed));
    assert!(!write_view_bytes(vm, Value::from_object(fixed), 0, &[1, 2]));
    assert_eq!(buffer_bytes(vm, fixed).expect("fixed bytes"), vec![0u8; 8]);
    assert!(matches!(
        buffer_slice(vm, fixed, 0..8),
        Some(Cow::Borrowed(_))
    ));
    let buf = alloc_buffer_parts(vm, vec![0u8; 8], 8, false, false, false, None);
    vm.heap.roots.push(Value::from_object(buf));
    let view = alloc_view(vm, buf, 0, 8, Kind::Uint8.code(), None);
    vm.heap.roots.push(Value::from_object(view));
    if let Ok(mut data) = buffer_mut(vm, buf) {
        data.detach();
    }
    assert!(!write_view_bytes(vm, Value::from_object(view), 0, &[1, 2]));
    assert!(!write_view_bytes(vm, Value::from_object(buf), 0, &[1, 2]));
    assert!(buffer_slice(vm, buf, 0..8).is_none());
    assert!(buffer_slice(vm, buf, 0..0).is_none());
    let host_buf = alloc_buffer_parts(vm, vec![0u8; 8], 8, false, false, false, None);
    vm.heap.roots.push(Value::from_object(host_buf));
    externalize_buffer(vm, host_buf, HostHandle::new(1), 8);
    assert!(!write_view_bytes(
        vm,
        Value::from_object(host_buf),
        0,
        &[1, 2]
    ));
    assert!(buffer_slice(vm, host_buf, 0..8).is_none());
    assert!(buffer_slice(vm, host_buf, 0..0).is_none());
    let live = alloc_buffer_parts(vm, vec![0u8; 8], 8, false, false, false, None);
    vm.heap.roots.push(Value::from_object(live));
    assert!(buffer_slice(vm, live, core::ops::Range { start: 5, end: 3 }).is_none());
    assert!(buffer_slice(vm, live, 0..9).is_none());
}

#[test]
fn write_view_bytes_and_buffer_slice_handle_reserved_buffers() {
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    let len = 2 * LAZY_BUFFER_MIN;
    realm
        .eval_value("var v = new Uint8Array(524288);", host)
        .expect("setup");
    let view = realm
        .eval_value("v", host)
        .expect("view")
        .as_object()
        .expect("view object");
    let vm = &mut realm.vm;
    let buf = view_parts(vm, view).expect("view parts").buffer;
    assert_eq!(buffer_committed_bytes(vm, buf), Some(&[][..]));
    assert_eq!(buffer_byte_len(vm, buf), len);
    assert!(matches!(
        buffer_slice(vm, buf, len..len),
        Some(Cow::Borrowed(b)) if b.is_empty()
    ));
    assert!(buffer_slice(vm, buf, 0..len + 1).is_none());
    assert!(buffer_slice(vm, buf, len..len + 1).is_none());
    assert!(write_view_bytes(vm, Value::from_object(view), 0, &[0u8; 4]));
    assert_eq!(buffer_committed_bytes(vm, buf).expect("committed").len(), 0);
    assert!(write_view_bytes(
        vm,
        Value::from_object(view),
        4,
        &[1, 2, 3, 4]
    ));
    let committed = buffer_committed_bytes(vm, buf).expect("committed").len();
    assert!(committed > 0 && committed < len);
    assert!(write_view_bytes(
        vm,
        Value::from_object(view),
        committed - 2,
        &[0xAA, 0xBB]
    ));
    assert_eq!(
        buffer_committed_bytes(vm, buf).expect("committed").len(),
        committed
    );
    assert!(matches!(
        buffer_slice(vm, buf, 4..8),
        Some(Cow::Borrowed(b)) if b == [1, 2, 3, 4]
    ));
    assert!(matches!(
        buffer_slice(vm, buf, committed - 2..committed + 4),
        Some(Cow::Owned(ref b)) if b.as_slice() == [0xAA, 0xBB, 0, 0, 0, 0]
    ));
    assert!(matches!(
        buffer_slice(vm, buf, committed + 8..committed + 16),
        Some(Cow::Owned(ref b)) if b.as_slice() == [0u8; 8]
    ));
    assert_eq!(
        buffer_committed_bytes(vm, buf).expect("committed").len(),
        committed
    );
    assert!(buffer_slice(vm, buf, 0..len + 1).is_none());
    assert!(matches!(
        buffer_slice(vm, buf, len..len),
        Some(Cow::Borrowed(b)) if b.is_empty()
    ));
    assert!(write_view_bytes(
        vm,
        Value::from_object(buf),
        len - 4,
        &[9, 8, 7, 6]
    ));
    {
        let slice = match buffer_slice(vm, buf, 0..len) {
            Some(Cow::Borrowed(slice)) => slice,
            _ => panic!("expected borrowed full slice"),
        };
        assert_eq!(slice.len(), len);
        assert_eq!(&slice[4..8], &[1, 2, 3, 4]);
        assert_eq!(&slice[len - 4..], &[9, 8, 7, 6]);
    }
    assert!(!write_view_bytes(
        vm,
        Value::from_object(buf),
        len - 2,
        &[5, 5, 5, 5]
    ));
    {
        let slice = match buffer_slice(vm, buf, 0..len) {
            Some(Cow::Borrowed(slice)) => slice,
            _ => panic!("expected borrowed full slice"),
        };
        assert_eq!(&slice[len - 4..], &[9, 8, 7, 6]);
    }
    assert!(vm.heap.miscounted().is_empty());
}

#[test]
fn write_view_bytes_rejects_shrunk_oob_and_tracking_views() {
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    realm
        .eval_value(
            "var ab = new ArrayBuffer(16, { maxByteLength: 32 });
             var track = new Uint8Array(ab);
             var fixed = new Uint8Array(ab, 0, 16);",
            host,
        )
        .expect("setup");
    let ab = realm
        .eval_value("ab", host)
        .expect("ab")
        .as_object()
        .expect("ab object");
    let track = realm
        .eval_value("track", host)
        .expect("track")
        .as_object()
        .expect("track object");
    let fixed = realm
        .eval_value("fixed", host)
        .expect("fixed")
        .as_object()
        .expect("fixed object");
    let vm = &mut realm.vm;
    assert!(!write_view_bytes(vm, Value::from_object(track), 0, &[1, 2]));
    assert_eq!(&buffer_bytes(vm, ab).expect("bytes")[..2], &[0, 0]);
    assert!(write_view_bytes(vm, Value::from_object(fixed), 0, &[1, 2]));
    assert_eq!(&buffer_bytes(vm, ab).expect("bytes")[..2], &[1, 2]);
    realm.eval_value("ab.resize(8)", host).expect("resize");
    let vm = &mut realm.vm;
    assert!(!write_view_bytes(vm, Value::from_object(fixed), 0, &[3, 4]));
    assert_eq!(&buffer_bytes(vm, ab).expect("bytes")[..2], &[1, 2]);
}
