// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::atom::Atom;
use crate::compiler::bytecode::{
    ChunkBody, ChunkCold, ExtOp, HAS_THROUGH_CACHE, InlineCache, NO_FAST_REG, Opcode,
    RETURN_UNDEFINED, Reg1Bx, Reg3, SCOPE_FROM_CLOSURE, WIDE_SLOT_BASE, decode_a, decode_b,
    decode_bx, decode_c, decode_op, encode_abc, encode_abx,
};
use crate::value::{ChunkId, Value};
use crate::vm::arguments::ARG_INDEX_IMM;

fn ret_undef() -> u32 {
    encode_abx(Opcode::Return, 0, RETURN_UNDEFINED)
}

fn payload_b0(payload: u32) -> u8 {
    payload as u8
}

fn payload_b1(payload: u32) -> u8 {
    decode_a(payload)
}

fn payload_b2(payload: u32) -> u8 {
    decode_b(payload)
}

fn payload_b3(payload: u32) -> u8 {
    decode_c(payload)
}

fn symbolic_atoms(len: u8) -> Vec<Atom> {
    match len {
        0 => Vec::new(),
        1 => vec![Atom(0)],
        2 => vec![Atom(0), Atom(0)],
        3 => vec![Atom(0), Atom(0), Atom(0)],
        _ => vec![Atom(0), Atom(0), Atom(0), Atom(0)],
    }
}

fn symbolic_consts(len: u8) -> Vec<Value> {
    match len {
        0 => Vec::new(),
        1 => vec![Value::UNDEFINED],
        2 => vec![Value::UNDEFINED, Value::UNDEFINED],
        3 => vec![Value::UNDEFINED, Value::UNDEFINED, Value::UNDEFINED],
        4 => vec![
            Value::UNDEFINED,
            Value::UNDEFINED,
            Value::UNDEFINED,
            Value::UNDEFINED,
        ],
        _ => vec![
            Value::UNDEFINED,
            Value::UNDEFINED,
            Value::UNDEFINED,
            Value::UNDEFINED,
            Value::UNDEFINED,
        ],
    }
}

fn symbolic_child_chunks(len: u8) -> Vec<ChunkId> {
    let id = ChunkId(core::num::NonZeroU32::MIN);
    match len {
        0 => Vec::new(),
        1 => vec![id],
        2 => vec![id, id],
        3 => vec![id, id, id],
        _ => vec![id, id, id, id],
    }
}

fn symbolic_ic_atoms(len: u8) -> Box<[Atom]> {
    match len {
        0 => Box::new([]),
        1 => Box::new([Atom(0)]),
        2 => Box::new([Atom(0), Atom(0)]),
        3 => Box::new([Atom(0), Atom(0), Atom(0)]),
        _ => Box::new([Atom(0), Atom(0), Atom(0), Atom(0)]),
    }
}

fn symbolic_ics(len: u8) -> Box<[InlineCache]> {
    let ic = InlineCache::new(Atom(0));
    match len {
        0 => Box::new([]),
        1 => Box::new([ic]),
        2 => Box::new([ic, ic]),
        3 => Box::new([ic, ic, ic]),
        _ => Box::new([ic, ic, ic, ic]),
    }
}

fn build_ext_body(op: ExtOp) -> (u32, u32, u16, ChunkBody) {
    let arg0: u16 = kani::any();
    let payload: u32 = kani::any();
    let max_regs: u16 = kani::any();
    let word = encode_abx(Opcode::Ext, op as u8, arg0);
    let body = ChunkBody {
        max_regs,
        code: Box::new([word, payload, ret_undef()]),
        ..ChunkBody::default()
    };
    (word, payload, max_regs, body)
}

fn build_ext_body_with_atoms(op: ExtOp) -> (u32, u32, u16, ChunkBody) {
    let (word, payload, max_regs, mut body) = build_ext_body(op);
    let atoms_len: u8 = kani::any();
    kani::assume(atoms_len <= 4);
    body.cold = Some(Box::new(ChunkCold {
        atoms: symbolic_atoms(atoms_len),
        ..ChunkCold::default()
    }));
    (word, payload, max_regs, body)
}

