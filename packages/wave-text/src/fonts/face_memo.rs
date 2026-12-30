// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What font lookups found before. Text outside ASCII picks a font for every cluster, and pages
//! repeat the same few families and characters all the time.

use std::sync::{Mutex, MutexGuard, PoisonError};

use rustc_hash::FxHashMap;
use skrifa::{FontRef, MetadataProvider};

use super::{FontStyle, RegisteredFont};
use crate::ascii_shape::{ASCII_COUNT, ASCII_MAX, ASCII_MIN};

const SLOTS: usize = 512;
const SLOT_MIX: u64 = 0x517c_c1b7_2722_0a95;
const PAGE_BITS: u32 = 8;
const PAGE_WORDS: usize = 1 << (PAGE_BITS - 6);
const MAX_COVERAGE_PAGES: usize = 4096;
const NO_FACE: u32 = u32::MAX;

/// The style that a family is asked for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct FaceQuery {
    pub(super) weight: f32,
    pub(super) style: FontStyle,
    pub(super) stretch: f32,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct QueryKey {
    weight: u32,
    stretch: u32,
    style: u8,
    oblique: u32,
}

impl QueryKey {
    fn of(query: FaceQuery) -> Self {
        let (style, oblique) = match query.style {
            FontStyle::Normal => (0, 0),
            FontStyle::Italic => (1, 0),
            FontStyle::Oblique(angle) => (2, angle.to_bits()),
        };
        Self {
            weight: query.weight.to_bits(),
            stretch: query.stretch.to_bits(),
            style,
            oblique,
        }
    }
}

fn ch_key(ch: Option<char>) -> u32 {
    ch.map_or(0, |ch| ch as u32 + 1)
}

#[derive(Clone, Debug)]
struct FamilyFaces {
    query: FaceQuery,
    family: Box<str>,
    /// Indices of the faces that match the style best, the preferred one first.
    faces: Box<[u32]>,
    /// The winning face for each printable ASCII byte, or NO_FACE.
    ascii: [u32; ASCII_COUNT],
    /// The face that covers each character looked up for this family and query.
    chars: FxHashMap<u32, u32>,
}

/// For 256 characters in a row, which ones were looked up and which of those the face has.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct CoveragePage {
    known: [u64; PAGE_WORDS],
    covered: [u64; PAGE_WORDS],
}

/// The memo of one registry. A lookup only borrows the registry, which has to stay Sync.
#[derive(Debug, Default)]
pub(super) struct SharedMemo(Mutex<FaceMemo>);

impl SharedMemo {
    #[inline]
    pub(super) fn lock(&self) -> MutexGuard<'_, FaceMemo> {
        // A panic leaves nothing half done here that a later lookup could not use.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Clone for SharedMemo {
    fn clone(&self) -> Self {
        Self::default()
    }
}

/// Holds for one generation of the registry.
#[derive(Clone, Debug, Default)]
pub(super) struct FaceMemo {
    generation: u32,
    families: Vec<Option<Box<FamilyFaces>>>,
    pub(super) coverage: FxHashMap<(u32, u32), CoveragePage>,
}

impl FaceMemo {
    pub(super) fn at_generation(&mut self, generation: u32) -> &mut Self {
        if self.generation != generation {
            self.generation = generation;
            self.families.clear();
            self.coverage.clear();
        }
        self
    }

    #[cfg(test)]
    pub(super) fn cached_chars(&self) -> usize {
        self.families
            .iter()
            .flatten()
            .map(|entry| entry.chars.len())
            .sum()
    }

