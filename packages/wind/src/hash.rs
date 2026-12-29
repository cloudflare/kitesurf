// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Keyed hashing primitives backed by one per-instance seed.

use core::hash::{BuildHasher, Hasher};
use core::sync::atomic::{AtomicU64, Ordering};
use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::collections::hash_map::RandomState;
use std::sync::OnceLock;

const SECRET0: u64 = 0x2d35_8dcc_aa6c_78a5;
const SECRET1: u64 = 0x8bb8_4b93_962e_acc9;
const SECRET2: u64 = 0x4b33_a62e_d433_d4a3;
const ODD_HALVES: u64 = 0x0000_0001_0000_0001;
const MIX32_MUL: u32 = 0x85eb_ca6b;
pub(crate) const U32_SECRET0: u64 = SECRET0;
pub(crate) const U32_SECRET1: u64 = SECRET1;
pub(crate) const U32_ODD_HALVES: u64 = ODD_HALVES;
pub(crate) const STRING_HASH_DOMAIN: u64 = 0xa5a5_5a5a_3c6e_f372;

static SEED: AtomicU64 = AtomicU64::new(0);
static SEED_SOURCE: OnceLock<fn() -> u64> = OnceLock::new();

#[cfg(test)]
thread_local! {
    static SEED_READS: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
}

/// Installs the embedder's one-shot entropy source for this Wasm instance.
pub fn set_seed_source(source: fn() -> u64) {
    let _ = SEED_SOURCE.set(source);
}

#[cold]
#[inline(never)]
fn init_seed() -> u64 {
    let raw = if let Some(&source) = SEED_SOURCE.get() {
        splitmix64(source() ^ SECRET0)
    } else {
        #[cfg(target_arch = "wasm32")]
        {
            panic!(
                "wind hash seed source not installed on wasm32: call wind::set_seed_source() before running JS"
            );
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let a = RandomState::new().hash_one(SECRET0);
            let b = RandomState::new().hash_one(SECRET1);
            splitmix64(a ^ b.rotate_left(31))
        }
    };
    let non_zero = if raw == 0 { SECRET1 } else { raw };
    match SEED.compare_exchange(0, non_zero, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => non_zero,
        Err(existing) => existing,
    }
}

/// Returns the immutable per-instance hash seed, lazily initializing it on first use.
#[inline(always)]
pub(crate) fn seed() -> u64 {
    #[cfg(test)]
    SEED_READS.with(|reads| reads.set(reads.get() + 1));
    let value = SEED.load(Ordering::Relaxed);
    if value != 0 { value } else { init_seed() }
}

#[cfg(test)]
pub(crate) fn raw_seed_for_test() -> u64 {
    SEED.load(Ordering::Acquire)
}

#[cfg(test)]
pub(crate) fn seed_reads_for_test() -> usize {
    SEED_READS.with(core::cell::Cell::get)
}

#[inline(always)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) const fn mum_wide(a: u64, b: u64) -> u64 {
    let prod = (a as u128).wrapping_mul(b as u128);
    (prod as u64) ^ ((prod >> 64) as u64)
}

/// Wasm32-friendly fold using two 64-bit multiplies of swapped 32-bit halves (no `__multi3`).
#[inline(always)]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) const fn mum_32(a: u64, b: u64) -> u64 {
    let (lx, hx, ly, hy) = (a as u32 as u64, a >> 32, b as u32 as u64, b >> 32);
    lx.wrapping_mul(hy) ^ hx.wrapping_mul(ly).rotate_right(32)
}

#[inline(always)]
pub(crate) const fn mum(a: u64, b: u64) -> u64 {
    #[cfg(target_arch = "wasm32")]
    {
        mum_32(a, b)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        mum_wide(a, b)
    }
}

/// Stafford variant 13 SplitMix64 finalizer for key derivation and PRNG seeding.
#[inline(always)]
pub(crate) const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Keyed 64-bit avalanche hash of a `u64` value (handles full IEEE-754 floats and tags).
#[inline(always)]
pub(crate) const fn hash_u64(seed: u64, value: u64) -> u64 {
    let (k0, k1) = (seed ^ SECRET0, seed.wrapping_add(SECRET1) | ODD_HALVES);
    mum(mum(value ^ k0, k1) ^ SECRET2, k0 | ODD_HALVES)
}

