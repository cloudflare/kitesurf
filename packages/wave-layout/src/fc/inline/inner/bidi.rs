// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Bidirectional paragraph resolution and edge ordering.

use crate::geometry::Direction;
use crate::sort::sort_keyed;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;
use style::values::computed::UnicodeBidi;
use super::{Atomic, bidi_part, Edge, Item, NodeId, Part, Visual, VisualItem};
use super::scratch::InlineScratch;
use wave_text::bidi_segment::{BidiRun, resolve_bidi_runs_known_ascii};

#[inline]
pub(crate) fn computed_unicode_bidi(
    doc: Option<&wave_dom::Document>,
    node: Option<NodeId>,
) -> UnicodeBidi {
    let (Some(doc), Some(node)) = (doc, node) else {
        return UnicodeBidi::Normal;
    };
    doc.with_computed_style(node, |cv| *cv.get_unicode_bidi())
        .unwrap_or(UnicodeBidi::Normal)
}

pub(super) fn bidi_wrap_chars(ub: UnicodeBidi, rtl: bool) -> (&'static str, &'static str) {
    match ub {
        UnicodeBidi::Isolate => (if rtl { "\u{2067}" } else { "\u{2066}" }, "\u{2069}"),
        UnicodeBidi::Plaintext => ("\u{2068}", "\u{2069}"),
        UnicodeBidi::IsolateOverride => {
            if rtl {
                ("\u{2067}\u{202E}", "\u{202C}\u{2069}")
            } else {
                ("\u{2066}\u{202D}", "\u{202C}\u{2069}")
            }
        }
        UnicodeBidi::Embed => (if rtl { "\u{202B}" } else { "\u{202A}" }, "\u{202C}"),
        UnicodeBidi::BidiOverride => (if rtl { "\u{202E}" } else { "\u{202D}" }, "\u{202C}"),
        UnicodeBidi::Normal => ("", ""),
    }
}

/// The bidi controls that wrap an element whose computed `unicode-bidi` is `ub`.
pub(super) fn bidi_wrap(ub: UnicodeBidi, direction: Direction) -> (&'static str, &'static str) {
    if matches!(ub, UnicodeBidi::Normal) {
        return ("", "");
    }
    bidi_wrap_chars(ub, direction == Direction::Rtl)
}

pub(super) fn inline_bidi_wrap(
    doc: Option<&wave_dom::Document>,
    node: Option<NodeId>,
    direction: Direction,
) -> (&'static str, &'static str) {
    bidi_wrap(computed_unicode_bidi(doc, node), direction)
}
fn is_bidi_paragraph_sep(ch: char) -> bool {
    matches!(
        ch,
        '\n' | '\r' | '\u{2028}' | '\u{2029}' | '\u{0085}' | '\u{001C}'..='\u{001E}'
    )
}

fn is_rtl_letter(ch: char) -> bool {
    let code = ch as u32;
    matches!(code, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF | 0x10800..=0x10FFF | 0x1E800..=0x1EFFF)
        && ch.is_alphabetic()
}

fn first_strong_is_rtl(text: &str) -> Option<bool> {
    let mut isolates = 0usize;
    for ch in text.chars() {
        match ch {
            '\u{2066}'..='\u{2068}' => isolates += 1,
            '\u{2069}' => isolates = isolates.saturating_sub(1),
            _ if isolates > 0 => {}
            '\u{200E}' => return Some(false),
            '\u{061C}' | '\u{200F}' => return Some(true),
            _ if is_rtl_letter(ch) => return Some(true),
            _ if ch.is_alphabetic() => return Some(false),
            _ => {}
        }
    }
    None
}

fn resolve_bidi_paragraph(
    text: &str,
    base: u32,
    tmp: &mut Vec<BidiRun>,
    out: &mut Vec<BidiRun>,
) -> bool {
    let rtl = first_strong_is_rtl(text).unwrap_or(false);
    resolve_bidi_runs_known_ascii(text, rtl, text.is_ascii(), tmp);
    for run in tmp.iter().copied() {
        out.push(BidiRun {
            start: run.start.saturating_add(base),
            end: run.end.saturating_add(base),
            level: run.level,
        });
    }
    rtl
}

