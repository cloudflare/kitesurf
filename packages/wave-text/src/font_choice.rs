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
    /// The text bytes packed little-endian, so equal keys mean equal strings.
    text: (u64, u64, u64),
    lang: (u64, u64),
    /// Text length in bits 0..8, language length in bits 8..16.
    lens: u16,
    font: u32,
    weight: f32,
}

const EMPTY: Slot = Slot {
    key: 0,
    font_key: 0,
    text: (0, 0, 0),
    lang: (0, 0),
    lens: 0,
    font: NO_FONT,
    weight: 0.0,
};

/// Pack up to `N` 8-byte words little-endian, with no string compare on a hit.
fn pack_words<const N: usize>(bytes: &[u8]) -> [u64; N] {
    let mut words = [0u64; N];
    let (chunks, remainder) = bytes.as_chunks::<8>();
    for (word, chunk) in words.iter_mut().zip(chunks) {
        *word = u64::from_le_bytes(*chunk);
    }
    if !remainder.is_empty() {
        let mut tail = [0u8; 8];
        tail[..remainder.len()].copy_from_slice(remainder);
        words[chunks.len()] = u64::from_le_bytes(tail);
    }
    words
}

/// Pack up to 24 bytes little-endian, with no string compare on a hit.
fn pack_text(bytes: &[u8]) -> (u64, u64, u64) {
    let words = pack_words::<3>(bytes);
    (words[0], words[1], words[2])
}

/// Pack up to 16 bytes little-endian, with no string compare on a hit.
fn pack_lang(bytes: &[u8]) -> (u64, u64) {
    let words = pack_words::<2>(bytes);
    (words[0], words[1])
}

/// Direct-mapped cache of font lookups, valid for one state of the registry.
#[derive(Clone, Debug, Default)]
pub struct FontChoices {
    generation: u32,
    fonts: usize,
    /// Empty until the first lookup, then `SLOTS` long.
    slots: Vec<Slot>,
    /// Index of the slot that answered last, so a repeated piece skips the hash and the probe.
    last: Option<usize>,
}

impl FontChoices {
    /// Drop every choice when `fonts` changed since the last call.
    #[inline]
    pub fn sync(&mut self, fonts: &FontRegistry) {
        if self.generation != fonts.generation() || self.fonts != fonts.len() {
            self.generation = fonts.generation();
            self.fonts = fonts.len();
            self.slots.clear();
            self.last = None;
        }
    }

    /// Whether `slot` holds the answer for this key and text.
    #[inline]
    fn matches(
        slot: &Slot,
        font_key: u64,
        text: (u64, u64, u64),
        lang: (u64, u64),
        lens: u16,
    ) -> bool {
        slot.font_key == font_key && slot.lens == lens && slot.text == text && slot.lang == lang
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
        let lens = text.len() as u16 | ((lang.len() as u16) << 8);
        let text_key = pack_text(text.as_bytes());
        let lang_key = pack_lang(lang.as_bytes());
        if let Some(last) = self.last {
            let slot = &self.slots[last];
            if Self::matches(slot, font_key, text_key, lang_key, lens) {
                return FontId::from_index(slot.font).map(|font| (font, slot.weight));
            }
        }
        if self.slots.is_empty() {
            self.slots.resize(SLOTS, EMPTY);
        }
        // Zero marks an empty slot.
        let key = lookup_key(font_key, text, language) | 1;
        let index = (key >> 1) as usize & (SLOTS - 1);
        let slot = &self.slots[index];
        if slot.key != key || !Self::matches(slot, font_key, text_key, lang_key, lens) {
            let found = resolve();
            let (font, weight) =
                found.map_or((NO_FONT, 0.0), |(font, weight)| (font.index(), weight));
            let entry = Slot {
                key,
                font_key,
                text: text_key,
                lang: lang_key,
                lens,
                font,
                weight,
            };
            self.slots[index] = entry;
            self.last = Some(index);
            return found;
        }
        self.last = Some(index);
        let slot = &self.slots[index];
        FontId::from_index(slot.font).map(|font| (font, slot.weight))
    }
}

/// 64-bit FNV-1a over the text and language, starting from `font_key`. The usual hasher keeps
/// only 32 bits on wasm32, too few for a key that is not compared with its source.
fn lookup_key(font_key: u64, text: &str, language: Option<&str>) -> u64 {
    let text = text.as_bytes();
    let language = match language {
        Some(tag) if tag.len() <= crate::fonts::LANGUAGE_TAG_BUF_BYTES => tag.as_bytes(),
        _ => &[][..],
    };
    // A one-byte text is its own id, which is what most pieces are.
    if let ([byte], []) = (text, language) {
        return (font_key ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    // No UTF-8 string contains 0xff, so it separates the two.
    let mut hash = hash_words(font_key, text);
    hash = (hash ^ 0xff).wrapping_mul(0x0000_0100_0000_01b3);
    hash_words(hash, language)
}

/// Continue a 64-bit FNV-1a hash with whole 8-byte words.
fn hash_words(mut hash: u64, bytes: &[u8]) -> u64 {
    let (chunks, remainder) = bytes.as_chunks::<8>();
    for chunk in chunks {
        hash = (hash ^ u64::from_le_bytes(*chunk)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    if !remainder.is_empty() {
        let mut tail = [0u8; 8];
        tail[..remainder.len()].copy_from_slice(remainder);
        hash = (hash ^ u64::from_le_bytes(tail)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Continue a 64-bit FNV-1a hash with `bytes`.
#[inline]
pub fn fnv1a(hash: u64, bytes: impl Iterator<Item = u8>) -> u64 {
    bytes.fold(hash, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests;
