// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::super::{JsStringData, Pending, StringArena};
use super::super::text::Text;
use crate::value::{StringId, Value};

pub(super) const TAIL_APPEND_MAX: u32 = 64;
const PROMOTE_ROPE_MAX: u32 = 256;

impl StringArena {
    fn buffer_slot_of(&self, parent: StringId) -> Option<u32> {
        match self.get(parent) {
            Some(JsStringData::Slice {
                parent: tag, start, ..
            }) if *tag == super::super::BUFFER_PARENT => Some(*start),
            _ => None,
        }
    }

    #[inline(always)]
    pub(crate) fn seal_tail(&mut self) {
        self.tail_unique = (StringId::EMPTY, 0);
    }

    /// Appends `right` to an unaliased loop-local `left`, mutating its tail slice in place.
    /// Falls back to `concat` when `left` is not the active unique tail, then adopts fresh tails.
    #[optimize(size)]
    pub(crate) fn append_local(
        &mut self,
        left: StringId,
        right: StringId,
    ) -> Result<StringId, crate::error::JsError> {
        if right == StringId::EMPTY {
            return Ok(left);
        }
        if left == StringId::EMPTY {
            return Ok(right);
        }
        if left == self.tail_unique.0 {
            if !right.is_gc_managed() {
                if self.append_unique_byte(left, (right.0 - 1) as u8) {
                    return Ok(left);
                }
            } else if left != right && self.append_unique_short(left, right) {
                return Ok(left);
            }
            self.tail_unique = (StringId::EMPTY, 0);
        }
        let result = self.concat(left, right)?;
        if result != left && result != right {
            self.adopt_tail_unique(result);
        }
        Ok(result)
    }

    #[inline(always)]
    fn append_unique_byte(&mut self, left: StringId, byte: u8) -> bool {
        let slot = self.tail_unique.1;
        let Some(raw) = Self::raw(left) else {
            return false;
        };
        let Some(buf) = self.buffers.get_mut(slot as usize).and_then(Option::as_mut) else {
            return false;
        };
        let len = buf.len() as u32;
        if len >= super::super::MAX_STRING_UNITS {
            return false;
        }
        let before = buf.capacity();
        if buf.len() == before && buf.try_reserve(1).is_err() {
            return false;
        }
        buf.push(byte);
        let after = buf.capacity();
        let Some(mut data) = self.dynamic.get_raw_mut_storing(raw, Value::UNDEFINED) else {
            buf.pop();
            return false;
        };
        let JsStringData::Slice {
            parent,
            start: 0,
            len: cur,
            ..
        } = &mut *data
        else {
            buf.pop();
            return false;
        };
        if *cur != len {
            buf.pop();
            return false;
        }
        *cur = len + 1;
        let parent = *parent;
        drop(data);
        if after != before {
            self.update_buffer_cap(parent, slot, after as u32);
        }
        true
    }

