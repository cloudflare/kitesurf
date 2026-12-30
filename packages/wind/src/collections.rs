// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Hash map and set aliases backed by `hashbrown` with Wind's existing hashers.
//! Replaces `std::collections` and `rustc_hash`'s `std`-gated aliases under `no_std`.

pub use hashbrown::{HashMap, HashSet, hash_map, hash_set};

pub type FxHashMap<K, V> = hashbrown::HashMap<K, V, rustc_hash::FxBuildHasher>;
pub type FxHashSet<T> = hashbrown::HashSet<T, rustc_hash::FxBuildHasher>;
pub(crate) type SeededHashSet<T> = hashbrown::HashSet<T, crate::hash::SeededBuildHasher>;
