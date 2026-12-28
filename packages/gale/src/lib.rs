// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Gale's compiler: it compiles hot functions from source plus a profile into Wasm, for the next
//! visit to link and call.

pub mod build;
pub mod code;
pub mod emit;
pub mod hints;
pub mod locals;
mod opt;
pub mod preamble;

pub use build::{Options, Output, compile, compile_live, compile_profile};
pub use hints::{FnHints, Hints, proof};

pub(crate) use wind::vm::gale::*;
