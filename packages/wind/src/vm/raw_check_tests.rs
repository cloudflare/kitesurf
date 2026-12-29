// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use alloc::vec;
use alloc::string::String;
use alloc::vec::Vec;

use crate::host::{CodeStore, HostHooks};
use crate::realm::Realm;
use crate::value::{ChunkId, ObjectId, Value};
use crate::vm::Vm;
use crate::vm::compare_jumps::{second_word, word_after};
use crate::vm::dispatch_cold::{Pin, Resume, active_chunk_body, fast_read_upval, fast_write_upval};
use crate::vm::frame::CallFrame;
use crate::vm::raw_check;
use crate::vm::slot;
use crate::{DefaultHost, heap};

fn global_object(vm: &mut Vm, name: &str) -> ObjectId {
    let atom = vm.atoms.intern(name);
    vm.global_binding(atom)
        .expect("global binding")
        .value
        .as_object()
        .expect("object")
}

fn closure_list_id(vm: &Vm, closure: ObjectId) -> Option<heap::UpvalListId> {
    let header = vm.heap.header(closure);
    assert_eq!(header.kind, heap::ObjectKind::Closure);
    let raw = header.payload as u32;
    if header.flags & heap::FLAG_INLINE_UPVALS != 0 {
        heap::UpvalListId::from_raw(raw)
    } else {
        vm.heap.closures.get_raw(raw).map(|data| data.upvalues)
    }
}

fn closure_info(vm: &mut Vm, closure: ObjectId) -> (ChunkId, usize, usize, usize, u32) {
    let chunk = crate::vm::upvalue::closure_chunk(vm.heap.header(closure)).expect("chunk");
    let (body_addr, code_addr) = {
        let body = vm.chunk_body(chunk).expect("resident chunk");
        (core::ptr::from_ref(body).addr(), body.code.as_ptr().addr())
    };
    let (upvals, upvals_len) = match closure_list_id(vm, closure) {
        Some(list_id) => {
            let slice = vm.heap.upval_lists.slice(list_id);
            (slice.as_ptr().addr(), slice.len() as u32)
        }
        None => (0, 0),
    };
    (chunk, body_addr, code_addr, upvals, upvals_len)
}

fn make_frame(vm: &mut Vm, closure: ObjectId, base: u32, end: u32) -> CallFrame {
    let (chunk, body, _, upvals, upvals_len) = closure_info(vm, closure);
    CallFrame::new(
        chunk,
        closure,
        0,
        base,
        0,
        0,
        0,
        u16::MAX,
        end,
        upvals_len,
        upvals,
        body,
    )
}

#[derive(Default)]
struct MemStore {
    entries: RefCell<Vec<Option<Vec<u8>>>>,
}

impl CodeStore for MemStore {
    fn min_bytes(&self) -> usize {
        1
    }

    fn put(&self, bytes: &[u8]) -> Option<u32> {
        let mut entries = self.entries.borrow_mut();
        entries.push(Some(bytes.to_vec()));
        Some(entries.len() as u32)
    }

    fn read(&self, key: u32, offset: usize, len: usize, out: &mut Vec<u8>) -> bool {
        let entries = self.entries.borrow();
        let Some(Some(bytes)) = entries.get((key as usize).saturating_sub(1)) else {
            return false;
        };
        if offset + len > bytes.len() {
            return false;
        }
        out.clear();
        out.extend_from_slice(&bytes[offset..offset + len]);
        true
    }

    fn release(&self, _key: u32, _len: usize) {}
}

fn value_text(vm: &mut Vm, value: Value) -> String {
    let text =
        crate::vm::ops::to_string_value_with_host(vm, &mut DefaultHost, value).expect("stringify");
    let id = text.as_string().expect("string");
    vm.heap.strings.to_rust_string_lossy(id)
}

