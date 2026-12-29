// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::cell::RefCell;
use std::collections::HashMap;
use alloc::{format, vec};
use alloc::borrow::ToOwned;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::*;
use crate::error::ErrorKind;
use crate::host::BufferViewSpec;
use crate::realm::Realm;
use crate::value::Value;

type HostCall = (Option<BufferViewSpec>, String, Vec<Value>);

struct FakeHost {
    buffers: RefCell<HashMap<u32, Vec<u8>>>,
    detached: RefCell<HashMap<u32, bool>>,
    view_lens: RefCell<HashMap<u32, Option<(u32, u32)>>>,
    swept: RefCell<Vec<HostHandle>>,
    reads: RefCell<u32>,
    writes: RefCell<u32>,
    ops: RefCell<Vec<HostCall>>,
}

impl FakeHost {
    fn new() -> Self {
        Self {
            buffers: RefCell::new(HashMap::new()),
            detached: RefCell::new(HashMap::new()),
            view_lens: RefCell::new(HashMap::new()),
            swept: RefCell::new(Vec::new()),
            reads: RefCell::new(0),
            writes: RefCell::new(0),
            ops: RefCell::new(Vec::new()),
        }
    }

    fn set_bytes(&self, raw: u32, bytes: Vec<u8>) {
        self.buffers.borrow_mut().insert(raw, bytes);
    }

    fn set_len(&self, raw: u32, len: u32, detached: bool) {
        let mut buffers = self.buffers.borrow_mut();
        buffers.entry(raw).or_default().resize(len as usize, 0);
        self.detached.borrow_mut().insert(raw, detached);
    }

    fn set_view_len(&self, raw: u32, value: Option<(u32, u32)>) {
        self.view_lens.borrow_mut().insert(raw, value);
    }
}

impl HostHooks<Vm> for FakeHost {
    fn host_buffer_len(&mut self, _vm: &mut Vm, h: HostHandle) -> Option<(u32, bool)> {
        let raw = h.raw();
        let detached = self.detached.borrow().get(&raw).copied().unwrap_or(false);
        let len = self
            .buffers
            .borrow()
            .get(&raw)
            .map_or(0, |bytes| bytes.len()) as u32;
        Some((len, detached))
    }

    fn host_view_len(
        &mut self,
        _vm: &mut Vm,
        h: HostHandle,
        _is_data_view: bool,
    ) -> Option<(u32, u32)> {
        self.view_lens.borrow().get(&h.raw()).copied().flatten()
    }

    fn host_buffer_read(
        &mut self,
        _vm: &mut Vm,
        h: HostHandle,
        offset: u32,
        out: &mut [u8],
    ) -> bool {
        *self.reads.borrow_mut() += 1;
        let buffers = self.buffers.borrow();
        let Some(bytes) = buffers.get(&h.raw()) else {
            return false;
        };
        let start = offset as usize;
        let Some(slice) = bytes.get(start..start + out.len()) else {
            return false;
        };
        out.copy_from_slice(slice);
        true
    }

    fn host_buffer_write(&mut self, _vm: &mut Vm, h: HostHandle, offset: u32, src: &[u8]) -> bool {
        *self.writes.borrow_mut() += 1;
        let mut buffers = self.buffers.borrow_mut();
        let Some(bytes) = buffers.get_mut(&h.raw()) else {
            return false;
        };
        let start = offset as usize;
        let Some(dst) = bytes.get_mut(start..start + src.len()) else {
            return false;
        };
        dst.copy_from_slice(src);
        true
    }

    fn host_buffer_op(
        &mut self,
        _vm: &mut Vm,
        h: HostHandle,
        view: Option<BufferViewSpec>,
        method: &str,
        args: &[Value],
    ) -> Option<Result<Value, crate::error::JsError>> {
        self.ops
            .borrow_mut()
            .push((view, method.to_owned(), args.to_vec()));
        match method {
            "resize" => {
                let len = args.first().and_then(|value| value.as_f64()).unwrap_or(0.0) as u32;
                self.set_len(h.raw(), len, false);
            }
            "transfer" | "transferToFixedLength" => {
                self.set_len(h.raw(), 0, true);
            }
            _ => {}
        }
        Some(Ok(Value::from_i32(42)))
    }

    fn on_external_object_swept(&mut self, h: HostHandle) {
        self.swept.borrow_mut().push(h);
    }
}

/// Keeps an object alive for the rest of the test, also when each allocation collects first.
fn keep(vm: &mut Vm, id: ObjectId) -> ObjectId {
    vm.heap.roots.push(Value::from_object(id));
    id
}

fn header_flag(vm: &Vm, id: ObjectId, flag: u16) -> bool {
    vm.heap.header(id).flags & flag != 0
}

