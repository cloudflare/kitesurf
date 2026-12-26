// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
#![allow(clippy::too_many_arguments)]
use std::sync::Arc;

use smallvec::SmallVec;

use super::buf::{copy_padded_key, is_plain_ordinary, rem_budget, write_scalar_cur};
use super::members::{ShapeWalk, build_shape_plan, read_plain_property_fast, try_inline_array_cur};
use super::stringify::{FastError, Serializer, has_own, is_exotic, write_json_key, write_string};
use super::{Ctx, is_callable};
use crate::atom::Atom;
use crate::builtins::check_json_depth;
use crate::heap::{ElementsKind, FLAG_CALLABLE, ObjHeader, ObjectKind};
use crate::value::{ObjectId, ShapeId, StringId, Value};
use crate::vm::name_lists::{JSON_LAYOUTS, JsonLayoutEntry, JsonPlainLayout, JsonShapePlan, NameLists};

pub(super) use super::buf::{write_ascii_json_fused, write_f64_to_buf, write_i32_to_buf};

pub(crate) enum FastStep {
    Done,
    Pause(usize, ObjectId),
}

enum FastSlow {
    Callable(ObjectId),
    String(StringId),
    BigInt,
    Value(Value),
    Child(ObjectId),
}

enum FastInner {
    Done,
    Slow(usize, FastSlow),
    Error(FastError),
}

#[inline]
fn record_missed(missed: &mut SmallVec<[ShapeId; 16]>, shape: ShapeId) {
    if missed.len() < 32 && !missed.contains(&shape) {
        missed.push(shape);
    }
}

