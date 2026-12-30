// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ASCII text as a string holds it. Most strings that a program builds are short and soon dead,
//! like the keys of a map, so short text lies in the string itself and costs no allocation.

use super::StringArena;
use crate::atom::Atom;
use crate::value::StringId;
use core::ops::Range;
use alloc::boxed::Box;
use alloc::string::String;

pub(crate) const SHORT: usize = 12;
pub(super) const NO_ATOM: u32 = 0xF_FFFF;
const ATOM_HI_MASK: u8 = 0x0F;
const FLAG_ASCII: u8 = 1 << 7;
const FLAG_WIDE: u8 = 1 << 6;

#[derive(Clone, Debug)]
pub enum JsStringData {
    AsciiShort {
        hi: u8,
        lo: u16,
        bytes: [u8; SHORT],
    },
    AsciiLong {
        hi: u8,
        lo: u16,
        hash: u32,
        text: Box<str>,
    },
    Latin1 {
        hi: u8,
        lo: u16,
        hash: u32,
        bytes: Box<[u8]>,
    },
    Utf16 {
        hi: u8,
        lo: u16,
        hash: u32,
        units: Box<[u16]>,
    },
    Slice {
        hi: u8,
        lo: u16,
        parent: StringId,
        start: u32,
        len: u32,
    },
    Rope {
        hi: u8,
        lo: u16,
        left: StringId,
        right: StringId,
        len: u32,
    },
}

const _: () = {
    crate::platform::assert_size_32::<JsStringData>(16);
    crate::platform::assert_size_32::<Option<JsStringData>>(16);
};

impl JsStringData {
    #[inline(always)]
    pub(super) fn ascii_short(bytes: [u8; SHORT], len: u8) -> Self {
        debug_assert!(usize::from(len) <= SHORT);
        debug_assert!(bytes[..usize::from(len)].is_ascii());
        debug_assert!(bytes[usize::from(len)..].iter().all(|&b| b == 0));
        Self::AsciiShort {
            hi: (len << 4) | ATOM_HI_MASK,
            lo: u16::MAX,
            bytes,
        }
    }

