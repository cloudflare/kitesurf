// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Register VM unit tests: frames, dispatch, calls, ICs, upvalues, exceptions, GC.

use crate::compiler::bytecode::{
    encode_abc, encode_abci, encode_abx, ChunkBody, ChunkFlags, ExceptionHandler, ExtOp, IcKind,
    InlineCache, Opcode, PrimKind, UpvalueDesc,
};
use crate::error::{ErrorKind, JsError};
use crate::heap::{ElementsKind, ObjHeader, SlabClass};
use crate::host::{HostHandle, HostHooks};
use crate::shape::PropertyFlags;
use crate::value::{ShapeId, Value};

use super::*;

#[path = "async_upvalue_tests.rs"]
mod async_upvalue_tests;
#[path = "builtin_call_tests.rs"]
mod builtin_call_tests;
#[path = "float32_element_tests.rs"]
mod float32_element_tests;

#[path = "for_in_tests.rs"]
mod for_in_tests;

#[path = "lazy_prototype_tests.rs"]
mod lazy_prototype_tests;
#[path = "operand_root_tests.rs"]
mod operand_root_tests;

struct TestHost {
    get_value: Value,
    last_atom: Option<crate::atom::Atom>,
    last_idx: Option<u32>,
    last_value: Option<Value>,
    calls: u32,
}

impl Default for TestHost {
    fn default() -> Self {
        Self {
            get_value: Value::from_i32(77),
            last_atom: None,
            last_idx: None,
            last_value: None,
            calls: 0,
        }
    }
}

impl HostHooks<Vm> for TestHost {
    fn host_get_prop(
        &mut self,
        _vm: &mut Vm,
        _h: HostHandle,
        _recv: Value,
        key: crate::atom::Atom,
    ) -> Result<Value, JsError> {
        self.last_atom = Some(key);
        Ok(self.get_value)
    }

    fn host_get_elem(&mut self, _vm: &mut Vm, _h: HostHandle, idx: u32) -> Result<Value, JsError> {
        self.last_idx = Some(idx);
        Ok(self.get_value)
    }

    fn host_set_elem(
        &mut self,
        _vm: &mut Vm,
        _h: HostHandle,
        idx: u32,
        val: Value,
    ) -> Result<bool, JsError> {
        self.last_idx = Some(idx);
        self.last_value = Some(val);
        Ok(true)
    }

    fn host_call(
        &mut self,
        _vm: &mut Vm,
        _h: HostHandle,
        _this: Value,
        args: &[Value],
    ) -> Result<Value, JsError> {
        self.calls += 1;
        if let Some(first) = args.first() {
            return Ok(*first);
        }
        Ok(self.get_value)
    }
}

fn body(max_regs: u16, code: Vec<u32>) -> ChunkBody {
    ChunkBody {
        max_regs,
        code,
        ..ChunkBody::default()
    }
}

fn run(vm: &mut Vm, chunk: ChunkId, this: Value, host: &mut TestHost) -> Result<Value, JsError> {
    vm.execute_chunk(chunk, this, &[], host)
}

fn native_add(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let left = args.first().and_then(|value| value.as_i32()).unwrap_or(0);
    let right = args.get(1).and_then(|value| value.as_i32()).unwrap_or(0);
    Ok(Value::from_i32(left + right))
}

fn native_collect(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let _ = vm.collect_garbage(host);
    Ok(args.first().copied().unwrap_or(Value::UNDEFINED))
}

fn native_panic(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    panic!("native panic for unwind guard test")
}

#[test]
fn call_frame_is_24_bytes_and_cold_table_untouched() {
    assert_eq!(core::mem::size_of::<CallFrame>(), 24);
    let mut vm = Vm::new();
    let mut host = TestHost::default();
    let mut chunk = body(
        2,
        vec![
            encode_abx(Opcode::LoadSmi, 0, 7),
            encode_abx(Opcode::Return, 0, 0),
        ],
    );
    chunk.param_count = 0;
    let id = vm.register_chunk(chunk);
    let result = run(&mut vm, id, Value::UNDEFINED, &mut host).expect("chunk runs");
    assert_eq!(result, Value::from_i32(7));
    assert!(vm.cold_frames.is_empty());
    assert!(vm.frames.is_empty());
    assert_eq!(vm.active_frames, 0);
}

