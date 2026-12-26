// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Replace one subtree range of records by another set of records in one linear pass.

use std::ops::Range;

use thin_vec::ThinVec;

use super::walk::nested::Mark;
use super::record::{
    BlockRecord, ParagraphOverflow, ParagraphRecord, PositionedRecord, RecordList, NO_RECORD,
    RECORD_DEAD, RECORD_FLOATED,
};
use super::walk::Records;
use crate::sweep::lines::{AtomicRange, ExclusionRange, ParagraphRange};

/// Marks a positioned record's containing block that lies outside the spliced range.
pub(super) const OUTSIDE: u32 = 1 << 31;

#[derive(Clone, Copy)]
struct Span {
    start: u32,
    end: u32,
    new: u32,
}

fn span(start: u32, end: u32, new: u32) -> Span {
    Span { start, end, new }
}

impl Span {
    fn rebase(self, local: u32) -> Result<u32, &'static str> {
        local.checked_add(self.start).ok_or("rebase")
    }

    fn shift(self, value: u32) -> Result<u32, &'static str> {
        if value < self.end {
            return Ok(value);
        }
        let delta = self.new as i64 - (self.end - self.start) as i64;
        u32::try_from(value as i64 + delta).map_err(|_| "shift")
    }

    fn shift_count(self, value: usize) -> Result<usize, &'static str> {
        Ok(self.shift(u32::try_from(value).map_err(|_| "mark")?)? as usize)
    }

    fn rebase_count(self, value: usize) -> Result<usize, &'static str> {
        Ok(self.rebase(u32::try_from(value).map_err(|_| "mark")?)? as usize)
    }
}

fn sub_mark(
    mark: &mut Mark,
    bases: (u32, u32, u32, u32, u32, u32, u32, u32),
) -> Result<(), &'static str> {
    let sub = |value: u32, base: u32| -> Result<u32, &'static str> {
        value.checked_sub(base).ok_or("extract")
    };
    let (s, p, o, a, ar, x, xr, pos) = bases;
    mark.block = sub(mark.block, s)?;
    mark.paragraph = sub(mark.paragraph, p)?;
    mark.paragraph_overflows = sub(mark.paragraph_overflows as u32, o)? as usize;
    mark.atomics = sub(mark.atomics as u32, a)? as usize;
    mark.atomic_ranges = sub(mark.atomic_ranges as u32, ar)? as usize;
    mark.exclusions = sub(mark.exclusions as u32, x)? as usize;
    mark.exclusion_ranges = sub(mark.exclusion_ranges as u32, xr)? as usize;
    mark.positioned = sub(mark.positioned as u32, pos)? as usize;
    Ok(())
}

#[derive(Clone, Copy)]
struct Spans {
    block: Span,
    paragraph: Span,
    overflows: Span,
    atomics: Span,
    atomic_ranges: Span,
    exclusions: Span,
    exclusion_ranges: Span,
    positioned: Span,
}

macro_rules! map_mark {
    ($spans:expr, $mark:expr, $u:ident, $c:ident) => {{
        $mark.block = $spans.block.$u($mark.block)?;
        $mark.paragraph = $spans.paragraph.$u($mark.paragraph)?;
        $mark.paragraph_overflows = $spans.overflows.$c($mark.paragraph_overflows)?;
        $mark.atomics = $spans.atomics.$c($mark.atomics)?;
        $mark.atomic_ranges = $spans.atomic_ranges.$c($mark.atomic_ranges)?;
        $mark.exclusions = $spans.exclusions.$c($mark.exclusions)?;
        $mark.exclusion_ranges = $spans.exclusion_ranges.$c($mark.exclusion_ranges)?;
        $mark.positioned = $spans.positioned.$c($mark.positioned)?;
        Ok(())
    }};
}

fn shift_mark(spans: Spans, mark: &mut Mark) -> Result<(), &'static str> {
    map_mark!(spans, mark, shift, shift_count)
}

fn rebase_mark(spans: Spans, mark: &mut Mark) -> Result<(), &'static str> {
    map_mark!(spans, mark, rebase, rebase_count)
}