#[test]
fn external_buffer_syncs_length_detach_and_view_bounds() {
    let mut vm = Vm::new();
    let mut host = FakeHost::new();
    host.set_bytes(1, vec![1, 2, 3, 4, 5, 6, 7, 8]);
    let buf = alloc_external_buffer(&mut vm, HostHandle::new(1), 8, 8, false, false, false, None);
    keep(&mut vm, buf);
    assert_eq!(buffer_byte_len(&vm, buf), 8);
    let view = super::super::view::alloc_view(&mut vm, buf, 0, 8, Kind::Uint8.code(), None);
    keep(&mut vm, view);
    assert_eq!(view_parts(&vm, view).map(|parts| parts.length), Some(8));
    host.set_len(1, 0, true);
    sync_external_buffer(&mut vm, &mut host, buf);
    assert!(buffer_ref(&vm, buf).is_ok_and(|data| data.is_detached()));
    let parts = view_parts(&vm, view).expect("view parts");
    assert_eq!(parts.length, 0);
    assert_eq!(parts.kind, Kind::Uint8.code());
    assert_eq!(parts.buffer, buf);
}

#[test]
fn externalize_buffer_clears_bytes_and_keeps_length_and_views() {
    let mut vm = Vm::new();
    let buf = super::super::view::alloc_buffer(
        &mut vm,
        &mut crate::DefaultHost,
        4,
        4,
        false,
        false,
        false,
        None,
    )
    .expect("buffer");
    keep(&mut vm, buf);
    let view = super::super::view::alloc_view(&mut vm, buf, 0, 4, Kind::Uint8.code(), None);
    keep(&mut vm, view);
    assert_eq!(buffer_bytes(&vm, buf), Some(vec![0, 0, 0, 0]));
    externalize_buffer(&mut vm, buf, HostHandle::new(7), 4);
    assert_eq!(buffer_byte_len(&vm, buf), 4);
    assert_eq!(buffer_bytes(&vm, buf), None);
    assert_eq!(external_buffer_handle(&vm, buf), Some(HostHandle::new(7)));
    let payload = vm.heap.header(buf).payload as u32;
    let ext = vm.heap.external.buffer(payload).expect("external");
    assert_eq!(ext.views, [view].into_iter().collect());
    let info = buffer_info(&vm, buf).expect("buffer info");
    assert_eq!(info.len, 4);
    assert_eq!(info.external, Some(HostHandle::new(7)));
}

#[test]
fn alloc_external_data_view_has_data_view_kind() {
    let mut vm = Vm::new();
    let buf = alloc_external_buffer(&mut vm, HostHandle::new(2), 8, 8, false, false, false, None);
    keep(&mut vm, buf);
    let view = alloc_external_data_view(&mut vm, buf, 0, 8, None, HostHandle::new(3));
    keep(&mut vm, view);
    assert_eq!(vm.heap.kind_of(view), ObjectKind::TypedArray);
    let parts = view_parts(&vm, view).expect("parts");
    assert_eq!(parts.kind, u8::MAX);
    assert_eq!(parts.length, 8);
    assert_eq!(parts.buffer, buf);
    assert_eq!(external_view_handle(&vm, view), Some(HostHandle::new(3)));
}

#[test]
fn sweeping_external_buffer_notifies_host_once() {
    let mut vm = Vm::new();
    let mut host = FakeHost::new();
    let roots = vm.enter_roots();
    let _buf = alloc_external_buffer(&mut vm, HostHandle::new(9), 8, 8, false, false, false, None);
    keep(&mut vm, _buf);
    vm.exit_roots(roots);
    vm.collect_garbage(&mut host);
    assert_eq!(*host.swept.borrow(), vec![HostHandle::new(9)]);
    vm.collect_garbage(&mut host);
    assert_eq!(*host.swept.borrow(), vec![HostHandle::new(9)]);
}

#[test]
fn swept_view_leaves_buffer_views_list() {
    let mut vm = Vm::new();
    let mut host = FakeHost::new();
    let roots = vm.enter_roots();
    let buf = alloc_external_buffer(&mut vm, HostHandle::new(1), 8, 8, false, false, false, None);
    keep(&mut vm, buf);
    let view = alloc_external_typed_array(
        &mut vm,
        buf,
        Kind::Uint8.code(),
        0,
        8,
        None,
        HostHandle::new(2),
        false,
    );
    keep(&mut vm, view);
    let wind_view = super::super::view::alloc_view(&mut vm, buf, 0, 4, Kind::Uint8.code(), None);
    keep(&mut vm, wind_view);
    let payload = vm.heap.header(buf).payload as u32;
    let views = vm.heap.external.buffer(payload).unwrap().views.clone();
    assert_eq!(views, [view, wind_view].into_iter().collect());
    vm.exit_roots(roots);
    keep(&mut vm, buf);
    vm.collect_garbage(&mut host);
    assert!(vm.heap.is_live(buf));
    assert!(!vm.heap.is_live(view));
    assert!(!vm.heap.is_live(wind_view));
    assert!(vm.heap.external.buffer(payload).unwrap().views.is_empty());
    assert_eq!(*host.swept.borrow(), vec![HostHandle::new(2)]);
}

