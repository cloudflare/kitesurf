// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Strings read in place. Comparing two strings or using one as a property key needs no copy,
//! and scripts do both far more often than they build new text.

use std::cmp::Ordering;

use crate::value::StringId;

use super::{StringArena, StringKind};

#[derive(Clone, Copy)]
enum Text<'a> {
    Latin1(&'a [u8]),
    Utf16(&'a [u16]),
}

impl<'a> Text<'a> {
    fn part(self, start: u32, len: u32) -> Self {
        let bounds = |size: usize| {
            let begin = (start as usize).min(size);
            begin..begin.saturating_add(len as usize).min(size)
        };
        match self {
            Self::Latin1(bytes) => Self::Latin1(&bytes[bounds(bytes.len())]),
            Self::Utf16(units) => Self::Utf16(&units[bounds(units.len())]),
        }
    }

    fn compare(self, other: Self) -> Ordering {
        let wide = |bytes: &'a [u8]| bytes.iter().map(|&byte| u16::from(byte));
        match (self, other) {
            (Self::Latin1(a), Self::Latin1(b)) => a.cmp(b),
            (Self::Utf16(a), Self::Utf16(b)) => a.cmp(b),
            (Self::Latin1(a), Self::Utf16(b)) => wide(a).cmp(b.iter().copied()),
            (Self::Utf16(a), Self::Latin1(b)) => a.iter().copied().cmp(wide(b)),
        }
    }
}

impl StringArena {
    /// The characters of a string whose text is in one piece, or `None` for a rope.
    fn text(&self, id: StringId) -> Option<Text<'_>> {
        if !id.is_gc_managed() {
            return Self::static_latin1(id).map(Text::Latin1);
        }
        match &self.get(id)?.kind {
            StringKind::Ascii(text) => Some(Text::Latin1(text.as_bytes())),
            StringKind::Latin1(bytes) => Some(Text::Latin1(bytes)),
            StringKind::Utf16(units) => Some(Text::Utf16(units)),
            StringKind::Slice { parent, start, len } => {
                Some(self.text(*parent)?.part(*start, *len))
            }
            StringKind::Rope { .. } => None,
        }
    }

    /// Returns the string as ASCII text when no copy is needed for that. Other Latin-1 text
    /// stays out: its bytes can happen to be valid UTF-8 for different characters.
    pub(crate) fn ascii_text(&self, id: StringId) -> Option<&str> {
        match self.text(id)? {
            Text::Latin1(bytes) if bytes.is_ascii() => std::str::from_utf8(bytes).ok(),
            _ => None,
        }
    }

    pub(crate) fn same_text(&self, left: StringId, right: StringId) -> bool {
        left == right
            || self.len(left) == self.len(right) && self.compare(left, right) == Ordering::Equal
    }

    /// Orders two strings by UTF-16 code units, as the relational operators do.
    pub(crate) fn compare(&self, left: StringId, right: StringId) -> Ordering {
        match (self.text(left), self.text(right)) {
            (Some(a), Some(b)) => a.compare(b),
            _ => self.code_units(left).cmp(&self.code_units(right)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arena_with_samples() -> (StringArena, Vec<StringId>) {
        let mut arena = StringArena::new();
        let ascii = arena.intern_latin1(b"xxabcyy");
        let latin = arena.intern_latin1(b"\xC3\xA9t\xE9");
        let wide = arena.intern_utf16(&[0x61, 0x62, 0x63, 0x0394, 0xD83D, 0xDE00]);
        let narrow_as_wide = arena.intern_utf16(&[0x61, 0x62, 0x63]);
        let abc = arena.slice(ascii, 2, 3);
        let bc = arena.slice(abc, 1, 2);
        let wide_abc = arena.slice(wide, 0, 3);
        let tail = arena.slice(wide, 3, 3);
        let rope = arena.rope(abc, latin);
        let same_rope = arena.rope(wide_abc, latin);
        let single = arena.slice(ascii, 2, 1);
        let samples = vec![
            StringId::EMPTY,
            single,
            ascii,
            latin,
            wide,
            narrow_as_wide,
            abc,
            bc,
            wide_abc,
            tail,
            rope,
            same_rope,
            StringId(1 + 97),
        ];
        (arena, samples)
    }

    #[test]
    fn reading_in_place_agrees_with_copied_code_units() {
        let (arena, samples) = arena_with_samples();
        for &a in &samples {
            for &b in &samples {
                let (left, right) = (arena.code_units(a), arena.code_units(b));
                assert_eq!(
                    arena.same_text(a, b),
                    left == right,
                    "{left:?} == {right:?}"
                );
                assert_eq!(
                    arena.compare(a, b),
                    left.cmp(&right),
                    "{left:?} <=> {right:?}"
                );
            }
            if let Some(text) = arena.ascii_text(a) {
                assert_eq!(text, arena.to_rust_string_lossy(a));
            }
        }
    }

    #[test]
    fn latin1_bytes_that_look_like_utf8_are_not_read_as_ascii() {
        let mut arena = StringArena::new();
        let id = arena.intern_latin1(b"\xC3\xA9");
        assert_eq!(arena.ascii_text(id), None);
        assert_eq!(arena.to_rust_string_lossy(id), "\u{c3}\u{a9}");
    }
}
