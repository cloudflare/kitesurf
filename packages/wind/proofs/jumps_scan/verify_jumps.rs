// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![recursion_limit = "512"]
#![feature(optimize_attribute)]
#![allow(dead_code, unused_imports)]

extern crate alloc;

#[path = "../support.rs"]
mod support;
pub(crate) use support::{atom, builtins, parser, platform, shape, small_map, vm};

#[path = "../../src/error.rs"]
pub mod error;
#[path = "../../src/tuning.rs"]
mod tuning;
#[path = "../../src/value.rs"]
pub mod value;

// Load real verifier and strict_key sources so normal and mutant targets share one crate root.
// Placing the proof module inside verify grants access to verify_chunk without editing wind/src.
#[path = "../../src/compiler"]
pub mod compiler {
    #[path = "../../proofs/bytecode_shim.rs"]
    pub mod bytecode;

    mod strict_key;
    pub mod case_table {
        pub(crate) use super::strict_key::strict_key;
    }

    pub mod verify {
        include!(env!("WIND_VERIFY_SRC"));

        pub mod proof {
            include!("common.inc.rs");
            include!("base_jumps.inc.rs");
            include!("ext_jumps.inc.rs");
        }
    }
}

#[allow(dead_code)]
fn main() {}