#[test]
fn a_young_collection_lets_go_of_dead_views_and_buffers() {
    let mut vm = Vm::new();
    let mut host = FakeHost::new();
    let buffer = |vm: &mut Vm, handle| {
        let handle = HostHandle::new(handle);
        let id = alloc_external_buffer(vm, handle, 8, 8, false, false, false, None);
        keep(vm, id);
        id
    };
    let old = buffer(&mut vm, 1);
    vm.collect_garbage(&mut host);
    let payload = vm.heap.header(old).payload as u32;
    let roots = vm.enter_roots();
    let handle = HostHandle::new(2);
    let kind = Kind::Uint8.code();
    let view = alloc_external_typed_array(&mut vm, old, kind, 0, 8, None, handle, false);
    let views = |vm: &Vm| vm.heap.external.buffer(payload).map(|b| b.views.len());
    assert_eq!(views(&vm), Some(1));
    vm.exit_roots(roots);
    vm.collect_young(&mut host);
    assert!(vm.heap.is_live(old) && !vm.heap.is_live(view));
    assert_eq!(views(&vm), Some(0));
    assert_eq!(*host.swept.borrow(), [HostHandle::new(2)]);
    let held = vm.heap.external.bytes();
    let roots = vm.enter_roots();
    buffer(&mut vm, 3);
    assert!(vm.heap.external.bytes() > held);
    vm.exit_roots(roots);
    vm.collect_young(&mut host);
    assert_eq!(*host.swept.borrow(), [2, 3].map(HostHandle::new));
    assert_eq!(vm.heap.external.bytes(), held);
}

#[test]
fn sync_external_views_sets_oob_and_skips_buffer_view_sync() {
    let mut vm = Vm::new();
    let mut host = FakeHost::new();
    let buf = alloc_external_buffer(&mut vm, HostHandle::new(1), 8, 8, false, false, false, None);
    keep(&mut vm, buf);
    let fixed = alloc_external_typed_array(
        &mut vm,
        buf,
        Kind::Uint8.code(),
        4,
        1,
        None,
        HostHandle::new(10),
        false,
    );
    keep(&mut vm, fixed);
    let tracked = alloc_external_typed_array(
        &mut vm,
        buf,
        Kind::Uint8.code(),
        4,
        1,
        None,
        HostHandle::new(11),
        true,
    );
    keep(&mut vm, tracked);
    host.set_bytes(1, vec![0; 8]);
    host.set_view_len(10, Some((8, 0)));
    host.set_view_len(11, Some((4, 4)));
    sync_buffer_views(&mut vm, buf);
    assert_eq!(view_parts(&vm, fixed).map(|p| p.length), Some(1));
    assert_eq!(view_parts(&vm, tracked).map(|p| p.length), Some(1));
    sync_external_views(&mut vm, &mut host, buf);
    assert_eq!(view_parts(&vm, fixed).map(|p| p.length), Some(8));
    assert_eq!(view_parts(&vm, tracked).map(|p| p.length), Some(4));
    host.set_view_len(10, Some((0, 0)));
    host.set_view_len(11, Some((0, 4)));
    host.set_len(1, 4, false);
    sync_external_buffer(&mut vm, &mut host, buf);
    assert_eq!(view_parts(&vm, fixed).map(|p| p.length), Some(0));
    assert!(header_flag(&vm, fixed, VIEW_OOB));
    assert_eq!(view_parts(&vm, tracked).map(|p| p.length), Some(0));
    assert!(!header_flag(&vm, tracked, VIEW_OOB));
}

