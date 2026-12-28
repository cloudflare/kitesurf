// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Where justified text can grow: after spaces, and on both sides of wide characters.

/// Stands for a box among the characters around it.
pub(super) const OBJECT: char = '\u{FFFC}';

/// Ideographs, kana, fullwidth forms, and the symbols and emoji that are set like them.
const WIDE: [(u32, u32); 135] = [
    (0x2C7, 0x2C7),
    (0x2CA, 0x2CB),
    (0x2D9, 0x2D9),
    (0x2020, 0x2021),
    (0x2030, 0x2030),
    (0x203B, 0x203C),
    (0x2042, 0x2042),
    (0x2047, 0x2049),
    (0x2051, 0x2051),
    (0x2100, 0x2100),
    (0x2103, 0x2103),
    (0x2105, 0x2105),
    (0x2109, 0x210A),
    (0x2113, 0x2113),
    (0x2116, 0x2116),
    (0x2121, 0x2121),
    (0x212B, 0x212B),
    (0x213B, 0x213B),
    (0x2150, 0x2152),
    (0x2156, 0x215A),
    (0x2160, 0x216B),
    (0x2170, 0x217B),
    (0x217F, 0x217F),
    (0x2189, 0x2189),
    (0x2194, 0x2195),
    (0x2307, 0x2307),
    (0x2312, 0x2312),
    (0x231A, 0x231B),
    (0x23BE, 0x23CC),
    (0x23CE, 0x23CE),
    (0x23E9, 0x23EC),
    (0x23F0, 0x23F0),
    (0x23F3, 0x23F3),
    (0x2423, 0x2423),
    (0x2460, 0x2492),
    (0x249C, 0x24FF),
    (0x25A0, 0x25A2),
    (0x25AA, 0x25AB),
    (0x25B1, 0x25B3),
    (0x25B6, 0x25B7),
    (0x25BC, 0x25BD),
    (0x25C0, 0x25C1),
    (0x25C6, 0x25C7),
    (0x25C9, 0x25C9),
    (0x25CB, 0x25CC),
    (0x25CE, 0x25D3),
    (0x25E2, 0x25E6),
    (0x25EF, 0x25EF),
    (0x25FD, 0x25FE),
    (0x2600, 0x2603),
    (0x2605, 0x2606),
    (0x260E, 0x260E),
    (0x2614, 0x2617),
    (0x261D, 0x261D),
    (0x2620, 0x2620),
    (0x2640, 0x2640),
    (0x2642, 0x2642),
    (0x2648, 0x2653),
    (0x2660, 0x266F),
    (0x2672, 0x267D),
    (0x267F, 0x267F),
    (0x2693, 0x2693),
    (0x2695, 0x2696),
    (0x26A0, 0x26A1),
    (0x26A7, 0x26A7),
    (0x26AA, 0x26AB),
    (0x26BD, 0x26BE),
    (0x26C4, 0x26C5),
    (0x26CE, 0x26CE),
    (0x26D3, 0x26D4),
    (0x26EA, 0x26EA),
    (0x26F2, 0x26F3),
    (0x26F5, 0x26F5),
    (0x26F9, 0x26FA),
    (0x26FD, 0x26FD),
    (0x2705, 0x2705),
    (0x2708, 0x2708),
    (0x270A, 0x270D),
    (0x2713, 0x2713),
    (0x271A, 0x271A),
    (0x2728, 0x2728),
    (0x273F, 0x2740),
    (0x2744, 0x2744),
    (0x274C, 0x274C),
    (0x274E, 0x274E),
    (0x2753, 0x2757),
    (0x2763, 0x2764),
    (0x2776, 0x277F),
    (0x2795, 0x2797),
    (0x27A1, 0x27A1),
    (0x27B0, 0x27B0),
    (0x27BF, 0x27BF),
    (0x2B1A, 0x2B1C),
    (0x2B50, 0x2B50),
    (0x2B55, 0x2B55),
    (0x2E80, 0x2FDF),
    (0x2FF0, 0x3029),
    (0x3031, 0x3098),
    (0x309B, 0x312F),
    (0x3190, 0x31EF),
    (0x3200, 0x9FFF),
    (0xF860, 0xF862),
    (0xF900, 0xFAFF),
    (0xFE10, 0xFE12),
    (0xFE19, 0xFE19),
    (0xFE30, 0xFE6F),
    (0xFF00, 0xFF0C),
    (0xFF0E, 0xFF1A),
    (0xFF1D, 0xFF1D),
    (0xFF1F, 0xFF9F),
    (0xFFA1, 0xFFEF),
    (0x16FE0, 0x18AFF),
    (0x1B000, 0x1B12F),
    (0x1B170, 0x1B2FF),
    (0x1F004, 0x1F004),
    (0x1F0CF, 0x1F0CF),
    (0x1F100, 0x1F100),
    (0x1F110, 0x1F129),
    (0x1F130, 0x1F149),
    (0x1F150, 0x1F169),
    (0x1F170, 0x1F189),
    (0x1F18E, 0x1F18E),
    (0x1F191, 0x1F19A),
    (0x1F1E6, 0x1F3FA),
    (0x1F400, 0x1F6FF),
    (0x1F7E0, 0x1F7EB),
    (0x1F7F0, 0x1F7F0),
    (0x1F900, 0x1F9FF),
    (0x1FA70, 0x1FA7C),
    (0x1FA80, 0x1FA8A),
    (0x1FA8E, 0x1FAC6),
    (0x1FAC8, 0x1FADC),
    (0x1FADF, 0x1FAEA),
    (0x1FAEF, 0x1FAF8),
    (0x20000, 0x2FFFF),
];