    /// Loads an inline ASCII string into its first eight bytes and next four bytes.
    /// Returns `None` for every other representation so callers take the general path.
    #[inline(always)]
    pub(crate) fn short_words(&self) -> Option<(u64, u64, u8)> {
        let Self::AsciiShort { hi, bytes, .. } = self else {
            return None;
        };
        let w0 = u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]);
        let w1 = u64::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11], 0, 0, 0, 0]);
        Some((w0, w1, hi >> 4))
    }

    /// Copies ASCII bytes into inline storage without rescanning for high bits.
    /// Returns `None` when the slice does not fit in `SHORT`.
    #[inline]
    pub(super) fn short_ascii(text: &[u8]) -> Option<Self> {
        if text.len() > SHORT {
            return None;
        }
        debug_assert!(text.is_ascii());
        Some(Self::ascii_short(pack_short(text), text.len() as u8))
    }

    #[inline]
    pub(super) fn short(text: &[u8]) -> Option<Self> {
        text.is_ascii().then(|| Self::short_ascii(text)).flatten()
    }

    #[inline]
    pub(super) fn from_ascii(text: &str) -> Self {
        debug_assert!(text.is_ascii());
        if text.len() <= SHORT {
            return Self::ascii_short(pack_short(text.as_bytes()), text.len() as u8);
        }
        Self::ascii_long(text.into())
    }

    #[inline]
    pub(super) fn from_long_str(text: String) -> Self {
        debug_assert!(text.len() > SHORT && text.is_ascii());
        Self::ascii_long(text.into_boxed_str())
    }

    #[inline]
    pub(super) fn ascii_long(text: Box<str>) -> Self {
        Self::AsciiLong {
            hi: ATOM_HI_MASK,
            lo: u16::MAX,
            hash: 0,
            text,
        }
    }

    #[inline]
    pub(super) fn latin1(bytes: Box<[u8]>, ascii: bool) -> Self {
        let hi = ATOM_HI_MASK | if ascii { FLAG_ASCII } else { 0 };
        Self::Latin1 {
            hi,
            lo: u16::MAX,
            hash: 0,
            bytes,
        }
    }

    #[inline]
    pub(super) fn latin1_with_header(hi: u8, lo: u16, bytes: Box<[u8]>) -> Self {
        debug_assert_eq!(hi & FLAG_WIDE, 0);
        Self::Latin1 {
            hi,
            lo,
            hash: 0,
            bytes,
        }
    }

    #[inline]
    pub(super) fn utf16(units: Box<[u16]>) -> Self {
        Self::Utf16 {
            hi: ATOM_HI_MASK,
            lo: u16::MAX,
            hash: 0,
            units,
        }
    }

    #[inline]
    pub(super) fn slice(parent: StringId, start: u32, len: u32, ascii: bool, wide: bool) -> Self {
        let flags = (if ascii { FLAG_ASCII } else { 0 }) | (if wide { FLAG_WIDE } else { 0 });
        Self::Slice {
            hi: ATOM_HI_MASK | flags,
            lo: u16::MAX,
            parent,
            start,
            len,
        }
    }

    #[inline]
    pub(super) fn rope(left: StringId, right: StringId, len: u32, ascii: bool, wide: bool) -> Self {
        let flags = (if ascii { FLAG_ASCII } else { 0 }) | (if wide { FLAG_WIDE } else { 0 });
        Self::Rope {
            hi: ATOM_HI_MASK | flags,
            lo: u16::MAX,
            left,
            right,
            len,
        }
    }

    #[inline(always)]
    pub fn len(&self) -> u32 {
        match self {
            Self::AsciiShort { hi, .. } => u32::from(hi >> 4),
            Self::AsciiLong { text, .. } => text.len() as u32,
            Self::Latin1 { bytes, .. } => bytes.len() as u32,
            Self::Utf16 { units, .. } => units.len() as u32,
            Self::Slice { len, .. } | Self::Rope { len, .. } => *len,
        }
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline(always)]
    pub(crate) fn is_ascii(&self) -> bool {
        match self {
            Self::AsciiShort { .. } | Self::AsciiLong { .. } => true,
            Self::Latin1 { hi, .. } | Self::Slice { hi, .. } | Self::Rope { hi, .. } => {
                hi & FLAG_ASCII != 0
            }
            Self::Utf16 { .. } => false,
        }
    }

    #[inline(always)]
    pub(super) fn set_ascii(&mut self, ascii: bool) {
        let hi = match self {
            Self::Latin1 { hi, .. } | Self::Slice { hi, .. } | Self::Rope { hi, .. } => hi,
            _ => return,
        };
        if ascii {
            *hi |= FLAG_ASCII;
        } else {
            *hi &= !FLAG_ASCII;
        }
    }

    #[inline(always)]
    pub(super) fn is_wide_flag(&self) -> bool {
        match self {
            Self::Utf16 { .. } => true,
            Self::Slice { hi, .. } | Self::Rope { hi, .. } => hi & FLAG_WIDE != 0,
            _ => false,
        }
    }

    #[inline(always)]
    pub(super) fn atom_raw(&self) -> u32 {
        let (hi, lo) = self.hi_lo();
        (u32::from(*hi & ATOM_HI_MASK) << 16) | u32::from(*lo)
    }

    #[inline(always)]
    pub(super) fn atom(&self) -> Option<Atom> {
        let raw = self.atom_raw();
        (raw != NO_ATOM).then_some(Atom(raw))
    }

    #[inline(always)]
    pub(super) fn set_atom_raw(&mut self, raw: u32) {
        let (hi, lo) = self.hi_lo_mut();
        *hi = (*hi & !ATOM_HI_MASK) | (((raw >> 16) as u8) & ATOM_HI_MASK);
        *lo = raw as u16;
    }

    #[inline(always)]
    fn hi_lo(&self) -> (&u8, &u16) {
        match self {
            Self::AsciiShort { hi, lo, .. }
            | Self::AsciiLong { hi, lo, .. }
            | Self::Latin1 { hi, lo, .. }
            | Self::Utf16 { hi, lo, .. }
            | Self::Slice { hi, lo, .. }
            | Self::Rope { hi, lo, .. } => (hi, lo),
        }
    }

    #[inline(always)]
    fn hi_lo_mut(&mut self) -> (&mut u8, &mut u16) {
        match self {
            Self::AsciiShort { hi, lo, .. }
            | Self::AsciiLong { hi, lo, .. }
            | Self::Latin1 { hi, lo, .. }
            | Self::Utf16 { hi, lo, .. }
            | Self::Slice { hi, lo, .. }
            | Self::Rope { hi, lo, .. } => (hi, lo),
        }
    }

    #[inline(always)]
    pub(crate) fn ascii_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::AsciiShort { hi, bytes, .. } => {
                Some(bytes.get(..usize::from(*hi >> 4)).unwrap_or(bytes))
            }
            Self::AsciiLong { text, .. } => Some(text.as_bytes()),
            Self::Latin1 { hi, bytes, .. } if *hi & FLAG_ASCII != 0 => Some(bytes),
            _ => None,
        }
    }

    #[inline(always)]
    pub(crate) fn ascii_str(&self) -> Option<&str> {
        match self {
            Self::AsciiLong { text, .. } => Some(&**text),
            Self::AsciiShort { hi, bytes, .. } => Some(short_as_str(bytes, *hi >> 4)),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn ascii_str_range(&self, range: Range<usize>) -> Option<&str> {
        self.ascii_str()?.get(range)
    }

    #[inline(always)]
    pub(crate) fn stored_hash(&self) -> u32 {
        match self {
            Self::AsciiLong { hash, .. } | Self::Latin1 { hash, .. } | Self::Utf16 { hash, .. } => {
                *hash
            }
            _ => 0,
        }
    }

    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn known_hash_raw(&self) -> u32 {
        match self {
            Self::AsciiShort { hi, bytes, .. } => {
                hash_short_words(crate::hash::seed(), bytes, u32::from(*hi >> 4))
            }
            Self::AsciiLong { hash, .. } | Self::Latin1 { hash, .. } | Self::Utf16 { hash, .. } => {
                *hash
            }
            _ => 0,
        }
    }

    #[inline(always)]
    pub(crate) fn known_hash_with_seed(&self, seed: u64) -> u32 {
        match self {
            Self::AsciiShort { hi, bytes, .. } => {
                hash_short_words(seed, bytes, u32::from(*hi >> 4))
            }
            Self::AsciiLong { hash, .. } | Self::Latin1 { hash, .. } | Self::Utf16 { hash, .. } => {
                *hash
            }
            _ => 0,
        }
    }

    #[inline(always)]
    pub(super) fn set_hash(&mut self, value: u32) {
        match self {
            Self::AsciiLong { hash, .. } | Self::Latin1 { hash, .. } | Self::Utf16 { hash, .. } => {
                *hash = value
            }
            _ => {}
        }
    }

    #[inline(always)]
    pub(crate) fn has_children(&self) -> bool {
        matches!(self, Self::Rope { .. })
            || matches!(self, Self::Slice { parent, .. } if parent.is_gc_managed())
    }

    #[inline(always)]
    pub(crate) fn children(&self) -> [Option<StringId>; 2] {
        match self {
            Self::Slice { parent, .. } if parent.is_gc_managed() => [Some(*parent), None],
            Self::Rope { left, right, .. } => [Some(*left), Some(*right)],
            _ => [None; 2],
        }
    }

    #[inline(always)]
    pub(crate) fn payload_bytes(&self) -> usize {
        match self {
            Self::AsciiShort { hi, .. } => usize::from(*hi >> 4),
            Self::AsciiLong { text, .. } => text.len(),
            Self::Latin1 { bytes, .. } => bytes.len(),
            Self::Utf16 { units, .. } => units.len() * 2,
            Self::Slice { parent, len, .. } if !parent.is_gc_managed() => *len as usize,
            Self::Slice { .. } | Self::Rope { .. } => size_of::<JsStringData>(),
        }
    }
}

#[inline(never)]
fn short_as_str(bytes: &[u8; SHORT], len: u8) -> &str {
    let slice = bytes.get(..usize::from(len)).unwrap_or(bytes);
    core::str::from_utf8(slice).unwrap_or_default()
}

#[inline(always)]
pub(super) fn short_eq(ah: u8, ab: &[u8; SHORT], bh: u8, bb: &[u8; SHORT]) -> bool {
    let a0 = u64::from_le_bytes([ab[0], ab[1], ab[2], ab[3], ab[4], ab[5], ab[6], ab[7]]);
    let b0 = u64::from_le_bytes([bb[0], bb[1], bb[2], bb[3], bb[4], bb[5], bb[6], bb[7]]);
    let a1 = u32::from_le_bytes([ab[8], ab[9], ab[10], ab[11]]);
    let b1 = u32::from_le_bytes([bb[8], bb[9], bb[10], bb[11]]);
    (ah >> 4) == (bh >> 4) && a0 == b0 && a1 == b1
}

#[inline(always)]
pub(super) fn short_cmp(ah: u8, ab: &[u8; SHORT], bh: u8, bb: &[u8; SHORT]) -> core::cmp::Ordering {
    let a0 = u64::from_be_bytes([ab[0], ab[1], ab[2], ab[3], ab[4], ab[5], ab[6], ab[7]]);
    let b0 = u64::from_be_bytes([bb[0], bb[1], bb[2], bb[3], bb[4], bb[5], bb[6], bb[7]]);
    if a0 != b0 {
        return a0.cmp(&b0);
    }
    let a1 = u32::from_be_bytes([ab[8], ab[9], ab[10], ab[11]]);
    let b1 = u32::from_be_bytes([bb[8], bb[9], bb[10], bb[11]]);
    if a1 != b1 {
        return a1.cmp(&b1);
    }
    (ah >> 4).cmp(&(bh >> 4))
}

#[inline(always)]
pub(super) fn compare_flat(a: &JsStringData, b: &JsStringData) -> Option<core::cmp::Ordering> {
    if let (
        JsStringData::AsciiShort {
            hi: ah, bytes: ab, ..
        },
        JsStringData::AsciiShort {
            hi: bh, bytes: bb, ..
        },
    ) = (a, b)
    {
        return Some(short_cmp(*ah, ab, *bh, bb));
    }
    let (ab, bb) = (a.ascii_bytes()?, b.ascii_bytes()?);
    if let (Some(&x), Some(&y)) = (ab.first(), bb.first())
        && x != y
    {
        return Some(x.cmp(&y));
    }
    Some(ab.cmp(bb))
}

#[inline(always)]
pub(super) fn hash_short_words(seed: u64, bytes: &[u8; SHORT], len: u32) -> u32 {
    let w0 = u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]);
    let w1 = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    crate::hash::hash_short_words(seed ^ crate::hash::STRING_HASH_DOMAIN, w0, w1, len)
}

