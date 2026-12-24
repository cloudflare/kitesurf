// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cache of CJK font choices, advances and metrics for the quick path.

use wave_text::shape::ShapeContext;
use wave_text::TextContext;

use super::quick::{self, Quick};
use super::spacing_trim::Punct;
use super::*;

const BMP_PAGES: usize = 0x100;
const NO_SLOT: usize = usize::MAX;

#[derive(Clone, Copy)]
pub(super) struct Ctx<'a> {
    pub(super) boxes: &'a BoxTree,
    pub(super) style_id: StyleId,
    pub(super) qs: u32,
}

struct Pages<T> {
    bmp: Vec<Option<Box<[T; 256]>>>,
    wide: Vec<(u32, Box<[T; 256]>)>,
}

impl<T: Copy> Pages<T> {
    fn new() -> Self {
        let mut bmp = Vec::with_capacity(BMP_PAGES);
        bmp.resize_with(BMP_PAGES, || None);
        Self {
            bmp,
            wide: Vec::new(),
        }
    }
    #[inline]
    fn slot(&mut self, code: u32, empty: T) -> &mut T {
        let page = code >> 8;
        let table = if page < BMP_PAGES as u32 {
            self.bmp[page as usize].get_or_insert_with(|| Box::new([empty; 256]))
        } else {
            let at = match self.wide.iter().position(|entry| entry.0 == page) {
                Some(at) => at,
                None => {
                    self.wide.push((page, Box::new([empty; 256])));
                    self.wide.len() - 1
                }
            };
            &mut self.wide[at].1
        };
        &mut table[(code & 0xff) as usize]
    }
}

#[derive(Clone, Copy)]
pub(super) struct FontPick {
    pub(super) font: i32,
    pub(super) weight: f32,
    ready: bool,
}
const EMPTY_FONT: FontPick = FontPick {
    font: 0,
    weight: 0.0,
    ready: false,
};
#[derive(Clone, Copy)]
struct AdvPick {
    advance: f32,
    ready: bool,
}
const EMPTY_ADV: AdvPick = AdvPick {
    advance: 0.0,
    ready: false,
};

#[derive(Clone, Copy, Default)]
pub(super) struct Trim {
    pub(super) class: Option<Punct>,
    pub(super) advance: f32,
    pub(super) font_size: f32,
    pub(super) allowed: bool,
    pub(super) item: usize,
}
impl Trim {
    pub(super) fn new(
        class: Punct,
        advance: f32,
        font_size: f32,
        allowed: bool,
        item: usize,
    ) -> Self {
        Self {
            class: Some(class),
            advance,
            font_size,
            allowed,
            item,
        }
    }
}

/// Per-character advances and spacing-trim state, kept for one layout pass.
#[derive(Default)]
pub(super) struct CjkCache {
    generation: u32,
    fonts: Vec<(u64, Pages<FontPick>)>,
    advs: Vec<(u64, Pages<AdvPick>)>,
    pub(super) trim: Trim,
    font_slot: usize,
    adv_key: u64,
    adv_slot: usize,
    lang: Option<&'static str>,
}

pub(super) fn trim_reset(quick: &mut Quick) {
    quick.cjk.trim = Trim::default();
}

pub(super) fn trim_active(quick: &Quick) -> bool {
    quick.cjk.trim.class.is_some()
}

pub(super) fn trim_amount(font_size: f32, advance: f32) -> f32 {
    (font_size * 0.5).min(advance * 0.5)
}

fn slot_of<T>(list: &mut Vec<(u64, T)>, key: u64, make: impl FnOnce() -> T) -> usize {
    match list.iter().position(|entry| entry.0 == key) {
        Some(at) => at,
        None => {
            list.push((key, make()));
            list.len() - 1
        }
    }
}

fn reuse_slot<T>(list: &[(u64, T)], slot: usize, key: u64) -> Option<usize> {
    list.get(slot).filter(|entry| entry.0 == key).map(|_| slot)
}

