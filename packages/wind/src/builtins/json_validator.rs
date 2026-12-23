// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::{hex_value, scan_ascii_stop, scan_number, simple_escape};
use crate::builtins::json_errors::{fault, unexpected_token};
use crate::error::{ErrorKind, JsError};

#[rustfmt::skip]
struct Validator<'a> { input: &'a str, bytes: &'a [u8], pos: usize }
#[rustfmt::skip]
impl<'a> Validator<'a> {
    #[inline]
    fn peek(&self) -> Option<u8> { self.bytes.get(self.pos).copied() }
    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) { self.pos += 1; }
    }
    fn validate_escape(&mut self) -> Result<(), JsError> {
        self.pos += 1;
        let escape = self.peek().ok_or_else(|| unexpected_token(self.input, self.pos))?;
        if escape != b'u' {
            if simple_escape(escape).is_none() { return Err(fault(self.input, "Bad escaped character", self.pos)); }
            self.pos += 1;
            return Ok(());
        }
        for _ in 0..4 {
            self.pos += 1;
            if self.peek().and_then(hex_value).is_none() { return Err(fault(self.input, "Bad Unicode escape", self.pos)); }
        }
        self.pos += 1;
        Ok(())
    }
    fn validate_string(&mut self) -> Result<(), JsError> {
        let start = self.pos + 1;
        let at = start + scan_ascii_stop::<false>(&self.bytes[start..]);
        match self.bytes.get(at) {
            None => return Err(fault(self.input, "Unterminated string", at)),
            Some(b'"') => { self.pos = at + 1; return Ok(()); }
            Some(b'\\') => self.pos = at,
            Some(_) => return Err(fault(self.input, "Bad control character in string literal", at)),
        }
        loop {
            match self.peek() {
                None => return Err(fault(self.input, "Unterminated string", self.pos)),
                Some(b'"') => { self.pos += 1; return Ok(()); }
                Some(b'\\') => self.validate_escape()?,
                Some(0..=0x1F) => return Err(fault(self.input, "Bad control character in string literal", self.pos)),
                Some(_) => { let run = scan_ascii_stop::<false>(&self.bytes[self.pos..]); self.pos += run; }
            }
        }
    }
    fn validate_literal(&mut self, literal: &[u8]) -> Result<(), JsError> {
        let rest = self.bytes.get(self.pos..).unwrap_or_default();
        if rest.starts_with(literal) { self.pos += literal.len(); return Ok(()); }
        let same = rest.iter().zip(literal).take_while(|(a, b)| a == b);
        Err(unexpected_token(self.input, self.pos + same.count()))
    }
    fn validate_value(&mut self) -> Result<(), JsError> {
        let byte = self.peek().ok_or_else(|| unexpected_token(self.input, self.pos))?;
        match byte {
            b'{' | b'[' => Err(JsError::new(ErrorKind::SyntaxError, "JSON.rawJSON requires a primitive value")),
            b'"' => self.validate_string(),
            b't' => self.validate_literal(b"true"),
            b'f' => self.validate_literal(b"false"),
            b'n' => self.validate_literal(b"null"),
            b'-' | b'0'..=b'9' => { self.pos = scan_number(self.input, self.bytes, self.pos)?; Ok(()) }
            _ => Err(unexpected_token(self.input, self.pos)),
        }
    }
}
/// Checks that `input` is one JSON primitive with no leading or trailing whitespace.
#[rustfmt::skip]
pub(crate) fn validate_json_primitive(input: &str) -> Result<(), JsError> {
    let trimmed = input.trim_matches(|character| matches!(character, ' ' | '\t' | '\n' | '\r'));
    if input.is_empty() || trimmed != input { return Err(JsError::new(ErrorKind::SyntaxError, "invalid JSON.rawJSON text")); }
    let bytes = input.as_bytes();
    if matches!(bytes[0], b'{' | b'[') { return Err(JsError::new(ErrorKind::SyntaxError, "JSON.rawJSON requires a primitive value")); }
    let mut validator = Validator { input, bytes, pos: 0 };
    validator.validate_value()?;
    validator.skip_ws();
    if validator.pos != bytes.len() {
        return Err(fault(input, "Unexpected non-whitespace character after JSON", validator.pos));
    }
    Ok(())
}
