// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Constant-array checks for bytecode verification.

use alloc::string::String;

use smallvec::SmallVec;

use crate::compiler::bytecode::{
    ChunkBody, ClassMember, ClassMemberKind, IcKind, Opcode, PicEntry, PicTable,
    TYPEOF_SWITCH_TABLE, decode_op, decode_sjx,
};
use crate::compiler::case_table::strict_key;
use crate::error::push_u64;
use crate::parser::PError as JsError;
use crate::value::Value;

use super::invalid;

#[cold]
#[inline(never)]
#[optimize(size)]
pub(super) fn verify_const_arrays(body: &ChunkBody) -> Result<(), JsError> {
    let mut string_consts: Option<crate::small_map::SmallSet<u64>> = None;
    for array in body.const_arrays() {
        if array.len() > crate::builtins::MAX_DENSE_ARRAY_LEN as usize {
            return Err(invalid("const array length out of range"));
        }
        let crate::compiler::bytecode::ConstArray::Values(values) = array else {
            continue;
        };
        for &value in values.iter() {
            if !crate::compiler::bytecode::ConstArray::is_primitive_value(value) {
                return Err(invalid("const array contains non-primitive value"));
            }
            if !value.is_string() {
                continue;
            }
            let consts = string_consts.get_or_insert_with(|| {
                body.consts
                    .iter()
                    .copied()
                    .filter(|entry| entry.is_string())
                    .map(|entry| entry.to_bits())
                    .collect()
            });
            if !consts.contains(&value.to_bits()) {
                return Err(invalid("const array string is not a constant"));
            }
        }
    }
    Ok(())
}

#[cold]
#[optimize(size)]
pub(crate) fn verify_pic_table(table: &PicTable) -> Result<(), &'static str> {
    const UNINIT: u8 = IcKind::Uninitialized as u8;
    const OWN_INLINE: u8 = IcKind::OwnInline as u8;
    const OWN_OVERFLOW: u8 = IcKind::OwnOverflow as u8;
    const PROTO_CONST: u8 = IcKind::ProtoConst as u8;
    const TRANSITION_INLINE: u8 = IcKind::TransitionInline as u8;
    const ARRAY_LENGTH: u8 = IcKind::ArrayLength as u8;
    const STRING_LENGTH: u8 = IcKind::StringLength as u8;
    const DICTIONARY: u8 = IcKind::Dictionary as u8;
    const ACCESSOR: u8 = IcKind::Accessor as u8;
    const TYPED_LENGTH: u8 = IcKind::TypedLength as u8;
    const TRANSITION_OVERFLOW: u8 = IcKind::TransitionOverflow as u8;
    const OWN_ACCESSOR: u8 = IcKind::OwnAccessor as u8;
    const OVERFLOW_BIT: u32 = 1 << 31;

    let mut empty = false;
    for index in 0..table.shape_aux.len() {
        let shape_aux = table.shape_aux[index];
        let slot_or_target = table.slot_or_target[index];
        if shape_aux == PicEntry::EMPTY_SHAPE_AUX {
            if slot_or_target != 0 {
                return Err("empty pic sentinel has non-zero target");
            }
            empty = true;
            continue;
        }
        if empty {
            return Err("pic entry after empty sentinel");
        }
        let aux = (shape_aux >> 32) as u32;
        let raw_kind = (aux & 0xFF) as u8;
        let meta = aux >> 8;
        let valid = match raw_kind {
            UNINIT => meta == 0,
            OWN_INLINE => meta <= 1 && slot_or_target <= 0x7FFF,
            OWN_OVERFLOW => meta <= 1 && (slot_or_target & !OVERFLOW_BIT) <= u32::from(u16::MAX),
            PROTO_CONST | TRANSITION_OVERFLOW => meta <= u32::from(u16::MAX),
            TRANSITION_INLINE => meta <= 0xFF,
            ARRAY_LENGTH | STRING_LENGTH | DICTIONARY => meta == 0 && slot_or_target == 0,
            ACCESSOR => meta <= 1,
            TYPED_LENGTH => meta <= 2 && slot_or_target == 0,
            OWN_ACCESSOR => meta <= 1 && slot_or_target <= u32::from(u16::MAX),
            _ => false,
        };
        if !valid {
            return Err("invalid pic entry kind or metadata");
        }
    }
    Ok(())
}

