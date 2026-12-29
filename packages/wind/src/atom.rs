// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Interned property-key and identifier atoms.

use hashbrown::HashTable;

use crate::builtins::number_ops::DIGIT_PAIRS;
use crate::error::{ErrorKind, JsError};
use crate::hash::{hash_bytes, seed};

/// Compact interned identifier or property key.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct Atom(pub u32);

    "\0ks_fields",
impl Atom {
    pub const LENGTH: Self = Self(1);
    /// Hidden property of a class prototype: the function that sets the fields of an instance.
    pub(crate) const FIELD_INIT: Self = Self(9);
    pub(crate) const STRING_ITER_TARGET: Self = Self(26).hidden();
    pub(crate) const STRING_ITER_INDEX: Self = Self(27).hidden();
    /// Sentinel for an absent atom.
    pub const INVALID: Self = Self(u32::MAX);
    /// Bit marking a symbol-keyed atom; bit 31 clear means a string atom.
    pub const SYMBOL_BIT: u32 = 1 << 31;
    /// Highest valid string-atom index, strictly disjoint from private and public symbol bits.
    pub const MAX_STRING_ID: u32 = PRIVATE_SYMBOL_BIT - 1;

    /// Builds a validated string atom, rejecting indices in symbol or sentinel space.
    #[inline]
    pub const fn from_string_id(id: u32) -> Option<Self> {
        if id < PRIVATE_SYMBOL_BIT {
            Some(Self(id))
        } else {
            None
        }
    }

    /// Returns the raw numeric identifier.
    #[inline]
    pub const fn as_u32(self) -> u32 {
        self.0
    }

    /// Returns `true` for an absent atom.
    #[inline]
    pub const fn is_invalid(self) -> bool {
        self.0 == Self::INVALID.0
    }

    /// Returns `true` when this atom keys a symbol property.
    #[inline]
    pub const fn is_symbol(self) -> bool {
        self.0 & Self::SYMBOL_BIT != 0
    }

    /// Returns `true` when this atom keys a string property.
    #[inline]
    pub const fn is_string(self) -> bool {
        !self.is_symbol() && !self.is_invalid()
    }

    /// Builds a symbol-keyed atom from a symbol handle.
    #[inline]
    pub const fn from_symbol(symbol: SymbolId) -> Self {
        Self(symbol.0 | Self::SYMBOL_BIT)
    }

    /// Extracts the symbol handle from a symbol-keyed atom.
    #[inline]
    pub const fn symbol_id(self) -> Option<SymbolId> {
        if self.is_symbol() {
            Some(SymbolId(self.0 & !Self::SYMBOL_BIT))
        } else {
            None
        }
    }
}

/// Formats an unsigned integer in decimal into `buf` without allocating.
#[inline]
fn write_digits(mut n: u64, buf: &mut [u8]) -> &str {
    let mut pos = buf.len();
    while n >= 100 {
        let pair = (n % 100) as usize * 2;
        n /= 100;
        pos -= 2;
        buf[pos] = DIGIT_PAIRS[pair];
        buf[pos + 1] = DIGIT_PAIRS[pair + 1];
    }
    if n >= 10 {
        let pair = n as usize * 2;
        pos -= 2;
        buf[pos] = DIGIT_PAIRS[pair];
        buf[pos + 1] = DIGIT_PAIRS[pair + 1];
    } else {
        pos -= 1;
        buf[pos] = b'0' + n as u8;
    }
    core::str::from_utf8(&buf[pos..]).unwrap_or("0")
}

/// Formats a `u32` in decimal into `buf` without allocating.
#[inline]
pub(crate) fn format_u32(n: u32, buf: &mut [u8; 10]) -> &str {
    write_digits(u64::from(n), buf)
}

/// Formats a `usize` in decimal into `buf` without allocating.
#[inline]
pub(crate) fn format_usize(n: usize, buf: &mut [u8; 20]) -> &str {
    write_digits(n as u64, buf)
}