#[test]
fn arithmetic_ops_and_negative_zero_behave() {
    let mut vm = Vm::new();
    let mut host = TestHost::default();
    let code = vec![
        encode_abx(Opcode::LoadSmi, 0, 7),
        encode_abx(Opcode::LoadSmi, 1, 5),
        encode_abc(Opcode::Add, 2, 0, 1),
        encode_abc(Opcode::Mul, 3, 2, 1),
        encode_abci(Opcode::AddIntImm, 4, 3, 10),
        encode_abc(Opcode::Sub, 5, 4, 0),
        encode_abc(Opcode::BitXor, 6, 5, 1),
        encode_abx(Opcode::Return, 6, 0),
    ];
    let id = vm.register_chunk(body(8, code));
    let result = run(&mut vm, id, Value::UNDEFINED, &mut host).expect("arithmetic");
    let expected = ((7 + 5) * 5 + 10 - 7) ^ 5;
    assert_eq!(result, Value::from_i32(expected));

    let zero_code = vec![
        encode_abx(Opcode::LoadSmi, 0, 0),
        encode_abx(Opcode::LoadSmi, 1, 0xFFFF),
        encode_abc(Opcode::Mul, 2, 0, 1),
        encode_abx(Opcode::Return, 2, 0),
    ];
    let zero_id = vm.register_chunk(body(3, zero_code));
    let negative_zero = run(&mut vm, zero_id, Value::UNDEFINED, &mut host).expect("zero mul");
    assert!(negative_zero.is_f64());
    assert_eq!(negative_zero.as_f64_unchecked(), 0.0);
    assert!(negative_zero.as_f64_unchecked().is_sign_negative());

    let string_left = Value::from_string(vm.heap.strings.intern_str("a"));
    let string_right = Value::from_string(vm.heap.strings.intern_str("b"));
    let mut concat = body(
        3,
        vec![
            encode_abx(Opcode::LoadConst, 0, 0),
            encode_abx(Opcode::LoadConst, 1, 1),
            encode_abc(Opcode::Add, 2, 0, 1),
            encode_abx(Opcode::Return, 2, 0),
        ],
    );
    concat.consts = vec![string_left, string_right];
    let concat_id = vm.register_chunk(concat);
    let joined = run(&mut vm, concat_id, Value::UNDEFINED, &mut host).expect("concat");
    let text = vm
        .heap
        .strings
        .to_rust_string_lossy(joined.as_string().expect("string"));
    assert_eq!(text, "ab");
}

#[test]
fn loops_keep_yielding_for_tier_up_and_resume() {
    let mut vm = Vm::new();
    let mut host = TestHost::default();
    vm.tier_up.threshold = 8;
    let code = vec![
        encode_abx(Opcode::LoadSmi, 0, 0),
        encode_abx(Opcode::LoadSmi, 1, 0),
        encode_abx(Opcode::LoadSmi, 2, 10_000),
        encode_abci(Opcode::AddIntImm, 0, 0, 1),
        encode_abci(Opcode::AddIntImm, 1, 1, 1),
        encode_abc(Opcode::Lt, 3, 1, 2),
        encode_abx(Opcode::JmpIfTrue, 3, 0xFFFC),
        encode_abx(Opcode::Return, 0, 0),
    ];
    let id = vm.register_chunk(body(4, code));
    let result = run(&mut vm, id, Value::UNDEFINED, &mut host).expect("loop");
    assert_eq!(result, Value::from_i32(10_000));
    assert_eq!(vm.tier_up_yields, 10);
    assert_eq!(TierUpState::default().threshold, 4096);
    for _ in 0..40 {
        vm.tier_up.lengthen();
    }
    assert_eq!(vm.tier_up.threshold, MAX_TIER_UP_INTERVAL);
}

#[test]
fn overlapping_js_call_and_return_windows() {
    let mut vm = Vm::new();
    let mut host = TestHost::default();
    let mut child = body(
        4,
        vec![
            encode_abc(Opcode::Add, 3, 1, 2),
            encode_abx(Opcode::Return, 3, 0),
        ],
    );
    child.param_count = 2;
    child.flags = ChunkFlags(ChunkFlags::STRICT);
    let child_id = vm.register_chunk(child);
    let mut main = body(
        4,
        vec![
            0,
            0,
            encode_abx(Opcode::LoadPrim, 1, PrimKind::Undefined as u16),
            encode_abx(Opcode::LoadSmi, 2, 10),
            encode_abx(Opcode::LoadSmi, 3, 20),
            encode_abc(Opcode::Call, 0, 2, 0),
            encode_abx(Opcode::Return, 0, 0),
        ],
    );
    main.child_chunks.push(child_id);
    let closure = encode_ext(ExtOp::NewClosure, 0, 0);
    main.code[0] = closure[0];
    main.code[1] = closure[1];
    let id = vm.register_chunk(main);
    let result = run(&mut vm, id, Value::UNDEFINED, &mut host).expect("call");
    assert_eq!(result, Value::from_i32(30));
    assert!(vm.cold_frames.is_empty());
    assert!(vm.open_upvals.is_empty());
}

