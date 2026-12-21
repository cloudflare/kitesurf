// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Which text `::first-letter` selects, from CSS Pseudo-Elements 4 section 2.2: the first letter
//! unit of a line with the punctuation around it.

use std::ops::Range;

use icu_properties::props::GeneralCategory;
use icu_properties::CodePointMapData;
use unicode_segmentation::UnicodeSegmentation;

use crate::bidi_segment::WhiteSpaceMode;

/// What one text node means to a search for the first letter: `Blank` text puts nothing on the
/// line, so the search goes on after it, and `LineEnd` breaks the line before any letter.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FirstLetter {
    Blank,
    LineEnd,
    Letter(Range<usize>),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Unit {
    LineBreak,
    WordSeparator,
    Space,
    Opener,
    Punctuation,
    Invisible,
    Letter,
}

fn classify(cluster: &str, white_space: WhiteSpaceMode) -> Unit {
    let Some(ch) = cluster.chars().next() else {
        return Unit::Invisible;
    };
    if matches!(ch, '\n' | '\r') && white_space.preserves_newlines() {
        return Unit::LineBreak;
    }
    if ch.is_ascii_whitespace() || ch == '\u{a0}' {
        return Unit::WordSeparator;
    }
    match CodePointMapData::<GeneralCategory>::new().get(ch) {
        GeneralCategory::LineSeparator | GeneralCategory::ParagraphSeparator => Unit::LineBreak,
        GeneralCategory::SpaceSeparator => Unit::Space,
        GeneralCategory::OpenPunctuation | GeneralCategory::DashPunctuation => Unit::Opener,
        GeneralCategory::ClosePunctuation
        | GeneralCategory::ConnectorPunctuation
        | GeneralCategory::InitialPunctuation
        | GeneralCategory::FinalPunctuation
        | GeneralCategory::OtherPunctuation => Unit::Punctuation,
        GeneralCategory::Format => Unit::Invisible,
        _ => Unit::Letter,
    }
}

/// Find the first letter of a line that starts with `text`. All punctuation may precede the
/// letter, but an opening bracket, a dash or a word space ends what may follow it.
pub fn find_first_letter(text: &str, white_space: WhiteSpaceMode) -> FirstLetter {
    let mut start = None;
    let mut end = 0;
    let mut has_letter = false;
    let mut line_ended = false;
    for (at, cluster) in text.grapheme_indices(true) {
        let is_selected = match classify(cluster, white_space) {
            Unit::LineBreak => {
                line_ended = true;
                break;
            }
            Unit::Letter | Unit::Opener | Unit::WordSeparator if has_letter => break,
            Unit::Letter => {
                has_letter = true;
                true
            }
            Unit::Opener | Unit::Punctuation => true,
            Unit::WordSeparator | Unit::Space | Unit::Invisible => false,
        };
        if is_selected {
            start.get_or_insert(at);
            end = at + cluster.len();
        }
    }
    match start {
        Some(start) => FirstLetter::Letter(start..end),
        None if line_ended => FirstLetter::LineEnd,
        None => FirstLetter::Blank,
    }
}

#[cfg(test)]
mod tests {
    use super::{find_first_letter, FirstLetter};
    use crate::bidi_segment::WhiteSpaceMode;

    fn letter(text: &str) -> &str {
        match find_first_letter(text, WhiteSpaceMode::Normal) {
            FirstLetter::Letter(range) => &text[range],
            other => panic!("{text:?} has no letter: {other:?}"),
        }
    }

    #[test]
    fn a_letter_takes_the_punctuation_around_it() {
        for (text, expected) in [
            ("Test", "T"),
            ("(T)est", "(T)"),
            ("\u{201c}T\u{201d}est", "\u{201c}T\u{201d}"),
            ("_T_est", "_T_"),
            ("\u{2013}Test", "\u{2013}T"),
            ("'\u{201c}(Test", "'\u{201c}(T"),
            ("T.,;est", "T.,;"),
            ("T(rail", "T"),
            ("T\u{2013}rail", "T"),
            ("$1,234", "$"),
            ("(\u{a3})78", "(\u{a3})"),
            ("\u{10100}T\u{10100}est", "\u{10100}T\u{10100}"),
        ] {
            assert_eq!(letter(text), expected, "{text:?}");
        }
    }

    #[test]
    fn spaces_may_separate_punctuation_from_the_letter() {
        for (text, expected) in [
            ("\u{2013} Test", "\u{2013} T"),
            ("\u{ab}\u{a0}T\u{a0}\u{bb}est", "\u{ab}\u{a0}T"),
            ("\u{ab}\n  Test", "\u{ab}\n  T"),
            ("T\u{2003}.est", "T\u{2003}."),
            ("T.\u{2003}est", "T."),
            ("A .", "A"),
        ] {
            assert_eq!(letter(text), expected, "{text:?}");
        }
    }

    #[test]
    fn a_letter_is_a_whole_grapheme_cluster() {
        assert_eq!(letter("e\u{301}tude"), "e\u{301}");
        assert_eq!(
            letter("\u{104e}\u{300}T\u{300}\u{104e}\u{300}est"),
            "\u{104e}\u{300}T\u{300}\u{104e}\u{300}"
        );
        assert_eq!(letter("\u{1f1f5}\u{1f1f9} Lisboa"), "\u{1f1f5}\u{1f1f9}");
    }

    #[test]
    fn leading_space_is_skipped_but_not_selected() {
        assert_eq!(letter("\n   Test"), "T");
        assert_eq!(letter("\u{a0}\u{200e}Test"), "T");
        assert_eq!(
            find_first_letter(" \n\t", WhiteSpaceMode::Normal),
            FirstLetter::Blank
        );
        assert_eq!(
            find_first_letter("", WhiteSpaceMode::Normal),
            FirstLetter::Blank
        );
    }

    #[test]
    fn a_preserved_line_break_ends_the_search() {
        for mode in [WhiteSpaceMode::Pre, WhiteSpaceMode::PreLine] {
            assert_eq!(find_first_letter("\nTest", mode), FirstLetter::LineEnd);
        }
        assert_eq!(
            find_first_letter("  Test", WhiteSpaceMode::Pre),
            FirstLetter::Letter(2..3)
        );
    }

    #[test]
    fn punctuation_without_a_letter_is_selected_alone() {
        assert_eq!(letter("\u{201c}"), "\u{201c}");
        assert_eq!(letter(" ... "), "...");
    }
}
