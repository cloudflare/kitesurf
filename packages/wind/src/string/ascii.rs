// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ASCII text as a string holds it. Most strings that a program builds are short and soon dead,
//! like the keys of a map, so short text lies in the string itself and costs no allocation.

use core::ops::Range;

/// The longest text that fits where a string has the links to its parts otherwise.
pub(crate) const SHORT: usize = 14;

#[derive(Clone, Debug)]
pub struct AsciiText(Storage);

#[derive(Clone, Debug)]
enum Storage {
    Short { len: u8, bytes: [u8; SHORT] },
    Long(Box<str>),
}

// The slots of strings must not grow for this. Whether they do depends on how the compiler lays
// out the variants, and only the 32-bit build is meant to be this small.
#[cfg(target_pointer_width = "32")]
const _: () = assert!(size_of::<super::StringKind>() == 16);

impl AsciiText {
    /// Returns `None` for text that is too long or not ASCII.
    #[inline]
    pub(super) fn short(text: &[u8]) -> Option<Self> {
        text.is_ascii().then(|| Self::short_ascii(text)).flatten()
    }

    /// Builds inline storage from bytes that the caller already knows are ASCII.
    /// Length must not exceed `SHORT`.
    #[inline(always)]
    pub(super) fn from_short_ascii(bytes: [u8; SHORT], len: u8) -> Self {
        debug_assert!(usize::from(len) <= SHORT && bytes[..usize::from(len)].is_ascii());
        Self(Storage::Short { len, bytes })
    }

