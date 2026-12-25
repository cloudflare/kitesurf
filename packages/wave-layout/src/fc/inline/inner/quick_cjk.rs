// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CJK text in the quick path: per-character advances and fast line breaks.

use wave_dom::Document;
use wave_text::shape::ShapeContext;
use wave_text::TextContext;

use super::quick::{self, Event, Kind, QItem, Quick};
use crate::style_extract::LineBreakStrictnessMode;
use super::quick_cjk_cache::{begin_event, char_adv, font_metrics, plain, trim_amount, Ctx, Trim};
use super::spacing_trim::{punct_class, trimmed_mark, Punct, Trimmed};
use super::*;

pub(super) use super::quick_cjk_cache::{trim_active, trim_reset, CjkCache};
const NO_LANG: u8 = 0;
const NO_SLOT: usize = usize::MAX;
const NS_KANA: [u32; 45] = [
    0x3041, 0x3043, 0x3045, 0x3047, 0x3049, 0x3063, 0x3083, 0x3085, 0x3087, 0x308E, 0x3095, 0x3096,
    0x309D, 0x309E, 0x30A1, 0x30A3, 0x30A5, 0x30A7, 0x30A9, 0x30C3, 0x30E3, 0x30E5, 0x30E7, 0x30EE,
    0x30F5, 0x30F6, 0x30FC, 0x30FD, 0x30FE, 0x31F0, 0x31F1, 0x31F2, 0x31F3, 0x31F4, 0x31F5, 0x31F6,
    0x31F7, 0x31F8, 0x31F9, 0x31FA, 0x31FB, 0x31FC, 0x31FD, 0x31FE, 0x31FF,
];
/// Whether `ch` is an ideograph, kana, Hangul syllable or CJK punctuation of known width.
pub(super) fn is_cjk(ch: char) -> bool {
    let code = ch as u32;
    if code < 0x3000 {
        return false;
    }
    matches!(
        code,
        0x3000..=0x303E
            | 0x3041..=0x3096
            | 0x309B..=0x309F
            | 0x30A0..=0x30FF
            | 0x31F0..=0x31FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFF01..=0xFFDC
            | 0x20000..=0x2FFFD
            | 0x30000..=0x3FFFD
    )
}
fn starts_ci(text: &str, prefix: &str) -> bool {
    text.as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}
/// Language class of a text node: 0 other, 1 ja, 2 zh-tw/hant, 3 zh-hk, 4 zh-mo, 5 other zh.
pub(super) fn lang_kind(doc: &Document, node: NodeId) -> u8 {
    let Some(lang) = node_language(Some(doc), Some(node)) else {
        return NO_LANG;
    };
    let lang = lang.trim();
    if starts_ci(lang, "ja") {
        1
    } else if starts_ci(lang, "zh-tw") || starts_ci(lang, "zh-hant") {
        2
    } else if starts_ci(lang, "zh-hk") {
        3
    } else if starts_ci(lang, "zh-mo") {
        4
    } else if starts_ci(lang, "zh") {
        5
    } else {
        NO_LANG
    }
}
const LANG_NAMES: [Option<&str>; 5] = [
    None,
    Some("ja"),
    Some("zh-tw"),
    Some("zh-hk"),
    Some("zh-mo"),
];
fn lang_name(kind: u8) -> Option<&'static str> {
    LANG_NAMES.get(kind as usize).copied().flatten()
}
fn apply_trim(
    quick: &mut Quick,
    text: &mut TextContext,
    ctx: Ctx<'_>,
    segment: &str,
    width: &mut f32,
) -> Option<()> {
    let style = ctx.boxes.style_by_id(ctx.style_id);
    let allowed = style.text_spacing_trim();
    let item = quick.items.len();
    let mut local = false;
    for ch in segment.chars() {
        let current = punct_class(ch);
        let cur_adv = match current {
            Some(Punct::Cl | Punct::Op) => char_adv(quick, text, ctx, ch)?.1,
            _ => 0.0,
        };
        if let (Some(previous), Some(now)) = (quick.cjk.trim.class, current) {
            let trim = quick.cjk.trim;
            match trimmed_mark(previous, now) {
                Some(Trimmed::Left) if trim.allowed => {
                    let amount = trim_amount(trim.font_size, trim.advance);
                    if amount > 0.0 {
                        if local {
                            *width -= amount;
                        } else if let Some(prev) = quick.items.get_mut(trim.item) {
                            prev.width -= amount;
                        }
                    }
                }
                Some(Trimmed::Right) if allowed => {
                    let amount = trim_amount(style.font_size, cur_adv);
                    if amount > 0.0 {
                        *width -= amount;
                    }
                }
                _ => {}
            }
        }
        quick.cjk.trim = match current {
            Some(now) => Trim::new(now, cur_adv, style.font_size, allowed, item),
            None => Trim::default(),
        };
        local = true;
    }
    Some(())
}