#[test]
fn construct_window_supplies_new_instance_and_returns_it() {
    let mut vm = Vm::new();
    let mut host = TestHost::default();
    let mut ctor = body(
        5,
        vec![
            encode_abx(Opcode::LoadSmi, 1, 42),
            encode_abc(Opcode::SetPropIc, 0, 1, 0),
            encode_abx(Opcode::Return, 0, 0),
        ],
    );
    ctor.param_count = 1;
    let atom_value = vm.intern("value");
    ctor.ics.push(InlineCache::new(atom_value));
    let ctor_id = vm.register_chunk(ctor);
    let mut main = body(
        4,
        vec![
            0,
            0,
            encode_abx(Opcode::LoadSmi, 1, 7),
            encode_abc(Opcode::Construct, 0, 1, 0),
            encode_abx(Opcode::Return, 0, 0),
        ],
    );
    main.child_chunks.push(ctor_id);
    let closure = encode_ext(ExtOp::NewClosure, 0, 0);
    main.code[0] = closure[0];
    main.code[1] = closure[1];
    let id = vm.register_chunk(main);
    let result = run(&mut vm, id, Value::UNDEFINED, &mut host).expect("construct");
    let object = result.as_object().expect("instance");
    let value = crate::vm::get_property(&mut vm, &mut host, result, atom_value).expect("get value");
    assert_eq!(value, Value::from_i32(42));
    assert!(vm.heap.is_live(object));
    assert!(vm.cold_frames.is_empty());
}

#[test]
fn recursion_past_1024_throws_range_error() {
    let mut vm = Vm::new();
    let mut host = TestHost::default();
    let rec_atom = vm.intern("rec");
    let mut child = body(
        2,
        vec![
            encode_abx(Opcode::GetGlobalIc, 0, 0),
            encode_abx(Opcode::LoadPrim, 1, PrimKind::Undefined as u16),
            encode_abc(Opcode::Call, 0, 0, 0),
            encode_abx(Opcode::Return, 0, 0),
        ],
    );
    child.atoms.push(rec_atom);
    let child_id = vm.register_chunk(child);
    let mut main = body(
        2,
        vec![
            0,
            0,
            0,
            0,
            encode_abx(Opcode::LoadPrim, 1, PrimKind::Undefined as u16),
            encode_abc(Opcode::Call, 0, 0, 0),
            encode_abx(Opcode::Return, 0, 0),
        ],
    );
    main.atoms.push(rec_atom);
    main.child_chunks.push(child_id);
    let closure = encode_ext(ExtOp::NewClosure, 0, 0);
    let declare = encode_ext(ExtOp::SetGlobalIc, 0, 0);
    main.code[0] = closure[0];
    main.code[1] = closure[1];
    main.code[2] = declare[0];
    main.code[3] = declare[1];
    let id = vm.register_chunk(main);
    let error = run(&mut vm, id, Value::UNDEFINED, &mut host).expect_err("recursion error");
    assert_eq!(error.kind, ErrorKind::RangeError);
    assert!(error.message.contains("Maximum call stack"));
    assert!(vm.frames.len() <= MAX_CALL_DEPTH);
}

#[test]
fn try_catch_captures_thrown_value() {
    let mut vm = Vm::new();
    let mut host = TestHost::default();
    let mut code = vec![encode_abx(Opcode::LoadSmi, 0, 1)];
    code.extend_from_slice(&encode_ext(ExtOp::Throw, 0, 0));
    code.push(encode_abx(Opcode::LoadSmi, 1, 99));
    code.push(encode_abx(Opcode::Return, 1, 0));
    let mut chunk = body(3, code);
    chunk.handlers.push(ExceptionHandler {
        try_start: 0,
        try_end: 3,
        handler_pc: 4,
        catch_reg: 1,
        is_finally: false,
    });
    let id = vm.register_chunk(chunk);
    let result = run(&mut vm, id, Value::UNDEFINED, &mut host).expect("caught");
    assert_eq!(result, Value::from_i32(1));
}

#[test]
fn finally_handler_rethrows_original_completion() {
    let mut vm = Vm::new();
    let mut host = TestHost::default();
    let mut code = vec![encode_abx(Opcode::LoadSmi, 0, 42)];
    code.extend_from_slice(&encode_ext(ExtOp::Throw, 0, 0));
    code.push(encode_abx(Opcode::LoadSmi, 2, 5));
    code.push(encode_abx(Opcode::LoadPrim, 1, PrimKind::Undefined as u16));
    code.extend_from_slice(&encode_ext(ExtOp::Throw, 1, 0));
    let mut chunk = body(3, code);
    chunk.handlers.push(ExceptionHandler {
        try_start: 0,
        try_end: 3,
        handler_pc: 3,
        catch_reg: 1,
        is_finally: true,
    });
    let id = vm.register_chunk(chunk);
    let error = run(&mut vm, id, Value::UNDEFINED, &mut host).expect_err("rethrows");
    assert_eq!(error.kind, ErrorKind::Error);
    assert!(
        error.message.contains("i32(42)"),
        "message was {}",
        error.message
    );
}

