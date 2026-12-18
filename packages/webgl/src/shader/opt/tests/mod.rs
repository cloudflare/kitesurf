// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Optimizer unit tests split into cohesive pass-family files.

use super::*;
use crate::math::{Lane16, Lane4};
use crate::shader::ir::{
    builtin_id, BitOp, CmpOp, CompiledShader, GlApi, IntBinOp, IntUnOp, NullSampler, Op, RawShader,
    ShaderReflection, ShaderStage, TrivialFragment, VecBinOp, VecUnOp, MAX_MRT_OUTPUTS,
};
use crate::shader::vm::{FragmentBuiltins, ShaderVm};

mod part1;
mod part2;
mod part3;
mod part4;

use part1::*;
use part2::*;
use part3::*;