/// Derives the `(k0, k1)` pair consumed by `hash_u32_keyed` for a domain-separated seed.
/// XOR derivation lets callers fold domain tags into `SECRET0` and `SECRET1` at compile time.
#[inline(always)]
pub(crate) const fn u32_keys(seed: u64) -> (u64, u64) {
    (seed ^ SECRET0, (seed ^ SECRET1) | ODD_HALVES)
}

/// Finishes a pre-XORed 64-bit keyed multiply with an invertible 32-bit mix.
/// Rotating by 16 places the mixed upper product bits into the low bucket-index bits.
#[inline(always)]
pub(crate) const fn hash_u32_mixed(x_xor_k0: u64, k1: u64) -> u32 {
    let mixed = x_xor_k0.wrapping_mul(k1);
    let h = ((mixed >> 32) ^ (mixed >> 48)) as u32;
    h.wrapping_mul(MIX32_MUL).rotate_right(16)
}

/// Pre-keyed multiply-shift hash with an invertible 32-bit finalizer for bulk loops.
/// Breaks linear-stride progressions while using one 64-bit and one 32-bit multiply.
#[inline(always)]
pub(crate) const fn hash_u32_keyed(k0: u64, k1: u64, value: u32) -> u32 {
    hash_u32_mixed((value as u64) ^ k0, k1)
}

/// Keyed 32-bit hash for integer, object-id, and pre-hashed keys without pre-seed folding.
/// Derives domain keys from `seed` and delegates to the same mix used in bulk loops.
#[inline(always)]
pub(crate) const fn hash_u32(seed: u64, value: u32) -> u32 {
    let (k0, k1) = u32_keys(seed);
    hash_u32_keyed(k0, k1, value)
}

/// Keyed nonzero hash over up to 12 zero-padded ASCII bytes packed into `(w0, w1, len)`.
/// Two parallel keyed multiplies and an invertible mix keep all string forms bit-identical.
#[inline(always)]
pub(crate) const fn hash_short_words(seed: u64, w0: u64, w1: u32, len: u32) -> u32 {
    let hi = ((w1 as u64) << 4) | (len as u64);
    let k0 = seed ^ SECRET0;
    let k1 = seed.wrapping_add(SECRET1) | ODD_HALVES;
    let k2 = (seed.rotate_left(23) ^ SECRET2) | ODD_HALVES;
    let a = (w0 ^ k0).wrapping_mul(k1);
    let b = (hi ^ k0).wrapping_mul(k2);
    let f = (a ^ (a >> 32) ^ b ^ (b >> 32)) as u32;
    let h = (f ^ (f >> 16)).wrapping_mul(MIX32_MUL);
    let out = h ^ (h >> 15);
    if out == 0 { 1 } else { out }
}

/// Folds a 64-bit keyed text hash into a nonzero 32-bit slot so `0` stays the unset sentinel.
/// Shared by flat, wide, and streaming string paths so every form produces the same hash.
#[inline(always)]
pub(crate) const fn fold_u64_nonzero(hash: u64) -> u32 {
    let folded = (hash ^ (hash >> 32)) as u32;
    if folded == 0 { 1 } else { folded }
}

#[inline(always)]
fn pair_u64_le(chunk: &[u8; 16]) -> (u64, u64) {
    let a = u64::from_le_bytes([
        chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
    ]);
    let b = u64::from_le_bytes([
        chunk[8], chunk[9], chunk[10], chunk[11], chunk[12], chunk[13], chunk[14], chunk[15],
    ]);
    (a, b)
}

// Outlines the >16-byte loop so the hot short-identifier path stays small and
// free of panicking slice bounds checks.
#[cold]
#[inline(never)]
fn hash_bytes_long(k0: u64, k1: u64, bytes: &[u8]) -> u64 {
    let mut acc = k0 ^ SECRET2;
    let mut rest = bytes;
    while rest.len() > 16 {
        let Some((chunk, tail)) = rest.split_first_chunk::<16>() else {
            break;
        };
        let (a, b) = pair_u64_le(chunk);
        acc = mum(a ^ k0, b ^ acc) ^ k1;
        rest = tail;
    }
    if let Some(last) = bytes.last_chunk::<16>() {
        let (a, b) = pair_u64_le(last);
        acc = mum(a ^ k0, b ^ acc) ^ k1;
    }
    mum(acc ^ (bytes.len() as u64), k0 ^ SECRET0)
}