/// Which of two neighbours the space between them belongs to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Side {
    After,
    Before,
}

fn is_wide(ch: char) -> bool {
    let code = u32::from(ch);
    let index = WIDE.partition_point(|&(_, last)| last < code);
    WIDE.get(index).is_some_and(|&(first, _)| first <= code)
}

/// Marks and characters without a width, which leave the text around them as close as before.
pub(super) fn is_transparent(ch: char) -> bool {
    matches!(ch, '\u{AD}' | '\u{300}'..='\u{36F}' | '\u{61C}' | '\u{200B}'..='\u{200F}'
        | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{3099}'..='\u{309A}'
        | '\u{FE00}'..='\u{FE0F}' | '\u{FEFF}')
}

/// Whether justified text grows between two characters, and which of them takes the space.
pub(super) fn gap_between(ch: char, next: char) -> Option<Side> {
    if matches!(ch, ' ' | '\t' | '\n' | '\u{A0}') || is_wide(ch) {
        Some(Side::After)
    } else {
        is_wide(next).then_some(Side::Before)
    }
}

/// For each character of a text, whether space goes before it and after it.
pub(super) fn gaps_in(text: &[char]) -> Vec<(bool, bool)> {
    let mut gaps = vec![(false, false); text.len()];
    let mut last: Option<usize> = None;
    for (index, &ch) in text.iter().enumerate() {
        if is_transparent(ch) {
            continue;
        }
        match last.and_then(|last| Some((last, gap_between(text[last], ch)?))) {
            Some((last, Side::After)) => gaps[last].1 = true,
            Some((_, Side::Before)) => gaps[index].0 = true,
            None => {}
        }
        last = Some(index);
    }
    gaps
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gaps(text: &str) -> Vec<(bool, bool)> {
        gaps_in(&text.chars().collect::<Vec<_>>())
    }

    #[test]
    fn wide_ranges_ascend() {
        assert!(WIDE.iter().all(|&(first, last)| first <= last));
        assert!(WIDE.windows(2).all(|pair| pair[0].1 < pair[1].0));
    }

    #[test]
    fn each_place_grows_once() {
        let (none, before, after) = ((false, false), (true, false), (false, true));
        assert_eq!(gaps("漢字"), [after, none]);
        assert_eq!(gaps("漢a字"), [after, none, before]);
        assert_eq!(gaps("a　b"), [none, (true, true), none]);
        assert_eq!(gaps("a 漢"), [none, after, none]);
        assert_eq!(gaps("ab한국"), [none; 4]);
        assert_eq!(gaps("漢\u{200E}字"), [after, none, none]);
        assert_eq!(gaps("\u{FFFC}漢"), [none, before]);
    }
}
