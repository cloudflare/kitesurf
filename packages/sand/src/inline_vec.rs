// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Short lists that stay off the heap.

/// Vector with inline storage for up to `N` elements and heap storage beyond that.
pub type InlineVec<T, const N: usize> = smallvec::SmallVec<[T; N]>;