/// Copies the next `N` bytes if there are that many. A copy of unknown length is a bulk operation
/// in Wasm, and those leave the compiled code even for a few bytes.
#[inline(always)]
fn copy_piece<const N: usize>(text: &[u8], out: &mut [u8; SHORT], done: &mut usize) {
    let end = *done + N;
    if let (Some(piece), Some(place)) = (text.get(*done..end), out.get_mut(*done..end)) {
        place.copy_from_slice(piece);
        *done = end;
    }
}

#[inline(always)]
pub(super) fn pack_short(text: &[u8]) -> [u8; SHORT] {
    let mut bytes = [0; SHORT];
    let mut done = 0;
    copy_piece::<8>(text, &mut bytes, &mut done);
    copy_piece::<4>(text, &mut bytes, &mut done);
    copy_piece::<2>(text, &mut bytes, &mut done);
    copy_piece::<1>(text, &mut bytes, &mut done);
    bytes
}

impl StringArena {
    /// Takes the text in two registers, because a buffer would cost the caller a stack frame.
    /// Callers guarantee `len <= SHORT`, ASCII bytes, and zero padding beyond `len`.
    #[inline(never)]
    pub(crate) fn alloc_short_words(&mut self, w0: u64, w1: u64, len: u8) -> StringId {
        if len == 0 {
            return StringId::EMPTY;
        }
        if len == 1 {
            return StringId(u32::from(w0 as u8) + 1);
        }
        let r0 = w0.to_le_bytes();
        let r1 = w1.to_le_bytes();
        let bytes = [
            r0[0], r0[1], r0[2], r0[3], r0[4], r0[5], r0[6], r0[7], r1[0], r1[1], r1[2], r1[3],
        ];
        let data = JsStringData::ascii_short(bytes, len);
        let has_fallback = self.unswept.is_some();
        let unswept = &mut self.unswept;
        let raw =
            self.dynamic
                .alloc_with_fallback(data, usize::from(len), has_fallback, |dynamic| {
                    if let Some(sweep) = unswept.as_deref_mut() {
                        dynamic.make_room(sweep, drop);
                    }
                });
        self.set_compound_bit(raw, false);
        if self.dynamic.has_grown() {
            self.call_limit = 0;
        }
        Self::id_from_raw(raw)
    }

