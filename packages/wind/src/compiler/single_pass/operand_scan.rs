// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Reads ahead in the source to decide when a left operand must be copied before the right
//! side is compiled. Both scans read a bounded number of bytes and assume the worst if unsure.

use super::SinglePass;

const SCAN_LIMIT: usize = 96;

/// Where a scanned operand sits, which decides how far it extends.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Operand {
    /// The right side of a binary operator: ends at `?`, `:`, `&&` or `||`.
    Binary,
    /// The right side of an assignment, which may be another assignment.
    Assigned,
    /// A computed key, which ends at `]`.
    Index,
}

impl SinglePass<'_> {
    /// Whether the operand at the current token can change the local in `reg`. Any code that
    /// runs, even a getter or `valueOf`, can assign a local that a closure has captured.
    pub(super) fn next_may_change(&mut self, reg: u8, captured: bool, operand: Operand) -> bool {
        let bytes = self.lex.bytes;
        let start = self.cur.start as usize;
        if captured {
            return !leaf_operand(bytes, start)
                .is_some_and(|name| name.is_empty() || self.local_reg_named(name).is_some());
        }
        may_assign(bytes, start, operand, |name| {
            self.local_reg_named(name) == Some(reg)
        })
    }

    fn local_reg_named(&mut self, name: &[u8]) -> Option<u8> {
        let atom = self.atoms.intern(std::str::from_utf8(name).ok()?);
        self.local_binding(atom).map(|binding| binding.reg)
    }
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') || byte >= 0x80
}

fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r')
}

fn word_at(bytes: &[u8], start: usize) -> &[u8] {
    let rest = bytes.get(start..).unwrap_or_default();
    let len = rest.iter().position(|&b| !is_ident_byte(b));
    &rest[..len.unwrap_or(rest.len())]
}

fn word_before(bytes: &[u8], end: usize) -> &[u8] {
    let head = bytes[..end].trim_ascii_end();
    let start = head.iter().rposition(|&b| !is_ident_byte(b));
    &head[start.map_or(0, |at| at + 1)..]
}

fn skip_space(bytes: &[u8], mut at: usize) -> usize {
    while bytes.get(at).is_some_and(|&b| is_space(b)) {
        at += 1;
    }
    at
}

/// The name of an operand that is only a name, empty for a number, or `None` for any other.
fn leaf_operand(bytes: &[u8], start: usize) -> Option<&[u8]> {
    let word = word_at(bytes, start);
    let end = skip_space(bytes, start + word.len());
    let ends = matches!(
        bytes.get(end),
        None | Some(b';' | b',' | b')' | b']' | b'}')
    );
    if word.is_empty() || !ends {
        return None;
    }
    Some(if word[0].is_ascii_digit() { b"" } else { word })
}

/// Length of a string literal without escapes, or `None` when it needs real lexing.
fn plain_string_len(bytes: &[u8]) -> Option<usize> {
    let quote = *bytes.first()?;
    let body = bytes.get(1..)?;
    let len = body
        .iter()
        .take(SCAN_LIMIT)
        .position(|&byte| byte == quote || byte == b'\\')?;
    (body[len] == quote).then_some(len + 2)
}

/// Words that run code, or that leave the scan unsure whether `/` starts a regular expression.
fn is_effect_word(word: &[u8]) -> bool {
    matches!(
        word,
        b"new" | b"yield" | b"await" | b"typeof" | b"void" | b"delete" | b"in" | b"instanceof"
    )
}

/// The assigned name when the `=` at `at` assigns, empty when the target is not a plain name.
/// Returns `None` when it ends a comparison operator.
fn assigned_name(bytes: &[u8], at: usize) -> Option<&[u8]> {
    let head = &bytes[..at];
    let compares = head.ends_with(b"=")
        || head.ends_with(b"!")
        || (head.ends_with(b"<") && !head.ends_with(b"<<"))
        || (head.ends_with(b">") && !head.ends_with(b">>"));
    if compares || bytes.get(at + 1) == Some(&b'=') {
        return None;
    }
    let operator = head
        .iter()
        .rev()
        .take_while(|b| b"+-*/%&|^<>?".contains(b))
        .count();
    Some(word_before(bytes, at - operator))
}