#[test]
fn replaced_global_constructor_keeps_intrinsic_prototype() {
    let mut realm = Realm::new().expect("realm");
    let mut host = FakeHost::new();
    realm
        .eval_value("globalThis.Uint8Array = function Fake() {}", &mut host)
        .expect("replace global");
    let original = realm.vm.intrinsics.typed_array_protos[Kind::Uint8.code() as usize]
        .expect("uint8 intrinsic");
    let host_proto =
        typed_array_proto_for_kind(&mut realm.vm, &mut host, Kind::Uint8).expect("proto");
    assert_eq!(host_proto, original);
    let ab_proto = realm.vm.intrinsics.array_buffer_proto.expect("ab proto");
    let buf = alloc_external_buffer(
        &mut realm.vm,
        HostHandle::new(1),
        8,
        8,
        false,
        false,
        false,
        Some(ab_proto),
    );
    keep(&mut realm.vm, buf);
    let view = alloc_external_typed_array(
        &mut realm.vm,
        buf,
        Kind::Uint8.code(),
        0,
        8,
        Some(host_proto),
        HostHandle::new(2),
        false,
    );
    keep(&mut realm.vm, view);
    assert_eq!(realm.vm.heap.header(view).proto, Some(original));
    let shared = shared_array_buffer_proto(&mut realm.vm, &mut host);
    assert_eq!(shared, realm.vm.intrinsics.shared_array_buffer_proto);
    assert!(shared.is_some());
}

#[test]
fn external_accounting_counts_hosted_bytes_once() {
    let mut vm = Vm::new();
    let mut host = FakeHost::new();
    let roots = vm.enter_roots();
    host.set_bytes(1, vec![0; 64]);
    let baseline = vm.heap.live_bytes();
    let buf = alloc_external_buffer(
        &mut vm,
        HostHandle::new(1),
        64,
        64,
        false,
        false,
        false,
        None,
    );
    keep(&mut vm, buf);
    let payload = vm.heap.header(buf).payload as u32;
    assert_eq!(
        vm.heap.array_buffers.get_raw(payload).map(|d| d.owned()),
        Some(None)
    );
    let after_buffer = vm.heap.live_bytes();
    let slot = size_of::<Option<crate::heap::ArrayBufferData>>();
    assert_eq!(after_buffer, baseline + 32 + 32 + 64 + slot);
    let view = alloc_external_typed_array(
        &mut vm,
        buf,
        Kind::Uint8.code(),
        0,
        64,
        None,
        HostHandle::new(2),
        false,
    );
    keep(&mut vm, view);
    let _ = view;
    let slot = size_of::<Option<crate::heap::TypedArrayData>>();
    assert_eq!(vm.heap.live_bytes(), after_buffer + 32 + 32 + slot);
    vm.exit_roots(roots);
    vm.collect_garbage(&mut host);
    assert_eq!(vm.heap.live_bytes(), baseline);
    assert_eq!(vm.heap.external.bytes(), 0);
}

fn eval_text(realm: &mut Realm, host: &mut FakeHost, src: &str) -> String {
    let value = realm
        .eval_value(src, host)
        .unwrap_or_else(|error| panic!("{src}: {error}"));
    if let Some(int) = value.as_i32() {
        return int.to_string();
    }
    if value.is_f64() {
        return crate::builtins::number_ops::number_to_string(value.as_f64_unchecked(), 10);
    }
    let text = crate::vm::ops::to_string_value_with_host(&mut realm.vm, host, value)
        .unwrap_or_else(|error| panic!("{src}: {error}"));
    let Some(id) = text.as_string() else {
        return String::new();
    };
    realm.vm.heap.strings.to_rust_string_lossy(id)
}

fn bind_global(realm: &mut Realm, name: &str, value: Value) {
    let atom = realm.vm.intern(name);
    realm.vm.declare_global(atom, value, true);
}