fn build_ext_body_with_consts(op: ExtOp) -> (u32, u32, u16, ChunkBody) {
    let (word, payload, max_regs, mut body) = build_ext_body(op);
    let consts_len: u8 = kani::any();
    kani::assume(consts_len <= 5);
    body.consts = symbolic_consts(consts_len);
    (word, payload, max_regs, body)
}

fn build_ext_body_with_children(op: ExtOp) -> (u32, u32, u16, ChunkBody) {
    let (word, payload, max_regs, mut body) = build_ext_body(op);
    let children_len: u8 = kani::any();
    kani::assume(children_len <= 4);
    body.cold = Some(Box::new(ChunkCold {
        child_chunks: symbolic_child_chunks(children_len),
        ..ChunkCold::default()
    }));
    (word, payload, max_regs, body)
}

static mut SLOW_CALLS: u8 = 0;
static mut SLOW_PC: usize = usize::MAX;
static mut SLOW_WORD: u32 = 0;
static mut SLOW_RESULT_OK: bool = false;

static mut EXT_CALLS: u8 = 0;
static mut EXT_PC: usize = usize::MAX;
static mut EXT_WORD: u32 = 0;
static mut EXT_PAYLOAD: u32 = 0;
static mut EXT_RESULT_OK: bool = false;

static mut DECODE_STEP: u8 = 0;

// Record dispatch from verify_instructions to verify_instruction_slow for cold base opcodes.
// Returning symbolic Ok(pc + 2) or Err proves both dispatch forwarding and error propagation.
fn spy_verify_instruction_slow(
    _body: &ChunkBody,
    pc: usize,
    word: u32,
    _jumps: &mut smallvec::SmallVec<[(usize, i64); 8]>,
    _scan_bits: &mut u8,
    _last_iter_step: &mut usize,
) -> Result<usize, super::JsError> {
    unsafe {
        SLOW_CALLS = SLOW_CALLS.wrapping_add(1);
        SLOW_PC = pc;
        SLOW_WORD = word;
        if SLOW_RESULT_OK {
            Ok(pc + 2)
        } else {
            Err(crate::parser::PError::stub())
        }
    }
}

// Record dispatch from verify_instruction_slow to verify_ext for Opcode::Ext instructions.
// Returning symbolic Ok(()) or Err proves exact argument forwarding and error propagation.
fn spy_verify_ext(
    _body: &ChunkBody,
    word: u32,
    payload: u32,
    pc: usize,
    _jumps: &mut smallvec::SmallVec<[(usize, i64); 8]>,
) -> Result<(), super::JsError> {
    unsafe {
        EXT_CALLS = EXT_CALLS.wrapping_add(1);
        EXT_PC = pc;
        EXT_WORD = word;
        EXT_PAYLOAD = payload;
        if EXT_RESULT_OK {
            Ok(())
        } else {
            Err(crate::parser::PError::stub())
        }
    }
}

fn stub_verify_ext(
    _body: &ChunkBody,
    _word: u32,
    _payload: u32,
    _pc: usize,
    _jumps: &mut smallvec::SmallVec<[(usize, i64); 8]>,
) -> Result<(), super::JsError> {
    kani::assert(false, "verify_ext reached for non-Ext opcode");
    Err(crate::parser::PError::stub())
}

fn next_decode_step() -> u8 {
    unsafe {
        let step = DECODE_STEP;
        DECODE_STEP = step.wrapping_add(1);
        step
    }
}

macro_rules! define_const_opcode_stub {
    ($fn_name:ident, $op:expr) => {
        fn $fn_name(byte: u8) -> Opcode {
            const _: () = assert!(Opcode::from_u8($op as u8) as u8 == $op as u8);
            kani::assert(byte == $op as u8, "opcode byte mismatch");
            $op
        }
    };
}

define_const_opcode_stub!(stub_from_u8_get_elem_at, Opcode::GetElemAt);
define_const_opcode_stub!(stub_from_u8_set_elem_at, Opcode::SetElemAt);
define_const_opcode_stub!(stub_from_u8_add_wrap, Opcode::AddWrap);
define_const_opcode_stub!(stub_from_u8_set_global_slot, Opcode::SetGlobalSlot);
define_const_opcode_stub!(stub_from_u8_compile_lazy, Opcode::CompileLazy);
define_const_opcode_stub!(stub_from_u8_ext, Opcode::Ext);