    /// Indexes `AsciiShort` and `AsciiLong` strings without building a `Text` enum on the stack.
    /// Returns `None` for other string kinds or out-of-bounds indices so callers fall back cleanly.
    #[inline(always)]
    pub(crate) fn ascii_fast_char(&self, id: StringId, index: u32) -> Option<StringId> {
        let idx = index as usize;
        let byte = match self.get(id)? {
            JsStringData::AsciiShort { hi, bytes, .. } => {
                let len = usize::from(*hi >> 4);
                *bytes.get(idx).filter(|_| idx < len)?
            }
            JsStringData::AsciiLong { text, .. } => *text.as_bytes().get(idx)?,
            _ => return None,
        };
        debug_assert!(byte < 128);
        Some(StringId(u32::from(byte) + 1))
    }
}

#[cfg(test)]
mod tests {
    use super::super::StringArena;
    use super::*;
    use alloc::{format, vec};
    use alloc::borrow::ToOwned;
    use alloc::vec::Vec;

    #[test]
    fn text_of_every_length_reads_the_same() {
        let long = "0123456789abcdefghijklmnopqrstuvwxyz";
        for len in 0..=long.len() {
            let text = &long[..len];
            let mut variants = vec![JsStringData::from_ascii(text)];
            if len > SHORT {
                variants.push(JsStringData::from_long_str(text.to_owned()));
            }
            for stored in variants {
                let inline = matches!(stored, JsStringData::AsciiShort { .. });
                assert_eq!(inline, len <= SHORT);
                assert_eq!(
                    (stored.ascii_str().unwrap(), stored.len() as usize),
                    (text, len)
                );
                assert_eq!(stored.ascii_bytes(), Some(text.as_bytes()));
                assert_eq!(stored.is_empty(), len == 0);
                assert_eq!(stored.ascii_str_range(0..len), Some(text));
                assert_eq!(stored.ascii_str_range(len / 2..len), Some(&text[len / 2..]));
                assert_eq!(stored.ascii_str_range(0..len + 1), None);
            }
        }
        assert_ne!(
            JsStringData::from_ascii("ab").ascii_bytes(),
            JsStringData::from_ascii("abc").ascii_bytes()
        );
        assert!(JsStringData::short(b"caf\xe9").is_none());
    }