// Uses fixed-size chunk loads so 1..16 byte identifiers hash without bounds-check
// panics while keeping full two-round keyed mixing.
#[inline]
pub(crate) fn hash_bytes(seed: u64, bytes: &[u8]) -> u64 {
    let len = bytes.len();
    let (k0, k1) = (seed ^ SECRET0, seed.wrapping_add(SECRET1) | ODD_HALVES);
    let k0_odd = k0 | ODD_HALVES;
    if len <= 8 {
        if let (Some(&head), Some(&tail)) = (bytes.first_chunk::<4>(), bytes.last_chunk::<4>()) {
            let packed =
                u64::from(u32::from_le_bytes(head)) | (u64::from(u32::from_le_bytes(tail)) << 32);
            return mum(mum(packed ^ k0, (len as u64) ^ k1) ^ SECRET2, k0_odd);
        }
        let packed = match bytes {
            [] => return mum(k0 ^ SECRET2, k1),
            [a] => u64::from(*a) | (1u64 << 24),
            [a, b] => u64::from(*a) | (u64::from(*b) << 8) | (2u64 << 24),
            [a, b, c, ..] => {
                u64::from(*a) | (u64::from(*b) << 8) | (u64::from(*c) << 16) | ((len as u64) << 24)
            }
        };
        return mum(mum(packed ^ k0, k1) ^ SECRET2, k0_odd);
    }
    if len <= 16
        && let (Some(&head), Some(&tail)) = (bytes.first_chunk::<8>(), bytes.last_chunk::<8>())
    {
        let (a, b) = (u64::from_le_bytes(head), u64::from_le_bytes(tail));
        return mum(mum(a ^ k0, b ^ k1) ^ (len as u64), k0 ^ SECRET2);
    }
    hash_bytes_long(k0, k1, bytes)
}

#[inline(always)]
fn pack_tail(iter: impl Iterator<Item = u64>, count: usize) -> (u64, u64) {
    let (mut a, mut b) = (0u64, 0u64);
    for (idx, unit) in iter.take(count).enumerate() {
        if idx < 4 {
            a |= unit << (idx * 16);
        } else {
            b |= unit << ((idx - 4) * 16);
        }
    }
    (a, b)
}

#[inline(always)]
fn pack4_arr<T: Copy + Into<u64>>(items: &[T; 4]) -> u64 {
    items[0].into() | (items[1].into() << 16) | (items[2].into() << 32) | (items[3].into() << 48)
}

#[inline(always)]
fn pack_up_to_4<T: Copy + Into<u64>>(items: &[T]) -> u64 {
    match items {
        [] => 0,
        [a] => (*a).into(),
        [a, b] => (*a).into() | ((*b).into() << 16),
        [a, b, c] => (*a).into() | ((*b).into() << 16) | ((*c).into() << 32),
        [a, b, c, d, ..] => {
            (*a).into() | ((*b).into() << 16) | ((*c).into() << 32) | ((*d).into() << 48)
        }
    }
}

// Outlines the >=8-unit loop so short string map lookups stay compact when inlined
// into collection hashing while matching `hash_u16_iter` bit for bit.
#[inline(never)]
fn hash_u16_slice_long<T: Copy + Into<u64>>(k0: u64, k1: u64, items: &[T]) -> u64 {
    let mut acc = k0 ^ SECRET2;
    let mut rest = items;
    while let Some((chunk, tail)) = rest.split_first_chunk::<8>() {
        let a = chunk[0].into()
            | (chunk[1].into() << 16)
            | (chunk[2].into() << 32)
            | (chunk[3].into() << 48);
        let b = chunk[4].into()
            | (chunk[5].into() << 16)
            | (chunk[6].into() << 32)
            | (chunk[7].into() << 48);
        acc = mum(a ^ k0, b ^ acc) ^ k1;
        rest = tail;
    }
    if !rest.is_empty() {
        let (a, b) = match rest.split_first_chunk::<4>() {
            Some((head, tail)) => (pack4_arr(head), pack_up_to_4(tail)),
            None => (pack_up_to_4(rest), 0),
        };
        acc = mum(a ^ k0, b ^ acc) ^ k1;
    }
    mum(acc ^ (items.len() as u64), k0 ^ SECRET0)
}