fn stub_from_u8_b0(byte: u8) -> Opcode {
    const _: () = {
        assert!(Opcode::from_u8(Opcode::GetElemAt as u8) as u8 == Opcode::GetElemAt as u8);
        assert!(Opcode::from_u8(Opcode::SetElemAt as u8) as u8 == Opcode::SetElemAt as u8);
        assert!(Opcode::from_u8(Opcode::AddWrap as u8) as u8 == Opcode::AddWrap as u8);
        assert!(Opcode::from_u8(Opcode::SetGlobalSlot as u8) as u8 == Opcode::SetGlobalSlot as u8);
        assert!(Opcode::from_u8(Opcode::CompileLazy as u8) as u8 == Opcode::CompileLazy as u8);
        assert!(Opcode::from_u8(Opcode::Ext as u8) as u8 == Opcode::Ext as u8);
        assert!(Opcode::from_u8(Opcode::Return as u8) as u8 == Opcode::Return as u8);
    };
    let step = next_decode_step();
    if step == 0 {
        if byte == Opcode::GetElemAt as u8 {
            Opcode::GetElemAt
        } else if byte == Opcode::SetElemAt as u8 {
            Opcode::SetElemAt
        } else if byte == Opcode::AddWrap as u8 {
            Opcode::AddWrap
        } else if byte == Opcode::SetGlobalSlot as u8 {
            Opcode::SetGlobalSlot
        } else if byte == Opcode::CompileLazy as u8 {
            Opcode::CompileLazy
        } else {
            kani::assert(byte == Opcode::Ext as u8, "cold base opcode byte mismatch");
            Opcode::Ext
        }
    } else {
        kani::assert(
            byte == Opcode::Return as u8,
            "trailing opcode byte mismatch",
        );
        Opcode::Return
    }
}

macro_rules! define_ext_op_stub {
    ($fn_name:ident, $ext_op:expr) => {
        fn $fn_name(raw: u8) -> Option<ExtOp> {
            const _: () = assert!(matches!(
                ExtOp::from_byte($ext_op as u8),
                Some(op) if op as u16 == $ext_op as u16
            ));
            kani::assert(raw == $ext_op as u8, "ExtOp byte mismatch");
            Some($ext_op)
        }
    };
}

