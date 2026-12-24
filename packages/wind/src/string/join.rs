// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Direct ASCII addition-chain joins that write straight into the final heap buffer.
//! Avoids staging through `self.scratch` and redundant `from_utf8` checks on known ASCII.

use super::super::ascii::SHORT;
use super::super::{StringArena, StringKind};
use super::{SHORT_TEMPLATE, chunks};
use crate::value::{StringId, Value};

/// Copies `src` into `dst` (same length) using fixed-width chunks without ASCII scanning.
/// Keeps short copies inline without the high-bit mask used by `chunks::copy_slice_no_bulk`.
fn copy_no_bulk(mut dst: &mut [u8], mut src: &[u8]) {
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

impl StringArena {
    /// Joins the parts of an addition chain when all are short ASCII primitives.
    /// Falls back to `join_add_slow` for longer text or any other kind of value.
    pub(crate) fn join_add_fast(&mut self, parts: &[Value]) -> Option<StringId> {
        if let [a, b, c] = *parts
            && let Some(id) = self.try_join_add_3(a, b, c)
        {
            return Some(id);
        }
        self.join_add_scratch(parts)
    }

    #[inline(always)]
    fn flat_ascii_bytes(&self, value: Value) -> Option<&[u8]> {
        let id = value.as_string()?;
        if !id.is_gc_managed() {
            return Self::static_latin1(id);
        }
        let data = self.get(id)?;
        match &data.kind {
            StringKind::Ascii(text) => Some(text.as_bytes()),
            StringKind::Latin1(bytes) if data.traits.is_ascii() => Some(bytes),
            _ => None,
        }
    }

    fn try_join_add_3(&mut self, a: Value, b: Value, c: Value) -> Option<StringId> {
        let (sa, sb, sc) = (
            self.flat_ascii_bytes(a)?,
            self.flat_ascii_bytes(b)?,
            self.flat_ascii_bytes(c)?,
        );
        let total = sa.len() + sb.len() + sc.len();
        if total > SHORT_TEMPLATE {
            return None;
        }
        if total == 0 {
            return Some(StringId::EMPTY);
        }
        if total <= SHORT {
            let mut buf = [0u8; SHORT];
            let a_len = sa.len();
            let ab_len = a_len + sb.len();
            copy_no_bulk(&mut buf[..a_len], sa);
            copy_no_bulk(&mut buf[a_len..ab_len], sb);
            copy_no_bulk(&mut buf[ab_len..total], sc);
            return Some(self.finish_short_buf(buf, total));
        }
        let mut out = vec![0u8; total].into_boxed_slice();
        let (first, rest) = out.split_at_mut(sa.len());
        let (second, third) = rest.split_at_mut(sb.len());
        copy_no_bulk(first, sa);
        copy_no_bulk(second, sb);
        copy_no_bulk(third, sc);
        Some(self.alloc_with_ascii(StringKind::Latin1(out), true))
    }

    #[inline(never)]
    fn join_add_scratch(&mut self, parts: &[Value]) -> Option<StringId> {
        let mut scratch = core::mem::take(&mut self.scratch);
        if scratch.len() < SHORT_TEMPLATE {
            scratch.resize(SHORT_TEMPLATE, 0);
        }
        let mut len = 0usize;
        let mut ok = true;
        if let Ok(bytes) = <&mut [u8; SHORT_TEMPLATE]>::try_from(scratch.as_mut_slice()) {
            for &part in parts {
                if !chunks::push_tiny_part(self, bytes, &mut len, part) {
                    ok = false;
                    break;
                }
            }
        } else {
            ok = false;
        }
        if !ok {
            self.scratch = scratch;
            return chunks::join_add_slow(self, parts);
        }
        let res = self.finish_ascii_join(&scratch[..len]);
        self.scratch = scratch;
        res
    }

    fn finish_ascii_join(&mut self, bytes: &[u8]) -> Option<StringId> {
        let len = bytes.len();
        if len == 0 {
            return Some(StringId::EMPTY);
        }
        if len == 1 {
            return Some(StringId(u32::from(bytes[0]) + 1));
        }
        if len <= SHORT {
            let mut buf = [0u8; SHORT];
            copy_no_bulk(&mut buf[..len], bytes);
            return Some(self.finish_short_buf(buf, len));
        }
        let mut out = vec![0u8; len].into_boxed_slice();
        copy_no_bulk(&mut out, bytes);
        Some(self.alloc_with_ascii(StringKind::Latin1(out), true))
    }

    #[inline]
    fn finish_short_buf(&mut self, buf: [u8; SHORT], len: usize) -> StringId {
        if len == 0 {
            return StringId::EMPTY;
        }
        if len == 1 {
            return StringId(u32::from(buf[0]) + 1);
        }
        if len <= super::super::short_cache::MAX_LEN {
            return self.intern_short_cached(&buf, len);
        }
        self.alloc_short_ascii(buf, len as u8)
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::StringArena;
    use super::super::super::StringKind;
    use super::*;
    use crate::value::SymbolId;

    fn static_ascii(byte: u8) -> Value {
        Value::from_string(StringId(u32::from(byte) + 1))
    }

    fn join(arena: &mut StringArena, parts: [Value; 3]) -> StringId {
        arena.join_add_fast(&parts).expect("fast join")
    }

    #[test]
    fn join_add_3_covers_all_length_tiers_and_reentry() {
        let mut arena = StringArena::new();
        let empty = Value::from_string(StringId::EMPTY);
        let id = join(&mut arena, [empty, empty, empty]);
        assert_eq!(id, StringId::EMPTY);
        assert!(arena.scratch.is_empty());

        let x = Value::from_string(StringId(1 + u32::from(b'x')));
        let id = join(&mut arena, [empty, x, empty]);
        assert_eq!(id, StringId(1 + u32::from(b'x')));
        assert!(arena.scratch.is_empty());

        let bc = Value::from_string(arena.intern_str("bc"));
        let first = join(&mut arena, [static_ascii(b'a'), bc, static_ascii(b'd')]);
        let second = join(&mut arena, [static_ascii(b'a'), bc, static_ascii(b'd')]);
        assert_eq!(first, second);
        assert_eq!(arena.to_rust_string_lossy(first), "abcd");
        assert!(arena.scratch.is_empty());

        let nul = Value::from_string(arena.intern_latin1(&[0]));
        let with_b = join(&mut arena, [nul, static_ascii(b'a'), static_ascii(b'b')]);
        let without_b = join(&mut arena, [nul, static_ascii(b'a'), empty]);
        assert_ne!(with_b, without_b);
        assert_eq!(arena.code_units(with_b), [0, 97, 98]);
        assert_eq!(arena.code_units(without_b), [0, 97]);

        let five = Value::from_string(arena.intern_str("01234"));
        let five_more = Value::from_string(arena.intern_str("56789"));
        let abcd = Value::from_string(arena.intern_str("abcd"));
        let inline = join(&mut arena, [five, five_more, abcd]);
        assert_eq!(arena.to_rust_string_lossy(inline), "0123456789abcd");
        assert!(matches!(
            arena.get(inline).map(|data| &data.kind),
            Some(StringKind::Ascii(_))
        ));
        assert!(arena.is_ascii(inline));
        assert!(arena.scratch.is_empty());

        let abcde = Value::from_string(arena.intern_str("abcde"));
        let latin = join(&mut arena, [five, five_more, abcde]);
        assert_eq!(arena.to_rust_string_lossy(latin), "0123456789abcde");
        assert!(matches!(
            arena.get(latin).map(|data| &data.kind),
            Some(StringKind::Latin1(_))
        ));
        assert!(arena.is_ascii(latin));
        assert!(arena.scratch.is_empty());

        let prefix = Value::from_string(arena.intern_str("String for key "));
        let tag = Value::from_string(arena.intern_str("0.1234567890123456"));
        let suffix = Value::from_string(arena.intern_str(" in leaf node"));
        let splay = join(&mut arena, [prefix, tag, suffix]);
        assert_eq!(
            arena.to_rust_string_lossy(splay),
            "String for key 0.1234567890123456 in leaf node"
        );
        assert!(matches!(
            arena.get(splay).map(|data| &data.kind),
            Some(StringKind::Latin1(_))
        ));
        assert!(arena.is_ascii(splay));
        assert!(arena.scratch.is_empty());

        let open = Value::from_string(arena.intern_str("["));
        let close = Value::from_string(arena.intern_str("]"));
        let wrapped = join(&mut arena, [open, Value::from_string(splay), close]);
        assert_eq!(
            arena.to_rust_string_lossy(wrapped),
            "[String for key 0.1234567890123456 in leaf node]"
        );
        assert!(matches!(
            arena.get(wrapped).map(|data| &data.kind),
            Some(StringKind::Latin1(_))
        ));
        assert!(arena.is_ascii(wrapped));
        assert!(arena.scratch.is_empty());

        let a100 = Value::from_string(arena.intern_str(&"a".repeat(100)));
        let b100 = Value::from_string(arena.intern_str(&"b".repeat(100)));
        let c56 = Value::from_string(arena.intern_str(&"c".repeat(56)));
        let exact = join(&mut arena, [a100, b100, c56]);
        assert_eq!(arena.len(exact) as usize, 256);
        assert!(arena.is_ascii(exact));
        assert!(arena.scratch.is_empty());

        let c57 = Value::from_string(arena.intern_str(&"c".repeat(57)));
        let overflow = join(&mut arena, [a100, b100, c57]);
        let expected = format!("{}{}{}", "a".repeat(100), "b".repeat(100), "c".repeat(57));
        assert_eq!(arena.to_rust_string_lossy(overflow), expected);
    }

    #[test]
    fn join_add_fast_bails_on_non_ascii_utf16_and_symbols_and_handles_scratch_tiers() {
        let mut arena = StringArena::new();
        let latin = Value::from_string(arena.intern_latin1(b"\xC3\xA9"));
        let digits = Value::from_string(arena.intern_str("0123456789"));
        let letters = Value::from_string(arena.intern_str("abcdef"));
        let id = join(&mut arena, [latin, digits, letters]);
        assert!(!arena.is_ascii(id));
        let units = arena.code_units(id);
        assert_eq!(&units[..2], [0xC3, 0xA9]);
        assert_eq!(units.len(), 18);

        let wide = Value::from_string(arena.intern_utf16(&[0x03B1, 0x03B2]));
        let x = Value::from_string(arena.intern_str("x"));
        let y = Value::from_string(arena.intern_str("y"));
        let id = join(&mut arena, [wide, x, y]);
        assert!(arena.is_utf16(id));
        assert_eq!(
            arena.code_units(id),
            [0x03B1, 0x03B2, u16::from(b'x'), u16::from(b'y')]
        );

        let symbol = Value::from_symbol(SymbolId(1));
        assert!(arena.join_add_fast(&[symbol, x, y]).is_none());

        let min = Value::from_i32(i32::MIN);
        let colons = Value::from_string(arena.intern_str("::"));
        let answer = Value::from_i32(42);
        let id = join(&mut arena, [min, colons, answer]);
        assert_eq!(arena.to_rust_string_lossy(id), "-2147483648::42");
        assert!(arena.is_ascii(id));
        assert!(matches!(
            arena.get(id).map(|data| &data.kind),
            Some(StringKind::Latin1(_))
        ));
        assert_eq!(arena.scratch.len(), SHORT_TEMPLATE);

        let dash = Value::from_string(arena.intern_str("-"));
        let id = join(&mut arena, [Value::TRUE, dash, Value::NULL]);
        assert_eq!(arena.to_rust_string_lossy(id), "true-null");
        assert!(matches!(
            arena.get(id).map(|data| &data.kind),
            Some(StringKind::Ascii(_))
        ));
    }

    #[test]
    fn join_add_fast_latin1_ascii_interoperates_with_reads_regex_json_and_eval() {
        let source = r#"(function () {
            var tag = "0.1234567890123456";
            var s = "String for key " + tag + " in leaf node";
            var lit = "String for key 0.1234567890123456 in leaf node";
            var color = "rgb(" + 120 + ", 0, 255)";
            var flt = "val=" + 12.5 + " end-marker-12345";
            var m = new Map([[s, 7]]);
            var o = {};
            o[s] = 9;
            var re = /key ([0-9.]+) in/;
            var match = re.exec(s);
            var parsed = JSON.parse('{"k":"' + "0123456789abcdef" + '"}').k;
            var ev = eval("(function(){ return " + "1234567890" + " + 5; })()");
            var nonAscii = "caf\u00e9-" + tag + "-end";
            return [
                s === lit,
                s.length,
                s < "T",
                m.get(lit),
                o[lit],
                re.test(s),
                match[1],
                JSON.stringify(s) === JSON.stringify(lit),
                parsed,
                s.slice(15, 33),
                color,
                flt,
                ev,
                nonAscii.charCodeAt(3),
                nonAscii.length,
            ].join("|");
        })()"#;
        assert_eq!(
            crate::eval_fresh(source).as_deref(),
            Ok(concat!(
                "true|46|true|7|9|true|0.1234567890123456|true|",
                "0123456789abcdef|0.1234567890123456|rgb(120, 0, 255)|",
                "val=12.5 end-marker-12345|1234567895|233|27"
            ))
        );
    }
}