/// Update the spacing-trim state for a segment of text that holds no CJK characters.
pub(super) fn trim_plain(quick: &mut Quick, style: &BoxStyle, segment: &str) {
    if segment.is_ascii() {
        if quick.cjk.trim.class.is_some() {
            quick.cjk.trim = Trim::default();
        }
        return;
    }
    let allowed = style.text_spacing_trim();
    for ch in segment.chars() {
        let current = punct_class(ch);
        if let (Some(previous), Some(now)) = (quick.cjk.trim.class, current) {
            if matches!(trimmed_mark(previous, now), Some(Trimmed::Left)) && quick.cjk.trim.allowed
            {
                let trim = quick.cjk.trim;
                let amount = trim_amount(trim.font_size, trim.advance);
                if amount > 0.0 {
                    if let Some(prev) = quick.items.get_mut(trim.item) {
                        prev.width -= amount;
                    }
                }
            }
        }
        quick.cjk.trim = match current {
            Some(now) => Trim::new(now, 0.0, style.font_size, allowed, NO_SLOT),
            None => Trim::default(),
        };
    }
}

fn measure_cjk_run(
    quick: &mut Quick,
    text: &mut TextContext,
    ctx: Ctx<'_>,
    run: &str,
    trim: usize,
) -> Option<(f32, f32, f32, f32, f32)> {
    let first = run.chars().next()?;
    let (pick, first_adv) = char_adv(quick, text, ctx, first)?;
    if pick.font >= 0 {
        let (over, under, line_height) = font_metrics(quick, text, ctx, pick.font);
        if run.len() == first.len_utf8() {
            let trailing = if trim == 0 { first_adv } else { 0.0 };
            return Some((first_adv, trailing, over, under, line_height));
        }
        return plain(quick, text, ctx, run, trim, ShapeContext::default());
    }
    let (mut width, mut trailing) = (0.0f32, 0.0f32);
    for (offset, ch) in run.char_indices() {
        let adv = if offset == 0 {
            first_adv
        } else {
            let (other, adv) = char_adv(quick, text, ctx, ch)?;
            if other.font >= 0 || other.weight.to_bits() != pick.weight.to_bits() {
                return None;
            }
            adv
        };
        width += adv;
        if offset >= trim {
            trailing += adv;
        }
    }
    let (over, under, line_height) = font_metrics(quick, text, ctx, pick.font);
    Some((width, trailing, over, under, line_height))
}

fn measure_segment_runs(
    quick: &mut Quick,
    text: &mut TextContext,
    ctx: Ctx<'_>,
    segment: &str,
    trim: usize,
) -> Option<(f32, f32, f32, f32, f32)> {
    let (mut width, mut trailing, mut metrics) = (0.0f32, 0.0f32, (0.0f32, 0.0f32, 0.0f32));
    let mut start = 0usize;
    while start < segment.len() {
        let first = segment[start..].chars().next()?;
        let cjk = is_cjk(first);
        let mut end = start + first.len_utf8();
        while end < segment.len() {
            let ch = segment[end..].chars().next()?;
            if is_cjk(ch) != cjk {
                break;
            }
            end += ch.len_utf8();
        }
        let run = &segment[start..end];
        let run_trim = trim.saturating_sub(start);
        let (w, t, over, under, line_height) = if cjk {
            measure_cjk_run(quick, text, ctx, run, run_trim)?
        } else {
            plain(
                quick,
                text,
                ctx,
                run,
                run_trim.min(run.len()),
                ShapeContext::default(),
            )?
        };
        width += w;
        trailing += t;
        metrics = (
            metrics.0.max(over),
            metrics.1.max(under),
            metrics.2.max(line_height),
        );
        start = end;
    }
    apply_trim(quick, text, ctx, segment, &mut width)?;
    Some((width, trailing, metrics.0, metrics.1, metrics.2))
}

