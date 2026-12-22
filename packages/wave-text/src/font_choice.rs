// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Which font each short piece of text got, kept across layout passes.

use crate::fonts::{FontId, FontRegistry};

const SLOTS: usize = 256;
const NO_FONT: u32 = u32::MAX;

#[derive(Clone, Copy, Debug)]
struct Slot {
    key: u64,
    font: u32,
    weight: f32,
}

const EMPTY: Slot = Slot {
    key: 0,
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
        if self.slots.is_empty() {
            self.slots.resize(SLOTS, EMPTY);
        }
        // Zero marks an empty slot.
        let key = lookup_key(font_key, text, language) | 1;
        let slot = &mut self.slots[(key >> 1) as usize & (SLOTS - 1)];
        if slot.key != key {
            let found = resolve();
            let (font, weight) =
                found.map_or((NO_FONT, 0.0), |(font, weight)| (font.index(), weight));
            *slot = Slot { key, font, weight };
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