define_ext_op_stub!(stub_extop_ext_nop, ExtOp::Nop);
define_ext_op_stub!(stub_extop_ext_debugger, ExtOp::Debugger);
define_ext_op_stub!(stub_extop_ext_init_fields, ExtOp::InitFields);
define_ext_op_stub!(stub_extop_ext_seal_tail, ExtOp::SealTail);
define_ext_op_stub!(stub_extop_ext_scope_this, ExtOp::ScopeThis);
define_ext_op_stub!(stub_extop_ext_check_tdz, ExtOp::CheckTdz);
define_ext_op_stub!(stub_extop_ext_check_object, ExtOp::CheckObject);
define_ext_op_stub!(stub_extop_ext_create_private_key, ExtOp::CreatePrivateKey);
define_ext_op_stub!(stub_extop_ext_get_new_target, ExtOp::GetNewTarget);
define_ext_op_stub!(stub_extop_ext_get_import_meta, ExtOp::GetImportMeta);
define_ext_op_stub!(stub_extop_ext_create_arguments, ExtOp::CreateArguments);
define_ext_op_stub!(stub_extop_ext_get_super_base, ExtOp::GetSuperBase);
define_ext_op_stub!(stub_extop_ext_rest_params, ExtOp::RestParams);
define_ext_op_stub!(stub_extop_ext_close_upvals, ExtOp::CloseUpvals);
define_ext_op_stub!(stub_extop_ext_bit_not, ExtOp::BitNot);
define_ext_op_stub!(stub_extop_ext_pos, ExtOp::Pos);
define_ext_op_stub!(stub_extop_ext_type_of, ExtOp::TypeOf);
define_ext_op_stub!(stub_extop_ext_to_object, ExtOp::ToObject);
define_ext_op_stub!(stub_extop_ext_to_property_key, ExtOp::ToPropertyKey);
define_ext_op_stub!(stub_extop_ext_to_add_prim, ExtOp::ToAddPrim);
define_ext_op_stub!(stub_extop_ext_set_home_object, ExtOp::SetHomeObject);
define_ext_op_stub!(stub_extop_ext_append_local, ExtOp::AppendLocal);
define_ext_op_stub!(stub_extop_ext_new_regexp_regs, ExtOp::NewRegExpRegs);
define_ext_op_stub!(
    stub_extop_ext_get_arguments_length,
    ExtOp::GetArgumentsLength
);
define_ext_op_stub!(stub_extop_ext_pow, ExtOp::Pow);
define_ext_op_stub!(stub_extop_ext_eq, ExtOp::Eq);
define_ext_op_stub!(stub_extop_ext_not_eq, ExtOp::NotEq);
define_ext_op_stub!(stub_extop_ext_strict_not_eq, ExtOp::StrictNotEq);
define_ext_op_stub!(stub_extop_ext_gt, ExtOp::Gt);
define_ext_op_stub!(stub_extop_ext_ge, ExtOp::Ge);
define_ext_op_stub!(stub_extop_ext_in, ExtOp::In);
define_ext_op_stub!(stub_extop_ext_instance_of, ExtOp::InstanceOf);
define_ext_op_stub!(stub_extop_ext_mul_mod, ExtOp::MulMod);
define_ext_op_stub!(stub_extop_ext_await, ExtOp::Await);
define_ext_op_stub!(stub_extop_ext_global_delete, ExtOp::GlobalDelete);
define_ext_op_stub!(stub_extop_ext_type_of_global, ExtOp::TypeOfGlobal);
define_ext_op_stub!(stub_extop_ext_set_global_ic, ExtOp::SetGlobalIc);
define_ext_op_stub!(stub_extop_ext_declare_global_var, ExtOp::DeclareGlobalVar);
define_ext_op_stub!(stub_extop_ext_declare_global_lex, ExtOp::DeclareGlobalLex);
define_ext_op_stub!(stub_extop_ext_delete_prop, ExtOp::DeleteProp);
define_ext_op_stub!(stub_extop_ext_get_super_prop, ExtOp::GetSuperProp);
define_ext_op_stub!(stub_extop_ext_define_data_prop, ExtOp::DefineDataProp);
define_ext_op_stub!(stub_extop_ext_define_getter, ExtOp::DefineGetter);
define_ext_op_stub!(stub_extop_ext_define_setter, ExtOp::DefineSetter);
define_ext_op_stub!(stub_extop_ext_get_super_elem, ExtOp::GetSuperElem);
define_ext_op_stub!(stub_extop_ext_set_super_elem, ExtOp::SetSuperElem);
define_ext_op_stub!(
    stub_extop_ext_define_computed_prop,
    ExtOp::DefineComputedProp
);
define_ext_op_stub!(stub_extop_ext_delete_elem, ExtOp::DeleteElem);
define_ext_op_stub!(stub_extop_ext_set_proto, ExtOp::SetProto);
define_ext_op_stub!(stub_extop_ext_copy_data_props, ExtOp::CopyDataProps);
define_ext_op_stub!(stub_extop_ext_get_private_key, ExtOp::GetPrivateKey);
define_ext_op_stub!(stub_extop_ext_set_private_key, ExtOp::SetPrivateKey);
define_ext_op_stub!(stub_extop_ext_define_private_key, ExtOp::DefinePrivateKey);
define_ext_op_stub!(stub_extop_ext_has_private_key, ExtOp::HasPrivateKey);
define_ext_op_stub!(stub_extop_ext_push_scope, ExtOp::PushScope);
define_ext_op_stub!(stub_extop_ext_variable_scope, ExtOp::VariableScope);
define_ext_op_stub!(stub_extop_ext_scope_get, ExtOp::ScopeGet);
define_ext_op_stub!(stub_extop_ext_scope_set, ExtOp::ScopeSet);
define_ext_op_stub!(stub_extop_ext_scope_delete, ExtOp::ScopeDelete);
define_ext_op_stub!(stub_extop_get_wide_local, ExtOp::GetWideLocal);
define_ext_op_stub!(stub_extop_set_wide_local, ExtOp::SetWideLocal);
define_ext_op_stub!(stub_extop_ext_load_const_wide, ExtOp::LoadConstWide);
define_ext_op_stub!(stub_extop_ext_get_template, ExtOp::GetTemplate);
define_ext_op_stub!(stub_extop_ext_create_class, ExtOp::CreateClass);
define_ext_op_stub!(stub_extop_ext_get_argument, ExtOp::GetArgument);

