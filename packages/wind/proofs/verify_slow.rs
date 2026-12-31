// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![feature(optimize_attribute)]
#![allow(dead_code, unused_imports)]
#![recursion_limit = "512"]

extern crate alloc;

#[path = "support.rs"]
mod support;
pub(crate) use support::{atom, builtins, parser, platform, shape, small_map, vm};

#[path = "../src/error.rs"]
pub mod error;
#[path = "../src/tuning.rs"]
mod tuning;
#[path = "../src/value.rs"]
pub mod value;

// Load the verifier source through WIND_VERIFY_SRC so real and mutant targets share one root.
// The child proof module reaches private verifier functions without editing packages/wind/src.
#[path = "../src/compiler"]
pub mod compiler {
    #[path = "../../proofs/bytecode_shim.rs"]
    pub mod bytecode;

    pub mod verify {
        include!(env!("WIND_VERIFY_SRC"));

        pub mod proof {
            include!("verify_slow_harness.inc.rs");
        }
    }

    mod strict_key;
    pub mod case_table {
        pub(crate) use super::strict_key::strict_key;
    }
}
