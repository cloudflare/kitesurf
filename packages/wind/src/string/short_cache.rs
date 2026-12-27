// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Weak cache of recent 2..=7-byte ASCII strings built by joining text with an integer.
//! Reusing a live string keeps its cached property atom and avoids repeated allocations.

use super::build::SHORT_JOIN_MAX;
use super::StringArena;
use crate::value::StringId;

pub(super) const MAX_LEN: usize = 7;
const CACHE_BITS: u32 = 12;
const CACHE_LEN: usize = 1 << CACHE_BITS;
const ID_WORDS: usize = CACHE_LEN / 2;
const TABLE_WORDS: usize = CACHE_LEN + ID_WORDS;
const HASH_MUL: u64 = 0x9E37_79B1_85EB_CA87;

/// Flat four-way set-associative table: `[0..CACHE_LEN]` keys, `[CACHE_LEN..]` packed id pairs.
/// One heap block avoids two pointer chases per hit and keeps snapshots empty on clone.
#[derive(Debug, Default)]
pub(super) struct ShortCacheSlot(Option<Box<[u64; TABLE_WORDS]>>);

impl Clone for ShortCacheSlot {
    fn clone(&self) -> Self {
        Self(None)
    }
}

#[inline(always)]
fn pack_key(buf: &[u8; SHORT_JOIN_MAX], len: usize) -> u64 {
    debug_assert!((2..=MAX_LEN).contains(&len));
    debug_assert!(buf[len..MAX_LEN].iter().all(|&byte| byte == 0));
    u64::from_le_bytes([
        len as u8, buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6],
    ])
}

#[inline(always)]
fn set_base(key: u64) -> usize {
    ((key.wrapping_mul(HASH_MUL) >> (64 - CACHE_BITS)) as usize) & (CACHE_LEN - 4)
}

#[inline(always)]
fn read_id(table: &[u64; TABLE_WORDS], slot: usize) -> StringId {
    let word = table[CACHE_LEN + (slot >> 1)];
    StringId((word >> ((slot & 1) << 5)) as u32)
}

#[inline(always)]
fn write_id(table: &mut [u64; TABLE_WORDS], slot: usize, id: StringId) {
    let word = &mut table[CACHE_LEN + (slot >> 1)];
    if slot & 1 == 0 {
        *word = (*word & (u64::from(u32::MAX) << 32)) | u64::from(id.0);
    } else {
        *word = (*word & u64::from(u32::MAX)) | (u64::from(id.0) << 32);
    }
}

#[inline(always)]
fn clear_id(table: &mut [u64; TABLE_WORDS], slot: usize) {
    let word = &mut table[CACHE_LEN + (slot >> 1)];
    let mask = if slot & 1 == 0 {
        u64::from(u32::MAX) << 32
    } else {
        u64::from(u32::MAX)
    };
    *word &= mask;
}

#[inline(always)]
fn probe_outer_ways(table: &mut [u64; TABLE_WORDS], base: usize, key: u64) -> Option<StringId> {
    let base = base & (CACHE_LEN - 4);
    let hit = if table[base | 2] == key {
        base | 2
    } else if table[base | 3] == key {
        base | 3
    } else {
        return None;
    };
    let id = read_id(table, hit);
    let old_id = read_id(table, base);
    table.swap(base, hit);
    write_id(table, base, id);
    write_id(table, hit, old_id);
    Some(id)
}

#[cold]
#[inline(never)]
fn alloc_table() -> Option<Box<[u64; TABLE_WORDS]>> {
    vec![0u64; TABLE_WORDS].into_boxed_slice().try_into().ok()
}

impl StringArena {
    #[inline]
    pub(crate) fn intern_short_ascii(&mut self, bytes: &[u8]) -> StringId {
        debug_assert!((2..=MAX_LEN).contains(&bytes.len()) && bytes.is_ascii());
        let mut buf = [0u8; SHORT_JOIN_MAX];
        buf[..bytes.len()].copy_from_slice(bytes);
        self.intern_short_cached(&buf, bytes.len())
    }

