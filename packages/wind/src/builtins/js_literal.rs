// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use smallvec::SmallVec;

use crate::atom::{Atom, AtomTable};
use crate::builtins::json_codec::shape_cache::{
    KeyMatch, MAX_CACHED_PROPS, NO_HINT, ShapeCache, ShapeHint,
};
use crate::heap::{ElementsKind, Heap, ObjHeader, ObjectKind, SlabClass};
use crate::shape::{MAX_SHAPE_PROPS, PropertyFlags};
use crate::value::{ObjectId, ShapeId, StringId, Value};
use crate::vm::Vm;

const MAX_OUTER_PARENS: usize = 16;
const MAX_DEPTH: usize = 64;

fn is_ascii_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C)
}

fn skip_block_comment(bytes: &[u8], mut pos: usize) -> Option<usize> {
    while let Some(&b) = bytes.get(pos) {
        if b == b'*' && bytes.get(pos + 1) == Some(&b'/') {
            return Some(pos + 2);
        }
        pos += 1;
    }
    None
}

fn skip_line_comment(bytes: &[u8], mut pos: usize) -> Option<usize> {
    while let Some(&b) = bytes.get(pos) {
        if b == b'\n' || b == b'\r' {
            return Some(pos);
        }
        if b >= 0x80 {
            return None;
        }
        pos += 1;
    }
    Some(pos)
}

fn skip_ws_and_comments(bytes: &[u8], mut pos: usize) -> Option<usize> {
    loop {
        while let Some(&b) = bytes.get(pos) {
            if !is_ascii_ws(b) {
                break;
            }
            pos += 1;
        }
        match bytes.get(pos) {
            Some(b'/') if bytes.get(pos + 1) == Some(&b'*') => {
                pos = skip_block_comment(bytes, pos + 2)?;
            }
            Some(b'/') if bytes.get(pos + 1) == Some(&b'/') => {
                pos = skip_line_comment(bytes, pos + 2)?;
            }
            _ => return Some(pos),
        }
    }
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}

fn is_ident_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

pub(crate) fn may_be_js_literal(text: &str) -> bool {
    may_be_js_literal_bytes(text.as_bytes())
}

pub(crate) fn may_be_js_literal_bytes(bytes: &[u8]) -> bool {
    let mut pos = match skip_ws_and_comments(bytes, 0) {
        Some(pos) => pos,
        None => return false,
    };
    let mut parens = 0usize;
    while parens < MAX_OUTER_PARENS && bytes.get(pos) == Some(&b'(') {
        parens += 1;
        pos = match skip_ws_and_comments(bytes, pos + 1) {
            Some(pos) => pos,
            None => return false,
        };
    }
    match bytes.get(pos) {
        Some(&b'[') => {
            if parens == 0 {
                let last = bytes.iter().rev().copied().find(|&b| !is_ascii_ws(b));
                if last == Some(b')') {
                    return false;
                }
            }
            true
        }
        Some(&b'{') if parens > 0 => {
            let mut p = pos + 1;
            p = match skip_ws_and_comments(bytes, p) {
                Some(p) => p,
                None => return false,
            };
            let Some(&first) = bytes.get(p) else {
                return false;
            };
            if matches!(first, b'}' | b'\'' | b'"') {
                return true;
            }
            if !is_ident_start(first) {
                return false;
            }
            p += 1;
            while let Some(&b) = bytes.get(p) {
                if !is_ident_cont(b) {
                    break;
                }
                p += 1;
            }
            let p = match skip_ws_and_comments(bytes, p) {
                Some(p) => p,
                None => return false,
            };
            bytes.get(p) == Some(&b':')
        }
        _ => false,
    }
}

struct JsLitParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    heap: &'a mut Heap,
    atoms: &'a mut AtomTable,
    shape_cache: &'a mut ShapeCache,
    proto_obj: Option<ObjectId>,
    proto_arr: Option<ObjectId>,
    entries: SmallVec<[(Atom, Value); 16]>,
    array_values: SmallVec<[Value; 16]>,
}

