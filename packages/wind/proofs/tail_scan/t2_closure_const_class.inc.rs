// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#[kani::proof]
#[kani::unwind(4)]
#[kani::stub(
    crate::compiler::bytecode::Opcode::from_u8,
    crate::compiler::verify::proof::stub_from_u8_ext_or_ret
)]
#[kani::stub(
    crate::compiler::bytecode::ExtOp::from_byte,
    crate::compiler::verify::proof::stub_ext_op_new_closure
)]
#[kani::stub(
    String::with_capacity,
    crate::compiler::verify::proof::stub_string_with_capacity
)]
#[kani::stub(String::push_str, crate::compiler::verify::proof::stub_string_push_str)]
#[kani::stub(String::push, crate::compiler::verify::proof::stub_string_push)]
#[kani::stub(
    super::reg_oob_error,
    crate::compiler::verify::proof::stub_reg_oob_error
)]
#[kani::stub(
    super::window_oob_error,
    crate::compiler::verify::proof::stub_window_oob_error
)]
#[kani::stub(
    super::index_oob_error,
    crate::compiler::verify::proof::stub_index_oob_error
)]
#[kani::stub(super::invalid, crate::compiler::verify::proof::stub_invalid)]
#[kani::stub(super::jump_error, crate::compiler::verify::proof::stub_jump_error)]
#[kani::stub(
    super::handler_error,
    crate::compiler::verify::proof::stub_handler_error
)]
#[kani::stub(crate::error::push_u64, crate::compiler::verify::proof::no_digits)]
fn prove_ext_new_closure() {
    let children_len: u8 = kani::any();
    kani::assume(children_len <= 4);
    let (hdr, payload, max_regs, mut body) = build_ext_body(ExtOp::NewClosure);
    body.cold = Some(Box::new(ChunkCold {
        child_chunks: symbolic_child_chunks(children_len),
        ..ChunkCold::default()
    }));
    EXT_OR_RET_MODE.store(0, Ordering::Relaxed);
    EXT_OR_RET_STEP.store(0, Ordering::Relaxed);
    let mut jumps = SmallVec::new();
    let res = super::verify_instructions(&body, &mut jumps, no_mark);
    kani::assume(res.is_ok());
    let arg0 = decode_bx(hdr);
    let source = ((payload >> 16) & 0xFF) as u8;
    assert!(
        usize::from(arg0 as u8) < usize::from(max_regs),
        "NewClosure destination register out of bounds"
    );
    assert!(
        ((payload & 0xFFFF) as usize) < usize::from(children_len),
        "NewClosure child chunk index out of bounds"
    );
    assert!(
        source == 0 || source == SCOPE_FROM_CLOSURE || usize::from(source) < usize::from(max_regs),
        "NewClosure scope register out of bounds"
    );
    kani::cover!(source == 0, "NewClosure accepts local scope zero");
    kani::cover!(
        source == SCOPE_FROM_CLOSURE && max_regs == 1,
        "NewClosure accepts closure scope sentinel with one register"
    );
    kani::cover!(
        source != 0
            && source != SCOPE_FROM_CLOSURE
            && usize::from(source) + 1 == usize::from(max_regs),
        "NewClosure accepts highest scope register"
    );
    core::mem::forget(body);
}

