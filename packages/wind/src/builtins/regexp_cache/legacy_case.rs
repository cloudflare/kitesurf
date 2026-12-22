// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Classes under the `i` flag without `u` or `v`. regress folds them as if `u` was set, where the
//! long s and the Kelvin sign equal `s` and `k`, so `/[\W_]/i` matched both of those letters.

use super::hex_value;

fn is(point: Option<&u32>, ascii: u8) -> bool {
    point == Some(&u32::from(ascii))
}

fn hex(digits: &[u32], length: usize) -> Option<(u32, usize)> {
    let digit =
        |value: u32, &point: &u32| Some(value * 16 + hex_value(u16::try_from(point).ok()?)?);
    let value = digits.get(..length)?.iter().try_fold(0, digit)?;
    Some((value, length + 2))
}

/// Reads one member of a class: its character, if it is not a set such as `\w`, and its length.
/// `None` stands for everything outside ASCII and for escapes that nobody writes in a class.
fn member(class: &[u32]) -> Option<(Option<u32>, usize)> {
    let first = *class.first()?;
    let (value, length) = if first != u32::from(b'\\') {
        (first, 1)
    } else {
        match u8::try_from(*class.get(1)?).ok()? {
            b'w' | b'W' | b'd' | b'D' | b's' | b'S' => return Some((None, 2)),
            b'b' => (8, 2),
            b't' => (9, 2),
            b'n' => (10, 2),
            b'v' => (11, 2),
            b'f' => (12, 2),
            b'r' => (13, 2),
            b'x' => hex(&class[2..], 2)?,
            b'u' => hex(&class[2..], 4)?,
            escaped if escaped.is_ascii_punctuation() => (u32::from(escaped), 2),
            _ => return None,
        }
    };
    (value < 0x80).then_some((Some(value), length))
}

/// The other case of every letter in a class, as ranges. They go in front of the members, where
/// they cannot form a range with a `-` that stands at either end.
fn other_cases(mut class: &[u32]) -> Option<Vec<u32>> {
    let mut out = Vec::new();
    while !class.is_empty() {
        let (first, length) = member(class)?;
        class = &class[length..];
        let mut last = first;
        if first.is_some() && is(class.first(), b'-') && class.len() > 1 {
            let (end, length) = member(&class[1..])?;
            // `[a-\w]` has no range. Its members are read one by one, the `-` included.
            if end.is_some() {
                last = end;
                class = &class[1 + length..];
            }
        }
        let (Some(first), Some(last)) = (first, last) else {
            continue;
        };
        for letters in [b'a'..=b'z', b'A'..=b'Z'] {
            let from = first.max(u32::from(*letters.start()));
            let to = last.min(u32::from(*letters.end()));
            if from <= to {
                out.extend([from ^ 0x20, u32::from(b'-'), to ^ 0x20]);
            }
        }
    }
    Some(out)
}

fn class_length(class: &[u32]) -> Option<usize> {
    let mut index = 0;
    while !is(class.get(index), b']') {
        index += 1 + usize::from(is(class.get(index), b'\\'));
        class.get(index)?;
    }
    Some(index)
}

/// Turns the flag off for ASCII classes and writes both cases of their letters instead. Nothing
/// outside ASCII equals an ASCII letter here, so such a class then has all of its members.
pub(super) fn spell_out_classes(mut pattern: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(pattern.len());
    let caseless = |out: &mut Vec<u32>, class: [&[u32]; 3]| {
        out.extend("(?-i:".bytes().map(u32::from));
        class.iter().for_each(|part| out.extend_from_slice(part));
        out.push(u32::from(b')'));
    };
    while let Some(&next) = pattern.first() {
        let mut length = 1;
        if next == u32::from(b'\\') {
            length = pattern.len().min(2);
            if is(pattern.get(1), b'w') || is(pattern.get(1), b'W') {
                caseless(&mut out, [&pattern[..2], &[], &[]]);
                pattern = &pattern[2..];
                continue;
            }
        }
        if next == u32::from(b'[') {
            let open = 1 + usize::from(is(pattern.get(1), b'^'));
            let inside = class_length(&pattern[open..]).unwrap_or(pattern.len() - open);
            length = pattern.len().min(open + inside + 1);
            if let Some(cases) = other_cases(&pattern[open..open + inside]) {
                caseless(&mut out, [&pattern[..open], &cases, &pattern[open..length]]);
                pattern = &pattern[length..];
                continue;
            }
        }
        out.extend_from_slice(&pattern[..length]);
        pattern = &pattern[length..];
    }
    out
}
