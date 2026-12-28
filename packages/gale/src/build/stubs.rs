// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Functions of the module that belong to no function of the page.
use super::*;
use wind::vm::gale::rt::{CALL_COUNTS, CALL_ENTERED, CALL_NEEDS_OBJECT, CALL_SHIFT, NOT_PLAIN};

/// Writes the code of one such function.
#[derive(Default)]
struct Asm(Vec<u8>);
impl Asm {
    fn e(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }
    fn op1(&mut self, op: u8, n: u32) {
        self.0.push(op);
        uleb(&mut self.0, n.into());
    }
    fn get(&mut self, l: u32) {
        self.op1(0x20, l);
    }
    fn set(&mut self, l: u32) {
        self.op1(0x21, l);
    }
    fn tee(&mut self, l: u32) {
        self.op1(0x22, l);
    }
    fn i32c(&mut self, v: i32) {
        self.0.push(0x41);
        sleb(&mut self.0, v.into());
    }
    fn i64c(&mut self, v: u64) {
        self.0.push(0x42);
        sleb(&mut self.0, v as i64);
    }
    fn mem(&mut self, op: u8, align: u8, off: u32) {
        self.e(&[op, align]);
        uleb(&mut self.0, off.into());
    }
    fn load32(&mut self, off: u32) {
        self.mem(0x28, 2, off);
    }
    fn load64(&mut self, off: u32) {
        self.mem(0x29, 3, off);
    }
    fn load16(&mut self, off: u32) {
        self.mem(0x2F, 1, off);
    }
    fn load8(&mut self, off: u32) {
        self.mem(0x2D, 0, off);
    }
    fn store32(&mut self, off: u32) {
        self.mem(0x36, 2, off);
    }
    fn store64(&mut self, off: u32) {
        self.mem(0x37, 3, off);
    }
    fn abs32(&mut self, addr: u32) {
        self.i32c(0);
        self.load32(addr);
    }
    fn abs64(&mut self, addr: u32) {
        self.i32c(0);
        self.load64(addr);
    }
    /// Leaves the block that is `depth` further out when the condition on the stack holds.
    fn br_if(&mut self, depth: u32) {
        self.op1(0x0D, depth);
    }
}