#[test]
fn pin_reg_and_set_reg_panic_on_stale_pointer_after_grow() {
    slot::with_active_frame_guard(|| {
        let mut realm = Realm::new().expect("realm");
        let value = realm
            .vm
            .eval_source(
                "var __f = function f(a, b) { return a + b; }; __f(1, 2); __f",
                &mut DefaultHost,
            )
            .expect("eval");
        let closure = value.as_object().expect("closure");
        let vm = &mut realm.vm;
        let frame = make_frame(vm, closure, 0, 4);
        vm.claim_registers(4);
        vm.frames.push(frame);
        let mut pin = Resume::at(vm, &frame).pin;
        pin.set_reg(0, Value::from_i32(7));
        assert_eq!(pin.reg(0).as_i32(), Some(7));

        let old_base = vm.regs.as_ptr().addr();
        let mut blockers = Vec::new();
        let mut end = vm.regs.capacity().max(8) + 1;
        for _ in 0..8 {
            if vm.regs.as_ptr().addr() != old_base {
                break;
            }
            blockers.push(vec![0u8; 8192]);
            vm.claim_registers(end);
            end = end.saturating_mul(2);
        }
        assert_ne!(vm.regs.as_ptr().addr(), old_base);
        assert!(catch_unwind(AssertUnwindSafe(|| pin.reg(0))).is_err());
        assert!(catch_unwind(AssertUnwindSafe(|| pin.set_reg(0, Value::UNDEFINED))).is_err());
        pin.regs = Pin::registers(vm);
        assert_eq!(pin.reg(0).as_i32(), Some(7));
        let _ = blockers;
    });
}

#[test]
fn pin_reg_and_set_reg_panic_on_oob_truncate_and_inactive() {
    slot::with_active_frame_guard(|| {
        let mut realm = Realm::new().expect("realm");
        let value = realm
            .vm
            .eval_source(
                "var __f = function f(a, b) { return a + b; }; __f(1, 2); __f",
                &mut DefaultHost,
            )
            .expect("eval");
        let closure = value.as_object().expect("closure");
        let vm = &mut realm.vm;
        let frame = make_frame(vm, closure, 0, 4);
        vm.claim_registers(4);
        vm.frames.push(frame);
        let pin = Resume::at(vm, &frame).pin;
        assert!(catch_unwind(AssertUnwindSafe(|| pin.reg(4))).is_err());
        assert!(catch_unwind(AssertUnwindSafe(|| pin.set_reg(4, Value::UNDEFINED))).is_err());

        vm.frames.pop();
        vm.drop_unused_registers();
        assert!(catch_unwind(AssertUnwindSafe(|| pin.reg(0))).is_err());
        assert!(catch_unwind(AssertUnwindSafe(|| pin.set_reg(0, Value::UNDEFINED))).is_err());

        let regs = vm.regs.as_mut_ptr();
        raw_check::restore(raw_check::SavedState::EMPTY);
        let stale = Pin { regs };
        assert!(catch_unwind(AssertUnwindSafe(|| stale.reg(0))).is_err());
        assert!(catch_unwind(AssertUnwindSafe(|| stale.set_reg(0, Value::UNDEFINED))).is_err());
    });
}

#[test]
fn active_chunk_body_panics_on_wrong_evicted_zero_and_other_vm() {
    slot::with_active_frame_guard(|| {
        let mut realm = Realm::new().expect("realm");
        realm
            .vm
            .eval_source(
                "var __a = function a() { return 1; }; \
                 var __b = function b() { return 2; }; __a(); __b(); 0",
                &mut DefaultHost,
            )
            .expect("eval");
        let closure_a = global_object(&mut realm.vm, "__a");
        let closure_b = global_object(&mut realm.vm, "__b");
        let (chunk_a, body_a, _, upvals_a, len_a) = closure_info(&mut realm.vm, closure_a);
        let (chunk_b, body_b, _, _, _) = closure_info(&mut realm.vm, closure_b);
        assert_ne!(chunk_a, chunk_b);
        assert_ne!(body_a, body_b);
        let vm = &mut realm.vm;
        vm.claim_registers(4);
        let frame_a = CallFrame::new(
            chunk_a,
            closure_a,
            0,
            0,
            0,
            0,
            0,
            u16::MAX,
            4,
            len_a,
            upvals_a,
            body_a,
        );
        vm.frames.push(frame_a);
        let _ = Resume::at(vm, &frame_a);
        assert_eq!(core::ptr::from_ref(active_chunk_body(vm)).addr(), body_a);

        slot::set_active_body(body_b);
        assert!(catch_unwind(AssertUnwindSafe(|| active_chunk_body(vm))).is_err());
        slot::set_active_body(0);
        assert!(catch_unwind(AssertUnwindSafe(|| active_chunk_body(vm))).is_err());
        slot::set_active_body(body_a);
        let other = Realm::new().expect("other realm");
        assert!(catch_unwind(AssertUnwindSafe(|| active_chunk_body(&other.vm))).is_err());

        vm.frames.pop();
        let store = MemStore::default();
        let evicted = vm.evict_chunk(chunk_a, &store).expect("evict");
        assert!(evicted);
        let stale_frame = CallFrame::new(
            chunk_a,
            closure_a,
            0,
            0,
            0,
            0,
            0,
            u16::MAX,
            4,
            len_a,
            upvals_a,
            body_a,
        );
        vm.frames.push(stale_frame);
        slot::set_active_body(body_a);
        assert!(catch_unwind(AssertUnwindSafe(|| active_chunk_body(vm))).is_err());
        vm.frames.pop();
        slot::set_active_body(0);
    });
}

