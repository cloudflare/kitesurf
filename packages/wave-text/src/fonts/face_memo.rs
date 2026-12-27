// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What font lookups found before. Text outside ASCII picks a font for every cluster, and pages
//! repeat the same few families and characters all the time.

use std::hash::Hasher;
use std::sync::{Mutex, MutexGuard, PoisonError};

use rustc_hash::{FxHashMap, FxHasher};
use skrifa::{FontRef, MetadataProvider};

use super::{FontFamilyRef, FontResolveOptions, FontStyle, RegisteredFont};
use crate::ascii_shape::{ASCII_COUNT, ASCII_MAX, ASCII_MIN};

const SLOTS: usize = 512;
const SLOT_MIX: u64 = 0x517c_c1b7_2722_0a95;
const PAGE_BITS: u32 = 8;
const PAGE_WORDS: usize = 1 << (PAGE_BITS - 6);
const RESULT_SLOTS: usize = 32;
const RESOLVED_SLOTS: usize = 512;
const INLINE_FAMILY_BYTES: usize = 24;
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

/// A final (family, query, char) answer, so a repeated lookup skips the face scan and coverage.
#[derive(Clone, Copy, Debug, Default)]
struct ResultSlot {
    family: [u8; INLINE_FAMILY_BYTES],
    family_len: u8,
    query: QueryKey,
    ch: u32,
    face: u32,
    valid: bool,
}

#[derive(Clone, Debug)]
struct FamilyFaces {
    query: FaceQuery,
    family: Box<str>,
    /// Indices of the faces that match the style best, the preferred one first.
    faces: Box<[u32]>,
    /// The winning face for each printable ASCII byte, or NO_FACE.
    ascii: [u32; ASCII_COUNT],
}

/// A final (family list, query, options, char) answer, so a repeated cluster skips resolution.
#[derive(Clone, Copy, Debug, Default)]
struct ResolvedSlot {
    key: u64,
    ch: u32,
    face: u32,
    valid: bool,
}

/// For 256 characters in a row, which ones were looked up and which of those the face has.
#[derive(Clone, Copy, Debug, Default)]
struct CoveragePage {
    known: [u64; PAGE_WORDS],
    covered: [u64; PAGE_WORDS],
}

/// The memo of one registry. A lookup only borrows the registry, which has to stay Sync.
#[derive(Debug, Default)]
pub(super) struct SharedMemo(Mutex<FaceMemo>);

impl SharedMemo {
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
    families: Vec<Option<FamilyFaces>>,
    coverage: FxHashMap<(u32, u32), CoveragePage>,
    results: [ResultSlot; RESULT_SLOTS],
    resolved: Vec<ResolvedSlot>,
}

impl FaceMemo {
    pub(super) fn at_generation(&mut self, generation: u32) -> &mut Self {
        if self.generation != generation {
            self.generation = generation;
            self.families.clear();
            self.coverage.clear();
            self.results = [ResultSlot::default(); RESULT_SLOTS];
            self.resolved.clear();
        }
        self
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
        let key = QueryKey::of(query);
        let ch_key = ch_key(ch);
        let cache_slot = result_slot_for(family, key, ch_key);
        if let Some(slot) = cache_slot {
            let entry = self.results[slot];
            if entry.valid
                && entry.family_len as usize == family.len()
                && entry.family[..family.len()] == family.as_bytes()[..]
                && entry.query == key
                && entry.ch == ch_key
            {
                return (entry.face != NO_FACE).then_some(entry.face);
            }
        }
        let face = self.find_best_face(fonts, family, query, ch, find);
        if let Some(slot) = cache_slot {
            let mut entry = ResultSlot {
                family_len: family.len() as u8,
                query: key,
                ch: ch_key,
                face: face.unwrap_or(NO_FACE),
                valid: true,
                ..ResultSlot::default()
            };
            entry.family[..family.len()].copy_from_slice(family.as_bytes());
            self.results[slot] = entry;
        }
        face
    }