    /// A slot moves when there are more strings, and takes the text with it.
    /// Slices and ropes only name the string, so they have to find it again.
    #[test]
    fn short_text_survives_the_growth_of_the_arena() {
        let mut arena = StringArena::new();
        let first = arena.intern_latin1(b"first text");
        let slice = arena.slice_view(first, 6, 4);
        let rope = arena.rope(slice, first);
        let ids: Vec<_> = (0..1000)
            .map(|number| arena.intern_str(&format!("text {number}")))
            .collect();
        for (number, &id) in ids.iter().enumerate() {
            assert_eq!(arena.to_rust_string_lossy(id), format!("text {number}"));
        }
        assert_eq!(arena.to_rust_string_lossy(slice), "text");
        assert_eq!(arena.ascii_text(slice), Some("text"));
        assert_eq!(arena.to_rust_string_lossy(rope), "textfirst text");
        arena.flatten(rope);
        assert_eq!(arena.ascii_text(rope), Some("textfirst text"));
        assert!(matches!(
            arena.get(rope),
            Some(JsStringData::AsciiLong { text, .. }) if &**text == "textfirst text"
        ));
    }

    #[test]
    fn ropes_know_whether_a_part_is_wide() {
        let mut arena = StringArena::new();
        let narrow = arena.intern_str("narrow");
        let wide = arena.intern_str("\u{3b1}\u{3b2}");
        let (plain, mixed) = (arena.rope(narrow, narrow), arena.rope(narrow, wide));
        assert!(!arena.is_utf16(plain) && arena.is_utf16(mixed));
        arena.remember_key(mixed, crate::atom::Atom(77));
        assert!(arena.is_utf16(mixed) && !arena.is_ascii(mixed));
        let nested = arena.rope(mixed, plain);
        assert!(arena.is_utf16(nested));
        assert_eq!(arena.key_atom(nested), None);
    }