#[test]
fn fast_upval_panics_on_stale_wrong_len_and_freed_list() {
    slot::with_active_frame_guard(|| {
        let mut realm = Realm::new().expect("realm");
        realm
            .vm
            .eval_source(
                "var __c1 = (() => { let x = 10; return () => x; })(); \
                 var __c6 = (() => { let a = 1, b = 2, c = 3, d = 4, e = 5, f = 6; \
                 return () => a + b + c + d + e + f; })(); __c1(); __c6(); 0",
                &mut DefaultHost,
            )
            .expect("eval");
        let closure_c1 = global_object(&mut realm.vm, "__c1");
        let closure_c6 = global_object(&mut realm.vm, "__c6");
        let (chunk_c1, body_c1, code_c1, upvals_c1, len_c1) =
            closure_info(&mut realm.vm, closure_c1);
        let (chunk_c6, body_c6, _, upvals_c6, len_c6) = closure_info(&mut realm.vm, closure_c6);
        assert_eq!(len_c1, 1);
        assert_eq!(len_c6, 6);
        let vm = &mut realm.vm;
        vm.claim_registers(4);
        let frame_c1 = CallFrame::new(
            chunk_c1,
            closure_c1,
            0,
            0,
            0,
            0,
            0,
            u16::MAX,
            4,
            len_c1,
            upvals_c1,
            body_c1,
        );
        vm.frames.push(frame_c1);
        let pin = Resume::at(vm, &frame_c1).pin;
        assert_eq!(fast_read_upval(pin, vm, 0), Some(Value::from_i32(10)));
        assert!(fast_write_upval(pin, vm, 0, Value::from_i32(42)));

        slot::set_active_frame(body_c1, code_c1, upvals_c6, 1);
        assert!(catch_unwind(AssertUnwindSafe(|| fast_read_upval(pin, vm, 0))).is_err());
        assert!(
            catch_unwind(AssertUnwindSafe(|| fast_write_upval(
                pin,
                vm,
                0,
                Value::UNDEFINED
            )))
            .is_err()
        );

        slot::set_active_frame(body_c1, code_c1, upvals_c1, 2);
        assert!(catch_unwind(AssertUnwindSafe(|| fast_read_upval(pin, vm, 1))).is_err());
        assert!(
            catch_unwind(AssertUnwindSafe(|| fast_write_upval(
                pin,
                vm,
                1,
                Value::UNDEFINED
            )))
            .is_err()
        );

        vm.frames.pop();
        let frame_c6 = CallFrame::new(
            chunk_c6,
            closure_c6,
            0,
            0,
            0,
            0,
            0,
            u16::MAX,
            4,
            len_c6,
            upvals_c6,
            body_c6,
        );
        vm.frames.push(frame_c6);
        let pin_c6 = Resume::at(vm, &frame_c6).pin;
        assert_eq!(fast_read_upval(pin_c6, vm, 5), Some(Value::from_i32(6)));

        let list_id = closure_list_id(vm, closure_c6).expect("c6 upvalue list");
        assert_eq!(vm.heap.upval_lists.slice(list_id).len(), 6);
        vm.heap.upval_lists.free(list_id);
        assert!(catch_unwind(AssertUnwindSafe(|| fast_read_upval(pin_c6, vm, 0))).is_err());
        assert!(
            catch_unwind(AssertUnwindSafe(|| fast_write_upval(
                pin_c6,
                vm,
                0,
                Value::UNDEFINED
            )))
            .is_err()
        );
        vm.frames.pop();
        slot::set_active_frame(0, 0, 0, 0);
        raw_check::restore(raw_check::SavedState::EMPTY);
    });
}

