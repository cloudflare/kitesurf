// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use smallvec::SmallVec;

use crate::string::{SHORT_ASCII, StringArena};
use crate::value::StringId;

const CHUNK_BYTES: usize = 512 * 1024;

pub(super) struct JsonBuf {
    cur: Vec<u8>,
    #[allow(clippy::box_collection)]
    chunks: Option<Box<Vec<Vec<u8>>>>,
    wide: Option<Vec<u16>>,
    ascii: bool,
}

impl Default for JsonBuf {
    fn default() -> Self {
        Self::from_scratch(Vec::new())
    }
}

impl JsonBuf {
    #[rustfmt::skip]
    pub(super) fn from_scratch(mut cur: Vec<u8>) -> Self {
        cur.clear();
        Self { cur, chunks: None, wide: None, ascii: true }
    }

    pub(super) fn into_reusable_buf(self) -> Option<Vec<u8>> {
        self.chunks.is_none().then_some(self.cur)
    }

    #[inline(always)]
    pub(super) fn push_ascii_byte(&mut self, byte: u8) {
        debug_assert!(byte < 0x80);
        if self.wide.is_none() && self.cur.len() < self.cur.capacity() {
            self.cur.push(byte);
            return;
        }
        self.push_byte_slow(byte);
    }

    #[inline(always)]
    pub(super) fn push_ascii(&mut self, bytes: &[u8]) {
        debug_assert!(bytes.is_ascii());
        if self.wide.is_none() && bytes.len() <= self.cur.capacity() - self.cur.len() {
            self.cur.extend_from_slice(bytes);
            return;
        }
        self.push_bytes_slow(bytes);
    }

    #[inline(always)]
    pub(super) fn push_latin1(&mut self, bytes: &[u8]) {
        if self.ascii && !bytes.is_ascii() {
            self.ascii = false;
        }
        if self.wide.is_none() && bytes.len() <= self.cur.capacity() - self.cur.len() {
            self.cur.extend_from_slice(bytes);
            return;
        }
        self.push_bytes_slow(bytes);
    }

    #[inline(always)]
    pub(super) fn push_byte(&mut self, byte: u8) {
        if byte >= 0x80 {
            self.ascii = false;
        }
        if self.wide.is_none() && self.cur.len() < self.cur.capacity() {
            self.cur.push(byte);
            return;
        }
        self.push_byte_slow(byte);
    }

    #[inline]
    pub(super) fn mark_non_ascii(&mut self) {
        self.ascii = false;
    }

    pub(super) fn push_utf16(&mut self, units: &[u16]) {
        if let Some(wide) = self.wide.as_mut() {
            wide.extend_from_slice(units);
            return;
        }
        self.push_utf16_slow(units);
    }

    #[cold]
    #[inline(never)]
    fn flush_chunk(&mut self) {
        if self.cur.is_empty() {
            return;
        }
        // Pre-sizing the next chunk to `CHUNK_BYTES` avoids 256->512 KiB doubling peaks
        // while prior chunks are live, matching `string/chunks.rs`.
        let fresh = Vec::with_capacity(CHUNK_BYTES);
        let full = core::mem::replace(&mut self.cur, fresh);
        self.chunks
            .get_or_insert_with(|| Box::new(Vec::new()))
            .push(full);
    }

    #[cold]
    #[inline(never)]
    fn reserve_cur(&mut self, extra: usize) {
        let len = self.cur.len();
        let needed = len + extra;
        let target = needed
            .max(self.cur.capacity().saturating_mul(2))
            .clamp(256, CHUNK_BYTES);
        if target > self.cur.capacity() {
            self.cur.reserve_exact(target - len);
        }
    }

    #[cold]
    #[inline(never)]
    fn push_byte_slow(&mut self, byte: u8) {
        if let Some(wide) = self.wide.as_mut() {
            wide.push(u16::from(byte));
            return;
        }
        if self.cur.len() >= CHUNK_BYTES {
            self.flush_chunk();
        }
        if self.cur.len() == self.cur.capacity() {
            self.reserve_cur(1);
        }
        self.cur.push(byte);
    }

    #[cold]
    #[inline(never)]
    fn push_bytes_slow(&mut self, mut bytes: &[u8]) {
        if let Some(wide) = self.wide.as_mut() {
            wide.extend(bytes.iter().map(|&byte| u16::from(byte)));
            return;
        }
        while !bytes.is_empty() {
            if self.cur.len() >= CHUNK_BYTES {
                self.flush_chunk();
            }
            let room = CHUNK_BYTES - self.cur.len();
            let want = bytes.len().min(room);
            if self.cur.capacity() - self.cur.len() < want {
                self.reserve_cur(want);
            }
            let take = want.min(self.cur.capacity() - self.cur.len());
            self.cur.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
        }
    }

    #[cold]
    #[inline(never)]
    fn push_utf16_slow(&mut self, units: &[u16]) {
        let mut wide = Vec::new();
        if let Some(chunks) = self.chunks.take() {
            for chunk in chunks.iter() {
                wide.extend(chunk.iter().map(|&byte| u16::from(byte)));
            }
        }
        wide.extend(self.cur.iter().map(|&byte| u16::from(byte)));
        wide.extend_from_slice(units);
        self.cur = Vec::new();
        self.wide = Some(wide);
    }

    pub(super) fn finish(mut self, strings: &mut StringArena) -> (StringId, Vec<u8>) {
        if let Some(units) = self.wide.take() {
            return (strings.intern_utf16(&units), Vec::new());
        }
        if let Some(chunks) = self.chunks.take() {
            let mut ids: SmallVec<[StringId; 32]> = SmallVec::with_capacity(chunks.len() + 1);
            for chunk in *chunks {
                if !chunk.is_empty() {
                    ids.push(adopt_chunk(strings, chunk, self.ascii));
                }
            }
            if !self.cur.is_empty() {
                ids.push(adopt_chunk(strings, self.cur, self.ascii));
            }
            return (join_balanced(strings, &ids), Vec::new());
        }
        if self.cur.len() <= 256 {
            let id = if self.ascii {
                strings.intern_ascii(&self.cur)
            } else {
                strings.intern_latin1(&self.cur)
            };
            return (id, self.cur);
        }
        let id = if self.ascii && self.cur.len() > SHORT_ASCII {
            strings.adopt_ascii(self.cur)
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
            out.extend(self.cur.iter().map(|&byte| char::from(byte)));
            return out;
        }
        self.cur.iter().map(|&byte| char::from(byte)).collect()
    }
}

fn adopt_chunk(strings: &mut StringArena, chunk: Vec<u8>, ascii: bool) -> StringId {
    if ascii {
        if chunk.len() > SHORT_ASCII {
            strings.adopt_ascii(chunk)
        } else {
            strings.intern_ascii(&chunk)
        }
    } else {
        strings.adopt_latin1(chunk)
    }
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