    /// The first of the best faces of family that has ch. find lists the best faces.
    pub(super) fn best_face(
        &mut self,
        fonts: &[RegisteredFont],
        family: &str,
        query: FaceQuery,
        ch: Option<char>,
        find: impl FnOnce() -> Box<[u32]>,
    ) -> Option<u32> {
        if self.families.is_empty() {
            self.families.resize_with(SLOTS, || None);
        }
        let first = slot_for(family, query);
        let second = first ^ 1;
        let is_known = |entry: &Option<Box<FamilyFaces>>| {
            let entry = entry.as_ref();
            entry.is_some_and(|entry| entry.query == query && &*entry.family == family)
        };
        let slot = if is_known(&self.families[first]) {
            first
        } else if is_known(&self.families[second]) {
            second
        } else {
            // The newest entry of a pair goes first, so two busy families keep one slot each.
            self.families.swap(first, second);
            let faces = find();
            let ascii = ascii_winners(fonts, &mut self.coverage, &faces);
            self.families[first] = Some(Box::new(FamilyFaces {
                query,
                family: family.into(),
                faces,
                ascii,
                chars: FxHashMap::default(),
            }));
            first
        };
        let Self {
            families, coverage, ..
        } = self;
        let entry = families[slot].as_mut()?;
        let ascii = ch
            .and_then(|ch| u8::try_from(ch).ok())
            .filter(|byte| (ASCII_MIN..=ASCII_MAX).contains(byte));
        if let Some(byte) = ascii {
            let face = entry.ascii[usize::from(byte - ASCII_MIN)];
            return (face != NO_FACE).then_some(face);
        }
        let key = ch_key(ch);
        if let Some(&face) = entry.chars.get(&key) {
            return (face != NO_FACE).then_some(face);
        }
        let face = entry
            .faces
            .iter()
            .copied()
            .find(|&face| covers(coverage, fonts, face, ch));
        entry.chars.insert(key, face.unwrap_or(NO_FACE));
        face
    }

    pub(super) fn covers(&mut self, fonts: &[RegisteredFont], face: u32, ch: Option<char>) -> bool {
        covers(&mut self.coverage, fonts, face, ch)
    }
}

fn ascii_winners(
    fonts: &[RegisteredFont],
    coverage: &mut FxHashMap<(u32, u32), CoveragePage>,
    faces: &[u32],
) -> [u32; ASCII_COUNT] {
    let mut winners = [NO_FACE; ASCII_COUNT];
    for byte in ASCII_MIN..=ASCII_MAX {
        let ch = char::from(byte);
        if let Some(&face) = faces
            .iter()
            .find(|&&face| covers(coverage, fonts, face, Some(ch)))
        {
            winners[usize::from(byte - ASCII_MIN)] = face;
        }
    }
    winners
}

/// The family address is only a hash hint; a hit still compares the bytes.
fn slot_for(family: &str, query: FaceQuery) -> usize {
    let key = QueryKey::of(query);
    let address = family.as_ptr() as usize as u64;
    let mut hash = address ^ (family.len() as u64).rotate_left(32);
    hash = (hash ^ u64::from(key.weight)).wrapping_mul(SLOT_MIX);
    hash = (hash ^ u64::from(key.stretch)).wrapping_mul(SLOT_MIX);
    let style = u64::from(key.style) ^ (u64::from(key.oblique) << 8);
    hash = (hash ^ style).wrapping_mul(SLOT_MIX);
    (hash >> 32) as usize & (SLOTS - 1)
}

fn covers(
    coverage: &mut FxHashMap<(u32, u32), CoveragePage>,
    fonts: &[RegisteredFont],
    face: u32,
    ch: Option<char>,
) -> bool {
    let Some(font) = fonts.get(face as usize) else {
        return false;
    };
    let Some(ch) = ch else { return true };
    if !font.active || !font.accepts(ch) {
        return false;
    }
    let code = ch as u32;
    if code < 128 {
        return font.covers_ascii(code);
    }
    let key = (face, code >> PAGE_BITS);
    if coverage.len() >= MAX_COVERAGE_PAGES && !coverage.contains_key(&key) {
        return FontRef::from_index(font.blob.data(), font.face_index)
            .is_ok_and(|font| font.charmap().map(ch).is_some());
    }
    let page = coverage.entry(key).or_default();
    let word = (code >> 6) as usize % PAGE_WORDS;
    let bit = 1u64 << (code & 63);
    if page.known[word] & bit == 0 {
        page.known[word] |= bit;
        let has_glyph = FontRef::from_index(font.blob.data(), font.face_index)
            .is_ok_and(|font| font.charmap().map(ch).is_some());
        if has_glyph {
            page.covered[word] |= bit;
        }
    }
    page.covered[word] & bit != 0
}
