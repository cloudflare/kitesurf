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
mod tests {
    use super::*;
    use crate::limits::StyleLimits;
    use crate::syntax::fast_scan::{scan_stylesheet_fast, FastRule};

    fn rule_text(src: &str, rule: &FastRule) -> String {
        match rule {
            FastRule::LeafStyle { selector, decls } => {
                format!("leaf({:?},{:?})", selector.slice(src), decls.slice(src))
            }
            FastRule::NestedStyle { rule_span } => format!("nested({:?})", rule_span.slice(src)),
            FastRule::At {
                name,
                prelude,
                block,
                nested,
            } => {
                let nested: Vec<String> = nested.iter().map(|r| rule_text(src, r)).collect();
                format!(
                    "at({:?},{:?},{:?},{nested:?})",
                    name.slice(src),
                    prelude.slice(src),
                    block.map(|span| span.slice(src)),
                )
            }
        }
    }

    fn rule_texts(src: &str, keep_media: bool) -> Vec<String> {
        let mut keep = |name: &str, _: &str| keep_media || !name.eq_ignore_ascii_case("media");
        let rules = scan_stylesheet_fast(src, &StyleLimits::default(), &mut keep);
        rules.iter().map(|rule| rule_text(src, rule)).collect()
    }

    fn cut_pieces(chunks: &[&str]) -> Vec<String> {
        let mut cutter = SheetCutter::new();
        let mut pieces = Vec::new();
        for chunk in chunks {
            if let Some(text) = cutter.push(chunk) {
                pieces.push(text);
            }
        }
        pieces.push(cutter.finish());
        pieces
    }

    const SHEETS: &[&str] = &[
        ".a { color: red } .b { margin: 0 }",
        ".a { color: red; & .b { color: blue } } .c { x: y }",
        "@media screen { .a { color: red } } .b { color: blue }",
        "@charset \"utf-8\"; @import url(x); @namespace svg url(y); svg|a { fill: red } .b { x: y }",
        ".a { content: \"} ; {\"; /* { } ; */ color: red } .b { x: \"{\" }",
        ".a { background: url(a{b;c) } .b { color: red }",
        ".a { background: \\75 rl(a{b;c); } .b { color: red }",
        "@media print { .a { x: \\75 rl(a\")\") .b {\n color: red } } .c { color: blue }",
        ".\\7b x { color: red } .b { content: \"\\7d\"; } .c { a\\;b: c }",
        "\\64 iv { color: red } .b\\{c { margin: 0 } .d { content: \"a\\\"b}\"; x: \\7d; }",
        ".a {\r\n color: red;\r\n}\r\n.b {\r\n margin: 0\r\n}",
        ".a { content: \"\\41\r\n}\"; color: red } .b { x: y }",
        "<!-- .a { color: red } --> .b { color: blue } <!--",
        ".a { content: \"open } .d { color: red }",
        ".a { color: red } /* open { }",
        ".a { color: red } .b { color: blue",
        ".a { color: red } .b { x: (1; y: z } .c { color: blue }",
        "} ; .a { color: red } ; } .b { color: blue }",
        "invalid; .evil { display: block !important; }",
        "@-1; .evil { color: red; }",
        "@-x; .evil { color: red }",
        ".é { content: \"héllo }\"; color: red } .日本語 { x: y } /* é } */ .b { color: red }",
        ".a { content: \"x\n} .b { color: red }",
        ".a { background: url(  \"x}y\") ; color: red } .b { x: y }",
        ".x { foo: a\\:url(x \" ) } .injected { display: block !important; } /* \" ); }",
        "@import url(x); @layer base { @scope (.x) { .a { color: red } } @property --p { syntax: \"<color>\"; } }",
        "@media screen { invalid; .evil { color: red } }",
    ];

    fn check_sheet(sheet: &str) {
        let boundaries: Vec<usize> = sheet
            .char_indices()
            .map(|(index, _)| index)
            .chain(std::iter::once(sheet.len()))
            .collect();
        let chars: Vec<&str> = sheet
            .char_indices()
            .map(|(index, ch)| &sheet[index..index + ch.len_utf8()])
            .collect();
        for keep_media in [true, false] {
            let expected = rule_texts(sheet, keep_media);
            for &boundary in &boundaries {
                let pieces = cut_pieces(&[&sheet[..boundary], &sheet[boundary..]]);
                assert_eq!(
                    pieces.concat(),
                    sheet,
                    "sheet {sheet:?} boundary {boundary}"
                );
                let mut got = Vec::new();
                for piece in &pieces {
                    got.extend(rule_texts(piece, keep_media));
                }
                assert_eq!(
                    got, expected,
                    "sheet {sheet:?} boundary {boundary} keep_media {keep_media}"
                );
            }
            let pieces = cut_pieces(&chars);
            assert_eq!(pieces.concat(), sheet, "sheet {sheet:?} per char");
            let mut got = Vec::new();
            for piece in &pieces {
                got.extend(rule_texts(piece, keep_media));
            }
            assert_eq!(
                got, expected,
                "sheet {sheet:?} per char keep_media {keep_media}"
            );
        }
    }

    #[test]
    fn cutting_at_every_boundary_matches_the_whole_sheet() {
        for sheet in SHEETS {
            check_sheet(sheet);
        }
    }

    #[test]
    fn a_large_single_rule_cuts_in_linear_steps() {
        let mut sheet = String::from(".a { color: red; ");
        while sheet.len() < 1024 * 1024 {
            sheet.push_str("x: y; ");
        }
        sheet.push_str(" }");
        let mut cutter = SheetCutter::new();
        crate::test_support::reset_work();
        let mut out = String::new();
        for chunk in sheet.as_bytes().chunks(1024) {
            let Ok(chunk) = std::str::from_utf8(chunk) else {
                panic!("sheet is ascii");
            };
            if let Some(text) = cutter.push(chunk) {
                out.push_str(&text);
            }
        }
        out.push_str(&cutter.finish());
        assert_eq!(out, sheet);
        let steps = crate::test_support::work();
        assert!(steps < 4 * sheet.len(), "steps {steps} for {}", sheet.len());
    }
}