pub(super) fn verify_class_defs(body: &ChunkBody) -> Result<(), JsError> {
    for def in body.class_defs() {
        let children = body.child_chunks().len();
        if usize::from(def.ctor_child) >= children {
            return Err(invalid("class constructor child out of range"));
        }
        if def.name_const != u16::MAX {
            let Some(value) = body.consts.get(usize::from(def.name_const)) else {
                return Err(invalid("class name constant out of range"));
            };
            if !value.is_string() {
                return Err(invalid("class name constant is not a string"));
            }
        }
        if def.fields_child != u16::MAX && usize::from(def.fields_child) >= children {
            return Err(invalid("class fields child out of range"));
        }
        verify_class_members(body, &def.proto_members, false)?;
        verify_class_members(body, &def.static_members, true)?;
    }
    Ok(())
}

fn verify_class_members(
    body: &ChunkBody,
    members: &[ClassMember],
    allow_const: bool,
) -> Result<(), JsError> {
    let children = body.child_chunks().len();
    for member in members {
        match member.kind {
            ClassMemberKind::Method { child_idx, .. } => {
                check_class_child(child_idx, children)?;
            }
            ClassMemberKind::Getter { get_idx, .. } => {
                check_class_child(get_idx, children)?;
            }
            ClassMemberKind::AccessorPair {
                get_idx, set_idx, ..
            } => {
                check_class_child(get_idx, children)?;
                check_class_child(set_idx, children)?;
            }
            ClassMemberKind::ConstField { const_idx } => {
                if !allow_const {
                    return Err(invalid("class prototype member is a constant field"));
                }
                if usize::from(const_idx) >= body.consts.len() {
                    return Err(invalid("class member constant out of range"));
                }
            }
        }
    }
    Ok(())
}

fn check_class_child(index: u16, children: usize) -> Result<(), JsError> {
    if index != u16::MAX && usize::from(index) >= children {
        return Err(invalid("class member child out of range"));
    }
    Ok(())
}

/// The interpreter reads one of the constants and then one of the jumps without another check.
/// The jumps are ordinary instructions, whose targets are checked like those of all others.
#[optimize(size)]
fn switch_table_error(pc: usize) -> JsError {
    let mut message = String::with_capacity(40);
    message.push_str("invalid switch table at pc ");
    push_u64(&mut message, pc as u64);
    invalid(message)
}

#[optimize(size)]
pub(super) fn verify_switch(
    body: &ChunkBody,
    pc: usize,
    slots: usize,
    jumps_list: &mut SmallVec<[(usize, i64); 8]>,
) -> Result<(), JsError> {
    let first = body.code.get(pc + 1).copied();
    let is_typeof = first == Some(TYPEOF_SWITCH_TABLE);
    let table_end = pc + 2 + slots + usize::from(!is_typeof);
    let Some(table) = body.code.get(pc + 2..table_end) else {
        return Err(switch_table_error(pc));
    };
    let jumps_ok = table.iter().all(|&word| decode_op(word) == Opcode::Jmp);
    let valid = if is_typeof {
        slots == 8 && jumps_ok
    } else {
        let cases = first.and_then(|start| {
            let start = start as usize;
            body.consts.get(start..start.checked_add(slots)?)
        });
        let seed_ok = first.is_some_and(|start| {
            (start as usize)
                .checked_add(slots)
                .and_then(|at| at.checked_add(2).map(|end| (at, end)))
                .and_then(|(at, end)| body.consts.get(at..end))
                .is_some_and(|seed| seed.iter().all(|value| value.as_i32().is_some()))
        });
        slots.is_power_of_two()
            && cases.is_some_and(|cases| cases.iter().all(|&case| is_strict_key(case)))
            && seed_ok
            && jumps_ok
    };
    if !valid {
        return Err(switch_table_error(pc));
    }
    for (offset, &word) in table.iter().enumerate() {
        let jump_pc = pc + 2 + offset;
        let delta = decode_sjx(word);
        if delta < 0 {
            let mut message = String::with_capacity(56);
            message.push_str("switch jump at pc ");
            push_u64(&mut message, jump_pc as u64);
            message.push_str(" is not forward");
            return Err(invalid(message));
        }
        jumps_list.push((jump_pc, (jump_pc as i64) + 1 + i64::from(delta)));
    }
    Ok(())
}

/// The interpreter takes equal bits for equal values, which is wrong for NaN. It also does not
/// compare the integer 0 with a constant that has other bits, although -0 would be equal to it.
#[optimize(size)]
pub(super) fn is_strict_key(constant: Value) -> bool {
    strict_key(constant) == Some(constant)
}