#[test]
fn raw_checks_pass_across_nested_grow_replace_cross_realm_and_parked_gen() {
    slot::with_active_frame_guard(|| {
        struct CrossRealmHost {
            other: Realm,
            calls: u32,
        }

        impl HostHooks<Vm> for CrossRealmHost {
            fn random_f64(&mut self) -> f64 {
                self.calls += 1;
                let inner = r#"
                    const deep = (n) => {
                        const a = n, b = n + 1, c = n + 2, d = n + 3;
                        const e = n + 4, f = n + 5, g = n + 6, h = n + 7;
                        if (n === 0) return 0;
                        return deep(n - 1)
                            + (a + b + c + d + e + f + g + h - 8 * n - 28) + 1;
                    };
                    deep(80) + 1
                "#;
                let result = self
                    .other
                    .vm
                    .eval_source(inner, &mut DefaultHost)
                    .expect("inner realm eval");
                assert_eq!(result.as_i32(), Some(81));
                self.other.vm.collect_garbage(&mut DefaultHost);
                0.5
            }
        }

        let mut realm = Realm::new().expect("realm");
        let other = Realm::new().expect("other realm");
        let mut host = CrossRealmHost { other, calls: 0 };
        let source = r#"
            const deep = (n) => {
                const a = n, b = n + 1, c = n + 2, d = n + 3;
                const e = n + 4, f = n + 5, g = n + 6, h = n + 7;
                if (n === 0) return 0;
                return deep(n - 1)
                    + (a + b + c + d + e + f + g + h - 8 * n - 28) + 1;
            };
            const outer = () => {
                let live = 10;
                const captured = () => live;
                const obj = { get value() { return deep(80) + captured(); } };
                const replaced = "abc".replace(/b/, () => String(deep(80) + live));
                const random = Math.random();
                live += 1;
                return [obj.value, replaced, live, captured(), random].join("|");
            };
            let sum = 0;
            function* steps(n) {
                let acc = 1;
                const scale = (v) => acc * v;
                for (let i = 1; i <= n; i++) {
                    yield scale(i);
                    acc += 1;
                }
            }
            for (const v of steps(4)) {
                sum += v;
                if (v === 4) sum += deep(20);
            }
            [outer(), sum].join("!")
        "#;
        let result = realm.vm.eval_source(source, &mut host).expect("outer eval");
        assert_eq!(value_text(&mut realm.vm, result), "91|a90c|11|11|0.5!50");
        assert!(host.calls > 0);
    });
}

#[test]
fn word_after_panics_on_stale_misaligned_oob_and_inactive() {
    slot::with_active_frame_guard(|| {
        let mut realm = Realm::new().expect("realm");
        realm
            .vm
            .eval_source(
                "var __a = function a(x) { return x + 1; }; \
                 var __b = function b(x) { return x + 2; }; __a(1); __b(1); 0",
                &mut DefaultHost,
            )
            .expect("eval");
        let closure_a = global_object(&mut realm.vm, "__a");
        let closure_b = global_object(&mut realm.vm, "__b");
        let (chunk_a, body_a, code_a, upvals_a, len_a) = closure_info(&mut realm.vm, closure_a);
        let (_, _, code_b, _, _) = closure_info(&mut realm.vm, closure_b);
        assert_ne!(code_a, code_b);
        let vm = &mut realm.vm;
        let code_a_len = vm.chunk_body(chunk_a).expect("resident").code.len();
        assert!(code_a_len >= 2);
        let first_words = {
            let code = &vm.chunk_body(chunk_a).expect("resident").code;
            [code[0], code[1]]
        };
        vm.claim_registers(4);
        let frame_a = CallFrame::new(
            chunk_a,
            closure_a,
            0,
            0,
            0,
            0,
            0,
            u16::MAX,
            4,
            len_a,
            upvals_a,
            body_a,
        );
        vm.frames.push(frame_a);
        let pc_a = Resume::at(vm, &frame_a).pc;
        assert_eq!(word_after(pc_a, 0), first_words[0]);
        assert_eq!(second_word(pc_a), first_words[1]);

        assert!(catch_unwind(AssertUnwindSafe(|| word_after(pc_a, code_a_len as u32))).is_err());
        assert!(
            catch_unwind(AssertUnwindSafe(|| second_word(
                pc_a.wrapping_add(code_a_len - 1)
            )))
            .is_err()
        );
        assert!(catch_unwind(AssertUnwindSafe(|| word_after(pc_a, u32::MAX))).is_err());

        let pc_b = core::ptr::with_exposed_provenance::<u32>(code_b);
        assert!(catch_unwind(AssertUnwindSafe(|| word_after(pc_b, 0))).is_err());

        slot::set_active_frame(body_a, code_b, upvals_a, len_a);
        assert!(catch_unwind(AssertUnwindSafe(|| word_after(pc_b, 0))).is_err());
        assert!(catch_unwind(AssertUnwindSafe(|| word_after(pc_a, 0))).is_err());
        slot::set_active_frame(body_a, code_a, upvals_a, len_a);

        let unaligned = core::ptr::with_exposed_provenance::<u32>(code_a + 1);
        assert!(catch_unwind(AssertUnwindSafe(|| word_after(unaligned, 0))).is_err());

        raw_check::restore(raw_check::SavedState::EMPTY);
        assert!(catch_unwind(AssertUnwindSafe(|| word_after(pc_a, 0))).is_err());

        vm.frames.pop();
        slot::set_active_frame(0, 0, 0, 0);
    });
}

