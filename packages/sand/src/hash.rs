// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Keyed hashing for page-controlled text and hash-table keys.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hasher};
use std::sync::OnceLock;

const DEFAULT_KEY: [u64; 2] = [0x243f_6a88_85a3_08d3, 0x1319_8a2e_0370_7344];

static HASH_KEY: OnceLock<[u64; 2]> = OnceLock::new();

/// Sets the process-wide key once before style work; false after a table used the default.
/// Embedders must pass random bytes; without it the tables are only as strong as a public key.
pub fn set_hash_key(key: [u64; 2]) -> bool {
    HASH_KEY.set(key).is_ok()
}

#[inline]
fn key() -> [u64; 2] {
    *HASH_KEY.get_or_init(|| DEFAULT_KEY)
}

/// Mixes two words with 32-bit multiplies: Wasm has no 128-bit product and calls a helper for it.
/// Callers XOR a secret into both words first, so a page cannot make a factor zero.
#[inline]
fn fold(a: u64, b: u64) -> u64 {
    let low = (a & 0xffff_ffff).wrapping_mul(b >> 32);
    let high = (a >> 32).wrapping_mul(b & 0xffff_ffff);
    low ^ high.rotate_right(32)
}

/// The last eight bytes. `last_chunk` stays a call at `-Oz`, and this runs once per hash.
#[inline(always)]
fn last_u64(bytes: &[u8]) -> Option<u64> {
    let [.., a, b, c, d, e, f, g, h] = *bytes else {
        return None;
    };
    Some(u64::from_le_bytes([a, b, c, d, e, f, g, h]))
}

/// Overlapping reads leave no tail loop, and the length keeps texts that read alike apart.
fn hash_text_state(bytes: &[u8], state: u64, key: [u64; 2]) -> u64 {
    let [k0, k1] = key;
    // Adding the length to the keyed state makes its carry depend on the key, so the
    // page cannot cancel it by choosing the first word.
    let mut state = (state ^ k0).wrapping_add(bytes.len() as u64);
    let mut rest = bytes;
    while rest.len() > 16 {
        let Some((chunk, next)) = rest.split_first_chunk::<16>() else {
            break;
        };
        let words = u128::from_le_bytes(*chunk);
        state = fold(state ^ words as u64, (words >> 64) as u64 ^ k1) ^ k0;
        rest = next;
    }
    let (a, b) = match (rest.first_chunk(), last_u64(rest), rest) {
        (Some(first), Some(last), _) => (u64::from_le_bytes(*first), last),
        (_, _, [a, b, c, d, ..]) => {
            let first = u32::from_le_bytes([*a, *b, *c, *d]);
            let [.., a, b, c, d] = *rest else {
                return state;
            };
            (
                u64::from(first),
                u64::from(u32::from_le_bytes([a, b, c, d])),
            )
        }
        (_, _, [first, middle, .., last]) => (
            u64::from(u16::from_le_bytes([*first, *middle])),
            u64::from(*last),
        ),
        (_, _, [first, last]) => (u64::from(u16::from_le_bytes([*first, *last])), 0),
        (_, _, [only]) => (u64::from(*only), 0),
        (_, _, []) => (0, 0),
    };
    fold(state ^ a, b ^ k1)
}

/// Hashes text for a table that keeps its own secret `seed`, which saves reading the global key.
#[inline]
pub(crate) fn hash_text(bytes: &[u8], seed: u64) -> u64 {
    let key = [seed, seed.wrapping_mul(0x9e37_79b9_7f4a_7c15)];
    spread(hash_text_state(bytes, 0, key))
}

/// A secret word for seeding tables.
pub(crate) fn seed_key() -> u64 {
    let [k0, k1] = key();
    fold(k0, k1) ^ k0
}

/// Makes the low bits, which tables index by, depend on every bit of the product: short names
/// that differ in one letter share slots without it. Every step is reversible, so it adds no
/// collisions.
#[inline]
fn spread(product: u64) -> u64 {
    let folded = product ^ (product >> 32);
    folded.wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(26)
}

#[derive(Clone)]
pub struct KeyedHasher {
    state: u64,
    key: [u64; 2],
    payload: usize,
}

impl Default for KeyedHasher {
    fn default() -> Self {
        Self {
            state: 0,
            key: key(),
            payload: 0,
        }
    }
}

macro_rules! number_writes {
    ($($name:ident($ty:ty)),* $(,)?) => {
        $(
            #[inline]
            fn $name(&mut self, value: $ty) {
                self.add_number(value as u64);
            }
        )*
    };
}

impl KeyedHasher {
    /// One multiply by a secret odd number. Values below 2^32 cannot cancel without the key
    /// in lists shorter than 128 numbers, and `finish` moves the high bits down.
    #[inline]
    fn add_number(&mut self, value: u64) {
        let [k0, _] = self.key;
        self.state = self.state.wrapping_add(value).wrapping_mul(k0 | 1);
    }

    /// Variable-length bytes hashed so far, for the style pool's retained estimate.
    pub fn payload(&self) -> usize {
        self.payload
    }
}

impl Hasher for KeyedHasher {
    #[inline]
    fn finish(&self) -> u64 {
        spread(self.state)
    }

    fn write(&mut self, bytes: &[u8]) {
        self.payload = self.payload.saturating_add(bytes.len());
        self.state = hash_text_state(bytes, self.state, self.key);
    }

    number_writes!(write_u8(u8), write_u16(u16), write_u32(u32));

    /// Slices and `Vec`s hash their length through `write_length_prefix`; charge an
    /// estimate per element so owned buffers are not invisible to the pool limit.
    #[inline]
    fn write_usize(&mut self, value: usize) {
        self.add_number(value as u64);
        self.payload = self.payload.saturating_add(value.saturating_mul(32));
    }

    /// Enum tags arrive here; the default would count them as lengths.
    #[inline]
    fn write_isize(&mut self, value: isize) {
        self.add_number(value as u64);
    }

    #[inline]
    fn write_u64(&mut self, value: u64) {
        let [k0, k1] = self.key;
        self.state = fold(self.state ^ value ^ k0, value.rotate_right(32) ^ k1);
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct KeyedState;

impl BuildHasher for KeyedState {
    type Hasher = KeyedHasher;

    #[inline]
    fn build_hasher(&self) -> KeyedHasher {
        KeyedHasher::default()
    }
}

pub type TextMap<K, V> = HashMap<K, V, KeyedState>;
pub type TextSet<K> = HashSet<K, KeyedState>;

#[cfg(test)]
mod tests;
