// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Property names as Rust text. A JavaScript name can have a surrogate without its partner, and no
//! `str` can hold one, so a character for private use stands in for it. If a name really has such a
//! character, its two halves are written that way as well, so different names never look the same.

use alloc::borrow::Cow;
use alloc::string::String;
use alloc::vec::Vec;

use crate::parser::{SURROGATE_PLACEHOLDER_BASE, parser_units, surrogate_placeholder_unit};

fn stand_in(surrogate: u16) -> char {
    let code = SURROGATE_PLACEHOLDER_BASE + u32::from(surrogate & 0x7FF);
    char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER)
}

/// Whether some characters of a name stand for surrogates. All others are what they seem.
#[inline]
pub fn has_stand_in(name: &str) -> bool {
    const FIRST_BYTE: u8 = 0xF4;
    name.as_bytes().contains(&FIRST_BYTE)
        && name
            .chars()
            .any(|ch| surrogate_placeholder_unit(ch).is_some())
}

/// The name with these code units.
pub fn from_units(units: &[u16]) -> String {
    let mut name = String::with_capacity(units.len());
    for part in char::decode_utf16(units.iter().copied()) {
        match part {
            Ok(ch) if surrogate_placeholder_unit(ch).is_none() => name.push(ch),
            Ok(ch) => name.extend(ch.encode_utf16(&mut [0; 2]).iter().copied().map(stand_in)),
            Err(error) => name.push(stand_in(error.unpaired_surrogate())),
        }
    }
    name
}

/// The code units of a name.
pub fn to_units(name: &str) -> Vec<u16> {
    parser_units(name)
}

/// The name that has ordinary Rust text for its characters.
pub(crate) fn from_text(text: &str) -> Cow<'_, str> {
    if has_stand_in(text) {
        return Cow::Owned(from_units(&text.encode_utf16().collect::<Vec<_>>()));
    }
    Cow::Borrowed(text)
}

#[cfg(test)]
#[path = "names_tests.rs"]
mod tests;