#[test]
fn check_code_ptr_panics_on_oob_misaligned_evicted_stale_and_other_vm() {
    slot::with_active_frame_guard(|| {
        let mut realm = Realm::new().expect("realm");
        realm
            .vm
            .eval_source(
                "var __a = function a(x) { return x + 1; }; \
                 var __b = function b(x) { return x + 2; }; __a(1); __b(1); 0",
                &mut DefaultHost,
            )
            .expect("eval");
        let closure_a = global_object(&mut realm.vm, "__a");
        let closure_b = global_object(&mut realm.vm, "__b");
        let (chunk_a, body_a, code_a, upvals_a, len_a) = closure_info(&mut realm.vm, closure_a);
        let (_, _, code_b, _, _) = closure_info(&mut realm.vm, closure_b);
        assert_ne!(code_a, code_b);
        let vm = &mut realm.vm;
        let code_a_len = vm.chunk_body(chunk_a).expect("resident").code.len();
        vm.claim_registers(4);
        let frame_a = CallFrame::new(
            chunk_a,
            closure_a,
            0,
            0,
            0,
            0,
            0,
            u16::MAX,
            4,
            len_a,
            upvals_a,
            body_a,
        );
        vm.frames.push(frame_a);
        let pc_a = Resume::at(vm, &frame_a).pc;
        raw_check::check_code_ptr(vm, pc_a);
        raw_check::check_code_ptr(vm, pc_a.wrapping_add(code_a_len - 1));

        assert!(
            catch_unwind(AssertUnwindSafe(|| raw_check::check_code_ptr(
                vm,
                pc_a.wrapping_add(code_a_len)
            )))
            .is_err()
        );

        let unaligned = core::ptr::with_exposed_provenance::<u32>(code_a + 1);
        assert!(
            catch_unwind(AssertUnwindSafe(|| raw_check::check_code_ptr(
                vm, unaligned
            )))
            .is_err()
        );

        let pc_b = core::ptr::with_exposed_provenance::<u32>(code_b);
        assert!(catch_unwind(AssertUnwindSafe(|| raw_check::check_code_ptr(vm, pc_b))).is_err());

        slot::set_active_frame(body_a, code_b, upvals_a, len_a);
        assert!(catch_unwind(AssertUnwindSafe(|| raw_check::check_code_ptr(vm, pc_a))).is_err());
        slot::set_active_frame(body_a, code_a, upvals_a, len_a);

        let other = Realm::new().expect("other realm");
        assert!(
            catch_unwind(AssertUnwindSafe(|| raw_check::check_code_ptr(
                &other.vm, pc_a
            )))
            .is_err()
        );

        vm.frames.pop();
        let store = MemStore::default();
        assert!(vm.evict_chunk(chunk_a, &store).expect("evict"));
        let stale_frame = CallFrame::new(
            chunk_a,
            closure_a,
            0,
            0,
            0,
            0,
            0,
            u16::MAX,
            4,
            len_a,
            upvals_a,
            body_a,
        );
        vm.frames.push(stale_frame);
        slot::set_active_frame(body_a, code_a, upvals_a, len_a);
        assert!(catch_unwind(AssertUnwindSafe(|| raw_check::check_code_ptr(vm, pc_a))).is_err());
        vm.frames.pop();
        slot::set_active_frame(0, 0, 0, 0);
    });
}