macro_rules! verify_chunk_bridge_proof {
    ($name:ident, unwind = $unwind:expr, $body:block) => {
        #[kani::proof]
        #[kani::unwind($unwind)]
        #[kani::stub(
            crate::compiler::bytecode::Opcode::from_u8,
            crate::compiler::verify::proof::stub_from_u8_b0
        )]
        #[kani::stub(
            super::verify_instruction_slow,
            crate::compiler::verify::proof::spy_verify_instruction_slow
        )]
        #[kani::stub(
            super::const_arrays::verify_const_arrays,
            crate::compiler::verify::proof::stub_verify_const_arrays
        )]
        #[kani::stub(
            super::const_arrays::verify_class_defs,
            crate::compiler::verify::proof::stub_verify_class_defs
        )]
        #[kani::stub(
            super::verify_chunk_large,
            crate::compiler::verify::proof::stub_verify_chunk_large
        )]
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
        #[kani::stub(
            super::invalid,
            crate::compiler::verify::proof::stub_invalid
        )]
        #[kani::stub(
            super::jump_error,
            crate::compiler::verify::proof::stub_jump_error
        )]
        #[kani::stub(
            super::handler_error,
            crate::compiler::verify::proof::stub_handler_error
        )]
        #[kani::stub(
            crate::error::push_u64,
            crate::compiler::verify::proof::no_digits
        )]
        fn $name() $body
    };
}

macro_rules! verify_slow_proof {
    ($name:ident, unwind = $unwind:expr, opcode_stub = $opcode_stub:path, $body:block) => {
        #[kani::proof]
        #[kani::unwind($unwind)]
        #[kani::stub(
            crate::compiler::bytecode::Opcode::from_u8,
            $opcode_stub
        )]
        #[kani::stub(
            super::verify_ext,
            crate::compiler::verify::proof::stub_verify_ext
        )]
        #[kani::stub(
            super::const_arrays::verify_switch,
            crate::compiler::verify::proof::stub_verify_switch
        )]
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
        #[kani::stub(
            super::invalid,
            crate::compiler::verify::proof::stub_invalid
        )]
        #[kani::stub(
            crate::error::push_u64,
            crate::compiler::verify::proof::no_digits
        )]
        fn $name() $body
    };
}

macro_rules! verify_slow_ext_bridge_proof {
    ($name:ident, unwind = $unwind:expr, $body:block) => {
        #[kani::proof]
        #[kani::unwind($unwind)]
        #[kani::stub(
            crate::compiler::bytecode::Opcode::from_u8,
            crate::compiler::verify::proof::stub_from_u8_ext
        )]
        #[kani::stub(
            super::verify_ext,
            crate::compiler::verify::proof::spy_verify_ext
        )]
        #[kani::stub(
            super::const_arrays::verify_switch,
            crate::compiler::verify::proof::stub_verify_switch
        )]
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
        #[kani::stub(
            super::invalid,
            crate::compiler::verify::proof::stub_invalid
        )]
        #[kani::stub(
            crate::error::push_u64,
            crate::compiler::verify::proof::no_digits
        )]
        fn $name() $body
    };
}

macro_rules! verify_ext_decode_proof {
    ($name:ident, unwind = $unwind:expr, $body:block) => {
        #[kani::proof]
        #[kani::unwind($unwind)]
        #[kani::stub(
            crate::compiler::bytecode::ExtOp::from_byte,
            crate::compiler::verify::proof::stub_unknown_ext
        )]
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
        #[kani::stub(
            super::invalid,
            crate::compiler::verify::proof::stub_invalid
        )]
        #[kani::stub(
            crate::error::push_u64,
            crate::compiler::verify::proof::no_digits
        )]
        fn $name() $body
    };
}