#[derive(Clone, Copy, PartialEq)]
enum B {
    Other,
    Id,
    Ns,
    Op,
    Cl,
    Mid,
    Qu,
    Sp,
    Al,
}

fn break_class(ch: char) -> B {
    let code = ch as u32;
    if ch == ' ' {
        return B::Sp;
    }
    if code < 128 {
        return if ch.is_ascii_alphanumeric() {
            B::Al
        } else {
            B::Other
        };
    }
    if matches!(code, 0x2018 | 0x2019 | 0x201C | 0x201D) {
        return B::Qu;
    }
    if (0x4E00..=0x9FFF).contains(&code) || (0xAC00..=0xD7A3).contains(&code) {
        return B::Id;
    }
    if let Some(class) = punct_class(ch) {
        return match class {
            Punct::Op => B::Op,
            Punct::Cl => B::Cl,
            Punct::Middle => B::Mid,
            Punct::OpenQuote | Punct::CloseQuote => B::Qu,
        };
    }
    if ((0x3040..=0x30FF).contains(&code) || (0x31F0..=0x31FF).contains(&code))
        && NS_KANA.binary_search(&code).is_ok()
    {
        return B::Ns;
    }
    if matches!(code, 0x301C | 0x309B | 0x309C | 0x30A0) {
        return B::Other;
    }
    if is_cjk(ch) {
        return B::Id;
    }
    B::Other
}

fn fast_break(a: B, b: B) -> bool {
    if a == B::Other || b == B::Other || b == B::Sp || b == B::Qu || a == B::Qu || a == B::Op {
        return false;
    }
    if b == B::Op {
        return a != B::Al;
    }
    if matches!(b, B::Cl | B::Mid | B::Ns) {
        return false;
    }
    !(a == B::Al && b == B::Al)
}

fn fast_breaks(source: &str, breaks: &mut Vec<BreakOpportunity>) -> bool {
    breaks.clear();
    let (mut prev, mut has_prev) = (B::Other, false);
    for (offset, ch) in source.char_indices() {
        let class = break_class(ch);
        if class == B::Other {
            return false;
        }
        if has_prev && fast_break(prev, class) {
            breaks.push(BreakOpportunity::new(
                u32::try_from(offset).unwrap_or(u32::MAX),
                false,
            ));
        }
        prev = class;
        has_prev = true;
    }
    true
}

pub(super) struct Job<'a, 'b> {
    pub(super) boxes: &'a BoxTree,
    pub(super) flow: &'a str,
    pub(super) events: &'a [Event],
    pub(super) index: usize,
    pub(super) source: &'a str,
    pub(super) style_id: StyleId,
    pub(super) qs: u32,
    pub(super) base: BaselineShift,
    pub(super) before: Option<&'a str>,
    pub(super) lang: u8,
    pub(super) breaks: &'b mut Vec<BreakOpportunity>,
}