    /// Loads an inline ASCII string into two masked `u64` words and its byte length.
    /// Returns `None` for heap-backed (`Long`) strings so callers take the general path.
    #[inline(always)]
    pub(crate) fn short_words(&self) -> Option<(u64, u64, u8)> {
        let Storage::Short { len, bytes } = self.0 else {
            return None;
        };
        let n = usize::from(len);
        let mut w0 = u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]);
        let mut w1 = u64::from_le_bytes([
            bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], 0, 0,
        ]);
        if n < 8 {
            w0 &= (1u64 << (n * 8)) - 1;
            w1 = 0;
        } else if n < SHORT {
            w1 &= (1u64 << ((n - 8) * 8)) - 1;
        }
        Some((w0, w1, len))
    }

    /// Wraps a heap `String` already known to exceed `SHORT`, skipping the inline-short copy.
    /// Callers must pass ASCII text longer than `SHORT` so short strings stay inline.
    #[inline]
    pub(super) fn from_long_str(text: String) -> Self {
        debug_assert!(text.len() > SHORT && text.is_ascii());
        Self(Storage::Long(text.into_boxed_str()))
    }

    /// Copies ASCII bytes into inline storage without rescanning for high bits.
    /// Returns `None` when the slice does not fit in `SHORT`.
    #[inline]
    pub(super) fn short_ascii(text: &[u8]) -> Option<Self> {
        if text.len() > SHORT {
            return None;
        }
        debug_assert!(text.is_ascii());
        let mut bytes = [0; SHORT];
        let mut done = 0;
        copy_piece::<8>(text, &mut bytes, &mut done);
        copy_piece::<4>(text, &mut bytes, &mut done);
        copy_piece::<2>(text, &mut bytes, &mut done);
        copy_piece::<1>(text, &mut bytes, &mut done);
        Some(Self::from_short_ascii(bytes, text.len() as u8))
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        match &self.0 {
            Storage::Short { len, bytes } => bytes.get(..usize::from(*len)).unwrap_or(bytes),
            Storage::Long(text) => text.as_bytes(),
        }
    }

    /// Short text is checked again here, since only bytes can be stored without a pointer. Code
    /// that can work with bytes should use those.
    #[inline(always)]
    pub fn as_str(&self) -> &str {
        match &self.0 {
            Storage::Long(text) => text,
            Storage::Short { .. } => self.short_as_str(),
        }
    }

    #[inline(never)]
    fn short_as_str(&self) -> &str {
        core::str::from_utf8(self.as_bytes()).unwrap_or_default()
    }

    #[inline]
    pub fn len(&self) -> usize {
        match &self.0 {
            Storage::Short { len, .. } => usize::from(*len),
            Storage::Long(text) => text.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(crate) fn get(&self, range: Range<usize>) -> Option<&str> {
        self.as_str().get(range)
    }

    /// Builds ASCII storage from text the caller already verified contains only ASCII bytes.
    /// Avoids re-scanning and intermediate Vec copies during JSON string parsing.
    #[inline]
    pub(super) fn from_ascii(text: &str) -> Self {
        debug_assert!(text.is_ascii());
        let raw = text.as_bytes();
        if raw.len() <= SHORT {
            let mut bytes = [0; SHORT];
            let mut done = 0;
            copy_piece::<8>(raw, &mut bytes, &mut done);
            copy_piece::<4>(raw, &mut bytes, &mut done);
            copy_piece::<2>(raw, &mut bytes, &mut done);
            copy_piece::<1>(raw, &mut bytes, &mut done);
            return Self(Storage::Short {
                len: raw.len() as u8,
                bytes,
            });
        }
        Self(Storage::Long(text.into()))
    }

    /// Moves a long ASCII buffer out so a parser can read it without copying the input text.
    /// The caller must return the buffer with `restore_long` before anything reads the string.
    pub(super) fn take_long(&mut self) -> Option<Box<str>> {
        if !matches!(self.0, Storage::Long(_)) {
            return None;
        }
        let empty = Storage::Short {
            len: 0,
            bytes: [0; SHORT],
        };
        match core::mem::replace(&mut self.0, empty) {
            Storage::Long(text) => Some(text),
            Storage::Short { .. } => None,
        }
    }

    /// Puts back the long ASCII buffer previously moved out by `take_long`.
    /// Restores the original storage variant and byte length in place.
    pub(super) fn restore_long(&mut self, text: Box<str>) {
        self.0 = Storage::Long(text);
    }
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

impl From<&str> for AsciiText {
    fn from(text: &str) -> Self {
        Self::short(text.as_bytes()).unwrap_or_else(|| Self(Storage::Long(text.into())))
    }
}

impl From<String> for AsciiText {
    fn from(text: String) -> Self {
        let short = Self::short(text.as_bytes());
        short.unwrap_or_else(|| Self(Storage::Long(text.into_boxed_str())))
    }
}

impl PartialEq for AsciiText {
    fn eq(&self, other: &Self) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl Eq for AsciiText {}

#[cfg(test)]
mod tests {
    use super::super::{StringArena, StringKind};
    use super::*;

    #[test]
    fn text_of_every_length_reads_the_same() {
        let long = "0123456789abcdefghijklmnopqrstuvwxyz";
        for len in 0..=long.len() {
            let text = &long[..len];
            for stored in [AsciiText::from(text), AsciiText::from(text.to_owned())] {
                assert_eq!(matches!(stored.0, Storage::Short { .. }), len <= SHORT);
                assert_eq!((stored.as_str(), stored.len()), (text, len));
                assert_eq!(stored.as_bytes(), text.as_bytes());
                assert_eq!(stored.is_empty(), len == 0);
                assert_eq!(stored, AsciiText::from(text));
                assert_eq!(stored.get(0..len), Some(text));
                assert_eq!(stored.get(len / 2..len), Some(&text[len / 2..]));
                assert_eq!(stored.get(0..len + 1), None);
            }
        }
        assert_ne!(AsciiText::from("ab"), AsciiText::from("abc"));
        assert!(AsciiText::short("caf\u{e9}".as_bytes()).is_none());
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
        let kind = arena.get(rope).map(|data| &data.kind);
        assert_eq!(kind, Some(&StringKind::Ascii("textfirst text".into())));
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
        let dirty = AsciiText::from_short_ascii(*b"abCDEFGHIJKLMN", 2);
        assert_eq!(
            dirty.short_words(),
            Some((u64::from(u16::from_le_bytes(*b"ab")), 0, 2)),
        );
        let dirty10 = AsciiText::from_short_ascii(*b"abcdefghijKLMN", 10);
        let (w0, w1, len) = dirty10.short_words().expect("short");
        assert_eq!(len, 10);
        assert_eq!(w0, u64::from_le_bytes(*b"abcdefgh"));
        assert_eq!(w1, u64::from(u16::from_le_bytes(*b"ij")));
        assert_eq!(AsciiText::from("0123456789abcde").short_words(), None);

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
                          + 'AbCdEfGhIjKlMn'.toUpperCase().length; \
                     } return n; })()",
                )
                .expect("case shortcut loop");
            assert_eq!(out, "672");
            assert_eq!(
                crate::counters::total(crate::counters::Event::BuiltinCall) - before,
                0,
            );
        }
    }
}
