// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runtime-loaded line-break dictionaries for Thai, Lao, Khmer and Burmese.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::OnceLock;

use icu_collections::codepointinvlist::CodePointInversionList;
use icu_provider::prelude::*;
use icu_segmenter::provider::{
    Baked, DictionaryBreakData, SegmenterBreakGraphemeClusterV1, SegmenterBreakLineV1,
    SegmenterDictionaryExtendedV2,
};
use icu_segmenter::options::LineBreakOptions;
use icu_segmenter::{LineSegmenter, LineSegmenterBorrowed};
use zerotrie::ZeroTrieSimpleAscii;
use zerovec::ZeroVec;

const SCRIPT_ALPHABETS: [(&str, &[u32], &str); 4] = [
    (
        "Mymr",
        &[0x1000, 0x1050, 0x1093, 0x1094, 0x200C, 0x200D],
        "burmesedict",
    ),
    ("Khmr", &[0x1780, 0x17DE, 0x200C, 0x200E], "khmerdict"),
    ("Laoo", &[0x0E81, 0x0EDE], "laodict"),
    ("Thai", &[0x0E01, 0x0E4D], "thaidict"),
];

static DICTIONARIES: [OnceLock<DictionaryBreakData<'static>>; 4] = [const { OnceLock::new() }; 4];
static EPOCH: AtomicU32 = AtomicU32::new(0);

/// Number of dictionary generations registered so far; segmenter caches key on it.
pub fn dictionary_epoch() -> u32 {
    EPOCH.load(Ordering::Relaxed)
}

/// Store the raw trie for `script` once. True only for a new registration of a known script.
pub fn register_line_dictionary(script: &str, trie: Vec<u8>) -> bool {
    let Some(index) = SCRIPT_ALPHABETS
        .iter()
        .position(|(tag, _, _)| *tag == script)
    else {
        return false;
    };
    register_slot(
        &DICTIONARIES[index],
        SCRIPT_ALPHABETS[index].1,
        trie,
        &EPOCH,
    )
}

fn register_slot(
    slot: &OnceLock<DictionaryBreakData<'static>>,
    alphabet: &[u32],
    trie: Vec<u8>,
    epoch: &AtomicU32,
) -> bool {
    if trie.is_empty() || slot.get().is_some() {
        return false;
    }
    let Some(alphabet) = CodePointInversionList::try_from_u32_inversion_list_slice(alphabet).ok()
    else {
        return false;
    };
    let data = DictionaryBreakData::ZeroTrie {
        alphabet,
        trie: ZeroTrieSimpleAscii::from_store(ZeroVec::from(trie)),
    };
    if slot.set(data).is_err() {
        return false;
    }
    epoch.fetch_add(1, Ordering::Relaxed);
    true
}

fn script_index_for_attributes(attributes: &str) -> Option<usize> {
    SCRIPT_ALPHABETS
        .iter()
        .position(|(_, _, dict)| *dict == attributes)
}

/// A segmenter with the dictionaries registered so far. It lives as long as the module.
pub(crate) fn line_segmenter(options: LineBreakOptions<'_>) -> LineSegmenterBorrowed<'static> {
    match LineSegmenter::try_new_dictionary_unstable(&LineDictionaryProvider::new(), options) {
        Ok(segmenter) => Box::leak(Box::new(segmenter)).as_borrowed(),
        Err(_) => LineSegmenter::new_for_non_complex_scripts(options),
    }
}

/// Provider that serves registered dictionaries and delegates other markers to `Baked`.
struct LineDictionaryProvider {
    /// Whether a script without a registered dictionary uses the built-in one. Never in Wasm.
    #[cfg(not(target_arch = "wasm32"))]
    fallback: bool,
}

impl LineDictionaryProvider {
    const fn new() -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            fallback: true,
        }
    }
}

impl DataProvider<SegmenterBreakLineV1> for LineDictionaryProvider {
    fn load(&self, req: DataRequest) -> Result<DataResponse<SegmenterBreakLineV1>, DataError> {
        <Baked as DataProvider<SegmenterBreakLineV1>>::load(&Baked, req)
    }
}

impl DataProvider<SegmenterBreakGraphemeClusterV1> for LineDictionaryProvider {
    fn load(
        &self,
        req: DataRequest,
    ) -> Result<DataResponse<SegmenterBreakGraphemeClusterV1>, DataError> {
        <Baked as DataProvider<SegmenterBreakGraphemeClusterV1>>::load(&Baked, req)
    }
}

impl DataProvider<SegmenterDictionaryExtendedV2> for LineDictionaryProvider {
    fn load(
        &self,
        req: DataRequest,
    ) -> Result<DataResponse<SegmenterDictionaryExtendedV2>, DataError> {
        let attributes = req.id.marker_attributes.as_str();
        let registered =
            script_index_for_attributes(attributes).and_then(|index| DICTIONARIES[index].get());
        if let Some(data) = registered {
            return Ok(DataResponse {
                metadata: Default::default(),
                payload: DataPayload::from_static_ref(data),
            });
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.fallback {
            return <Baked as DataProvider<SegmenterDictionaryExtendedV2>>::load(&Baked, req);
        }
        Err(DataErrorKind::IdentifierNotFound.with_req(SegmenterDictionaryExtendedV2::INFO, req))
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod registration_tests {
    use super::*;

    #[test]
    fn duplicate_registration_keeps_epoch() {
        let slot = OnceLock::new();
        let epoch = AtomicU32::new(0);
        assert!(register_slot(
            &slot,
            SCRIPT_ALPHABETS[3].1,
            vec![1, 2, 3],
            &epoch
        ));
        assert_eq!(epoch.load(Ordering::Relaxed), 1);
        assert!(!register_slot(
            &slot,
            SCRIPT_ALPHABETS[3].1,
            vec![4, 5, 6],
            &epoch
        ));
        assert_eq!(epoch.load(Ordering::Relaxed), 1);
    }
}