enum CachedOutcome {
    Hit(Value, ShapeHint),
    Closed,
    Continue,
    ContinueExtended(u8, ShapeId, usize),
    Rewind,
}

pub(crate) fn parse_js_literal(vm: &mut Vm, text: &str) -> Option<Value> {
    parse_js_literal_bytes(vm, text.as_bytes())
}

pub(crate) fn parse_js_literal_bytes(vm: &mut Vm, bytes: &[u8]) -> Option<Value> {
    #[cfg(feature = "gc_zeal")]
    let base = vm.heap.roots.push_frame();
    let proto_obj = vm.intrinsics.object_proto;
    let proto_arr = vm.intrinsics.array_proto;
    let result = {
        let (heap, atoms, shape_cache) = vm.json_parse_parts();
        let mut parser = JsLitParser {
            bytes,
            pos: 0,
            heap,
            atoms,
            shape_cache,
            proto_obj,
            proto_arr,
            entries: SmallVec::new(),
            array_values: SmallVec::new(),
        };
        parser.parse_root()
    };
    #[cfg(feature = "gc_zeal")]
    vm.heap.roots.pop_frame(base);
    result
}

impl<'a> JsLitParser<'a> {
    #[inline]
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    #[inline(always)]
    fn skip(&mut self) -> Option<()> {
        if self.bytes.get(self.pos) == Some(&b' ') {
            self.pos += 1;
        }
        if self
            .bytes
            .get(self.pos)
            .is_none_or(|&b| b > b' ' && b != b'/')
        {
            return Some(());
        }
        self.skip_slow()
    }

    #[cold]
    #[inline(never)]
    fn skip_slow(&mut self) -> Option<()> {
        self.pos = skip_ws_and_comments(self.bytes, self.pos)?;
        Some(())
    }

    #[inline]
    fn root_value(&mut self, _value: Value) {
        #[cfg(feature = "gc_zeal")]
        self.heap.roots.push(_value);
    }

    fn alloc_object(&mut self, class: SlabClass, compound: bool) -> ObjectId {
        let (kind, shape, proto) = if compound {
            (ObjectKind::Array, ShapeId::DENSE_ARRAY, self.proto_arr)
        } else {
            (ObjectKind::Ordinary, ShapeId::EMPTY, self.proto_obj)
        };
        let mut header = ObjHeader::new(kind);
        header.shape = shape;
        header.proto = proto;
        let id = self.heap.alloc_object(class, header);
        self.root_value(Value::from_object(id));
        id
    }

    fn parse_root(&mut self) -> Option<Value> {
        self.skip()?;
        let mut parens = 0usize;
        while parens < MAX_OUTER_PARENS && self.peek() == Some(b'(') {
            parens += 1;
            self.pos += 1;
            self.skip()?;
        }
        let value = match self.peek()? {
            b'{' if parens > 0 => {
                let root = self.shape_cache.last_root;
                let (value, hint) = self.parse_object_hint(1, root)?;
                if hint.slot != NO_HINT {
                    self.shape_cache.last_root = hint;
                }
                value
            }
            b'[' => self.parse_array(1)?,
            _ => return None,
        };
        self.skip()?;
        for _ in 0..parens {
            if self.peek() != Some(b')') {
                return None;
            }
            self.pos += 1;
            self.skip()?;
        }
        while self.peek() == Some(b';') {
            self.pos += 1;
            self.skip()?;
        }
        (self.pos == self.bytes.len()).then_some(value)
    }

    #[inline(always)]
    fn parse_value(&mut self, depth: usize) -> Option<Value> {
        match self.peek()? {
            b'{' => self
                .parse_object_hint(depth + 1, ShapeHint::NONE)
                .map(|(value, _)| value),
            b'[' => self.parse_array(depth + 1),
            b'\'' | b'"' => self.parse_string(),
            b't' => self.parse_kw(b"true", Value::TRUE),
            b'f' => self.parse_kw(b"false", Value::FALSE),
            b'n' => self.parse_kw(b"null", Value::NULL),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => None,
        }
    }

