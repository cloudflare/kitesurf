// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `text-spacing-trim`: adjacent fullwidth punctuation marks share half an em.

use super::{InlineScratch, Item, Part, Plan, ShapedGlyph, ShapedRun};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Punct {
    Cl,
    Op,
    /// Blank on both sides: a middle dot, a colon or an ideographic space.
    Middle,
    /// Quotes keep their width, but the marks around them close up.
    OpenQuote,
    CloseQuote,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Trimmed {
    Left,
    Right,
}

/// Which of two adjacent marks loses its blank half.
pub(super) fn trimmed_mark(left: Punct, right: Punct) -> Option<Trimmed> {
    use Punct::{Cl, CloseQuote, Middle, Op, OpenQuote};
    match (left, right) {
        (Cl, Cl | Middle | CloseQuote) => Some(Trimmed::Left),
        (Cl | Op | Middle | OpenQuote, Op) => Some(Trimmed::Right),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct CharRef {
    class: Punct,
    part: u32,
    glyph: u32,
    glyph_count: u16,
    trim_allowed: bool,
    vertical: bool,
    first_in_part: bool,
    last_in_part: bool,
}

/// Trim fullwidth punctuation pairs in the shaped items of a pass.
pub(super) fn apply(s: &mut InlineScratch) {
    let InlineScratch {
        collapsed_buf,
        items,
        parts_pool,
        shaped,
        ..
    } = s;
    let mut prev: Option<CharRef> = None;
    for &item in items.iter() {
        match item {
            Item::Edge(edge) => {
                if edge.width != 0.0 || edge.margin != 0.0 {
                    prev = None;
                }
            }
            Item::Text(text) => {
                if text.mandatory {
                    prev = None;
                    continue;
                }
                prev = scan_item(
                    text.part_start,
                    text.part_len,
                    collapsed_buf.as_str(),
                    parts_pool.as_mut_slice(),
                    shaped.glyphs.as_mut_slice(),
                    prev,
                );
            }
            _ => prev = None,
        }
    }
}

fn scan_item(
    part_start: u32,
    part_len: u16,
    collapsed_buf: &str,
    parts_pool: &mut [Part],
    glyphs: &mut [ShapedGlyph],
    mut prev: Option<CharRef>,
) -> Option<CharRef> {
    let start_part = part_start as usize;
    let end_part = start_part
        .saturating_add(part_len as usize)
        .min(parts_pool.len());
    for part_index in start_part..end_part {
        let part = parts_pool[part_index];
        if part.bidi_only {
            continue;
        }
        if part.soft_hyphen {
            prev = None;
            continue;
        }
        let base = part.text_base as usize;
        let start = base.saturating_add(part.run.source_start as usize);
        let end = base
            .saturating_add(part.run.source_end as usize)
            .min(collapsed_buf.len());
        let Some(source) = collapsed_buf.get(start..end) else {
            continue;
        };
        if source.is_empty() {
            continue;
        }
        let run = part.run;
        let mut cursor = 0usize;
        for (offset, ch) in source.char_indices() {
            let Some(class) = punct_class(ch) else {
                prev = None;
                continue;
            };
            let cluster = run
                .source_start
                .saturating_add(u32::try_from(offset).unwrap_or(u32::MAX));
            let (glyph, glyph_count) = glyph_range(&*glyphs, &run, cluster, &mut cursor);
            let current = CharRef {
                class,
                part: u32::try_from(part_index).unwrap_or(u32::MAX),
                glyph,
                glyph_count,
                trim_allowed: part.spacing_trim,
                vertical: run.is_vertical,
                first_in_part: offset == 0,
                last_in_part: offset + ch.len_utf8() == source.len(),
            };
            if let Some(previous) = prev {
                trim_pair(parts_pool, &mut *glyphs, previous, current);
            }
            prev = Some(current);
        }
    }
    prev
}

fn trim_pair(parts: &mut [Part], glyphs: &mut [ShapedGlyph], left: CharRef, right: CharRef) {
    match trimmed_mark(left.class, right.class) {
        Some(Trimmed::Left) => trim_char(parts, glyphs, left, false),
        Some(Trimmed::Right) => trim_char(parts, glyphs, right, true),
        None => {}
    }
}

fn trim_char(parts: &mut [Part], glyphs: &mut [ShapedGlyph], target: CharRef, leading: bool) {
    if !target.trim_allowed {
        return;
    }
    let Some(part) = parts.get_mut(target.part as usize) else {
        return;
    };
    let font_size = part.run.font_size_px;
    if !(font_size > 0.0) {
        return;
    }
    let start = target.glyph as usize;
    let end = start.saturating_add(target.glyph_count as usize);
    let glyph_advance = if target.glyph_count > 0 {
        glyphs
            .get(start..end)
            .unwrap_or(&[])
            .iter()
            .map(|glyph| {
                if target.vertical {
                    glyph.y_advance
                } else {
                    glyph.x_advance
                }
            })
            .sum::<f32>()
    } else {
        part.run.advance
    };
    let amount = (font_size * 0.5).min(glyph_advance * 0.5);
    if !(amount > 0.0) {
        return;
    }
    part.run.advance -= amount;
    if leading && target.first_in_part {
        part.trim_leading += amount;
    } else if !leading && target.last_in_part {
        part.trim_trailing += amount;
    }
    if target.glyph_count == 0 {
        return;
    }
    let Some(slice) = glyphs.get_mut(start..end) else {
        return;
    };
    if let Some(last) = slice.last_mut() {
        if target.vertical {
            last.y_advance -= amount;
        } else {
            last.x_advance -= amount;
        }
    }
    if leading {
        // A vertical run is drawn turned, so its x offset goes along the line as well.
        for glyph in slice.iter_mut() {
            glyph.x_offset -= amount;
        }
    }
}

fn glyph_range(
    glyphs: &[ShapedGlyph],
    run: &ShapedRun,
    cluster: u32,
    cursor: &mut usize,
) -> (u32, u16) {
    if run.glyph_len == 0 {
        return (u32::MAX, 0);
    }
    let start = run.glyph_start as usize;
    let end = start
        .saturating_add(run.glyph_len as usize)
        .min(glyphs.len());
    let slice = glyphs.get(start..end).unwrap_or(&[]);
    let first = if run.is_rtl {
        let Some(found) = slice.iter().position(|glyph| glyph.cluster == cluster) else {
            return (u32::MAX, 0);
        };
        found
    } else {
        while *cursor < slice.len() && slice[*cursor].cluster < cluster {
            *cursor += 1;
        }
        if *cursor >= slice.len() || slice[*cursor].cluster != cluster {
            return (u32::MAX, 0);
        }
        *cursor
    };
    let count = slice[first..]
        .iter()
        .take_while(|glyph| glyph.cluster == cluster)
        .count();
    let index = u32::try_from(start.saturating_add(first)).unwrap_or(u32::MAX);
    (index, u16::try_from(count).unwrap_or(u16::MAX))
}

pub(super) fn punct_class(ch: char) -> Option<Punct> {
    match ch {
        '\u{FF0C}' | '\u{3001}' | '\u{3002}' | '\u{FF0E}' | '\u{FF09}' | '\u{3009}'
        | '\u{300B}' | '\u{300D}' | '\u{300F}' | '\u{3011}' | '\u{3015}' | '\u{3017}'
        | '\u{3019}' | '\u{301B}' | '\u{301E}' | '\u{301F}' | '\u{FF3D}' | '\u{FF5D}'
        | '\u{FF60}' => Some(Punct::Cl),
        '\u{FF08}' | '\u{3008}' | '\u{300A}' | '\u{300C}' | '\u{300E}' | '\u{3010}'
        | '\u{3014}' | '\u{3016}' | '\u{3018}' | '\u{301A}' | '\u{301D}' | '\u{FF3B}'
        | '\u{FF5B}' | '\u{FF5F}' => Some(Punct::Op),
        '\u{B7}' | '\u{30FB}' | '\u{FF1A}' | '\u{FF1B}' | '\u{3000}' => Some(Punct::Middle),
        '\u{2018}' | '\u{201C}' => Some(Punct::OpenQuote),
        '\u{2019}' | '\u{201D}' => Some(Punct::CloseQuote),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct BoundaryChar {
    class: Punct,
    part: u32,
    offset: usize,
}

/// Undo a trim whose pair a line break separated, and give the width back to its line.
pub(super) fn restore_line_breaks(s: &mut InlineScratch) {
    let InlineScratch {
        collapsed_buf,
        items,
        parts_pool,
        shaped,
        plans,
        ..
    } = s;
    for plan_index in 0..plans.len().saturating_sub(1) {
        let boundary = plans[plan_index].end;
        if boundary == 0 || boundary >= items.len() || plans[plan_index + 1].start != boundary {
            continue;
        }
        let left = last_visible_char(
            collapsed_buf.as_str(),
            items.as_slice(),
            parts_pool.as_slice(),
            boundary,
        );
        let right = first_visible_char(
            collapsed_buf.as_str(),
            items.as_slice(),
            parts_pool.as_slice(),
            boundary,
        );
        let (Some(left), Some(right)) = (left, right) else {
            continue;
        };
        match trimmed_mark(left.class, right.class) {
            Some(Trimmed::Left) => undo_trim(
                left,
                plan_index,
                plans.as_mut_slice(),
                parts_pool.as_mut_slice(),
                shaped.glyphs.as_mut_slice(),
                false,
            ),
            Some(Trimmed::Right) => undo_trim(
                right,
                plan_index + 1,
                plans.as_mut_slice(),
                parts_pool.as_mut_slice(),
                shaped.glyphs.as_mut_slice(),
                true,
            ),
            None => {}
        }
    }
}

fn last_visible_char(
    collapsed_buf: &str,
    items: &[Item],
    parts: &[Part],
    boundary: usize,
) -> Option<BoundaryChar> {
    for index in (0..boundary.min(items.len())).rev() {
        match items[index] {
            Item::Edge(edge) if edge.width == 0.0 && edge.margin == 0.0 => continue,
            Item::Edge(_) => return None,
            Item::Text(text) => {
                if text.mandatory {
                    return None;
                }
                if text.part_len == 0 {
                    continue;
                }
                let found =
                    last_char_of_item(collapsed_buf, parts, text.part_start, text.part_len)?;
                return Some(found);
            }
            _ => return None,
        }
    }
    None
}

fn first_visible_char(
    collapsed_buf: &str,
    items: &[Item],
    parts: &[Part],
    boundary: usize,
) -> Option<BoundaryChar> {
    for index in boundary..items.len() {
        match items[index] {
            Item::Edge(edge) if edge.width == 0.0 && edge.margin == 0.0 => continue,
            Item::Edge(_) => return None,
            Item::Text(text) => {
                if text.mandatory {
                    return None;
                }
                if text.part_len == 0 {
                    continue;
                }
                let found =
                    first_char_of_item(collapsed_buf, parts, text.part_start, text.part_len)?;
                return Some(found);
            }
            _ => return None,
        }
    }
    None
}

fn last_char_of_item(
    collapsed_buf: &str,
    parts: &[Part],
    part_start: u32,
    part_len: u16,
) -> Option<BoundaryChar> {
    let start = part_start as usize;
    let end = start.saturating_add(part_len as usize).min(parts.len());
    for part_index in (start..end).rev() {
        let part = parts[part_index];
        if part.bidi_only {
            continue;
        }
        let Some(slice) = part_source(collapsed_buf, &part) else {
            continue;
        };
        let (offset, ch) = slice.char_indices().next_back()?;
        return Some(BoundaryChar {
            class: punct_class(ch)?,
            part: part_index as u32,
            offset,
        });
    }
    None
}

fn first_char_of_item(
    collapsed_buf: &str,
    parts: &[Part],
    part_start: u32,
    part_len: u16,
) -> Option<BoundaryChar> {
    let start = part_start as usize;
    let end = start.saturating_add(part_len as usize).min(parts.len());
    for part_index in start..end {
        let part = parts[part_index];
        if part.bidi_only {
            continue;
        }
        let Some(slice) = part_source(collapsed_buf, &part) else {
            continue;
        };
        let ch = slice.chars().next()?;
        return Some(BoundaryChar {
            class: punct_class(ch)?,
            part: part_index as u32,
            offset: 0,
        });
    }
    None
}

fn part_source<'a>(collapsed_buf: &'a str, part: &Part) -> Option<&'a str> {
    let base = part.text_base as usize;
    let start = base.saturating_add(part.run.source_start as usize);
    let end = base
        .saturating_add(part.run.source_end as usize)
        .min(collapsed_buf.len());
    collapsed_buf
        .get(start..end)
        .filter(|slice| !slice.is_empty())
}

fn undo_trim(
    ch: BoundaryChar,
    plan_index: usize,
    plans: &mut [Plan],
    parts: &mut [Part],
    glyphs: &mut [ShapedGlyph],
    leading: bool,
) {
    let Some(part) = parts.get_mut(ch.part as usize) else {
        return;
    };
    let amount = if leading {
        std::mem::take(&mut part.trim_leading)
    } else {
        std::mem::take(&mut part.trim_trailing)
    };
    if !(amount > 0.0) {
        return;
    }
    part.run.advance += amount;
    let run = part.run;
    let cluster = run
        .source_start
        .saturating_add(u32::try_from(ch.offset).unwrap_or(u32::MAX));
    if let Some((start, count)) = find_cluster(glyphs, &run, cluster) {
        if let Some(slice) = glyphs.get_mut(start..start + count) {
            if let Some(last) = slice.last_mut() {
                if run.is_vertical {
                    last.y_advance += amount;
                } else {
                    last.x_advance += amount;
                }
            }
            if leading {
                slice.iter_mut().for_each(|glyph| glyph.x_offset += amount);
            }
        }
    }
    if let Some(plan) = plans.get_mut(plan_index) {
        plan.used += amount;
    }
}

fn find_cluster(glyphs: &[ShapedGlyph], run: &ShapedRun, cluster: u32) -> Option<(usize, usize)> {
    if run.glyph_len == 0 {
        return None;
    }
    let start = run.glyph_start as usize;
    let end = start
        .saturating_add(run.glyph_len as usize)
        .min(glyphs.len());
    let slice = glyphs.get(start..end)?;
    let first = slice.iter().position(|glyph| glyph.cluster == cluster)?;
    let count = slice[first..]
        .iter()
        .take_while(|glyph| glyph.cluster == cluster)
        .count();
    Some((start + first, count))
}
