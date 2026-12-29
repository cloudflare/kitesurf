// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use smallvec::SmallVec;

const DIGITS2: &[u8; 200] = b"00010203040506070809101112131415161718192021222324252627282930313233343536373839404142434445464748495051525354555657585960616263646566676869707172737475767778798081828384858687888990919293949596979899";
use super::stringify::{DirectResult, FastError, write_escaped};
use super::{Ctx, short_ascii_clean};
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
use super::find_json_special_ascii;
use crate::heap::{FLAG_CALLABLE, ObjHeader, ObjectKind};
use crate::string::{
    MAX_STRING_UNITS, StringArena, copy_slice_no_bulk, copy_up_to_8, invalid_string_length,
};
use crate::value::{ObjectId, StringId, Value};
use crate::vm::Vm;
use crate::vm::name_lists::JsonPlainLayout;

const CHUNK_BYTES: usize = 512 * 1024;
const INLINE_COPY_MAX: usize = 8;
const NO_BULK_COPY_MAX: usize = 64;

#[cold]
#[inline(never)]
pub(super) fn json_output_limit_error() -> crate::error::JsError {
    invalid_string_length()
}

#[cold]
#[inline(never)]
fn fast_output_limit_error() -> FastError {
    FastError::Error(invalid_string_length())
}
pub(crate) struct JsonBuf {
    cur: Vec<u8>,
    pos: usize,
    #[allow(clippy::box_collection)]
    chunks: Option<Box<Vec<Vec<u8>>>>,
    wide: Option<Vec<u16>>,
    ascii: bool,
    flushed: usize,
    limit: usize,
    failed: bool,
}

impl Default for JsonBuf {
    fn default() -> Self {
        Self::from_scratch(Vec::new())
    }
}

impl JsonBuf {
    pub(super) fn from_scratch(mut cur: Vec<u8>) -> Self {
        if cur.len() > CHUNK_BYTES {
            cur.truncate(CHUNK_BYTES);
        }
        Self {
            cur,
            pos: 0,
            chunks: None,
            wide: None,
            ascii: true,
            flushed: 0,
            limit: MAX_STRING_UNITS as usize,
            failed: false,
        }
    }

    #[inline(always)]
    pub(crate) fn with_limit(mut self, limit: usize) -> Self {
        self.limit = limit;
        let cap = limit.min(CHUNK_BYTES);
        if self.cur.len() > cap {
            self.cur.truncate(cap);
        }
        self
    }

    #[inline(always)]
    pub(crate) fn check_js(&self) -> Result<(), crate::error::JsError> {
        if !self.failed {
            return Ok(());
        }
        Err(json_output_limit_error())
    }

    #[inline(always)]
    pub(super) fn check(&self) -> Result<(), super::stringify::FastError> {
        if !self.failed {
            return Ok(());
        }
        Err(fast_output_limit_error())
    }

    #[inline(always)]
    pub(super) fn is_failed(&self) -> bool {
        self.failed
    }

    pub(super) fn finish_direct(
        self,
        vm: &mut Vm,
        result: Result<bool, FastError>,
    ) -> Result<DirectResult, crate::error::JsError> {
        match result {
            Ok(true) => {
                self.check_js()?;
                let (id, scratch) = self.finish(&mut vm.heap.strings);
                vm.return_json_buf(scratch);
                Ok(DirectResult::Value(id))
            }
            Ok(false) => {
                if let Some(buf) = self.into_reusable_buf() {
                    vm.return_json_buf(buf);
                }
                Ok(DirectResult::Omitted)
            }
            Err(FastError::Fallback) => {
                if let Some(buf) = self.into_reusable_buf() {
                    vm.return_json_buf(buf);
                }
                Ok(DirectResult::Fallback)
            }
            Err(FastError::Error(error)) => {
                if let Some(buf) = self.into_reusable_buf() {
                    vm.return_json_buf(buf);
                }
                Err(error)
            }
        }
    }

    pub(super) fn into_reusable_buf(self) -> Option<Vec<u8>> {
        (!self.failed && self.wide.is_none() && self.chunks.is_none()).then_some(self.cur)
    }

    #[inline(always)]
    pub(super) fn is_wide(&self) -> bool {
        self.wide.is_some()
    }

    #[inline(always)]
    pub(super) fn ascii_room(&self) -> usize {
        self.cur.len().saturating_sub(self.pos)
    }

    #[inline(always)]
    pub(super) fn cur_and_pos(&mut self) -> (&mut [u8], usize) {
        (&mut self.cur, self.pos)
    }

    #[inline(always)]
    pub(super) fn set_pos(&mut self, pos: usize) {
        self.pos = pos;
    }

    /// Returns the active ASCII slice when `need` fits in `cur`, whose length is capped
    /// at `(limit - flushed).min(CHUNK_BYTES)` and cleared on failure or wide mode.
    #[inline(always)]
    pub(super) fn ensure_ascii_room(&mut self, need: usize) -> Option<(&mut [u8], usize)> {
        if need > 0 && self.ascii_room() >= need {
            return Some((&mut self.cur, self.pos));
        }
        self.ensure_ascii_room_slow(need)
    }