#[test]
fn external_typed_array_and_data_view_read_write() {
    let mut realm = Realm::new().expect("realm");
    let mut host = FakeHost::new();
    host.set_bytes(1, vec![1, 0, 0, 0, 2, 0, 0, 0]);
    let ab_proto = realm.vm.intrinsics.array_buffer_proto.expect("ab proto");
    let u32_proto =
        typed_array_proto_for_kind(&mut realm.vm, &mut host, Kind::Uint32).expect("uint32 proto");
    let buf = alloc_external_buffer(
        &mut realm.vm,
        HostHandle::new(1),
        8,
        8,
        false,
        false,
        false,
        Some(ab_proto),
    );
    keep(&mut realm.vm, buf);
    let view = alloc_external_typed_array(
        &mut realm.vm,
        buf,
        Kind::Uint32.code(),
        0,
        2,
        Some(u32_proto),
        HostHandle::new(20),
        false,
    );
    keep(&mut realm.vm, view);
    bind_global(&mut realm, "ext", Value::from_object(view));
    assert_eq!(eval_text(&mut realm, &mut host, "ext[0]"), "1");
    assert_eq!(eval_text(&mut realm, &mut host, "ext[1]"), "2");
    assert_eq!(eval_text(&mut realm, &mut host, "ext[2]"), "undefined");
    assert_eq!(eval_text(&mut realm, &mut host, "ext[1] = 9; ext[1]"), "9");
    assert_eq!(host.buffers.borrow()[&1], vec![1, 0, 0, 0, 9, 0, 0, 0]);
    assert!(*host.reads.borrow() >= 3);
    assert!(*host.writes.borrow() >= 1);
    host.set_bytes(2, vec![0, 0, 2, 0, 0, 0, 0, 0]);
    let dv_proto = realm.vm.intrinsics.data_view_proto.expect("dv proto");
    let dv_buf = alloc_external_buffer(
        &mut realm.vm,
        HostHandle::new(2),
        8,
        8,
        false,
        false,
        false,
        Some(ab_proto),
    );
    keep(&mut realm.vm, dv_buf);
    let dv = alloc_external_data_view(
        &mut realm.vm,
        dv_buf,
        0,
        8,
        Some(dv_proto),
        HostHandle::new(30),
    );
    keep(&mut realm.vm, dv);
    bind_global(&mut realm, "dv", Value::from_object(dv));
    assert_eq!(
        eval_text(&mut realm, &mut host, "dv.getUint16(2, true)"),
        "2"
    );
    assert_eq!(
        eval_text(
            &mut realm,
            &mut host,
            "dv.setUint16(2, 513, true); dv.getUint16(2, true)"
        ),
        "513"
    );
    assert_eq!(host.buffers.borrow()[&2][2..4], [1, 2]);
}

#[test]
fn external_array_queries_use_current_host_length() {
    let mut realm = Realm::new().expect("realm");
    let mut host = FakeHost::new();
    host.set_bytes(4, vec![1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 4, 0, 0, 0]);
    let ab_proto = realm.vm.intrinsics.array_buffer_proto.expect("ab proto");
    let u32_proto =
        typed_array_proto_for_kind(&mut realm.vm, &mut host, Kind::Uint32).expect("uint32 proto");
    let buf = alloc_external_buffer(
        &mut realm.vm,
        HostHandle::new(4),
        16,
        16,
        false,
        false,
        false,
        Some(ab_proto),
    );
    keep(&mut realm.vm, buf);
    let view = super::super::view::alloc_view_tracked(
        &mut realm.vm,
        buf,
        0,
        4,
        Kind::Uint32.code(),
        Some(u32_proto),
    );
    bind_global(&mut realm, "ext4", Value::from_object(view));
    host.set_len(4, 8, false);
    let src = "[Object.keys(ext4).join(','), 0 in ext4, 2 in ext4, delete ext4[0], \
               delete ext4[2], Object.getOwnPropertyDescriptor(ext4,'1').value, \
               Object.getOwnPropertyDescriptor(ext4,'2') === undefined].join('|')";
    assert_eq!(
        eval_text(&mut realm, &mut host, src),
        "0,1|true|false|false|true|2|true"
    );
}

#[test]
fn external_receiver_method_goes_to_host_with_spec_and_args() {
    let mut realm = Realm::new().expect("realm");
    let mut host = FakeHost::new();
    host.set_bytes(8, vec![0; 4]);
    let ab_proto = realm.vm.intrinsics.array_buffer_proto.expect("ab proto");
    let u8_proto =
        typed_array_proto_for_kind(&mut realm.vm, &mut host, Kind::Uint8).expect("uint8 proto");
    let buf = alloc_external_buffer(
        &mut realm.vm,
        HostHandle::new(8),
        4,
        4,
        false,
        false,
        false,
        Some(ab_proto),
    );
    keep(&mut realm.vm, buf);
    let view = alloc_external_typed_array(
        &mut realm.vm,
        buf,
        Kind::Uint8.code(),
        0,
        4,
        Some(u8_proto),
        HostHandle::new(50),
        false,
    );
    keep(&mut realm.vm, view);
    bind_global(&mut realm, "ext", Value::from_object(view));
    assert_eq!(eval_text(&mut realm, &mut host, "ext.fill(7,8,10)"), "42");
    let ops = host.ops.borrow();
    assert_eq!(ops.len(), 1);
    let (spec, method, args) = &ops[0];
    assert_eq!(method, "fill");
    let spec = spec.expect("view spec");
    assert_eq!(spec.kind, Kind::Uint8.code());
    assert_eq!(spec.byte_offset, 0);
    assert_eq!(spec.length, 4);
    assert_eq!(spec.wind_id, view.raw());
    assert!(!spec.tracking);
    assert_eq!(args.len(), 3);
    assert_eq!(args[0].as_f64(), Some(7.0));
    assert_eq!(args[1].as_f64(), Some(8.0));
    assert_eq!(args[2].as_f64(), Some(10.0));
}