    #[test]
    fn short_ascii_case_swar_and_unicode_fallbacks_match_v8() {
        let dirty = JsStringData::ascii_short(pack_short(b"ab"), 2);
        assert_eq!(
            dirty.short_words(),
            Some((u64::from(u16::from_le_bytes(*b"ab")), 0, 2)),
        );
        let dirty10 = JsStringData::ascii_short(pack_short(b"abcdefghij"), 10);
        let (w0, w1, len) = dirty10.short_words().expect("short");
        assert_eq!(len, 10);
        assert_eq!(w0, u64::from_le_bytes(*b"abcdefgh"));
        assert_eq!(w1, u64::from(u16::from_le_bytes(*b"ij")));
        assert_eq!(
            JsStringData::from_ascii("0123456789abcde").short_words(),
            None
        );

        let script = r#"(() => {
            const dotted = "\u0130".toLowerCase();
            const dottedCodes = [dotted.charCodeAt(0), dotted.charCodeAt(1)].join(",");
            let errNull = "ok";
            try { String.prototype.toLowerCase.call(null); } catch (e) { errNull = e.name; }
            return [
                "".toLowerCase(),
                "".toUpperCase(),
                "A".toLowerCase(),
                "z".toUpperCase(),
                "@AZ[`az{".toLowerCase(),
                "@AZ[`az{".toUpperCase(),
                "AbCdEfG".toLowerCase(),
                "AbCdEfGh".toUpperCase(),
                "Hello World".toLowerCase(),
                "Hello World".toUpperCase(),
                "AbCdEfGhIjKlMn".toLowerCase(),
                "AbCdEfGhIjKlMn".toUpperCase(),
                "AbCdEfGhIjKlMnO".toLowerCase(),
                "AbCdEfGhIjKlMnO".toUpperCase(),
                "hello".toLowerCase(),
                "HELLO".toUpperCase(),
                "caf\u00e9".toUpperCase(),
                "CAF\u00c9".toLowerCase(),
                "stra\u00dfe".toUpperCase(),
                "\u00df".toUpperCase(),
                dotted.length + ":" + dottedCodes,
                "\u039f\u0394\u03a5\u03a3\u03a3\u0395\u03a5\u03a3".toLowerCase(),
                "\u03a3".toLowerCase(),
                "\u0391\u03a3".toLowerCase(),
                String.prototype.toUpperCase.call(42),
                errNull,
            ].join("|");
        })()"#;
        assert_eq!(
            crate::eval_fresh(script).expect("string case"),
            "||a|Z|@az[`az{|@AZ[`AZ{|abcdefg|ABCDEFGH|hello world|HELLO WORLD|\
             abcdefghijklmn|ABCDEFGHIJKLMN|abcdefghijklmno|ABCDEFGHIJKLMNO|hello|HELLO|\
             CAF\u{00c9}|caf\u{00e9}|STRASSE|SS|2:105,775|\
             \u{03bf}\u{03b4}\u{03c5}\u{03c3}\u{03c3}\u{03b5}\u{03c5}\u{03c2}|\
             \u{03c3}|\u{03b1}\u{03c2}|42|TypeError",
        );
        if !cfg!(feature = "gc_zeal") {
            let mut engine = crate::Engine::new().expect("engine");
            let before = crate::counters::total(crate::counters::Event::BuiltinCall);
            let out = engine
                .eval_script(
                    "(function() { let n = 0; \
                     for (let i = 0; i < 16; i++) { \
                       n += 'Hello World'.toLowerCase().length \
                          + 'Hello World'.toUpperCase().length \
                          + 'hello'.toLowerCase().length \
                          + 'A'.toLowerCase().length \
                          + 'AbCdEfGhIjKl'.toUpperCase().length; \
                     } return n; })()",
                )
                .expect("case shortcut loop");
            assert_eq!(out, "640");
            assert_eq!(
                crate::counters::total(crate::counters::Event::BuiltinCall) - before,
                0,
            );
        }
    }

    #[test]
    fn short_boundary_and_slot_size() {
        assert_eq!(size_of::<Option<JsStringData>>(), size_of::<JsStringData>());
        #[cfg(target_pointer_width = "32")]
        assert_eq!(size_of::<JsStringData>(), 16);
        let mut arena = StringArena::new();
        let short = arena.intern_str("0123456789ab");
        assert!(matches!(
            arena.get(short),
            Some(JsStringData::AsciiShort { .. })
        ));
        assert_eq!(arena.len(short), 12);
        assert_eq!(arena.ascii_text(short), Some("0123456789ab"));
        let long = arena.intern_str("0123456789abc");
        assert!(matches!(
            arena.get(long),
            Some(JsStringData::AsciiLong { .. })
        ));
        assert_eq!(arena.len(long), 13);
        assert_eq!(arena.ascii_text(long), Some("0123456789abc"));
    }

    #[test]
    fn hashes_agree_across_short_long_and_compound_forms() {
        let mut arena = StringArena::new();
        let source = "0123456789abcdefghij";
        for len in [0usize, 1, 2, 3, 4, 5, 8, 11, 12, 13, 14, 20] {
            let text = &source[..len];
            let units: Vec<u16> = text.bytes().map(u16::from).collect();
            let direct = arena.intern_str(text);
            let lit = arena.literal(&units);
            let lit_ascii = arena.literal_ascii(text.as_bytes());
            if (2..=12).contains(&len) {
                let copy = arena.intern_str(text);
                assert_eq!(arena.known_hash(copy), arena.hash_of(direct));
            }
            let hash = arena.hash_of(direct);
            assert_ne!(hash, 0);
            assert_eq!(arena.hash_of(lit), hash);
            assert_eq!(arena.hash_of(lit_ascii), hash);
            if len >= 2 {
                let left = arena.intern_str(&text[..len / 2]);
                let right = arena.intern_str(&text[len / 2..]);
                let rope = arena.rope(left, right);
                assert_eq!(arena.hash_of(rope), hash);
                let padded = format!("xx{text}yy");
                let base = arena.intern_str(&padded);
                let slice = arena.slice(base, 2, len as u32);
                assert_eq!(arena.hash_of(slice), hash);
            }
        }
        for text in ["\u{e9}", "caf\u{e9}", "caf\u{e9}0123456789"] {
            let units: Vec<u16> = text.encode_utf16().collect();
            let direct = arena.intern_str(text);
            let lit = arena.literal(&units);
            assert_eq!(arena.hash_of(direct), arena.hash_of(lit));
        }
        for text in ["\u{3b1}\u{3b2}", "\u{3b1}234567890123"] {
            let units: Vec<u16> = text.encode_utf16().collect();
            let direct = arena.intern_str(text);
            let lit = arena.literal(&units);
            assert_eq!(arena.hash_of(direct), arena.hash_of(lit));
        }
    }
}