// A plaintext paragraph's base direction also decides where `text-align: start` puts its lines,
// so each paragraph's start offset and direction are kept for the line plans.
pub(super) fn resolve_paragraph_bidi(s: &mut InlineScratch, plaintext: bool, base_rtl: bool) {
    let InlineScratch {
        collapsed_buf,
        para_bidi,
        bidi_tmp,
        para_base,
        ..
    } = s;
    para_bidi.clear();
    para_base.clear();
    if collapsed_buf.is_empty() {
        return;
    }
    if !plaintext {
        para_base.push((0, base_rtl));
        resolve_bidi_runs_known_ascii(
            collapsed_buf.as_str(),
            base_rtl,
            collapsed_buf.is_ascii(),
            para_bidi,
        );
        return;
    }
    let (mut start, mut index) = (0usize, 0usize);
    while index < collapsed_buf.len() {
        let Some(ch) = collapsed_buf[index..].chars().next() else {
            break;
        };
        index += ch.len_utf8();
        if !is_bidi_paragraph_sep(ch) {
            continue;
        }
        if ch == '\r' && collapsed_buf[index..].starts_with('\n') {
            index += 1;
        }
        let base = u32::try_from(start).unwrap_or(u32::MAX);
        let rtl = resolve_bidi_paragraph(&collapsed_buf[start..index], base, bidi_tmp, para_bidi);
        para_base.push((base, rtl));
        start = index;
    }
    if start < collapsed_buf.len() {
        let base = u32::try_from(start).unwrap_or(u32::MAX);
        let rtl = resolve_bidi_paragraph(&collapsed_buf[start..], base, bidi_tmp, para_bidi);
        para_base.push((base, rtl));
    }
}

pub(super) fn clip_bidi_runs(global: &[BidiRun], start: usize, end: usize, out: &mut Vec<BidiRun>) {
    out.clear();
    if start >= end {
        return;
    }
    if let [run] = global {
        let (rs, re) = (run.start as usize, run.end as usize);
        if rs <= start && end <= re {
            out.push(BidiRun {
                start: 0,
                end: u32::try_from(end - start).unwrap_or(u32::MAX),
                level: run.level,
            });
            return;
        }
    }
    // Runs are in text order and a text item overlaps few of them. Every item of a paragraph asks,
    // so starting from the first run would cost items times runs in mixed-direction text.
    let first = global.partition_point(|run| run.end as usize <= start);
    for run in &global[first..] {
        #[cfg(test)]
        crate::lookup_steps::record();
        let (rs, re) = (run.start as usize, run.end as usize);
        if rs >= end {
            break;
        }
        let (a, b) = (rs.max(start) - start, re.min(end) - start);
        if a < b {
            out.push(BidiRun {
                start: u32::try_from(a).unwrap_or(u32::MAX),
                end: u32::try_from(b).unwrap_or(u32::MAX),
                level: run.level,
            });
        }
    }
}

pub(super) fn bidi_level_at(runs: &[BidiRun], offset: u32) -> u8 {
    let index = runs.partition_point(|run| run.end <= offset);
    runs.get(index).map_or(0, |run| run.level)
}