#[test]
fn internal_receiver_methods_make_no_host_call() {
    let mut realm = Realm::new().expect("realm");
    let mut host = FakeHost::new();
    let names = [
        "at",
        "set",
        "subarray",
        "slice",
        "fill",
        "copyWithin",
        "reverse",
        "sort",
        "indexOf",
        "lastIndexOf",
        "includes",
        "join",
        "toLocaleString",
        "map",
        "filter",
        "reduce",
        "reduceRight",
        "forEach",
        "every",
        "some",
        "find",
        "findIndex",
        "findLast",
        "findLastIndex",
        "toReversed",
        "toSorted",
        "with",
        "keys",
        "values",
        "entries",
    ];
    let calls = names
        .iter()
        .map(|name| format!("try{{a['{name}']()}}catch(e){{}}"))
        .collect::<Vec<_>>()
        .join(";");
    let src = format!("var a = new Uint8Array(4);{calls};1");
    assert_eq!(eval_text(&mut realm, &mut host, &src), "1");
    assert!(host.ops.borrow().is_empty());
}

#[test]
fn external_buffer_constructor_uses_current_host_length() {
    let mut realm = Realm::new().expect("realm");
    let mut host = FakeHost::new();
    host.set_bytes(5, vec![0; 16]);
    let ab_proto = realm.vm.intrinsics.array_buffer_proto.expect("ab proto");
    let buf = alloc_external_buffer(
        &mut realm.vm,
        HostHandle::new(5),
        16,
        16,
        false,
        false,
        false,
        Some(ab_proto),
    );
    keep(&mut realm.vm, buf);
    bind_global(&mut realm, "extBuf", Value::from_object(buf));
    assert_eq!(
        eval_text(&mut realm, &mut host, "new Uint32Array(extBuf).length"),
        "4"
    );
    host.set_len(5, 8, false);
    assert_eq!(
        eval_text(&mut realm, &mut host, "new Uint32Array(extBuf).length"),
        "2"
    );
    assert_eq!(
        eval_text(&mut realm, &mut host, "new Uint32Array(extBuf,4,1).length"),
        "1"
    );
    let error = realm
        .eval_value("new Uint32Array(extBuf, 12)", &mut host)
        .expect_err("bad offset");
    assert_eq!(error.kind, ErrorKind::RangeError);
    let error = realm
        .eval_value("new Uint32Array(extBuf, 0, 3)", &mut host)
        .expect_err("bad length");
    assert_eq!(error.kind, ErrorKind::RangeError);
}

#[test]
fn external_resize_and_transfer_update_view_length() {
    let mut realm = Realm::new().expect("realm");
    let mut host = FakeHost::new();
    host.set_bytes(6, vec![0; 8]);
    let ab_proto = realm.vm.intrinsics.array_buffer_proto.expect("ab proto");
    let u8_proto =
        typed_array_proto_for_kind(&mut realm.vm, &mut host, Kind::Uint8).expect("uint8 proto");
    let resizable = alloc_external_buffer(
        &mut realm.vm,
        HostHandle::new(6),
        8,
        16,
        true,
        false,
        false,
        Some(ab_proto),
    );
    keep(&mut realm.vm, resizable);
    let view = super::super::view::alloc_view_tracked(
        &mut realm.vm,
        resizable,
        0,
        8,
        Kind::Uint8.code(),
        Some(u8_proto),
    );
    bind_global(&mut realm, "extBufR", Value::from_object(resizable));
    bind_global(&mut realm, "v", Value::from_object(view));
    assert_eq!(
        eval_text(&mut realm, &mut host, "extBufR.resize(12); v.length"),
        "12"
    );
    host.set_bytes(7, vec![0; 8]);
    let transferable = alloc_external_buffer(
        &mut realm.vm,
        HostHandle::new(7),
        8,
        8,
        false,
        false,
        false,
        Some(ab_proto),
    );
    keep(&mut realm.vm, transferable);
    let fixed = super::super::view::alloc_view(
        &mut realm.vm,
        transferable,
        0,
        8,
        Kind::Uint8.code(),
        Some(u8_proto),
    );
    keep(&mut realm.vm, fixed);
    bind_global(&mut realm, "extBufT", Value::from_object(transferable));
    bind_global(&mut realm, "vt", Value::from_object(fixed));
    assert_eq!(
        eval_text(
            &mut realm,
            &mut host,
            "extBufT.transfer(); [extBufT.detached, vt.length].join(',')"
        ),
        "true,0"
    );
}

