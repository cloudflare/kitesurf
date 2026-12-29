// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Which font each short piece of text got, kept across layout passes.

use crate::fonts::{FontId, FontRegistry};

const SLOTS: usize = 1024;
const NO_FONT: u32 = u32::MAX;

const INLINE_TEXT_BYTES: usize = 24;
/// Room for a tag with a script and a region, such as `zh-Hans-CN`.
const INLINE_LANG_BYTES: usize = 16;

#[derive(Clone, Copy, Debug)]
struct Slot {
    key: u64,
    font_key: u64,
    text: [u8; INLINE_TEXT_BYTES],
    lang: [u8; INLINE_LANG_BYTES],
    /// Text length in bits 0..8, language length in bits 8..16.
    lens: u16,
    font: u32,
    weight: f32,
}

const EMPTY: Slot = Slot {
    key: 0,
    font_key: 0,
    text: [0; INLINE_TEXT_BYTES],
    lang: [0; INLINE_LANG_BYTES],
    lens: 0,
    font: NO_FONT,
    weight: 0.0,
};

/// Direct-mapped cache of font lookups, valid for one state of the registry.
#[derive(Clone, Debug, Default)]
pub struct FontChoices {
    generation: u32,
    fonts: usize,
    /// Empty until the first lookup, then `SLOTS` long.
    slots: Vec<Slot>,
}

impl FontChoices {
    /// Drop every choice when `fonts` changed since the last call.
    #[inline]
    pub fn sync(&mut self, fonts: &FontRegistry) {
        if self.generation != fonts.generation() || self.fonts != fonts.len() {
            self.generation = fonts.generation();
            self.fonts = fonts.len();
            self.slots.clear();
        }
    }

    /// The font and weight for `text` in a style whose font selection hashes to `font_key`.
    /// `resolve` runs when they are not known yet.
    #[inline]
    pub fn get_or_resolve(
        &mut self,
        font_key: u64,
        text: &str,
        language: Option<&str>,
        resolve: impl FnOnce() -> Option<(FontId, f32)>,
    ) -> Option<(FontId, f32)> {
        let lang = language.unwrap_or("");
        if text.len() > INLINE_TEXT_BYTES || lang.len() > INLINE_LANG_BYTES {
            return resolve();
        }
        if self.slots.is_empty() {
            self.slots.resize(SLOTS, EMPTY);
        }
        // Zero marks an empty slot.
        let key = lookup_key(font_key, text, language) | 1;
        let lens = text.len() as u16 | ((lang.len() as u16) << 8);
        let slot = &mut self.slots[(key >> 1) as usize & (SLOTS - 1)];
        if slot.key != key
            || slot.font_key != font_key
            || slot.lens != lens
            || &slot.text[..text.len()] != text.as_bytes()
            || &slot.lang[..lang.len()] != lang.as_bytes()
        {
            let found = resolve();
            let (font, weight) =
                found.map_or((NO_FONT, 0.0), |(font, weight)| (font.index(), weight));
            *slot = Slot {
                key,
                font_key,
                text: [0; INLINE_TEXT_BYTES],
                lang: [0; INLINE_LANG_BYTES],
                lens,
                font,
                weight,
            };
            slot.text[..text.len()].copy_from_slice(text.as_bytes());
            slot.lang[..lang.len()].copy_from_slice(lang.as_bytes());
            return found;
        }
        FontId::from_index(slot.font).map(|font| (font, slot.weight))
    }
}

/// 64-bit FNV-1a over the text and language, starting from `font_key`. The usual hasher keeps
/// only 32 bits on wasm32, too few for a key that is not compared with its source.
fn lookup_key(font_key: u64, text: &str, language: Option<&str>) -> u64 {
    // No UTF-8 string contains 0xff, so it separates the two.
    let language = language.map_or(&[][..], str::as_bytes);
    let language = if language.len() > crate::fonts::LANGUAGE_TAG_BUF_BYTES {
        &[][..]
    } else {
        language
    };
    let bytes = text.as_bytes().iter().chain(&[0xff]).chain(language);
    fnv1a(font_key, bytes.copied())
}

/// Continue a 64-bit FNV-1a hash with `bytes`.
#[inline]
pub fn fnv1a(hash: u64, bytes: impl Iterator<Item = u8>) -> u64 {
    bytes.fold(hash, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::{lookup_key, FontChoices, EMPTY, SLOTS};
    use crate::fonts::FontId;

    #[test]
    fn choice_for_a_tag_with_script_and_region_is_kept() {
        let mut choices = FontChoices::default();
        let found = Some((FontId::from_index(0).expect("id"), 400.0));
        choices.get_or_resolve(1, "a", Some("zh-Hans-CN"), || found);
        let again = choices.get_or_resolve(1, "a", Some("zh-Hans-CN"), || panic!("not kept"));
        assert_eq!(again.map(|(font, _)| font.index()), Some(0));
        let other = choices.get_or_resolve(1, "a", Some("zh-Hant-TW"), || None);
        assert!(other.is_none());
    }

    #[test]
    fn colliding_key_does_not_reuse_another_text() {
        let mut choices = FontChoices::default();
        let first = choices.get_or_resolve(1, "a", None, || {
            Some((FontId::from_index(0).expect("id"), 400.0))
        });
        assert_eq!(
            first.map(|(font, weight)| (font.index(), weight)),
            Some((0, 400.0))
        );
        let key = lookup_key(1, "b", None) | 1;
        let index = (key >> 1) as usize & (SLOTS - 1);
        let mut forged = EMPTY;
        forged.key = key;
        forged.font_key = 1;
        forged.text[0] = b'a';
        forged.lens = 1;
        forged.font = 0;
        forged.weight = 400.0;
        choices.slots[index] = forged;
        let second = choices.get_or_resolve(1, "b", None, || {
            Some((FontId::from_index(1).expect("id"), 700.0))
        });
        assert_eq!(
            second.map(|(font, weight)| (font.index(), weight)),
            Some((1, 700.0))
        );
    }
}