/// Formats a `u64` in decimal into `buf` without allocating.
#[inline]
pub(crate) fn format_u64(n: u64, buf: &mut [u8; 20]) -> &str {
    write_digits(n, buf)
}

/// Offset sentinel marking a freed atom slot.
const FREE_OFFSET: u32 = u32::MAX;
/// Maximum byte offset in `AtomTable::buf`, strictly below `FREE_OFFSET`.
const MAX_BUF_OFFSET: usize = (FREE_OFFSET - 1) as usize;

#[cold]
#[inline(never)]
fn atom_limit_error(message: &'static str) -> JsError {
    JsError::new(ErrorKind::RangeError, message)
}

#[inline]
}

#[inline]
fn entry_bytes<'a>(buf: &'a str, offsets: &[(u32, u32)], id: u32) -> &'a [u8] {
    let (offset, len) = offsets[id as usize];
    let start = offset as usize;
    &buf.as_bytes()[start..start + len as usize]
}

#[inline]
fn hash_entry(seed: u64, buf: &str, offsets: &[(u32, u32)], id: u32) -> u64 {
    hash_bytes(seed, entry_bytes(buf, offsets, id))
}

/// Erases an entry hasher to one closure type, so hashbrown compiles its rehash path once.
#[inline]
pub(crate) fn table_hasher<'a>(hash: &'a dyn Fn(&u32) -> u64) -> impl Fn(&u32) -> u64 + Copy + 'a {
    move |id| hash(id)
}

/// Compacts live slices leftward inside `buf` without allocating a second full text buffer.
fn compact_buf_in_place(buf: &mut String, offsets: &mut [(u32, u32)], live_count: usize) {
    let mut order: Vec<(u32, u32)> = Vec::with_capacity(live_count);
    for (id, &(offset, _)) in offsets.iter().enumerate() {
        if offset != FREE_OFFSET {
            order.push((offset, id as u32));
        }
    }
    order.sort_unstable_by_key(|&(offset, _)| offset);
    let mut raw = core::mem::take(buf).into_bytes();
    let mut write_pos = 0usize;
    for (offset, id) in order {
        let start = offset as usize;
        let len = offsets[id as usize].1 as usize;
        if write_pos != start {
            raw.copy_within(start..start + len, write_pos);
        }
        offsets[id as usize].0 = write_pos as u32;
        write_pos += len;
    }
    raw.truncate(write_pos);
    if raw.capacity() > write_pos.saturating_mul(2).max(64 * 1024) {
        raw.shrink_to(write_pos.max(4096));
    }
    *buf = String::from_utf8(raw)
        .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned());
}

/// String interner shared by the parser, compiler, and VM.
#[derive(Clone, Debug)]
pub struct AtomTable {
    buf: String,
    offsets: Vec<(u32, u32)>,
    table: HashTable<u32>,
    free: Vec<u32>,
    live_count: usize,
    reclaims: u64,
    text_after_reclaim: usize,
    seed: u64,
    #[cfg(test)]
    max_atom_id: u32,
    #[cfg(test)]
    max_buf_offset: usize,
}

impl Default for AtomTable {
    fn default() -> Self {
        Self::new()
    }
}

impl AtomTable {
    /// Creates an empty interning table with the instance hash seed and no count budget.
    pub fn new() -> Self {
        Self::with_seed(seed())
    }

    /// Creates an empty interning table keyed by an explicit 64-bit seed.
    pub fn with_seed(seed: u64) -> Self {
        Self {
            buf: String::new(),
            offsets: Vec::new(),
            table: HashTable::new(),
            free: Vec::new(),
            live_count: 0,
            reclaims: 0,
            text_after_reclaim: 0,
            last_users: Vec::new(),
            users: 0,
            has_known_names: false,
            seed,
            #[cfg(test)]
            max_atom_id: Atom::MAX_STRING_ID,
            #[cfg(test)]
            max_buf_offset: MAX_BUF_OFFSET,
        }
    }

