// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What font lookups found before. Text outside ASCII picks a font for every cluster, and pages
//! repeat the same few families and characters all the time.

use std::sync::{Mutex, MutexGuard, PoisonError};

use rustc_hash::FxHashMap;
use skrifa::{FontRef, MetadataProvider};

use super::{FontStyle, RegisteredFont};

const MAX_FAMILIES: usize = 64;
const PAGE_BITS: u32 = 8;
const PAGE_WORDS: usize = 1 << (PAGE_BITS - 6);

/// The style that a family is asked for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct FaceQuery {
    pub(super) weight: f32,
    pub(super) style: FontStyle,
    pub(super) stretch: f32,
}

#[derive(Clone, Debug)]
struct FamilyFaces {
    query: FaceQuery,
    family: Box<str>,
    /// Indices of the faces that match the style best, the preferred one first.
    faces: Box<[u32]>,
}

/// For 256 characters in a row, which ones were looked up and which of those the face has.
#[derive(Clone, Copy, Debug, Default)]
struct CoveragePage {
    known: [u64; PAGE_WORDS],
    covered: [u64; PAGE_WORDS],
}

/// The memo of one registry. A lookup only borrows the registry, which has to stay `Sync`.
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
    families: Vec<FamilyFaces>,
    coverage: FxHashMap<(u32, u32), CoveragePage>,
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

    /// The first of the best faces of `family` that has `ch`. `find` lists the best faces.
    pub(super) fn best_face(
        &mut self,
        fonts: &[RegisteredFont],
        family: &str,
        query: FaceQuery,
        ch: Option<char>,
        find: impl FnOnce() -> Box<[u32]>,
    ) -> Option<u32> {
        let known = |entry: &FamilyFaces| entry.query == query && &*entry.family == family;
        let at = self.families.iter().position(known).unwrap_or_else(|| {
            if self.families.len() == MAX_FAMILIES {
                self.families.clear();
            }
            self.families.push(FamilyFaces {
                query,
                family: family.into(),
                faces: find(),
            });
            self.families.len() - 1
        });
        let Self {
            families, coverage, ..
        } = self;
        let mut faces = families.get(at)?.faces.iter().copied();
        faces.find(|&face| covers(coverage, fonts, face, ch))
    }

    pub(super) fn covers(&mut self, fonts: &[RegisteredFont], face: u32, ch: Option<char>) -> bool {
        covers(&mut self.coverage, fonts, face, ch)
    }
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
