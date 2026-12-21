// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::{StringArena, StringKind};
use crate::value::StringId;

/// A string as the regular expression engines read it. Text outside ASCII is always UTF-16, so
/// that a match offset is a string index and never needs a translation pass.
#[derive(Clone, Copy, Debug)]
pub(crate) enum TextView<'a> {
    Ascii(&'a str),
    Wide(&'a [u16]),
}

impl TextView<'_> {
    pub(crate) fn len(self) -> usize {
        match self {
            Self::Ascii(text) => text.len(),
            Self::Wide(units) => units.len(),
        }
    }

    /// Where a global loop resumes after an empty match. Unicode patterns must not restart in the
    /// middle of a surrogate pair.
    pub(crate) fn after_empty(self, index: u32, unicode: bool) -> u32 {
        match self {
            Self::Wide(units) if unicode => {
                crate::builtins::regexp_cache::advance_string_index(units, index, true)
            }
            _ => index.saturating_add(1),
        }
    }
}

#[derive(Clone, Debug)]
enum Converted {
    Ascii(Box<str>),
    Wide(Box<[u16]>),
}

/// The last long string viewed. A script that calls `exec` in a loop would otherwise validate or
/// widen its whole subject for every match, which is quadratic in the subject.
#[derive(Clone, Debug, Default)]
pub(super) struct ViewCache {
    id: Option<StringId>,
    text: Option<Converted>,
}

impl ViewCache {
    /// Strings never change, so a copy is only wrong once its id names another string.
    /// The arena reports every id it frees.
    pub(super) fn forget(&mut self, id: StringId) {
        if self.id == Some(id) {
            *self = Self::default();
        }
    }
}

/// Checking a string shorter than this costs less than keeping a copy of it. Skipping them also
/// stops short tokens from evicting the long subject they were cut from.
const CACHED_LENGTH: usize = 128;

fn widen(bytes: &[u8]) -> Box<[u16]> {
    bytes.iter().map(|&byte| u16::from(byte)).collect()
}

fn view_once<T>(bytes: &[u8], read: impl FnOnce(TextView<'_>) -> T) -> T {
    match core::str::from_utf8(bytes) {
        Ok(text) if text.is_ascii() => read(TextView::Ascii(text)),
        _ => read(TextView::Wide(&widen(bytes))),
    }
}

impl StringArena {
    fn flat_latin1(&self, id: StringId) -> &[u8] {
        if let Some(bytes) = Self::static_latin1(id) {
            return bytes;
        }
        match self.get(id).map(|data| &data.kind) {
            Some(StringKind::Latin1(bytes)) => bytes,
            _ => &[],
        }
    }

    /// Lends `id` to a matcher. The first ASCII view only borrows, because most subjects are
    /// matched once and a copy would double their memory for nothing.
    pub(crate) fn with_view<T>(
        &mut self,
        id: StringId,
        read: impl FnOnce(TextView<'_>) -> T,
    ) -> T {
        self.flatten(id);
        if let Some(StringKind::Utf16(units)) = self.get(id).map(|data| &data.kind) {
            return read(TextView::Wide(units));
        }
        let bytes = self.flat_latin1(id);
        if bytes.len() < CACHED_LENGTH {
            return view_once(bytes, read);
        }
        let repeated = self.view.id == Some(id);
        if !repeated || self.view.text.is_none() {
            let text = match core::str::from_utf8(bytes) {
                Ok(text) if text.is_ascii() => repeated.then(|| Converted::Ascii(text.into())),
                _ => Some(Converted::Wide(widen(bytes))),
            };
            self.view = ViewCache { id: Some(id), text };
        }
        match &self.view.text {
            Some(Converted::Ascii(text)) => read(TextView::Ascii(text)),
            Some(Converted::Wide(units)) => read(TextView::Wide(units)),
            None => view_once(self.flat_latin1(id), read),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(arena: &mut StringArena, id: StringId) -> (bool, Vec<u16>) {
        arena.with_view(id, |view| match view {
            TextView::Ascii(text) => (true, text.encode_utf16().collect()),
            TextView::Wide(units) => (false, units.to_vec()),
        })
    }

    #[test]
    fn views_agree_with_code_units_on_every_repeat() {
        let mut arena = StringArena::new();
        let ascii = "ab".repeat(CACHED_LENGTH);
        for source in ["", "a", "abc", "caf\u{e9}", "\u{3b1}b", &ascii] {
            for source in [source.to_owned(), format!("{ascii}\u{e9}{source}")] {
                let id = arena.intern_str(&source);
                let expected = arena.code_units(id);
                for _ in 0..3 {
                    let (is_ascii, units) = text(&mut arena, id);
                    assert_eq!(units, expected);
                    assert_eq!(is_ascii, source.is_ascii());
                }
            }
        }
    }

    #[test]
    fn short_strings_do_not_evict_a_long_view() {
        let mut arena = StringArena::new();
        let long = arena.intern_latin1(&[b'x'; CACHED_LENGTH]);
        text(&mut arena, long);
        text(&mut arena, long);
        assert!(arena.view.text.is_some());
        let short = arena.intern_latin1(b"short");
        text(&mut arena, short);
        assert!(arena.view.id == Some(long) && arena.view.text.is_some());
    }

    #[test]
    fn a_freed_id_drops_its_view() {
        let mut arena = StringArena::new();
        let first = arena.intern_latin1(&[b'x'; CACHED_LENGTH]);
        text(&mut arena, first);
        text(&mut arena, first);
        arena.free_dynamic(first);
        let second = arena.intern_latin1(&[b'y'; CACHED_LENGTH]);
        assert_eq!(first, second);
        assert_eq!(text(&mut arena, second).1, [u16::from(b'y'); CACHED_LENGTH]);
    }

    #[test]
    fn slices_flatten_from_their_own_range() {
        let mut arena = StringArena::new();
        let latin = arena.intern_latin1(b"xxcaf\xe9yy");
        let cut = arena.slice(latin, 2, 4);
        assert_eq!(arena.code_units(cut), [0x63, 0x61, 0x66, 0xe9]);
        assert_eq!(arena.as_latin1(cut), Some(&b"caf\xe9"[..]));
        let wide = arena.intern_utf16(&[0x3b1, 0x61, 0x62, 0x3b2]);
        let narrow = arena.slice(wide, 1, 2);
        assert_eq!(arena.code_units(narrow), [0x61, 0x62]);
        assert_eq!(arena.as_latin1(narrow), Some(&b"ab"[..]));
    }
}