    #[optimize(size)]
    fn append_unique_short(&mut self, left: StringId, right: StringId) -> bool {
        let Some(right_raw) = Self::raw(right) else {
            return self.append_unique_short_slow(left, right);
        };
        let flat = matches!(
            self.dynamic.get_raw(right_raw),
            Some(
                JsStringData::AsciiShort { .. }
                    | JsStringData::AsciiLong { .. }
                    | JsStringData::Latin1 { .. }
            )
        );
        if !flat {
            return self.append_unique_short_slow(left, right);
        }
        let slot = self.tail_unique.1;
        let (parent, after, before, right_ascii) = {
            let Self {
                dynamic, buffers, ..
            } = self;
            let Some(right_data) = dynamic.get_raw(right_raw) else {
                return false;
            };
            let right_ascii = right_data.is_ascii();
            let src = match right_data {
                JsStringData::AsciiShort { hi, bytes, .. } => {
                    bytes.get(..usize::from(*hi >> 4)).unwrap_or(bytes)
                }
                JsStringData::AsciiLong { text, .. } => text.as_bytes(),
                JsStringData::Latin1 { bytes, .. } => &**bytes,
                _ => return false,
            };
            let n = src.len();
            if n == 0 || n > TAIL_APPEND_MAX as usize {
                return false;
            }
            let Some(raw) = Self::raw(left) else {
                return false;
            };
            let Some(buf) = buffers.get_mut(slot as usize).and_then(Option::as_mut) else {
                return false;
            };
            let len = buf.len() as u32;
            let Some(new_len) = len
                .checked_add(n as u32)
                .filter(|&total| total <= super::super::MAX_STRING_UNITS)
            else {
                return false;
            };
            let before = buf.capacity();
            if buf.len() + n > before && buf.try_reserve(n).is_err() {
                return false;
            }
            if n == 1 {
                buf.push(src[0]);
            } else if n == 2 {
                buf.push(src[0]);
                buf.push(src[1]);
            } else {
                buf.extend_from_slice(src);
            }
            let after = buf.capacity();
            let Some(mut data) = dynamic.get_raw_mut_storing(raw, Value::UNDEFINED) else {
                buf.truncate(len as usize);
                return false;
            };
            let JsStringData::Slice {
                parent,
                start: 0,
                len: cur,
                ..
            } = &mut *data
            else {
                buf.truncate(len as usize);
                return false;
            };
            if *cur != len {
                buf.truncate(len as usize);
                return false;
            }
            *cur = new_len;
            let parent = *parent;
            if !right_ascii {
                data.set_ascii(false);
            }
            drop(data);
            (parent, after, before, right_ascii)
        };
        if after != before {
            self.update_buffer_cap(parent, slot, after as u32);
        }
        if !right_ascii
            && let Some(praw) = Self::raw(parent)
            && let Some(mut pdata) = self.dynamic.get_raw_mut_storing(praw, Value::UNDEFINED)
        {
            pdata.set_ascii(false);
        }
        true
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn append_unique_short_slow(&mut self, left: StringId, right: StringId) -> bool {
        let Some(Text::Latin1(src)) = self.text(right) else {
            return false;
        };
        let n = src.len();
        if n == 0 || n > TAIL_APPEND_MAX as usize {
            return false;
        }
        let mut copy = [0u8; TAIL_APPEND_MAX as usize];
        super::chunks::copy_slice_no_bulk(&mut copy[..n], src);
        let right_ascii = self.is_ascii(right);
        let slot = self.tail_unique.1;
        let Some(raw) = Self::raw(left) else {
            return false;
        };
        let Some(buf) = self.buffers.get_mut(slot as usize).and_then(Option::as_mut) else {
            return false;
        };
        let len = buf.len() as u32;
        let Some(new_len) = len
            .checked_add(n as u32)
            .filter(|&total| total <= super::super::MAX_STRING_UNITS)
        else {
            return false;
        };
        let before = buf.capacity();
        if buf.len() + n > before && buf.try_reserve(n).is_err() {
            return false;
        }
        if n == 1 {
            buf.push(copy[0]);
        } else if n == 2 {
            buf.push(copy[0]);
            buf.push(copy[1]);
        } else {
            buf.extend_from_slice(&copy[..n]);
        }
        let after = buf.capacity();
        let Some(mut data) = self.dynamic.get_raw_mut_storing(raw, Value::UNDEFINED) else {
            buf.truncate(len as usize);
            return false;
        };
        let JsStringData::Slice {
            parent,
            start: 0,
            len: cur,
            ..
        } = &mut *data
        else {
            buf.truncate(len as usize);
            return false;
        };
        if *cur != len {
            buf.truncate(len as usize);
            return false;
        }
        *cur = new_len;
        let parent = *parent;
        if !right_ascii {
            data.set_ascii(false);
        }
        drop(data);
        if after != before {
            self.update_buffer_cap(parent, slot, after as u32);
        }
        if !right_ascii
            && let Some(praw) = Self::raw(parent)
            && let Some(mut pdata) = self.dynamic.get_raw_mut_storing(praw, Value::UNDEFINED)
        {
            pdata.set_ascii(false);
        }
        true
    }

    #[optimize(size)]
    fn adopt_tail_unique(&mut self, id: StringId) {
        let Some(data) = self.get(id) else {
            return;
        };
        let JsStringData::Slice {
            parent,
            start: 0,
            len,
            ..
        } = data
        else {
            return;
        };
        let Some(slot) = self.buffer_slot_of(*parent) else {
            return;
        };
        if self
            .buffers
            .get(slot as usize)
            .and_then(Option::as_ref)
            .is_some_and(|buf| buf.len() as u32 == *len)
        {
            self.tail_unique = (id, slot);
        }
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn update_buffer_cap(&mut self, parent: StringId, _slot: u32, cap: u32) {
        if let Some(raw) = Self::raw(parent) {
            self.dynamic.mutate_bytes(raw, |pdata| {
                let before = pdata.payload_bytes();
                if let JsStringData::Slice { len, .. } = pdata {
                    *len = cap;
                }
                ((), Some((before, cap as usize)))
            });
        }
    }

    #[inline]
    pub(super) fn append_tail_byte(&mut self, left: StringId, byte: u8) -> StringId {
        let Some(data) = self.get(left) else {
            return StringId::EMPTY;
        };
        let left_ascii = data.is_ascii();
        let left_wide = data.is_wide_flag();
        let (parent, len) = match data {
            JsStringData::Slice {
                parent,
                start: 0,
                len,
                ..
            } if parent.is_gc_managed() && *len < super::super::MAX_STRING_UNITS => (*parent, *len),
            JsStringData::Rope {
                left: inner, len, ..
            } if !data.is_wide_flag()
                && *len <= PROMOTE_ROPE_MAX
                && *len < super::super::MAX_STRING_UNITS
                && matches!(self.pending_of(*inner), Pending::Rope(..)) =>
            {
                return self.promote_rope_to_buffer(left, *len, &[byte], left_ascii);
            }
            _ => return StringId::EMPTY,
        };
        let Some(slot) = self.buffer_slot_of(parent) else {
            return StringId::EMPTY;
        };
        let Some(buf) = self.buffers.get_mut(slot as usize).and_then(Option::as_mut) else {
            return StringId::EMPTY;
        };
        if buf.len() as u32 != len {
            return StringId::EMPTY;
        }
        let before = buf.capacity();
        if buf.len() == before && buf.try_reserve(1).is_err() {
            return StringId::EMPTY;
        }
        buf.push(byte);
        let after = buf.capacity();
        if after != before {
            self.update_buffer_cap(parent, slot, after as u32);
        }
        let slice = JsStringData::slice(parent, 0, len + 1, left_ascii, left_wide);
        self.alloc_data(slice)
    }

    #[optimize(size)]
    pub(super) fn append_tail_short(
        &mut self,
        left: StringId,
        right: StringId,
        ascii: bool,
    ) -> StringId {
        let Some(Text::Latin1(src)) = self.text(right) else {
            return StringId::EMPTY;
        };
        if src.len() > TAIL_APPEND_MAX as usize {
            return StringId::EMPTY;
        }
        let mut copy = [0u8; TAIL_APPEND_MAX as usize];
        let n = src.len();
        copy[..n].copy_from_slice(src);
        let bytes = &copy[..n];
        let Some(data) = self.get(left) else {
            return StringId::EMPTY;
        };
        let left_ascii = data.is_ascii();
        let left_wide = data.is_wide_flag();
        let (parent, len) = match data {
            JsStringData::Slice {
                parent,
                start: 0,
                len,
                ..
            } if parent.is_gc_managed() => (*parent, *len),
            JsStringData::Rope {
                left: inner, len, ..
            } if !data.is_wide_flag()
                && *len <= PROMOTE_ROPE_MAX
                && matches!(self.pending_of(*inner), Pending::Rope(..)) =>
            {
                return self.promote_rope_to_buffer(left, *len, bytes, left_ascii && ascii);
            }
            _ => return StringId::EMPTY,
        };
        let Some(slot) = self.buffer_slot_of(parent) else {
            return StringId::EMPTY;
        };
        let Some(buf) = self.buffers.get_mut(slot as usize).and_then(Option::as_mut) else {
            return StringId::EMPTY;
        };
        if buf.len() as u32 != len {
            return StringId::EMPTY;
        }
        let before = buf.capacity();
        if buf.len() + n > before && buf.try_reserve(n).is_err() {
            return StringId::EMPTY;
        }
        buf.extend_from_slice(bytes);
        let after = buf.capacity();
        if after != before {
            self.update_buffer_cap(parent, slot, after as u32);
        }
        if !ascii
            && let Some(raw) = Self::raw(parent)
            && let Some(mut pdata) = self.dynamic.get_raw_mut_storing(raw, Value::UNDEFINED)
        {
            pdata.set_ascii(false);
        }
        let slice = JsStringData::slice(parent, 0, len + n as u32, left_ascii && ascii, left_wide);
        self.alloc_data(slice)
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn promote_rope_to_buffer(
        &mut self,
        left: StringId,
        len: u32,
        bytes: &[u8],
        ascii: bool,
    ) -> StringId {
        let total = len + bytes.len() as u32;
        let cap = (total as usize).next_power_of_two().max(64);
        let mut buf = Vec::new();
        if buf.try_reserve_exact(cap).is_err() {
            return StringId::EMPTY;
        }
        if !self.push_latin1_into(left, &mut buf) {
            return StringId::EMPTY;
        }
        buf.extend_from_slice(bytes);
        let alloc_cap = buf.capacity() as u32;
        let slot =
            super::super::text::alloc_buffer_slot(&mut self.buffers, &mut self.buffer_free, buf);
        let root = JsStringData::slice(super::super::BUFFER_PARENT, slot, alloc_cap, ascii, false);
        let parent = self.alloc_data(root);
        let slice = JsStringData::slice(parent, 0, total, ascii, false);
        self.alloc_data(slice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_unique_mutates_in_place_and_respects_seal_and_gc() {
        let mut arena = StringArena::new();
        let mut s = StringId::EMPTY;
        for _ in 0..15 {
            s = arena
                .append_local(s, StringId(1 + u32::from(b'a')))
                .expect("append");
        }
        let owned = s;
        assert_eq!(arena.len(owned), 15);
        assert_eq!(arena.tail_unique.0, owned);
        let before = arena.iter_dynamic().count();
        for _ in 0..85 {
            s = arena
                .append_local(s, StringId(1 + u32::from(b'a')))
                .expect("append");
            assert_eq!(s, owned);
        }
        if !cfg!(feature = "gc_zeal") {
            assert_eq!(arena.iter_dynamic().count(), before);
        }
        assert_eq!(arena.len(owned), 100);
        let xy = arena.intern_latin1(b"xy");
        s = arena.append_local(s, xy).expect("short");
        assert_eq!(s, owned);
        assert_eq!(arena.len(owned), 102);
        assert!(arena.is_ascii(owned));
        let latin = arena.intern_latin1(&[0xE9]);
        s = arena.append_local(s, latin).expect("latin1");
        assert_eq!(s, owned);
        assert_eq!(arena.len(owned), 103);
        assert!(!arena.is_ascii(owned));
        assert_eq!(arena.code_units(owned).last(), Some(&0xE9));
        s = arena.append_local(s, StringId::EMPTY).expect("empty");
        assert_eq!(s, owned);
        assert_eq!(arena.tail_unique.0, owned);
        arena.seal_tail();
        assert_eq!(arena.tail_unique.0, StringId::EMPTY);
        let after_seal = arena
            .append_local(owned, StringId(1 + u32::from(b'z')))
            .expect("sealed");
        assert_ne!(after_seal, owned);
        assert_eq!(arena.len(owned), 103);
        assert_eq!(arena.code_units(owned).last(), Some(&0xE9));
        assert_eq!(arena.len(after_seal), 104);
        assert_eq!(arena.code_units(after_seal).last(), Some(&u16::from(b'z')));
        assert_eq!(arena.tail_unique.0, after_seal);
        let wide = arena.intern_utf16(&[0x20AC]);
        let widened = arena.append_local(after_seal, wide).expect("wide");
        assert_eq!(arena.tail_unique.0, StringId::EMPTY);
        assert!(arena.is_utf16(widened));
        assert_eq!(arena.len(widened), 105);
        assert_eq!(arena.code_units(widened).last(), Some(&0x20AC));
        let mut doomed = StringId::EMPTY;
        for _ in 0..15 {
            doomed = arena
                .append_local(doomed, StringId(1 + u32::from(b'b')))
                .expect("doomed");
        }
        assert_eq!(arena.tail_unique.0, doomed);
        arena.dynamic.begin_collection(true, |_, _| {});
        arena.sweep(true, drop);
        assert_eq!(arena.tail_unique.0, StringId::EMPTY);
    }

    #[test]
    fn tail_append_js_semantics_aliasing_exceptions_and_fallbacks() {
        let source = r#"(function () {
            function buildFor(n, ch) {
                let s = "";
                for (let i = 0; i < n; i++) s += ch;
                return s;
            }
            function buildWhile(n) {
                let s = "", i = 0;
                while (i < n) { s += String.fromCharCode(97 + (i % 26)); i++; }
                return s;
            }
            function buildDoWhile(n) {
                let s = "", i = 0;
                do {
                    s += (i === 20 ? "\u00e9" : i === 25 ? "\u20ac" : "x");
                    i++;
                } while (i < n);
                return s;
            }
            function aliasAcrossCalls() {
                let x = buildFor(25, "a");
                let y = x;
                for (let i = 0; i < 5; i++) x += "b";
                return y.length + ":" + y[24] + ":" + x.length + ":" + x[29];
            }
            function throwCaughtOuter() {
                let s = "";
                try {
                    for (let i = 0; i < 40; i++) {
                        s += "k";
                        if (i === 25) throw "boom";
                    }
                } catch (e) {
                    let snap = s;
                    for (let j = 0; j < 5; j++) s += "m";
                    return e + ":" + snap.length + ":" + s.length + ":" +
                        snap[25] + ":" + s[30];
                }
            }
            function nestedCall() {
                let out = "";
                for (let i = 0; i < 5; i++) out += buildFor(18, String.fromCharCode(65 + i));
                return out.length + ":" + out.slice(0, 2) + ":" + out.slice(-2);
            }
            function fallbackObjAndNum() {
                let calls = 0;
                const obj = { valueOf() { calls++; return "V"; } };
                let s = "";
                for (let i = 0; i < 20; i++) s += (i === 18 ? obj : "p");
                let n = "";
                n = 1;
                for (let i = 0; i < 5; i++) n += 2;
                return s.length + ":" + s[18] + ":" + calls + ":" + n;
            }
            function sliceOfSelf() {
                let base = buildFor(25, "q");
                let piece = base.slice(0, 4);
                for (let i = 0; i < 3; i++) base += piece;
                return piece + ":" + base.length;
            }
            function sloppyArgs(s) {
                for (let i = 0; i < 20; i++) s += "r";
                return s.length + ":" + arguments[0].length;
            }
            function breakPropertyKey() {
                let s = "";
                for (let i = 0; i < 10; i++) {
                    s += "k";
                    if (i === 4) break;
                }
                const holder = {};
                holder[s] = 17;
                const before = s;
                for (let i = 0; i < 3; i++) s += "z";
                return Object.keys(holder)[0] + ":" + holder[before] + ":" +
                    s.length + ":" + before.length;
            }
            function innerAppendThrow(n) {
                let t = "";
                for (let i = 0; i < n; i++) {
                    t += "i";
                    if (i === 7) throw "boom";
                }
                return t;
            }
            function throwInRightSide() {
                let s = "";
                let caught = "";
                try {
                    for (let i = 0; i < 6; i++) {
                        s += "o";
                        if (i === 2) s += innerAppendThrow(20);
                        s += "b";
                    }
                } catch (e) {
                    caught = e;
                } finally {
                    caught = caught + ":" + s.length + ":" + s.slice(0, 3) + ":" +
                        s[s.length - 1];
                }
                return caught;
            }
            function recOuter(depth) {
                let s = "";
                for (let i = 0; i < 4; i++) {
                    if (i === 1 && depth > 0) {
                        s += makeRecObject(depth);
                    } else {
                        s += String.fromCharCode(97 + i);
                    }
                }
                return s;
            }
            function makeRecObject(depth) {
                return { toString() { return recOuter(depth - 1); } };
            }
            function recursiveToString() {
                const text = recOuter(3);
                return text.length + ":" + text.slice(0, 4) + ":" + text.slice(-2);
            }
            function paramAppend(s, n) {
                for (let i = 0; i < n; i++) s += "p";
                return s.length;
            }
            function parameterAlias() {
                const original = "seed";
                const grown = paramAppend(original, 5);
                return original + ":" + grown;
            }
            function hugeRopes() {
                const piece = "0123456789abcdef".repeat(8);
                let s = "";
                for (let i = 0; i < 4200; i++) s += piece;
                return s.length + ":" + s.slice(0, 2) + ":" + s.slice(-2);
            }
            function hugeWide() {
                const piece = "abcdefgh".repeat(16);
                let s = "";
                for (let i = 0; i < 4200; i++) s += piece;
                for (let i = 0; i < 3; i++) s += "\u20ac";
                return s.length + ":" + s.charCodeAt(s.length - 1) + ":" + s.slice(-3);
            }
            const dw = buildDoWhile(30);
            return [
                buildFor(30, "a").length,
                buildWhile(30),
                dw.length + ":" + dw.charCodeAt(20) + ":" + dw.charCodeAt(25),
                aliasAcrossCalls(),
                throwCaughtOuter(),
                nestedCall(),
                fallbackObjAndNum(),
                sliceOfSelf(),
                sloppyArgs("0123456789abcde"),
                breakPropertyKey(),
                throwInRightSide(),
                recursiveToString(),
                parameterAlias(),
                hugeRopes(),
                hugeWide()
            ].join("|");
        })()"#;
        assert_eq!(
            crate::eval_fresh(source).as_deref(),
            Ok(concat!(
                "30|abcdefghijklmnopqrstuvwxyzabcd|30:233:8364|25:a:30:b|",
                "boom:26:31:k:m|90:AA:EE|20:V:1:11|qqqq:37|35:35|",
                "kkkkk:17:8:5|boom:5:obo:o|13:aaaa:cd|seed:9|",
                "537600:01:ef|537603:8364:€€€"
            ))
        );
    }
}