#[test]
fn upvalues_stay_open_across_calls_then_close() {
    let mut vm = Vm::new();
    let mut host = TestHost::default();
    let mut child = body(
        3,
        vec![
            encode_abx(Opcode::GetUpval, 0, 0),
            encode_abx(Opcode::LoadSmi, 1, 5),
            encode_abc(Opcode::Add, 2, 0, 1),
            encode_abx(Opcode::SetUpval, 2, 0),
            encode_abx(Opcode::Return, 2, 0),
        ],
    );
    child.upvalues.push(UpvalueDesc {
        is_local: true,
        index: 0,
    });
    let child_id = vm.register_chunk(child);
    let mut main = body(
        6,
        vec![
            encode_abx(Opcode::LoadSmi, 0, 10),
            0,
            0,
            encode_abx(Opcode::Mov, 1, 2),
            encode_abx(Opcode::LoadPrim, 3, PrimKind::Undefined as u16),
            encode_abc(Opcode::Call, 2, 0, 0),
            encode_abx(Opcode::Mov, 2, 1),
            encode_abx(Opcode::LoadPrim, 3, PrimKind::Undefined as u16),
            encode_abc(Opcode::Call, 2, 0, 0),
            encode_abx(Opcode::Return, 2, 0),
        ],
    );
    main.child_chunks.push(child_id);
    let closure = encode_ext(ExtOp::NewClosure, 2, 0);
    main.code[1] = closure[0];
    main.code[2] = closure[1];
    let id = vm.register_chunk(main);
    let result = run(&mut vm, id, Value::UNDEFINED, &mut host).expect("upvalue calls");
    assert_eq!(result, Value::from_i32(20));
    assert!(vm.open_upvals.is_empty());
    assert_eq!(vm.open_upvals_top, 0);
}

#[test]
fn get_prop_ic_own_inline_overflow_transition_and_proto() {
    let mut vm = Vm::new();
    let mut host = TestHost::default();
    let atom_x = vm.intern("x");
    let atom_m = vm.intern("m");
    let shape_x = vm
        .heap
        .shapes
        .transition(ShapeId::EMPTY, atom_x, PropertyFlags::DEFAULT);
    let object = vm.alloc_plain_object(SlabClass::Class1, shape_x);
    let object_id = object.as_object().expect("object");
    assert!(vm.heap.set_inline(object_id, 0, Value::from_i32(42)));
    let mut getter = body(
        2,
        vec![
            encode_abc(Opcode::GetPropIc, 1, 0, 0),
            encode_abx(Opcode::Return, 1, 0),
        ],
    );
    getter.ics.push(InlineCache::new(atom_x));
    let getter_id = vm.register_chunk(getter);
    let first = run(&mut vm, getter_id, object, &mut host).expect("inline get");
    assert_eq!(first, Value::from_i32(42));
    let cache = vm.chunks.get(getter_id).unwrap().as_resident().unwrap().ics[0];
    assert_eq!(cache.kind(), IcKind::OwnInline);

    let object_two = vm.alloc_plain_object(SlabClass::Class1, shape_x);
    let id_two = object_two.as_object().expect("object2");
    assert!(vm.heap.set_inline(id_two, 0, Value::from_i32(7)));
    let second = run(&mut vm, getter_id, object_two, &mut host).expect("inline hit");
    assert_eq!(second, Value::from_i32(7));

    let mut current = ShapeId::EMPTY;
    for index in 0..4u32 {
        let atom = vm.intern(&format!("p{index}"));
        current = vm
            .heap
            .shapes
            .transition(current, atom, PropertyFlags::DEFAULT);
    }
    current = vm
        .heap
        .shapes
        .transition(current, atom_x, PropertyFlags::DEFAULT);
    let mut header = ObjHeader::new(crate::heap::ObjectKind::Ordinary);
    header.shape = current;
    let overflow = vm.heap.alloc_overflow(vec![
        Value::from_i32(1),
        Value::from_i32(2),
        Value::from_i32(3),
        Value::from_i32(4),
        Value::from_i32(99),
    ]);
    header.aux = overflow.raw();
    let overflow_id = vm.rooted_alloc_object(SlabClass::Class0, header);
    let mut overflow_getter = body(
        2,
        vec![
            encode_abc(Opcode::GetPropIc, 1, 0, 0),
            encode_abx(Opcode::Return, 1, 0),
        ],
    );
    overflow_getter.ics.push(InlineCache::new(atom_x));
    let overflow_getter_id = vm.register_chunk(overflow_getter);
    let overflow_result = run(
        &mut vm,
        overflow_getter_id,
        Value::from_object(overflow_id),
        &mut host,
    )
    .expect("overflow get");
    assert_eq!(overflow_result, Value::from_i32(99));
    let overflow_cache = vm
        .chunks
        .get(overflow_getter_id)
        .unwrap()
        .as_resident()
        .unwrap()
        .ics[0];
    assert_eq!(overflow_cache.kind(), IcKind::OwnOverflow);
    assert_ne!(overflow_cache.slot_or_pic & (1 << 31), 0);

    let mut setter = body(
        3,
        vec![
            encode_abx(Opcode::LoadSmi, 1, 5),
            encode_abc(Opcode::SetPropIc, 0, 1, 0),
            encode_abx(Opcode::Return, 0, 0),
        ],
    );
    setter.ics.push(InlineCache::new(atom_x));
    let setter_id = vm.register_chunk(setter);
    let target = vm.alloc_plain_object(SlabClass::Class1, ShapeId::EMPTY);
    let out = run(&mut vm, setter_id, target, &mut host).expect("transition set");
    let set_cache = vm.chunks.get(setter_id).unwrap().as_resident().unwrap().ics[0];
    assert_eq!(set_cache.kind(), IcKind::TransitionInline);
    assert_eq!(
        crate::vm::get_property(&mut vm, &mut host, out, atom_x).expect("get x"),
        Value::from_i32(5)
    );
    let target_two = vm.alloc_plain_object(SlabClass::Class1, ShapeId::EMPTY);
    let out_two = run(&mut vm, setter_id, target_two, &mut host).expect("transition hit");
    assert_eq!(
        crate::vm::get_property(&mut vm, &mut host, out_two, atom_x).expect("get x2"),
        Value::from_i32(5)
    );

    let proto = vm.alloc_plain_object(SlabClass::Class1, ShapeId::EMPTY);
    vm.root_temp(proto);
    let proto_id = proto.as_object().expect("proto");
    let mut proto_header = vm.heap.header(proto_id);
    proto_header.flags |= crate::heap::FLAG_IS_PROTO;
    vm.heap.set_header(proto_id, &proto_header);
    assert!(
        crate::vm::property::define_data_property(
            &mut vm,
            &mut host,
            proto_id,
            atom_m,
            Value::from_i32(11),
            PropertyFlags::DEFAULT,
        )
        .expect("define proto")
    );
    let receiver = vm.alloc_plain_object(SlabClass::Class1, ShapeId::EMPTY);
    let receiver_id = receiver.as_object().expect("receiver");
    let mut receiver_header = vm.heap.header(receiver_id);
    receiver_header.proto = Some(proto_id);
    vm.heap.set_header(receiver_id, &receiver_header);
    let mut proto_getter = body(
        2,
        vec![
            encode_abc(Opcode::GetPropIc, 1, 0, 0),
            encode_abx(Opcode::Return, 1, 0),
        ],
    );
    proto_getter.ics.push(InlineCache::new(atom_m));
    let proto_getter_id = vm.register_chunk(proto_getter);
    let proto_value = run(&mut vm, proto_getter_id, receiver, &mut host).expect("proto get");
    assert_eq!(proto_value, Value::from_i32(11));
    let proto_cache = vm
        .chunks
        .get(proto_getter_id)
        .unwrap()
        .as_resident()
        .unwrap()
        .ics[0];
    assert_eq!(proto_cache.kind(), IcKind::ProtoConst);
    assert!(
        crate::vm::set_property(
            &mut vm,
            &mut host,
            proto,
            atom_m,
            Value::from_i32(22),
            false,
        )
        .expect("mutate proto")
    );
    let updated = run(&mut vm, proto_getter_id, receiver, &mut host).expect("proto get 2");
    assert_eq!(updated, Value::from_i32(22));
}