#[test]
fn atomics_on_external_shared_buffer() {
    let mut realm = Realm::new().expect("realm");
    let mut host = FakeHost::new();
    let mut bytes = vec![0; 16];
    bytes[..4].copy_from_slice(&5u32.to_le_bytes());
    host.set_bytes(9, bytes);
    let sab_proto =
        shared_array_buffer_proto(&mut realm.vm, &mut host).expect("shared array buffer proto");
    let u32_proto =
        typed_array_proto_for_kind(&mut realm.vm, &mut host, Kind::Uint32).expect("uint32 proto");
    let buf = alloc_external_buffer(
        &mut realm.vm,
        HostHandle::new(9),
        16,
        16,
        false,
        true,
        false,
        Some(sab_proto),
    );
    keep(&mut realm.vm, buf);
    let view = alloc_external_typed_array(
        &mut realm.vm,
        buf,
        Kind::Uint32.code(),
        0,
        4,
        Some(u32_proto),
        HostHandle::new(60),
        false,
    );
    keep(&mut realm.vm, view);
    bind_global(&mut realm, "w", Value::from_object(view));
    let src = "[Atomics.load(w,0), Atomics.store(w,1,42), Atomics.add(w,1,8), \
               Atomics.compareExchange(w,1,50,99), Atomics.load(w,1)].join(',')";
    assert_eq!(eval_text(&mut realm, &mut host, src), "5,42,42,50,99");
    assert_eq!(host.buffers.borrow()[&9][4..8], 99u32.to_le_bytes());
    assert!(*host.reads.borrow() > 0);
    assert!(*host.writes.borrow() > 0);
    assert!(buffer_info(&realm.vm, buf).is_some_and(|info| info.shared));
}

#[test]
fn atomics_on_internal_buffer_makes_no_host_call() {
    let mut realm = Realm::new().expect("realm");
    let mut host = FakeHost::new();
    let src = "var w = new Int32Array(new ArrayBuffer(16)); \
               [Atomics.store(w,0,7), Atomics.load(w,0), Atomics.add(w,0,3), \
               Atomics.compareExchange(w,0,10,12), Atomics.load(w,0)].join(',')";
    assert_eq!(eval_text(&mut realm, &mut host, src), "7,7,7,10,12");
    assert!(host.ops.borrow().is_empty());
    assert_eq!(*host.reads.borrow(), 0);
    assert_eq!(*host.writes.borrow(), 0);
}

#[test]
fn atomics_index_past_host_length_throws_range_error() {
    let mut realm = Realm::new().expect("realm");
    let mut host = FakeHost::new();
    host.set_bytes(10, vec![0; 16]);
    let sab_proto =
        shared_array_buffer_proto(&mut realm.vm, &mut host).expect("shared array buffer proto");
    let u32_proto =
        typed_array_proto_for_kind(&mut realm.vm, &mut host, Kind::Uint32).expect("uint32 proto");
    let buf = alloc_external_buffer(
        &mut realm.vm,
        HostHandle::new(10),
        16,
        16,
        false,
        true,
        false,
        Some(sab_proto),
    );
    keep(&mut realm.vm, buf);
    let view = super::super::view::alloc_view_tracked(
        &mut realm.vm,
        buf,
        0,
        4,
        Kind::Uint32.code(),
        Some(u32_proto),
    );
    bind_global(&mut realm, "w", Value::from_object(view));
    host.set_len(10, 8, false);
    assert_eq!(eval_text(&mut realm, &mut host, "Atomics.load(w, 1)"), "0");
    let error = realm
        .eval_value("Atomics.load(w, 2)", &mut host)
        .expect_err("index past length");
    assert_eq!(error.kind, ErrorKind::RangeError);
    let error = realm
        .eval_value("Atomics.load(w, 3)", &mut host)
        .expect_err("index past length");
    assert_eq!(error.kind, ErrorKind::RangeError);
}

#[test]
fn internal_out_of_range_reads_and_writes() {
    let read = crate::eval_fresh(
        "var a = new Uint8Array(4); a[2] = 7; \
         [a[0], a[2], a[4] === undefined, a[9] === undefined].join(',')",
    )
    .expect("read");
    assert_eq!(read, "0,7,true,true");
    let write = crate::eval_fresh(
        "var a = new Uint8Array(4); a[4] = 9; \
         [a.length, a[4] === undefined, 4 in a].join(',')",
    )
    .expect("write");
    assert_eq!(write, "4,true,false");
}