    fn parse_kw(&mut self, kw: &[u8], value: Value) -> Option<Value> {
        let rest = self.bytes.get(self.pos..)?;
        if !rest.starts_with(kw) {
            return None;
        }
        if let Some(&next) = rest.get(kw.len())
            && (next >= 0x80 || is_ident_cont(next) || next == b'\\')
        {
            return None;
        }
        self.pos += kw.len();
        Some(value)
    }

    fn parse_ascii_quoted(&mut self) -> Option<&'a [u8]> {
        let quote = self.peek()?;
        let start = self.pos + 1;
        let mut i = start;
        while let Some(&b) = self.bytes.get(i) {
            if b == quote {
                self.pos = i + 1;
                return Some(&self.bytes[start..i]);
            }
            if b == b'\\' || !(0x20..0x80).contains(&b) {
                return None;
            }
            i += 1;
        }
        None
    }

    #[inline(always)]
    fn parse_string(&mut self) -> Option<Value> {
        let slice = self.parse_ascii_quoted()?;
        let id = match slice {
            [] => StringId::EMPTY,
            &[b] => StringId(u32::from(b) + 1),
            _ => self.heap.strings.intern_known_ascii(slice),
        };
        let val = Value::from_string(id);
        self.root_value(val);
        Some(val)
    }

    fn skip_digits(&mut self) -> bool {
        let start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        self.pos > start
    }

    fn parse_number(&mut self) -> Option<Value> {
        if let Some(&digit) = self.bytes.get(self.pos)
            && digit.is_ascii_digit()
            && matches!(
                self.bytes.get(self.pos + 1),
                Some(b',' | b']' | b'}' | b' ' | b')')
            )
        {
            self.pos += 1;
            return Some(Value::from_i32(i32::from(digit - b'0')));
        }
        let start = self.pos;
        let neg = self.peek() == Some(b'-');
        if neg {
            self.pos += 1;
        }
        match self.peek()? {
            b'0' => {
                self.pos += 1;
                if matches!(self.peek(), Some(b'0'..=b'9')) {
                    return None;
                }
            }
            b'1'..=b'9' => {
                self.pos += 1;
                self.skip_digits();
            }
            _ => return None,
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            if !self.skip_digits() {
                return None;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !self.skip_digits() {
                return None;
            }
        }
        if let Some(&next) = self.bytes.get(self.pos)
            && (next >= 0x80 || is_number_cont(next))
        {
            return None;
        }
        if !is_float && self.pos - start <= 10 {
            let digits = if neg {
                &self.bytes[start + 1..self.pos]
            } else {
                &self.bytes[start..self.pos]
            };
            let mut mag = 0u64;
            for &digit in digits {
                mag = mag * 10 + u64::from(digit - b'0');
            }
            if neg && mag == 0 {
                return Some(Value::from_f64(-0.0));
            }
            if !neg && mag <= i32::MAX as u64 {
                return Some(Value::from_i32(mag as i32));
            }
            if neg && mag <= (i32::MAX as u64) + 1 {
                return Some(Value::from_i32(mag.wrapping_neg() as i32));
            }
        }
        let text = core::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
        text.parse::<f64>()
            .ok()
            .filter(|n| !n.is_nan())
            .map(Value::from_number)
    }

    fn parse_key(&mut self) -> Option<&'a [u8]> {
        match self.peek()? {
            b'\'' | b'"' => self.parse_ascii_quoted(),
            first if is_ident_start(first) => {
                let start = self.pos;
                self.pos += 1;
                while let Some(&b) = self.bytes.get(self.pos) {
                    if !is_ident_cont(b) {
                        break;
                    }
                    self.pos += 1;
                }
                if self.peek().is_some_and(|b| b == b'\\' || b >= 0x80) {
                    return None;
                }
                Some(&self.bytes[start..self.pos])
            }
            _ => None,
        }
    }

    fn insert_entry(&mut self, base: usize, atom: Atom, value: Value) -> Option<()> {
        for entry in &mut self.entries[base..] {
            if entry.0 == atom {
                entry.1 = value;
                return Some(());
            }
        }
        if self.entries.len() - base >= usize::from(MAX_SHAPE_PROPS) {
            return None;
        }
        self.entries.push((atom, value));
        Some(())
    }

    fn parse_object_hint(&mut self, depth: usize, hint: ShapeHint) -> Option<(Value, ShapeHint)> {
        if depth > MAX_DEPTH {
            return None;
        }
        if hint.slot != NO_HINT {
            let base = self.entries.len();
            match self.try_cached_object(depth, hint.slot, hint.shape) {
                Ok(CachedOutcome::Hit(value, hint)) => return Some((value, hint)),
                Ok(CachedOutcome::Closed) => return self.finish_object(base),
                Ok(CachedOutcome::Continue) => return self.parse_object_rest(depth, base),
                Ok(CachedOutcome::ContinueExtended(parent_slot, parent_shape, _prefix_len)) => {
                    let (value, next, had_dup) = self.parse_object_rest_tracked(depth, base)?;
                    if !had_dup && next.slot != NO_HINT && next.shape != parent_shape {
                        self.shape_cache
                            .set_extended_hint(parent_slot, parent_shape, next);
                    }
                    return Some((value, next));
                }
                Ok(CachedOutcome::Rewind) => {}
                Err(()) => return None,
            }
        }
        self.parse_object(depth)
    }

    #[cold]
    #[inline(never)]
    fn flush_cached_prefix(
        &mut self,
        expected: ShapeId,
        count: usize,
        end_idx: usize,
        vals: &[Value; MAX_CACHED_PROPS],
    ) {
        let mut atoms = [Atom::INVALID; MAX_CACHED_PROPS];
        let mut cursor = expected;
        for atom in atoms[..count].iter_mut().rev() {
            let Some(data) = self.heap.shapes.shape(cursor) else {
                break;
            };
            *atom = data.last_atom();
            cursor = data.parent().unwrap_or(ShapeId::EMPTY);
        }
        for (atom, value) in atoms.iter().zip(vals).take(end_idx) {
            self.entries.push((*atom, *value));
        }
    }

    #[allow(clippy::needless_range_loop)]
    fn try_cached_tail(
        &mut self,
        depth: usize,
        ext_slot: u8,
        ext_shape: ShapeId,
        start_idx: usize,
        vals: &mut [Value; MAX_CACHED_PROPS],
    ) -> Result<Option<Value>, ()> {
        let Some((ext_count, ext_class, has_proto)) =
            self.shape_cache.header_meta(ext_slot, ext_shape)
        else {
            return Ok(None);
        };
        if has_proto || ext_count <= start_idx {
            return Ok(None);
        }
        for idx in start_idx..ext_count {
            self.skip().ok_or(())?;
            let matched = self
                .shape_cache
                .match_js_key_at(ext_slot, ext_shape, idx, self.bytes, self.pos);
            match matched {
                KeyMatch::Colon(after) => self.pos = after,
                KeyMatch::KeyOnly(after) => {
                    self.pos = after;
                    self.skip().ok_or(())?;
                    if self.peek() != Some(b':') {
                        return Ok(None);
                    }
                    self.pos += 1;
                }
                KeyMatch::Miss => return Ok(None),
            }
            self.skip().ok_or(())?;
            let value = if self.peek() == Some(b'{') {
                let child = self.shape_cache.child_hint(ext_slot, ext_shape, idx);
                let (value, next) = self.parse_object_hint(depth + 1, child).ok_or(())?;
                if next.slot != NO_HINT && (next.slot != child.slot || next.shape != child.shape) {
                    self.shape_cache
                        .set_child_hint(ext_slot, ext_shape, idx, next);
                }
                value
            } else if self.peek() == Some(b'[') {
                let child = self.shape_cache.child_hint(ext_slot, ext_shape, idx);
                let (value, next) = self.parse_array_hint(depth + 1, child).ok_or(())?;
                if next.slot != NO_HINT && (next.slot != child.slot || next.shape != child.shape) {
                    self.shape_cache
                        .set_child_hint(ext_slot, ext_shape, idx, next);
                }
                value
            } else {
                self.parse_value(depth).ok_or(())?
            };
            self.root_value(value);
            vals[idx] = value;
            self.skip().ok_or(())?;
            match self.peek().ok_or(())? {
                b',' => {
                    self.pos += 1;
                    self.skip().ok_or(())?;
                    if idx + 1 == ext_count {
                        if self.peek() == Some(b'}') {
                            self.pos += 1;
                        } else {
                            return Ok(None);
                        }
                    }
                }
                b'}' => {
                    self.pos += 1;
                    if idx + 1 != ext_count {
                        return Ok(None);
                    }
                }
                _ => return Err(()),
            }
        }
        let mut header = ObjHeader::new(ObjectKind::Ordinary);
        header.shape = ext_shape;
        header.proto = self.proto_obj;
        let id = self.heap.alloc_object_inline_array(ext_class, header, vals);
        self.root_value(Value::from_object(id));
        Ok(Some(Value::from_object(id)))
    }

    fn handle_extra_keys(
        &mut self,
        depth: usize,
        slot_idx: u8,
        expected: ShapeId,
        count: usize,
        vals: &mut [Value; MAX_CACHED_PROPS],
    ) -> Result<CachedOutcome, ()> {
        let ext_pos = self.pos;
        let ext = self.shape_cache.extended_hint(slot_idx, expected);
        if ext.slot != NO_HINT {
            if let Some(value) = self.try_cached_tail(depth, ext.slot, ext.shape, count, vals)? {
                return Ok(CachedOutcome::Hit(
                    value,
                    ShapeHint::new(ext.shape, ext.slot),
                ));
            }
            self.pos = ext_pos;
        }
        self.flush_cached_prefix(expected, count, count, vals);
        Ok(CachedOutcome::ContinueExtended(slot_idx, expected, count))
    }

    #[allow(clippy::needless_range_loop)]
    fn try_cached_object(
        &mut self,
        depth: usize,
        slot_idx: u8,
        expected: ShapeId,
    ) -> Result<CachedOutcome, ()> {
        let saved_pos = self.pos;
        let Some((count, class, has_proto)) = self.shape_cache.header_meta(slot_idx, expected)
        else {
            return Ok(CachedOutcome::Rewind);
        };
        if has_proto || self.peek() != Some(b'{') {
            return Ok(CachedOutcome::Rewind);
        }
        self.pos += 1;
        let mut vals = [Value::UNDEFINED; MAX_CACHED_PROPS];
        for idx in 0..count {
            self.skip().ok_or(())?;
            let matched = self
                .shape_cache
                .match_js_key_at(slot_idx, expected, idx, self.bytes, self.pos);
            match matched {
                KeyMatch::Colon(after) => self.pos = after,
                KeyMatch::KeyOnly(after) => {
                    self.pos = after;
                    self.skip().ok_or(())?;
                    if self.peek() != Some(b':') {
                        return Err(());
                    }
                    self.pos += 1;
                }
                KeyMatch::Miss => {
                    if idx == 0 {
                        self.pos = saved_pos;
                        return Ok(CachedOutcome::Rewind);
                    }
                    self.flush_cached_prefix(expected, count, idx, &vals);
                    return Ok(CachedOutcome::Continue);
                }
            }
            self.skip().ok_or(())?;
            let value = if self.peek() == Some(b'{') {
                let child = self.shape_cache.child_hint(slot_idx, expected, idx);
                let (value, next) = self.parse_object_hint(depth + 1, child).ok_or(())?;
                if next.slot != NO_HINT && (next.slot != child.slot || next.shape != child.shape) {
                    self.shape_cache
                        .set_child_hint(slot_idx, expected, idx, next);
                }
                value
            } else if self.peek() == Some(b'[') {
                let child = self.shape_cache.child_hint(slot_idx, expected, idx);
                let (value, next) = self.parse_array_hint(depth + 1, child).ok_or(())?;
                if next.slot != NO_HINT && (next.slot != child.slot || next.shape != child.shape) {
                    self.shape_cache
                        .set_child_hint(slot_idx, expected, idx, next);
                }
                value
            } else {
                self.parse_value(depth).ok_or(())?
            };
            self.root_value(value);
            vals[idx] = value;
            self.skip().ok_or(())?;
            match self.peek().ok_or(())? {
                b',' => {
                    self.pos += 1;
                    self.skip().ok_or(())?;
                    if idx + 1 == count {
                        if self.peek() == Some(b'}') {
                            self.pos += 1;
                        } else {
                            return self
                                .handle_extra_keys(depth, slot_idx, expected, count, &mut vals);
                        }
                    }
                }
                b'}' => {
                    self.pos += 1;
                    if idx + 1 != count {
                        self.flush_cached_prefix(expected, count, idx + 1, &vals);
                        return Ok(CachedOutcome::Closed);
                    }
                }
                _ => return Err(()),
            }
        }
        let mut header = ObjHeader::new(ObjectKind::Ordinary);
        header.shape = expected;
        header.proto = self.proto_obj;
        let id = self.heap.alloc_object_inline_array(class, header, &vals);
        self.root_value(Value::from_object(id));
        Ok(CachedOutcome::Hit(
            Value::from_object(id),
            ShapeHint::new(expected, slot_idx),
        ))
    }

    fn parse_object(&mut self, depth: usize) -> Option<(Value, ShapeHint)> {
        if depth > MAX_DEPTH {
            return None;
        }
        self.pos += 1;
        self.skip()?;
        if self.peek() == Some(b'}') {
            self.pos += 1;
            let id = self.alloc_object(SlabClass::Class0, false);
            return Some((Value::from_object(id), ShapeHint::NONE));
        }
        let base = self.entries.len();
        self.parse_object_rest(depth, base)
    }

    fn parse_object_rest(&mut self, depth: usize, base: usize) -> Option<(Value, ShapeHint)> {
        self.parse_object_rest_tracked(depth, base)
            .map(|(value, hint, _)| (value, hint))
    }

    fn parse_object_rest_tracked(
        &mut self,
        depth: usize,
        base: usize,
    ) -> Option<(Value, ShapeHint, bool)> {
        let mut had_dup = false;
        loop {
            let key = self.parse_key()?;
            if key == b"__proto__" {
                return None;
            }
            self.skip()?;
            if self.peek() != Some(b':') {
                return None;
            }
            self.pos += 1;
            self.skip()?;
            let val = self.parse_value(depth)?;
            self.root_value(val);
            let atom = self.atoms.enter(key).0;
            let before = self.entries.len();
            self.insert_entry(base, atom, val)?;
            if self.entries.len() == before {
                had_dup = true;
            }
            self.skip()?;
            match self.peek()? {
                b',' => {
                    self.pos += 1;
                    self.skip()?;
                    if self.peek() == Some(b'}') {
                        self.pos += 1;
                        break;
                    }
                }
                b'}' => {
                    self.pos += 1;
                    break;
                }
                _ => return None,
            }
        }
        let (value, hint) = self.finish_object(base)?;
        Some((value, hint, had_dup))
    }

    fn finish_object(&mut self, base: usize) -> Option<(Value, ShapeHint)> {
        let members = self.entries.len() - base;
        let class = SlabClass::for_prop_count(members as u16);
        let id = self.alloc_object(class, false);
        let cap = usize::from(class.inline_slots());
        let mut shape = ShapeId::EMPTY;
        let mut outside_reserved = false;
        for index in base..self.entries.len() {
            let (atom, value) = self.entries[index];
            let next = self
                .heap
                .shapes
                .transition_bounded(shape, atom, PropertyFlags::DEFAULT);
            if next == ShapeId::DICT {
                return None;
            }
            shape = next;
            let offset = index - base;
            if offset < cap {
                self.heap.set_inline_fresh(id, offset as u8, value);
                continue;
            }
            let slot = offset - cap;
            if !outside_reserved {
                let count = members.saturating_sub(cap).max(slot + 1);
                self.heap.reserve_outside_exact(id, count)?;
                outside_reserved = true;
            }
            self.heap.set_outside_admitted(id, slot as u32, value);
        }
        self.heap.set_shape_admitted(id, shape);
        let hint = if members <= MAX_CACHED_PROPS {
            let Self {
                shape_cache,
                entries,
                atoms,
                ..
            } = self;
            shape_cache.record(shape, class, &entries[base..base + members], atoms)
        } else {
            ShapeHint::NONE
        };
        self.entries.truncate(base);
        Some((Value::from_object(id), hint))
    }

    fn parse_array(&mut self, depth: usize) -> Option<Value> {
        self.parse_array_hint(depth, ShapeHint::NONE)
            .map(|(v, _)| v)
    }

    fn parse_array_hint(
        &mut self,
        depth: usize,
        initial_hint: ShapeHint,
    ) -> Option<(Value, ShapeHint)> {
        if depth > MAX_DEPTH {
            return None;
        }
        self.pos += 1;
        self.skip()?;
        if self.peek() == Some(b']') {
            self.pos += 1;
            let id = self.alloc_object(SlabClass::Class0, true);
            return Some((Value::from_object(id), ShapeHint::NONE));
        }
        let id = cfg!(feature = "gc_zeal").then(|| self.alloc_object(SlabClass::Class0, true));
        let base = self.array_values.len();
        let mut all_i32 = true;
        let mut all_number = true;
        let mut hint = initial_hint;
        let mut first_hint = ShapeHint::NONE;
        loop {
            let val = if self.peek() == Some(b'{') {
                let (value, next) = self.parse_object_hint(depth + 1, hint)?;
                if first_hint.slot == NO_HINT && next.slot != NO_HINT {
                    first_hint = next;
                }
                if next.slot != NO_HINT {
                    hint = next;
                }
                value
            } else {
                self.parse_value(depth)?
            };
            self.root_value(val);
            all_i32 &= val.is_i32();
            all_number &= val.is_number();
            self.array_values.push(val);
            self.skip()?;
            match self.peek()? {
                b',' => {
                    self.pos += 1;
                    self.skip()?;
                    if self.peek() == Some(b']') {
                        self.pos += 1;
                        break;
                    }
                }
                b']' => {
                    self.pos += 1;
                    break;
                }
                _ => return None,
            }
        }
        let values = &self.array_values[base..];
        let packed = if !cfg!(feature = "gc_zeal") && all_i32 {
            let count = values.len();
            if count <= 3 {
                let mut data = [0; 3];
                for (slot, value) in data.iter_mut().zip(values) {
                    *slot = value.as_i32_unchecked();
                }
                ElementsKind::InlineI32 {
                    len: count as u8,
                    data,
                }
            } else {
                ElementsKind::PackedI32(
                    values
                        .iter()
                        .map(|value| value.as_i32_unchecked())
                        .collect(),
                )
            }
        } else {
            ElementsKind::pack_json_values(values, all_i32, all_number)
        };
        let elements = self.heap.alloc_elements(packed);
        self.array_values.truncate(base);
        if let Some(id) = id {
            let mut header = self.heap.header(id);
            header.elements = Some(elements);
            self.heap.set_header(id, &header);
            return Some((Value::from_object(id), first_hint));
        }
        let mut header = ObjHeader::new(ObjectKind::Array);
        header.shape = ShapeId::DENSE_ARRAY;
        header.proto = self.proto_arr;
        header.elements = Some(elements);
        let id = self.heap.alloc_object(SlabClass::Class0, header);
        self.root_value(Value::from_object(id));
        Some((Value::from_object(id), first_hint))
    }
}

fn is_number_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'\\' | b'.')
}