    #[cold]
    #[inline(never)]
    fn ensure_ascii_room_slow(&mut self, need: usize) -> Option<(&mut [u8], usize)> {
        if self.failed || self.is_wide() || need > CHUNK_BYTES {
            return None;
        }
        let remaining = self.limit.saturating_sub(self.flushed);
        if self.pos.saturating_add(need) > remaining {
            return None;
        }
        if self.pos.saturating_add(need) > CHUNK_BYTES {
            self.flush_chunk();
        }
        if self.ascii_room() < need {
            self.reserve_cur(need);
        }
        (self.ascii_room() >= need).then_some((&mut self.cur, self.pos))
    }

    // Unoptimized tests recurse 512 levels through JSON layout writes, so forcing inlining under
    // `debug_assertions` bloats their frames past the test stack limit.
    #[cfg_attr(not(debug_assertions), inline(always))]
    pub(crate) fn push_ascii_byte(&mut self, byte: u8) {
        debug_assert!(byte < 0x80);
        let pos = self.pos;
        if let Some(slot) = self.cur.get_mut(pos) {
            *slot = byte;
            self.pos = pos + 1;
            return;
        }
        self.push_byte_slow(byte);
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    pub(crate) fn push_ascii(&mut self, bytes: &[u8]) {
        debug_assert!(bytes.is_ascii());
        let start = self.pos;
        let end = start.saturating_add(bytes.len());
        if let Some(dst) = self.cur.get_mut(start..end) {
            copy_ascii_inline(dst, bytes);
            self.pos = end;
            return;
        }
        self.push_bytes_slow(bytes);
    }

    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    #[cfg_attr(not(debug_assertions), inline(always))]
    pub(super) fn push_quoted_ascii(&mut self, bytes: &[u8]) {
        debug_assert!(bytes.is_ascii());
        let start = self.pos;
        let end = start.saturating_add(bytes.len() + 2);
        if let Some(dst) = self.cur.get_mut(start..end) {
            dst[0] = b'"';
            copy_ascii_inline(&mut dst[1..1 + bytes.len()], bytes);
            dst[1 + bytes.len()] = b'"';
            self.pos = end;
            return;
        }
        self.push_quoted_ascii_slow(bytes);
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    pub(super) fn push_quoted_short_words(&mut self, w0: u64, w1: u64, len: usize) {
        let (cur, start) = self.cur_and_pos();
        if let Some(dst) = cur.get_mut(start..start + 18) {
            dst[0] = b'"';
            dst[1..9].copy_from_slice(&w0.to_le_bytes());
            if len > 8 {
                dst[9..13].copy_from_slice(&(w1 as u32).to_le_bytes());
            }
            dst[1 + len] = b'"';
            self.pos = start + len + 2;
            return;
        }
        let mut bytes = [0u8; 12];
        bytes[..8].copy_from_slice(&w0.to_le_bytes());
        bytes[8..12].copy_from_slice(&(w1 as u32).to_le_bytes());
        self.push_quoted_ascii_slow(&bytes[..len]);
    }

    #[cold]
    #[inline(never)]
    fn push_quoted_ascii_slow(&mut self, bytes: &[u8]) {
        self.push_byte_slow(b'"');
        self.push_bytes_slow(bytes);
        self.push_byte_slow(b'"');
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    pub(super) fn push_latin1(&mut self, bytes: &[u8]) {
        let start = self.pos;
        let end = start.saturating_add(bytes.len());
        if let Some(dst) = self.cur.get_mut(start..end) {
            if bytes.len() <= INLINE_COPY_MAX {
                if !copy_up_to_8(dst, bytes) {
                    self.ascii = false;
                }
            } else if bytes.len() <= NO_BULK_COPY_MAX {
                if !copy_slice_no_bulk(dst, bytes) {
                    self.ascii = false;
                }
            } else {
                if self.ascii && !bytes.is_ascii() {
                    self.ascii = false;
                }
                dst.copy_from_slice(bytes);
            }
            self.pos = end;
            return;
        }
        self.push_latin1_slow(bytes);
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    pub(super) fn push_byte(&mut self, byte: u8) {
        if byte >= 0x80 {
            self.ascii = false;
        }
        let pos = self.pos;
        if let Some(slot) = self.cur.get_mut(pos) {
            *slot = byte;
            self.pos = pos + 1;
            return;
        }
        self.push_byte_slow(byte);
    }

    #[optimize(size)]
    pub(crate) fn push_utf8(&mut self, text: &str) {
        if self.failed {
            return;
        }
        if text.is_ascii() {
            self.push_ascii(text.as_bytes());
            return;
        }
        for character in text.chars() {
            if self.failed {
                return;
            }
            let mut buffer = [0u16; 2];
            let units = character.encode_utf16(&mut buffer);
            self.push_utf16(units);
        }
    }

    #[inline]
    fn reserve_wide(&mut self, extra: usize) -> Option<&mut Vec<u16>> {
        if self.failed {
            return None;
        }
        let wide = self.wide.as_mut()?;
        let Some(needed) = wide.len().checked_add(extra) else {
            self.fail();
            return None;
        };
        if needed > self.limit {
            self.fail();
            return None;
        }
        if needed > wide.capacity() && wide.try_reserve(extra).is_err() {
            self.fail();
            return None;
        }
        self.wide.as_mut()
    }

    pub(super) fn push_utf16(&mut self, units: &[u16]) {
        if self.failed {
            return;
        }
        if self.wide.is_some() {
            if let Some(wide) = self.reserve_wide(units.len()) {
                wide.extend_from_slice(units);
            }
            return;
        }
        self.push_utf16_slow(units);
    }

    #[cold]
    #[inline(never)]
    fn fail(&mut self) {
        self.failed = true;
        self.cur.clear();
        self.pos = 0;
        self.chunks = None;
        self.wide = None;
    }

    #[cold]
    #[inline(never)]
    fn flush_chunk(&mut self) {
        if self.pos == 0 || self.failed {
            return;
        }
        let Some(total) = self.flushed.checked_add(self.pos) else {
            self.fail();
            return;
        };
        if total > self.limit {
            self.fail();
            return;
        }
        self.cur.truncate(self.pos);
        let remaining = self.limit - total;
        let next_len = CHUNK_BYTES.min(remaining);
        let mut fresh = Vec::new();
        if fresh.try_reserve_exact(next_len).is_err() {
            self.fail();
            return;
        }
        fresh.resize(next_len, 0);
        self.flushed += self.pos;
        let full = core::mem::replace(&mut self.cur, fresh);
        self.pos = 0;
        self.chunks
            .get_or_insert_with(|| Box::new(Vec::new()))
            .push(full);
    }

    #[cold]
    #[inline(never)]
    fn reserve_cur(&mut self, extra: usize) {
        if self.failed {
            return;
        }
        let Some(needed) = self.pos.checked_add(extra) else {
            self.fail();
            return;
        };
        let limit = self.limit.saturating_sub(self.flushed);
        if needed > limit {
            self.fail();
            return;
        }
        let target = needed
            .max(self.cur.len().saturating_mul(2))
            .clamp(256, CHUNK_BYTES)
            .min(limit);
        if target > self.cur.len() {
            if target > self.cur.capacity()
                && self.cur.try_reserve_exact(target - self.cur.len()).is_err()
            {
                self.fail();
                return;
            }
            self.cur.resize(target, 0);
        }
    }

    // Flushes a full chunk and grows the buffer, so every slow path shares one copy.
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn slow_room(&mut self, need: usize) -> bool {
        if self.failed {
            return false;
        }
        if self.pos >= CHUNK_BYTES {
            self.flush_chunk();
            if self.failed {
                return false;
            }
        }
        let room = CHUNK_BYTES - self.pos;
        let want = need.min(room);
        if self.cur.len() - self.pos < want {
            self.reserve_cur(want);
        }
        !self.failed
    }

    #[cold]
    #[inline(never)]
    fn push_byte_slow(&mut self, byte: u8) {
        if self.failed {
            return;
        }
        if self.wide.is_some() {
            if let Some(wide) = self.reserve_wide(1) {
                wide.push(u16::from(byte));
            }
            return;
        }
        if !self.slow_room(1) {
            return;
        }
        self.cur[self.pos] = byte;
        self.pos += 1;
    }

    #[cold]
    #[inline(never)]
    fn push_latin1_slow(&mut self, bytes: &[u8]) {
        if self.failed {
            return;
        }
        if self.ascii && !bytes.is_ascii() {
            self.ascii = false;
        }
        self.push_bytes_slow(bytes);
    }

    #[cold]
    #[inline(never)]
    fn push_bytes_slow(&mut self, mut bytes: &[u8]) {
        if self.failed {
            return;
        }
        if self.wide.is_some() {
            if let Some(wide) = self.reserve_wide(bytes.len()) {
                wide.extend(bytes.iter().map(|&byte| u16::from(byte)));
            }
            return;
        }
        while !bytes.is_empty() {
            if !self.slow_room(bytes.len()) {
                return;
            }
            let take = bytes
                .len()
                .min(CHUNK_BYTES - self.pos)
                .min(self.cur.len() - self.pos);
            if take == 0 {
                self.fail();
                return;
            }
            let end = self.pos + take;
            self.cur[self.pos..end].copy_from_slice(&bytes[..take]);
            self.pos = end;
            bytes = &bytes[take..];
        }
    }

    #[cold]
    #[inline(never)]
    fn push_utf16_slow(&mut self, units: &[u16]) {
        if self.failed {
            return;
        }
        let Some(total) = self
            .flushed
            .checked_add(self.pos)
            .and_then(|n| n.checked_add(units.len()))
        else {
            self.fail();
            return;
        };
        if total > self.limit {
            self.fail();
            return;
        }
        let mut wide: Vec<u16> = Vec::new();
        if wide.try_reserve(total).is_err() {
            self.fail();
            return;
        }
        if let Some(chunks) = self.chunks.take() {
            for chunk in chunks.iter() {
                wide.extend(chunk.iter().map(|&byte| u16::from(byte)));
            }
        }
        wide.extend(self.cur[..self.pos].iter().map(|&byte| u16::from(byte)));
        wide.extend_from_slice(units);
        self.cur = Vec::new();
        self.pos = 0;
        self.flushed = 0;
        self.wide = Some(wide);
    }

    pub(crate) fn finish(mut self, strings: &mut StringArena) -> (StringId, Vec<u8>) {
        if let Some(units) = self.wide.take() {
            return (strings.intern_utf16(&units), Vec::new());
        }
        if let Some(chunks) = self.chunks.take() {
            let mut ids: SmallVec<[StringId; 32]> = SmallVec::with_capacity(chunks.len() + 1);
            for chunk in *chunks {
                if !chunk.is_empty() {
                    let ascii = self.ascii || chunk.is_ascii();
                    ids.push(strings.adopt_latin1_chunk(chunk, ascii));
                }
            }
            if self.pos > 0 {
                self.cur.truncate(self.pos);
                let ascii = self.ascii || self.cur.is_ascii();
                ids.push(strings.adopt_latin1_chunk(self.cur, ascii));
            }
            return (join_balanced(strings, &ids), Vec::new());
        }
        if self.pos <= 4096 && self.cur.capacity() <= 4096 {
            let id = if self.ascii {
                strings.intern_known_ascii(&self.cur[..self.pos])
            } else {
                strings.intern_latin1(&self.cur[..self.pos])
            };
            return (id, self.cur);
        }
        self.cur.truncate(self.pos);
        let id = if self.ascii {
            strings.adopt_latin1_chunk(self.cur, true)
        } else {
            strings.adopt_latin1(self.cur)
        };
        (id, Vec::new())
    }

    #[optimize(size)]
    pub(super) fn into_lossy_string(self) -> String {
        if let Some(units) = self.wide {
            return String::from_utf16_lossy(&units);
        }
        if let Some(chunks) = self.chunks {
            let mut out = String::new();
            for chunk in chunks.iter() {
                out.extend(chunk.iter().map(|&byte| char::from(byte)));
            }
            out.extend(self.cur[..self.pos].iter().map(|&byte| char::from(byte)));
            return out;
        }
        self.cur[..self.pos]
            .iter()
            .map(|&byte| char::from(byte))
            .collect()
    }
}

#[inline(always)]
fn copy_ends<const N: usize>(dst: &mut [u8], src: &[u8]) {
    if let (Some(s), Some(d)) = (src.first_chunk::<N>(), dst.first_chunk_mut::<N>()) {
        *d = *s;
    }
    if let (Some(s), Some(d)) = (src.last_chunk::<N>(), dst.last_chunk_mut::<N>()) {
        *d = *s;
    }
}

#[inline(never)]
fn copy_ascii_33_to_64(dst: &mut [u8], src: &[u8]) {
    for (s, d) in src.chunks_exact(16).zip(dst.chunks_exact_mut(16)) {
        d.copy_from_slice(s);
    }
    if let (Some(s), Some(d)) = (src.last_chunk::<16>(), dst.last_chunk_mut::<16>()) {
        *d = *s;
    }
}

#[inline(always)]
fn copy_ascii_inline(dst: &mut [u8], src: &[u8]) {
    let len = src.len();
    if len == 0 {
        return;
    }
    if len == 1 {
        dst[0] = src[0];
        return;
    }
    if len <= 4 {
        copy_ends::<2>(dst, src);
        return;
    }
    if len <= 8 {
        copy_ends::<4>(dst, src);
        return;
    }
    if len <= 16 {
        copy_ends::<8>(dst, src);
        return;
    }
    if len <= 32 {
        copy_ends::<16>(dst, src);
        return;
    }
    if len <= NO_BULK_COPY_MAX {
        copy_ascii_33_to_64(dst, src);
        return;
    }
    dst.copy_from_slice(src);
}

fn join_balanced(strings: &mut StringArena, ids: &[StringId]) -> StringId {
    match ids {
        [] => StringId::EMPTY,
        [only] => *only,
        _ => {
            let mid = ids.len() / 2;
            let left = join_balanced(strings, &ids[..mid]);
            let right = join_balanced(strings, &ids[mid..]);
            strings.rope(left, right)
        }
    }
}

pub(super) const FRAC_EIGHTHS: [&[u8]; 8] = [
    b"", b".125", b".25", b".375", b".5", b".625", b".75", b".875",
];
#[inline(always)]
pub(super) fn copy_padded_key(
    dst: &mut [u8],
    pos: usize,
    src: &[u8],
    ks: usize,
    kl: usize,
) -> usize {
    if kl <= 16 {
        if let (Some(s), Some(d)) = (src.get(ks..ks + 16), dst.get_mut(pos..pos + 16)) {
            d.copy_from_slice(s);
            return pos + kl;
        }
    } else if kl <= 32
        && let (Some(s), Some(d)) = (src.get(ks..ks + 32), dst.get_mut(pos..pos + 32))
    {
        d.copy_from_slice(s);
        return pos + kl;
    }
    if let (Some(s), Some(d)) = (src.get(ks..ks + kl), dst.get_mut(pos..pos + kl)) {
        d.copy_from_slice(s);
    }
    pos + kl
}
#[inline(always)]
pub(super) fn write_i32_to_buf(dst: &mut [u8], pos: usize, value: i32) -> usize {
    if (0..10).contains(&value) {
        dst[pos] = b'0' + value as u8;
        return pos + 1;
    }
    if (10..100).contains(&value) {
        let i = (value as usize) * 2;
        dst[pos] = DIGITS2[i];
        dst[pos + 1] = DIGITS2[i + 1];
        return pos + 2;
    }
    if (100..1000).contains(&value) {
        let hi = (value / 100) as u8;
        let r = (value % 100) as usize * 2;
        dst[pos] = b'0' + hi;
        dst[pos + 1] = DIGITS2[r];
        dst[pos + 2] = DIGITS2[r + 1];
        return pos + 3;
    }
    write_i32_rest_to_buf(dst, pos, value)
}
#[inline(never)]
pub(super) fn write_i32_rest_to_buf(dst: &mut [u8], pos: usize, value: i32) -> usize {
    let mut buf = [0u8; 12];
    let neg = value < 0;
    let mut n = value.unsigned_abs();
    let mut at = 12;
    while n >= 100 {
        let r = (n % 100) as usize * 2;
        at -= 2;
        buf[at] = DIGITS2[r];
        buf[at + 1] = DIGITS2[r + 1];
        n /= 100;
    }
    if n >= 10 {
        let r = n as usize * 2;
        at -= 2;
        buf[at] = DIGITS2[r];
        buf[at + 1] = DIGITS2[r + 1];
    } else {
        at -= 1;
        buf[at] = b'0' + n as u8;
    }
    if neg {
        at -= 1;
        buf[at] = b'-';
    }
    let len = 12 - at;
    dst[pos..pos + len].copy_from_slice(&buf[at..]);
    pos + len
}
#[inline(never)]
pub(super) fn write_u64_to_buf(dst: &mut [u8], pos: usize, mut value: u64) -> usize {
    let mut buf = [0u8; 20];
    let mut at = 20;
    while value >= 100 {
        let r = (value % 100) as usize * 2;
        at -= 2;
        buf[at] = DIGITS2[r];
        buf[at + 1] = DIGITS2[r + 1];
        value /= 100;
    }
    if value >= 10 {
        let r = value as usize * 2;
        at -= 2;
        buf[at] = DIGITS2[r];
        buf[at + 1] = DIGITS2[r + 1];
    } else {
        at -= 1;
        buf[at] = b'0' + value as u8;
    }
    let len = 20 - at;
    dst[pos..pos + len].copy_from_slice(&buf[at..]);
    pos + len
}
#[inline]
pub(super) fn write_f64_to_buf(dst: &mut [u8], pos: usize, value: f64) -> usize {
    if !value.is_finite() {
        dst[pos..pos + 4].copy_from_slice(b"null");
        return pos + 4;
    }
    if value == 0.0 {
        dst[pos] = b'0';
        return pos + 1;
    }
    let abs = value.abs();
    if abs < 1_000_000_000.0 {
        let scaled = value * 8.0;
        if scaled == scaled.trunc() {
            let mut at = pos;
            if value.is_sign_negative() {
                dst[at] = b'-';
                at += 1;
            }
            let mag = scaled.abs() as u64;
            at = write_i32_to_buf(dst, at, (mag >> 3) as i32);
            let s = FRAC_EIGHTHS[(mag & 7) as usize];
            if !s.is_empty() {
                dst[at..at + s.len()].copy_from_slice(s);
                at += s.len();
            }
            return at;
        }
    } else if abs < 9_007_199_254_740_992.0 && value == value.trunc() {
        let mut at = pos;
        if value.is_sign_negative() {
            dst[at] = b'-';
            at += 1;
        }
        return write_u64_to_buf(dst, at, abs as u64);
    }
    write_f64_ryu_to_buf(dst, pos, value)
}
#[inline(never)]
fn write_f64_ryu_to_buf(dst: &mut [u8], pos: usize, value: f64) -> usize {
    let mut b = ryu_js::Buffer::new();
    let t = b.format_finite(value).as_bytes();
    dst[pos..pos + t.len()].copy_from_slice(t);
    pos + t.len()
}
#[inline(always)]
pub(super) fn write_quoted_words_cur(
    dst: &mut [u8],
    pos: usize,
    w0: u64,
    w1: u64,
    len: usize,
) -> usize {
    dst[pos] = b'"';
    dst[pos + 1..pos + 9].copy_from_slice(&w0.to_le_bytes());
    if len > 8 {
        dst[pos + 9..pos + 13].copy_from_slice(&(w1 as u32).to_le_bytes());
    }
    dst[pos + 1 + len] = b'"';
    pos + len + 2
}
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(super) fn write_ascii_json_fused(out: &mut JsonBuf, bytes: &[u8]) {
    use core::arch::wasm32::{
        i8x16_bitmask, i8x16_eq, u8x16_lt, u8x16_splat, u64x2, v128_any_true, v128_or,
    };
    let Some((dst, mut pos)) = out.ensure_ascii_room(bytes.len() + 2) else {
        write_ascii_json_chunked(out, bytes);
        return;
    };
    dst[pos] = b'"';
    pos += 1;
    let (s20, sq, sb) = (u8x16_splat(0x20), u8x16_splat(b'"'), u8x16_splat(b'\\'));
    let mut offset = 0usize;
    while offset + 16 <= bytes.len() {
        let c = &bytes[offset..offset + 16];
        let lo = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        let hi = u64::from_le_bytes([c[8], c[9], c[10], c[11], c[12], c[13], c[14], c[15]]);
        let v = u64x2(lo, hi);
        let bad = v128_or(u8x16_lt(v, s20), v128_or(i8x16_eq(v, sq), i8x16_eq(v, sb)));
        if v128_any_true(bad) {
            let k = i8x16_bitmask(bad).trailing_zeros() as usize;
            dst[pos..pos + k].copy_from_slice(&bytes[offset..offset + k]);
            pos += k;
            out.set_pos(pos);
            finish_ascii_escaped(out, &bytes[offset + k..]);
            return;
        }
        dst[pos..pos + 16].copy_from_slice(c);
        pos += 16;
        offset += 16;
    }
    while offset < bytes.len() {
        let b = bytes[offset];
        if b == b'"' || b == b'\\' || b < 0x20 {
            out.set_pos(pos);
            finish_ascii_escaped(out, &bytes[offset..]);
            return;
        }
        dst[pos] = b;
        pos += 1;
        offset += 1;
    }
    dst[pos] = b'"';
    out.set_pos(pos + 1);
}
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
pub(super) fn write_ascii_json_fused(out: &mut JsonBuf, bytes: &[u8]) {
    if find_json_special_ascii(bytes, 0) == bytes.len() {
        out.push_quoted_ascii(bytes);
        return;
    }
    out.push_ascii_byte(b'"');
    finish_ascii_escaped(out, bytes);
}
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fn write_ascii_json_chunked(out: &mut JsonBuf, bytes: &[u8]) {
    out.push_ascii_byte(b'"');
    finish_ascii_escaped(out, bytes);
}
fn finish_ascii_escaped(out: &mut JsonBuf, bytes: &[u8]) {
    write_escaped::<JsonBuf, true>(out, bytes);
    out.push_ascii_byte(b'"');
}
pub(super) fn is_plain_ordinary(h: &ObjHeader, op: Option<ObjectId>, opp: bool) -> bool {
    h.kind == ObjectKind::Ordinary
        && h.aux_u32 == 0
        && (h.flags & FLAG_CALLABLE) == 0
        && h.shape.is_dynamic()
        && h.elements.is_none()
        && h.proto == op
        && opp
}
pub(super) fn rem_budget(layout: &JsonPlainLayout, next: usize, len: usize) -> usize {
    let key = match layout.entries.get(next) {
        Some(e) => layout.key_bytes_len as usize - e.0 as usize,
        None => 0,
    };
    key + (len - next) * 24 + 32
}

#[inline(always)]
pub(super) fn write_scalar_cur(
    cur: &mut [u8],
    pos: usize,
    value: Value,
    ctx: &Ctx<'_>,
) -> Option<usize> {
    if value.is_i32() {
        return Some(write_i32_to_buf(cur, pos, value.as_i32_unchecked()));
    }
    if let Some(sid) = value.as_string() {
        if !sid.is_gc_managed() {
            if sid == StringId::EMPTY {
                cur[pos] = b'"';
                cur[pos + 1] = b'"';
                return Some(pos + 2);
            }
            if sid.0 <= 128 {
                let byte = (sid.0 - 1) as u8;
                if byte >= 0x20 && byte != b'"' && byte != b'\\' {
                    cur[pos] = b'"';
                    cur[pos + 1] = byte;
                    cur[pos + 2] = b'"';
                    return Some(pos + 3);
                }
            }
            return None;
        }
        if let Some(data) = ctx.heap.strings.get(sid)
            && let Some((w0, w1, len)) = data.short_words()
            && short_ascii_clean(w0, w1, len)
        {
            return Some(write_quoted_words_cur(cur, pos, w0, w1, usize::from(len)));
        }
        return None;
    }
    if value.is_f64() {
        return Some(write_f64_to_buf(cur, pos, value.as_f64_unchecked()));
    }
    if let Some(flag) = value.as_bool() {
        let t: &[u8] = if flag { b"true" } else { b"false" };
        cur[pos..pos + t.len()].copy_from_slice(t);
        return Some(pos + t.len());
    }
    if value.is_null() {
        cur[pos..pos + 4].copy_from_slice(b"null");
        return Some(pos + 4);
    }
    None
}
pub(super) fn inline_value_ok(value: Value, ctx: &Ctx<'_>) -> bool {
    if value.is_i32()
        || value.is_bool()
        || value.is_null()
        || value.is_undefined()
        || value.is_symbol()
    {
        return true;
    }
    let Some(sid) = value.as_string() else {
        return false;
    };
    if !sid.is_gc_managed() {
        return sid == StringId::EMPTY
            || (sid.0 <= 128 && {
                let byte = (sid.0 - 1) as u8;
                byte >= 0x20 && byte != b'"' && byte != b'\\'
            });
    }
    ctx.heap
        .strings
        .get(sid)
        .and_then(|d| d.short_words())
        .is_some_and(|(w0, w1, len)| short_ascii_clean(w0, w1, len))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::string::JsStringData;

    #[test]
    fn direct_copy_lengths_and_scratch_reuse_preserve_ascii_and_latin1() {
        let mut arena = StringArena::new();
        let mut buf = JsonBuf::from_scratch(Vec::new());
        buf.push_ascii(&[b'x'; 120]);
        let (id1, scratch) = buf.finish(&mut arena);
        assert_eq!(scratch.len(), 256);
        assert!(arena.is_ascii(id1));
        assert_eq!(arena.to_rust_string_lossy(id1), "x".repeat(120));

        let mut buf = JsonBuf::from_scratch(scratch);
        buf.push_ascii(b"0123456789");
        let (id2, mut scratch) = buf.finish(&mut arena);
        assert_eq!(scratch.len(), 256);
        assert!(arena.is_ascii(id2));
        assert_eq!(arena.to_rust_string_lossy(id2), "0123456789");

        for &len in &[0, 1, 2, 3, 4, 5, 7, 8, 9, 15, 16, 25, 63, 64, 65, 100] {
            let expected: Vec<u8> = (0..len).map(|i| b'a' + (i % 26) as u8).collect();
            let mut buf = JsonBuf::from_scratch(scratch);
            buf.push_ascii(&expected);
            let (id, returned) = buf.finish(&mut arena);
            scratch = returned;
            assert_eq!(scratch.len(), 256);
            assert!(arena.is_ascii(id));
            assert_eq!(arena.as_latin1(id), Some(expected.as_slice()));
        }

        for &len in &[1usize, 4, 8, 9, 16, 64, 65, 100] {
            let ascii_src: Vec<u8> = (0..len).map(|i| b'a' + (i % 26) as u8).collect();
            let mut buf = JsonBuf::from_scratch(scratch);
            buf.push_latin1(&ascii_src);
            let (id, returned) = buf.finish(&mut arena);
            scratch = returned;
            assert!(arena.is_ascii(id));
            assert_eq!(arena.as_latin1(id), Some(ascii_src.as_slice()));

            let mut latin_src = ascii_src;
            latin_src[len - 1] = 0xE9;
            let mut buf = JsonBuf::from_scratch(scratch);
            buf.push_latin1(&latin_src);
            let (id, returned) = buf.finish(&mut arena);
            scratch = returned;
            assert!(!arena.is_ascii(id));
            let expected_units: Vec<u16> = latin_src.iter().map(|&b| u16::from(b)).collect();
            assert_eq!(arena.code_units(id), expected_units);
        }

        let exact_4096 = vec![b'k'; 4096];
        let mut buf = JsonBuf::from_scratch(scratch);
        buf.push_ascii(&exact_4096);
        let (id4096, scratch) = buf.finish(&mut arena);
        assert_eq!(scratch.len(), 4096);
        assert!(arena.is_ascii(id4096));
        assert_eq!(arena.as_latin1(id4096), Some(exact_4096.as_slice()));

        let over_4096 = vec![b'm'; 4097];
        let mut buf = JsonBuf::from_scratch(scratch);
        buf.push_ascii(&over_4096);
        let (id4097, empty) = buf.finish(&mut arena);
        assert!(empty.is_empty());
        assert!(arena.is_ascii(id4097));
        assert!(matches!(
            arena.get(id4097),
            Some(JsStringData::Latin1 { .. })
        ));
        assert_eq!(arena.as_latin1(id4097), Some(over_4096.as_slice()));

        let mut reusable = JsonBuf::default();
        reusable.push_ascii(b"ok");
        assert!(reusable.into_reusable_buf().is_some());
    }

    #[test]
    fn chunked_adopt_latin1_and_utf16_widening_boundaries() {
        let mut arena = StringArena::new();

        let mut buf = JsonBuf::default();
        buf.push_ascii(&vec![b'a'; CHUNK_BYTES]);
        buf.push_ascii(&[b'b'; 10]);
        let (id, empty) = buf.finish(&mut arena);
        assert!(empty.is_empty());
        assert!(arena.is_ascii(id));
        assert_eq!(arena.len(id), (CHUNK_BYTES + 10) as u32);
        let Some(JsStringData::Rope { left, right, .. }) = arena.get(id) else {
            panic!("expected chunked rope");
        };
        let (left, right) = (*left, *right);
        assert!(matches!(arena.get(left), Some(JsStringData::Latin1 { .. })));
        assert!(matches!(
            arena.get(right),
            Some(JsStringData::AsciiShort { .. } | JsStringData::AsciiLong { .. })
        ));
        let mut expected = vec![b'a'; CHUNK_BYTES];
        expected.extend_from_slice(&[b'b'; 10]);
        assert_eq!(arena.as_latin1(id), Some(expected.as_slice()));

        let mut buf = JsonBuf::default();
        buf.push_ascii(&vec![b'a'; CHUNK_BYTES]);
        buf.push_latin1(&[b'b'; 99]);
        buf.push_byte(0xE9);
        let (id, empty) = buf.finish(&mut arena);
        assert!(empty.is_empty());
        assert!(!arena.is_ascii(id));
        let Some(JsStringData::Rope { left, right, .. }) = arena.get(id) else {
            panic!("expected mixed chunked rope");
        };
        let (left, right) = (*left, *right);
        assert!(arena.is_ascii(left));
        assert!(!arena.is_ascii(right));
        let units = arena.code_units(id);
        assert_eq!(units.len(), CHUNK_BYTES + 100);
        assert_eq!(units[0], u16::from(b'a'));
        assert_eq!(units[CHUNK_BYTES], u16::from(b'b'));
        assert_eq!(units[CHUNK_BYTES + 99], 0xE9);

        let mut chunked_drop = JsonBuf::default();
        chunked_drop.push_ascii(&vec![b'a'; CHUNK_BYTES + 1]);
        assert!(chunked_drop.into_reusable_buf().is_none());

        let mut seed = JsonBuf::default();
        seed.push_ascii(&[b'z'; 200]);
        let (_, scratch) = seed.finish(&mut arena);

        let mut wide = JsonBuf::from_scratch(scratch.clone());
        wide.push_ascii(b"ab");
        wide.push_utf16(&[0x2603]);
        wide.push_ascii(&[]);
        wide.push_latin1(&[]);
        wide.push_ascii_byte(b'!');
        wide.push_ascii(b"ok");
        wide.push_latin1(&[0xE9]);
        let (wide_id, empty) = wide.finish(&mut arena);
        assert!(empty.is_empty());
        assert_eq!(
            arena.code_units(wide_id),
            [
                u16::from(b'a'),
                u16::from(b'b'),
                0x2603,
                u16::from(b'!'),
                u16::from(b'o'),
                u16::from(b'k'),
                0xE9,
            ]
        );

        let mut wide_drop = JsonBuf::from_scratch(scratch.clone());
        wide_drop.push_utf16(&[0x2603]);
        assert!(wide_drop.into_reusable_buf().is_none());

        let mut lossy = JsonBuf::from_scratch(scratch);
        lossy.push_ascii(b"hi");
        assert_eq!(lossy.into_lossy_string(), "hi");

        let mut chunked_lossy = JsonBuf::default();
        chunked_lossy.push_ascii(&vec![b'a'; CHUNK_BYTES]);
        chunked_lossy.push_ascii(b"xyz");
        let text = chunked_lossy.into_lossy_string();
        assert_eq!(text.len(), CHUNK_BYTES + 3);
        assert!(text.ends_with("aaaxyz"));
    }

    #[test]
    fn json_stringify_scratch_reuse_and_restringify_chunked_output() {
        let mut engine = crate::Engine::new().expect("engine");
        let out = engine
            .eval_value(
                r#"(function () {
                    const longObj = JSON.stringify({
                        longKeyNameForScratchReuse: "v".repeat(140),
                        n: 42
                    });
                    const omitted = JSON.stringify(undefined);
                    const small = JSON.stringify({ a: 1, b: [1, 2, 3], c: "text" });
                    const big = JSON.stringify({ s: "a".repeat(600000) });
                    const re = JSON.stringify({ b: big });
                    const round = JSON.parse(JSON.parse(re).b).s.length;
                    return [
                        big.length,
                        re.length,
                        round,
                        small,
                        longObj.length,
                        String(omitted)
                    ].join("|");
                })()"#,
            )
            .expect("stringify roundtrip");
        let id = out.as_string().expect("string");
        assert_eq!(
            engine.realm().vm.heap.strings.to_rust_string_lossy(id),
            r#"600008|600020|600000|{"a":1,"b":[1,2,3],"c":"text"}|180|undefined"#
        );

        let re_val = engine
            .eval_value(r#"JSON.stringify({ b: JSON.stringify({ s: "a".repeat(600000) }) })"#)
            .expect("restringify");
        let re_id = re_val.as_string().expect("re string");
        assert!(engine.realm().vm.heap.strings.is_ascii(re_id));
        assert_eq!(engine.realm().vm.heap.strings.len(re_id), 600_020);

        for &prefix_len in &[0usize, 7, 8, 63, 64, 99] {
            let source =
                format!(r#"JSON.stringify({{ k: "a".repeat({prefix_len}) + "\u00e9" }})"#,);
            let val = engine.eval_value(&source).expect("latin1 stringify");
            let sid = val.as_string().expect("latin1 id");
            assert!(!engine.realm().vm.heap.strings.is_ascii(sid));
            let expected = format!("{{\"k\":\"{}\u{e9}\"}}", "a".repeat(prefix_len));
            assert_eq!(
                engine.realm().vm.heap.strings.to_rust_string_lossy(sid),
                expected
            );
        }
    }

    #[test]
    fn wide_mode_enforces_string_limit_and_stops_writes() {
        let mut buf = JsonBuf::default().with_limit(1024);
        buf.push_utf16(&[0x3042]);
        assert!(buf.is_wide());
        let chunk = vec![0x3042u16; 512];
        for _ in 0..3 {
            buf.push_utf16(&chunk);
        }
        assert!(buf.is_failed());
        let error = buf.check_js().expect_err("wide limit");
        assert_eq!(error.kind, crate::error::ErrorKind::RangeError);
        assert_eq!(error.message, "Invalid string length");
        buf.push_byte_slow(b'x');
        buf.push_bytes_slow(b"more");
        assert!(buf.is_failed());
        assert!(buf.into_reusable_buf().is_none());

        let mut wide_bytes = JsonBuf::default().with_limit(1024);
        wide_bytes.push_utf16(&[0x3042]);
        let ascii_chunk = vec![b'a'; 512];
        for _ in 0..3 {
            wide_bytes.push_bytes_slow(&ascii_chunk);
        }
        assert!(wide_bytes.is_failed());
        assert!(wide_bytes.check_js().is_err());

        let mut latin_to_wide = JsonBuf::default().with_limit(1024);
        latin_to_wide.push_ascii(&vec![b'a'; 1024]);
        assert!(!latin_to_wide.is_failed());
        latin_to_wide.push_utf16(&[0x3042]);
        assert!(latin_to_wide.is_failed());
        assert!(latin_to_wide.check_js().is_err());
    }

    #[test]
    fn json_stringify_reports_catchable_range_error_at_arena_limit() {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.heap.strings.set_max_string_units(16);
        let caught = engine
            .eval_script(
                r#"(function(){try{JSON.stringify({a:'xxxxxxxxxxxxxxxxxxxx'});return 'no error'}catch(e){return (e instanceof RangeError)+'|'+e.message}})()"#,
            )
            .expect("eval");
        assert_eq!(caught, "true|Invalid string length");
        let ok = engine
            .eval_script(r#"JSON.stringify({a:'xxxxxxxx'})"#)
            .expect("within limit");
        assert_eq!(ok, r#"{"a":"xxxxxxxx"}"#);
    }
}