fn find_span(
    len: u32,
    key: impl Fn(u32) -> Result<u32, &'static str>,
    s: u32,
    e: u32,
) -> Result<(u32, u32), &'static str> {
    let (mut first, mut last, mut gap, mut insert) = (None, 0u32, false, len);
    for at in 0..len {
        let value = key(at)?;
        if value >= s && value < e {
            if first.is_some() && gap {
                return Err("span gap");
            }
            first.get_or_insert(at);
            last = at + 1;
        } else if first.is_some() {
            gap = true;
        } else if insert == len && value >= e {
            insert = at;
        }
    }
    Ok(match first {
        Some(first) => (first, last),
        None => (insert, insert),
    })
}

fn range_span<T: ParagraphRange>(
    ranges: &[T],
    (p_s, p_e): (u32, u32),
    new_source: u32,
    new_ranges: u32,
) -> Result<(Span, Span), &'static str> {
    let (r_s, r_e) = find_span(
        ranges.len() as u32,
        |at| Ok(ranges.get(at as usize).ok_or("range")?.paragraph()),
        p_s,
        p_e,
    )?;
    let end_of = |at: u32| -> Result<u32, &'static str> {
        match at.checked_sub(1).and_then(|at| ranges.get(at as usize)) {
            Some(range) => range.start().checked_add(range.len()).ok_or("range"),
            None => Ok(0),
        }
    };
    let before = end_of(r_s)?;
    let inside = end_of(r_e)? - before;
    Ok((
        span(before, before + inside, new_source),
        span(r_s, r_e, new_ranges),
    ))
}

fn splice_vec<T: Copy>(
    items: &mut Vec<T>,
    span: Span,
    new: &[T],
    mut rebase: impl FnMut(&mut T) -> Result<(), &'static str>,
    mut shift: impl FnMut(&mut T) -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    let mut inserted = Vec::with_capacity(new.len());
    for item in new {
        let mut copy = *item;
        rebase(&mut copy)?;
        inserted.push(copy);
    }
    let (s, e) = (span.start as usize, span.end as usize);
    items.splice(s..e, inserted.iter().copied());
    for item in items.get_mut(s + inserted.len()..).ok_or("vec")? {
        shift(item)?;
    }
    Ok(())
}

fn fix_range<T: ParagraphRange + Copy>(
    range: &mut T,
    paragraph: Span,
    source: Span,
    rebase: bool,
) -> Result<(), &'static str> {
    let (p, s) = if rebase {
        (
            paragraph.rebase(range.paragraph())?,
            source.rebase(range.start())?,
        )
    } else {
        (
            paragraph.shift(range.paragraph())?,
            source.shift(range.start())?,
        )
    };
    *range = range.with_place(p, s);
    Ok(())
}

fn splice_ranges<T: ParagraphRange + Copy, S: Copy>(
    ranges: &mut Vec<T>,
    source: &mut Vec<S>,
    spans: (Span, Span),
    new_ranges: &[T],
    new_source: &[S],
    paragraph: Span,
) -> Result<(), &'static str> {
    let (source_span, range_span) = spans;
    splice_vec(source, source_span, new_source, |_| Ok(()), |_| Ok(()))?;
    splice_vec(
        ranges,
        range_span,
        new_ranges,
        |range| fix_range(range, paragraph, source_span, true),
        |range| fix_range(range, paragraph, source_span, false),
    )
}

fn splice_list<T: Copy>(
    list: &mut RecordList<T>,
    span: Span,
    new: &RecordList<T>,
) -> Result<(), &'static str> {
    let mut entries = ThinVec::with_capacity(list.entries().len() + new.entries().len());
    for &(id, value) in list.entries() {
        if id < span.start {
            entries.push((id, value));
        } else if id >= span.end {
            entries.push((span.shift(id)?, value));
        }
    }
    for &(id, value) in new.entries() {
        entries.push((span.rebase(id)?, value));
    }
    *list.entries_mut() = entries;
    Ok(())
}

