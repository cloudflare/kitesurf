// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![forbid(unsafe_code)]

//! Incremental cutter of complete top-level CSS rules from chunked text.

use super::fast_scan::unquoted_url_end;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Esc {
    #[default]
    None,
    Backslash,
    Hex(u8),
    Cr,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Url {
    #[default]
    None,
    Start,
    Body,
}

#[derive(Default)]
pub struct SheetCutter {
    tail: String,
    pos: usize,
    cut: usize,
    started: bool,
    at_rule: bool,
    depth: u32,
    brackets: Vec<u8>,
    quote: u8,
    in_comment: bool,
    comment_star: bool,
    escape: Esc,
    url: Url,
}

impl SheetCutter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, chunk: &str) -> Option<String> {
        self.tail.push_str(chunk);
        while self.pos < self.tail.len() {
            #[cfg(test)]
            crate::test_support::bump_work(1);
            let Some(byte) = self.byte_at(self.pos) else {
                break;
            };
            if self.escape != Esc::None {
                self.step_escape(byte);
                continue;
            }
            if self.url != Url::None {
                self.step_url(byte);
                continue;
            }
            if self.in_comment {
                self.step_comment(byte);
                continue;
            }
            if self.quote != 0 {
                self.step_string(byte);
                continue;
            }
            let waiting = if self.depth == 0 && !self.started {
                self.step_trivia(byte)
            } else {
                self.step_scan(byte)
            };
            if waiting {
                break;
            }
        }
        if self.cut == 0 {
            return None;
        }
        let rest = self.tail.split_off(self.cut);
        let out = std::mem::replace(&mut self.tail, rest);
        self.pos -= self.cut;
        self.cut = 0;
        Some(out)
    }

    pub fn finish(self) -> String {
        self.tail
    }

    fn byte_at(&self, at: usize) -> Option<u8> {
        self.tail.as_bytes().get(at).copied()
    }

    fn reset_rule(&mut self) {
        self.started = false;
        self.at_rule = false;
        self.depth = 0;
        self.brackets.clear();
        self.quote = 0;
        self.in_comment = false;
        self.comment_star = false;
        self.escape = Esc::None;
        self.url = Url::None;
    }

    fn classify_at_rule(&self) -> Option<bool> {
        let start = self.pos + 1;
        Some(match self.byte_at(start)? {
            b'a'..=b'z' | b'A'..=b'Z' | b'_' | 0x80..=0xFF => true,
            b'\\' => !matches!(self.byte_at(start + 1)?, b'\n' | b'\r' | 0x0c),
            b'-' => match self.byte_at(start + 1)? {
                b'\\' => !matches!(self.byte_at(start + 2)?, b'\n' | b'\r' | 0x0c),
                after => is_ident_byte(after) && !after.is_ascii_digit(),
            },
            _ => false,
        })
    }

    fn step_trivia(&mut self, byte: u8) -> bool {
        if self.pos == 0 && self.tail.as_bytes().starts_with(&[0xEF, 0xBB, 0xBF]) {
            self.pos = 3;
            return false;
        }
        if byte.is_ascii_whitespace() {
            self.pos += 1;
            return false;
        }
        match byte {
            b'/' => {
                let Some(next) = self.byte_at(self.pos + 1) else {
                    return true;
                };
                if next == b'*' {
                    self.pos += 2;
                    self.in_comment = true;
                } else {
                    self.started = true;
                    self.at_rule = false;
                }
            }
            b'<' => return self.trivia_prefix(b"<!--", 4),
            b'-' => return self.trivia_prefix(b"-->", 3),
            b'@' => match self.classify_at_rule() {
                None => return true,
                Some(is_at) => {
                    self.at_rule = is_at;
                    self.started = true;
                    self.pos += 1;
                }
            },
            _ => {
                self.started = true;
                self.at_rule = false;
            }
        }
        false
    }

    fn trivia_prefix(&mut self, marker: &[u8], skip: usize) -> bool {
        let rest = self.tail.as_bytes().get(self.pos..).unwrap_or(&[]);
        if rest.len() < skip {
            return rest.iter().zip(marker).all(|(a, b)| a == b);
        }
        if rest.starts_with(marker) {
            self.pos += skip;
        } else {
            self.started = true;
            self.at_rule = false;
        }
        false
    }

    fn step_scan(&mut self, byte: u8) -> bool {
        if byte == b'(' {
            self.open_group_or_url();
            return false;
        }
        if byte == b'/' {
            return self.step_slash();
        }
        let bracketed = !self.brackets.is_empty();
        self.pos += 1;
        match byte {
            b'"' | b'\'' => self.quote = byte,
            b'\\' => self.escape = Esc::Backslash,
            b'[' => self.brackets.push(b']'),
            b'{' if bracketed => self.brackets.push(b'}'),
            b')' | b']' | b'}' if bracketed => {
                if self.brackets.last() == Some(&byte) {
                    self.brackets.pop();
                }
            }
            b'{' => {
                if self.depth == 0 {
                    self.started = true;
                }
                self.depth += 1;
            }
            b'}' if self.depth > 0 => {
                self.depth -= 1;
                if self.depth == 0 {
                    self.cut = self.pos;
                    self.reset_rule();
                }
            }
            b';' if self.depth == 0 && self.at_rule => {
                self.cut = self.pos;
                self.reset_rule();
            }
            _ => {}
        }
        false
    }

    fn step_slash(&mut self) -> bool {
        let Some(next) = self.byte_at(self.pos + 1) else {
            return true;
        };
        let comment = next == b'*';
        self.pos += 1 + usize::from(comment);
        self.in_comment = comment;
        false
    }

    fn open_group_or_url(&mut self) {
        let open = self.pos;
        let bytes = self.tail.as_bytes();
        if unquoted_url_end(bytes, open, open + 1).is_none() {
            self.brackets.push(b')');
            self.pos += 1;
            return;
        }
        let rest = bytes.get(open + 1..).unwrap_or(&[]);
        let j = open + 1 + rest.iter().take_while(|b| b.is_ascii_whitespace()).count();
        let at_end = j == bytes.len();
        self.pos = j;
        self.url = if at_end { Url::Start } else { Url::Body };
    }

    fn step_url(&mut self, byte: u8) {
        if self.url == Url::Start {
            if byte.is_ascii_whitespace() {
                self.pos += 1;
            } else if matches!(byte, b'"' | b'\'') {
                self.url = Url::None;
                self.brackets.push(b')');
            } else {
                self.url = Url::Body;
            }
            return;
        }
        if byte == b')' {
            self.url = Url::None;
        } else if byte == b'\\' {
            self.escape = Esc::Backslash;
        }
        self.pos += 1;
    }

    fn step_comment(&mut self, byte: u8) {
        let closes = self.comment_star && byte == b'/';
        self.in_comment = !closes;
        self.comment_star = !closes && byte == b'*';
        self.pos += 1;
    }

    fn step_string(&mut self, byte: u8) {
        if byte == self.quote {
            self.pos += 1;
            self.quote = 0;
        } else if byte == b'\\' {
            self.escape = Esc::Backslash;
            self.pos += 1;
        } else if matches!(byte, b'\n' | b'\r' | 0x0c) {
            self.quote = 0;
        } else {
            self.pos += 1;
        }
    }

    fn step_escape(&mut self, byte: u8) {
        match self.escape {
            Esc::None => {}
            Esc::Backslash => {
                let string = self.quote != 0;
                let invalid = !string && matches!(byte, b'\n' | b'\r' | 0x0c);
                if !invalid {
                    self.pos += 1;
                }
                self.escape = if byte.is_ascii_hexdigit() {
                    Esc::Hex(5)
                } else if string && byte == b'\r' {
                    Esc::Cr
                } else {
                    Esc::None
                };
            }
            Esc::Hex(remaining) => {
                if remaining > 0 && byte.is_ascii_hexdigit() {
                    self.pos += 1;
                    self.escape = Esc::Hex(remaining - 1);
                } else if byte.is_ascii_whitespace() {
                    self.pos += 1;
                    self.escape = if byte == b'\r' { Esc::Cr } else { Esc::None };
                } else {
                    self.escape = Esc::None;
                }
            }
            Esc::Cr => {
                self.pos += usize::from(byte == b'\n');
                self.escape = Esc::None;
            }
        }
    }
}

const fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b >= 0x80
}

#[cfg(test)]
mod tests;
