// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Interned property-key and identifier atoms.

use alloc::string::String;
use alloc::vec::Vec;

use hashbrown::HashTable;

use crate::builtins::number_ops::DIGIT_PAIRS;
use crate::error::{ErrorKind, JsError};
use crate::hash::{hash_bytes, seed};
use crate::value::{StringId, SymbolId};

/// Compact interned identifier or property key.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct Atom(pub u32);

/// Names the engine looks up while a page runs. A VM interns them first and in this order,
/// so each one has a fixed atom and needs no lookup by text.
const KNOWN_NAMES: [&str; 55] = [
    "prototype",
    "length",
    "name",
    "constructor",
    "callee",
    "next",
    "done",
    "value",
    "return",
    "\0ks_fields",
    "then",
    "__ks_async_func_proto",
    "enumerable",
    "configurable",
    "writable",
    "get",
    "set",
    "toString",
    "valueOf",
    "toJSON",
    "\0ks_eval_vars",
    "\0ksArrayIterProto",
    "\0ksArrayIterTarget",
    "\0ksArrayIterIndex",
    "\0ksArrayIterKind",
    "__ks_string_iter_proto",
    "\0ksStringTarget",
    "\0ksStringIndex",
    "apply",
    "construct",
    "has",
    "deleteProperty",
    "getPrototypeOf",
    "setPrototypeOf",
    "isExtensible",
    "preventExtensions",
    "getOwnPropertyDescriptor",
    "defineProperty",
    "ownKeys",
    "message",
    "stack",
    "stackTraceLimit",
    "cause",
    "add",
    "this",
    "arguments",
    "new.target",
    "eval",
    "push",
    "anonymous",
    "keys",
    "values",
    "entries",
    "\0ksColIterTarget",
    "\0ksColIterPos",
];
/// Marks a symbol that no script can reach, whose text is the atom in the lower bits.
/// Built-ins keep their state in properties with such names.
const PRIVATE_SYMBOL_BIT: u32 = 0x4000_0000;

impl Atom {
    /// How many atoms, counted from zero, a VM must never reclaim. After the names come the
    /// strings that always exist, so that turning one into a key is only an addition.
    pub(crate) const KNOWN_COUNT: u32 = Self::FIRST_TEXT + StringId::FIRST_DYNAMIC;
    const FIRST_TEXT: u32 = KNOWN_NAMES.len() as u32;
    pub(crate) const PROTOTYPE: Self = Self(0);
    pub const LENGTH: Self = Self(1);
    pub(crate) const NAME: Self = Self(2);
    pub(crate) const CONSTRUCTOR: Self = Self(3);
    pub(crate) const CALLEE: Self = Self(4);
    pub(crate) const NEXT: Self = Self(5);
    pub(crate) const DONE: Self = Self(6);
    pub(crate) const VALUE: Self = Self(7);
    pub(crate) const RETURN: Self = Self(8);
    /// Hidden property of a class prototype: the function that sets the fields of an instance.
    pub(crate) const FIELD_INIT: Self = Self(9);
    pub(crate) const THEN: Self = Self(10);
    pub(crate) const ASYNC_FUNCTION_PROTO: Self = Self(11);
    pub(crate) const ENUMERABLE: Self = Self(12);
    pub(crate) const CONFIGURABLE: Self = Self(13);
    pub(crate) const WRITABLE: Self = Self(14);
    pub(crate) const GET: Self = Self(15);
    pub(crate) const SET: Self = Self(16);
    pub(crate) const TO_STRING: Self = Self(17);
    pub(crate) const VALUE_OF: Self = Self(18);
    pub(crate) const TO_JSON: Self = Self(19);
    pub(crate) const EVAL_VARS: Self = Self(20);
    pub(crate) const ARRAY_ITER_PROTO: Self = Self(21).hidden();
    pub(crate) const ARRAY_ITER_TARGET: Self = Self(22).hidden();
    pub(crate) const ARRAY_ITER_INDEX: Self = Self(23).hidden();
    pub(crate) const ARRAY_ITER_KIND: Self = Self(24).hidden();
    pub(crate) const STRING_ITER_PROTO: Self = Self(25);
    pub(crate) const STRING_ITER_TARGET: Self = Self(26).hidden();
    pub(crate) const STRING_ITER_INDEX: Self = Self(27).hidden();
    pub(crate) const APPLY: Self = Self(28);
    pub(crate) const CONSTRUCT: Self = Self(29);
    pub(crate) const HAS: Self = Self(30);
    pub(crate) const DELETE_PROPERTY: Self = Self(31);
    pub(crate) const GET_PROTOTYPE_OF: Self = Self(32);
    pub(crate) const SET_PROTOTYPE_OF: Self = Self(33);
    pub(crate) const IS_EXTENSIBLE: Self = Self(34);
    pub(crate) const PREVENT_EXTENSIONS: Self = Self(35);
    pub(crate) const GET_OWN_PROPERTY_DESCRIPTOR: Self = Self(36);
    pub(crate) const DEFINE_PROPERTY: Self = Self(37);
    pub(crate) const OWN_KEYS: Self = Self(38);
    pub(crate) const MESSAGE: Self = Self(39);
    pub(crate) const STACK: Self = Self(40);
    pub(crate) const STACK_TRACE_LIMIT: Self = Self(41);
    pub(crate) const CAUSE: Self = Self(42);
    pub(crate) const ADD: Self = Self(43);
    pub(crate) const THIS: Self = Self(44);
    pub(crate) const ARGUMENTS: Self = Self(45);
    pub(crate) const NEW_TARGET: Self = Self(46);
    pub(crate) const EVAL: Self = Self(47);
    pub(crate) const PUSH: Self = Self(48);
    pub(crate) const ANONYMOUS: Self = Self(49);
    pub(crate) const KEYS: Self = Self(50);
    pub(crate) const VALUES: Self = Self(51);
    pub(crate) const ENTRIES: Self = Self(52);
    pub(crate) const COLLECTION_ITER_TARGET: Self = Self(53).hidden();
    pub(crate) const COLLECTION_ITER_POS: Self = Self(54).hidden();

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

