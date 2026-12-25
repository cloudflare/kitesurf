// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::cell::RefCell;

use rustc_hash::FxHashMap;

use crate::parser::RegExpFlags;

struct ParsedLiteral {
    pattern: Box<[u16]>,
    build: Box<dyn FnOnce() -> regress::Regex>,
    stale: bool,
}

#[derive(Default)]
struct ParsedCache {
    map: FxHashMap<(u64, u16), ParsedLiteral>,
    total_units: usize,
}

thread_local! {
    static PARSED_LITERALS: RefCell<ParsedCache> = RefCell::new(ParsedCache::default());
}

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

fn hash_units(units: &[u16]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &unit in units {
        hash ^= u64::from(unit);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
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
    build: Box<dyn FnOnce() -> regress::Regex>,
) {
    if units.len() > MAX_SINGLE_UNITS {
        return;
    }
    PARSED_LITERALS.with_borrow_mut(|cache| {
        if cache.map.len() >= MAX_ENTRIES || cache.total_units + units.len() > MAX_TOTAL_UNITS {
            cache.map.clear();
            cache.total_units = 0;
        }
        let key = (hash_units(&units), flags.0);
        let len = units.len();
        let entry = ParsedLiteral {
            pattern: units.into_boxed_slice(),
            build,
            stale: false,
        };
        if let Some(old) = cache.map.insert(key, entry) {
            cache.total_units = cache.total_units.saturating_sub(old.pattern.len());
        }
        cache.total_units += len;
    });
}

pub(super) fn memory_bytes() -> usize {
    PARSED_LITERALS.with_borrow(|cache| {
        crate::vm::memory::table(
            cache.map.capacity(),
            size_of::<((u64, u16), ParsedLiteral)>(),
        ) + cache
            .map
            .values()
            .map(|entry| size_of_val(&*entry.pattern))
            .sum::<usize>()
    })
}

/// Drops literals that survived a previous full collection without compiling, and frees
/// the map table once empty so unused parse trees cannot pin pages across runs.
pub(crate) fn sweep_stale() {
    PARSED_LITERALS.with_borrow_mut(|cache| {
        if cache.map.is_empty() {
            return;
        }
        cache.map.retain(|_, entry| {
            let keep = !entry.stale;
            entry.stale = true;
            keep
        });
        if cache.map.is_empty() {
            *cache = ParsedCache::default();
        } else {
            cache.total_units = cache.map.values().map(|entry| entry.pattern.len()).sum();
        }
    });
}

/// Drops uncompiled literal parse trees so tests can isolate their cache state
/// without waiting for the stale sweep to release them.
#[cfg(test)]
pub(crate) fn clear() {
    PARSED_LITERALS.with_borrow_mut(|cache| *cache = ParsedCache::default());
}

pub(super) fn take(
    pattern: &[u16],
    flags: RegExpFlags,
) -> Option<Box<dyn FnOnce() -> regress::Regex>> {
    let key = (hash_units(pattern), flags.0);
    PARSED_LITERALS.with_borrow_mut(|cache| {
        let matches = cache
            .map
            .get(&key)
            .is_some_and(|entry| entry.pattern.as_ref() == pattern);
        if !matches {
            return None;
        }
        let entry = cache.map.remove(&key)?;
        cache.total_units = cache.total_units.saturating_sub(entry.pattern.len());
        Some(entry.build)
    })
}