macro_rules! fast_try {
    ($self:ident,$cond:expr,$e:expr) => {
        match $e {
            Ok(v) => v,
            Err(err) => {
                if $cond {
                    $self.pop_stack();
                }
                return Err(err);
            }
        }
    };
}
impl Serializer<'_> {
    pub(crate) fn direct_protos(&self) -> (Option<ObjectId>, Option<ObjectId>, bool, bool) {
        match &self.mode {
            super::stringify::Mode::Direct {
                object_proto,
                array_proto,
                object_proto_plain,
                array_proto_plain,
                ..
            } => (
                *object_proto,
                *array_proto,
                *object_proto_plain,
                *array_proto_plain,
            ),
            super::stringify::Mode::Raw | super::stringify::Mode::Picked(_) => {
                (None, None, false, false)
            }
        }
    }
    pub(crate) fn populate_missed_shapes(
        a: &mut [JsonLayoutEntry; JSON_LAYOUTS],
        m: &[ShapeId],
        ctx: &Ctx<'_>,
        dr: bool,
    ) {
        for &s in m {
            let slot = NameLists::json_layout_slot(s);
            if a[slot].shape != s {
                a[slot].shape = s;
                a[slot].plan = build_shape_plan(s, ctx, dr);
            }
        }
    }
    #[cold]
    #[inline(never)]
    fn check_callable_omitted(&mut self, h: &ObjHeader, ctx: &Ctx<'_>) -> Result<(), FastError> {
        if self.mode.is_direct()
            && (is_exotic(h)
                || has_own(ctx.heap, h, Atom::TO_JSON)
                || !self.is_plain_proto(ctx.heap, h.proto))
        {
            return Err(FastError::Fallback);
        }
        Ok(())
    }
    #[cold]
    #[inline(never)]
    fn write_child_none(
        &mut self,
        i: ObjectId,
        o: ObjectId,
        h: &ObjHeader,
        c: &Ctx<'_>,
        d: usize,
        s: &mut bool,
    ) -> Result<(), FastError> {
        if !*s {
            self.push_stack(i)?;
            *s = true;
        }
        self.write_object_with_header(o, h, c, d + 1, None)?;
        Ok(())
    }
    #[inline]
    fn write_dense_leaf(
        &mut self,
        kind: Option<&ElementsKind>,
        d: usize,
    ) -> Result<bool, FastError> {
        match kind {
            None | Some(ElementsKind::Empty) => self.out.push_ascii(b"[]"),
            Some(ElementsKind::InlineI32 { len, data }) => {
                let items = ElementsKind::inline_i32_slice(*len, data);
                self.write_i32_array(items, d);
            }
            Some(ElementsKind::PackedI32(items)) => self.write_i32_array(items, d),
            Some(ElementsKind::PackedF64(items)) => self.write_f64_array(items, d),
            Some(ElementsKind::PackedValues(_)) | Some(ElementsKind::InlineValue(_)) => {
                return Ok(false);
            }
            Some(ElementsKind::Sparse(_)) => return Err(FastError::Fallback),
        }
        Ok(true)
    }
    #[cold]
    #[inline(never)]
    fn write_tail_loop(
        &mut self,
        id: ObjectId,
        h: &ObjHeader,
        ctx: &Ctx<'_>,
        d: usize,
        f: &mut bool,
        l: &JsonPlainLayout,
        mut from: usize,
        cp: bool,
        st: &mut bool,
    ) -> Result<FastStep, FastError> {
        loop {
            match self.write_ascii_entries(id, h, ctx, d, f, l, from)? {
                None => return Ok(FastStep::Done),
                Some((idx, oid, oh)) => {
                    if cp {
                        return Ok(FastStep::Pause(idx, oid));
                    }
                    self.write_child_none(id, oid, &oh, ctx, d, st)?;
                    from = idx + 1;
                }
            }
        }
    }
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn write_uncached_plain_with_layouts(
        &mut self,
        parent_id: ObjectId,
        child_id: ObjectId,
        child_header: &ObjHeader,
        ctx: &Ctx<'_>,
        depth: usize,
        layouts: &[JsonLayoutEntry; JSON_LAYOUTS],
        parent_stacked: &mut bool,
        missed: &mut SmallVec<[ShapeId; 16]>,
    ) -> Result<(), FastError> {
        if !*parent_stacked {
            self.push_stack(parent_id)?;
            *parent_stacked = true;
        }
        check_json_depth(depth + 1).map_err(FastError::Error)?;
        let slots = match self.walk_shape_direct(child_header.shape, ctx)? {
            ShapeWalk::Indexed => {
                self.write_object_with_header(child_id, child_header, ctx, depth + 1, None)?;
                return Ok(());
            }
            ShapeWalk::Inline(slots) => slots,
        };
        self.out.push_ascii_byte(b'{');
        let mut first = true;
        let mut child_stacked = false;
        for (atom, offset) in slots {
            let value = read_plain_property_fast(ctx.heap, child_id, child_header, offset);
            if value.is_undefined() || value.is_symbol() {
                continue;
            }
            if let Some(grand_id) = value.as_object() {
                let grand_header = ctx.heap.header(grand_id);
                if is_callable(&grand_header) {
                    fast_try!(
                        self,
                        child_stacked,
                        self.check_callable_omitted(&grand_header, ctx)
                    );
                    continue;
                }
                let Some(key) = ctx.atoms.resolve(atom) else {
                    continue;
                };
                if !first {
                    self.out.push_ascii_byte(b',');
                }
                first = false;
                write_json_key(&mut self.out, key);
                self.out.push_ascii_byte(b':');
                fast_try!(
                    self,
                    child_stacked,
                    self.write_child_fast(
                        child_id,
                        grand_id,
                        &grand_header,
                        ctx,
                        depth + 1,
                        0,
                        layouts,
                        false,
                        &mut child_stacked,
                        missed,
                    )
                );
                continue;
            }
            let Some(key) = ctx.atoms.resolve(atom) else {
                continue;
            };
            if !first {
                self.out.push_ascii_byte(b',');
            }
            first = false;
            write_json_key(&mut self.out, key);
            self.out.push_ascii_byte(b':');
            if value.is_i32() {
                self.push_i32(value.as_i32_unchecked());
            } else if let Some(text) = value.as_string() {
                write_string(&mut self.out, text, ctx.heap);
            } else if value.is_f64() {
                self.push_f64(value.as_f64_unchecked());
            } else if let Some(flag) = value.as_bool() {
                self.out.push_ascii(if flag { b"true" } else { b"false" });
            } else if value.is_null() {
                self.out.push_ascii(b"null");
            } else if value.is_bigint() {
                self.bigint_error::<()>()?;
            } else {
                self.write_value(value, ctx, depth + 1, None)?;
            }
        }
        if child_stacked {
            self.pop_stack();
        }
        self.out.push_ascii_byte(b'}');
        Ok(())
    }

    #[inline(always)]
    fn write_child_fast(
        &mut self,
        id: ObjectId,
        oid: ObjectId,
        h: &ObjHeader,
        ctx: &Ctx<'_>,
        d: usize,
        idx: usize,
        ls: &[JsonLayoutEntry; JSON_LAYOUTS],
        cp: bool,
        st: &mut bool,
        ms: &mut SmallVec<[ShapeId; 16]>,
    ) -> Result<Option<(usize, ObjectId)>, FastError> {
        let (op, ap, opp, app) = self.direct_protos();
        if h.kind == ObjectKind::Array && h.shape == ShapeId::DENSE_ARRAY && h.proto == ap && app {
            check_json_depth(d + 1).map_err(FastError::Error)?;
            let kind = h.elements.and_then(|eid| ctx.heap.elements.get(eid));
            if self.write_dense_leaf(kind, d + 1)? {
                return Ok(None);
            }
            let items = match kind {
                Some(ElementsKind::PackedValues(i)) => i,
                Some(ElementsKind::InlineValue(v)) => core::slice::from_ref(v),
                _ => return Ok(None),
            };
            if cp && self.array_needs_pause(items, ctx, ls) {
                return Ok(Some((idx, oid)));
            }
            if !*st {
                self.push_stack(id)?;
                *st = true;
            }
            self.write_packed_values_fast(oid, items, ctx, d + 1, ls, false, ms)?;
            return Ok(None);
        }
        if h.kind == ObjectKind::Ordinary
            && h.shape == ShapeId::EMPTY
            && h.elements.is_none()
            && h.aux_u32 == 0
            && (h.flags & FLAG_CALLABLE) == 0
            && h.proto == op
            && opp
        {
            self.out.push_ascii(b"{}");
            return Ok(None);
        }
        if is_plain_ordinary(h, op, opp) {
            let slot = NameLists::json_layout_slot(h.shape);
            let entry = &ls[slot];
            if entry.shape == h.shape {
                match &entry.plan {
                    JsonShapePlan::Plain(l) if l.ascii => {
                        check_json_depth(d + 1).map_err(FastError::Error)?;
                        if !*st {
                            self.push_stack(id)?;
                            *st = true;
                        }
                        self.out.push_ascii_byte(b'{');
                        let mut f = true;
                        self.write_ascii_object_fast(
                            oid,
                            h,
                            ctx,
                            d + 1,
                            &mut f,
                            l.as_ref(),
                            0,
                            ls,
                            false,
                            false,
                            ms,
                        )?;
                        self.out.push_ascii_byte(b'}');
                        return Ok(None);
                    }
                    JsonShapePlan::Fallback => return Err(FastError::Fallback),
                    _ => {
                        if cp {
                            return Ok(Some((idx, oid)));
                        }
                        self.write_child_none(id, oid, h, ctx, d, st)?;
                        return Ok(None);
                    }
                }
            }
            if cp {
                return Ok(Some((idx, oid)));
            }
            record_missed(ms, h.shape);
            self.write_uncached_plain_with_layouts(id, oid, h, ctx, d, ls, st, ms)?;
            return Ok(None);
        }
        if cp {
            return Ok(Some((idx, oid)));
        }
        self.write_child_none(id, oid, h, ctx, d, st)?;
        Ok(None)
    }
    pub(crate) fn write_ascii_object_fast(
        &mut self,
        id: ObjectId,
        header: &ObjHeader,
        ctx: &Ctx<'_>,
        d: usize,
        first: &mut bool,
        layout: &JsonPlainLayout,
        start: usize,
        ls: &[JsonLayoutEntry; JSON_LAYOUTS],
        cp: bool,
        as_: bool,
        ms: &mut SmallVec<[ShapeId; 16]>,
    ) -> Result<FastStep, FastError> {
        let (_, ap, _, app) = self.direct_protos();
        let entries = &layout.entries;
        let cells = (usize::from(layout.max_offset) < usize::from(header.inline_cap))
            .then(|| {
                let base = id.raw() as usize + 2;
                let words = (usize::from(header.inline_cap) + 1) >> 1;
                ctx.heap.cells.get(base..base + words)
            })
            .flatten();
        let mut st = as_;
        let mut idx = start;
        while idx < entries.len() {
            let Some((cur, pos)) =
                self.out
                    .ensure_ascii_room(rem_budget(layout, idx, entries.len()))
            else {
                let r = self.write_tail_loop(id, header, ctx, d, first, layout, idx, cp, &mut st);
                if st && !as_ {
                    self.pop_stack();
                }
                return r;
            };
            let outcome = {
                let mut i = idx;
                let mut p = pos;
                loop {
                    if i >= entries.len() {
                        break (FastInner::Done, p);
                    }
                    let (es, ee, off) = entries[i];
                    let value = match cells {
                        Some(c) => Value(c[usize::from(off >> 1)][usize::from(off & 1)]),
                        None => read_plain_property_fast(ctx.heap, id, header, off),
                    };
                    if value.is_undefined() || value.is_symbol() {
                        i += 1;
                        continue;
                    }
                    let ks = es as usize + usize::from(*first);
                    let kl = ee as usize - ks;
                    if let Some(oid) = value.as_object() {
                        let oh = ctx.heap.header(oid);
                        if is_callable(&oh) {
                            break (FastInner::Slow(i, FastSlow::Callable(oid)), p);
                        }
                        p = copy_padded_key(cur, p, &layout.bytes, ks, kl);
                        *first = false;
                        let rem = rem_budget(layout, i, entries.len());
                        match try_inline_array_cur(cur, p, &oh, ctx, d, ap, app, rem) {
                            Ok(Some(n)) => {
                                p = n;
                                i += 1;
                                continue;
                            }
                            Ok(None) => {}
                            Err(err) => break (FastInner::Error(err), p),
                        }
                        break (FastInner::Slow(i, FastSlow::Child(oid)), p);
                    }
                    p = copy_padded_key(cur, p, &layout.bytes, ks, kl);
                    *first = false;
                    if let Some(n) = write_scalar_cur(cur, p, value, ctx) {
                        p = n;
                        i += 1;
                        continue;
                    }
                    if let Some(sid) = value.as_string() {
                        break (FastInner::Slow(i, FastSlow::String(sid)), p);
                    }
                    if value.is_bigint() {
                        break (FastInner::Slow(i, FastSlow::BigInt), p);
                    }
                    break (FastInner::Slow(i, FastSlow::Value(value)), p);
                }
            };
            let (inner, pos) = outcome;
            self.out.set_pos(pos);
            let (i, slow) = match inner {
                FastInner::Done => break,
                FastInner::Error(err) => {
                    if st && !as_ {
                        self.pop_stack();
                    }
                    return Err(err);
                }
                FastInner::Slow(i, slow) => (i, slow),
            };
            match slow {
                FastSlow::Callable(oid) => {
                    let h = ctx.heap.header(oid);
                    fast_try!(self, st && !as_, self.check_callable_omitted(&h, ctx));
                    idx = i + 1;
                }
                FastSlow::String(sid) => {
                    write_string(&mut self.out, sid, ctx.heap);
                    idx = i + 1;
                }
                FastSlow::BigInt => {
                    let err = match self.bigint_error::<()>() {
                        Err(e) => e,
                        Ok(()) => FastError::Fallback,
                    };
                    if st && !as_ {
                        self.pop_stack();
                    }
                    return Err(err);
                }
                FastSlow::Value(value) => {
                    fast_try!(self, st && !as_, self.write_value(value, ctx, d + 1, None));
                    idx = i + 1;
                }
                FastSlow::Child(oid) => {
                    let h = ctx.heap.header(oid);
                    let action = self.write_child_fast(id, oid, &h, ctx, d, i, ls, cp, &mut st, ms);
                    match action {
                        Ok(None) => idx = i + 1,
                        Ok(Some((pi, pobj))) => {
                            if st && !as_ {
                                self.pop_stack();
                            }
                            return Ok(FastStep::Pause(pi, pobj));
                        }
                        Err(err) => {
                            if st && !as_ {
                                self.pop_stack();
                            }
                            return Err(err);
                        }
                    }
                }
            }
        }
        if st && !as_ {
            self.pop_stack();
        }
        Ok(FastStep::Done)
    }
    pub(crate) fn write_packed_values_fast(
        &mut self,
        aid: ObjectId,
        items: &[Value],
        ctx: &Ctx<'_>,
        d: usize,
        ls: &[JsonLayoutEntry; JSON_LAYOUTS],
        as_: bool,
        ms: &mut SmallVec<[ShapeId; 16]>,
    ) -> Result<(), FastError> {
        self.out.push_ascii_byte(b'[');
        let mut pushed = false;
        for (index, &value) in items.iter().enumerate() {
            if index > 0 {
                self.out.push_ascii_byte(b',');
            }
            if value.is_empty() {
                if pushed {
                    self.pop_stack();
                }
                return Err(FastError::Fallback);
            }
            if value.is_undefined() || value.is_symbol() {
                self.out.push_ascii(b"null");
                continue;
            }
            if let Some(oid) = value.as_object() {
                if !pushed && !as_ {
                    fast_try!(self, pushed, self.push_stack(aid));
                    pushed = true;
                }
                let h = ctx.heap.header(oid);
                if is_callable(&h) {
                    fast_try!(self, pushed, self.check_callable_omitted(&h, ctx));
                    self.out.push_ascii(b"null");
                    continue;
                }
                let action =
                    self.write_child_fast(aid, oid, &h, ctx, d, 0, ls, false, &mut pushed, ms);
                fast_try!(self, pushed, action);
                continue;
            }
            if value.is_bigint() {
                let err = match self.bigint_error::<()>() {
                    Err(e) => e,
                    Ok(()) => FastError::Fallback,
                };
                if pushed {
                    self.pop_stack();
                }
                return Err(err);
            }
            if let Some(sid) = value.as_string() {
                write_string(&mut self.out, sid, ctx.heap);
                continue;
            }
            if value.is_i32() {
                self.push_i32(value.as_i32_unchecked());
                continue;
            }
            if value.is_f64() {
                self.push_f64(value.as_f64_unchecked());
                continue;
            }
            if let Some(flag) = value.as_bool() {
                self.out.push_ascii(if flag { b"true" } else { b"false" });
                continue;
            }
            if value.is_null() {
                self.out.push_ascii(b"null");
                continue;
            }
            let ok = fast_try!(self, pushed, self.write_value(value, ctx, d + 1, None));
            if !ok {
                self.out.push_ascii(b"null");
            }
        }
        if pushed {
            self.pop_stack();
        }
        self.out.push_ascii_byte(b']');
        Ok(())
    }
    fn planned_inner(
        &mut self,
        id: ObjectId,
        header: &ObjHeader,
        ctx: &Ctx<'_>,
        d: usize,
        first: &mut bool,
        ls: &mut [JsonLayoutEntry; JSON_LAYOUTS],
        slot: usize,
        mut start: usize,
        mut owned: Option<Arc<JsonPlainLayout>>,
        mut st: bool,
        as_: bool,
        mut ms: SmallVec<[ShapeId; 16]>,
    ) -> Result<(), FastError> {
        let direct = self.mode.is_direct();
        let mut result = Ok(());
        loop {
            let step;
            let count;
            if let Some(layout) = owned.as_deref() {
                let arr: &[JsonLayoutEntry; JSON_LAYOUTS] = &*ls;
                count = layout.entries.len();
                step = self.write_ascii_object_fast(
                    id, header, ctx, d, first, layout, start, arr, true, st, &mut ms,
                );
            } else {
                let arr: &[JsonLayoutEntry; JSON_LAYOUTS] = &*ls;
                let JsonShapePlan::Plain(layout) = &arr[slot].plan else {
                    break;
                };
                count = layout.entries.len();
                step = self.write_ascii_object_fast(
                    id,
                    header,
                    ctx,
                    d,
                    first,
                    layout.as_ref(),
                    start,
                    arr,
                    true,
                    st,
                    &mut ms,
                );
                if let Ok(FastStep::Pause(idx, _)) = &step
                    && *idx + 1 < count
                {
                    owned = Some(Arc::clone(layout));
                }
            }
            let (idx, oid) = match step {
                Ok(FastStep::Done) => {
                    if !ms.is_empty() {
                        Self::populate_missed_shapes(ls, &ms, ctx, direct);
                    }
                    break;
                }
                Ok(FastStep::Pause(idx, oid)) => {
                    if idx + 1 >= count {
                        owned = None;
                    }
                    (idx, oid)
                }
                Err(err) => {
                    result = Err(err);
                    break;
                }
            };
            if !ms.is_empty() {
                Self::populate_missed_shapes(ls, &ms, ctx, direct);
                ms.clear();
            }
            if !st {
                if let Err(err) = self.push_stack(id) {
                    result = Err(err);
                    break;
                }
                st = true;
            }
            let oh = ctx.heap.header(oid);
            if let Err(err) = self.write_object_with_header(oid, &oh, ctx, d + 1, Some(&mut *ls)) {
                result = Err(err);
                break;
            }
            start = idx + 1;
            if owned.is_none() {
                break;
            }
        }
        if st && !as_ {
            self.pop_stack();
        }
        result
    }
    pub(crate) fn write_planned_fast(
        &mut self,
        id: ObjectId,
        header: &ObjHeader,
        ctx: &Ctx<'_>,
        d: usize,
        first: &mut bool,
        ls: &mut [JsonLayoutEntry; JSON_LAYOUTS],
        slot: usize,
        as_: bool,
    ) -> Result<(), FastError> {
        self.planned_inner(
            id,
            header,
            ctx,
            d,
            first,
            ls,
            slot,
            0,
            None,
            as_,
            as_,
            SmallVec::new(),
        )
    }
    pub(crate) fn write_root_direct(
        &mut self,
        v: Value,
        c: &Ctx<'_>,
        ls: &mut [JsonLayoutEntry; JSON_LAYOUTS],
    ) -> Result<bool, FastError> {
        if !self.gap.is_empty() {
            return self.write_value(v, c, 0, Some(ls));
        }
        let Some(id) = v.as_object() else {
            return self.write_value(v, c, 0, Some(ls));
        };
        let h = c.heap.header(id);
        let (op, _, opp, _) = self.direct_protos();
        if !is_plain_ordinary(&h, op, opp) {
            return self.write_object_with_header(id, &h, c, 0, Some(ls));
        }
        let slot = NameLists::json_layout_slot(h.shape);
        if ls[slot].shape != h.shape {
            ls[slot].shape = h.shape;
            ls[slot].plan = build_shape_plan(h.shape, c, true);
        }
        if !matches!(&ls[slot].plan, JsonShapePlan::Plain(l) if l.ascii) {
            if matches!(&ls[slot].plan, JsonShapePlan::Fallback) {
                return Err(FastError::Fallback);
            }
            return self.write_object_with_header(id, &h, c, 0, Some(ls));
        }
        self.out.push_ascii_byte(b'{');
        let mut first = true;
        let mut ms: SmallVec<[ShapeId; 16]> = SmallVec::new();
        let step = {
            let arr: &[JsonLayoutEntry; JSON_LAYOUTS] = &*ls;
            let JsonShapePlan::Plain(l) = &arr[slot].plan else {
                return Err(FastError::Fallback);
            };
            self.write_ascii_object_fast(
                id,
                &h,
                c,
                0,
                &mut first,
                l.as_ref(),
                0,
                arr,
                true,
                false,
                &mut ms,
            )
        };
        match step {
            Ok(FastStep::Done) => {
                if !ms.is_empty() {
                    Self::populate_missed_shapes(ls, &ms, c, true);
                }
                self.out.push_ascii_byte(b'}');
                Ok(true)
            }
            Ok(FastStep::Pause(idx, oid)) => {
                let count = match &ls[slot].plan {
                    JsonShapePlan::Plain(l) => l.entries.len(),
                    _ => 0,
                };
                let owned = if idx + 1 < count {
                    match &ls[slot].plan {
                        JsonShapePlan::Plain(l) => Some(Arc::clone(l)),
                        _ => None,
                    }
                } else {
                    None
                };
                if !ms.is_empty() {
                    Self::populate_missed_shapes(ls, &ms, c, true);
                }
                self.push_stack(id)?;
                let oh = c.heap.header(oid);
                if let Err(err) = self.write_object_with_header(oid, &oh, c, 1, Some(ls)) {
                    self.pop_stack();
                    return Err(err);
                }
                if let Some(owned) = owned {
                    self.planned_inner(
                        id,
                        &h,
                        c,
                        0,
                        &mut first,
                        ls,
                        slot,
                        idx + 1,
                        Some(owned),
                        true,
                        false,
                        SmallVec::new(),
                    )?;
                } else {
                    self.pop_stack();
                }
                self.out.push_ascii_byte(b'}');
                Ok(true)
            }
            Err(err) => Err(err),
        }
    }
    pub(crate) fn write_value_array_fast(
        &mut self,
        items: &[Value],
        ctx: &Ctx<'_>,
        d: usize,
        arr: &mut [JsonLayoutEntry; JSON_LAYOUTS],
    ) -> Result<(), FastError> {
        let (op, _, opp, _) = self.direct_protos();
        for (index, &value) in items.iter().enumerate() {
            if index > 0 {
                self.out.push_ascii_byte(b',');
            }
            if value.is_empty() {
                return Err(FastError::Fallback);
            }
            let Some(oid) = value.as_object() else {
                if !self.write_value(value, ctx, d + 1, Some(arr))? {
                    self.out.push_ascii(b"null");
                }
                continue;
            };
            let h = ctx.heap.header(oid);
            if !is_plain_ordinary(&h, op, opp) {
                if !self.write_value(value, ctx, d + 1, Some(arr))? {
                    self.out.push_ascii(b"null");
                }
                continue;
            }
            let slot = NameLists::json_layout_slot(h.shape);
            if arr[slot].shape != h.shape {
                arr[slot].shape = h.shape;
                arr[slot].plan = build_shape_plan(h.shape, ctx, true);
            }
            let route = match &arr[slot].plan {
                JsonShapePlan::Plain(l) if l.ascii => 0u8,
                JsonShapePlan::Fallback => return Err(FastError::Fallback),
                _ => 1u8,
            };
            if route == 0 {
                check_json_depth(d + 1).map_err(FastError::Error)?;
                self.out.push_ascii_byte(b'{');
                let mut first = true;
                self.write_planned_fast(oid, &h, ctx, d + 1, &mut first, arr, slot, false)?;
                self.out.push_ascii_byte(b'}');
            } else {
                self.write_object_with_header(oid, &h, ctx, d + 1, Some(arr))?;
            }
        }
        Ok(())
    }
}
