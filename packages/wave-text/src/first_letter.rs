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
mod tests;