/// Whether the operand at `start` may assign the local that `is_left` recognizes, directly or
/// through a call. A closure over the local can be created later, so every call counts.
fn may_assign(
    bytes: &[u8],
    start: usize,
    operand: Operand,
    mut is_left: impl FnMut(&[u8]) -> bool,
) -> bool {
    let in_index = operand == Operand::Index;
    let binary = operand == Operand::Binary;
    let mut depth = u32::from(in_index);
    let mut prev = 0u8;
    let mut at = start;
    while at < start + SCAN_LIMIT {
        let Some(&byte) = bytes.get(at) else {
            return false;
        };
        let next = bytes.get(at + 1).copied();
        let after_operand = is_ident_byte(prev) || matches!(prev, b')' | b']' | b'"' | b'\'');
        let mut len = 1;
        match byte {
            _ if is_space(byte) => {
                at += 1;
                continue;
            }
            b';' | b',' | b'}' if depth == 0 => return false,
            b':' | b'?' if depth == 0 && binary => return false,
            b'&' | b'|' if depth == 0 && binary && next == Some(byte) => return false,
            b'(' if after_operand => return true,
            b'(' | b'[' => depth += 1,
            b')' | b']' if depth <= 1 && (in_index || depth == 0) => return false,
            b')' | b']' => depth -= 1,
            b'=' if depth == 0 && binary => {}
            b'=' => {
                if let Some(name) = assigned_name(bytes, at)
                    && (name.is_empty() || is_left(name))
                {
                    return true;
                }
            }
            b'+' | b'-' if next == Some(byte) => {
                let after = word_at(bytes, skip_space(bytes, at + 2));
                if is_left(word_before(bytes, at)) || is_left(after) {
                    return true;
                }
                len = 2;
            }
            b'/' if !after_operand || matches!(next, Some(b'/' | b'*')) => return true,
            b'`' | b'{' | b'\\' | b'#' => return true,
            b'"' | b'\'' => match plain_string_len(&bytes[at..]) {
                Some(string) => len = string,
                None => return true,
            },
            _ if is_ident_byte(byte) => {
                let word = word_at(bytes, at);
                if is_effect_word(word) {
                    return true;
                }
                len = word.len();
            }
            _ => {}
        }
        prev = byte;
        at += len;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::{Operand, leaf_operand, may_assign};

    fn assigns_s(source: &str, operand: Operand) -> bool {
        may_assign(source.as_bytes(), 0, operand, |name| name == b"s")
    }

    #[test]
    fn scan_finds_only_what_can_change_the_left_operand() {
        for source in [
            "a[j++];",
            "(j = 2);",
            "a[i & 3] * 2;",
            "b ? s = 1 : 2;",
            "b && s++;",
            "')(' ;",
            "(a <= b) + (a === b) + (a >= b);",
            "a, s = 1",
            "a[ss = 1];",
            "o.s + 1;",
            "3e5;",
        ] {
            assert!(!assigns_s(source, Operand::Binary), "{source}");
        }
        for source in [
            "f();",
            "a[s++];",
            "a[++ s];",
            "(s = 2);",
            "(s >>= 2);",
            "(s **= 2);",
            "- --s;",
            "new K;",
            "(a.s = 2);",
            "`${s}`;",
            "typeof s++;",
            "a /* ( */;",
            "'\\'' + 1;",
        ] {
            assert!(assigns_s(source, Operand::Binary), "{source}");
        }
        assert!(assigns_s("s = 3;", Operand::Assigned));
        assert!(assigns_s("b && s++;", Operand::Assigned));
        assert!(!assigns_s("b >= 1;", Operand::Assigned));
        assert!(!assigns_s("i] + (s = 1)", Operand::Index));
        assert!(assigns_s("s = 1]", Operand::Index));
    }

    #[test]
    fn leaf_operands_are_names_and_integers() {
        assert_eq!(leaf_operand(b"abc ;", 0), Some(b"abc".as_slice()));
        assert_eq!(leaf_operand(b"12)", 0), Some(b"".as_slice()));
        for source in ["a.b;", "a + b;", "f();", "-1;", "'x';", "a\n++b"] {
            assert_eq!(leaf_operand(source.as_bytes(), 0), None, "{source}");
        }
    }
}
