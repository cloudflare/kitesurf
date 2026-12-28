// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![feature(optimize_attribute)]
#![recursion_limit = "512"]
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

// Load verify.rs via WIND_VERIFY_SRC so real and mutant targets share one crate root.
// The child proof module accesses private verifier items without editing packages/wind/src.
#[path = "../../src/compiler"]
pub mod compiler {
    #[path = "../../proofs/windows/bytecode_shim.rs"]
    pub mod bytecode;

    pub mod verify {
        include!(env!("WIND_VERIFY_SRC"));

        pub mod proof {
            include!("common.inc.rs");
            include!("c1_base_windows.inc.rs");
            include!("c2_ext_seq_windows.inc.rs");
            include!("c3_ext_call_windows.inc.rs");
            include!("c4_ext_regexp_forin.inc.rs");
        }
    }

    // Minimal strict_key copy so verify/const_arrays.rs compiles; unused by window opcodes.
    // Proofs for CmpConstJmp or Switch must bind the real strict_key leaf module instead.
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
