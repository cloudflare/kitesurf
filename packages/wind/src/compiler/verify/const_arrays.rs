// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Constant-array checks for bytecode verification.

use crate::compiler::bytecode::{ChunkBody, ClassMember, ClassMemberKind};
use crate::parser::PError as JsError;

use super::invalid;

#[cold]
#[inline(never)]
#[optimize(size)]
pub(super) fn verify_const_arrays(body: &ChunkBody) -> Result<(), JsError> {
    let mut string_consts: Option<rustc_hash::FxHashSet<u64>> = None;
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