fn fix_overflow(
    overflow: &mut ParagraphOverflow,
    span: Span,
    rebase: bool,
) -> Result<(), &'static str> {
    overflow.paragraph = if rebase {
        span.rebase(overflow.paragraph)?
    } else {
        span.shift(overflow.paragraph)?
    };
    Ok(())
}

fn map_opt(value: u32, span: Span, rebase: bool) -> Result<u32, &'static str> {
    if value == NO_RECORD {
        return Ok(value);
    }
    if rebase {
        span.rebase(value)
    } else {
        span.shift(value)
    }
}

fn fix_positioned(
    position: &mut PositionedRecord,
    spans: Spans,
    rebase: bool,
) -> Result<(), &'static str> {
    position.block = if rebase && position.block != NO_RECORD && position.block & OUTSIDE != 0 {
        position.block & !OUTSIDE
    } else {
        map_opt(position.block, spans.block, rebase)?
    };
    position.origin = map_opt(position.origin, spans.block, rebase)?;
    position.paragraph = map_opt(position.paragraph, spans.paragraph, rebase)?;
    Ok(())
}

impl Records {
    /// Copy one subtree range into local records whose root is 0, with indices rebased.
    pub(super) fn extract(&self, range: Range<u32>) -> Result<Records, &'static str> {
        let (s, e) = (range.start, range.end);
        if s >= e || e > self.blocks.len() {
            return Err("range");
        }
        if !self.blocks.dense() || !self.paragraphs.dense() {
            return Err("chunk hole");
        }
        let root = *self.blocks.get(s).ok_or("old root")?;
        if root.end != e {
            return Err("root");
        }
        let sub = |value: u32, base: u32| -> Result<u32, &'static str> {
            value.checked_sub(base).ok_or("extract")
        };
        let mut local = Records::default();
        for at in s..e {
            let block = *self.blocks.get(at).ok_or("block")?;
            if block.flags & RECORD_FLOATED != 0 {
                local.has_floats = true;
            }
            let parent = if block.parent == NO_RECORD || block.parent < s || block.parent >= e {
                NO_RECORD
            } else {
                sub(block.parent, s)?
            };
            let cold = *self.blocks.cold(at).ok_or("block")?;
            local.blocks.push(
                BlockRecord {
                    parent,
                    end: sub(block.end, s)?,
                    ..block
                },
                cold,
            );
        }
        let (p_s, p_e) = find_span(
            self.paragraphs.len(),
            |at| Ok(self.paragraphs.get(at).ok_or("paragraph")?.block),
            s,
            e,
        )?;
        for at in p_s..p_e {
            let paragraph = *self.paragraphs.get(at).ok_or("paragraph")?;
            local.paragraphs.push(ParagraphRecord {
                block: sub(paragraph.block, s)?,
                ..paragraph
            });
        }
        let (o_s, o_e) = find_span(
            self.paragraph_overflows.len() as u32,
            |at| {
                Ok(self
                    .paragraph_overflows
                    .get(at as usize)
                    .ok_or("overflow")?
                    .paragraph)
            },
            p_s,
            p_e,
        )?;
        for overflow in &self.paragraph_overflows[o_s as usize..o_e as usize] {
            local.paragraph_overflows.push(ParagraphOverflow {
                paragraph: sub(overflow.paragraph, p_s)?,
                ..*overflow
            });
        }
        let (atomic_source, atomic_ranges) = range_span(
            &self.atomic_ranges,
            (p_s, p_e),
            self.atomics.len() as u32,
            self.atomic_ranges.len() as u32,
        )?;
        local.atomics.extend_from_slice(
            &self.atomics[atomic_source.start as usize..atomic_source.end as usize],
        );
        for at in atomic_ranges.start..atomic_ranges.end {
            let range = *self.atomic_ranges.get(at as usize).ok_or("range")?;
            local.atomic_ranges.push(AtomicRange {
                paragraph: sub(range.paragraph, p_s)?,
                start: sub(range.start, atomic_source.start)?,
                ..range
            });
        }
        let (exclusion_source, exclusion_ranges) = range_span(
            &self.exclusion_ranges,
            (p_s, p_e),
            self.exclusions.len() as u32,
            self.exclusion_ranges.len() as u32,
        )?;
        local.exclusions.extend_from_slice(
            &self.exclusions[exclusion_source.start as usize..exclusion_source.end as usize],
        );
        for at in exclusion_ranges.start..exclusion_ranges.end {
            let range = *self.exclusion_ranges.get(at as usize).ok_or("range")?;
            local.exclusion_ranges.push(ExclusionRange {
                paragraph: sub(range.paragraph, p_s)?,
                start: sub(range.start, exclusion_source.start)?,
                ..range
            });
        }
        let (pos_s, pos_e) = find_span(
            self.positioned.len() as u32,
            |at| {
                let position = self.positioned.get(at as usize).ok_or("positioned")?;
                Ok(if position.origin != NO_RECORD {
                    position.origin
                } else {
                    position.block
                })
            },
            s,
            e,
        )?;
        for at in pos_s as usize..pos_e as usize {
            let position = *self.positioned.get(at as usize).ok_or("positioned")?;
            let inside = |value: u32, base: u32, end: u32| -> Result<u32, &'static str> {
                if value == NO_RECORD {
                    Ok(NO_RECORD)
                } else if value >= base && value < end {
                    sub(value, base)
                } else {
                    Err("positioned")
                }
            };
            let block = if position.block == NO_RECORD {
                NO_RECORD
            } else if position.block < s {
                0
            } else {
                inside(position.block, s, e)?
            };
            local.positioned.push(PositionedRecord {
                block,
                origin: inside(position.origin, s, e)?,
                paragraph: inside(position.paragraph, p_s, p_e)?,
                ..position
            });
        }
        local.recount_positioned();
        for &(id, value) in self.margins.entries() {
            if id >= s && id < e {
                local.margins.insert(sub(id, s)?, value);
            }
        }
        for &(id, value) in self.captions.entries() {
            if id >= s && id < e {
                local.captions.insert(sub(id, s)?, value);
            }
        }
        for &(id, value) in self.borders.entries() {
            if id >= s && id < e {
                local.borders.insert(sub(id, s)?, value);
            }
        }
        self.leaf_spaces
            .copy_range(s, e, &mut local.leaf_spaces, |id| sub(id, s))?;
        let bases = (
            s,
            p_s,
            o_s,
            atomic_source.start,
            atomic_ranges.start,
            exclusion_source.start,
            exclusion_ranges.start,
            pos_s,
        );
        for &(id, saved) in self.reuse.saved.entries() {
            if id >= s && id < e {
                let mut copy = saved;
                sub_mark(&mut copy.inputs.start, bases)?;
                sub_mark(&mut copy.end, bases)?;
                local.reuse.saved.insert(sub(id, s)?, copy);
            }
        }
        local.first_dead = match self.first_dead {
            Some(first) if first >= s && first < e => Some(sub(first, s)?),
            _ => None,
        };
        Ok(local)
    }

    /// Replace the block range old by the blocks of new. new has local indices
    /// (its root is 0); the root keeps the old range's parent.
    pub(super) fn splice(&mut self, old: Range<u32>, new: Records) -> Result<(), &'static str> {
        let (s, e) = (old.start, old.end);
        let old_len = self.blocks.len() as usize;
        let new_len = new.blocks.len();
        if s >= e || e as usize > old_len || new_len == 0 {
            return Err("range");
        }
        if !self.blocks.dense()
            || !self.paragraphs.dense()
            || !new.blocks.dense()
            || !new.paragraphs.dense()
        {
            return Err("chunk hole");
        }
        let old_root = *self.blocks.get(s).ok_or("old root")?;
        let new_root = *new.blocks.get(0).ok_or("new root")?;
        let mut at = s;
        while at < e {
            let end = self.blocks.get(at).ok_or("old root")?.end;
            if end <= at {
                return Err("root");
            }
            at = end;
        }
        if at != e || new_root.end != new_len {
            return Err("root");
        }
        let (p_s, p_e) = find_span(
            self.paragraphs.len(),
            |at| Ok(self.paragraphs.get(at).ok_or("paragraph")?.block),
            s,
            e,
        )?;
        let (o_s, o_e) = find_span(
            self.paragraph_overflows.len() as u32,
            |at| {
                Ok(self
                    .paragraph_overflows
                    .get(at as usize)
                    .ok_or("overflow")?
                    .paragraph)
            },
            p_s,
            p_e,
        )?;
        let (atomic_source, atomic_ranges) = range_span(
            &self.atomic_ranges,
            (p_s, p_e),
            new.atomics.len() as u32,
            new.atomic_ranges.len() as u32,
        )?;
        let (exclusion_source, exclusion_ranges) = range_span(
            &self.exclusion_ranges,
            (p_s, p_e),
            new.exclusions.len() as u32,
            new.exclusion_ranges.len() as u32,
        )?;
        let (pos_s, pos_e) = find_span(
            self.positioned.len() as u32,
            |at| {
                let position = self.positioned.get(at as usize).ok_or("positioned")?;
                Ok(if position.origin != NO_RECORD {
                    position.origin
                } else {
                    position.block
                })
            },
            s,
            e,
        )?;
        let spans = Spans {
            block: span(s, e, new_len),
            paragraph: span(p_s, p_e, new.paragraphs.len()),
            overflows: span(o_s, o_e, new.paragraph_overflows.len() as u32),
            atomics: atomic_source,
            atomic_ranges,
            exclusions: exclusion_source,
            exclusion_ranges,
            positioned: span(pos_s, pos_e, new.positioned.len() as u32),
        };
        for (total, span) in [
            (old_len, spans.block),
            (self.paragraphs.len() as usize, spans.paragraph),
            (self.paragraph_overflows.len(), spans.overflows),
            (self.atomics.len(), spans.atomics),
            (self.atomic_ranges.len(), spans.atomic_ranges),
            (self.exclusions.len(), spans.exclusions),
            (self.exclusion_ranges.len(), spans.exclusion_ranges),
            (self.positioned.len(), spans.positioned),
        ] {
            if total - (span.end - span.start) as usize + span.new as usize > u32::MAX as usize {
                return Err("length");
            }
        }

        self.nodes_ready = false;
        self.has_floats |= new.has_floats;
        self.blocks.replace_range(s, e, &new.blocks)?;
        for at in 0..new_len {
            let local = *new.blocks.get(at).ok_or("block")?;
            if local.flags & RECORD_FLOATED != 0 {
                self.has_floats = true;
            }
            let parent = if at == 0 {
                old_root.parent
            } else {
                spans.block.rebase(local.parent)?
            };
            let block = self.blocks.get_mut(s + at).ok_or("block")?;
            block.parent = parent;
            block.end = spans.block.rebase(local.end)?;
        }
        let mut tail_dead = None;
        for at in s + new_len..self.blocks.len() {
            let block = self.blocks.get_mut(at).ok_or("block")?;
            if block.parent != NO_RECORD {
                block.parent = spans.block.shift(block.parent)?;
            }
            block.end = spans.block.shift(block.end)?;
            if block.flags & RECORD_DEAD != 0 {
                tail_dead = Some(tail_dead.map_or(at, |first: u32| first.min(at)));
            }
        }
        for at in 0..s {
            let block = self.blocks.get_mut(at).ok_or("block")?;
            if block.end > s {
                block.end = spans.block.shift(block.end)?;
            }
        }
        self.paragraphs.replace_range(p_s, p_e, &new.paragraphs)?;
        for at in 0..new.paragraphs.len() {
            let local = new.paragraphs.get(at).ok_or("paragraph")?.block;
            self.paragraphs.get_mut(p_s + at).ok_or("paragraph")?.block =
                spans.block.rebase(local)?;
        }
        for at in p_s + new.paragraphs.len()..self.paragraphs.len() {
            let paragraph = self.paragraphs.get_mut(at).ok_or("paragraph")?;
            paragraph.block = spans.block.shift(paragraph.block)?;
        }
        splice_vec(
            &mut self.paragraph_overflows,
            spans.overflows,
            &new.paragraph_overflows,
            |item| fix_overflow(item, spans.paragraph, true),
            |item| fix_overflow(item, spans.paragraph, false),
        )?;
        splice_ranges(
            &mut self.atomic_ranges,
            &mut self.atomics,
            (spans.atomics, spans.atomic_ranges),
            &new.atomic_ranges,
            &new.atomics,
            spans.paragraph,
        )?;
        splice_ranges(
            &mut self.exclusion_ranges,
            &mut self.exclusions,
            (spans.exclusions, spans.exclusion_ranges),
            &new.exclusion_ranges,
            &new.exclusions,
            spans.paragraph,
        )?;
        splice_vec(
            &mut self.positioned,
            spans.positioned,
            &new.positioned,
            |item| fix_positioned(item, spans, true),
            |item| fix_positioned(item, spans, false),
        )?;
        self.recount_positioned();
        splice_list(&mut self.margins, spans.block, &new.margins)?;
        splice_list(&mut self.captions, spans.block, &new.captions)?;
        splice_list(&mut self.borders, spans.block, &new.borders)?;
        self.leaf_spaces.splice(
            s,
            e,
            &new.leaf_spaces,
            |id| spans.block.shift(id),
            |id| spans.block.rebase(id),
        )?;

        let mut saved = ThinVec::new();
        for (id, entry) in self.reuse.saved.entries() {
            if *id < s {
                if entry.end.block <= s {
                    saved.push((*id, *entry));
                }
            } else if *id >= e {
                let mut copy = *entry;
                shift_mark(spans, &mut copy.inputs.start)?;
                shift_mark(spans, &mut copy.end)?;
                saved.push((spans.block.shift(*id)?, copy));
            }
        }
        for (id, entry) in new.reuse.saved.entries() {
            let mut copy = *entry;
            rebase_mark(spans, &mut copy.inputs.start)?;
            rebase_mark(spans, &mut copy.end)?;
            saved.push((spans.block.rebase(*id)?, copy));
        }
        *self.reuse.saved.entries_mut() = saved;
        let mut hits = ThinVec::new();
        let mut removed = 0u32;
        for (id, count) in self.reuse.hits.entries() {
            let end = id.checked_add(*count).ok_or("hits")?;
            if *id < s && end <= s {
                hits.push((*id, *count));
            } else if *id < e {
                removed = removed.checked_add(*count).ok_or("hits")?;
            } else {
                hits.push((spans.block.shift(*id)?, *count));
            }
        }
        for (id, count) in new.reuse.hits.entries() {
            hits.push((spans.block.rebase(*id)?, *count));
        }
        *self.reuse.hits.entries_mut() = hits;
        self.skipped = self
            .skipped
            .checked_sub(removed)
            .ok_or("skipped")?
            .checked_add(new.skipped)
            .ok_or("skipped")?;

        let mut first_dead = tail_dead;
        let mut note = |at: u32| first_dead = Some(first_dead.map_or(at, |first| first.min(at)));
        if let Some(first) = self.first_dead {
            if first < s {
                note(first);
            } else if first >= e {
                note(spans.block.shift(first)?);
            }
        }
        if let Some(first) = new.first_dead {
            note(spans.block.rebase(first)?);
        }
        self.first_dead = first_dead;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fc::inline::AtomicSpec;
    use crate::geometry::{PhysicalEdges, PhysicalSize};
    use crate::sweep::lines::AtomicRange;
    use crate::sweep::record::{BlockCold, BlockRecord, ParagraphRecord};
    use wave_dom::NodeId;

    fn block(node: u32, parent: u32, end: u32) -> Result<(BlockRecord, BlockCold), &'static str> {
        let hot = BlockRecord {
            node: NodeId::from_raw(node).ok_or("node")?,
            parent,
            end,
            flags: 0,
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        };
        let cold = BlockCold {
            first_baseline: 0.0,
            last_baseline: 0.0,
            margin_top: 0.0,
            margin_bottom: 0.0,
            reach_top: 0.0,
            reach_bottom: 0.0,
            key: [0; 2],
        };
        Ok((hot, cold))
    }

    fn records(blocks: &[(u32, u32)]) -> Result<Records, &'static str> {
        let mut records = Records::default();
        for (at, &(parent, end)) in blocks.iter().enumerate() {
            let (hot, cold) = block(100 + at as u32, parent, end)?;
            records.blocks.push(hot, cold);
        }
        Ok(records)
    }

    fn check(records: &Records, blocks: &[(u32, u32)]) -> Result<(), &'static str> {
        if records.blocks.len() as usize != blocks.len() {
            return Err("len");
        }
        for (at, &(parent, end)) in blocks.iter().enumerate() {
            let block = records.blocks.get(at as u32).ok_or("block")?;
            if block.parent != parent || block.end != end {
                return Err("block");
            }
        }
        Ok(())
    }

    fn base() -> Result<Records, &'static str> {
        records(&[(NO_RECORD, 5), (0, 3), (1, 3), (0, 4), (0, 5)])
    }

    #[test]
    fn equal() -> Result<(), &'static str> {
        let mut page = base()?;
        let new = records(&[(NO_RECORD, 2), (0, 2)])?;
        page.splice(1..3, new)?;
        check(&page, &[(NO_RECORD, 5), (0, 3), (1, 3), (0, 4), (0, 5)])
    }

    #[test]
    fn grow() -> Result<(), &'static str> {
        let mut page = base()?;
        let new = records(&[(NO_RECORD, 3), (0, 2), (0, 3)])?;
        page.splice(1..3, new)?;
        check(
            &page,
            &[(NO_RECORD, 6), (0, 4), (1, 3), (1, 4), (0, 5), (0, 6)],
        )
    }

    #[test]
    fn shrink() -> Result<(), &'static str> {
        let mut page = base()?;
        let new = records(&[(NO_RECORD, 1)])?;
        page.splice(1..3, new)?;
        check(&page, &[(NO_RECORD, 4), (0, 2), (0, 3), (0, 4)])
    }

    #[test]
    fn at_start() -> Result<(), &'static str> {
        let mut page = base()?;
        let new = records(&[(NO_RECORD, 2), (0, 2)])?;
        page.splice(0..5, new)?;
        check(&page, &[(NO_RECORD, 2), (0, 2)])
    }

    #[test]
    fn at_end() -> Result<(), &'static str> {
        let mut page = base()?;
        let new = records(&[(NO_RECORD, 3), (0, 2), (0, 3)])?;
        page.splice(3..5, new)?;
        check(
            &page,
            &[(NO_RECORD, 6), (0, 3), (1, 3), (0, 6), (3, 5), (3, 6)],
        )
    }

    #[test]
    fn a_range_that_cuts_a_sibling_is_refused() -> Result<(), &'static str> {
        let mut page = records(&[(NO_RECORD, 6), (0, 2), (0, 5), (2, 4), (2, 5), (0, 6)])?;
        let new = records(&[(NO_RECORD, 1)])?;
        assert_eq!(page.splice(1..4, new), Err("root"));
        Ok(())
    }

    #[test]
    fn nested() -> Result<(), &'static str> {
        let mut page = base()?;
        let new = records(&[(NO_RECORD, 3), (0, 3), (1, 3)])?;
        page.splice(1..3, new)?;
        check(
            &page,
            &[(NO_RECORD, 6), (0, 4), (1, 4), (2, 4), (0, 5), (0, 6)],
        )
    }

    #[test]
    fn against_fresh() -> Result<(), &'static str> {
        let mut page = base()?;
        let text = |block: u32, first: u32| -> Result<ParagraphRecord, &'static str> {
            Ok(ParagraphRecord {
                block,
                first: NodeId::from_raw(first).ok_or("node")?,
                lines: 1,
                y: 0.0,
                height: 1.0,
                first_baseline: 1.0,
                last_top: 0.0,
                last_ascent: 1.0,
                widths: [0.0; 2],
            })
        };
        let mut tail = text(3, 7)?;
        tail.lines = 2;
        page.paragraphs.push(text(2, 5)?);
        page.paragraphs.push(tail);
        page.atomics.push(AtomicSpec {
            node: NodeId::from_raw(9).ok_or("node")?,
            size: PhysicalSize {
                width: 1.0,
                height: 1.0,
            },
            margins: PhysicalEdges::default(),
            baseline: 1.0,
        });
        page.atomic_ranges.push(AtomicRange {
            paragraph: 0,
            start: 0,
            len: 1,
            block_basis: None,
        });
        page.margins.insert(2, PhysicalEdges::default());
        page.margins.insert(3, PhysicalEdges::default());
        page.positioned.push(PositionedRecord {
            node: NodeId::from_raw(8).ok_or("node")?,
            block: 2,
            paragraph: 0,
            line: 0,
            offset: 0.0,
            position: None,
            origin: 2,
            logical: false,
            done: true,
            next: NO_RECORD,
        });
        let mut new = records(&[(NO_RECORD, 3), (0, 3), (1, 3)])?;
        new.paragraphs.push(text(2, 11)?);
        new.atomics.push(AtomicSpec {
            node: NodeId::from_raw(12).ok_or("node")?,
            size: PhysicalSize {
                width: 1.0,
                height: 1.0,
            },
            margins: PhysicalEdges::default(),
            baseline: 1.0,
        });
        new.atomic_ranges.push(AtomicRange {
            paragraph: 0,
            start: 0,
            len: 1,
            block_basis: None,
        });
        new.margins.insert(2, PhysicalEdges::default());
        new.positioned.push(PositionedRecord {
            node: NodeId::from_raw(13).ok_or("node")?,
            block: 1,
            paragraph: 0,
            line: 0,
            offset: 0.0,
            position: None,
            origin: 2,
            logical: false,
            done: true,
            next: NO_RECORD,
        });
        page.splice(1..3, new)?;
        let mut fresh = records(&[(NO_RECORD, 6), (0, 4), (1, 4), (2, 4), (0, 5), (0, 6)])?;
        fresh.paragraphs.push(text(3, 11)?);
        fresh.paragraphs.push(text(4, 7)?);
        fresh.atomics.push(AtomicSpec {
            node: NodeId::from_raw(12).ok_or("node")?,
            size: PhysicalSize {
                width: 1.0,
                height: 1.0,
            },
            margins: PhysicalEdges::default(),
            baseline: 1.0,
        });
        fresh.atomic_ranges.push(AtomicRange {
            paragraph: 0,
            start: 0,
            len: 1,
            block_basis: None,
        });
        fresh.margins.insert(3, PhysicalEdges::default());
        fresh.margins.insert(4, PhysicalEdges::default());
        fresh.positioned.push(PositionedRecord {
            node: NodeId::from_raw(13).ok_or("node")?,
            block: 2,
            paragraph: 0,
            line: 0,
            offset: 0.0,
            position: None,
            origin: 3,
            logical: false,
            done: true,
            next: NO_RECORD,
        });
        if page.blocks.len() != fresh.blocks.len() {
            return Err("blocks");
        }
        for at in 0..page.blocks.len() {
            let (a, b) = (
                page.blocks.get(at).ok_or("block")?,
                fresh.blocks.get(at).ok_or("block")?,
            );
            if a.parent != b.parent || a.end != b.end {
                return Err("block fields");
            }
        }
        if page.paragraphs.len() != fresh.paragraphs.len() {
            return Err("paragraphs");
        }
        for at in 0..page.paragraphs.len() {
            let (a, b) = (
                page.paragraphs.get(at).ok_or("paragraph")?,
                fresh.paragraphs.get(at).ok_or("paragraph")?,
            );
            if a.block != b.block {
                return Err("paragraph block");
            }
        }
        if page.atomic_ranges.len() != fresh.atomic_ranges.len()
            || page.positioned.len() != fresh.positioned.len()
            || page.margins.entries().len() != fresh.margins.entries().len()
        {
            return Err("tables");
        }
        if page.positioned.first().ok_or("positioned")?.block != 2
            || page.positioned.first().ok_or("positioned")?.paragraph != 0
        {
            return Err("positioned");
        }
        Ok(())
    }
}