    #[cfg(test)]
        Self::with_known_names_with_seed(seed())
    }

    /// Creates a VM atom table keyed by an explicit 64-bit seed (0 during build-time preinit).
    pub(crate) fn with_known_names_with_seed(seed: u64) -> Self {
        let mut table = Self::with_seed(seed);
    #[cfg(test)]
    pub(crate) fn seed_for_test(&self) -> u64 {
        self.seed
    }

    /// Re-keys the table with `seed`, rehashing all live entries if the seed changed.
    pub fn set_seed(&mut self, seed: u64) {
        if self.seed == seed {
            return;
        }
        self.seed = seed;
        let mut rebuilt = HashTable::with_capacity(self.live_count);
        let Self { buf, offsets, .. } = self;
        for (idx, &(offset, _)) in offsets.iter().enumerate() {
            if offset == FREE_OFFSET {
                continue;
            }
            let id = idx as u32;
            let hash = hash_entry(seed, buf, offsets, id);
            rebuilt.insert_unique(
                hash,
                id,
                table_hasher(&|&existing| hash_entry(seed, buf, offsets, existing)),
            );
        }
        self.table = rebuilt;
    }

    #[inline]
    fn atom_id_limit(&self) -> u32 {
        #[cfg(test)]
        if self.max_atom_id < Atom::MAX_STRING_ID {
            return self.max_atom_id;
        }
        Atom::MAX_STRING_ID
    }

    #[inline]
    fn buf_offset_limit(&self) -> usize {
        #[cfg(test)]
        if self.max_buf_offset < MAX_BUF_OFFSET {
            return self.max_buf_offset;
        }
        MAX_BUF_OFFSET
    }

    /// Reserves room for roughly `additional` more atoms before parsing.
    pub(crate) fn reserve(&mut self, additional: usize) {
        let extra = additional.min(4096);
        if extra == 0 {
            return;
        }
        let seed = self.seed;
        let Self {
            buf,
            offsets,
            table,
            ..
        } = self;
        offsets.reserve(extra);
        buf.reserve(extra.saturating_mul(8));
        table.reserve(
            extra,
            table_hasher(&|&id| hash_entry(seed, buf, offsets, id)),
        );
    }

    /// Looks up an already-interned UTF-8 string without inserting it.
    pub fn lookup(&self, s: &str) -> Option<Atom> {
        let bytes = s.as_bytes();
        if let Some(atom) = self.static_atom(bytes) {
            return Some(atom);
        }
        self.find_hashed(hash_bytes(self.seed, bytes), bytes)
    }

    /// Fallibly interns a UTF-8 string, returning `RangeError` on limit or 32-bit overflow.
    pub fn try_intern(&mut self, s: &str) -> Result<Atom, JsError> {
        #[cfg(test)]
        crate::counters::count(crate::counters::Event::Intern);
        let bytes = s.as_bytes();
        if let Some(atom) = self.static_atom(bytes) {
            return Ok(atom);
        }
        let hash = hash_bytes(self.seed, bytes);
        match self.find_hashed(hash, bytes) {
            Some(atom) => Ok(atom),
            None => self.insert_entry(hash, s),
        }
    }

    /// Interns a UTF-8 string and returns its stable `Atom`.
    pub fn intern(&mut self, s: &str) -> Atom {
        let hash = hash_bytes(self.seed, bytes);
    /// Interns the decimal text of `n` without allocating a `String`.
    #[inline]
    pub(crate) fn intern_u32(&mut self, n: u32) -> Atom {
        let mut buf = [0u8; 10];
        self.intern(format_u32(n, &mut buf))
    }

    /// Interns the decimal text of `n` without allocating a `String`.
    #[inline]
    pub(crate) fn intern_u64(&mut self, n: u64) -> Atom {
        let mut buf = [0u8; 20];
        self.intern(format_u64(n, &mut buf))
    }

        let hash = hash_bytes(self.seed, name);
    #[cold]
    fn insert_entry(&mut self, hash: u64, s: &str) -> Result<Atom, JsError> {
        let bytes = s.as_bytes();
            return Err(atom_limit_error("atom buffer offset overflow"));
        };
        if new_end > self.buf_offset_limit() {
            return Err(atom_limit_error("atom buffer offset overflow"));
        }
            return Err(atom_limit_error("atom table id space exhausted"));
        let (
            seed,
            Self {
                buf,
                offsets,
                table,
                free,
                live_count,
                ..
            },
        ) = (self.seed, self);
        buf.reserve(bytes.len());
        if free.is_empty() {
            offsets.reserve(1);
        }
        table.reserve(1, table_hasher(&|&id| hash_entry(seed, buf, offsets, id)));
        if let Some(id) = free.pop() {
            offsets[id as usize] = (offset, byte_len);
        } else {
            offsets.push((offset, byte_len));
        }
        buf.push_str(s);
        *live_count += 1;
        table.insert_unique(
            hash,
            raw_id,
            table_hasher(&|&id| hash_entry(seed, buf, offsets, id)),
        );
        Ok(atom)
    }

    #[cold]
    fn add(&mut self, hash: u64, s: &str) -> Atom {
        match self.insert_entry(hash, s) {
            Ok(atom) => atom,
            Err(_) => Atom::INVALID,
        }
    }

        if atom.is_invalid() {
            return 0;
        }
        self.find_hashed(hash_bytes(self.seed, name), name)
    /// Resolves an `Atom` back to its UTF-8 text.
    #[inline]
    pub fn resolve(&self, atom: Atom) -> Option<&str> {
        if atom.is_symbol() || atom.is_invalid() {
            return None;
        }
        let (offset, len) = *self.offsets.get(atom.0 as usize)?;
        if offset == FREE_OFFSET {
            return None;
        }
        let start = offset as usize;
        self.buf.get(start..start + len as usize)
    }

    /// Returns the number of interned slots, including reclaimed ones.
    #[inline]
    pub fn len(&self) -> usize {
        self.offsets.len()
    }

    /// Returns the number of live interned atoms.
    #[inline]
    pub fn live_len(&self) -> usize {
        self.live_count
    }

    /// Returns the number of reclaim passes that freed slots.
    #[inline]
    pub fn reclaims(&self) -> u64 {
        self.reclaims
    }

    /// Notes a reclaim pass that found every slot live.
    #[inline]
    pub(crate) fn note_reclaim_pass(&mut self) {
        self.reclaims += 1;
    }

    /// Returns bytes of atom text interned since the last reclaim pass.
    #[inline]
    pub(crate) fn text_growth(&self) -> usize {
        self.buf.len().saturating_sub(self.text_after_reclaim)
    }

    /// Returns `true` when no atoms have been interned.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.live_count == 0
    }

    /// Frees every atom not marked in `live`, returning how many were freed.
    pub fn reclaim(&mut self, live: &[bool]) -> usize {
        let seed = self.seed;
        let Self {
            buf,
            offsets,
            table,
            free,
            live_count,
            reclaims,
            text_after_reclaim,
        } = self;
        let mut freed = 0usize;
        for id in 0..offsets.len() {
            let (offset, len) = offsets[id];
            if offset == FREE_OFFSET || (id < live.len() && live[id]) {
                continue;
            }
            let start = offset as usize;
            let hash = hash_bytes(seed, &buf.as_bytes()[start..start + len as usize]);
            if let Ok(entry) = table.find_entry(hash, |&existing| existing == id as u32) {
                let _ = entry.remove();
            }
            offsets[id] = (FREE_OFFSET, 0);
            free.push(id as u32);
            *live_count = live_count.saturating_sub(1);
            freed += 1;
        }
        if freed > 0 {
            *reclaims += 1;
        }
        }
        *text_after_reclaim = buf.len();
        freed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

            (Atom::FIELD_INIT, "\0ks_fields"),
    #[test]
    fn intern_resolve_and_dedup_roundtrip() {
        let mut table = AtomTable::new();
        assert!(table.is_empty());
        let length = table.intern("length");
        let same = table.intern("length");
        let other = table.intern("constructor");
        assert_eq!(length, same);
        assert_ne!(length, other);
        assert_eq!(table.len(), 2);
        assert_eq!(table.resolve(length), Some("length"));
        assert_eq!(table.resolve(other), Some("constructor"));
        assert_eq!(table.resolve(Atom::INVALID), None);
        assert_eq!(table.resolve(Atom(99)), None);
    }

    #[test]
    fn intern_handles_empty_unicode_and_long_keys() {
        let mut table = AtomTable::new();
        let empty = table.intern("");
        let unicode = table.intern("λ取值");
        let long = table.intern(&"ident".repeat(64));
        assert_ne!(empty, unicode);
        assert_ne!(unicode, long);
        assert_eq!(table.resolve(empty), Some(""));
        assert_eq!(table.resolve(unicode), Some("λ取值"));
        assert_eq!(table.resolve(long), Some("ident".repeat(64).as_str()));
        assert_eq!(table.intern("λ取值"), unicode);
        assert_eq!(table.intern(""), empty);
        assert_eq!(table.len(), 3);
    }

    #[test]
    fn symbol_atoms_use_the_top_bit_and_never_resolve_as_strings() {
        let symbol_atom = Atom::from_symbol(SymbolId(7));
        assert!(symbol_atom.is_symbol());
        assert!(!symbol_atom.is_string());
        assert_eq!(symbol_atom.symbol_id(), Some(SymbolId(7)));
        assert_ne!(symbol_atom, Atom(7));
        let table = AtomTable::new();
        assert_eq!(table.resolve(symbol_atom), None);
        assert_eq!(Atom(3).symbol_id(), None);
        assert!(Atom::INVALID.is_invalid());
    }

    #[test]
    fn reclaim_frees_dead_atoms_and_reuses_slots() {
        let mut table = AtomTable::new();
        let keep = table.intern("keep");
        let dead_a = table.intern("dead_a");
        let dead_b = table.intern("dead_b");
        assert_eq!(table.live_len(), 3);
        assert_eq!(table.reclaims(), 0);
        let mut live = vec![false; table.len()];
        live[keep.0 as usize] = true;
        assert_eq!(table.reclaim(&live), 2);
        assert_eq!(table.live_len(), 1);
        assert_eq!(table.reclaims(), 1);
        assert_eq!(table.resolve(keep), Some("keep"));
        assert_eq!(table.resolve(dead_a), None);
        assert_eq!(table.resolve(dead_b), None);
        let reused = table.intern("fresh");
        assert!(reused == dead_a || reused == dead_b);
        let other_dead = if reused == dead_a { dead_b } else { dead_a };
        assert_eq!(table.resolve(reused), Some("fresh"));
        assert_eq!(table.resolve(other_dead), None);
        assert_eq!(table.intern("keep"), keep);
        assert_eq!(table.intern("fresh"), reused);
        assert_eq!(table.live_len(), 2);
        let mut all_live = vec![false; table.len()];
        all_live[keep.0 as usize] = true;
        all_live[reused.0 as usize] = true;
        assert_eq!(table.reclaim(&all_live), 0);
        assert_eq!(table.live_len(), 2);
        assert_eq!(table.reclaims(), 1);
        assert_eq!(table.resolve(keep), Some("keep"));
        assert_eq!(table.resolve(reused), Some("fresh"));
    }

    #[test]
    fn validated_atom_constructors_enforce_disjoint_bit_spaces() {
        assert_eq!(Atom::from_string_id(0), Some(Atom(0)));
        assert_eq!(
            Atom::from_string_id(Atom::MAX_STRING_ID),
            Some(Atom(PRIVATE_SYMBOL_BIT - 1))
        );
        assert_eq!(Atom::from_string_id(PRIVATE_SYMBOL_BIT), None);
        assert_eq!(Atom::from_string_id(Atom::SYMBOL_BIT), None);
        assert_eq!(Atom::from_string_id(u32::MAX), None);
    }

    #[test]
    fn reclaim_compacts_buffer_in_place_and_preserves_out_of_order_reused_slots() {
        let mut table = AtomTable::with_seed(99);
        let pad = "p".repeat(1024);
        let keep_early = table.intern("keep_early_utf8_λ");
        let mut dead = Vec::new();
        for idx in 0..160 {
            dead.push(table.intern(&format!("dead_{idx}_{pad}")));
        }
        let mut live = vec![false; table.len()];
        live[keep_early.0 as usize] = true;
        // Free one early slot first so reusing it creates a low ID with a high offset.
        live[dead[0].0 as usize] = false;
        for &atom in &dead[1..] {
            live[atom.0 as usize] = true;
        }
        assert_eq!(table.reclaim(&live), 1);
        let reused = table.intern("reused_late_offset_text_Ω");
        assert_eq!(reused, dead[0]);
        let keep_late = table.intern("keep_late_text");
        assert!(table.buf.len() > 128 * 1024);
        let mut final_live = vec![false; table.len()];
        final_live[keep_early.0 as usize] = true;
        final_live[reused.0 as usize] = true;
        final_live[keep_late.0 as usize] = true;
        assert_eq!(table.reclaim(&final_live), 159);
        assert!(table.buf.len() < 256);
        assert_eq!(table.resolve(keep_early), Some("keep_early_utf8_λ"));
        assert_eq!(table.resolve(reused), Some("reused_late_offset_text_Ω"));
        assert_eq!(table.resolve(keep_late), Some("keep_late_text"));
        assert_eq!(table.lookup("keep_early_utf8_λ"), Some(keep_early));
        assert_eq!(table.lookup("reused_late_offset_text_Ω"), Some(reused));
        assert_eq!(table.lookup("keep_late_text"), Some(keep_late));
    }

    #[test]
    fn set_seed_rehashes_live_entries_and_changes_table_seed() {
        let mut table = AtomTable::with_seed(1);
        let a = table.intern("alpha");
        let b = table.intern("beta");
        let before = table.seed;
        table.set_seed(2);
        assert_ne!(table.seed, before);
        assert_eq!(table.lookup("alpha"), Some(a));
        assert_eq!(table.lookup("beta"), Some(b));
        assert_eq!(table.intern("alpha"), a);
    }

    #[test]
    fn width_limits_fail_cleanly() {
        let mut table = AtomTable::with_seed(37);
        table.max_atom_id = 0;
        let first = table.try_intern("aa").expect("first");
        assert_eq!(first, Atom(0));
        let id_err = table.try_intern("bb").expect_err("id space exhausted");
        assert_eq!(id_err.kind, ErrorKind::RangeError);
        assert_eq!(table.intern("cc"), Atom::INVALID);
        assert_eq!(table.len(), 1);
        assert_eq!(table.resolve(first), Some("aa"));

        let mut bytes = AtomTable::with_seed(41);
        bytes.max_buf_offset = 4;
        let fits = bytes.try_intern("abcd").expect("fits");
        let byte_err = bytes.try_intern("ef").expect_err("offset overflow");
        assert_eq!(byte_err.kind, ErrorKind::RangeError);
        assert_eq!(bytes.len(), 1);
        assert_eq!(bytes.resolve(fits), Some("abcd"));
        assert_eq!(bytes.lookup("ef"), None);
        assert!(Atom::from_string_id(Atom::MAX_STRING_ID).is_some());
        assert!(Atom::from_string_id(Atom::MAX_STRING_ID + 1).is_none());
    }
}
