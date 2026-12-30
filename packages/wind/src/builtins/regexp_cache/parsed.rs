// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Per-instance cache of parsed RegExp literal IR closures, keyed by the instance seed
//! and bounded by entry count and UTF-16 unit length.

use core::cell::RefCell;
use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::hash::{SeededBuildHasher, SeededHashMap, hash_u16s, seed_if_ready};
use crate::parser::RegExpFlags;

struct ParsedLiteral {
    pattern: Box<[u16]>,
    build: Box<dyn FnOnce() -> Result<regress::Regex, regress::Error>>,
    stale: bool,
}

struct ParsedCache {
    map: Option<SeededHashMap<(u64, u16), ParsedLiteral>>,
    total_units: usize,
}

impl ParsedCache {
    const fn new() -> Self {
        Self {
            map: None,
            total_units: 0,
        }
    }

    fn clear(&mut self) {
        self.map = None;
        self.total_units = 0;
    }
}

crate::platform::wind_local! {
    static PARSED_LITERALS: RefCell<ParsedCache> = const { RefCell::new(ParsedCache::new()) };
}

const INITIAL_SLOTS: usize = 16;
const MAX_ENTRIES: usize = 1024;
const MAX_TOTAL_UNITS: usize = 48 * 1024;
const MAX_SINGLE_UNITS: usize = 2048;

pub(super) fn flag_bit(unit: u16) -> Option<u16> {
    match unit {
        0x64 => Some(RegExpFlags::HAS_INDICES),
        0x67 => Some(RegExpFlags::GLOBAL),
        0x69 => Some(RegExpFlags::IGNORE_CASE),
        0x6D => Some(RegExpFlags::MULTILINE),
        0x73 => Some(RegExpFlags::DOT_ALL),
        0x75 => Some(RegExpFlags::UNICODE),
        0x76 => Some(RegExpFlags::UNICODE_SETS),
        0x79 => Some(RegExpFlags::STICKY),
        _ => None,
    }
}

pub(super) fn parse_flag_units(units: impl IntoIterator<Item = u16>) -> Option<RegExpFlags> {
    let mut bits = 0u16;
    for unit in units {
        let bit = flag_bit(unit)?;
        if bits & bit != 0 {
            return None;
        }
        bits |= bit;
    }
    let both = bits & RegExpFlags::UNICODE != 0 && bits & RegExpFlags::UNICODE_SETS != 0;
    (!both).then_some(RegExpFlags(bits))
}

/// `from_unicode` only sets `leading_loop_ip` for non-sticky patterns that can start
/// with an unbounded character loop, so only those must skip the parsed-IR cache.
pub(super) fn cannot_have_leading_loop(pattern: &str, flags: RegExpFlags) -> bool {
    flags.0 & RegExpFlags::STICKY != 0
        || pattern.starts_with('^')
        || !pattern.bytes().any(|b| matches!(b, b'*' | b'+' | b'{'))
}

#[inline(never)]
pub(super) fn remember(
    units: Vec<u16>,
    flags: RegExpFlags,
    build: Box<dyn FnOnce() -> Result<regress::Regex, regress::Error>>,
) {
    if units.len() > MAX_SINGLE_UNITS {
        return;
    }
    // Build-time preinit has no runtime seed yet, so it leaves the cache empty for the image.
    let Some(seed) = seed_if_ready() else {
        return;
    };
    PARSED_LITERALS.with_borrow_mut(|cache| {
        let map = cache.map.get_or_insert_with(|| {
            SeededHashMap::with_capacity_and_hasher(INITIAL_SLOTS, SeededBuildHasher::default())
        });
        if map.len() >= MAX_ENTRIES
            || cache.total_units.saturating_add(units.len()) > MAX_TOTAL_UNITS
        {
            map.clear();
            cache.total_units = 0;
        }
        let key = (hash_u16s(seed, &units), flags.0);
        let len = units.len();
        let entry = ParsedLiteral {
            pattern: units.into_boxed_slice(),
            build,
            stale: false,
        };
        if let Some(old) = map.insert(key, entry) {
            cache.total_units = cache.total_units.saturating_sub(old.pattern.len());
        }
        cache.total_units = cache.total_units.saturating_add(len);
    });
}

/// Drops literals that survived a previous full collection without compiling, and frees
/// the map table once empty so unused parse trees cannot pin pages across runs.
pub(crate) fn sweep_stale() {
    PARSED_LITERALS.with_borrow_mut(|cache| {
        let Some(map) = cache.map.as_mut() else {
            return;
        };
        map.retain(|_, entry| {
            let keep = !entry.stale;
            entry.stale = true;
            keep
        });
        if map.is_empty() {
            cache.clear();
            return;
        }
        cache.total_units = map.values().map(|entry| entry.pattern.len()).sum();
    });
}

/// Drops uncompiled literal parse trees so tests can isolate their cache state.
#[cfg(test)]
pub(crate) fn clear() {
    PARSED_LITERALS.with_borrow_mut(ParsedCache::clear);
}

pub(super) fn take(
    pattern: &[u16],
    flags: RegExpFlags,
) -> Option<Box<dyn FnOnce() -> Result<regress::Regex, regress::Error>>> {
    let seed = seed_if_ready()?;
    PARSED_LITERALS.with_borrow_mut(|cache| {
        let map = cache.map.as_mut()?;
        let key = (hash_u16s(seed, pattern), flags.0);
        let matches = map
            .get(&key)
            .is_some_and(|entry| entry.pattern.as_ref() == pattern);
        if !matches {
            return None;
        }
        let entry = map.remove(&key)?;
        cache.total_units = cache.total_units.saturating_sub(entry.pattern.len());
        Some(entry.build)
    })
}
