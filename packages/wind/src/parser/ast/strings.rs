// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Literal string pool storing source slices, owned ASCII bytes, or UTF-16 code units.
//! `StrSpan` encodes storage kind in its top two bits so lookups dispatch without widening.

#![allow(private_interfaces)]

use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::vec::Vec;

use super::StrId;
use super::arena::reset_vec;
use crate::error::ErrorKind;
use crate::parser::PError;

fn too_long() -> PError {
    PError::new(ErrorKind::RangeError, "Invalid string length")
}

const STR_KIND_MASK: u32 = 3 << 30;
const STR_LEN_MASK: u32 = !STR_KIND_MASK;
const STR_SOURCE_ASCII: u32 = 0 << 30;
const STR_ASCII: u32 = 1 << 30;
const STR_UTF16: u32 = 2 << 30;
const STR_QUARTER_BYTES: usize = 256 * 1024;
const STR_SPANS_QUARTER: usize = 8 * 1024;

#[derive(Debug)]
struct StrSpan {
    start: u32,
    kind_len: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PoolStr<'a> {
    Ascii(&'a [u8]),
    Utf16(&'a [u16]),
}

#[derive(Debug)]
pub struct StringPool {
    strs: Vec<StrSpan>,
    ascii: Vec<u8>,
    utf16: Vec<u16>,
    source: Option<crate::compiler::bytecode::SourceText>,
}

fn reserve_quarter_bytes<T>(list: &mut Vec<T>, extra: usize, min_len: usize) {
    if list.len().saturating_add(extra) > list.capacity() && list.len() >= min_len {
        list.reserve_exact((list.len() / 4).max(extra));
    }
}

fn ascii_eq_units(bytes: &[u8], units: &[u16]) -> bool {
    bytes.len() == units.len() && bytes.iter().zip(units).all(|(&b, &u)| u16::from(b) == u)
}

impl StringPool {
    pub(super) fn new() -> Self {
        Self {
            strs: Vec::new(),
            ascii: Vec::new(),
            utf16: Vec::new(),
            source: None,
        }
    }

    pub(super) fn reserve_strs(&mut self, strs: usize) {
        self.strs.reserve(strs);
    }

    pub(crate) fn attach_source(&mut self, source: crate::compiler::bytecode::SourceText) {
        self.source = Some(source);
    }

    #[cfg(test)]
    pub(crate) fn storage_lens(&self) -> (usize, usize, usize) {
        (self.strs.len(), self.ascii.len(), self.utf16.len())
    }

    pub(super) fn mark(&self) -> (usize, usize, usize) {
        (self.strs.len(), self.ascii.len(), self.utf16.len())
    }
    pub(super) fn rewind(&mut self, mark: (usize, usize, usize)) {
        self.strs.truncate(mark.0);
        self.ascii.truncate(mark.1);
        self.utf16.truncate(mark.2);
    }

    /// Empties the pool for the next program. The text of the last one is let go, so that no
    /// entry can point into it.
    pub(super) fn clear_for_reuse(&mut self) -> usize {
        self.source = None;
        reset_vec(&mut self.strs, 32 * 1024)
            + reset_vec(&mut self.ascii, 32 * 1024)
            + reset_vec(&mut self.utf16, 32 * 1024)
    }

    pub(super) fn retained_bytes(&self) -> usize {
        self.strs.capacity() * core::mem::size_of::<StrSpan>()
            + self.ascii.capacity()
            + self.utf16.capacity() * core::mem::size_of::<u16>()
    }

    pub(super) fn drop_lists(&mut self) {
        self.strs = Vec::new();
        self.ascii = Vec::new();
        self.utf16 = Vec::new();
        self.source = None;
    }

    fn push_span(&mut self, start: u32, kind_len: u32) -> Result<StrId, PError> {
        if self.strs.len() >= u32::MAX as usize {
            return Err(too_long());
        }
        reserve_quarter_bytes(&mut self.strs, 1, STR_SPANS_QUARTER);
        self.strs.push(StrSpan { start, kind_len });
        Ok(StrId(self.strs.len() as u32))
    }

    /// Interns a slice of UTF-16 code units and returns its stable id.
    /// ASCII-only units are stored as bytes; other units keep UTF-16.
    pub fn push_utf16(&mut self, units: &[u16]) -> Result<StrId, PError> {
        if units.is_empty() {
            return Ok(StrId(0));
        }
        if units.len() > STR_LEN_MASK as usize {
            return Err(too_long());
        }
        if units.iter().all(|&u| u < 0x80) {
            let start = u32::try_from(self.ascii.len()).map_err(|_| too_long())?;
            reserve_quarter_bytes(&mut self.ascii, units.len(), STR_QUARTER_BYTES);
            self.ascii.extend(units.iter().map(|&u| u as u8));
            return self.push_span(start, STR_ASCII | units.len() as u32);
        }
        let start = u32::try_from(self.utf16.len()).map_err(|_| too_long())?;
        reserve_quarter_bytes(&mut self.utf16, units.len(), STR_QUARTER_BYTES / 2);
        self.utf16.extend_from_slice(units);
        self.push_span(start, STR_UTF16 | units.len() as u32)
    }

    pub fn push_str(&mut self, text: &str) -> Result<StrId, PError> {
        if text.is_empty() {
            return Ok(StrId(0));
        }
        if text.is_ascii() {
            return self.push_ascii(text.as_bytes());
        }
        self.push_utf16(&text.encode_utf16().collect::<Vec<_>>())
    }

    pub(crate) fn push_source_ascii(
        &mut self,
        source: &str,
        start: usize,
        len: usize,
    ) -> Result<StrId, PError> {
        if len == 0 {
            return Ok(StrId(0));
        }
        if self.source.is_some() && len <= STR_LEN_MASK as usize && start <= u32::MAX as usize {
            return self.push_span(start as u32, STR_SOURCE_ASCII | len as u32);
        }
        self.push_ascii(&source.as_bytes()[start..start + len])
    }

    pub(crate) fn push_ascii(&mut self, bytes: &[u8]) -> Result<StrId, PError> {
        if bytes.is_empty() {
            return Ok(StrId(0));
        }
        if bytes.len() > STR_LEN_MASK as usize {
            return Err(too_long());
        }
        let start = u32::try_from(self.ascii.len()).map_err(|_| too_long())?;
        reserve_quarter_bytes(&mut self.ascii, bytes.len(), STR_QUARTER_BYTES);
        self.ascii.extend_from_slice(bytes);
        self.push_span(start, STR_ASCII | bytes.len() as u32)
    }

    pub(crate) fn slice(&self, id: StrId) -> PoolStr<'_> {
        let Some(span) = id.0.checked_sub(1).and_then(|i| self.strs.get(i as usize)) else {
            return PoolStr::Ascii(&[]);
        };
        let start = span.start as usize;
        let end = start + (span.kind_len & STR_LEN_MASK) as usize;
        match span.kind_len & STR_KIND_MASK {
            STR_SOURCE_ASCII => {
                let source = self.source.as_ref().map_or(&[][..], |s| s.as_bytes());
                PoolStr::Ascii(&source[start..end])
            }
            STR_ASCII => PoolStr::Ascii(&self.ascii[start..end]),
            _ => PoolStr::Utf16(&self.utf16[start..end]),
        }
    }

    pub fn units_len(&self, id: StrId) -> usize {
        let span = id.0.checked_sub(1).and_then(|i| self.strs.get(i as usize));
        span.map_or(0, |s| (s.kind_len & STR_LEN_MASK) as usize)
    }

    pub fn to_utf16(&self, id: StrId) -> alloc::borrow::Cow<'_, [u16]> {
        match self.slice(id) {
            PoolStr::Ascii(b) => {
                alloc::borrow::Cow::Owned(b.iter().map(|&c| u16::from(c)).collect())
            }
            PoolStr::Utf16(u) => alloc::borrow::Cow::Borrowed(u),
        }
    }