#[inline]
fn hash_u16_slice<T: Copy + Into<u64>>(seed: u64, items: &[T]) -> u64 {
    let (k0, k1) = (seed ^ SECRET0, seed.wrapping_add(SECRET1) | ODD_HALVES);
    let len = items.len();
    if len == 0 {
        return mum(k0 ^ SECRET2, k0 ^ SECRET0);
    }
    if len <= 4 {
        let acc = mum(pack_up_to_4(items) ^ k0, k0 ^ SECRET2) ^ k1;
        return mum(acc ^ (len as u64), k0 ^ SECRET0);
    }
    if len < 8
        && let Some((head, tail)) = items.split_first_chunk::<4>()
    {
        let acc = mum(pack4_arr(head) ^ k0, pack_up_to_4(tail) ^ k0 ^ SECRET2) ^ k1;
        return mum(acc ^ (len as u64), k0 ^ SECRET0);
    }
    hash_u16_slice_long(k0, k1, items)
}

/// Keyed hash over UTF-16 code units; agrees bit-for-bit with `hash_latin1_as_u16s`.
#[inline]
pub(crate) fn hash_u16s(seed: u64, units: &[u16]) -> u64 {
    hash_u16_slice(seed, units)
}

/// Keyed hash over Latin-1 bytes widened to UTF-16 code units; matches `hash_u16s`.
#[inline]
pub(crate) fn hash_latin1_as_u16s(seed: u64, bytes: &[u8]) -> u64 {
    hash_u16_slice(seed, bytes)
}

/// Streaming keyed hash over UTF-16 code units; agrees bit-for-bit with `hash_u16s`.
pub(crate) fn hash_u16_iter(seed: u64, len: usize, mut iter: impl Iterator<Item = u16>) -> u64 {
    let (k0, k1) = (seed ^ SECRET0, seed.wrapping_add(SECRET1) | ODD_HALVES);
    let (mut acc, mut rem) = (k0 ^ SECRET2, len);
    while rem >= 8 {
        let (a, b) = pack_tail((&mut iter).map(u64::from), 8);
        acc = mum(a ^ k0, b ^ acc) ^ k1;
        rem -= 8;
    }
    if rem > 0 {
        let (a, b) = pack_tail((&mut iter).map(u64::from), rem);
        acc = mum(a ^ k0, b ^ acc) ^ k1;
    }
    mum(acc ^ (len as u64), k0 ^ SECRET0)
}

/// Stateful `Hasher` keyed by a 64-bit seed.
#[derive(Clone, Debug)]
pub(crate) struct SeededHasher {
    state: u64,
    k0: u64,
    k1: u64,
}

impl SeededHasher {
    #[inline(always)]
    pub(crate) const fn new(seed: u64) -> Self {
        let k0 = splitmix64(seed ^ SECRET0) | ODD_HALVES;
        let k1 = splitmix64(seed.wrapping_add(SECRET1)) | ODD_HALVES;
        Self {
            state: k1 ^ SECRET2,
            k0,
            k1,
        }
    }

    #[inline(always)]
    fn mix(&mut self, word: u64) {
        self.state = mum(word ^ self.k0, self.state ^ self.k1) ^ self.k0;
    }
}

impl Hasher for SeededHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let hashed = hash_bytes(self.state ^ SECRET0, bytes);
        self.mix(hashed ^ (bytes.len() as u64));
    }
    #[inline(always)]
    fn write_u32(&mut self, i: u32) {
        self.mix(u64::from(i));
    }
    #[inline(always)]
    fn write_u64(&mut self, i: u64) {
        self.mix(i);
    }
    #[inline(always)]
    fn write_usize(&mut self, i: usize) {
        self.mix(i as u64);
    }
    #[inline(always)]
    fn finish(&self) -> u64 {
        mum(self.state ^ SECRET0, self.k1)
    }
}

/// `BuildHasher` backed by the instance seed for attacker-keyed tables.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct SeededBuildHasher(u64);

impl Default for SeededBuildHasher {
    #[inline]
    fn default() -> Self {
        Self(seed())
    }
}

impl BuildHasher for SeededBuildHasher {
    type Hasher = SeededHasher;
    #[inline(always)]
    fn build_hasher(&self) -> Self::Hasher {
        SeededHasher::new(self.0)
    }
}

