// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![feature(optimize_attribute)]
#![allow(dead_code, unused_imports)]

#[path = "support.rs"]
mod support;
pub(crate) use support::{atom, builtins, heap, parser, shape, small_map, vm};

#[path = "../../src/error.rs"]
pub mod error;
#[path = "../../src/tuning.rs"]
mod tuning;
#[path = "../../src/value.rs"]
pub mod value;

// Load real or mutated verify.rs and one Family B harness group via env paths.
// Keeping proof harnesses inside verify::proof reaches private verifier items without src edits.
#[path = "../../src/compiler"]
pub mod compiler {
    #[path = "../../proofs/simple_rest/bytecode_shim.rs"]
    pub mod bytecode;

    pub mod verify {
        include!(env!("WIND_VERIFY_SRC"));

        pub mod proof {
            include!("common.inc.rs");
            include!(env!("WIND_PROOF_HARNESS"));
        }
    }

    // Copied from compiler/case_table.rs to satisfy const_arrays.rs imports.
    // Family B opcodes never execute CmpConstJmp or Switch paths that call strict_key.
    pub mod case_table {
        use crate::value::Value;

        pub(crate) fn strict_key(value: Value) -> Option<Value> {
            if !value.is_f64() {
                return Some(value);
            }
            let number = value.as_f64_unchecked();
            (!number.is_nan()).then(|| Value::from_number(number + 0.0))
        }
    }
}

#[allow(dead_code)]
fn main() {}