pub(super) fn push_bidi_marker_parts(
    s: &mut InlineScratch,
    start: u32,
    len: u32,
    is_vertical: bool,
) -> u32 {
    let part_start = u32::try_from(s.parts_pool.len()).unwrap_or(u32::MAX);
    let InlineScratch {
        para_bidi,
        bidi,
        parts_pool,
        ..
    } = s;
    let end = (start as usize).saturating_add(len as usize);
    clip_bidi_runs(para_bidi.as_slice(), start as usize, end, bidi);
    if bidi.is_empty() {
        parts_pool.push(bidi_part(0, len, 0, is_vertical, start, 0.0, 0.0));
    } else {
        for run in bidi.iter().copied() {
            parts_pool.push(bidi_part(
                run.start,
                run.end,
                run.level,
                is_vertical,
                start,
                0.0,
                0.0,
            ));
        }
    }
    part_start
}
fn content_level(item: &Item, pool: &[Part], atomics: &[Atomic], first: bool) -> Option<u8> {
    match item {
        Item::Text(text) => {
            let parts = text.parts(pool);
            if first {
                parts
                    .iter()
                    .find(|part| !part.bidi_only)
                    .map(|part| part.level)
            } else {
                parts
                    .iter()
                    .rev()
                    .find(|part| !part.bidi_only)
                    .map(|part| part.level)
            }
        }
        Item::Atomic(index) => atomics.get(*index as usize).map(|atom| atom.level),
        _ => None,
    }
}
pub(super) fn assign_edge_levels(
    items: &mut [Item],
    edges: &mut [Edge],
    pool: &[Part],
    atomics: &[Atomic],
    stack: &mut Vec<usize>,
    pairs: &mut Vec<(usize, usize)>,
) {
    stack.clear();
    pairs.clear();
    if edges.is_empty() {
        return;
    }
    for (index, item) in items.iter().enumerate() {
        match item {
            Item::Edge(edge) if edges.get(*edge as usize).is_some_and(|edge| edge.start) => {
                stack.push(index)
            }
            Item::Edge(_) => {
                if let Some(start) = stack.pop() {
                    pairs.push((start, index));
                }
            }
            _ => {}
        }
    }
    for &(start, end) in pairs.iter() {
        let first =
            (start + 1..end).find_map(|i| content_level(items.get(i)?, pool, atomics, true));
        let last = (start + 1..end)
            .rev()
            .find_map(|i| content_level(items.get(i)?, pool, atomics, false));
        if let Some(level) = first {
            if let Some(Item::Edge(index)) = items.get(start) {
                if let Some(edge) = edges.get_mut(*index as usize) {
                    edge.level = level;
                }
            }
        }
        if let Some(level) = last {
            if let Some(Item::Edge(index)) = items.get(end) {
                if let Some(edge) = edges.get_mut(*index as usize) {
                    edge.level = level;
                }
            }
        }
    }
}

#[inline]
pub(super) fn mark_seen(s: &mut InlineScratch, node_id: NodeId) {
    if s.seen_nodes.last() != Some(&node_id) {
        s.seen_nodes.push(node_id);
    }
}

pub(super) fn compute_edge_ranges(
    items: &[Item],
    edges: &[Edge],
    ranges: &mut Vec<(usize, usize)>,
) {
    ranges.clear();
    ranges.resize(items.len(), (0, 0));
    if !items
        .iter()
        .any(|item| matches!(item, Item::Edge(index) if edges.get(*index as usize).is_some_and(|edge| edge.node_id.is_some())))
    {
        return;
    }
    let mut last_start: FxHashMap<NodeId, usize> = FxHashMap::default();
    for (idx, item) in items.iter().enumerate() {
        let Item::Edge(index) = item else { continue };
        let Some(edge) = edges.get(*index as usize) else {
            continue;
        };
        let Some(node) = edge.node_id else { continue };
        if edge.start {
            last_start.insert(node, idx);
        } else {
            ranges[idx] = (last_start.get(&node).copied().unwrap_or(0), idx);
        }
    }
    let mut next_end: FxHashMap<NodeId, usize> = FxHashMap::default();
    for (idx, item) in items.iter().enumerate().rev() {
        let Item::Edge(index) = item else { continue };
        let Some(edge) = edges.get(*index as usize) else {
            continue;
        };
        let Some(node) = edge.node_id else { continue };
        if edge.start {
            ranges[idx] = (idx, next_end.get(&node).copied().unwrap_or(items.len()));
        } else {
            next_end.insert(node, idx);
        }
    }
}

fn visual_content_item(items: &[Item], pool: &[Part], visual: Visual) -> Option<usize> {
    match visual {
        Visual::Text(item, part_idx) => {
            let Some(Item::Text(text)) = items.get(item) else {
                return None;
            };
            let part = text.parts(pool).get(part_idx)?;
            (!part.bidi_only).then_some(item)
        }
        Visual::Edge(item) | Visual::Atomic(item) => Some(item),
    }
}