/// `HashMap` keyed by the instance hash seed.
pub(crate) type SeededHashMap<K, V> = HashMap<K, V, SeededBuildHasher>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_seed_is_nonzero_and_stable() {
        let first = seed();
        assert_ne!(first, 0);
        assert_eq!(seed(), first);
    }

    #[test]
    fn different_seeds_vary_and_utf16_views_match_bit_for_bit() {
        let (seed_a, seed_b) = (0x1111_2222_3333_4444u64, 0x9999_8888_7777_6666u64);
        for text in ["", "a", "abc", "length", "a_longer_identifier_12345"] {
            let b = text.as_bytes();
            assert_eq!(hash_bytes(seed_a, b), hash_bytes(seed_a, b));
            assert_ne!(hash_bytes(seed_a, b), hash_bytes(seed_b, b), "{text}");
        }
        assert_ne!(hash_u64(seed_a, 42), hash_u64(seed_b, 42));
        assert_ne!(hash_u32(seed_a, 42), hash_u32(seed_b, 42));

        let bytes: Vec<u8> = (0u8..=40)
            .map(|i| i.wrapping_mul(37).wrapping_add(13))
            .collect();
        let units: Vec<u16> = bytes.iter().map(|&b| u16::from(b)).collect();
        for len in 0..=bytes.len() {
            let h_l1 = hash_latin1_as_u16s(seed_a, &bytes[..len]);
            let h_u16 = hash_u16s(seed_a, &units[..len]);
            let h_it = hash_u16_iter(seed_a, len, units[..len].iter().copied());
            assert_eq!(h_l1, h_u16, "len={len}");
            assert_eq!(h_u16, h_it, "len={len}");
        }
    }

    #[test]
    fn seeded_hasher_collisions_under_one_seed_diverge_under_another() {
        const MASK: u64 = 0x0FFF;
        let bh_a = SeededBuildHasher(0x1111_2222_3333_4444);
        let bh_b = SeededBuildHasher(0x9999_8888_7777_6666);
        let mut seen: HashMap<u64, String> = HashMap::new();
        let mut pairs: Vec<(String, String)> = Vec::new();
        for idx in 0u32..20_000 {
            let key = format!("key_{idx}");
            let bucket = bh_a.hash_one(&key) & MASK;
            if let Some(prev) = seen.insert(bucket, key.clone()) {
                pairs.push((prev, key));
                if pairs.len() == 64 {
                    break;
                }
            }
        }
        assert_eq!(pairs.len(), 64);
        let still_colliding = pairs
            .iter()
            .filter(|(a, b)| (bh_b.hash_one(a) & MASK) == (bh_b.hash_one(b) & MASK))
            .count();
        assert!(
            still_colliding <= 4,
            "too many collisions carried across seeds: {still_colliding}/64"
        );
    }

    fn hash_u32_with(fold: fn(u64, u64) -> u64, seed: u64, value: u32) -> u32 {
        let spread = (value as u64) | ((value.rotate_right(10) as u64) << 32);
        let mixed = fold(
            spread ^ seed ^ SECRET0,
            seed.wrapping_add(SECRET1) | ODD_HALVES,
        );
        (mixed ^ (mixed >> 32)) as u32
    }

    #[test]
    fn wide_and_32bit_folds_spread_ints_and_multiples() {
        const BUCKETS: usize = 1024;
        const ITEMS: u32 = 10_240;
        const MAX_BUCKET: u32 = 32;
        let seed = 0x5a17_9c3d_2e4f_81b3u64;
        for (name, fold) in [
            ("mum_wide", mum_wide as fn(u64, u64) -> u64),
            ("mum_32", mum_32 as fn(u64, u64) -> u64),
        ] {
            let mut seq = [0u32; BUCKETS];
            let mut mult = [0u32; BUCKETS];
            for i in 0..ITEMS {
                seq[(hash_u32_with(fold, seed, i) as usize) & (BUCKETS - 1)] += 1;
                mult[(hash_u32_with(fold, seed, i.wrapping_mul(1024)) as usize) & (BUCKETS - 1)] +=
                    1;
            }
            assert!(seq.into_iter().max().unwrap_or(0) <= MAX_BUCKET, "{name}");
            assert!(mult.into_iter().max().unwrap_or(0) <= MAX_BUCKET, "{name}");
        }
    }
}