pub(super) const CALL_ANY_PARAMS: usize = 3;
/// `call_any(at, argc, depth)` calls whatever register `at` holds, with `this` and the arguments
/// after it, like `h_call`. A function of this module is called right here, also behind
/// `Function.prototype.call`. The caller wrote its frames. `own` is the number of this function.
pub(super) fn call_any(abs: &Abs, own: u32) -> Func {
    let (at, argc, depth) = (0, 1, 2);
    let (p, id, cell, f, t, v) = (3, 4, 5, 6, 7, 8);
    let mut a = Asm::default();
    a.e(&[0x02, VOID]); // The slow way is behind the block.
    a.abs32(abs.regs_ptr);
    a.get(at);
    a.e(&[0x41, 3, 0x74, 0x6A]);
    a.tee(p);
    a.mem(0x29, 3, 0);
    a.tee(v);
    a.e(&[0x42, 47, 0x88, 0xA7]);
    a.i32c(OBJECT_BITS);
    a.e(&[0x47]);
    a.br_if(0);
    a.abs32(abs.cells_ptr);
    a.get(v);
    a.e(&[0xA7]);
    a.tee(id);
    a.e(&[0x41, 4, 0x74, 0x6A]);
    a.tee(cell);
    a.load32(24);
    a.i32c((0xFF_0000 | NOT_PLAIN) as i32);
    a.e(&[0x71]);
    a.i32c(i32::from(ObjectKind::Closure.as_u8()) << 16);
    a.e(&[0x47, 0x04, VOID]);
    a.get(id);
    a.abs32(abs.function_call);
    a.e(&[0x47]);
    a.get(argc);
    a.e(&[0x45, 0x72]);
    a.br_if(1);
    // `f.call(this, ...)`: `f` is where `this` was, and all others are in their places already.
    a.get(at);
    a.e(&[0x41, 1, 0x6A]);
    a.get(argc);
    a.e(&[0x41, 1, 0x6B]);
    a.get(depth);
    a.op1(0x12, own);
    a.e(&[0x0B]);
    // Which function of this module it is.
    a.get(cell);
    a.load32(20);
    a.e(&[0x41, 1, 0x6B]);
    a.tee(f);
    a.abs32(abs.chunks_len);
    a.e(&[0x4F]);
    a.br_if(0);
    a.abs32(area() + AREA_CALLS);
    a.abs32(abs.chunks_ptr);
    a.get(f);
    a.e(&[0x41, 2, 0x74, 0x6A]);
    a.load32(0);
    a.i32c(CALL_SHIFT as i32);
    a.e(&[0x74, 0x6A]);
    a.tee(f);
    a.load32(0);
    a.tee(t);
    a.e(&[0x45]);
    a.br_if(0);
    // Its code can be for one closure only.
    a.get(f);
    a.load32(4);
    a.tee(cell);
    a.get(id);
    a.e(&[0x47]);
    a.get(cell);
    a.i32c(0);
    a.e(&[0x47, 0x71]);
    a.br_if(0);
    a.get(argc);
    a.get(f);
    a.mem(0x2F, 1, 10);
    a.e(&[0x4B]);
    a.br_if(0);
    a.get(f);
    a.load32(12);
    a.tee(cell);
    a.e(&[0x04, VOID]);
    {
        a.get(cell);
        a.i32c(CALL_NEEDS_OBJECT as i32);
        a.e(&[0x71]);
        a.get(p);
        a.mem(0x29, 3, 8);
        a.tee(v);
        a.e(&[0x42, 47, 0x88, 0xA7]);
        a.tee(cell);
        a.i32c(OBJECT_BITS);
        a.e(&[0x47, 0x71, 0x04, VOID]);
        a.get(cell);
        a.i32c(NULLISH_BITS);
        a.e(&[0x47]);
        a.br_if(2);
        a.get(p);
        a.abs32(abs.global_object);
        a.e(&[0xAD]);
        a.i64c(TAG_OBJECT);
        a.e(&[0x84]);
        a.mem(0x37, 3, 8);
        a.e(&[0x0B]);
        a.get(f);
        a.load32(12);
        a.i32c(CALL_COUNTS as i32);
        a.e(&[0x71, 0x04, VOID]);
        a.i32c(0);
        a.get(argc);
        a.mem(0x36, 2, area() + AREA_ARGC);
        a.e(&[0x0B]);
    }
    a.e(&[0x0B]);
    // Parameters without an argument.
    a.get(argc);
    a.get(f);
    a.mem(0x2F, 1, 8);
    a.e(&[0x49, 0x04, VOID, 0x03, VOID]);
    a.get(p);
    a.get(argc);
    a.e(&[0x41, 3, 0x74, 0x6A]);
    a.i64c(Value::UNDEFINED.to_bits());
    a.mem(0x37, 3, 16);
    a.get(argc);
    a.e(&[0x41, 1, 0x6A]);
    a.tee(argc);
    a.get(f);
    a.mem(0x2F, 1, 8);
    a.e(&[0x49]);
    a.br_if(0);
    a.e(&[0x0B, 0x0B]);
    a.get(f);
    a.get(f);
    a.load32(CALL_ENTERED);
    a.e(&[0x41, 1, 0x6A]);
    a.mem(0x36, 2, CALL_ENTERED);
    a.get(at);
    a.e(&[0x41, 1, 0x6A]);
    a.get(depth);
    a.get(id);
    a.get(t);
    a.op1(0x13, type_of_helper("h_call_method"));
    a.e(&[0, 0x0B]);
    a.get(at);
    a.get(argc);
    a.op1(0x12, helper("h_call"));
    Func {
        params: vec![I32; CALL_ANY_PARAMS],
        result: I64,
        locals: vec![I32, I32, I32, I32, I32, I64],
        code: a.0,
        hints: Vec::new(),
    }
}
pub(super) const W_HAS_OWN_PARAMS: usize = 2;
pub(super) const W_GET_ELEM_PARAMS: usize = 2;
pub(super) const W_SET_NAMED_PARAMS: usize = 3;
pub(super) const W_GET_KEYED_PARAMS: usize = 3;
pub(super) const W_SET_KEYED_PARAMS: usize = 4;
pub(super) const W_GET_NAMED_PARAMS: usize = 2;
pub(super) const W_GET_ANY_PARAMS: usize = 2;
pub(super) const W_IN_PARAMS: usize = 2;
pub(super) const W_GET_PRIVATE_PARAMS: usize = 3;
pub(super) const W_REGEXP_TEST_PARAMS: usize = 2;
pub(super) const W_STR_AFFIX_PARAMS: usize = 3;
pub(super) const W_STR_INDEX_OF_PARAMS: usize = 3;
pub(super) const W_ARRAY_INDEX_OF_PARAMS: usize = 4;
/// Slot code in `int_named_cache` for a key that is absent (`u32::MAX - 1`).
const ABSENT: i32 = -2;
/// Slot code in `named_cache` for a key absent on shape and `Object.prototype` (`u32::MAX - 2`).
const ABSENT_NAMED_OBJ: i32 = -3;
/// The Wasm `v128` value type, for the SIMD scan in `w_str_index_of`.
const V128: u8 = 0x7B;
/// Calls the general helper with the two parameters of the stub.
fn fallback(a: &mut Asm, name: &str) {
    a.get(0);
    a.get(1);
    a.op1(0x12, helper(name));
}
/// Calls the general helper with the three parameters of the stub.
fn fallback3(a: &mut Asm, name: &str) {
    a.get(0);
    a.get(1);
    a.get(2);
    a.op1(0x12, helper(name));
}
/// Calls the general helper with the four parameters of the stub.
fn fallback4(a: &mut Asm, name: &str) {
    a.get(0);
    a.get(1);
    a.get(2);
    a.get(3);
    a.op1(0x12, helper(name));
}
/// Returns `val` when it is not the `EMPTY` sentinel, else falls through.
fn return_if_value(a: &mut Asm, val: u32) {
    a.tee(val);
    a.i64c(Value::EMPTY.to_bits());
    a.e(&[0x52, 0x04, VOID]);
    a.get(val);
    a.e(&[0x0F, 0x0B]);
}
/// Pushes `(shape << 32) | sid`, the key of a named cache entry.
fn named_known(a: &mut Asm, shape: u32, sid: u32) {
    a.get(shape);
    a.e(&[0xAD, 0x42, 32, 0x86]);
    a.get(sid);
    a.e(&[0xAD, 0x84]);
}
/// Pushes the 10-bit slot of a shape and string id in the named caches.
fn named_slot(a: &mut Asm, shape: u32, sid: u32) {
    a.get(shape);
    a.i32c(0x9E37_79B1u32 as i32);
    a.e(&[0x6C, 0x41, 8, 0x76]);
    a.get(sid);
    a.i32c(0x85EB_CA6Bu32 as i32);
    a.e(&[0x6C, 0x41, 12, 0x76, 0x73]);
    a.i32c(1023);
    a.e(&[0x71]);
}
/// Reads slot `off` of the object at `addr` and returns it when it holds a value.
fn emit_read_slot(a: &mut Asm, abs: &Abs, addr: u32, off: u32, cap: u32, val: u32) {
    a.get(off);
    a.get(cap);
    a.e(&[0x49, 0x04, VOID]);
    a.get(addr);
    a.get(off);
    a.e(&[0x41, 3, 0x74, 0x6A]);
    a.load64(32);
    return_if_value(a, val);
    a.e(&[0x05]);
    a.get(addr);
    a.load32(12);
    a.e(&[0x04, VOID]);
    a.abs32(abs.cells_ptr);
    a.get(addr);
    a.load32(12);
    a.i32c(!15i32);
    a.e(&[0x71, 0x6A]);
    a.get(off);
    a.get(cap);
    a.e(&[0x6B, 0x41, 3, 0x74, 0x6A]);
    a.load64(0);
    return_if_value(a, val);
    a.e(&[0x0B]);
    a.e(&[0x0B]);
}
/// `w_has_own(obj, key)` answers `hasOwnProperty` from the caches inside Wasm.
pub(super) fn w_has_own(abs: &Abs) -> Func {
    let (obj, key) = (0, 1);
    let (addr, shape, id, entry, shape1) = (2, 3, 4, 5, 6);
    let known = 7;
    let mut a = Asm::default();
    a.e(&[0x02, VOID]);
    a.get(obj);
    a.e(&[0x42, 47, 0x88, 0xA7]);
    a.i32c(OBJECT_BITS);
    a.e(&[0x47]);
    a.br_if(0);
    a.abs32(abs.cells_ptr);
    a.get(obj);
    a.e(&[0xA7, 0x41, 4, 0x74, 0x6A]);
    a.set(addr);
    a.get(addr);
    a.load8(26);
    a.i32c(i32::from(ObjectKind::Ordinary.as_u8()));
    a.e(&[0x47]);
    a.br_if(0);
    a.get(addr);
    a.load16(24);
    a.i32c(1 << 6);
    a.e(&[0x71]);
    a.br_if(0);
    a.get(addr);
    a.load32(8);
    a.br_if(0);
    a.get(addr);
    a.load32(0);
    a.tee(shape);
    a.e(&[0x45, 0x04, VOID]);
    a.i32c(0);
    a.e(&[0x0F, 0x0B]);
    a.get(shape);
    a.i32c(6);
    a.e(&[0x49]);
    a.br_if(0);
    a.get(key);
    a.e(&[0x42, 48, 0x88, 0xA7]);
    a.i32c(0xFFFA);
    a.e(&[0x46, 0x04, VOID]);
    // String key.
    a.get(shape);
    a.e(&[0x41, 1, 0x6A]);
    a.tee(shape1);
    a.i32c(0x9E37_79B1u32 as i32);
    a.e(&[0x6C]);
    a.get(key);
    a.e(&[0xA7]);
    a.tee(id);
    a.i32c(0x85EB_CA6Bu32 as i32);
    a.e(&[0x6C, 0x73, 0x41, 24, 0x76, 0x41, 4, 0x74]);
    a.i32c(abs.has_own_cache as i32);
    a.e(&[0x6A]);
    a.set(entry);
    a.get(entry);
    a.load32(0);
    a.get(shape1);
    a.e(&[0x47]);
    a.br_if(1);
    a.get(entry);
    a.load32(4);
    a.get(id);
    a.e(&[0x47]);
    a.br_if(1);
    a.get(entry);
    a.load32(8);
    a.abs32(abs.gc_count);
    a.e(&[0x47]);
    a.br_if(1);
    a.get(entry);
    a.load32(12);
    a.e(&[0x0F]);
    a.e(&[0x05]);
    // Non-negative int key.
    a.get(key);
    a.i64c(TAG_INT32);
    a.e(&[0x54]);
    a.br_if(0);
    a.get(key);
    a.e(&[0xA7]);
    a.tee(id);
    a.i32c(0);
    a.e(&[0x48]);
    a.br_if(0);
    named_known(&mut a, shape, id);
    a.set(known);
    a.get(shape);
    a.i32c(0x9E37_79B1u32 as i32);
    a.e(&[0x6C]);
    a.get(id);
    a.i32c(0x85EB_CA6Bu32 as i32);
    a.e(&[0x6C, 0x73, 0x41, 24, 0x76, 0x41, 4, 0x74]);
    a.i32c(abs.int_named_cache as i32);
    a.e(&[0x6A]);
    a.set(entry);
    a.get(entry);
    a.load64(0);
    a.get(known);
    a.e(&[0x51, 0x04, VOID]);
    a.get(entry);
    a.load32(8);
    a.i32c(ABSENT);
    a.e(&[0x49, 0x0F, 0x0B]);
    a.e(&[0x0B]);
    a.e(&[0x0B]);
    fallback(&mut a, "h_has_own");
    Func {
        params: vec![I64, I64],
        result: I32,
        locals: vec![I32, I32, I32, I32, I32, I64],
        code: a.0,
        hints: Vec::new(),
    }
}
/// `w_get_elem(obj, key)` reads an integer-keyed property from the caches inside Wasm.
pub(super) fn w_get_elem(abs: &Abs) -> Func {
    let (obj, key) = (0, 1);
    let (addr, shape, n, entry, off, cap, val) = (2, 3, 4, 5, 6, 7, 8);
    let mut a = Asm::default();
    a.e(&[0x02, VOID]);
    a.get(obj);
    a.e(&[0x42, 47, 0x88, 0xA7]);
    a.i32c(OBJECT_BITS);
    a.e(&[0x47]);
    a.br_if(0);
    a.get(key);
    a.i64c(TAG_INT32);
    a.e(&[0x54]);
    a.br_if(0);
    a.get(key);
    a.e(&[0xA7]);
    a.tee(n);
    a.i32c(0);
    a.e(&[0x48]);
    a.br_if(0);
    a.abs32(abs.cells_ptr);
    a.get(obj);
    a.e(&[0xA7, 0x41, 4, 0x74, 0x6A]);
    a.set(addr);
    a.get(addr);
    a.load8(26);
    a.i32c(i32::from(ObjectKind::Ordinary.as_u8()));
    a.e(&[0x47]);
    a.br_if(0);
    a.get(addr);
    a.load16(24);
    a.i32c(1 << 6);
    a.e(&[0x71]);
    a.br_if(0);
    a.get(addr);
    a.load32(8);
    a.br_if(0);
    a.get(addr);
    a.load32(0);
    a.tee(shape);
    a.i32c(6);
    a.e(&[0x49]);
    a.br_if(0);
    a.get(shape);
    a.e(&[0xAD, 0x42, 32, 0x86]);
    a.get(n);
    a.e(&[0xAD, 0x84]);
    a.get(shape);
    a.i32c(0x9E37_79B1u32 as i32);
    a.e(&[0x6C]);
    a.get(n);
    a.i32c(0x85EB_CA6Bu32 as i32);
    a.e(&[0x6C, 0x73, 0x41, 24, 0x76, 0x41, 4, 0x74]);
    a.i32c(abs.int_named_cache as i32);
    a.e(&[0x6A]);
    a.set(entry);
    a.get(entry);
    a.load64(0);
    a.e(&[0x52]);
    a.br_if(0);
    a.get(entry);
    a.load32(8);
    a.tee(off);
    a.i32c(ABSENT);
    a.e(&[0x49, 0x04, VOID]);
    a.get(addr);
    a.load8(27);
    a.set(cap);
    emit_read_slot(&mut a, abs, addr, off, cap, val);
    a.e(&[0x05]);
    a.get(off);
    a.i32c(ABSENT);
    a.e(&[0x46, 0x04, VOID]);
    a.get(addr);
    a.load32(4);
    a.e(&[0x45, 0x04, VOID]);
    a.i64c(Value::UNDEFINED.to_bits());
    a.e(&[0x0F, 0x0B, 0x0B]);
    if abs.object_proto != 0 {
        a.get(off);
        a.i32c(-1);
        a.e(&[0x47]);
        a.br_if(0);
        a.get(addr);
        a.load32(4);
        a.i32c(abs.object_proto as i32);
        a.e(&[0x47]);
        a.br_if(0);
        a.abs64(abs.proto_epoch);
        a.abs64(abs.int_named_protos);
        a.e(&[0x51, 0x45]);
        a.br_if(0);
        a.i64c(Value::UNDEFINED.to_bits());
        a.e(&[0x0F]);
    }
    a.e(&[0x0B]);
    a.e(&[0x0B]);
    fallback(&mut a, "h_get_elem");
    Func {
        params: vec![I64, I64],
        result: I64,
        locals: vec![I32, I32, I32, I32, I32, I32, I64],
        code: a.0,
        hints: Vec::new(),
    }
}
/// Calls `h_set_symbol` for a symbol key and `h_set_named` for a string key.
fn set_named_tail(a: &mut Asm, obj: u32, key: u32, val: u32) {
    a.get(key);
    a.e(&[0x42, 48, 0x88, 0xA7]);
    a.i32c(0xFFFB);
    a.e(&[0x46]);
    a.e(&[0x04, I32]);
    a.get(obj);
    a.get(key);
    a.get(val);
    a.op1(0x10, helper("h_set_symbol"));
    a.e(&[0x05]);
    a.get(obj);
    a.get(key);
    a.get(val);
    a.op1(0x10, helper("h_set_named"));
    a.e(&[0x0B]);
}
/// `w_set_named(obj, key, val)` writes a string- or symbol-keyed property from the Wasm caches.
pub(super) fn w_set_named(abs: &Abs) -> Func {
    let (obj, key, val) = (0, 1, 2);
    let (addr, shape, sid, at, cap, off, entry, aux) = (3, 4, 5, 6, 7, 8, 9, 10);
    let known = 11;
    let mut a = Asm::default();
    a.e(&[0x02, VOID]);
    a.get(obj);
    a.e(&[0x42, 47, 0x88, 0xA7]);
    a.i32c(OBJECT_BITS);
    a.e(&[0x47]);
    a.br_if(0);
    a.get(key);
    a.e(&[0x42, 48, 0x88, 0xA7]);
    a.tee(aux);
    a.i32c(0xFFFA);
    a.e(&[0x47]);
    a.get(aux);
    a.i32c(0xFFFB);
    a.e(&[0x47]);
    a.e(&[0x71]);
    a.br_if(0);
    a.abs32(abs.cells_ptr);
    a.get(obj);
    a.e(&[0xA7, 0x41, 4, 0x74, 0x6A]);
    a.set(addr);
    a.get(addr);
    a.load8(26);
    a.i32c(i32::from(ObjectKind::Ordinary.as_u8()));
    a.e(&[0x47]);
    a.br_if(0);
    a.get(addr);
    a.load32(8);
    a.br_if(0);
    a.get(addr);
    a.load16(24);
    a.i32c(
        (EXTENSIBLE | IS_PROTO | CLEAN | 0b110 | u32::from(wind::heap::FLAG_SHARED_ELEMENTS))
            as i32,
    );
    a.e(&[0x71]);
    a.i32c(EXTENSIBLE as i32);
    a.e(&[0x47]);
    a.br_if(0);
    a.get(addr);
    a.load32(0);
    a.tee(shape);
    a.i32c(1);
    a.e(&[0x6B]);
    a.i32c(5);
    a.e(&[0x49]);
    a.br_if(0);
    a.get(key);
    a.e(&[0xA7]);
    a.set(sid);
    a.get(aux);
    a.i32c(0xFFFB);
    a.e(&[0x46, 0x04, VOID]);
    a.get(sid);
    a.i32c(0x8000_0000u32 as i32);
    a.e(&[0x72]);
    a.set(sid);
    a.e(&[0x0B]);
    named_known(&mut a, shape, sid);
    a.set(known);
    named_slot(&mut a, shape, sid);
    a.set(at);
    a.get(addr);
    a.load8(27);
    a.set(cap);
    // Probe the named write cache.
    a.get(at);
    a.e(&[0x41, 4, 0x74]);
    a.i32c(abs.set_named_cache as i32);
    a.e(&[0x6A]);
    a.set(entry);
    a.get(entry);
    a.load64(0);
    a.get(known);
    a.e(&[0x51, 0x04, VOID]);
    a.get(entry);
    a.load32(12);
    a.abs32(abs.gc_count);
    a.e(&[0x46, 0x04, VOID]);
    a.get(entry);
    a.load32(8);
    a.set(off);
    a.get(off);
    a.get(cap);
    a.e(&[0x49, 0x04, VOID]);
    a.get(addr);
    a.get(off);
    a.e(&[0x41, 3, 0x74, 0x6A]);
    a.get(val);
    a.store64(32);
    a.i32c(1);
    a.e(&[0x0F]);
    a.e(&[0x05]);
    a.get(addr);
    a.load32(12);
    a.tee(aux);
    a.e(&[0x04, VOID]);
    a.get(off);
    a.get(cap);
    a.e(&[0x6B]);
    a.get(aux);
    a.i32c(15);
    a.e(&[0x71, 0x41, 1, 0x74]);
    a.mem(0x2F, 1, abs.overflow_rooms);
    a.e(&[0x49, 0x04, VOID]);
    a.abs32(abs.cells_ptr);
    a.get(aux);
    a.i32c(!15i32);
    a.e(&[0x71, 0x6A]);
    a.get(off);
    a.get(cap);
    a.e(&[0x6B, 0x41, 3, 0x74, 0x6A]);
    a.get(val);
    a.store64(0);
    a.i32c(1);
    a.e(&[0x0F, 0x0B]);
    a.e(&[0x0B]);
    a.e(&[0x0B]);
    a.e(&[0x0C, 2]);
    a.e(&[0x0B, 0x0B]);
    // Probe the write transition cache.
    a.get(at);
    a.e(&[0x41, 5, 0x74]);
    a.i32c(abs.set_trans_cache as i32);
    a.e(&[0x6A]);
    a.set(entry);
    a.get(entry);
    a.load64(0);
    a.get(known);
    a.e(&[0x51, 0x45]);
    a.br_if(0);
    a.get(entry);
    a.load32(16);
    a.get(addr);
    a.load32(4);
    a.e(&[0x46, 0x45]);
    a.br_if(0);
    a.get(entry);
    a.load32(20);
    a.abs32(abs.gc_count);
    a.e(&[0x46, 0x45]);
    a.br_if(0);
    a.get(entry);
    a.load64(24);
    a.abs64(abs.proto_epoch);
    a.e(&[0x51, 0x45]);
    a.br_if(0);
    a.get(entry);
    a.load32(12);
    a.set(off);
    a.get(off);
    a.get(cap);
    a.e(&[0x49, 0x04, VOID]);
    a.get(addr);
    a.get(entry);
    a.load32(8);
    a.store32(0);
    a.get(addr);
    a.get(off);
    a.e(&[0x41, 3, 0x74, 0x6A]);
    a.get(val);
    a.store64(32);
    a.i32c(1);
    a.e(&[0x0F]);
    a.e(&[0x05]);
    a.get(addr);
    a.load32(12);
    a.tee(aux);
    a.e(&[0x04, VOID]);
    a.get(off);
    a.get(cap);
    a.e(&[0x6B]);
    a.get(aux);
    a.i32c(15);
    a.e(&[0x71, 0x41, 1, 0x74]);
    a.mem(0x2F, 1, abs.overflow_rooms);
    a.e(&[0x49, 0x04, VOID]);
    a.get(addr);
    a.get(entry);
    a.load32(8);
    a.store32(0);
    a.abs32(abs.cells_ptr);
    a.get(aux);
    a.i32c(!15i32);
    a.e(&[0x71, 0x6A]);
    a.get(off);
    a.get(cap);
    a.e(&[0x6B, 0x41, 3, 0x74, 0x6A]);
    a.get(val);
    a.store64(0);
    a.i32c(1);
    a.e(&[0x0F, 0x0B]);
    a.e(&[0x0B]);
    a.e(&[0x0B]);
    a.e(&[0x0B]);
    set_named_tail(&mut a, obj, key, val);
    Func {
        params: vec![I64, I64, I64],
        result: I32,
        locals: vec![I32, I32, I32, I32, I32, I32, I32, I32, I64],
        code: a.0,
        hints: Vec::new(),
    }
}
/// `w_set_keyed(cell, obj, key, val)` writes a property from the caches and fills `cell`.
pub(super) fn w_set_keyed(abs: &Abs) -> Func {
    let (cell, obj, key, val) = (0, 1, 2, 3);
    let (addr, shape, sid, at, cap, off, entry, aux) = (4, 5, 6, 7, 8, 9, 10, 11);
    let known = 12;
    let mask = (EXTENSIBLE
        | IS_PROTO
        | CLEAN
        | 0b110
        | u32::from(wind::heap::FLAG_EXOTIC)
        | u32::from(wind::heap::FLAG_SHARED_ELEMENTS)) as i32;
    let mut a = Asm::default();
    a.e(&[0x02, VOID]);
    a.get(obj);
    a.e(&[0x42, 47, 0x88, 0xA7]);
    a.i32c(OBJECT_BITS);
    a.e(&[0x47]);
    a.br_if(0);
    a.get(key);
    a.e(&[0x42, 48, 0x88, 0xA7]);
    a.tee(aux);
    a.i32c(0xFFFA);
    a.e(&[0x47]);
    a.get(aux);
    a.i32c(0xFFFB);
    a.e(&[0x47]);
    a.e(&[0x71]);
    a.br_if(0);
    a.abs32(abs.cells_ptr);
    a.get(obj);
    a.e(&[0xA7, 0x41, 4, 0x74, 0x6A]);
    a.set(addr);
    a.get(addr);
    a.load8(26);
    a.i32c(i32::from(ObjectKind::Ordinary.as_u8()));
    a.e(&[0x47]);
    a.br_if(0);
    a.get(addr);
    a.load32(8);
    a.br_if(0);
    a.get(addr);
    a.load16(24);
    a.i32c(mask);
    a.e(&[0x71]);
    a.i32c(EXTENSIBLE as i32);
    a.e(&[0x47]);
    a.br_if(0);
    a.get(addr);
    a.load32(0);
    a.tee(shape);
    a.i32c(6);
    a.e(&[0x49]);
    a.br_if(0);
    a.get(key);
    a.e(&[0xA7]);
    a.set(sid);
    a.get(aux);
    a.i32c(0xFFFB);
    a.e(&[0x46, 0x04, VOID]);
    a.get(sid);
    a.i32c(0x8000_0000u32 as i32);
    a.e(&[0x72]);
    a.set(sid);
    a.e(&[0x0B]);
    named_known(&mut a, shape, sid);
    a.set(known);
    named_slot(&mut a, shape, sid);
    a.set(at);
    a.get(at);
    a.e(&[0x41, 4, 0x74]);
    a.i32c(abs.set_named_cache as i32);
    a.e(&[0x6A]);
    a.set(entry);
    a.get(entry);
    a.load64(0);
    a.get(known);
    a.e(&[0x52]);
    a.br_if(0);
    a.get(entry);
    a.load32(12);
    a.abs32(abs.gc_count);
    a.e(&[0x47]);
    a.br_if(0);
    a.get(entry);
    a.load32(8);
    a.set(off);
    a.get(addr);
    a.load8(27);
    a.set(cap);
    a.get(off);
    a.get(cap);
    a.e(&[0x49, 0x04, VOID]);
    a.get(addr);
    a.get(off);
    a.e(&[0x41, 3, 0x74, 0x6A]);
    a.get(val);
    a.store64(32);
    a.get(cell);
    a.get(off);
    a.e(&[0x41, 3, 0x74]);
    a.i32c(32);
    a.e(&[0x6A]);
    a.store32(12);
    a.e(&[0x05]);
    a.get(addr);
    a.load32(12);
    a.tee(aux);
    a.e(&[0x45]);
    a.br_if(1);
    a.get(off);
    a.get(cap);
    a.e(&[0x6B]);
    a.get(aux);
    a.i32c(15);
    a.e(&[0x71, 0x41, 1, 0x74]);
    a.mem(0x2F, 1, abs.overflow_rooms);
    a.e(&[0x4F]);
    a.br_if(1);
    a.abs32(abs.cells_ptr);
    a.get(aux);
    a.i32c(!15i32);
    a.e(&[0x71, 0x6A]);
    a.get(off);
    a.get(cap);
    a.e(&[0x6B, 0x41, 3, 0x74, 0x6A]);
    a.get(val);
    a.store64(0);
    a.get(cell);
    a.get(off);
    a.get(cap);
    a.e(&[0x6B, 0x41, 3, 0x74]);
    a.i32c(i32::MIN);
    a.e(&[0x72]);
    a.store32(12);
    a.e(&[0x0B]);
    a.get(cell);
    a.get(key);
    a.store64(0);
    a.get(cell);
    a.get(shape);
    a.store32(8);
    a.get(cell);
    a.abs32(abs.gc_count);
    a.store32(16);
    a.get(cell);
    a.get(cap);
    a.store32(20);
    a.i32c(1);
    a.e(&[0x0F]);
    a.e(&[0x0B]);
    set_named_tail(&mut a, obj, key, val);
    Func {
        params: vec![I32, I64, I64, I64],
        result: I32,
        locals: vec![I32, I32, I32, I32, I32, I32, I32, I32, I64],
        code: a.0,
        hints: Vec::new(),
    }
}
/// `w_get_keyed(cell, obj, key)` reads a string- or symbol-keyed property and updates the cell.
pub(super) fn w_get_keyed(abs: &Abs) -> Func {
    let (cell, obj, key) = (0, 1, 2);
    let (addr, shape, sid, at, entry, off, cap) = (3, 4, 5, 6, 7, 8, 9);
    let (val, known) = (10, 11);
    let mut a = Asm::default();
    a.e(&[0x02, VOID]);
    a.get(obj);
    a.e(&[0x42, 47, 0x88, 0xA7]);
    a.i32c(OBJECT_BITS);
    a.e(&[0x47]);
    a.br_if(0);
    a.get(key);
    a.e(&[0x42, 48, 0x88, 0xA7]);
    a.tee(at);
    a.i32c(0xFFFA);
    a.e(&[0x47]);
    a.get(at);
    a.i32c(0xFFFB);
    a.e(&[0x47]);
    a.e(&[0x71]);
    a.br_if(0);
    a.abs32(abs.cells_ptr);
    a.get(obj);
    a.e(&[0xA7, 0x41, 4, 0x74, 0x6A]);
    a.set(addr);
    a.get(addr);
    a.load8(26);
    a.i32c(i32::from(ObjectKind::Ordinary.as_u8()));
    a.e(&[0x47]);
    a.br_if(0);
    a.get(addr);
    a.load16(24);
    a.i32c(1 << 6);
    a.e(&[0x71]);
    a.br_if(0);
    a.get(addr);
    a.load32(0);
    a.tee(shape);
    a.i32c(6);
    a.e(&[0x49]);
    a.br_if(0);
    a.get(key);
    a.e(&[0xA7]);
    a.set(sid);
    a.get(at);
    a.i32c(0xFFFB);
    a.e(&[0x46, 0x04, VOID]);
    a.get(sid);
    a.i32c(0x8000_0000u32 as i32);
    a.e(&[0x72]);
    a.set(sid);
    a.e(&[0x0B]);
    named_known(&mut a, shape, sid);
    a.set(known);
    named_slot(&mut a, shape, sid);
    a.set(at);
    a.get(at);
    a.e(&[0x41, 4, 0x74]);
    a.i32c(abs.named_cache as i32);
    a.e(&[0x6A]);
    a.set(entry);
    a.get(entry);
    a.load64(0);
    a.get(known);
    a.e(&[0x52]);
    a.br_if(0);
    a.get(entry);
    a.load32(12);
    a.abs32(abs.gc_count);
    a.e(&[0x47]);
    a.br_if(0);
    a.get(entry);
    a.load32(8);
    a.tee(off);
    a.i32c(ABSENT_NAMED_OBJ);
    a.e(&[0x49, 0x04, VOID]);
    a.get(addr);
    a.load8(27);
    a.set(cap);
    a.i64c(Value::EMPTY.to_bits());
    a.set(val);
    a.get(off);
    a.get(cap);
    a.e(&[0x49, 0x04, VOID]);
    a.get(addr);
    a.get(off);
    a.e(&[0x41, 3, 0x74, 0x6A]);
    a.load64(32);
    a.set(val);
    a.e(&[0x05]);
    a.get(addr);
    a.load32(12);
    a.e(&[0x04, VOID]);
    a.abs32(abs.cells_ptr);
    a.get(addr);
    a.load32(12);
    a.i32c(!15i32);
    a.e(&[0x71, 0x6A]);
    a.get(off);
    a.get(cap);
    a.e(&[0x6B, 0x41, 3, 0x74, 0x6A]);
    a.load64(0);
    a.set(val);
    a.e(&[0x0B]);
    a.e(&[0x0B]);
    a.get(val);
    a.i64c(Value::EMPTY.to_bits());
    a.e(&[0x52, 0x04, VOID]);
    a.get(cell);
    a.get(key);
    a.store64(0);
    a.get(cell);
    a.get(shape);
    a.store32(8);
    a.get(cell);
    a.get(off);
    a.get(cap);
    a.e(&[0x49, 0x04, I32]);
    a.get(off);
    a.e(&[0x41, 3, 0x74]);
    a.i32c(32);
    a.e(&[0x6A]);
    a.e(&[0x05]);
    a.get(off);
    a.get(cap);
    a.e(&[0x6B, 0x41, 3, 0x74]);
    a.i32c(i32::MIN);
    a.e(&[0x72]);
    a.e(&[0x0B]);
    a.store32(12);
    a.get(cell);
    a.abs32(abs.gc_count);
    a.store32(16);
    a.get(cell);
    a.get(cap);
    a.store32(20);
    a.get(val);
    a.e(&[0x0F, 0x0B]);
    a.e(&[0x05]);
    a.get(addr);
    a.load32(4);
    a.e(&[0x45, 0x04, VOID]);
    a.i64c(Value::UNDEFINED.to_bits());
    a.e(&[0x0F, 0x0B]);
    if abs.object_proto != 0 {
        a.get(off);
        a.i32c(ABSENT_NAMED_OBJ);
        a.e(&[0x47]);
        a.br_if(0);
        a.get(addr);
        a.load32(4);
        a.i32c(abs.object_proto as i32);
        a.e(&[0x47]);
        a.br_if(0);
        a.abs64(abs.proto_epoch);
        a.abs64(abs.int_named_protos);
        a.e(&[0x51, 0x45]);
        a.br_if(0);
        a.i64c(Value::UNDEFINED.to_bits());
        a.e(&[0x0F]);
    }
    a.e(&[0x0B]);
    a.e(&[0x0B]);
    // String keys in the slow path always end at `h_get_named`; symbols need `h_get_keyed`.
    a.get(key);
    a.e(&[0x42, 48, 0x88, 0xA7]);
    a.i32c(0xFFFA);
    a.e(&[0x46]);
    a.e(&[0x04, I64]);
    a.get(obj);
    a.get(key);
    a.op1(0x10, helper("h_get_named"));
    a.e(&[0x05]);
    fallback3(&mut a, "h_get_keyed");
    a.e(&[0x0B]);
    Func {
        params: vec![I32, I64, I64],
        result: I64,
        locals: vec![I32, I32, I32, I32, I32, I32, I32, I64, I64],
        code: a.0,
        hints: Vec::new(),
    }
}
/// `w_get_named(obj, key)` reads a string- or symbol-keyed property from the named cache.
pub(super) fn w_get_named(abs: &Abs) -> Func {
    let (obj, key) = (0, 1);
    let (addr, shape, sid, at, entry, off, cap) = (2, 3, 4, 5, 6, 7, 8);
    let (val, known) = (9, 10);
    let mut a = Asm::default();
    a.e(&[0x02, VOID]);
    a.get(obj);
    a.e(&[0x42, 47, 0x88, 0xA7]);
    a.i32c(OBJECT_BITS);
    a.e(&[0x47]);
    a.br_if(0);
    a.get(key);
    a.e(&[0x42, 48, 0x88, 0xA7]);
    a.tee(at);
    a.i32c(0xFFFA);
    a.e(&[0x47]);
    a.get(at);
    a.i32c(0xFFFB);
    a.e(&[0x47]);
    a.e(&[0x71]);
    a.br_if(0);
    a.abs32(abs.cells_ptr);
    a.get(obj);
    a.e(&[0xA7, 0x41, 4, 0x74, 0x6A]);
    a.set(addr);
    a.get(addr);
    a.load8(26);
    a.i32c(i32::from(ObjectKind::Ordinary.as_u8()));
    a.e(&[0x47]);
    a.br_if(0);
    a.get(addr);
    a.load16(24);
    a.i32c(1 << 6);
    a.e(&[0x71]);
    a.br_if(0);
    a.get(addr);
    a.load32(0);
    a.tee(shape);
    a.i32c(6);
    a.e(&[0x49]);
    a.br_if(0);
    a.get(key);
    a.e(&[0xA7]);
    a.set(sid);
    a.get(at);
    a.i32c(0xFFFB);
    a.e(&[0x46, 0x04, VOID]);
    a.get(sid);
    a.i32c(0x8000_0000u32 as i32);
    a.e(&[0x72]);
    a.set(sid);
    a.e(&[0x0B]);
    named_known(&mut a, shape, sid);
    a.set(known);
    named_slot(&mut a, shape, sid);
    a.set(at);
    a.get(at);
    a.e(&[0x41, 4, 0x74]);
    a.i32c(abs.named_cache as i32);
    a.e(&[0x6A]);
    a.set(entry);
    a.get(entry);
    a.load64(0);
    a.get(known);
    a.e(&[0x52]);
    a.br_if(0);
    a.get(entry);
    a.load32(12);
    a.abs32(abs.gc_count);
    a.e(&[0x47]);
    a.br_if(0);
    a.get(entry);
    a.load32(8);
    a.tee(off);
    a.i32c(ABSENT_NAMED_OBJ);
    a.e(&[0x49, 0x04, VOID]);
    a.get(addr);
    a.load8(27);
    a.set(cap);
    emit_read_slot(&mut a, abs, addr, off, cap, val);
    a.e(&[0x05]);
    a.get(addr);
    a.load32(4);
    a.e(&[0x45, 0x04, VOID]);
    a.i64c(Value::UNDEFINED.to_bits());
    a.e(&[0x0F, 0x0B]);
    if abs.object_proto != 0 {
        a.get(off);
        a.i32c(ABSENT_NAMED_OBJ);
        a.e(&[0x47]);
        a.br_if(0);
        a.get(addr);
        a.load32(4);
        a.i32c(abs.object_proto as i32);
        a.e(&[0x47]);
        a.br_if(0);
        a.abs64(abs.proto_epoch);
        a.abs64(abs.int_named_protos);
        a.e(&[0x51, 0x45]);
        a.br_if(0);
        a.i64c(Value::UNDEFINED.to_bits());
        a.e(&[0x0F]);
    }
    a.e(&[0x0B]);
    a.e(&[0x0B]);
    fallback(&mut a, "h_get_named");
    Func {
        params: vec![I64, I64],
        result: I64,
        locals: vec![I32, I32, I32, I32, I32, I32, I32, I64, I64],
        code: a.0,
        hints: Vec::new(),
    }
}
/// `w_get_any(obj, name)` reads a named property from the any cache inside Wasm.
pub(super) fn w_get_any(abs: &Abs) -> Func {
    let (obj, name) = (0, 1);
    let (addr, entry, off, cap) = (2, 3, 4, 5);
    let (word, val) = (6, 7);
    let mut a = Asm::default();
    a.e(&[0x02, VOID]);
    a.get(obj);
    a.e(&[0x42, 47, 0x88, 0xA7]);
    a.i32c(OBJECT_BITS);
    a.e(&[0x47]);
    a.br_if(0);
    a.abs32(abs.cells_ptr);
    a.get(obj);
    a.e(&[0xA7, 0x41, 4, 0x74, 0x6A]);
    a.set(addr);
    a.get(addr);
    a.load64(0);
    a.set(word);
    a.get(word);
    a.get(word);
    a.e(&[0x42, 21, 0x88, 0x85]);
    a.get(word);
    a.e(&[0x42, 32, 0x88, 0x85, 0xA7]);
    a.get(name);
    a.i32c(0x9E37);
    a.e(&[0x6C, 0x73]);
    a.i32c(1023);
    a.e(&[0x71, 0x41, 5, 0x74]);
    a.i32c(abs.any_cache as i32);
    a.e(&[0x6A]);
    a.set(entry);
    a.get(entry);
    a.load64(0);
    a.get(word);
    a.e(&[0x52]);
    a.br_if(0);
    a.get(entry);
    a.load32(8);
    a.get(name);
    a.e(&[0x47]);
    a.br_if(0);
    a.get(entry);
    a.load32(12);
    a.tee(off);
    a.i32c(-1);
    a.e(&[0x47, 0x04, VOID]);
    a.get(addr);
    a.load8(27);
    a.set(cap);
    emit_read_slot(&mut a, abs, addr, off, cap, val);
    a.e(&[0x05]);
    a.get(entry);
    a.load64(16);
    a.abs64(abs.proto_epoch);
    a.e(&[0x51, 0x04, VOID]);
    a.get(entry);
    a.load64(24);
    a.e(&[0x0F, 0x0B]);
    a.e(&[0x0B]);
    a.e(&[0x0B]);
    fallback(&mut a, "h_get_any");
    Func {
        params: vec![I64, I32],
        result: I64,
        locals: vec![I32, I32, I32, I32, I64, I64],
        code: a.0,
        hints: Vec::new(),
    }
}
/// Reads the flat Latin-1 bytes of the string in local `val` into `ptr` and `len`. An inline
/// static byte is in `ptr` with `inline` 1; other layouts branch out by `br`.
#[allow(clippy::too_many_arguments)]
fn emit_flat_latin1(
    a: &mut Asm,
    abs: &Abs,
    val: u32,
    sid: u32,
    ptr: u32,
    len: u32,
    inline: u32,
    br: u32,
) {
    a.get(val);
    a.e(&[0xA7]);
    a.tee(sid);
    a.i32c(129);
    a.e(&[0x49, 0x04, VOID]);
    a.get(sid);
    a.e(&[0x45, 0x04, VOID]);
    a.i32c(0);
    a.set(ptr);
    a.i32c(0);
    a.set(len);
    a.i32c(0);
    a.set(inline);
    a.e(&[0x05]);
    a.get(sid);
    a.i32c(1);
    a.e(&[0x6B]);
    a.set(ptr);
    a.i32c(1);
    a.set(len);
    a.i32c(1);
    a.set(inline);
    a.e(&[0x0B, 0x05]);
    // Dynamic string slot: `strings + (sid - 128) * stride`.
    a.abs32(abs.strings);
    a.get(sid);
    a.i32c(128);
    a.e(&[0x6B]);
    a.i32c(abs.string_stride as i32);
    a.e(&[0x6C, 0x6A]);
    a.set(sid);
    a.get(sid);
    a.load8(abs.string_tag);
    a.set(len);
    a.get(len);
    a.i32c(i32::from(abs.string_tag_short));
    a.e(&[0x46, 0x04, VOID]);
    a.get(sid);
    a.i32c(abs.string_short_bytes as i32);
    a.e(&[0x6A]);
    a.set(ptr);
    a.get(sid);
    a.load8(abs.string_short_len);
    a.e(&[0x41, 4, 0x76]);
    a.set(len);
    a.i32c(0);
    a.set(inline);
    a.e(&[0x05]);
    // Long Latin-1 bytes are in place, and non-wide slices into them resolve in one hop.
    a.get(len);
    a.i32c(i32::from(abs.string_tag_long));
    a.e(&[0x46]);
    a.get(len);
    a.i32c(i32::from(abs.string_tag_latin1));
    a.e(&[0x46, 0x72, 0x04, VOID]);
    a.get(sid);
    a.load32(abs.string_ptr);
    a.set(ptr);
    a.get(sid);
    a.load32(abs.string_len);
    a.set(len);
    a.e(&[0x05]);
    a.get(len);
    a.i32c(i32::from(abs.string_tag_slice));
    a.e(&[0x47]);
    a.br_if(br + 1);
    a.get(sid);
    a.load8(abs.string_slice_flags);
    a.i32c(64);
    a.e(&[0x71]);
    a.br_if(br + 1);
    a.get(sid);
    a.load32(abs.string_slice_parent);
    a.tee(inline);
    a.i32c(129);
    a.e(&[0x49]);
    a.br_if(br + 1);
    a.get(sid);
    a.load32(abs.string_slice_start);
    a.set(ptr);
    a.get(sid);
    a.load32(abs.string_view_len);
    a.set(len);
    a.abs32(abs.strings);
    a.get(inline);
    a.i32c(128);
    a.e(&[0x6B]);
    a.i32c(abs.string_stride as i32);
    a.e(&[0x6C, 0x6A]);
    a.tee(sid);
    a.load8(abs.string_tag);
    a.tee(inline);
    a.i32c(i32::from(abs.string_tag_long));
    a.e(&[0x46]);
    a.get(inline);
    a.i32c(i32::from(abs.string_tag_latin1));
    a.e(&[0x46, 0x72, 0x04, VOID]);
    a.get(sid);
    a.load32(abs.string_ptr);
    a.get(ptr);
    a.e(&[0x6A]);
    a.set(ptr);
    a.e(&[0x05]);
    // Tail-append strings wrap a `Slice { parent: BUFFER_PARENT, start: slot }` root.
    if abs.string_buf_stride != 0 {
        a.get(inline);
        a.i32c(i32::from(abs.string_tag_slice));
        a.e(&[0x47]);
        a.br_if(br + 2);
        a.get(sid);
        a.load32(abs.string_slice_parent);
        a.i32c(1);
        a.e(&[0x47]);
        a.br_if(br + 2);
        a.abs32(abs.string_buffers);
        a.get(sid);
        a.load32(abs.string_slice_start);
        a.i32c(abs.string_buf_stride as i32);
        a.e(&[0x6C, 0x6A]);
        a.load32(abs.string_buf_ptr);
        a.tee(sid);
        a.e(&[0x45]);
        a.br_if(br + 2);
        a.get(sid);
        a.get(ptr);
        a.e(&[0x6A]);
        a.set(ptr);
    } else {
        a.op1(0x0C, br + 2);
    }
    a.e(&[0x0B]);
    a.e(&[0x0B]);
    a.i32c(0);
    a.set(inline);
    a.e(&[0x0B, 0x0B]);
}
/// Pushes a byte of a flat Latin-1 string, or the inline byte when `inline` is 1.
fn emit_flat_byte(a: &mut Asm, ptr: u32, inline: u32, at: Option<u32>) {
    a.get(inline);
    a.e(&[0x04, I32]);
    a.get(ptr);
    a.e(&[0x05]);
    a.get(ptr);
    if let Some(at) = at {
        a.get(at);
        a.e(&[0x6A]);
    }
    a.load8(0);
    a.e(&[0x0B]);
}
/// `w_in(key, obj)` answers `key in obj` from the object caches inside Wasm.
pub(super) fn w_in(abs: &Abs) -> Func {
    let (key, obj) = (0, 1);
    let (addr, shape, entry, sid, off) = (2, 3, 4, 5, 6);
    let mut a = Asm::default();
    a.e(&[0x02, VOID]);
    a.get(obj);
    a.e(&[0x42, 47, 0x88, 0xA7]);
    a.i32c(OBJECT_BITS);
    a.e(&[0x47]);
    a.br_if(0);
    a.abs32(abs.cells_ptr);
    a.get(obj);
    a.e(&[0xA7, 0x41, 4, 0x74, 0x6A]);
    a.set(addr);
    a.get(addr);
    a.load8(26);
    a.i32c(i32::from(ObjectKind::Ordinary.as_u8()));
    a.e(&[0x47]);
    a.br_if(0);
    a.get(addr);
    a.load16(24);
    a.i32c(1 << 6);
    a.e(&[0x71]);
    a.br_if(0);
    a.get(addr);
    a.load32(8);
    a.br_if(0);
    a.get(addr);
    a.load32(0);
    a.tee(shape);
    a.i32c(6);
    a.e(&[0x49]);
    a.br_if(0);
    // String key.
    a.get(key);
    a.e(&[0x42, 48, 0x88, 0xA7]);
    a.i32c(0xFFFA);
    a.e(&[0x46, 0x04, VOID]);
    a.get(key);
    a.e(&[0xA7]);
    a.set(sid);
    named_slot(&mut a, shape, sid);
    a.e(&[0x41, 4, 0x74]);
    a.i32c(abs.named_cache as i32);
    a.e(&[0x6A]);
    a.set(entry);
    a.get(entry);
    a.load64(0);
    named_known(&mut a, shape, sid);
    a.e(&[0x52]);
    a.br_if(1);
    a.get(entry);
    a.load32(12);
    a.abs32(abs.gc_count);
    a.e(&[0x47]);
    a.br_if(1);
    a.get(entry);
    a.load32(8);
    a.tee(off);
    a.i32c(ABSENT_NAMED_OBJ);
    a.e(&[0x49, 0x04, VOID]);
    a.i32c(1);
    a.e(&[0x0F, 0x05]);
    a.get(addr);
    a.load32(4);
    a.e(&[0x45, 0x04, VOID]);
    a.i32c(0);
    a.e(&[0x0F, 0x0B]);
    if abs.object_proto != 0 {
        a.get(off);
        a.i32c(ABSENT_NAMED_OBJ);
        a.e(&[0x47]);
        a.br_if(2);
        a.get(addr);
        a.load32(4);
        a.i32c(abs.object_proto as i32);
        a.e(&[0x47]);
        a.br_if(2);
        a.abs64(abs.proto_epoch);
        a.abs64(abs.int_named_protos);
        a.e(&[0x51, 0x45]);
        a.br_if(2);
        a.i32c(0);
        a.e(&[0x0F]);
    }
    a.e(&[0x0B, 0x0B]);
    // Non-negative int key.
    a.get(key);
    a.i64c(TAG_INT32);
    a.e(&[0x54]);
    a.br_if(0);
    a.get(key);
    a.e(&[0xA7]);
    a.tee(sid);
    a.i32c(0);
    a.e(&[0x48]);
    a.br_if(0);
    a.get(shape);
    a.i32c(0x9E37_79B1u32 as i32);
    a.e(&[0x6C]);
    a.get(sid);
    a.i32c(0x85EB_CA6Bu32 as i32);
    a.e(&[0x6C, 0x73, 0x41, 24, 0x76, 0x41, 4, 0x74]);
    a.i32c(abs.int_named_cache as i32);
    a.e(&[0x6A]);
    a.set(entry);
    a.get(entry);
    a.load64(0);
    named_known(&mut a, shape, sid);
    a.e(&[0x52]);
    a.br_if(0);
    a.get(entry);
    a.load32(8);
    a.tee(off);
    a.i32c(ABSENT);
    a.e(&[0x49, 0x04, VOID]);
    a.i32c(1);
    a.e(&[0x0F, 0x05]);
    a.get(off);
    a.i32c(ABSENT);
    a.e(&[0x46, 0x04, VOID]);
    a.get(addr);
    a.load32(4);
    a.e(&[0x45, 0x04, VOID]);
    a.i32c(0);
    a.e(&[0x0F, 0x0B, 0x0B]);
    if abs.object_proto != 0 {
        a.get(off);
        a.i32c(-1);
        a.e(&[0x47]);
        a.br_if(1);
        a.get(addr);
        a.load32(4);
        a.i32c(abs.object_proto as i32);
        a.e(&[0x47]);
        a.br_if(1);
        a.abs64(abs.proto_epoch);
        a.abs64(abs.int_named_protos);
        a.e(&[0x51, 0x45]);
        a.br_if(1);
        a.i32c(0);
        a.e(&[0x0F]);
    }
    a.e(&[0x0B, 0x0B]);
    fallback(&mut a, "h_in");
    Func {
        params: vec![I64, I64],
        result: I32,
        locals: vec![I32, I32, I32, I32, I32],
        code: a.0,
        hints: Vec::new(),
    }
}
/// `w_get_private(closure, obj, upval)` reads a private field from the cache inside Wasm.
pub(super) fn w_get_private(abs: &Abs) -> Func {
    let (closure, obj, upval) = (0, 1, 2);
    let (addr, shape, entry, off, cap, val) = (3, 4, 5, 6, 7, 8);
    let mut a = Asm::default();
    a.e(&[0x02, VOID]);
    a.get(obj);
    a.e(&[0x42, 47, 0x88, 0xA7]);
    a.i32c(OBJECT_BITS);
    a.e(&[0x47]);
    a.br_if(0);
    a.abs32(abs.cells_ptr);
    a.get(obj);
    a.e(&[0xA7, 0x41, 4, 0x74, 0x6A]);
    a.set(addr);
    a.get(addr);
    a.load32(0);
    a.tee(shape);
    a.i32c(6);
    a.e(&[0x49]);
    a.br_if(0);
    a.get(closure);
    a.i32c(31);
    a.e(&[0x6C]);
    a.get(upval);
    a.i32c(17);
    a.e(&[0x6C, 0x73]);
    a.get(shape);
    a.e(&[0x73]);
    a.i32c(127);
    a.e(&[0x71, 0x41, 5, 0x74]);
    a.i32c(abs.private_cache as i32);
    a.e(&[0x6A]);
    a.set(entry);
    a.get(entry);
    a.load32(8);
    a.get(shape);
    a.e(&[0x47]);
    a.br_if(0);
    a.get(entry);
    a.load32(0);
    a.get(closure);
    a.e(&[0x47]);
    a.br_if(0);
    a.get(entry);
    a.load32(4);
    a.get(upval);
    a.e(&[0x47]);
    a.br_if(0);
    a.get(entry);
    a.load32(12);
    a.abs32(abs.gc_count);
    a.e(&[0x47]);
    a.br_if(0);
    a.get(entry);
    a.load32(16);
    a.set(off);
    a.get(addr);
    a.load8(27);
    a.set(cap);
    emit_read_slot(&mut a, abs, addr, off, cap, val);
    a.e(&[0x0B]);
    fallback3(&mut a, "h_get_private");
    Func {
        params: vec![I32, I64, I32],
        result: I64,
        locals: vec![I32, I32, I32, I32, I32, I64],
        code: a.0,
        hints: Vec::new(),
    }
}
/// Charges regex work against finite VM fuel; the work must fit the remaining fuel.
fn emit_charge_regex(a: &mut Asm, abs: &Abs, fuel: u32, work: u32) {
    a.get(fuel);
    a.i64c(u64::MAX);
    a.e(&[0x52, 0x04, VOID]);
    a.i32c(0);
    a.get(fuel);
    a.abs64(abs.regex_work_rem);
    a.get(work);
    a.e(&[0x7C, 0x42, 1, 0x88, 0x7D]);
    a.store64(abs.fuel);
    a.i32c(0);
    a.abs64(abs.regex_work_rem);
    a.get(work);
    a.e(&[0x7C, 0x42, 1, 0x83]);
    a.store64(abs.regex_work_rem);
    a.e(&[0x0B]);
}
/// `w_regexp_test(rx, input)` rejects an impossible match from the cache inside Wasm.
pub(super) fn w_regexp_test(abs: &Abs) -> Func {
    let (rx, input) = (0, 1);
    let (rx_raw, rx_addr, entry, sid, ptr, len, inline, b0) = (2, 3, 4, 5, 6, 7, 8, 9);
    let (fuel, work) = (10, 11);
    let mut a = Asm::default();
    a.e(&[0x02, VOID]);
    a.get(rx);
    a.e(&[0x42, 47, 0x88, 0xA7]);
    a.i32c(OBJECT_BITS);
    a.e(&[0x47]);
    a.br_if(0);
    // The cache entry is the cheapest bail: non-anchored regexes reject nothing.
    a.get(rx);
    a.e(&[0xA7]);
    a.tee(rx_raw);
    a.i32c(127);
    a.e(&[0x71, 0x41, 6, 0x74]);
    a.i32c(abs.rx_test_cache as i32);
    a.e(&[0x6A]);
    a.set(entry);
    a.get(entry);
    a.load32(44);
    a.br_if(0);
    a.get(entry);
    a.load32(8);
    a.get(rx_raw);
    a.e(&[0x47]);
    a.br_if(0);
    // Finite fuel at or below 64 falls back to the helper.
    a.abs64(abs.fuel);
    a.tee(fuel);
    a.i64c(64);
    a.e(&[0x58]);
    a.br_if(0);
    a.get(input);
    a.e(&[0x42, 48, 0x88, 0xA7]);
    a.i32c(0xFFFA);
    a.e(&[0x47]);
    a.br_if(0);
    a.get(rx_raw);
    a.e(&[0x41, 4, 0x74]);
    a.abs32(abs.cells_ptr);
    a.e(&[0x6A]);
    a.set(rx_addr);
    a.get(entry);
    a.load64(0);
    a.get(rx_addr);
    a.load64(0);
    a.e(&[0x52]);
    a.br_if(0);
    a.get(entry);
    a.load32(12);
    a.abs32(abs.gc_count);
    a.e(&[0x47]);
    a.br_if(0);
    a.get(entry);
    a.load64(16);
    a.abs64(abs.proto_epoch);
    a.e(&[0x52]);
    a.br_if(0);
    emit_flat_latin1(&mut a, abs, input, sid, ptr, len, inline, 2);
    a.get(len);
    a.get(entry);
    a.load32(40);
    a.e(&[0x49, 0x04, VOID]);
    // Long inputs bail under finite fuel; else charge 1 + (len >> 3).
    a.get(len);
    a.i32c(512);
    a.e(&[0x4B]);
    a.get(fuel);
    a.i64c(u64::MAX);
    a.e(&[0x52, 0x71]);
    a.br_if(1);
    a.get(len);
    a.i32c(3);
    a.e(&[0x76, 0xAD]);
    a.i64c(1);
    a.e(&[0x7C]);
    a.set(work);
    emit_charge_regex(&mut a, abs, fuel, work);
    a.i32c(0);
    a.e(&[0x0F, 0x0B]);
    a.get(len);
    a.e(&[0x04, VOID]);
    emit_flat_byte(&mut a, ptr, inline, None);
    a.tee(b0);
    a.i32c(128);
    a.e(&[0x49, 0x04, VOID]);
    // Only ASCII first bytes have a bit in `first_lo` or `first_hi`.
    a.get(b0);
    a.i32c(64);
    a.e(&[0x49, 0x04, I64]);
    a.get(entry);
    a.load64(24);
    a.e(&[0x05]);
    a.get(entry);
    a.load64(32);
    a.e(&[0x0B]);
    a.get(b0);
    a.i32c(63);
    a.e(&[0x71, 0xAD, 0x88]);
    a.i64c(1);
    a.e(&[0x83, 0x50, 0x04, VOID]);
    // A first-byte miss charges one regex work unit.
    a.i64c(1);
    a.set(work);
    emit_charge_regex(&mut a, abs, fuel, work);
    a.i32c(0);
    a.e(&[0x0F]);
    a.e(&[0x0B]);
    a.e(&[0x0B]);
    a.e(&[0x0B]);
    a.e(&[0x0B]);
    fallback(&mut a, "h_regexp_test");
    Func {
        params: vec![I64, I64],
        result: I32,
        locals: vec![I32, I32, I32, I32, I32, I32, I32, I32, I64, I64],
        code: a.0,
        hints: Vec::new(),
    }
}
/// `w_str_affix(this, pat, ends)` answers `startsWith` and `endsWith` inside Wasm.
pub(super) fn w_str_affix(abs: &Abs) -> Func {
    let (this, pat, ends) = (0, 1, 2);
    let (hay_ptr, hay_len, pat_ptr, pat_len, sid, base, i, hay_inline, pat_inline) =
        (3, 4, 5, 6, 7, 8, 9, 10, 11);
    let mut a = Asm::default();
    a.e(&[0x02, VOID]);
    a.get(this);
    a.e(&[0x42, 48, 0x88, 0xA7]);
    a.i32c(0xFFFA);
    a.e(&[0x47]);
    a.br_if(0);
    a.get(pat);
    a.e(&[0x42, 48, 0x88, 0xA7]);
    a.i32c(0xFFFA);
    a.e(&[0x47]);
    a.br_if(0);
    emit_flat_latin1(&mut a, abs, this, sid, hay_ptr, hay_len, hay_inline, 2);
    emit_flat_latin1(&mut a, abs, pat, sid, pat_ptr, pat_len, pat_inline, 2);
    // Empty pattern matches at either end.
    a.get(pat_len);
    a.e(&[0x45, 0x04, VOID]);
    a.i32c(1);
    a.e(&[0x0F, 0x0B]);
    a.get(pat_len);
    a.get(hay_len);
    a.e(&[0x4B, 0x04, VOID]);
    a.i32c(0);
    a.e(&[0x0F, 0x0B]);
    // Suffix compares start at `hay_len - pat_len`.
    a.get(ends);
    a.e(&[0x04, I32]);
    a.get(hay_len);
    a.get(pat_len);
    a.e(&[0x6B]);
    a.e(&[0x05]);
    a.i32c(0);
    a.e(&[0x0B]);
    a.set(base);
    a.get(hay_ptr);
    a.get(base);
    a.e(&[0x6A]);
    a.set(hay_ptr);
    a.i32c(0);
    a.set(i);
    a.e(&[0x03, VOID]);
    emit_flat_byte(&mut a, hay_ptr, hay_inline, Some(i));
    emit_flat_byte(&mut a, pat_ptr, pat_inline, Some(i));
    a.e(&[0x47, 0x04, VOID]);
    a.i32c(0);
    a.e(&[0x0F, 0x0B]);
    a.get(i);
    a.e(&[0x41, 1, 0x6A]);
    a.tee(i);
    a.get(pat_len);
    a.e(&[0x49, 0x0D, 0]);
    a.e(&[0x0B]);
    a.i32c(1);
    a.e(&[0x0F]);
    a.e(&[0x0B]);
    fallback3(&mut a, "h_str_affix");
    Func {
        params: vec![I64, I64, I32],
        result: I32,
        locals: vec![I32; 9],
        code: a.0,
        hints: Vec::new(),
    }
}
/// `w_str_index_of(this, pat, from)` searches a string inside Wasm.
pub(super) fn w_str_index_of(abs: &Abs) -> Func {
    let (this, pat, from) = (0, 1, 2);
    let (hay_ptr, hay_len, pat_ptr, pat_len, sid, hay_inline, pat_inline) = (3, 4, 5, 6, 7, 8, 9);
    let (start, limit, i, first_b, last_off, last_b, j) = (10, 11, 12, 13, 14, 15, 16);
    let (res, fuel, total) = (17, 18, 19);
    let (mask, simd_end, needle_vec) = (20, 21, 22);
    let mut a = Asm::default();
    a.e(&[0x02, VOID]);
    a.abs64(abs.fuel);
    a.set(fuel);
    a.get(this);
    a.e(&[0x42, 48, 0x88, 0xA7]);
    a.i32c(0xFFFA);
    a.e(&[0x47]);
    a.br_if(0);
    a.get(pat);
    a.e(&[0x42, 48, 0x88, 0xA7]);
    a.i32c(0xFFFA);
    a.e(&[0x47]);
    a.br_if(0);
    emit_flat_latin1(&mut a, abs, this, sid, hay_ptr, hay_len, hay_inline, 2);
    emit_flat_latin1(&mut a, abs, pat, sid, pat_ptr, pat_len, pat_inline, 2);
    // Finite fuel runs short strings only; longer or low fuel asks the helper.
    a.get(fuel);
    a.i64c(u64::MAX);
    a.e(&[0x52, 0x04, VOID]);
    a.get(fuel);
    a.i64c(256);
    a.e(&[0x58]);
    a.br_if(1);
    a.get(hay_len);
    a.i32c(4096);
    a.e(&[0x4B]);
    a.br_if(1);
    a.e(&[0x0B]);
    // Search exits branch here with the found index or -1.
    a.e(&[0x02, I32]);
    // Clamp `from` to `0..=hay_len`.
    a.get(from);
    a.i32c(0);
    a.e(&[0x48, 0x04, VOID]);
    a.i32c(0);
    a.set(start);
    a.e(&[0x05]);
    a.get(from);
    a.get(hay_len);
    a.e(&[0x4B, 0x04, VOID]);
    a.get(hay_len);
    a.set(start);
    a.e(&[0x05]);
    a.get(from);
    a.set(start);
    a.e(&[0x0B, 0x0B]);
    // Empty pattern is found at `start`.
    a.get(pat_len);
    a.e(&[0x45, 0x04, VOID]);
    a.get(start);
    a.op1(0x0C, 1);
    a.e(&[0x0B]);
    // Pattern longer than the rest is absent.
    a.get(pat_len);
    a.get(hay_len);
    a.get(start);
    a.e(&[0x6B, 0x4B, 0x04, VOID]);
    a.i32c(-1);
    a.op1(0x0C, 1);
    a.e(&[0x0B]);
    a.get(hay_len);
    a.get(pat_len);
    a.e(&[0x6B]);
    a.set(limit);
    emit_flat_byte(&mut a, pat_ptr, pat_inline, None);
    a.set(first_b);
    // One-byte pattern.
    a.get(pat_len);
    a.i32c(1);
    a.e(&[0x46, 0x04, VOID]);
    a.get(start);
    a.set(i);
    // Long dynamic haystacks scan 16 bytes per iteration with SIMD.
    a.get(hay_inline);
    a.e(&[0x45]);
    a.get(limit);
    a.get(start);
    a.e(&[0x6B]);
    a.i32c(15);
    a.e(&[0x4F, 0x71, 0x04, VOID]);
    a.get(hay_len);
    a.i32c(16);
    a.e(&[0x6B]);
    a.set(simd_end);
    a.get(first_b);
    a.e(&[0xFD, 0x0F]);
    a.set(needle_vec);
    a.e(&[0x03, VOID]);
    a.get(hay_ptr);
    a.get(i);
    a.e(&[0x6A]);
    a.e(&[0xFD, 0x00, 0x00, 0x00]);
    a.get(needle_vec);
    a.e(&[0xFD, 0x23, 0xFD, 0x64]);
    a.tee(mask);
    a.e(&[0x04, VOID]);
    a.get(i);
    a.get(mask);
    a.e(&[0x68, 0x6A]);
    a.op1(0x0C, 4);
    a.e(&[0x0B]);
    a.get(i);
    a.i32c(16);
    a.e(&[0x6A]);
    a.tee(i);
    a.get(simd_end);
    a.e(&[0x4D, 0x0D, 0]);
    a.e(&[0x0B]);
    // No scalar tail when the loop consumed the last byte.
    a.get(i);
    a.get(limit);
    a.e(&[0x4D, 0x0D, 0]);
    a.i32c(-1);
    a.op1(0x0C, 2);
    a.e(&[0x0B]);
    a.e(&[0x03, VOID]);
    emit_flat_byte(&mut a, hay_ptr, hay_inline, Some(i));
    a.get(first_b);
    a.e(&[0x46, 0x04, VOID]);
    a.get(i);
    a.op1(0x0C, 3);
    a.e(&[0x0B]);
    a.get(i);
    a.e(&[0x41, 1, 0x6A]);
    a.tee(i);
    a.get(limit);
    a.e(&[0x4D, 0x0D, 0]);
    a.e(&[0x0B]);
    a.i32c(-1);
    a.op1(0x0C, 1);
    a.e(&[0x0B]);
    // Long multi-byte searches hand off to the helper's SIMD scan.
    a.get(hay_len);
    a.i32c(128);
    a.e(&[0x4B]);
    a.br_if(1);
    // Longer patterns: both strings are dynamic here, static ones have at most one byte.
    a.get(pat_len);
    a.i32c(1);
    a.e(&[0x6B]);
    a.set(last_off);
    a.get(pat_ptr);
    a.get(last_off);
    a.e(&[0x6A]);
    a.load8(0);
    a.set(last_b);
    a.get(start);
    a.set(i);
    a.e(&[0x03, VOID]);
    a.get(hay_ptr);
    a.get(i);
    a.e(&[0x6A]);
    a.load8(0);
    a.get(first_b);
    a.e(&[0x46, 0x04, VOID]);
    a.get(hay_ptr);
    a.get(i);
    a.e(&[0x6A]);
    a.get(last_off);
    a.e(&[0x6A]);
    a.load8(0);
    a.get(last_b);
    a.e(&[0x46, 0x04, VOID]);
    a.i32c(1);
    a.set(j);
    a.e(&[0x02, VOID]);
    a.e(&[0x03, VOID]);
    a.get(j);
    a.get(last_off);
    a.e(&[0x4F, 0x04, VOID]);
    a.get(i);
    a.op1(0x0C, 6);
    a.e(&[0x0B]);
    a.get(hay_ptr);
    a.get(i);
    a.e(&[0x6A]);
    a.get(j);
    a.e(&[0x6A]);
    a.load8(0);
    a.get(pat_ptr);
    a.get(j);
    a.e(&[0x6A]);
    a.load8(0);
    a.e(&[0x47, 0x04, VOID]);
    a.op1(0x0C, 2);
    a.e(&[0x0B]);
    a.get(j);
    a.e(&[0x41, 1, 0x6A]);
    a.set(j);
    a.op1(0x0C, 0);
    a.e(&[0x0B]);
    a.e(&[0x0B]);
    a.e(&[0x0B]);
    a.e(&[0x0B]);
    a.get(i);
    a.e(&[0x41, 1, 0x6A]);
    a.tee(i);
    a.get(limit);
    a.e(&[0x4D, 0x0D, 0]);
    a.e(&[0x0B]);
    a.i32c(-1);
    a.op1(0x0C, 0);
    a.e(&[0x0B]);
    // Charge work from the match span against the finite fuel budget.
    a.tee(res);
    a.i32c(0);
    a.e(&[0x4E, 0x04, I64]);
    a.get(res);
    a.get(pat_len);
    a.e(&[0x6A]);
    a.get(start);
    a.e(&[0x4B, 0x04, I32]);
    a.get(res);
    a.get(pat_len);
    a.e(&[0x6A]);
    a.get(start);
    a.e(&[0x6B]);
    a.e(&[0x05]);
    a.i32c(0);
    a.e(&[0x0B, 0xAD]);
    a.e(&[0x05]);
    a.get(hay_len);
    a.get(start);
    a.e(&[0x4B, 0x04, I32]);
    a.get(hay_len);
    a.get(start);
    a.e(&[0x6B]);
    a.e(&[0x05]);
    a.i32c(0);
    a.e(&[0x0B, 0xAD]);
    a.e(&[0x0B]);
    a.set(total);
    a.get(fuel);
    a.i64c(u64::MAX);
    a.e(&[0x52, 0x04, VOID]);
    a.i32c(0);
    a.abs64(abs.work_rem);
    a.get(total);
    a.e(&[0x7C]);
    a.tee(total);
    a.i64c(31);
    a.e(&[0x83]);
    a.store64(abs.work_rem);
    a.i32c(0);
    a.get(fuel);
    a.get(total);
    a.i64c(5);
    a.e(&[0x88, 0x7D]);
    a.store64(abs.fuel);
    a.e(&[0x0B]);
    a.get(res);
    a.e(&[0x0F]);
    a.e(&[0x0B]);
    fallback3(&mut a, "h_str_index_of");
    Func {
        params: vec![I64, I64, I32],
        result: I32,
        locals: vec![
            I32, I32, I32, I32, I32, I32, I32, I32, I32, I32, I32, I32, I32, I32, I32, I64, I64,
            I32, I32, V128,
        ],
        code: a.0,
        hints: Vec::new(),
    }
}
/// `w_array_index_of(arr, needle, from, includes)` searches a dense packed array inside Wasm.
pub(super) fn w_array_index_of(abs: &Abs, el: &ElementsLayout) -> Func {
    let (arr, needle, from) = (0, 1, 2);
    let (addr, eid, rec, len, start, data, i, sid) = (4, 5, 6, 7, 8, 9, 10, 11);
    let (n_ptr, n_len, n_inline, e_ptr, e_len, e_inline, j, res) = (12, 13, 14, 15, 16, 17, 18, 19);
    let (s64, fuel, work, v) = (20, 21, 22, 23);
    let tag = 24;
    let mut a = Asm::default();
    a.e(&[0x02, VOID]);
    // Only an object receiver and a string needle are handled here.
    a.get(arr);
    a.e(&[0x42, 47, 0x88, 0xA7]);
    a.i32c(OBJECT_BITS);
    a.e(&[0x47]);
    a.br_if(0);
    a.get(needle);
    a.e(&[0x42, 48, 0x88, 0xA7]);
    a.i32c(0xFFFA);
    a.e(&[0x47]);
    a.br_if(0);
    a.abs32(abs.cells_ptr);
    a.get(arr);
    a.e(&[0xA7, 0x41, 4, 0x74, 0x6A]);
    a.set(addr);
    a.get(addr);
    a.load8(26);
    a.i32c(i32::from(ObjectKind::Array.as_u8()));
    a.e(&[0x47]);
    a.br_if(0);
    a.get(addr);
    a.load32(0);
    a.i32c(5);
    a.e(&[0x47]);
    a.br_if(0);
    a.get(addr);
    a.load32(8);
    a.tee(eid);
    a.e(&[0x45, 0x04, VOID]);
    a.i32c(-1);
    a.e(&[0x0F, 0x0B]);
    a.abs32(abs.elements_slots);
    a.get(eid);
    a.i32c(abs.elements_stride as i32);
    a.e(&[0x6C, 0x6A]);
    a.set(rec);
    a.get(rec);
    a.load8(el.tag);
    a.tee(tag);
    a.i32c(el.values as i32);
    a.e(&[0x46]);
    a.get(tag);
    a.i32c(el.inline_val as i32);
    a.e(&[0x46, 0x72, 0x45]);
    a.br_if(0);
    a.get(rec);
    a.load32(el.len);
    a.i32c(1);
    a.get(tag);
    a.i32c(el.values as i32);
    a.e(&[0x46, 0x1B]);
    a.tee(len);
    a.e(&[0x45, 0x04, VOID]);
    a.i32c(-1);
    a.e(&[0x0F, 0x0B]);
    // Finite fuel searches short arrays only, otherwise asks the helper.
    a.abs64(abs.fuel);
    a.set(fuel);
    a.get(fuel);
    a.i64c(u64::MAX);
    a.e(&[0x52, 0x04, VOID]);
    a.get(fuel);
    a.i64c(256);
    a.e(&[0x58]);
    a.br_if(1);
    a.get(len);
    a.i32c(4096);
    a.e(&[0x4B]);
    a.br_if(1);
    a.e(&[0x0B]);
    // Negative `from` counts from the end, computed in i64 so `i32::MIN` is safe.
    a.get(from);
    a.i32c(0);
    a.e(&[0x48, 0x04, VOID]);
    a.get(len);
    a.e(&[0xAD]);
    a.get(from);
    a.e(&[0xAC, 0x7C]);
    a.set(s64);
    a.get(s64);
    a.i64c(0);
    a.e(&[0x53, 0x04, VOID]);
    a.i32c(0);
    a.set(start);
    a.e(&[0x05]);
    a.get(s64);
    a.e(&[0xA7]);
    a.set(start);
    a.e(&[0x0B]);
    a.e(&[0x05]);
    a.get(from);
    a.set(start);
    a.e(&[0x0B]);
    a.get(start);
    a.get(len);
    a.e(&[0x4F, 0x04, VOID]);
    a.i32c(-1);
    a.e(&[0x0F, 0x0B]);
    emit_flat_latin1(&mut a, abs, needle, sid, n_ptr, n_len, n_inline, 2);
    a.get(rec);
    a.load32(el.ptr);
    a.get(rec);
    a.i32c(el.inline_val_data as i32);
    a.e(&[0x6A]);
    a.get(tag);
    a.i32c(el.values as i32);
    a.e(&[0x46, 0x1B]);
    a.set(data);
    a.get(start);
    a.set(i);
    // Search exits branch here with the found index or -1.
    a.e(&[0x02, I32]);
    a.e(&[0x03, VOID]);
    a.get(i);
    a.get(len);
    a.e(&[0x4F, 0x04, VOID]);
    a.i32c(-1);
    a.op1(0x0C, 2);
    a.e(&[0x0B]);
    a.get(data);
    a.get(i);
    a.e(&[0x41, 3, 0x74, 0x6A]);
    a.load64(0);
    a.set(v);
    // A hole leaves the answer to the helper, which reports -2.
    a.get(v);
    a.i64c(Value::EMPTY.to_bits());
    a.e(&[0x51]);
    a.br_if(2);
    a.get(v);
    a.get(needle);
    a.e(&[0x51, 0x04, VOID]);
    a.get(i);
    a.op1(0x0C, 2);
    a.e(&[0x0B]);
    // Only string elements need a content comparison.
    a.get(v);
    a.e(&[0x42, 48, 0x88, 0xA7]);
    a.i32c(0xFFFA);
    a.e(&[0x46, 0x04, VOID]);
    emit_flat_latin1(&mut a, abs, v, sid, e_ptr, e_len, e_inline, 5);
    a.get(e_len);
    a.get(n_len);
    a.e(&[0x46, 0x04, VOID]);
    a.get(n_len);
    a.e(&[0x45, 0x04, VOID]);
    a.get(i);
    a.op1(0x0C, 4);
    a.e(&[0x0B]);
    a.get(n_len);
    a.i32c(1);
    a.e(&[0x46, 0x04, VOID]);
    emit_flat_byte(&mut a, e_ptr, e_inline, None);
    emit_flat_byte(&mut a, n_ptr, n_inline, None);
    a.e(&[0x46, 0x04, VOID]);
    a.get(i);
    a.op1(0x0C, 5);
    a.e(&[0x0B]);
    a.e(&[0x05]);
    // Longer equal-length strings are dynamic, so bytes are at the pointers.
    a.i32c(0);
    a.set(j);
    a.e(&[0x02, VOID]);
    a.e(&[0x03, VOID]);
    a.get(j);
    a.get(n_len);
    a.e(&[0x4F, 0x04, VOID]);
    a.get(i);
    a.op1(0x0C, 7);
    a.e(&[0x0B]);
    a.get(e_ptr);
    a.get(j);
    a.e(&[0x6A]);
    a.load8(0);
    a.get(n_ptr);
    a.get(j);
    a.e(&[0x6A]);
    a.load8(0);
    a.e(&[0x47, 0x04, VOID]);
    a.op1(0x0C, 2);
    a.e(&[0x0B]);
    a.get(j);
    a.e(&[0x41, 1, 0x6A]);
    a.set(j);
    a.op1(0x0C, 0);
    a.e(&[0x0B]);
    a.e(&[0x0B]);
    a.e(&[0x0B]);
    a.e(&[0x0B]);
    a.e(&[0x0B]);
    a.get(i);
    a.e(&[0x41, 1, 0x6A]);
    a.tee(i);
    a.get(len);
    a.e(&[0x49, 0x0D, 0]);
    a.e(&[0x0B]);
    a.i32c(-1);
    a.e(&[0x0B]);
    a.set(res);
    // Charge the scanned span like `h_array_index_of`, in 32-unit steps.
    a.get(len);
    a.get(start);
    a.e(&[0x6B, 0xAD]);
    a.set(work);
    a.get(fuel);
    a.i64c(u64::MAX);
    a.e(&[0x52, 0x04, VOID]);
    a.i32c(0);
    a.abs64(abs.work_rem);
    a.get(work);
    a.e(&[0x7C]);
    a.tee(work);
    a.i64c(31);
    a.e(&[0x83]);
    a.store64(abs.work_rem);
    a.i32c(0);
    a.get(fuel);
    a.get(work);
    a.i64c(5);
    a.e(&[0x88, 0x7D]);
    a.store64(abs.fuel);
    a.e(&[0x0B]);
    a.get(res);
    a.e(&[0x0F, 0x0B]);
    fallback4(&mut a, "h_array_index_of");
    Func {
        params: vec![I64, I64, I32, I32],
        result: I32,
        locals: vec![
            I32, I32, I32, I32, I32, I32, I32, I32, I32, I32, I32, I32, I32, I32, I32, I32, I64,
            I64, I64, I64, I32,
        ],
        code: a.0,
        hints: Vec::new(),
    }
}
/// The number of a helper's type in the module, which entry points can share.
fn type_of_helper(name: &str) -> u32 {
    let mut types: Vec<(&[u8], &[u8])> = Vec::new();
    for &(helper, params, result) in HELPERS {
        if !types.contains(&(params, result)) {
            types.push((params, result));
        }
        if helper == name {
            let at = types.iter().position(|&t| t == (params, result));
            return at.expect("just added") as u32;
        }
    }
    panic!("no helper {name}")
}