pub(super) fn inner_visual_span(
    items: &[Item],
    pool: &[Part],
    visuals: &[VisualItem],
    order: &[usize],
    lo: usize,
    hi: usize,
) -> Option<(usize, usize)> {
    let mut bounds: Option<(usize, usize)> = None;
    for (pos, &visual_idx) in order.iter().enumerate() {
        let Some(vi_item) = visual_content_item(items, pool, visuals[visual_idx].item) else {
            continue;
        };
        if vi_item > lo && vi_item < hi {
            bounds = Some(bounds.map_or((pos, pos), |(min_p, max_p)| {
                (min_p.min(pos), max_p.max(pos))
            }));
        }
    }
    bounds
}

pub(super) fn place_empty_span_edge(
    visuals: &[VisualItem],
    order: &mut Vec<usize>,
    visual_idx: usize,
    partner_item: usize,
    line_left: bool,
) {
    let Some(cur_pos) = order.iter().position(|&v| v == visual_idx) else {
        return;
    };
    let Some(partner_pos) = order
        .iter()
        .position(|&v| matches!(visuals[v].item, Visual::Edge(i) if i == partner_item))
    else {
        return;
    };
    if line_left && cur_pos > partner_pos {
        order.remove(cur_pos);
        order.insert(partner_pos, visual_idx);
    } else if !line_left && cur_pos < partner_pos {
        order.remove(cur_pos);
        order.insert(partner_pos, visual_idx);
    }
}

const NO_VISUAL: u32 = u32::MAX;
const SMALL_EDGE_REORDER: usize = 16;

const NO_NODE: u32 = NO_VISUAL;

struct InlineOrder<'a> {
    prev: &'a mut [u32],
    next: &'a mut [u32],
    label: &'a mut [u32],
    head: u32,
}

impl<'a> InlineOrder<'a> {
    fn new(
        order: &[usize],
        prev: &'a mut [u32],
        next: &'a mut [u32],
        label: &'a mut [u32],
    ) -> Self {
        let n = order.len();
        for (i, &v) in order.iter().enumerate() {
            if i > 0 {
                prev[v] = order[i - 1] as u32;
            }
            if i + 1 < n {
                next[v] = order[i + 1] as u32;
            }
        }
        let mut seq = Self {
            prev,
            next,
            label,
            head: if n == 0 { NO_NODE } else { order[0] as u32 },
        };
        seq.relabel();
        seq
    }
    fn relabel(&mut self) {
        let step = u32::try_from(u32::MAX as u64 / (self.label.len() as u64 + 1)).unwrap_or(1);
        let mut cur = self.head;
        let mut value = step;
        while cur != NO_NODE {
            self.label[cur as usize] = value;
            value = value.saturating_add(step);
            cur = self.next[cur as usize];
        }
    }
    fn link(&mut self, v: u32, prev: u32, next: u32) {
        (self.prev[v as usize], self.next[v as usize]) = (prev, next);
        if prev != NO_NODE {
            self.next[prev as usize] = v;
        } else {
            self.head = v;
        }
        if next != NO_NODE {
            self.prev[next as usize] = v;
        }
        let (lo, hi) = (
            if prev == NO_NODE {
                0
            } else {
                self.label[prev as usize]
            },
            if next == NO_NODE {
                u32::MAX
            } else {
                self.label[next as usize]
            },
        );
        if hi > lo + 1 {
            self.label[v as usize] = lo + (hi - lo) / 2;
        } else {
            self.relabel();
        }
    }
    fn remove(&mut self, v: u32) {
        let (p, n) = (self.prev[v as usize], self.next[v as usize]);
        if p != NO_NODE {
            self.next[p as usize] = n;
        } else {
            self.head = n;
        }
        if n != NO_NODE {
            self.prev[n as usize] = p;
        }
    }
    fn insert_before(&mut self, v: u32, anchor: u32) {
        let p = self.prev[anchor as usize];
        self.link(v, p, anchor);
    }
    fn insert_after(&mut self, v: u32, anchor: u32) {
        let n = self.next[anchor as usize];
        self.link(v, anchor, n);
    }
    fn place(&mut self, v: u32, anchor: u32, before: bool) {
        self.remove(v);
        if before {
            self.insert_before(v, anchor);
        } else {
            self.insert_after(v, anchor);
        }
    }
    fn before(&self, a: u32, b: u32) -> bool {
        self.label[a as usize] < self.label[b as usize]
    }
    fn write_to(&self, out: &mut Vec<usize>) {
        out.clear();
        let mut cur = self.head;
        while cur != NO_NODE {
            out.push(cur as usize);
            cur = self.next[cur as usize];
        }
    }
}