    const fn hidden(self) -> Self {
        Self::from_symbol(SymbolId(self.0 | PRIVATE_SYMBOL_BIT))
    }

    /// Returns the atom of the empty string or of one ASCII character.
    #[inline]
    pub(crate) const fn of_static(id: StringId) -> Option<Self> {
        if id.is_static() {
            Some(Self(Self::FIRST_TEXT + id.0))
        } else {
            None
        }
    }

    /// Returns the string that has the text of this atom and always exists.
    #[inline]
    pub(crate) const fn static_text(self) -> Option<StringId> {
        if self.0 >= Self::FIRST_TEXT && self.0 < Self::KNOWN_COUNT {
            Some(StringId(self.0 - Self::FIRST_TEXT))
        } else {
            None
        }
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
pub(crate) fn bytes_equal(a: &[u8], b: &[u8]) -> bool {
    // Comparing slices is a call to `memcmp`, which reads one byte at a time in Wasm. Most names
    // have four to eight bytes, and two words that may overlap cover those.
    if a.len() != b.len() {
        return false;
    }
    match a.len() {
        0..4 => a.iter().eq(b),
        4..=8 => {
            a.first_chunk::<4>() == b.first_chunk::<4>()
                && a.last_chunk::<4>() == b.last_chunk::<4>()
        }
        _ => {
            let (words, others) = (a.as_chunks::<8>().0, b.as_chunks::<8>().0);
            words.iter().zip(others).all(|(word, other)| word == other)
                && a.last_chunk::<8>() == b.last_chunk::<8>()
        }
    }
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
    /// For each atom, the function that used it last while parsing. It stays here between two
    /// parses, because clearing it for every short function would cost more than it saves.
    last_users: Vec<u32>,
    users: u32,
    has_known_names: bool,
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

    /// Creates the table of a VM, where the known names have their fixed atoms.
    #[cfg(test)]
    pub(crate) fn with_known_names() -> Self {
        Self::with_known_names_with_seed(seed())
    }

    /// Creates a VM atom table keyed by an explicit 64-bit seed (0 during build-time preinit).
    pub(crate) fn with_known_names_with_seed(seed: u64) -> Self {
        let mut table = Self::with_seed(seed);
        for name in KNOWN_NAMES {
            table.intern(name);
        }
        table.intern("");
        for byte in 0..0x80_u8 {
            table.intern(char::from(byte).encode_utf8(&mut [0; 4]));
        }
        table.has_known_names = true;
        table
    }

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

    #[inline(always)]
    fn static_atom(&self, bytes: &[u8]) -> Option<Atom> {
        if !self.has_known_names || bytes.len() > 1 {
            return None;
        }
        match bytes {
            [] => Some(Atom(Atom::FIRST_TEXT)),
            [byte] if *byte < 0x80 => Some(Atom(Atom::FIRST_TEXT + 1 + u32::from(*byte))),
            _ => None,
        }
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
        #[cfg(test)]
        crate::counters::count(crate::counters::Event::Intern);
        if let Some(atom) = self.static_atom(s.as_bytes()) {
            return atom;
        }
        self.intern_slow(s)
    }

    #[inline(never)]
    fn intern_slow(&mut self, s: &str) -> Atom {
        let bytes = s.as_bytes();
        let hash = hash_bytes(self.seed, bytes);
        match self.find_hashed(hash, bytes) {
            Some(atom) => atom,
            None => self.add(hash, s),
        }
    }

    /// Returns `known` in O(1) when the table was initialized with `KNOWN_NAMES`,
    /// falling back to `intern` for standalone tables created with `AtomTable::new`.
    #[inline(always)]
    pub(crate) fn known_or_intern(&mut self, known: Atom, name: &str) -> Atom {
        if self.has_known_names {
            known
        } else {
            self.intern(name)
        }
    }

    /// Interns the decimal text of `n` without allocating a `String`.
    #[inline]
    pub(crate) fn intern_u32(&mut self, n: u32) -> Atom {
        if n < 10 && self.has_known_names {
            return Atom(Atom::FIRST_TEXT + 1 + u32::from(b'0') + n);
        }
        let mut buf = [0u8; 10];
        self.intern(format_u32(n, &mut buf))
    }

    /// Interns the decimal text of `n` without allocating a `String`.
    #[inline]
    pub(crate) fn intern_u64(&mut self, n: u64) -> Atom {
        if n < 10 && self.has_known_names {
            return Atom(Atom::FIRST_TEXT + 1 + u32::from(b'0') + n as u32);
        }
        let mut buf = [0u8; 20];
        self.intern(format_u64(n, &mut buf))
    }

    /// Returns the array index of `atom` when it is a canonical decimal index (`0..u32::MAX`).
    /// Outlines dynamic text checks so callers like `plain_object::assign` do not spill `&str`.
    #[inline(always)]
    pub(crate) fn index_of(&self, atom: Atom) -> Option<u32> {
        if atom.is_symbol() {
            return None;
        }
        if self.has_known_names && atom.0 < Atom::KNOWN_COUNT {
            let diff = atom.0.wrapping_sub(Atom::FIRST_TEXT + 1 + u32::from(b'0'));
            return (diff < 10).then_some(diff);
        }
        self.index_of_slow(atom)
    }

    #[inline(never)]
    fn index_of_slow(&self, atom: Atom) -> Option<u32> {
        let text = self.resolve(atom)?;
        if !text.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            return None;
        }
        crate::builtins::object::parse_index_string(text)
    }

    /// Interns UTF-8 text and tells whether it is new. No object can have a property of a name
    /// that is new, so nobody has to search for it.
    pub(crate) fn enter(&mut self, name: &[u8]) -> (Atom, bool) {
        #[cfg(test)]
        crate::counters::count(crate::counters::Event::Intern);
        if let Some(atom) = self.static_atom(name) {
            return (atom, false);
        }
        let hash = hash_bytes(self.seed, name);
        match self.find_hashed(hash, name) {
            Some(atom) => (atom, false),
            None => (self.add(hash, &String::from_utf8_lossy(name)), true),
        }
    }

    #[inline]
    fn find_hashed(&self, hash: u64, name: &[u8]) -> Option<Atom> {
        let found = self.table.find(hash, |&id| {
            bytes_equal(entry_bytes(&self.buf, &self.offsets, id), name)
        })?;
        Some(Atom(*found))
    }

    #[cold]
    #[optimize(size)]
    fn insert_entry(&mut self, hash: u64, s: &str) -> Result<Atom, JsError> {
        let bytes = s.as_bytes();
        let Some(new_end) = self.buf.len().checked_add(bytes.len()) else {
            return Err(atom_limit_error("atom buffer offset overflow"));
        };
        if new_end > self.buf_offset_limit() {
            return Err(atom_limit_error("atom buffer offset overflow"));
        }
        let offset = self.buf.len() as u32;
        let byte_len = bytes.len() as u32;
        let raw_id = match self.free.last().copied() {
            Some(id) => id,
            None => u32::try_from(self.offsets.len())
                .map_err(|_| atom_limit_error("atom id overflow"))?,
        };
        let Some(atom) = Atom::from_string_id(raw_id).filter(|a| a.0 <= self.atom_id_limit())
        else {
            return Err(atom_limit_error("atom table id space exhausted"));
        };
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

    #[cold]
    #[inline(never)]
    fn add_span(&mut self, hash: u64, source: &str, start: usize, end: usize) -> Atom {
        match source.get(start..end) {
            Some(s) => self.add(hash, s),
            None => Atom::INVALID,
        }
    }

    pub(crate) const USER_DECL_BIT: u32 = 1 << 31;

    pub(crate) fn new_user(&mut self) -> u32 {
        self.users = (self.users + 1) & !Self::USER_DECL_BIT;
        if self.users == 0 {
            self.last_users.fill(0);
            self.users = 1;
        }
        self.users
    }

    #[inline(always)]
    pub(crate) fn ascii_byte_atom(&self, b: u8) -> Option<Atom> {
        (self.has_known_names && b < 0x80).then(|| Atom(Atom::FIRST_TEXT + 1 + u32::from(b)))
    }

    #[inline(always)]
    pub(crate) fn last_user_eq(&self, atom: Atom, user: u32) -> bool {
        self.last_users.get(atom.0 as usize).copied() == Some(user)
    }

    #[inline(always)]
    pub(crate) fn last_users_mut(&mut self) -> &mut [u32] {
        &mut self.last_users
    }

    // Probes by raw bytes first so existing identifiers avoid UTF-8 boundary
    // checks; misses still validate `&source[start..end]` before insertion.
    #[inline(never)]
    pub(crate) fn intern_multi_span(&mut self, source: &str, start: usize, end: usize) -> Atom {
        #[cfg(test)]
        crate::counters::count(crate::counters::Event::Intern);
        let Some(bytes) = source.as_bytes().get(start..end) else {
            return Atom::INVALID;
        };
        let hash = hash_bytes(self.seed, bytes);
        match self.find_hashed(hash, bytes) {
            Some(atom) => atom,
            None => self.add_span(hash, source, start, end),
        }
    }

    #[inline]
    pub(crate) fn set_last_user(&mut self, atom: Atom, user: u32) -> u32 {
        if atom.is_invalid() {
            return 0;
        }
        let index = atom.0 as usize;
        if index >= self.last_users.len() {
            self.last_users.resize(self.offsets.len().max(index + 1), 0);
        }
        core::mem::replace(&mut self.last_users[index], user)
    }

    /// Returns the atom of a name that is already known. A page can ask for any number of
    /// names that no object has, and none of them needs to be stored for the answer.
    pub(crate) fn find(&self, name: &str) -> Option<Atom> {
        self.find_bytes(name.as_bytes())
    }

    pub(crate) fn find_bytes(&self, name: &[u8]) -> Option<Atom> {
        if let Some(atom) = self.static_atom(name) {
            return Some(atom);
        }
        self.find_hashed(hash_bytes(self.seed, name), name)
    }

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
            has_known_names,
            text_after_reclaim,
            ..
        } = self;
        let mut freed = 0usize;
        for id in 0..offsets.len() {
            if *has_known_names && id < Atom::KNOWN_COUNT as usize {
                continue;
            }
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
        if buf.len() > 128 * 1024 {
            let live_bytes: usize = offsets
                .iter()
                .filter(|(offset, _)| *offset != FREE_OFFSET)
                .map(|(_, len)| *len as usize)
                .sum();
            if buf.len().saturating_sub(live_bytes) > 64 * 1024 {
                compact_buf_in_place(buf, offsets, *live_count);
            }
        }
        *text_after_reclaim = buf.len();
        freed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::{format, vec};
    use alloc::string::ToString;
    use crate::counters::{Event, total};

    #[test]
    fn names_that_differ_in_one_byte_are_different() {
        for len in 0..=20 {
            let name = vec![b'a'; len];
            assert!(bytes_equal(&name, &name.clone()));
            assert!(!bytes_equal(&name, &[&name[..], b"a"].concat()));
            for index in 0..len {
                let mut other = name.clone();
                other[index] = b'b';
                assert!(!bytes_equal(&name, &other), "{len} {index}");
            }
        }
    }

    #[test]
    fn known_names_have_their_fixed_atoms() {
        let known = [
            (Atom::PROTOTYPE, "prototype"),
            (Atom::LENGTH, "length"),
            (Atom::NAME, "name"),
            (Atom::CONSTRUCTOR, "constructor"),
            (Atom::CALLEE, "callee"),
            (Atom::NEXT, "next"),
            (Atom::DONE, "done"),
            (Atom::VALUE, "value"),
            (Atom::RETURN, "return"),
            (Atom::FIELD_INIT, "\0ks_fields"),
            (Atom::THEN, "then"),
            (Atom::ASYNC_FUNCTION_PROTO, "__ks_async_func_proto"),
            (Atom::ENUMERABLE, "enumerable"),
            (Atom::CONFIGURABLE, "configurable"),
            (Atom::WRITABLE, "writable"),
            (Atom::GET, "get"),
            (Atom::SET, "set"),
            (Atom::TO_STRING, "toString"),
            (Atom::VALUE_OF, "valueOf"),
            (Atom::TO_JSON, "toJSON"),
            (Atom::EVAL_VARS, "\0ks_eval_vars"),
            (Atom::ARRAY_ITER_PROTO, "\0ksArrayIterProto"),
            (Atom::ARRAY_ITER_TARGET, "\0ksArrayIterTarget"),
            (Atom::ARRAY_ITER_INDEX, "\0ksArrayIterIndex"),
            (Atom::ARRAY_ITER_KIND, "\0ksArrayIterKind"),
            (Atom::STRING_ITER_PROTO, "__ks_string_iter_proto"),
            (Atom::STRING_ITER_TARGET, "\0ksStringTarget"),
            (Atom::STRING_ITER_INDEX, "\0ksStringIndex"),
            (Atom::APPLY, "apply"),
            (Atom::CONSTRUCT, "construct"),
            (Atom::HAS, "has"),
            (Atom::DELETE_PROPERTY, "deleteProperty"),
            (Atom::GET_PROTOTYPE_OF, "getPrototypeOf"),
            (Atom::SET_PROTOTYPE_OF, "setPrototypeOf"),
            (Atom::IS_EXTENSIBLE, "isExtensible"),
            (Atom::PREVENT_EXTENSIONS, "preventExtensions"),
            (
                Atom::GET_OWN_PROPERTY_DESCRIPTOR,
                "getOwnPropertyDescriptor",
            ),
            (Atom::DEFINE_PROPERTY, "defineProperty"),
            (Atom::OWN_KEYS, "ownKeys"),
            (Atom::MESSAGE, "message"),
            (Atom::STACK, "stack"),
            (Atom::STACK_TRACE_LIMIT, "stackTraceLimit"),
            (Atom::CAUSE, "cause"),
            (Atom::ADD, "add"),
            (Atom::THIS, "this"),
            (Atom::ARGUMENTS, "arguments"),
            (Atom::NEW_TARGET, "new.target"),
            (Atom::EVAL, "eval"),
            (Atom::PUSH, "push"),
            (Atom::ANONYMOUS, "anonymous"),
            (Atom::KEYS, "keys"),
            (Atom::VALUES, "values"),
            (Atom::ENTRIES, "entries"),
            (Atom::COLLECTION_ITER_TARGET, "\0ksColIterTarget"),
            (Atom::COLLECTION_ITER_POS, "\0ksColIterPos"),
        ];
        let mut table = AtomTable::with_known_names();
        assert_eq!(known.len(), KNOWN_NAMES.len());
        for (atom, name) in known {
            let text = table.intern(name);
            assert!(text == atom || text.hidden() == atom, "{name}");
        }
    }

    #[test]
    fn strings_that_always_exist_have_their_fixed_atoms() {
        let mut table = AtomTable::with_known_names();
        assert_eq!(table.len(), Atom::KNOWN_COUNT as usize);
        let strings = crate::string::StringArena::new();
        for id in 0..StringId::FIRST_DYNAMIC {
            let id = StringId(id);
            let atom = table.intern(&strings.to_rust_string_lossy(id));
            assert_eq!(Atom::of_static(id), Some(atom));
            assert_eq!(atom.static_text(), Some(id));
        }
        assert_eq!(table.len(), Atom::KNOWN_COUNT as usize);
        assert_eq!(Atom::of_static(StringId(StringId::FIRST_DYNAMIC)), None);
        assert_eq!(table.intern("longer").static_text(), None);
        assert_eq!(Atom::OWN_KEYS.static_text(), None);
    }

    #[test]
    fn static_ascii_fast_path_matches_intern_enter_find_and_survives_reclaim() {
        let mut table = AtomTable::with_known_names();
        let mut cases = vec![(String::new(), StringId::EMPTY)];
        for byte in 0..0x80_u8 {
            cases.push((char::from(byte).to_string(), StringId(u32::from(byte) + 1)));
        }
        for (s, id) in &cases {
            let expected = Atom::of_static(*id).unwrap();
            assert_eq!(table.intern(s), expected);
            assert_eq!(table.enter(s.as_bytes()), (expected, false));
            assert_eq!(table.find(s), Some(expected));
            assert_eq!(table.find_bytes(s.as_bytes()), Some(expected));
            assert_eq!(table.resolve(expected), Some(s.as_str()));
        }
        assert_eq!(table.find_bytes(&[0x80]), None);
        assert_eq!(table.find("é"), None);
        let (atom, is_new) = table.enter("é".as_bytes());
        assert!(is_new);
        assert_eq!(table.find("é"), Some(atom));
        let dead = table.intern("temporary_name");
        let live = vec![false; table.len()];
        assert_eq!(table.reclaim(&live), 2);
        assert_eq!(table.resolve(dead), None);
        assert_eq!(table.find("é"), None);
        let empty = Atom::of_static(StringId::EMPTY).unwrap();
        let a = Atom::of_static(StringId(u32::from(b'a') + 1)).unwrap();
        let del = Atom::of_static(StringId(128)).unwrap();
        assert_eq!(table.resolve(empty), Some(""));
        assert_eq!(table.resolve(a), Some("a"));
        assert_eq!(table.resolve(del), Some("\x7f"));
        let a_again = table.intern("a");
        assert_eq!(table.resolve(a_again), Some("a"));
        assert_eq!(table.find("\x7f"), Some(del));
        assert_eq!(table.resolve(Atom::PROTOTYPE), Some("prototype"));
        assert_eq!(table.live_len(), Atom::KNOWN_COUNT as usize);
        let empty_table = AtomTable::new();
        assert_eq!(empty_table.find("a"), None);
        assert_eq!(empty_table.find(""), None);
    }

    #[test]
    fn finding_a_name_does_not_store_it() {
        let mut table = AtomTable::with_known_names();
        let known = table.len();
        assert_eq!(table.find("value"), Some(Atom::VALUE));
        assert_eq!(table.find("other"), None);
        assert_eq!(table.len(), known);
        let other = table.intern("other");
        assert_eq!(table.find("other"), Some(other));
        assert_eq!(AtomTable::new().find(""), None);
    }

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
    fn a_key_is_interned_once_while_its_string_stays_the_same() {
        use crate::vm::ops::string_to_atom;
        let mut engine = crate::Engine::new().expect("engine");
        let vm = &mut engine.realm_mut().vm;
        let id = vm.heap.strings.intern_str("the first text");
        let first = string_to_atom(vm, id);
        let before = total(Event::Intern);
        assert_eq!(string_to_atom(vm, id), first);
        assert_eq!(total(Event::Intern), before);
        vm.heap.strings.free_dynamic(id);
        assert_eq!(vm.heap.strings.intern_str("the second text"), id);
        let second = string_to_atom(vm, id);
        assert_ne!(second, first);
        assert_eq!(vm.atoms.resolve(second), Some("the second text"));
        assert!(vm.reclaim_atoms(0) >= 2);
        assert_eq!(vm.atoms.resolve(second), None);
        vm.atoms.intern("the third text");
        vm.atoms.intern("the fourth text");
        let third = string_to_atom(vm, id);
        assert_eq!(vm.atoms.resolve(third), Some("the second text"));
    }

    #[test]
    fn a_loop_over_keys_and_arrays_interns_nothing() {
        // A collection makes the engine search the prototypes of an array for indices again,
        // and that needs the name of an index. With zeal there is one in every round.
        if cfg!(feature = "gc_zeal") {
            return;
        }
        let mut engine = crate::Engine::new().expect("engine");
        let mut interned = |source: &str| {
            let before = total(Event::Intern);
            engine.eval_script(source).expect(source);
            total(Event::Intern) - before
        };
        interned(
            "var list = [], table = { alpha: 1 }, other = {}, key = ['al', 'pha'].join(''); \
             function spin(n) { for (let i = 0; i < n; i++) { \
                 list.push(i); list.pop(); table[key]; other[key]; new Array() } } spin(3)",
        );
        let (few, many) = (interned("spin(9)"), interned("spin(900)"));
        assert!(many < few + 20, "{few} {many}");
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