pub(super) fn begin_event(
    quick: &mut Quick,
    text: &TextContext,
    qs: u32,
    lang: Option<&'static str>,
) {
    let generation = text.fonts.generation();
    if quick.cjk.generation != generation {
        quick.cjk.generation = generation;
        quick.cjk.fonts.clear();
        quick.cjk.advs.clear();
        quick.cjk.trim = Trim::default();
    }
    quick.cjk.lang = lang;
    let lang_key = lang.map_or(0u64, |value| {
        value.bytes().fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
        })
    });
    let style = &quick.style_list[qs as usize];
    let font_key = style.font_key ^ lang_key.rotate_left(29);
    quick.cjk.font_slot = reuse_slot(&quick.cjk.fonts, quick.cjk.font_slot, font_key)
        .unwrap_or_else(|| slot_of(&mut quick.cjk.fonts, font_key, Pages::new));
    quick.cjk.adv_key = font_key ^ style.shape_key.rotate_left(13);
    quick.cjk.adv_slot =
        reuse_slot(&quick.cjk.advs, quick.cjk.adv_slot, quick.cjk.adv_key).unwrap_or(NO_SLOT);
}

fn font_for(quick: &mut Quick, text: &mut TextContext, ctx: Ctx<'_>, ch: char) -> FontPick {
    let code = ch as u32;
    let slot = quick.cjk.font_slot;
    let cached = *quick.cjk.fonts[slot].1.slot(code, EMPTY_FONT);
    if cached.ready {
        return cached;
    }
    let style = ctx.boxes.style_by_id(ctx.style_id);
    let mut buf = [0u8; 4];
    let base = ch.encode_utf8(&mut buf);
    let resolved = choose_font(
        &mut text.font_choices,
        &text.fonts,
        quick.style_list[ctx.qs as usize].font_key,
        style,
        base,
        quick.cjk.lang,
    );
    let (font, weight) = match resolved {
        Some((id, weight)) => (id.index() as i32, weight),
        None => (-1, style.font_weight),
    };
    let pick = FontPick {
        font,
        weight,
        ready: true,
    };
    *quick.cjk.fonts[slot].1.slot(code, EMPTY_FONT) = pick;
    pick
}

pub(super) fn char_adv(
    quick: &mut Quick,
    text: &mut TextContext,
    ctx: Ctx<'_>,
    ch: char,
) -> Option<(FontPick, f32)> {
    let pick = font_for(quick, text, ctx, ch);
    if pick.font < 0 {
        let style = ctx.boxes.style_by_id(ctx.style_id);
        let ratio = if matches!(ch as u32, 0xFF61..=0xFFDC) {
            0.5
        } else {
            1.0
        };
        return Some((pick, ratio * style.font_size + style.letter_spacing()));
    }
    if quick.cjk.adv_slot == NO_SLOT {
        quick.cjk.adv_slot = slot_of(&mut quick.cjk.advs, quick.cjk.adv_key, Pages::new);
    }
    let slot = quick.cjk.adv_slot;
    let code = ch as u32;
    let cached = *quick.cjk.advs[slot].1.slot(code, EMPTY_ADV);
    if cached.ready {
        return Some((pick, cached.advance));
    }
    let mut buf = [0u8; 4];
    let base = ch.encode_utf8(&mut buf);
    let (advance, _, _, _, _) = plain(quick, text, ctx, base, base.len(), ShapeContext::default())?;
    *quick.cjk.advs[slot].1.slot(code, EMPTY_ADV) = AdvPick {
        advance,
        ready: true,
    };
    Some((pick, advance))
}

pub(super) fn font_metrics(
    quick: &mut Quick,
    text: &TextContext,
    ctx: Ctx<'_>,
    font: i32,
) -> (f32, f32, f32) {
    let key = if font < 0 { 0 } else { font as u32 + 1 };
    let qs = &mut quick.style_list[ctx.qs as usize];
    if let Some(&(_, over, under, line_height)) = qs.metrics.iter().find(|entry| entry.0 == key) {
        return (over, under, line_height);
    }
    let font_id = if key == 0 {
        None
    } else {
        wave_text::fonts::FontId::from_index(key - 1)
    };
    let style = ctx.boxes.style_by_id(ctx.style_id);
    let metrics = rounded_metrics(&text.fonts, font_id, style.font_size);
    let extents = leading_extents(&metrics, style);
    let values = (extents.over, extents.under, extents.line_height);
    qs.metrics.push((key, values.0, values.1, values.2));
    values
}

pub(super) fn plain(
    quick: &mut Quick,
    text: &mut TextContext,
    ctx: Ctx<'_>,
    segment: &str,
    trim: usize,
    context: ShapeContext<'_>,
) -> Option<(f32, f32, f32, f32, f32)> {
    quick::measure_plain(
        quick,
        text,
        ctx.boxes,
        quick::Segment {
            style_id: ctx.style_id,
            qs: ctx.qs,
            text: segment,
            trim,
            context,
        },
    )
}