macro_rules! verify_ext_proof {
    ($name:ident, unwind = $unwind:expr, ext_stub = $ext_stub:path, $body:block) => {
        #[kani::proof]
        #[kani::unwind($unwind)]
        #[kani::stub(
            crate::compiler::bytecode::Opcode::from_u8,
            crate::compiler::verify::proof::stub_from_u8_ext
        )]
        #[kani::stub(
            crate::compiler::bytecode::ExtOp::from_byte,
            $ext_stub
        )]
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
        #[kani::stub(
            super::invalid,
            crate::compiler::verify::proof::stub_invalid
        )]
        #[kani::stub(
            crate::error::push_u64,
            crate::compiler::verify::proof::no_digits
        )]
        fn $name() $body
    };
}

// Every caller of these unreachable-path stubs returns Err immediately; asserting false
// ensures pruning a supposedly impossible path cannot hide an accepted bad instruction.
fn stub_verify_switch(
    _body: &ChunkBody,
    _pc: usize,
    _slots: usize,
    _jumps: &mut smallvec::SmallVec<[(usize, i64); 8]>,
) -> Result<(), super::JsError> {
    kani::assert(false, "verify_switch reached for Family B opcode");
    Err(crate::parser::PError::stub())
}

fn stub_verify_const_arrays(_body: &ChunkBody) -> Result<(), super::JsError> {
    kani::assert(false, "verify_const_arrays reached for Family B opcode");
    Err(crate::parser::PError::stub())
}

fn stub_verify_class_defs(_body: &ChunkBody) -> Result<(), super::JsError> {
    kani::assert(false, "verify_class_defs reached for Family B opcode");
    Err(crate::parser::PError::stub())
}

fn stub_verify_chunk_large(_body: &ChunkBody) -> Result<(), super::JsError> {
    kani::assert(false, "verify_chunk_large reached for Family B opcode");
    Err(crate::parser::PError::stub())
}

// Every caller of these error builders immediately returns Err without reading the message.
// Returning a static error removes symbolic string-formatting loops without changing verdicts.
fn stub_reg_oob_error(_regs: &[u8], _max_regs: u16) -> super::JsError {
    crate::parser::PError::stub()
}

fn stub_window_oob_error(_base: u8, _count: u16) -> super::JsError {
    crate::parser::PError::stub()
}

fn stub_index_oob_error(_idx: u32, _what: &str) -> super::JsError {
    crate::parser::PError::stub()
}

fn stub_invalid(_message: impl Into<String>) -> super::JsError {
    crate::parser::PError::stub()
}

fn stub_jump_error(_pc: usize, _target: i64, _non_boundary: bool) -> super::JsError {
    crate::parser::PError::stub()
}

fn stub_handler_error(_index: usize, _suffix: &str) -> super::JsError {
    crate::parser::PError::stub()
}

fn no_digits(_out: &mut String, _n: u64) {}

fn prove_ext_zero_op(op: ExtOp) {
    let (word, payload, max_regs, body) = build_ext_body(op);
    let mut jumps = smallvec::SmallVec::new();
    assert!(
        super::verify_ext(&body, word, payload, 0, &mut jumps).is_ok(),
        "zero-operand Ext must verify"
    );
    assert!(
        decode_op(word) == Opcode::Ext,
        "zero-operand Ext word must decode as Ext"
    );
    assert!(
        decode_a(word) == op as u8,
        "zero-operand Ext sub-opcode mismatch"
    );
    kani::cover!(
        max_regs == 1 && decode_bx(word) != 0 && payload != 0,
        "zero-operand Ext accepts arbitrary operands"
    );
}

fn check_ext_reg1(word: u32, max_regs: u16) {
    let reg = usize::from(decode_bx(word) as u8);
    let limit = usize::from(max_regs);
    assert!(reg < limit, "Ext register out of bounds");
    kani::cover!(reg + 1 == limit, "Ext accepts the highest register");
}

