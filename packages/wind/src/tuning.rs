// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compile-time switches for the parts of the numeric code that are still to be measured alone.
//! Every combination is correct, so a variant needs one changed line and nothing else.

/// The interpreter loop contains the fast paths of `GetElemAt` and `SetElemAt`. Otherwise it only
/// calls one function for each, which costs a call but keeps the loop small.
pub(crate) const ELEMENT_INLINE: bool = true;

/// 160 locals get a register instead of 64, the most used ones first, and reading one of the
/// others is a `Mov`.
pub(crate) const MANY_LOCALS: bool = true;

/// Loops test at their end, constant conditions are not tested at all, and a jump to another
/// jump goes where that one goes.
pub(crate) const LOOP_AT_END: bool = true;

/// `CmpJmp` and `CmpImmJmp` compare unsigned, and `BinaryConst` knows every comparison.
/// Those cases run outside of the interpreter loop.
pub(crate) const COMPARISONS: bool = true;

/// `AddWrap` adds and cuts the sum to 32 bits or fewer.
/// Without it that takes two instructions.
pub(crate) const WRAPPED_SUMS: bool = true;

/// The compiler works out which locals only their function can change and which always hold
/// integers. Otherwise it treats all of them as if a closure could write anything to them.
pub(crate) const INTEGER_FACTS: bool = true;