#[test]
fn with_suspended_exec_state_restores_raw_check_and_roots_across_inner_eval() {
    fn suspend_eval(
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        _this: Value,
        _args: &[Value],
    ) -> Result<Value, crate::error::JsError> {
        vm.with_suspended_exec_state(|vm| {
            assert!(vm.frames.is_empty());
            assert!(vm.regs.is_empty());
            assert_eq!(slot::active_body(), 0);
            assert_eq!(slot::active_code(), 0);
            let inner = vm
                .eval_source(
                    "const deep = (n) => { const a = n, b = n + 1, c = n + 2, d = n + 3; \
                     return n === 0 ? 0 : deep(n - 1) + (a + b + c + d - 4 * n - 6) + 1; }; \
                     deep(40)",
                    host,
                )
                .expect("inner eval");
            vm.collect_garbage(host);
            Ok(inner)
        })
    }

    let mut realm = Realm::new().expect("realm");
    let roots_before = realm.vm.heap.roots.len();
    let atom = realm.vm.atoms.intern("suspendEval");
    let value = realm.vm.register_native(atom, suspend_eval);
    realm.vm.declare_global(atom, value, true);
    let result = realm
        .vm
        .eval_source(
            r#"function outer() {
                let captured = 10;
                const readCaptured = () => captured;
                const kept = { tag: 32 };
                const inner = suspendEval();
                captured += 1;
                return kept.tag + readCaptured() + inner;
            }
            outer()"#,
            &mut DefaultHost,
        )
        .expect("outer eval");
    assert_eq!(result, Value::from_i32(83));
    assert_eq!(realm.vm.heap.roots.len(), roots_before);
    assert!(realm.vm.frames.is_empty());
    assert_eq!(realm.vm.suspended_exec_depth, 0);
}

#[test]
fn with_suspended_exec_state_pins_chunks_and_restores_state_on_panic() {
    slot::with_active_frame_guard(|| {
        let mut realm = Realm::new().expect("realm");
        let value = realm
            .vm
            .eval_source(
                "var __f = function f(a, b) { return a + b; }; __f(1, 2); __f",
                &mut DefaultHost,
            )
            .expect("eval");
        let closure = value.as_object().expect("closure");
        let vm = &mut realm.vm;
        let (chunk, ..) = closure_info(vm, closure);
        let frame = make_frame(vm, closure, 0, 4);
        vm.claim_registers(4);
        vm.frames.push(frame);
        let pin = Resume::at(vm, &frame).pin;
        pin.set_reg(0, Value::from_i32(19));
        let regs_ptr = vm.regs.as_ptr().addr();
        let roots_before = vm.heap.roots.len();
        let frames_before = vm.frames.len();
        let active_before = (
            slot::active_body(),
            slot::active_code(),
            slot::active_upvals(),
            slot::active_upvals_len(),
        );
        let store = MemStore::default();
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            vm.with_suspended_exec_state(|vm| {
                assert!(
                    !vm.evict_chunk(chunk, &store)
                        .expect("evict while suspended")
                );
                assert!(vm.chunks.get(chunk).and_then(|c| c.as_resident()).is_some());
                let _ = vm.eval_source(
                    "const f = (n) => n ? f(n - 1) + 1 : 0; f(20)",
                    &mut DefaultHost,
                );
                panic!("suspend unwind");
            })
        }));
        assert!(outcome.is_err());
        assert_eq!(vm.suspended_exec_depth, 0);
        assert_eq!(vm.frames.len(), frames_before);
        assert_eq!(vm.regs.as_ptr().addr(), regs_ptr);
        assert_eq!(vm.heap.roots.len(), roots_before);
        assert_eq!(
            (
                slot::active_body(),
                slot::active_code(),
                slot::active_upvals(),
                slot::active_upvals_len(),
            ),
            active_before
        );
        assert_eq!(pin.reg(0).as_i32(), Some(19));
        vm.frames.pop();
        vm.drop_unused_registers();
        assert!(vm.evict_chunk(chunk, &store).expect("evict after resume"));
    });
}
