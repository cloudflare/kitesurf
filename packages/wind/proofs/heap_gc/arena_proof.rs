// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![feature(optimize_attribute)]
#![allow(dead_code, unused_imports)]

extern crate alloc;

pub(crate) const BOUNDED_VEC_CAP: usize = 4;

mod bounded_vec;

#[path = "../../src/cold_sort.rs"]
pub(crate) mod cold_sort;
#[path = "../../src/value.rs"]
pub mod value;

// Bind real heap leaf modules alongside real or mutated arena.rs via env paths.
// Placing proofs in a child module reaches private ArenaMeta fields without src edits.
#[path = "../../src/heap"]
pub mod heap {
    pub const PAGE_GRANULES: u32 = 1024;

    pub(crate) mod bits {
        include!(env!("WIND_BITS_SRC"));
    }

    pub mod budget;

    mod parts {
        include!(env!("WIND_PARTS_SRC"));
    }

    mod trim {
        pub(super) const MIN_TRIM_BYTES: usize = 64 * 1024;
    }

    pub mod arena {
        include!(env!("WIND_ARENA_SRC"));

        pub mod proof {
            include!("arena_harnesses.inc.rs");
        }
    }
}

#[allow(dead_code)]
fn main() {}