    pub(crate) fn name(&self, id: StrId) -> String {
        match self.slice(id) {
            PoolStr::Ascii(bytes) => core::str::from_utf8(bytes).unwrap_or_default().to_owned(),
            PoolStr::Utf16(units) => crate::names::from_units(units),
        }
    }

    pub fn to_lossy_string(&self, id: StrId) -> String {
        match self.slice(id) {
            PoolStr::Ascii(bytes) => core::str::from_utf8(bytes).unwrap_or_default().to_owned(),
            PoolStr::Utf16(units) => String::from_utf16_lossy(units),
        }
    }

    pub fn eq_ascii(&self, id: StrId, text: &str) -> bool {
        match self.slice(id) {
            PoolStr::Ascii(bytes) => bytes == text.as_bytes(),
            PoolStr::Utf16(units) => ascii_eq_units(text.as_bytes(), units),
        }
    }

    pub(crate) fn starts_with_ascii(&self, id: StrId, prefix: &[u8]) -> bool {
        match self.slice(id) {
            PoolStr::Ascii(bytes) => bytes.starts_with(prefix),
            PoolStr::Utf16(units) => {
                units.len() >= prefix.len()
                    && units.iter().zip(prefix).all(|(&u, &b)| u == u16::from(b))
            }
        }
    }

    pub(crate) fn eq_str(&self, a: StrId, b: StrId) -> bool {
        match (self.slice(a), self.slice(b)) {
            (PoolStr::Ascii(x), PoolStr::Ascii(y)) => x == y,
            (PoolStr::Utf16(x), PoolStr::Utf16(y)) => x == y,
            (PoolStr::Ascii(x), PoolStr::Utf16(y)) => ascii_eq_units(x, y),
            (PoolStr::Utf16(x), PoolStr::Ascii(y)) => ascii_eq_units(y, x),
        }
    }

    pub(crate) fn is_well_formed(&self, id: StrId) -> bool {
        match self.slice(id) {
            PoolStr::Ascii(_) => true,
            PoolStr::Utf16(units) => crate::parser::is_well_formed_utf16(units),
        }
    }
}
