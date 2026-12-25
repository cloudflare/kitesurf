// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ASCII text as a string holds it. Most strings that a program builds are short and soon dead,
//! like the keys of a map, so short text lies in the string itself and costs no allocation.

use crate::atom::Atom;
use crate::value::StringId;
use core::ops::Range;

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

#[cfg(target_pointer_width = "32")]
const _: () = {
    assert!(size_of::<JsStringData>() == 16);
    assert!(size_of::<Option<JsStringData>>() == 16);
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

    #[inline(always)]
    pub(crate) fn known_hash_raw(&self) -> u32 {
        match self {
            Self::AsciiShort { hi, bytes, .. } => hash_short_words(bytes, u32::from(*hi >> 4)),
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
pub(super) fn hash_short_words(bytes: &[u8; SHORT], len: u32) -> u32 {
    if len <= 4 {
        let mut h = super::FNV_OFFSET;
        let prime2 = super::FNV_PRIME.wrapping_mul(super::FNV_PRIME);
        for &byte in &bytes[..len as usize] {
            h = (h ^ u32::from(byte)).wrapping_mul(prime2);
        }
        return h.max(1);
    }
    let w0 = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let w1 = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let w2 = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let mut h = w0.wrapping_mul(0x9E37_79B1)
        ^ w1.wrapping_mul(0x85EB_CA77)
        ^ w2.wrapping_mul(0xC2B2_AE3D)
        ^ len.wrapping_mul(0x27D4_EB2F);
    h ^= h >> 16;
    h = h.wrapping_mul(0x85EB_CA6B);
    h ^= h >> 13;
    h.max(1)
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

#[cfg(test)]
mod tests {
    use super::super::StringArena;
    use super::*;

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
}
