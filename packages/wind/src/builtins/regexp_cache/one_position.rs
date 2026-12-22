// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Matching at one position only. regress has no sticky mode: it goes on to every later position,
//! which makes `split` quadratic and lets `/^a/` read a whole text that starts with something else.

use std::cell::OnceCell;

use crate::parser::RegExpFlags;

/// Most anchored patterns only ever see short text, and a second program would cost each of them
/// a compilation. With fewer positions left than this, they are all tried instead.
pub(crate) const WORTH_COMPILING: usize = 64;

/// The pattern as `(?:P)|()`. The added group matches the empty string where `P` fails, so regress
/// always stops at the first position, and the group tells whether `P` matched there.
#[derive(Debug)]
pub(crate) struct OnePosition {
    source: Vec<u32>,
    flags: regress::Flags,
    program: OnceCell<Option<regress::Regex>>,
}

fn character(point: &u32) -> char {
    char::from_u32(*point).unwrap_or(char::REPLACEMENT_CHARACTER)
}

fn is_capture(mut inside: impl Iterator<Item = char>) -> bool {
    if inside.next() != Some('?') {
        return true;
    }
    inside.next() == Some('<') && !matches!(inside.next(), Some('=' | '!'))
}

/// What the parts of a pattern mean as a whole. The pattern has to be valid already, because its
/// groups and classes are not checked again.
pub(super) struct Outline {
    /// Every alternative starts with `^`, so only index zero can match.
    pub(super) anchored: bool,
    groups: u32,
    highest_number: u32,
}

impl Outline {
    pub(super) fn of(source: &[u32], flags: RegExpFlags) -> Self {
        let nested_classes = flags.0 & RegExpFlags::UNICODE_SETS != 0;
        let mut characters = source.iter().map(character).peekable();
        let (mut groups, mut highest_number) = (0u32, 0u32);
        let (mut depth, mut classes) = (0i32, 0i32);
        let mut anchored = flags.0 & RegExpFlags::MULTILINE == 0;
        let mut at_start = true;
        while let Some(next) = characters.next() {
            anchored &= !at_start || next == '^';
            at_start = false;
            match next {
                '\\' => {
                    let mut number = characters.next().and_then(|escaped| escaped.to_digit(10));
                    while let Some(value) = number.filter(|&value| value > 0) {
                        highest_number = highest_number.max(value);
                        let digit = characters.peek().and_then(|next| next.to_digit(10));
                        number = digit.map(|digit| value.saturating_mul(10).saturating_add(digit));
                        characters.next_if(|_| digit.is_some());
                    }
                }
                ']' if classes > 0 => classes -= 1,
                '[' if classes == 0 || nested_classes => classes += 1,
                _ if classes > 0 => {}
                '(' => {
                    depth += 1;
                    groups += u32::from(is_capture(characters.clone()));
                }
                ')' => depth -= 1,
                '|' => at_start = depth == 0,
                _ => {}
            }
        }
        Self {
            anchored: anchored && !at_start,
            groups,
            highest_number,
        }
    }

    /// Without a group of that number, `\1` is an octal escape, and one more group could turn it
    /// into a reference. A `\k` never changes, because the added group has no name.
    fn allows_another_group(&self) -> bool {
        self.highest_number <= self.groups
    }
}

impl OnePosition {
    pub(super) fn new(source: Vec<u32>, outline: &Outline, flags: regress::Flags) -> Option<Self> {
        let program = OnceCell::new();
        outline.allows_another_group().then_some(Self {
            source,
            flags,
            program,
        })
    }

    /// `None` if the pattern is so close to a limit of regress that the group does not fit. The
    /// caller then uses the normal program.
    pub(crate) fn program(&self) -> Option<&regress::Regex> {
        let compile = || {
            #[cfg(test)]
            super::FULL_REGEX_COMPILES.with(|count| count.set(count.get() + 1));
            let around = |text: &'static str| text.chars().map(u32::from);
            let source = around("(?:").chain(self.source.iter().copied());
            regress::Regex::from_unicode(source.chain(around(")|()")), self.flags).ok()
        };
        self.program.get_or_init(compile).as_ref()
    }
}

/// Turns a result of the wrapped program into one of the pattern itself. The added group is the
/// last one, so the numbers of the other groups stay as they are.
pub(super) fn without_added_group(mut found: regress::Match) -> Option<regress::Match> {
    let failed = found.captures.pop()?.is_some();
    (!failed).then_some(found)
}
