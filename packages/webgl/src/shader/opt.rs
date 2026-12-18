// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Bytecode optimizer, register allocator, trivial-shader classifier, and bounds verifier.
//! Pipeline: copy propagation and dead-op elimination, basic-block CSE with `MulAdd`/`SinCos`
//! fusion, draw-invariant hoisting plus reciprocal division, masked-store sinking, vector-run
//! coalescing, linear-scan register allocation, then bounds/mask-depth verification.

use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::hash::{BuildHasher, Hash, Hasher};

use crate::math::Lane4;
use crate::shader::ir::{
    needs_quad_neighbours, BitOp, BitUnOp, CmpOp, CompiledShader, IntBinOp, IntUnOp, Op, RawShader,
    ShaderStage, TrivialFragment, VecBinOp, VecUnOp, MASK_STACK_DEPTH,
};

#[macro_use]
mod macros;

mod algebraic;
mod analysis;
mod classify;
mod common;
mod const_fold;
mod control_flow;
mod copy_prop;
mod cse;
mod dce;
mod fusion;
mod pipeline;
mod reduction;
mod regalloc;
mod setup;
mod uniform;
mod vectorize;

#[cfg(test)]
mod tests;

use algebraic::*;
use analysis::*;
use classify::*;
use common::*;
use const_fold::*;
use control_flow::*;
use copy_prop::*;
use cse::*;
use dce::*;
use fusion::*;
use regalloc::*;
use setup::*;
use uniform::*;
use vectorize::*;

pub use analysis::verify;
pub use classify::classify_trivial;
pub use dce::live_registers;
pub use pipeline::{branch_uniform_slots, optimize_and_verify, specialize_uniforms};