fn prove_ext_reg1(op: ExtOp) {
    let (word, payload, max_regs, body) = build_ext_body(op);
    let mut jumps = smallvec::SmallVec::new();
    let result = super::verify_ext(&body, word, payload, 0, &mut jumps);
    kani::assume(result.is_ok());
    let reg = usize::from(decode_bx(word) as u8);
    let limit = usize::from(max_regs);
    assert!(reg < limit, "Ext register out of bounds");
    kani::cover!(reg + 1 == limit, "Ext accepts the highest register");
}

fn prove_ext_reg2_b0(op: ExtOp) {
    let (word, payload, max_regs, body) = build_ext_body(op);
    let mut jumps = smallvec::SmallVec::new();
    let result = super::verify_ext(&body, word, payload, 0, &mut jumps);
    kani::assume(result.is_ok());
    let r0 = usize::from(decode_bx(word) as u8);
    let r1 = usize::from(payload_b0(payload));
    let limit = usize::from(max_regs);
    assert!(r0 < limit, "Ext destination register out of bounds");
    assert!(r1 < limit, "Ext operand register out of bounds");
    kani::cover!(
        r0 + 1 == limit && r1 + 1 == limit,
        "Ext accepts both registers at the highest slot"
    );
}

fn check_ext_reg3_b0_b1(word: u32, payload: u32, max_regs: u16) {
    let r0 = usize::from(decode_bx(word) as u8);
    let r1 = usize::from(payload_b0(payload));
    let r2 = usize::from(payload_b1(payload));
    let limit = usize::from(max_regs);
    assert!(r0 < limit, "Ext destination register out of bounds");
    assert!(r1 < limit, "Ext first operand register out of bounds");
    assert!(r2 < limit, "Ext second operand register out of bounds");
    kani::cover!(
        r0 + 1 == limit && r2 + 1 == limit,
        "Ext accepts destination and second operand at the highest slot"
    );
}

fn prove_ext_reg3_b0_b1(op: ExtOp) {
    let (word, payload, max_regs, body) = build_ext_body(op);
    let mut jumps = smallvec::SmallVec::new();
    let result = super::verify_ext(&body, word, payload, 0, &mut jumps);
    kani::assume(result.is_ok());
    check_ext_reg3_b0_b1(word, payload, max_regs);
}

fn prove_ext_global_atom(op: ExtOp, has_reg: bool) {
    let (word, payload, max_regs, body) = build_ext_body_with_atoms(op);
    let mut jumps = smallvec::SmallVec::new();
    let result = super::verify_ext(&body, word, payload, 0, &mut jumps);
    kani::assume(result.is_ok());
    let r0 = usize::from(decode_bx(word) as u8);
    let limit = usize::from(max_regs);
    let atom_idx = (payload & 0xFFFF) as usize;
    if has_reg {
        assert!(r0 < limit, "Ext destination register out of bounds");
    }
    if op == ExtOp::SetGlobalIc {
        assert!(
            (decode_bx(word) >> 8) <= 1,
            "SetGlobalIc high-byte flags out of range"
        );
        kani::cover!(
            decode_bx(word) & crate::compiler::bytecode::SET_GLOBAL_INIT != 0
                && r0 + 1 == limit
                && atom_idx + 1 == body.atoms().len(),
            "SetGlobalIc accepts SET_GLOBAL_INIT with highest register and last atom"
        );
    }
    assert!(
        atom_idx < body.atoms().len(),
        "Ext atom index out of bounds"
    );
    if has_reg {
        kani::cover!(
            r0 + 1 == limit && atom_idx + 1 == body.atoms().len(),
            "Ext accepts highest register and last atom"
        );
    } else if op == ExtOp::DeclareGlobalVar {
        kani::cover!(
            atom_idx + 1 == body.atoms().len() && max_regs >= 1,
            "DeclareGlobalVar accepts last atom with at least one register"
        );
        kani::cover!(
            decode_bx(word) == crate::compiler::bytecode::DEFINE_FUNCTION_NAME
                && atom_idx + 1 == body.atoms().len(),
            "DeclareGlobalVar accepts last atom and function name flag"
        );
    } else {
        kani::cover!(
            atom_idx + 1 == body.atoms().len() && max_regs >= 1,
            "Ext accepts the last atom with at least one register"
        );
    }
}

