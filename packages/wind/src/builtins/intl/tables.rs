// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Tables that are one sorted text. That is the smallest form they can have in the Wasm file,
//! and a binary search reads only a few entries of it.

use core::cmp::Ordering;
#[cfg(test)]
use alloc::format;

/// Finds the value of `key` among entries such as `key=value`, which are separated by spaces and
/// must be sorted by key. An entry without a separator has an empty value.
pub(super) fn find(table: &'static str, separator: char, key: &str) -> Option<&'static str> {
    let bytes = table.as_bytes();
    let (mut low, mut high) = (0, bytes.len());
    while low < high {
        let middle = low + (high - low) / 2;
        let before = bytes[low..middle].iter().rposition(|&byte| byte == b' ');
        let after = bytes[middle..high].iter().position(|&byte| byte == b' ');
        let start = before.map_or(low, |at| low + at + 1);
        let end = after.map_or(high, |at| middle + at);
        let entry = &table[start..end];
        let (name, value) = entry.split_once(separator).unwrap_or((entry, ""));
        match name.cmp(key) {
            Ordering::Equal => return Some(value),
            Ordering::Less => low = end + 1,
            Ordering::Greater => high = start.saturating_sub(1),
        }
    }
    None
}

/// Whether a sorted list of words, separated by spaces, has `word`.
/// An entry has no spaces, so with one as the separator it is all key.
pub(super) fn lists(table: &'static str, word: &str) -> bool {
    find(table, ' ', word).is_some()
}

/// Looks up every entry of a table. One that is out of place would be found only sometimes,
/// depending on where the search happens to look.
#[cfg(test)]
pub(super) fn assert_searchable(table: &'static str, separator: char) {
    let pair = |entry: &'static str| entry.split_once(separator).unwrap_or((entry, ""));
    for (name, value) in table.split(' ').map(pair) {
        assert_eq!(find(table, separator, name), Some(value), "{name}");
        for other in [&name[1..], &name[..name.len() - 1], &format!("{name}~")] {
            let expected = table.split(' ').map(pair).find(|pair| pair.0 == other);
            assert_eq!(
                find(table, separator, other),
                expected.map(|pair| pair.1),
                "{other}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        CALENDARS, COLLATIONS, CURRENCIES, LANGUAGE_ALIASES, NUMBERING_SYSTEMS, REGION_ALIASES,
        TIME_ZONES, UNITS,
    };
    use super::{assert_searchable, find, lists};

    #[test]
    fn every_entry_of_every_table_is_found() {
        assert_searchable(LANGUAGE_ALIASES, '=');
        assert_searchable(REGION_ALIASES, '=');
        let lists = [CALENDARS, COLLATIONS, CURRENCIES, NUMBERING_SYSTEMS];
        for list in lists.into_iter().chain([TIME_ZONES, UNITS]) {
            assert_searchable(list, ' ');
        }
    }

    #[test]
    fn only_whole_words_are_found() {
        assert!(lists("a", "a"));
        assert!(lists("a bc d", "bc"));
        for word in ["", " ", "b", "c", "bc d", "a bc", "e", "0"] {
            assert!(!lists("a bc d", word), "{word:?}");
        }
        assert_eq!(find("a=1 b=2", '=', "a=1"), None);
        assert_eq!(find("", '=', "a"), None);
    }
}
