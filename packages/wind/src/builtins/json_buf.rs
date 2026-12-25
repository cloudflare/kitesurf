// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use smallvec::SmallVec;

use crate::string::{StringArena, copy_slice_no_bulk, copy_up_to_8};
use crate::value::StringId;

const CHUNK_BYTES: usize = 512 * 1024;
const INLINE_COPY_MAX: usize = 8;
const NO_BULK_COPY_MAX: usize = 64;

pub(super) struct JsonBuf {
    cur: Vec<u8>,
    pos: usize,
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
    pub(super) fn from_scratch(cur: Vec<u8>) -> Self {
        Self {
            cur,
            pos: 0,
            chunks: None,
            wide: None,
            ascii: true,
        }
    }

    pub(super) fn into_reusable_buf(self) -> Option<Vec<u8>> {
        (self.wide.is_none() && self.chunks.is_none()).then_some(self.cur)
    }

    // Unoptimized tests recurse 512 levels through JSON layout writes, so forcing inlining under
    // `debug_assertions` bloats their frames past the test stack limit.
    #[cfg_attr(not(debug_assertions), inline(always))]
    pub(super) fn push_ascii_byte(&mut self, byte: u8) {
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
    pub(super) fn push_ascii(&mut self, bytes: &[u8]) {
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
        if self.pos == 0 {
            return;
        }
        self.cur.truncate(self.pos);
        // Pre-sizing the next chunk to `CHUNK_BYTES` avoids 256->512 KiB doubling peaks
        // while prior chunks are live, matching `string/chunks.rs`.
        let fresh = vec![0u8; CHUNK_BYTES];
        let full = core::mem::replace(&mut self.cur, fresh);
        self.pos = 0;
        self.chunks
            .get_or_insert_with(|| Box::new(Vec::new()))
            .push(full);
    }

    #[cold]
    #[inline(never)]
    fn reserve_cur(&mut self, extra: usize) {
        let needed = self.pos + extra;
        let target = needed
            .max(self.cur.len().saturating_mul(2))
            .clamp(256, CHUNK_BYTES);
        if target > self.cur.len() {
            if target > self.cur.capacity() {
                self.cur.reserve_exact(target - self.cur.len());
            }
            self.cur.resize(target, 0);
        }
    }

    #[cold]
    #[inline(never)]
    fn push_byte_slow(&mut self, byte: u8) {
        if let Some(wide) = self.wide.as_mut() {
            wide.push(u16::from(byte));
            return;
        }
        if self.pos >= CHUNK_BYTES {
            self.flush_chunk();
        }
        if self.pos == self.cur.len() {
            self.reserve_cur(1);
        }
        self.cur[self.pos] = byte;
        self.pos += 1;
    }

    #[cold]
    #[inline(never)]
    fn push_latin1_slow(&mut self, bytes: &[u8]) {
        if self.ascii && !bytes.is_ascii() {
            self.ascii = false;
        }
        self.push_bytes_slow(bytes);
    }

    #[cold]
    #[inline(never)]
    fn push_bytes_slow(&mut self, mut bytes: &[u8]) {
        if let Some(wide) = self.wide.as_mut() {
            wide.extend(bytes.iter().map(|&byte| u16::from(byte)));
            return;
        }
        while !bytes.is_empty() {
            if self.pos >= CHUNK_BYTES {
                self.flush_chunk();
            }
            let room = CHUNK_BYTES - self.pos;
            let want = bytes.len().min(room);
            if self.cur.len() - self.pos < want {
                self.reserve_cur(want);
            }
            let take = want.min(self.cur.len() - self.pos);
            let end = self.pos + take;
            self.cur[self.pos..end].copy_from_slice(&bytes[..take]);
            self.pos = end;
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
        wide.extend(self.cur[..self.pos].iter().map(|&byte| u16::from(byte)));
        wide.extend_from_slice(units);
        self.cur = Vec::new();
        self.pos = 0;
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
        if self.pos <= 256 {
            let id = if self.ascii {
                strings.intern_known_ascii(&self.cur[..self.pos])
            } else {
                strings.intern_latin1(&self.cur[..self.pos])
            };
            return (id, self.cur);
        }
        self.cur.truncate(self.pos);
        let id = if self.ascii {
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
fn copy_ascii_up_to_8(mut dst: &mut [u8], mut src: &[u8]) {
    if let Some((s, _)) = src.split_first_chunk::<8>() {
        if let Some((d, _)) = dst.split_first_chunk_mut::<8>() {
            *d = *s;
        }
        return;
    }
    if let Some((s, st)) = src.split_first_chunk::<4>() {
        if let Some((d, dt)) = core::mem::take(&mut dst).split_first_chunk_mut::<4>() {
            *d = *s;
            dst = dt;
        }
        src = st;
    }
    if let Some((s, st)) = src.split_first_chunk::<2>() {
        if let Some((d, dt)) = core::mem::take(&mut dst).split_first_chunk_mut::<2>() {
            *d = *s;
            dst = dt;
        }
        src = st;
    }
    if let (Some(&b), Some(d)) = (src.first(), dst.first_mut()) {
        *d = b;
    }
}

#[inline(never)]
fn copy_ascii_9_to_64(mut dst: &mut [u8], mut src: &[u8]) {
    while let Some((s, st)) = src.split_first_chunk::<8>() {
        let Some((d, dt)) = core::mem::take(&mut dst).split_first_chunk_mut::<8>() else {
            break;
        };
        *d = *s;
        src = st;
        dst = dt;
    }
    if let Some((s, st)) = src.split_first_chunk::<4>() {
        if let Some((d, dt)) = core::mem::take(&mut dst).split_first_chunk_mut::<4>() {
            *d = *s;
            dst = dt;
        }
        src = st;
    }
    if let Some((s, st)) = src.split_first_chunk::<2>() {
        if let Some((d, dt)) = core::mem::take(&mut dst).split_first_chunk_mut::<2>() {
            *d = *s;
            dst = dt;
        }
        src = st;
    }
    if let (Some(&b), Some(d)) = (src.first(), dst.first_mut()) {
        *d = b;
    }
}

#[inline(always)]
fn copy_ascii_inline(dst: &mut [u8], src: &[u8]) {
    if src.len() <= INLINE_COPY_MAX {
        copy_ascii_up_to_8(dst, src);
    } else if src.len() <= NO_BULK_COPY_MAX {
        copy_ascii_9_to_64(dst, src);
    } else {
        dst.copy_from_slice(src);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::string::StringKind;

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

        let exact_256 = vec![b'k'; 256];
        let mut buf = JsonBuf::from_scratch(scratch);
        buf.push_ascii(&exact_256);
        let (id256, scratch) = buf.finish(&mut arena);
        assert_eq!(scratch.len(), 256);
        assert!(arena.is_ascii(id256));
        assert_eq!(arena.as_latin1(id256), Some(exact_256.as_slice()));

        let over_256 = vec![b'm'; 257];
        let mut buf = JsonBuf::from_scratch(scratch);
        buf.push_ascii(&over_256);
        let (id257, empty) = buf.finish(&mut arena);
        assert!(empty.is_empty());
        assert!(arena.is_ascii(id257));
        assert!(matches!(
            arena.get(id257).map(|data| &data.kind),
            Some(StringKind::Ascii(_))
        ));
        assert_eq!(arena.as_latin1(id257), Some(over_256.as_slice()));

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
        let Some(StringKind::Rope { left, right, .. }) =
            arena.get(id).map(|data| &data.kind).cloned()
        else {
            panic!("expected chunked rope");
        };
        assert!(matches!(
            arena.get(left).map(|data| &data.kind),
            Some(StringKind::Latin1(_))
        ));
        assert!(matches!(
            arena.get(right).map(|data| &data.kind),
            Some(StringKind::Ascii(_))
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
        let Some(StringKind::Rope { left, right, .. }) =
            arena.get(id).map(|data| &data.kind).cloned()
        else {
            panic!("expected mixed chunked rope");
        };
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
}