#[kani::proof]
#[kani::unwind(4)]
#[kani::stub(
    crate::compiler::bytecode::Opcode::from_u8,
    crate::compiler::verify::proof::stub_from_u8_ext_or_ret
)]
#[kani::stub(
    crate::compiler::bytecode::ExtOp::from_byte,
    crate::compiler::verify::proof::stub_ext_op_new_const_array
)]
#[kani::stub(
    String::with_capacity,
    crate::compiler::verify::proof::stub_string_with_capacity
)]
#[kani::stub(String::push_str, crate::compiler::verify::proof::stub_string_push_str)]
#[kani::stub(String::push, crate::compiler::verify::proof::stub_string_push)]
#[kani::stub(
    super::reg_oob_error,
    crate::compiler::verify::proof::stub_reg_oob_error
)]
#[kani::stub(
    super::window_oob_error,
    crate::compiler::verify::proof::stub_window_oob_error
)]
#[kani::stub(
    super::index_oob_error,
    crate::compiler::verify::proof::stub_index_oob_error
)]
#[kani::stub(super::invalid, crate::compiler::verify::proof::stub_invalid)]
#[kani::stub(super::jump_error, crate::compiler::verify::proof::stub_jump_error)]
#[kani::stub(
    super::handler_error,
    crate::compiler::verify::proof::stub_handler_error
)]
#[kani::stub(crate::error::push_u64, crate::compiler::verify::proof::no_digits)]
fn prove_ext_new_const_array() {
    let const_arrays_len: u8 = kani::any();
    kani::assume(const_arrays_len <= 4);
    let (hdr, payload, max_regs, mut body) = build_ext_body(ExtOp::NewConstArray);
    body.cold = Some(Box::new(ChunkCold {
        const_arrays: symbolic_const_arrays(const_arrays_len),
        ..ChunkCold::default()
    }));
    EXT_OR_RET_MODE.store(0, Ordering::Relaxed);
    EXT_OR_RET_STEP.store(0, Ordering::Relaxed);
    let mut jumps = SmallVec::new();
    let res = super::verify_instructions(&body, &mut jumps, no_mark);
    kani::assume(res.is_ok());
    let arg0 = decode_bx(hdr);
    assert!(
        usize::from(arg0 as u8) < usize::from(max_regs),
        "NewConstArray destination register out of bounds"
    );
    assert!(
        (payload as usize) < usize::from(const_arrays_len),
        "NewConstArray constant array index out of bounds"
    );
    kani::cover!(
        usize::from(arg0 as u8) + 1 == usize::from(max_regs)
            && (payload as usize) + 1 == usize::from(const_arrays_len),
        "NewConstArray accepts highest register and last constant array"
    );
    core::mem::forget(body);
}

#[kani::proof]
#[kani::unwind(4)]
#[kani::stub(
    crate::compiler::bytecode::Opcode::from_u8,
    crate::compiler::verify::proof::stub_from_u8_ext_or_ret
)]
#[kani::stub(
    crate::compiler::bytecode::ExtOp::from_byte,
    crate::compiler::verify::proof::stub_ext_op_define_class
)]
#[kani::stub(
    String::with_capacity,
    crate::compiler::verify::proof::stub_string_with_capacity
)]
#[kani::stub(String::push_str, crate::compiler::verify::proof::stub_string_push_str)]
#[kani::stub(String::push, crate::compiler::verify::proof::stub_string_push)]
#[kani::stub(
    super::reg_oob_error,
    crate::compiler::verify::proof::stub_reg_oob_error
)]
#[kani::stub(
    super::window_oob_error,
    crate::compiler::verify::proof::stub_window_oob_error
)]
#[kani::stub(
    super::index_oob_error,
    crate::compiler::verify::proof::stub_index_oob_error
)]
#[kani::stub(super::invalid, crate::compiler::verify::proof::stub_invalid)]
#[kani::stub(super::jump_error, crate::compiler::verify::proof::stub_jump_error)]
#[kani::stub(
    super::handler_error,
    crate::compiler::verify::proof::stub_handler_error
)]
#[kani::stub(crate::error::push_u64, crate::compiler::verify::proof::no_digits)]
fn prove_ext_define_class() {
    let class_defs_len: u8 = kani::any();
    kani::assume(class_defs_len <= 4);
    let (hdr, payload, max_regs, mut body) = build_ext_body(ExtOp::DefineClass);
    body.cold = Some(Box::new(ChunkCold {
        class_defs: symbolic_class_defs(class_defs_len),
        ..ChunkCold::default()
    }));
    EXT_OR_RET_MODE.store(0, Ordering::Relaxed);
    EXT_OR_RET_STEP.store(0, Ordering::Relaxed);
    let mut jumps = SmallVec::new();
    let res = super::verify_instructions(&body, &mut jumps, no_mark);
    kani::assume(res.is_ok());
    let arg0 = decode_bx(hdr);
    let heritage = payload >> 16;
    assert!(
        usize::from(arg0 as u8) < usize::from(max_regs),
        "DefineClass destination register out of bounds"
    );
    assert!(
        ((payload & 0xFFFF) as usize) < usize::from(class_defs_len),
        "DefineClass class definition index out of bounds"
    );
    assert!(
        heritage == 0xFFFF
            || (heritage <= u32::from(u8::MAX) && (heritage as usize) < usize::from(max_regs)),
        "DefineClass heritage register out of bounds"
    );
    kani::cover!(
        heritage == 0xFFFF
            && max_regs == 1
            && (payload & 0xFFFF) as usize + 1 == usize::from(class_defs_len),
        "DefineClass accepts sentinel heritage with last class definition"
    );
    kani::cover!(
        heritage <= u32::from(u8::MAX) && (heritage as usize) + 1 == usize::from(max_regs),
        "DefineClass accepts highest heritage register"
    );
    core::mem::forget(body);
}