    fn find_best_face(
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
        let is_known = |entry: &Option<FamilyFaces>| {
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
            self.families[first] = Some(FamilyFaces {
                query,
                family: family.into(),
                faces,
                ascii,
            });
            first
        };
        let Self {
            families, coverage, ..
        } = self;
        let entry = families[slot].as_ref()?;
        let ascii = ch
            .and_then(|ch| u8::try_from(ch).ok())
            .filter(|byte| (ASCII_MIN..=ASCII_MAX).contains(byte));
        if let Some(byte) = ascii {
            let face = entry.ascii[usize::from(byte - ASCII_MIN)];
            return (face != NO_FACE).then_some(face);
        }
        entry
            .faces
            .iter()
            .copied()
            .find(|&face| covers(coverage, fonts, face, ch))
    }

    pub(super) fn covers(&mut self, fonts: &[RegisteredFont], face: u32, ch: Option<char>) -> bool {
        covers(&mut self.coverage, fonts, face, ch)
    }

    pub(super) fn resolved_face(&mut self, key: u64, ch: Option<char>) -> Option<Option<u32>> {
        self.ensure_resolved();
        let slot = self.resolved[(key as usize) & (RESOLVED_SLOTS - 1)];
        if slot.valid && slot.key == key && slot.ch == ch_key(ch) {
            Some((slot.face != NO_FACE).then_some(slot.face))
        } else {
            None
        }
    }

    pub(super) fn store_resolved(&mut self, key: u64, ch: Option<char>, face: Option<u32>) {
        self.ensure_resolved();
        let index = (key as usize) & (RESOLVED_SLOTS - 1);
        self.resolved[index] = ResolvedSlot {
            key,
            ch: ch_key(ch),
            face: face.unwrap_or(NO_FACE),
            valid: true,
        };
    }

    fn ensure_resolved(&mut self) {
        if self.resolved.len() != RESOLVED_SLOTS {
            self.resolved
                .resize_with(RESOLVED_SLOTS, ResolvedSlot::default);
        }
    }
}

/// Hash the whole ordered family list, query and options into one resolution cache key.
pub(super) fn resolved_key(
    families: &[FontFamilyRef<'_>],
    query: FaceQuery,
    ch: Option<char>,
    options: FontResolveOptions<'_>,
) -> u64 {
    let key = QueryKey::of(query);
    let mut hasher = FxHasher::default();
    hasher.write_u32(key.weight);
    hasher.write_u32(key.stretch);
    hasher.write_u32(u32::from(key.style));
    hasher.write_u32(key.oblique);
    hasher.write_u32(ch_key(ch));
    hasher.write_u32(u32::try_from(families.len()).unwrap_or(u32::MAX));
    for family in families {
        match family {
            FontFamilyRef::Named(name) => {
                hasher.write_u8(0);
                hasher.write(name.as_bytes());
                hasher.write_u8(0xff);
            }
            FontFamilyRef::Generic(generic) => {
                hasher.write_u8(1);
                hasher.write_u32(*generic as u32);
            }
        }
    }
    hasher.write_u8(match options.emoji_presentation {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    });
    if let Some(language) = options.language {
        hasher.write_u8(1);
        hasher.write(language.as_bytes());
    } else {
        hasher.write_u8(0);
    }
    hasher.finish()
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

fn result_slot_for(family: &str, key: QueryKey, ch: u32) -> Option<usize> {
    if family.len() > INLINE_FAMILY_BYTES {
        return None;
    }
    let mut hasher = FxHasher::default();
    hasher.write(family.as_bytes());
    hasher.write_u32(key.weight);
    hasher.write_u32(key.stretch);
    hasher.write_u32(u32::from(key.style));
    hasher.write_u32(key.oblique);
    hasher.write_u32(ch);
    Some((hasher.finish() as usize) & (RESULT_SLOTS - 1))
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
    let page = coverage.entry((face, code >> PAGE_BITS)).or_default();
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