#[test]
fn array_and_string_length_ics() {
    let mut vm = Vm::new();
    let mut host = TestHost::default();
    let length_atom = vm.intern("length");
    let elements = vm
        .heap
        .alloc_elements(ElementsKind::PackedI32(vec![1, 2, 3, 4]));
    let mut header = ObjHeader::new(crate::heap::ObjectKind::Array);
    header.shape = ShapeId::DENSE_ARRAY;
    header.elements = Some(elements);
    let array_id = vm.rooted_alloc_object(SlabClass::Class0, header);
    let mut chunk = body(
        2,
        vec![
            encode_abc(Opcode::GetPropIc, 1, 0, 0),
            encode_abx(Opcode::Return, 1, 0),
        ],
    );
    chunk.ics.push(InlineCache::new(length_atom));
    let id = vm.register_chunk(chunk);
    let array_len = run(&mut vm, id, Value::from_object(array_id), &mut host).expect("length");
    assert_eq!(array_len, Value::from_i32(4));
    let array_cache = vm.chunks.get(id).unwrap().as_resident().unwrap().ics[0];
    assert_eq!(array_cache.kind(), IcKind::ArrayLength);

    let mut string_chunk = body(
        2,
        vec![
            encode_abc(Opcode::GetPropIc, 1, 0, 0),
            encode_abx(Opcode::Return, 1, 0),
        ],
    );
    string_chunk.ics.push(InlineCache::new(length_atom));
    let string_id = vm.register_chunk(string_chunk);
    let text = Value::from_string(vm.heap.strings.intern_str("hello"));
    let string_len = run(&mut vm, string_id, text, &mut host).expect("string length");
    assert_eq!(string_len, Value::from_i32(5));
    let string_cache = vm.chunks.get(string_id).unwrap().as_resident().unwrap().ics[0];
    assert_eq!(string_cache.kind(), IcKind::StringLength);
}

