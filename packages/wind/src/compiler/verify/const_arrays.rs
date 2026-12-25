// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Constant-array checks for bytecode verification.

use crate::compiler::bytecode::ChunkBody;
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