fn pick_before(a: u32, b: u32, order: &InlineOrder<'_>) -> u32 {
    if a == NO_VISUAL || b == NO_VISUAL {
        return if a == NO_VISUAL { b } else { a };
    }
    if order.before(a, b) {
        a
    } else {
        b
    }
}

fn pick_after(a: u32, b: u32, order: &InlineOrder<'_>) -> u32 {
    if a == NO_VISUAL || b == NO_VISUAL {
        return if a == NO_VISUAL { b } else { a };
    }
    if order.before(a, b) {
        b
    } else {
        a
    }
}

fn inner_visual_bounds(
    min_tree: &[u32],
    max_tree: &[u32],
    base: usize,
    order: &InlineOrder<'_>,
    ql: usize,
    qr: usize,
) -> (u32, u32) {
    let (mut l, mut r) = (ql + base, qr + base);
    let (mut min_v, mut max_v) = (NO_VISUAL, NO_VISUAL);
    while l < r {
        if l & 1 == 1 {
            min_v = pick_before(min_v, min_tree[l], order);
            max_v = pick_after(max_v, max_tree[l], order);
            l += 1;
        }
        if r & 1 == 1 {
            r -= 1;
            min_v = pick_before(min_v, min_tree[r], order);
            max_v = pick_after(max_v, max_tree[r], order);
        }
        l >>= 1;
        r >>= 1;
    }
    (min_v, max_v)
}

fn update_span_tree(
    min_tree: &mut [u32],
    max_tree: &mut [u32],
    base: usize,
    order: &InlineOrder<'_>,
    offset: usize,
    v: u32,
) {
    let mut i = base + offset;
    min_tree[i] = v;
    max_tree[i] = v;
    i >>= 1;
    while i > 0 {
        min_tree[i] = pick_before(min_tree[2 * i], min_tree[2 * i + 1], order);
        max_tree[i] = pick_after(max_tree[2 * i], max_tree[2 * i + 1], order);
        i >>= 1;
    }
}

pub(super) fn reorder_small(
    items: &[Item],
    pool: &[Part],
    visuals: &[VisualItem],
    order: &mut Vec<usize>,
    edges: &[(usize, usize, usize, usize, usize, bool)],
) {
    for &(_, item_idx, visual_idx, lo, hi, line_left) in edges {
        let Some((min_pos, max_pos)) = inner_visual_span(items, pool, visuals, order, lo, hi)
        else {
            let partner = if item_idx == lo { hi } else { lo };
            place_empty_span_edge(visuals, order, visual_idx, partner, line_left);
            continue;
        };
        let Some(cur_pos) = order.iter().position(|&v| v == visual_idx) else {
            continue;
        };
        order.remove(cur_pos);
        let target = if line_left {
            if cur_pos < min_pos {
                min_pos - 1
            } else {
                min_pos
            }
        } else {
            if cur_pos < max_pos {
                max_pos
            } else {
                max_pos + 1
            }
        };
        order.insert(target, visual_idx);
    }
}