#[test]
fn polymorphic_pic_upgrades_then_falls_back_to_megamorphic() {
    let mut vm = Vm::new();
    let mut host = TestHost::default();
    let atom_x = vm.intern("x");
    let mut chunk = body(
        2,
        vec![
            encode_abc(Opcode::GetPropIc, 1, 0, 0),
            encode_abx(Opcode::Return, 1, 0),
        ],
    );
    chunk.ics.push(InlineCache::new(atom_x));
    let id = vm.register_chunk(chunk);
    for index in 0..9u32 {
        let mut shape = ShapeId::EMPTY;
        for dummy in 0..index {
            let atom = vm.intern(&format!("d{index}_{dummy}"));
            shape = vm
                .heap
                .shapes
                .transition(shape, atom, PropertyFlags::DEFAULT);
        }
        shape = vm
            .heap
            .shapes
            .transition(shape, atom_x, PropertyFlags::DEFAULT);
        let object = vm.alloc_plain_object(SlabClass::Class3, shape);
        let object_id = object.as_object().expect("object");
        let offset = vm.heap.shapes.lookup(shape, atom_x).expect("slot").offset;
        let value = Value::from_i32(100 + index as i32);
        crate::vm::property::write_own_slot(&mut vm, object_id, offset, value).expect("write slot");
        let result = run(&mut vm, id, object, &mut host).expect("get x");
        assert_eq!(result, value);
        let cache = vm.chunks.get(id).unwrap().as_resident().unwrap().ics[0];
        if index == 0 {
            assert_eq!(cache.kind(), IcKind::OwnInline);
        } else if index == 1 {
            assert_eq!(cache.kind(), IcKind::Polymorphic);
        } else if index == 8 {
            assert_eq!(cache.kind(), IcKind::Megamorphic);
        }
    }
}

#[test]
fn host_direct_ic_call_and_element_hooks() {
    let mut vm = Vm::new();
    let mut host = TestHost::default();
    let atom_y = vm.intern("y");
    let object = vm.alloc_host_object(HostHandle::new(5), false);
    vm.root_temp(object);
    let mut chunk = body(
        2,
        vec![
            encode_abc(Opcode::GetPropIc, 1, 0, 0),
            encode_abx(Opcode::Return, 1, 0),
        ],
    );
    chunk.ics.push(InlineCache::new(atom_y));
    let id = vm.register_chunk(chunk);
    let value = run(&mut vm, id, object, &mut host).expect("host get");
    assert_eq!(value, Value::from_i32(77));
    assert_eq!(host.last_atom, Some(atom_y));
    let cache = vm.chunks.get(id).unwrap().as_resident().unwrap().ics[0];
    assert_eq!(cache.kind(), IcKind::HostDirect);
    assert_eq!(cache.shape, ShapeId::HOST_OBJ);

    let callable = vm.alloc_host_object(HostHandle::new(6), true);
    vm.root_temp(callable);
    let mut call_chunk = body(
        4,
        vec![
            encode_abx(Opcode::LoadConst, 0, 0),
            encode_abx(Opcode::LoadPrim, 1, PrimKind::Undefined as u16),
            encode_abx(Opcode::LoadSmi, 2, 9),
            encode_abc(Opcode::Call, 0, 1, 0),
            encode_abx(Opcode::Return, 0, 0),
        ],
    );
    call_chunk.consts.push(callable);
    let call_id = vm.register_chunk(call_chunk);
    let call_result = run(&mut vm, call_id, Value::UNDEFINED, &mut host).expect("host call");
    assert_eq!(call_result, Value::from_i32(9));
    assert_eq!(host.calls, 1);

    let elem_get = body(
        3,
        vec![
            encode_abx(Opcode::LoadSmi, 1, 3),
            encode_abc(Opcode::GetElem, 2, 0, 1),
            encode_abx(Opcode::Return, 2, 0),
        ],
    );
    let elem_id = vm.register_chunk(elem_get);
    let elem_result = run(&mut vm, elem_id, object, &mut host).expect("host elem get");
    assert_eq!(host.last_idx, Some(3));
    assert_eq!(elem_result, Value::from_i32(77));

    let elem_set = body(
        4,
        vec![
            encode_abx(Opcode::LoadSmi, 1, 4),
            encode_abx(Opcode::LoadSmi, 2, 15),
            encode_abc(Opcode::SetElem, 0, 1, 2),
            encode_abx(Opcode::Return, 1, 0),
        ],
    );
    let set_id = vm.register_chunk(elem_set);
    let _ = run(&mut vm, set_id, object, &mut host).expect("host elem set");
    assert_eq!(host.last_idx, Some(4));
    assert_eq!(host.last_value, Some(Value::from_i32(15)));
}