/// Turn the text event at `index` into quick items when its source holds CJK characters.
pub(super) fn segment_text(
    quick: &mut Quick,
    text: &mut TextContext,
    job: Job<'_, '_>,
) -> Result<(char, i32, f32), u8> {
    let Job {
        boxes,
        flow,
        events,
        index,
        source,
        style_id,
        qs,
        base,
        before,
        lang,
        breaks,
    } = job;
    let style = boxes.style_by_id(style_id);
    let ctx = Ctx {
        boxes,
        style_id,
        qs,
    };
    let transform = style.text_transform_uppercase()
        || style.text_transform_lowercase()
        || style.text_transform_capitalize();
    if before.is_some() {
        return Err(quick::R_WORD_NONASCII);
    }
    let kind = lang & 0x3f;
    let language = lang_name(kind);
    quick.lang = language;
    begin_event(quick, text, qs, language);
    let cfg = LineBreakConfig {
        word_break: style.word_break,
        overflow_wrap: style.overflow_wrap,
        line_break: style.line_break,
        white_space: style.white_space,
        ja_zh_locale: kind != NO_LANG,
    };
    let boundary = quick::boundary_break(quick, flow, events, index, source, cfg);
    let keep = !style.white_space.collapses_spaces();
    let wrap = style.white_space.allows_wrap();
    let prewrap = style.white_space == WhiteSpaceMode::PreWrap;
    let break_spaces = style.white_space == WhiteSpaceMode::BreakSpaces;
    let fast = !keep
        && !break_spaces
        && matches!(
            style.line_break,
            LineBreakStrictnessMode::Auto | LineBreakStrictnessMode::Normal
        )
        && fast_breaks(source, breaks);
    if !fast {
        line_break_opportunities_configured(source, source.is_ascii(), cfg, breaks);
    }
    breaks.push(BreakOpportunity::new(
        u32::try_from(source.len()).unwrap_or(u32::MAX),
        keep && source.ends_with('\n'),
    ));
    let last_break = breaks.len() - 1;
    let extents = quick.style_list[qs as usize].extents;
    let (mut segment_start, mut first_segment) = (0usize, true);
    let mut last_char = source.chars().next().unwrap_or(' ');
    for (br_index, br) in breaks.iter().copied().enumerate() {
        let end = usize::try_from(br.byte_offset).unwrap_or(source.len());
        if end < segment_start || end > source.len() {
            continue;
        }
        let visible_end = if br.mandatory {
            source[..end]
                .char_indices()
                .next_back()
                .map_or(end, |(offset, _)| offset)
        } else {
            end
        };
        if visible_end > segment_start {
            let segment = &source[segment_start..visible_end];
            let mut transformed = String::new();
            let shaped = quick::transform_segment(
                style,
                transform,
                segment,
                quick::word_start_before(source, segment_start),
                &mut transformed,
            )?;
            let trim = if (keep && !wrap) || break_spaces {
                segment.len()
            } else {
                trim_end_ws_len(segment)
            };
            let break_after = if br.mandatory {
                false
            } else if br_index == last_break {
                boundary
            } else {
                wrap && !br.soft_hyphen
            };
            let after = if visible_end == source.len()
                && source.chars().next_back().is_some_and(joins_across)
            {
                let first = segment.chars().next().unwrap_or(' ');
                let (pick, _) = char_adv(quick, text, ctx, first).ok_or(quick::R_WORD_NONASCII)?;
                if pick.font < 0 {
                    None
                } else {
                    quick::join_after(
                        quick,
                        text,
                        boxes,
                        flow,
                        events,
                        index,
                        (pick.font, pick.weight),
                    )
                }
            } else {
                None
            };
            let context = ShapeContext {
                before: if first_segment {
                    before.unwrap_or("")
                } else {
                    ""
                },
                after: after.unwrap_or(""),
            };
            let (width, trailing, over, under, line_height) = if segment.chars().any(is_cjk) {
                if !context.before.is_empty() || !context.after.is_empty() {
                    return Err(quick::R_WORD_NONASCII);
                }
                measure_segment_runs(quick, text, ctx, shaped, trim)
                    .ok_or(quick::R_WORD_NONASCII)?
            } else {
                let measured =
                    plain(quick, text, ctx, shaped, trim, context).ok_or(quick::R_WORD_NONASCII)?;
                trim_plain(quick, style, shaped);
                measured
            };
            quick::push_item(
                quick,
                QItem {
                    kind: Kind::Text,
                    width,
                    trailing: if br.mandatory { 0.0 } else { trailing },
                    kept_space: if prewrap { trailing } else { 0.0 },
                    visible: content(segment, style.white_space),
                    break_after,
                    flags: 0,
                    base,
                    over,
                    under,
                    line_height,
                },
            );
            last_char = segment.chars().next().unwrap_or(' ');
            first_segment = false;
        }
        if br.mandatory {
            quick::push_item(quick, quick::newline_item(extents.over, extents.under));
            trim_reset(quick);
            first_segment = false;
        }
        segment_start = end;
    }
    let (pick, _) = char_adv(quick, text, ctx, last_char).ok_or(quick::R_WORD_NONASCII)?;
    quick.lang = None;
    Ok((last_char, pick.font, pick.weight))
}