    /// Probes ways 0 and 1 by pre-packed key without a stack buffer; misses check ways 2 and 3.
    /// Keeps hot match-slice lookups free of `memory.copy` and shadow-stack spills.
    #[inline(always)]
    pub(crate) fn probe_short_key(&self, key: u64) -> Option<StringId> {
        let base = set_base(key);
        let table = self.short_cache.0.as_deref()?;
        let id_word = if table[base] == key {
            table[CACHE_LEN + (base >> 1)]
        } else if table[base | 1] == key {
            table[CACHE_LEN + (base >> 1)] >> 32
        } else {
            return None;
        };
        Some(StringId(id_word as u32))
    }

    /// Returns a cached live string for pre-packed ASCII `key`, inserting on miss.
    /// Keeps hot primitive-to-string conversions allocation-free after the first hit.
    #[inline(always)]
    pub(crate) fn intern_short_key(&mut self, key: u64) -> StringId {
        self.probe_short_key(key)
            .unwrap_or_else(|| self.intern_short_key_miss(key))
    }

    /// Checks ways 2 and 3 for `key`, or delegates decoding and insertion to a cold helper.
    /// Keeping the stack decode buffer out-of-line avoids shadow-stack stores on way-2/3 hits.
    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn intern_short_key_miss(&mut self, key: u64) -> StringId {
        let base = set_base(key);
        if let Some(table) = self.short_cache.0.as_deref_mut()
            && let Some(id) = probe_outer_ways(table, base, key)
        {
            return id;
        }
        self.intern_short_key_insert(key, base)
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn intern_short_key_insert(&mut self, key: u64, base: usize) -> StringId {
        let raw = key.to_le_bytes();
        let len = usize::from(raw[0]);
        debug_assert!((2..=MAX_LEN).contains(&len));
        let mut buf = [0u8; SHORT_JOIN_MAX];
        buf[..len].copy_from_slice(&raw[1..1 + len]);
        self.intern_short_insert(&buf, len, key, base)
    }

    /// Returns a cached live string for `buf[..len]` (`2..=7` zero-padded ASCII bytes).
    /// Probes ways 0 and 1 inline while leaving ways 2 and 3 and allocation on the cold path.
    #[inline(always)]
    pub(super) fn intern_short_cached(
        &mut self,
        buf: &[u8; SHORT_JOIN_MAX],
        len: usize,
    ) -> StringId {
        let key = pack_key(buf, len);
        let base = set_base(key);
        if let Some(table) = self.short_cache.0.as_deref() {
            if table[base] == key {
                return StringId(table[CACHE_LEN + (base >> 1)] as u32);
            }
            if table[base | 1] == key {
                return StringId((table[CACHE_LEN + (base >> 1)] >> 32) as u32);
            }
        }
        self.intern_short_miss(buf, len, key)
    }

    #[inline(never)]
    #[optimize(size)]
    fn intern_short_miss(&mut self, buf: &[u8; SHORT_JOIN_MAX], len: usize, key: u64) -> StringId {
        let base = set_base(key);
        if let Some(table) = self.short_cache.0.as_deref_mut()
            && let Some(id) = probe_outer_ways(table, base, key)
        {
            return id;
        }
        self.intern_short_insert(buf, len, key, base)
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn intern_short_insert(
        &mut self,
        buf: &[u8; SHORT_JOIN_MAX],
        len: usize,
        key: u64,
        base: usize,
    ) -> StringId {
        let id = self.alloc_short_ascii(*buf, len as u8);
        if self.short_cache.0.is_none() {
            self.short_cache.0 = alloc_table();
        }
        if let Some(table) = self.short_cache.0.as_deref_mut() {
            let base = base & (CACHE_LEN - 4);
            table[base | 3] = table[base | 2];
            table[base | 2] = table[base | 1];
            table[base | 1] = table[base];
            table[base] = key;
            let id_idx = CACHE_LEN + (base >> 1);
            let pair01 = table[id_idx];
            let pair23 = table[id_idx + 1];
            table[id_idx + 1] = (pair01 >> 32) | (pair23 << 32);
            table[id_idx] = u64::from(id.0) | (pair01 << 32);
        }
        id
    }

    #[optimize(size)]
    pub(super) fn prune_dead_short_cache(&mut self) {
        let Some(table) = self.short_cache.0.as_deref_mut() else {
            return;
        };
        let dynamic = &self.dynamic;
        for slot in 0..CACHE_LEN {
            if table[slot] != 0
                && Self::raw(read_id(table, slot)).is_none_or(|raw| !dynamic.is_clean(raw))
            {
                table[slot] = 0;
                clear_id(table, slot);
            }
        }
    }

    /// Clears entries whose string was freed during sweep so no stale id can be returned.
    /// Live entries survive across collections and keep their cached property atom.
    #[optimize(size)]
    pub(super) fn prune_short_cache(&mut self) {
        let Some(table) = self.short_cache.0.as_deref_mut() else {
            return;
        };
        let dynamic = &self.dynamic;
        for slot in 0..CACHE_LEN {
            if table[slot] != 0
                && Self::raw(read_id(table, slot)).is_none_or(|raw| dynamic.get_raw(raw).is_none())
            {
                table[slot] = 0;
                clear_id(table, slot);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atom::Atom;
    use crate::string::JsStringData;
    use crate::value::Value;

    fn join(arena: &mut StringArena, left: Value, right: Value) -> StringId {
        arena
            .add_primitives(left, right)
            .expect("primitive operands")
            .expect("short join")
    }

    #[test]
    fn short_ascii_i32_joins_cache_and_handle_boundaries() {
        let mut arena = StringArena::new();
        let count = arena.iter_dynamic().count();
        let empty = Value::from_string(StringId::EMPTY);
        assert_eq!(
            join(&mut arena, empty, Value::from_i32(0)),
            StringId(1 + u32::from(b'0'))
        );
        assert_eq!(
            join(&mut arena, Value::from_i32(9), empty),
            StringId(1 + u32::from(b'9'))
        );
        assert_eq!(arena.iter_dynamic().count(), count);

        let k = Value::from_string(arena.intern_str("k"));
        let first = join(&mut arena, k, Value::from_i32(199));
        assert_eq!(arena.to_rust_string_lossy(first), "k199");
        arena.remember_key(first, Atom(555));
        let count = arena.iter_dynamic().count();
        let second = join(&mut arena, k, Value::from_i32(199));
        assert_eq!(second, first);
        assert_eq!(arena.key_atom(second), Some(Atom(555)));
        assert_eq!(arena.iter_dynamic().count(), count);

        let first_rev = join(&mut arena, Value::from_i32(199), k);
        assert_eq!(arena.to_rust_string_lossy(first_rev), "199k");
        arena.remember_key(first_rev, Atom(556));
        let count = arena.iter_dynamic().count();
        let second_rev = join(&mut arena, Value::from_i32(199), k);
        assert_eq!(second_rev, first_rev);
        assert_eq!(arena.key_atom(second_rev), Some(Atom(556)));
        assert_eq!(arena.iter_dynamic().count(), count);

        let zero = Value::from_string(arena.intern_latin1(&[0]));
        let nul_one = join(&mut arena, zero, Value::from_i32(1));
        let nul_ten = join(&mut arena, zero, Value::from_i32(10));
        assert_ne!(nul_one, nul_ten);
        assert_eq!(arena.code_units(nul_one), vec![0, u16::from(b'1')]);
        assert_eq!(
            arena.code_units(nul_ten),
            vec![0, u16::from(b'1'), u16::from(b'0')]
        );

        let abcd = Value::from_string(arena.intern_str("abcd"));
        let seven_first = join(&mut arena, abcd, Value::from_i32(123));
        let seven_second = join(&mut arena, abcd, Value::from_i32(123));
        assert_eq!(seven_second, seven_first);
        let abcde = Value::from_string(arena.intern_str("abcde"));
        let eight_first = join(&mut arena, abcde, Value::from_i32(123));
        let eight_second = join(&mut arena, abcde, Value::from_i32(123));
        assert_ne!(eight_second, eight_first);
        assert!(matches!(
            arena.get(eight_second),
            Some(JsStringData::AsciiShort { .. })
        ));

        let fourteen = join(&mut arena, abcd, Value::from_i32(1_234_567_890));
        assert_eq!(arena.len(fourteen), 14);
        assert!(matches!(
            arena.get(fourteen),
            Some(JsStringData::AsciiLong { .. })
        ));
        let fifteen = join(&mut arena, abcde, Value::from_i32(1_234_567_890));
        assert_eq!(arena.to_rust_string_lossy(fifteen), "abcde1234567890");

        let min = join(&mut arena, empty, Value::from_i32(i32::MIN));
        assert_eq!(arena.to_rust_string_lossy(min), "-2147483648");
        assert!(matches!(
            arena.get(min),
            Some(JsStringData::AsciiShort { .. })
        ));

        let neg_zero = join(&mut arena, k, Value::from_f64(-0.0));
        assert_eq!(arena.to_rust_string_lossy(neg_zero), "k0");

        let latin = Value::from_string(arena.intern_str("é"));
        let latin_join = join(&mut arena, latin, Value::from_i32(1));
        assert_eq!(arena.to_rust_string_lossy(latin_join), "é1");
        let wide = Value::from_string(arena.intern_str("α"));
        let wide_join = join(&mut arena, wide, Value::from_i32(1));
        assert_eq!(arena.to_rust_string_lossy(wide_join), "α1");
        let ab = arena.intern_str("ab");
        let cd = arena.intern_str("cd");
        let rope = Value::from_string(arena.rope(ab, cd));
        let rope_join = join(&mut arena, rope, Value::from_i32(1));
        assert_eq!(arena.to_rust_string_lossy(rope_join), "abcd1");
    }

    #[test]
    fn slice_match_cached_reuses_atoms_and_respects_ascii_and_gc() {
        let mut arena = StringArena::new();
        let ascii = arena.intern_str("ab cd ef");
        let latin = arena.intern_str("\u{00e9}\u{00ff}ab");
        let single = arena.slice_match_cached(ascii, 0, 1);
        assert_eq!(single, StringId(1 + u32::from(b'a')));
        assert!(!single.is_gc_managed());
        let latin_single = arena.slice_match_cached(latin, 0, 1);
        assert!(latin_single.is_gc_managed());
        assert_eq!(arena.to_rust_string_lossy(latin_single), "\u{00e9}");
        let first_ab = arena.slice_match_cached(latin, 2, 4);
        let second_ab = arena.slice_match_cached(latin, 2, 4);
        assert_eq!(arena.to_rust_string_lossy(first_ab), "ab");
        assert_ne!(second_ab, first_ab);

        let mut arena = StringArena::new();
        let ascii = arena.intern_str("ab cd ef");
        let s1 = arena.slice_match_cached(ascii, 0, 2);
        arena.remember_key(s1, Atom(701));
        let s2 = arena.slice_match_cached(ascii, 0, 2);
        assert_eq!(s2, s1);
        assert_eq!(arena.key_atom(s2), Some(Atom(701)));
        arena.dynamic.begin_collection(false, |_, _| {});
        arena.settle(ascii);
        assert_eq!(arena.sweep(false, drop), 1);
        let reused = arena.intern_str("other");
        assert_eq!(reused, s1);
        let s3 = arena.slice_match_cached(ascii, 0, 2);
        assert_ne!(s3, reused);
        assert_eq!(arena.to_rust_string_lossy(s3), "ab");

        let mut arena = StringArena::new();
        let ascii = arena.intern_str("xy zz");
        let dead = arena.slice_match_cached(ascii, 0, 2);
        arena.dynamic.begin_collection(true, |_, _| {});
        arena.settle(ascii);
        arena.prune_dead_short_cache();
        let fresh = arena.slice_match_cached(ascii, 0, 2);
        assert_ne!(fresh, dead);
        assert_eq!(arena.to_rust_string_lossy(fresh), "xy");
    }

    #[test]
    fn short_cache_prunes_swept_strings_and_resets_on_clone() {
        let mut arena = StringArena::new();
        let k = Value::from_string(arena.intern_str("k"));
        let kept = join(&mut arena, k, Value::from_i32(1));
        let dead = join(&mut arena, k, Value::from_i32(2));
        arena.remember_key(kept, Atom(601));
        arena.dynamic.begin_collection(false, |_, _| {});
        arena.settle(kept);
        assert_eq!(arena.sweep(false, drop), 1);

        let reused = arena.intern_str("other");
        assert_eq!(reused, dead);
        let kept_again = join(&mut arena, k, Value::from_i32(1));
        assert_eq!(kept_again, kept);
        assert_eq!(arena.key_atom(kept_again), Some(Atom(601)));
        let dead_again = join(&mut arena, k, Value::from_i32(2));
        assert_ne!(dead_again, reused);
        assert_eq!(arena.to_rust_string_lossy(dead_again), "k2");
        assert_eq!(arena.to_rust_string_lossy(reused), "other");

        arena.free_dynamic(dead_again);
        let other2 = arena.intern_str("zzz");
        let fresh = join(&mut arena, k, Value::from_i32(2));
        assert_ne!(fresh, other2);
        assert_eq!(arena.to_rust_string_lossy(fresh), "k2");
        assert!(arena.clone().short_cache.0.is_none());

        let mut fresh_arena = StringArena::new();
        let fresh_k = Value::from_string(fresh_arena.intern_str("k"));
        let a = join(&mut fresh_arena, fresh_k, Value::from_i32(3));
        assert_eq!(fresh_arena.sweep(true, drop), 1);
        let b = fresh_arena.intern_str("other");
        assert_eq!(b, a);
        let c = join(&mut fresh_arena, fresh_k, Value::from_i32(3));
        assert_ne!(c, b);
        assert_eq!(fresh_arena.to_rust_string_lossy(c), "k3");
    }

    #[test]
    fn probe_short_key_and_intern_short_key_miss_reuse_live_atoms() {
        let mut arena = StringArena::new();
        let key = 2u64 | (u64::from(b'a') << 8) | (u64::from(b'b') << 16);
        assert_eq!(arena.probe_short_key(key), None);
        let id = arena.intern_short_key_miss(key);
        assert_eq!(arena.to_rust_string_lossy(id), "ab");
        arena.remember_key(id, Atom(712));
        assert_eq!(arena.probe_short_key(key), Some(id));
        assert_eq!(arena.key_atom(id), Some(Atom(712)));

        arena.dynamic.begin_collection(false, |_, _| {});
        assert_eq!(arena.sweep(false, drop), 1);
        let reused = arena.intern_str("other");
        assert_eq!(reused, id);
        assert_eq!(arena.probe_short_key(key), None);
        let fresh = arena.intern_short_key_miss(key);
        assert_ne!(fresh, reused);
        assert_eq!(arena.to_rust_string_lossy(fresh), "ab");
    }

    #[test]
    fn computed_dictionary_keys_survive_allocation_and_gc() {
        let source = "const o = {};
            for (let i = 0; i < 200; i++) o['k' + i] = i;
            let sum = 0;
            for (let i = 0; i < 2000; i++) sum += o['k' + (i % 200)];
            const trash = [];
            for (let i = 0; i < 2000; i++) trash.push({ a: i, b: 'k' + (i % 200) });
            for (let i = 0; i < 200; i++) if (o['k' + i] !== i) throw 'bad ' + i;
            delete o['k' + 42];
            [sum, 'k42' in o, o['k' + 42], o['k' + 199], trash[199].b].join()";
        assert_eq!(
            crate::eval_fresh(source).as_deref(),
            Ok("199000,false,,199,k199")
        );
    }

    fn find_five_same_set_keys() -> Vec<u64> {
        let mut keys = Vec::new();
        let mut target_base = None;
        'outer: for a in b'a'..=b'z' {
            for b in b'a'..=b'z' {
                for c in b'0'..=b'9' {
                    let key =
                        3u64 | (u64::from(a) << 8) | (u64::from(b) << 16) | (u64::from(c) << 24);
                    let base = set_base(key);
                    if target_base.is_none() {
                        target_base = Some(base);
                        keys.push(key);
                    } else if target_base == Some(base) && keys.len() < 5 {
                        keys.push(key);
                    }
                    if keys.len() == 5 {
                        break 'outer;
                    }
                }
            }
        }
        keys
    }

    #[test]
    fn four_way_sets_handle_promotion_eviction_and_packed_gc_pruning() {
        let mut arena = StringArena::new();
        let keys = find_five_same_set_keys();
        assert_eq!(keys.len(), 5);

        let mut ids = [StringId::EMPTY; 4];
        for i in 0..4 {
            ids[i] = arena.intern_short_key_miss(keys[i]);
            arena.remember_key(ids[i], Atom(800 + i as u32));
        }
        assert_eq!(arena.probe_short_key(keys[3]), Some(ids[3]));
        assert_eq!(arena.probe_short_key(keys[2]), Some(ids[2]));
        assert_eq!(arena.probe_short_key(keys[1]), None);
        assert_eq!(arena.probe_short_key(keys[0]), None);

        let promoted0 = arena.intern_short_key_miss(keys[0]);
        assert_eq!(promoted0, ids[0]);
        assert_eq!(arena.key_atom(promoted0), Some(Atom(800)));
        assert_eq!(arena.probe_short_key(keys[0]), Some(ids[0]));

        let promoted1 = arena.intern_short_key_miss(keys[1]);
        assert_eq!(promoted1, ids[1]);
        assert_eq!(arena.key_atom(promoted1), Some(Atom(801)));
        assert_eq!(arena.probe_short_key(keys[1]), Some(ids[1]));

        let fifth = arena.intern_short_key_miss(keys[4]);
        assert_eq!(arena.probe_short_key(keys[4]), Some(fifth));

        arena.dynamic.begin_collection(false, |_, _| {});
        arena.settle(ids[1]);
        arena.settle(ids[0]);
        arena.settle(ids[2]);
        assert!(arena.sweep(false, drop) >= 1);
        assert_eq!(arena.probe_short_key(keys[4]), None);
        assert_eq!(arena.probe_short_key(keys[1]), Some(ids[1]));
        assert_eq!(arena.key_atom(ids[1]), Some(Atom(801)));
        assert_eq!(arena.intern_short_key_miss(keys[0]), ids[0]);
        assert_eq!(arena.intern_short_key_miss(keys[2]), ids[2]);
    }

    #[test]
    fn dictionary_two_hundred_keys_reuse_without_ping_pong_evictions() {
        let mut arena = StringArena::new();
        let k = Value::from_string(arena.intern_str("k"));
        let mut ids = Vec::with_capacity(200);
        for i in 0..200 {
            let id = join(&mut arena, k, Value::from_i32(i));
            arena.remember_key(id, Atom(1000 + i as u32));
            ids.push(id);
        }
        let live_after_build = arena.iter_dynamic().count();
        for (i, &expected) in ids.iter().enumerate() {
            let again = join(&mut arena, k, Value::from_i32(i as i32));
            assert_eq!(again, expected);
            assert_eq!(arena.key_atom(again), Some(Atom(1000 + i as u32)));
        }
        assert_eq!(arena.iter_dynamic().count(), live_after_build);
    }
}