#[cold]
#[inline(never)]
pub(super) fn reorder_large(
    items: &[Item],
    pool: &[Part],
    visuals: &[VisualItem],
    order: &mut Vec<usize>,
    item_range: (usize, usize),
    edges: &[(usize, usize, usize, usize, usize, bool)],
) {
    let (start, end) = item_range;
    let n_items = end.saturating_sub(start);
    if n_items == 0 {
        return;
    }
    let mut base = 1usize;
    while base < n_items {
        base <<= 1;
    }
    let n_visuals = order.len();
    let total = base * 4 + n_items + n_visuals * 3;
    let mut arena = vec![NO_VISUAL; total];
    let (min_tree, rest) = arena.split_at_mut(base * 2);
    let (max_tree, rest) = rest.split_at_mut(base * 2);
    let (edge_visual, rest) = rest.split_at_mut(n_items);
    let (prev, rest) = rest.split_at_mut(n_visuals);
    let (next, label) = rest.split_at_mut(n_visuals);
    let mut seq = InlineOrder::new(order, prev, next, label);
    for &visual_idx in order.iter() {
        let visual = visuals[visual_idx].item;
        if let Visual::Edge(item_idx) = visual {
            if item_idx >= start && item_idx < end {
                edge_visual[item_idx - start] = visual_idx as u32;
            }
        }
        let Some(item_idx) = visual_content_item(items, pool, visual) else {
            continue;
        };
        if item_idx < start || item_idx >= end {
            continue;
        }
        let leaf = base + item_idx - start;
        if min_tree[leaf] == NO_VISUAL {
            min_tree[leaf] = visual_idx as u32;
        }
        max_tree[leaf] = visual_idx as u32;
    }
    for i in (1..base).rev() {
        min_tree[i] = pick_before(min_tree[2 * i], min_tree[2 * i + 1], &seq);
        max_tree[i] = pick_after(max_tree[2 * i], max_tree[2 * i + 1], &seq);
    }
    for &(_, item_idx, visual_idx, lo, hi, line_left) in edges {
        let v = visual_idx as u32;
        let (ql, qr) = ((lo + 1).max(start), hi.min(end));
        let inner = if ql < qr {
            inner_visual_bounds(min_tree, max_tree, base, &seq, ql - start, qr - start)
        } else {
            (NO_VISUAL, NO_VISUAL)
        };
        let moved = if inner.0 != NO_VISUAL {
            seq.place(v, if line_left { inner.0 } else { inner.1 }, line_left);
            true
        } else {
            let partner = if item_idx == lo { hi } else { lo };
            let Some(partner_v) = partner
                .checked_sub(start)
                .and_then(|off| edge_visual.get(off).copied())
                .filter(|&p| p != NO_VISUAL && p != v)
            else {
                continue;
            };
            let move_edge = if line_left {
                !seq.before(v, partner_v)
            } else {
                seq.before(v, partner_v)
            };
            if move_edge {
                seq.place(v, partner_v, line_left);
            }
            move_edge
        };
        if moved {
            if let Some(off) = item_idx.checked_sub(start).filter(|&off| off < n_items) {
                update_span_tree(min_tree, max_tree, base, &seq, off, v);
            }
        }
    }
    seq.write_to(order);
}

// CSS2.1 §8.6: place line-left/line-right inline box edges at visual box extremes.
pub(super) fn reorder_inline_edges_for_bidi(
    items: &[Item],
    pool: &[Part],
    edge_pool: &[Edge],
    visuals: &[VisualItem],
    order: &mut Vec<usize>,
    item_range: (usize, usize),
    ranges: &[(usize, usize)],
) {
    let mut edges: SmallVec<[(usize, usize, usize, usize, usize, bool); 8]> = SmallVec::new();
    for (visual_idx, entry) in visuals.iter().enumerate() {
        let Visual::Edge(item_idx) = entry.item else {
            continue;
        };
        let Some(Item::Edge(index)) = items.get(item_idx).copied() else {
            continue;
        };
        let Some(edge) = edge_pool.get(index as usize) else {
            continue;
        };
        if edge.node_id.is_none() {
            continue;
        }
        let (lo, hi) = ranges
            .get(item_idx)
            .copied()
            .unwrap_or((item_idx, item_idx));
        edges.push((
            hi.saturating_sub(lo),
            item_idx,
            visual_idx,
            lo,
            hi,
            edge.is_line_left(),
        ));
    }
    if edges.is_empty() {
        return;
    }
    sort_keyed(&mut edges, &mut |edge| (edge.0, edge.1));
    if edges.len() <= SMALL_EDGE_REORDER {
        reorder_small(items, pool, visuals, order, &edges);
    } else {
        reorder_large(items, pool, visuals, order, item_range, &edges);
    }
}