fn array_object(vm: &mut Vm, kind: ElementsKind) -> Value {
    let elements = vm.heap.alloc_elements(kind);
    let mut header = ObjHeader::new(crate::heap::ObjectKind::Array);
    header.shape = ShapeId::DENSE_ARRAY;
    header.elements = Some(elements);
    Value::from_object(vm.rooted_alloc_object(SlabClass::Class0, header))
}

#[test]
fn elem_fast_paths_cover_packed_i32_f64_and_values() {
    let mut vm = Vm::new();
    let mut host = TestHost::default();
    let get_chunk = vm.register_chunk(body(
        3,
        vec![
            encode_abx(Opcode::LoadSmi, 1, 1),
            encode_abc(Opcode::GetElem, 2, 0, 1),
            encode_abx(Opcode::Return, 2, 0),
        ],
    ));
    let array_i32 = array_object(&mut vm, ElementsKind::PackedI32(vec![4, 5, 6]));
    vm.root_temp(array_i32);
    let value_i32 = run(&mut vm, get_chunk, array_i32, &mut host).expect("i32 get");
    assert_eq!(value_i32, Value::from_i32(5));
    let array_f64 = array_object(&mut vm, ElementsKind::PackedF64(vec![1.5, 2.5]));
    let value_f64 = run(&mut vm, get_chunk, array_f64, &mut host).expect("f64 get");
    assert_eq!(value_f64.as_f64(), Some(2.5));
    let text = Value::from_string(vm.heap.strings.intern_str("v"));
    vm.root_temp(text);
    let array_values = array_object(
        &mut vm,
        ElementsKind::PackedValues(vec![Value::UNDEFINED, text]),
    );
    let value_text = run(&mut vm, get_chunk, array_values, &mut host).expect("values get");
    assert_eq!(value_text, text);

    let set_chunk = vm.register_chunk(body(
        4,
        vec![
            encode_abx(Opcode::LoadSmi, 1, 1),
            encode_abx(Opcode::LoadSmi, 2, 9),
            encode_abc(Opcode::SetElem, 0, 1, 2),
            encode_abx(Opcode::Return, 2, 0),
        ],
    ));
    let written = run(&mut vm, set_chunk, array_i32, &mut host).expect("i32 set");
    assert_eq!(written, Value::from_i32(9));
    let id = array_i32.as_object().expect("array");
    let elements = vm.heap.header(id).elements.expect("elements");
    assert_eq!(
        vm.heap.elements.get_elem(elements, 1),
        Some(Value::from_i32(9))
    );
}

#[test]
fn global_declarations_ic_and_tdz() {
    let mut vm = Vm::new();
    let mut host = TestHost::default();
    let atom_g = vm.intern("g");
    let atom_x = vm.intern("x");
    let mut code = Vec::new();
    code.extend_from_slice(&encode_ext(ExtOp::DeclareGlobalVar, 0, 0));
    code.push(encode_abx(Opcode::LoadSmi, 0, 9));
    code.extend_from_slice(&encode_ext(ExtOp::SetGlobalIc, 0, 0));
    code.push(encode_abx(Opcode::GetGlobalIc, 1, 0));
    code.push(encode_abx(Opcode::Return, 1, 0));
    let mut chunk = body(2, code);
    chunk.atoms.push(atom_g);
    let id = vm.register_chunk(chunk);
    let result = run(&mut vm, id, Value::UNDEFINED, &mut host).expect("global");
    assert_eq!(result, Value::from_i32(9));

    let mut tdz = Vec::new();
    tdz.extend_from_slice(&encode_ext(ExtOp::DeclareGlobalLex, 0, 0));
    tdz.push(encode_abx(Opcode::GetGlobalIc, 0, 0));
    tdz.push(encode_abx(Opcode::Return, 0, 0));
    let mut tdz_chunk = body(1, tdz);
    tdz_chunk.atoms.push(atom_x);
    let tdz_id = vm.register_chunk(tdz_chunk);
    let error = run(&mut vm, tdz_id, Value::UNDEFINED, &mut host).expect_err("tdz");
    assert_eq!(error.kind, ErrorKind::ReferenceError);
}

#[test]
fn iterators_and_for_in_enumerate_values() {
    let mut vm = Vm::new();
    let mut host = TestHost::default();
    let array = array_object(&mut vm, ElementsKind::PackedI32(vec![10, 20, 30]));
    let mut code = Vec::new();
    code.extend_from_slice(&encode_ext(ExtOp::GetIter, 1, 0));
    code.extend_from_slice(&encode_ext(ExtOp::IterNext, 0x0102, 0));
    code.push(encode_abx(Opcode::Return, 2, 0));
    let id = vm.register_chunk(body(3, code));
    let first = run(&mut vm, id, array, &mut host).expect("iter next");
    assert_eq!(first, Value::from_i32(10));

    let key = Value::from_string(vm.heap.strings.intern_str("k"));
    vm.root_temp(key);
    let mut object_header = ObjHeader::new(crate::heap::ObjectKind::Ordinary);
    object_header.shape = ShapeId::EMPTY;
    let object_id = vm.rooted_alloc_object(SlabClass::Class1, object_header);
    let atom_k = vm.intern("k");
    assert!(
        crate::vm::property::define_data_property(
            &mut vm,
            &mut host,
            object_id,
            atom_k,
            key,
            PropertyFlags::DEFAULT,
        )
        .expect("define k")
    );
    let mut for_in_code = Vec::new();
    for_in_code.extend_from_slice(&encode_ext(ExtOp::ForInStart, 1, 0));
    for_in_code.extend_from_slice(&encode_ext(ExtOp::ForInNext, 0x0102, 0));
    for_in_code.push(encode_abx(Opcode::Return, 2, 0));
    let for_in_id = vm.register_chunk(body(3, for_in_code));
    let first_key =
        run(&mut vm, for_in_id, Value::from_object(object_id), &mut host).expect("for in");
    let text = vm
        .heap
        .strings
        .to_rust_string_lossy(first_key.as_string().expect("key string"));
    assert_eq!(text, "k");
}