#[kani::proof]
#[kani::unwind(4)]
#[kani::stub(
    String::with_capacity,
    crate::compiler::verify::proof::stub_string_with_capacity
)]
#[kani::stub(String::push_str, crate::compiler::verify::proof::stub_string_push_str)]
#[kani::stub(String::push, crate::compiler::verify::proof::stub_string_push)]
#[kani::stub(
    super::reg_oob_error,
    crate::compiler::verify::proof::stub_reg_oob_error
)]
#[kani::stub(
    super::window_oob_error,
    crate::compiler::verify::proof::stub_window_oob_error
)]
#[kani::stub(
    super::index_oob_error,
    crate::compiler::verify::proof::stub_index_oob_error
)]
#[kani::stub(super::invalid, crate::compiler::verify::proof::stub_invalid)]
#[kani::stub(super::jump_error, crate::compiler::verify::proof::stub_jump_error)]
#[kani::stub(
    super::handler_error,
    crate::compiler::verify::proof::stub_handler_error
)]
#[kani::stub(crate::error::push_u64, crate::compiler::verify::proof::no_digits)]
fn prove_define_class_defs() {
    let children_len: u8 = kani::any();
    kani::assume(children_len <= 3);
    let consts_len: u8 = kani::any();
    kani::assume(consts_len <= 2);
    let const0_is_string: bool = kani::any();
    let const1_is_string: bool = kani::any();
    let v0 = if const0_is_string {
        Value::from_bits(crate::value::TAG_STRING | 1)
    } else {
        Value::UNDEFINED
    };
    let v1 = if const1_is_string {
        Value::from_bits(crate::value::TAG_STRING | 1)
    } else {
        Value::UNDEFINED
    };
    let consts = match consts_len {
        0 => Vec::new(),
        1 => vec![v0],
        _ => vec![v0, v1],
    };
    let ctor_child: u16 = kani::any();
    let name_const: u16 = kani::any();
    let fields_child: u16 = kani::any();
    let proto_kind: u8 = kani::any();
    kani::assume(proto_kind <= 3);
    let proto_first: u16 = kani::any();
    let proto_second: u16 = kani::any();
    let static_kind: u8 = kani::any();
    kani::assume(static_kind <= 3);
    let static_first: u16 = kani::any();
    let static_second: u16 = kani::any();
    let proto_member_kind = match proto_kind {
        0 => ClassMemberKind::Method {
            child_idx: proto_first,
            needs_home: false,
        },
        1 => ClassMemberKind::Getter {
            get_idx: proto_first,
            needs_home: false,
        },
        2 => ClassMemberKind::AccessorPair {
            get_idx: proto_first,
            set_idx: proto_second,
            get_needs_home: false,
            set_needs_home: false,
        },
        _ => ClassMemberKind::ConstField {
            const_idx: proto_first,
        },
    };
    let static_member_kind = match static_kind {
        0 => ClassMemberKind::Method {
            child_idx: static_first,
            needs_home: false,
        },
        1 => ClassMemberKind::Getter {
            get_idx: static_first,
            needs_home: false,
        },
        2 => ClassMemberKind::AccessorPair {
            get_idx: static_first,
            set_idx: static_second,
            get_needs_home: false,
            set_needs_home: false,
        },
        _ => ClassMemberKind::ConstField {
            const_idx: static_first,
        },
    };
    let mut def = empty_class_def();
    def.ctor_child = ctor_child;
    def.name_const = name_const;
    def.fields_child = fields_child;
    def.proto_members = Box::new([ClassMember {
        atom: Atom(0),
        kind: proto_member_kind,
    }]);
    def.static_members = Box::new([ClassMember {
        atom: Atom(0),
        kind: static_member_kind,
    }]);
    let mut body = ChunkBody {
        consts,
        ..ChunkBody::default()
    };
    body.cold = Some(Box::new(ChunkCold {
        child_chunks: symbolic_child_chunks(children_len),
        class_defs: Box::new([def]),
        ..ChunkCold::default()
    }));
    let res = super::const_arrays::verify_class_defs(&body);
    kani::assume(res.is_ok());
    let def = &body.class_defs()[0];
    assert!(
        usize::from(def.ctor_child) < usize::from(children_len),
        "class constructor child out of range"
    );
    assert!(
        def.name_const == u16::MAX
            || (usize::from(def.name_const) < usize::from(consts_len)
                && body.consts[usize::from(def.name_const)].is_string()),
        "class name constant must point to a string constant"
    );
    assert!(
        def.fields_child == u16::MAX || usize::from(def.fields_child) < usize::from(children_len),
        "class fields child out of range"
    );
    assert!(proto_kind != 3, "ConstField must be rejected on prototype");
    match def.proto_members[0].kind {
        ClassMemberKind::Method { child_idx, .. } => assert!(
            child_idx == u16::MAX || usize::from(child_idx) < usize::from(children_len),
            "prototype method child out of range"
        ),
        ClassMemberKind::Getter { get_idx, .. } => assert!(
            get_idx == u16::MAX || usize::from(get_idx) < usize::from(children_len),
            "prototype getter child out of range"
        ),
        ClassMemberKind::AccessorPair {
            get_idx, set_idx, ..
        } => {
            assert!(
                get_idx == u16::MAX || usize::from(get_idx) < usize::from(children_len),
                "prototype accessor getter child out of range"
            );
            assert!(
                set_idx == u16::MAX || usize::from(set_idx) < usize::from(children_len),
                "prototype accessor setter child out of range"
            );
        }
        ClassMemberKind::ConstField { .. } => {
            assert!(false, "prototype ConstField must be rejected")
        }
    }
    match def.static_members[0].kind {
        ClassMemberKind::Method { child_idx, .. } => assert!(
            child_idx == u16::MAX || usize::from(child_idx) < usize::from(children_len),
            "static method child out of range"
        ),
        ClassMemberKind::Getter { get_idx, .. } => assert!(
            get_idx == u16::MAX || usize::from(get_idx) < usize::from(children_len),
            "static getter child out of range"
        ),
        ClassMemberKind::AccessorPair {
            get_idx, set_idx, ..
        } => {
            assert!(
                get_idx == u16::MAX || usize::from(get_idx) < usize::from(children_len),
                "static accessor getter child out of range"
            );
            assert!(
                set_idx == u16::MAX || usize::from(set_idx) < usize::from(children_len),
                "static accessor setter child out of range"
            );
        }
        ClassMemberKind::ConstField { const_idx } => assert!(
            usize::from(const_idx) < usize::from(consts_len),
            "static ConstField constant out of range"
        ),
    }
    kani::cover!(
        def.name_const != u16::MAX,
        "class definition accepts a string name constant"
    );
    kani::cover!(
        proto_kind == 2,
        "class definition accepts AccessorPair on prototype"
    );
    kani::cover!(
        static_kind == 3,
        "class definition accepts ConstField on static members"
    );
    core::mem::forget(body);
}
