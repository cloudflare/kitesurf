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
mod tests {
    use super::*;

    #[test]
    fn payload_counts_lengths_and_text_but_not_enum_tags() {
        #[derive(Hash)]
        #[allow(dead_code)]
        enum Tag {
            A,
            B,
            C,
        }
        let payload = |value: &dyn Fn(&mut KeyedHasher)| {
            let mut hasher = KeyedHasher::default();
            value(&mut hasher);
            hasher.payload()
        };
        assert_eq!(payload(&|h| Tag::C.hash(h)), 0);
        assert_eq!(payload(&|h| 7u32.hash(h)), 0);
        assert_eq!(payload(&|h| "abcd".hash(h)), 4);
        assert_eq!(payload(&|h| [1u32, 2, 3][..].hash(h)), 3 * 32 + 12);
    }

    #[test]
    fn texts_of_different_length_do_not_share_a_hash() {
        for (short, long) in [
            ("bccccccc", "bcccccccc"),
            ("bccc", "bcccc"),
            ("xy\u{1}", "xy"),
        ] {
            assert_ne!(
                hash_text(short.as_bytes(), SEED),
                hash_text(long.as_bytes(), SEED),
                "{short:?} and {long:?} collide under every key"
            );
        }
    }
    use crate::atom::seeded_hash;
    use crate::computed::hash_item;
    use std::collections::HashSet;
    use std::hash::Hash;

    /// Table seeds are mixed; a zero half, as in a small number, would cancel input bytes.
    const SEED: u64 = 0x243f_6a88_85a3_08d3;

    fn crafted_strings(custom_prop: bool, count: u64) -> Vec<String> {
        const SEED1: u64 = 0x243f_6a88_85a3_08d3;
        const PREVENT_ZERO: u64 = 0xa409_3822_299f_31d0;
        const ALPHA: &[u8; 64] =
            b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_-";
        fn mix(x: u64, y: u64) -> u64 {
            let full = u128::from(x).wrapping_mul(u128::from(y));
            (full as u64) ^ ((full >> 64) as u64)
        }
        let ok = |word: u64| word.to_le_bytes().iter().all(|byte| ALPHA.contains(byte));
        let y0 = *b"aaaaaaaa";
        let (x0, x2) = (0u64..)
            .find_map(|i| {
                let b0 = ALPHA[(i & 63) as usize];
                let b1 = ALPHA[((i >> 6) & 63) as usize];
                let b2 = ALPHA[((i >> 12) & 63) as usize];
                let b3 = ALPHA[((i >> 18) & 63) as usize];
                let b4 = ALPHA[((i >> 24) & 63) as usize];
                let x0 = if custom_prop {
                    [b'-', b'-', b0, b1, b2, b3, b4, b'a']
                } else {
                    [b'a', b0, b1, b2, b3, b4, b'a', b'a']
                };
                let t0 = mix(
                    SEED1 ^ u64::from_le_bytes(x0),
                    PREVENT_ZERO ^ u64::from_le_bytes(y0),
                );
                ok(t0).then(|| (x0, t0.to_le_bytes()))
            })
            .expect("crafted prefix");
        (0..count)
            .map(|n| {
                let mut bytes = [b'a'; 64];
                bytes[0..8].copy_from_slice(&x0);
                bytes[32..40].copy_from_slice(&x2);
                for (k, slot) in bytes[40..48].iter_mut().enumerate() {
                    *slot = ALPHA[((n >> (k * 6)) & 63) as usize];
                }
                String::from_utf8(bytes.to_vec()).expect("ascii")
            })
            .collect()
    }

    #[test]
    fn crafted_keys_spread_across_hashes() {
        for custom_prop in [false, true] {
            let strings = crafted_strings(custom_prop, 512);
            let atom_slots: HashSet<u32> = strings
                .iter()
                .map(|text| seeded_hash(0x9e37_79b9_7f4a_7c15, text) & 1023)
                .collect();
            assert!(atom_slots.len() > 256, "atom slots: {}", atom_slots.len());
            let item_hashes: HashSet<u32> = strings
                .iter()
                .map(|text| {
                    let list = vec![text.clone()];
                    hash_item(&list)
                })
                .collect();
            assert!(
                item_hashes.len() > 256,
                "item hashes: {}",
                item_hashes.len()
            );
        }
    }

    #[test]
    fn different_keys_hash_same_text_differently() {
        let text = b"page-controlled text";
        assert_ne!(
            hash_text_state(text, 0, [0x1111_1111, 0x2222_2222]),
            hash_text_state(text, 0, [0x3333_3333, 0x4444_4444])
        );
    }

    #[test]
    fn single_byte_changes_hash_at_every_position() {
        let base: Vec<u8> = (0..48u8)
            .map(|i| i.wrapping_mul(37).wrapping_add(11))
            .collect();
        for len in 0..=48 {
            let original = &base[..len];
            let original_hash = hash_text(original, SEED);
            for (pos, &byte) in original.iter().enumerate() {
                let mut changed = original.to_vec();
                *changed.get_mut(pos).expect("position in range") = byte ^ 0x40;
                assert_ne!(
                    hash_text(&changed, SEED),
                    original_hash,
                    "len {len} pos {pos}"
                );
            }
        }
    }

    #[test]
    fn short_names_fill_the_low_bits() {
        let mut slots = std::collections::HashSet::new();
        let letters = b"abcdefghijklmnop";
        for first in letters {
            for second in letters {
                for third in letters {
                    slots.insert(hash_text(&[*first, *second, *third], SEED) & 4095);
                }
            }
        }
        // 4096 random picks out of 4096 slots leave about 63% of them used.
        assert!(slots.len() > 2300, "{} slots", slots.len());
    }

    #[test]
    fn split_text_hashes_differently() {
        #[derive(Hash)]
        struct Pair(String, String);
        let mut first = KeyedHasher::default();
        Pair("ab".to_owned(), "c".to_owned()).hash(&mut first);
        let mut second = KeyedHasher::default();
        Pair("a".to_owned(), "bc".to_owned()).hash(&mut second);
        assert_ne!(first.finish(), second.finish());
    }

    #[test]
    fn set_hash_key_rejects_after_default_use() {
        let _ = KeyedHasher::default();
        assert!(!set_hash_key([0x5555_5555, 0x6666_6666]));
    }

    #[test]
    fn equal_text_and_lookup_forms_agree() {
        assert_eq!(hash_text(b"same", SEED), hash_text(b"same", SEED));
        let mut owned = KeyedHasher::default();
        "lookup".to_owned().hash(&mut owned);
        let mut borrowed = KeyedHasher::default();
        "lookup".hash(&mut borrowed);
        assert_eq!(owned.finish(), borrowed.finish());
        let mut map: TextMap<String, u32> = TextMap::default();
        map.insert("lookup".to_owned(), 7);
        assert_eq!(map.get("lookup"), Some(&7));
    }
}