// The gc_zeal build frees each buffer before the next one, so the heap never fills up.
#[cfg(not(feature = "gc_zeal"))]
#[test]
fn wrappers_of_large_host_buffers_lead_to_a_collection() {
    let mut vm = Vm::new();
    let mut host = FakeHost::new();
    let roots = vm.enter_roots();
    vm.exit_roots(roots);
    vm.collect_garbage(&mut host);
    let start = vm.heap.gc_threshold();
    let mut made = 0;
    while vm.heap.live_bytes() < vm.heap.gc_threshold() {
        made += 1;
        alloc_external_buffer(
            &mut vm,
            HostHandle::new(made),
            1 << 20,
            0,
            false,
            false,
            false,
            None,
        );
    }
    assert!(made as usize <= (start >> 20) + 1);
    assert_eq!(vm.heap.miscounted(), []);
    vm.collect_garbage(&mut host);
    assert_eq!(host.swept.borrow().len(), made as usize);
    assert_eq!(vm.heap.gc_threshold(), start);
}

/// Binds `ext`, a view of kind `kind` over bytes 2 to 10 of a buffer of the host.
fn bind_external(realm: &mut Realm, host: &mut FakeHost, kind: Kind) {
    host.set_bytes(8, (0..12).collect());
    let ab_proto = realm.vm.intrinsics.array_buffer_proto;
    let proto = typed_array_proto_for_kind(&mut realm.vm, host, kind);
    let handle = HostHandle::new(8);
    let buffer =
        alloc_external_buffer(&mut realm.vm, handle, 12, 12, false, false, false, ab_proto);
    keep(&mut realm.vm, buffer);
    let length = 8 / kind.elem_size();
    let view = HostHandle::new(50);
    let view = alloc_external_typed_array(
        &mut realm.vm,
        buffer,
        kind.code(),
        2,
        length,
        proto,
        view,
        false,
    );
    keep(&mut realm.vm, view);
    bind_global(realm, "ext", Value::from_object(view));
    bind_global(realm, "extBuffer", Value::from_object(buffer));
}

#[cfg(feature = "local-base64-hex")]
#[test]
fn bytes_of_the_host_are_a_source_like_any_other() {
    let rows = [
        (
            Kind::Uint8,
            "var a=new Uint8Array(10);a.set(ext,1);a.join()",
            "0,2,3,4,5,6,7,8,9,0",
        ),
        (
            Kind::Uint8,
            "var a=new Float64Array(8);a.set(ext);a.join()",
            "2,3,4,5,6,7,8,9",
        ),
        (Kind::Uint8, "new Uint8Array(ext).join()", "2,3,4,5,6,7,8,9"),
        (Kind::Uint16, "new Uint8Array(ext).join()", "2,4,6,8"),
        (
            Kind::Uint16,
            "new Uint32Array(ext).join()",
            "770,1284,1798,2312",
        ),
        (
            Kind::BigInt64,
            "var a=new BigInt64Array(1);a.set(ext);String(a[0])",
            "650777868590383874",
        ),
        (
            Kind::BigInt64,
            "try{new Uint8Array(ext)}catch(e){e.name}",
            "TypeError",
        ),
        (
            Kind::Uint8,
            "var a=new Uint8Array(8);try{a.set(ext,1)}catch(e){e.name+a.join('')}",
            "RangeError00000000",
        ),
        (Kind::Uint8, "ext.toBase64()", "AgMEBQYHCAk="),
        (Kind::Uint8, "ext.toHex()", "0203040506070809"),
        (
            Kind::Uint8,
            "var r=ext.setFromHex('ffee');r.written+':'+new Uint8Array(new Uint8Array(extBuffer)).join()",
            "2:0,1,255,238,4,5,6,7,8,9,10,11",
        ),
    ];
    for (kind, source, expected) in rows {
        let mut realm = Realm::new().expect("realm");
        let mut host = FakeHost::new();
        bind_external(&mut realm, &mut host, kind);
        assert_eq!(
            eval_text(&mut realm, &mut host, source),
            expected,
            "{source}"
        );
    }
}

#[test]
fn a_subclass_over_bytes_of_the_host_creates_its_own_results() {
    let rows = [
        ("b.slice(1,3)", "true:3,4"),
        ("b.subarray(1,3)", "true:3,4"),
        ("b.map(x=>x*2)", "true:4,6,8,10,12,14,16,18"),
        ("b.filter(x=>x>7)", "true:8,9"),
    ];
    for (call, expected) in rows {
        let mut realm = Realm::new().expect("realm");
        let mut host = FakeHost::new();
        bind_external(&mut realm, &mut host, Kind::Uint8);
        let source = format!(
            "class B extends Uint8Array {{}} var b=new B(extBuffer,2,8), r={call}; \
             (r instanceof B)+':'+new Uint8Array(r).join()"
        );
        assert_eq!(
            eval_text(&mut realm, &mut host, &source),
            expected,
            "{call}"
        );
        assert!(host.ops.borrow().is_empty(), "{call}");
    }
}