#[test]
fn native_table_call_construct_and_collect_roots() {
    let mut vm = Vm::new();
    let mut host = TestHost::default();
    let add_atom = vm.intern("add");
    let collect_atom = vm.intern("collect");
    let add = vm.register_native(add_atom, native_add);
    let collect = vm.register_native(collect_atom, native_collect);
    let mut call_chunk = body(
        4,
        vec![
            encode_abx(Opcode::LoadConst, 0, 0),
            encode_abx(Opcode::LoadPrim, 1, PrimKind::Undefined as u16),
            encode_abx(Opcode::LoadSmi, 2, 4),
            encode_abx(Opcode::LoadSmi, 3, 5),
            encode_abc(Opcode::Call, 0, 2, 0),
            encode_abx(Opcode::Return, 0, 0),
        ],
    );
    call_chunk.consts.push(add);
    let call_id = vm.register_chunk(call_chunk);
    let sum = run(&mut vm, call_id, Value::UNDEFINED, &mut host).expect("native call");
    assert_eq!(sum, Value::from_i32(9));

    let mut construct_chunk = body(
        3,
        vec![
            encode_abx(Opcode::LoadConst, 0, 0),
            encode_abx(Opcode::LoadSmi, 1, 4),
            encode_abx(Opcode::LoadSmi, 2, 5),
            encode_abc(Opcode::Construct, 0, 2, 0),
            encode_abx(Opcode::Return, 0, 0),
        ],
    );
    construct_chunk.consts.push(add);
    let construct_id = vm.register_chunk(construct_chunk);
    let built = run(&mut vm, construct_id, Value::UNDEFINED, &mut host).expect("native construct");
    assert_eq!(built, Value::from_i32(9));

    let live_text = Value::from_string(vm.heap.strings.intern_str("live"));
    let mut collect_chunk = body(
        4,
        vec![
            encode_abx(Opcode::LoadConst, 0, 0),
            encode_abx(Opcode::LoadPrim, 1, PrimKind::Undefined as u16),
            encode_abx(Opcode::LoadConst, 2, 1),
            encode_abc(Opcode::Call, 0, 1, 0),
            encode_abx(Opcode::Return, 0, 0),
        ],
    );
    collect_chunk.consts = vec![collect, live_text];
    let collect_id = vm.register_chunk(collect_chunk);
    let survived = run(&mut vm, collect_id, Value::UNDEFINED, &mut host).expect("collect call");
    assert_eq!(survived, live_text);
    let text = vm
        .heap
        .strings
        .to_rust_string_lossy(survived.as_string().expect("string"));
    assert_eq!(text, "live");
    let _ = vm.collect_garbage(&mut host);
    let chunk_const = vm
        .chunks
        .get(collect_id)
        .unwrap()
        .as_resident()
        .unwrap()
        .consts[1];
    let const_text = vm
        .heap
        .strings
        .to_rust_string_lossy(chunk_const.as_string().expect("const string"));
    assert_eq!(const_text, "live");
}

#[test]
fn vm_run_guard_restores_state_after_panic() {
    let mut vm = Vm::new();
    let mut host = TestHost::default();
    let panic_atom = vm.intern("boom");
    let boom = vm.register_native(panic_atom, native_panic);
    let mut chunk = body(
        2,
        vec![
            encode_abx(Opcode::LoadConst, 0, 0),
            encode_abx(Opcode::LoadPrim, 1, PrimKind::Undefined as u16),
            encode_abc(Opcode::Call, 0, 0, 0),
            encode_abx(Opcode::Return, 0, 0),
        ],
    );
    chunk.consts.push(boom);
    let id = vm.register_chunk(chunk);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        vm.execute_chunk(id, Value::UNDEFINED, &[], &mut host)
    }));
    assert!(result.is_err());
    assert!(vm.frames.is_empty());
    assert_eq!(vm.active_frames, 0);
    assert!(vm.handle_stack.is_empty());
    assert_eq!(vm.regs.len(), 0);
}