fn prove_ext_prop_atom_shift8(op: ExtOp) {
    let (word, payload, max_regs, body) = build_ext_body_with_atoms(op);
    let mut jumps = smallvec::SmallVec::new();
    let result = super::verify_ext(&body, word, payload, 0, &mut jumps);
    kani::assume(result.is_ok());
    let r0 = usize::from(decode_bx(word) as u8);
    let r1 = usize::from(payload_b0(payload));
    let limit = usize::from(max_regs);
    let atom_idx = (payload >> 8) as usize;
    let atom_u16 = usize::from((payload >> 8) as u16);
    assert!(r0 < limit, "Ext destination register out of bounds");
    assert!(r1 < limit, "Ext operand register out of bounds");
    assert!(
        atom_idx <= usize::from(u16::MAX),
        "Ext atom index exceeds 16-bit operand"
    );
    assert!(
        atom_idx < body.atoms().len(),
        "Ext atom index out of bounds"
    );
    assert!(
        atom_u16 < body.atoms().len(),
        "Ext truncated atom index out of bounds"
    );
    kani::cover!(
        r0 + 1 == limit && r1 + 1 == limit && atom_idx + 1 == body.atoms().len(),
        "Ext accepts both registers at the highest slot and the last atom"
    );
}

fn prove_ext_define_atom_shift16(op: ExtOp) {
    let (word, payload, max_regs, body) = build_ext_body_with_atoms(op);
    let mut jumps = smallvec::SmallVec::new();
    let result = super::verify_ext(&body, word, payload, 0, &mut jumps);
    kani::assume(result.is_ok());
    let b0 = usize::from(payload_b0(payload));
    let b1 = usize::from(payload_b1(payload));
    let limit = usize::from(max_regs);
    let atom_idx = (payload >> 16) as usize;
    assert!(b0 < limit, "Ext first operand register out of bounds");
    assert!(b1 < limit, "Ext second operand register out of bounds");
    assert!(
        atom_idx < body.atoms().len(),
        "Ext atom index out of bounds"
    );
    kani::cover!(
        b0 + 1 == limit && b1 + 1 == limit && atom_idx + 1 == body.atoms().len(),
        "Ext accepts both registers at the highest slot and the last atom"
    );
}

fn prove_ext_scope_atom(op: ExtOp) {
    let (word, payload, max_regs, body) = build_ext_body_with_atoms(op);
    let mut jumps = smallvec::SmallVec::new();
    let result = super::verify_ext(&body, word, payload, 0, &mut jumps);
    kani::assume(result.is_ok());
    let arg0 = decode_bx(word);
    let r0 = usize::from(arg0 as u8);
    let r1 = usize::from((arg0 >> 8) as u8);
    let limit = usize::from(max_regs);
    let atom_idx = (payload & 0xFFFF) as usize;
    assert!(r0 < limit, "Ext destination register out of bounds");
    assert!(r1 < limit, "Ext source register out of bounds");
    assert!(
        atom_idx < body.atoms().len(),
        "Ext atom index out of bounds"
    );
    kani::cover!(
        r0 + 1 == limit && r1 + 1 == limit && atom_idx + 1 == body.atoms().len(),
        "Ext accepts both registers at the highest slot and the last atom"
    );
}

fn prove_ext_wide_local(op: ExtOp) {
    let (word, payload, max_regs, body) = build_ext_body(op);
    let mut jumps = smallvec::SmallVec::new();
    let result = super::verify_ext(&body, word, payload, 0, &mut jumps);
    kani::assume(result.is_ok());
    let arg0 = decode_bx(word);
    let limit = usize::from(max_regs);
    assert!(arg0 < 256, "wide local destination register out of range");
    assert!(
        payload <= u32::from(u16::MAX),
        "wide local slot out of range"
    );
    assert!(
        usize::from(arg0 as u8) < limit,
        "wide local register out of bounds"
    );
    assert!((payload as usize) < limit, "wide local slot out of bounds");
    kani::cover!(
        payload >= 256 && (payload as usize) + 1 == limit,
        "wide local accepts the highest wide slot"
    );
}
