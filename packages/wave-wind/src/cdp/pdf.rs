// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::panic::{self, AssertUnwindSafe};

use wave_dom::{Damage, Document};
use wave_layout::box_tree::BoxKind;
use wave_layout::fragment::{Fragment, FragmentTree};
use wave_layout::geometry::PhysicalRect;
use wave_layout::query::absolute_layout_rect;
use wave_layout::FragmentId;
use wave_paint::ksc0_sink::Ksc0Sink;

use crate::traits::WavePage;

use super::host_bridge::base64_encode;
use super::json::{CdpResult, Json, json_obj};

const DEFAULT_PAPER_WIDTH: u32 = 816;
const DEFAULT_PAPER_HEIGHT: u32 = 1056;
const MAX_PAGES: u32 = 200;
type PageBoxPx = [u32; 6];
type PlannedPage = (u32, f64, f64);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct PageSize {
    width: u32,
    height: u32,
}

#[derive(Clone, Copy, Debug, Default)]
struct PageSizes {
    first: PageSize,
    later: Option<[PageSize; 2]>,
}

impl PageSizes {
    fn of_page(&self, index: usize) -> PageSize {
        match self.later {
            Some(later) if index > 0 => later[(index - 1) % 2],
            _ => self.first,
        }
    }
    fn tallest(&self) -> u32 {
        let later = self.later.map_or(0, |l| l[0].height.max(l[1].height));
        later.max(self.first.height)
    }
}

fn later_page_boxes(values: &[u32]) -> Option<[PageBoxPx; 2]> {
    let (even, odd) = values.split_at_checked(6)?;
    Some([even.try_into().ok()?, odd.try_into().ok()?])
}

fn content_box(box_px: PageBoxPx) -> (u32, u32, u32, u32) {
    let [pw, ph, mt, mr, mb, ml] = box_px;
    let left = ml.min(pw.saturating_sub(1));
    let right = mr.min(pw.saturating_sub(left).saturating_sub(1));
    let top = mt.min(ph.saturating_sub(1));
    let bottom = mb.min(ph.saturating_sub(top).saturating_sub(1));
    let width = pw.saturating_sub(left).saturating_sub(right).max(1);
    let height = ph.saturating_sub(top).saturating_sub(bottom).max(1);
    (left, top, width, height)
}

fn content_size(box_px: PageBoxPx) -> PageSize {
    let (_, _, width, height) = content_box(box_px);
    PageSize { width, height }
}

fn parse_sizes(params: &Json) -> PageSizes {
    let size = |key: &str, fallback: u32| {
        let raw = params.get(key).and_then(Json::as_f64);
        raw.filter(|v| v.is_finite() && *v > 0.0)
            .map_or(fallback, |v| v as u32)
    };
    let margin = |value: &Json| {
        let raw = value.as_f64();
        raw.filter(|v| v.is_finite() && *v >= 0.0)
            .map_or(0, |v| v.floor() as u32)
    };
    let box_px = [
        size("width", DEFAULT_PAPER_WIDTH),
        size("height", DEFAULT_PAPER_HEIGHT),
        params.get("marginTop").map_or(0, margin),
        params.get("marginRight").map_or(0, margin),
        params.get("marginBottom").map_or(0, margin),
        params.get("marginLeft").map_or(0, margin),
    ];
    let (_, _, width, height) = content_box(box_px);
    let later = match params.get("laterPages") {
        Some(Json::Array(items)) if items.len() == 12 => {
            let values: Vec<u32> = items.iter().map(margin).collect();
            later_page_boxes(&values).map(|boxes| boxes.map(content_size))
        }
        _ => None,
    };
    PageSizes {
        first: PageSize { width, height },
        later,
    }
}

fn walk_fragments(tree: &FragmentTree, visit: &mut impl FnMut(FragmentId, &Fragment)) {
    let Some(root) = tree.root() else { return };
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if let Some(fragment) = tree.get(id) {
            visit(id, fragment);
            stack.extend(tree.children(id));
        }
    }
}

fn document_height(page: &WavePage) -> f64 {
    let tree = page.layout.fragments();
    let mut max_bottom = page.doc.viewport().height;
    walk_fragments(tree, &mut |id, fragment| {
        let Some(rect) = absolute_layout_rect(tree, id) else {
            return;
        };
        let scroll = fragment.scroll_overflow(tree).height;
        let overflow = if fragment.clips_overflow() {
            rect.height
        } else {
            scroll
        };
        max_bottom = max_bottom.max(rect.y + rect.height.max(overflow));
    });
    f64::from(max_bottom)
}

fn collect_node_y_ranges(page: &WavePage, limit: f32) -> Vec<(f32, f32)> {
    let mut out = Vec::with_capacity(1024);
    let tree = page.layout.fragments();
    let boxes = page.layout.boxes();
    walk_fragments(tree, &mut |id, fragment| {
        let Some(rect) = absolute_layout_rect(tree, id) else {
            return;
        };
        let (top, h) = (rect.y, rect.height);
        if !top.is_finite() {
            return;
        }
        let monolithic = boxes
            .get(fragment.box_id)
            .is_some_and(|item| matches!(item.kind, BoxKind::Replaced | BoxKind::InlineBlock));
        if monolithic && h > 0.5 && top < limit {
            out.push((top, top + h));
        }
        for line in tree.lines_for(fragment) {
            let l_top = top + line.rect.y;
            let l_bot = l_top + line.rect.height;
            if l_top.is_finite() && l_bot.is_finite() && l_bot > l_top && l_top < limit {
                out.push((l_top, l_bot));
            }
        }
    });
    out
}

fn select_band_end(y: f64, total: f64, page_height: f64, ranges: &[(f32, f32)]) -> f64 {
    let ideal = (y + page_height).min(total);
    if ideal >= total {
        return total;
    }
    let (ideal_f, floor) = (ideal as f32, (y + 1.0) as f32);
    let end = ranges
        .iter()
        .filter(|&&(t, b)| t < ideal_f && ideal_f < b && t > floor && t.is_finite())
        .fold(ideal_f, |end, range| end.min(range.0));
    (end as f64).max(y + 1.0)
}

fn lay_out_for_width(page: &mut WavePage, width: u32) {
    let is_viewport_width = page.doc.viewport().width == width as f32;
    let page_width = (!is_viewport_width).then_some(width as f32);
    if !page.layout.set_page_width(page_width) {
        return;
    }
    page.doc.mark_damage(Damage::LAYOUT);
    page.layout
        .layout_document_incremental(&mut page.doc, &mut page.text);
}

fn plan_pages(page: &mut WavePage, sizes: &PageSizes) -> Vec<PlannedPage> {
    let mut widths = vec![sizes.first.width];
    for size in sizes.later.into_iter().flatten() {
        if !widths.contains(&size.width) {
            widths.push(size.width);
        }
    }
    let limit = (MAX_PAGES as f64 * sizes.tallest() as f64) as f32;
    let mut layouts = Vec::with_capacity(widths.len());
    for width in widths {
        lay_out_for_width(page, width);
        let total = document_height(page).max(f64::from(sizes.first.height));
        layouts.push((width, total, collect_node_y_ranges(page, limit)));
    }
    let mut pages = Vec::new();
    let mut y = 0.0;
    while (pages.len() as u32) < MAX_PAGES {
        let size = sizes.of_page(pages.len());
        let found = layouts.iter().find(|layout| layout.0 == size.width);
        let (_, total, ranges) = found.unwrap_or(&layouts[0]);
        if y >= *total {
            break;
        }
        let end = select_band_end(y, *total, f64::from(size.height), ranges);
        pages.push((size.width, y, end));
        if end >= *total {
            break;
        }
        y = end;
    }
    pages
}

fn enter_print_layout(page: &mut WavePage, sizes: &PageSizes) {
    page.doc.set_media_type(true);
    let keep_h = (MAX_PAGES as f64 * sizes.tallest() as f64) as f32;
    page.layout.set_inline_keep_extent(Some((0.0, keep_h)));
    page.layout.set_inline_eviction_enabled(false);
    let mut viewport = page.doc.viewport();
    if viewport.width != sizes.first.width as f32 || viewport.height != sizes.first.height as f32 {
        viewport.width = sizes.first.width as f32;
        viewport.height = sizes.first.height as f32;
        page.doc.set_viewport(viewport);
    }
    page.layout_dirty = true;
    page.ensure_layout();
}

fn record_pdf_page(page: &mut WavePage, planned: &PlannedPage) -> Vec<u8> {
    let (width, top, bottom) = *planned;
    lay_out_for_width(page, width);
    let top_y = top.max(0.0) as u32;
    let stripe_h = (bottom - top).ceil().max(1.0) as u32;
    page.layout.set_page_scroll(0.0, top_y as f32);
    page.layout
        .ensure_visible_inline_shaped(&page.doc, &mut page.text);
    let mut sink = Ksc0Sink::new(width, stripe_h, false);
    sink.set_render_region(top_y, stripe_h);
    let clip = PhysicalRect {
        width: width as f32,
        height: (bottom - top) as f32,
        ..PhysicalRect::default()
    };
    let fragments = page.layout.fragments();
    let scroll = page.layout.scroll();
    page.paint.set_omit_background(true);
    page.paint
        .paint_document(&page.doc, fragments, scroll, clip, &mut sink);
    page.paint.set_omit_background(false);
    sink.finish().to_vec()
}

fn record_pdf_scenes(page: &mut WavePage, sizes: &PageSizes) -> Vec<Vec<u8>> {
    let entry_print = page.doc.is_print_media();
    let entry_keep = page.layout.inline_keep_extent();
    let entry_viewport = page.doc.viewport();
    let scroll = page.layout.scroll();
    let root = page.layout.fragments().root();
    let entry_scroll = root.map(|r| scroll.get(r)).unwrap_or_default();
    enter_print_layout(page, sizes);
    let planned = plan_pages(page, sizes);
    let scenes: Vec<Vec<u8>> = planned.iter().map(|p| record_pdf_page(page, p)).collect();
    page.layout.set_page_scroll(entry_scroll.x, entry_scroll.y);
    page.layout.set_inline_keep_extent(entry_keep);
    page.layout.set_inline_eviction_enabled(true);
    page.layout.set_page_width(None);
    page.doc.set_media_type(entry_print);
    page.doc.set_viewport(entry_viewport);
    page.layout_dirty = true;
    page.ensure_layout();
    scenes
}

pub(super) fn cdp_record_pdf_scenes(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let sizes = parse_sizes(params);
    let pages = {
        let mut state = engine.state.borrow_mut();
        record_pdf_scenes(&mut state.page, &sizes)
    };
    if pages.is_empty() {
        return Ok(json_obj(vec![(
            "error",
            Json::String("empty pdf scene stream".into()),
        )]));
    }
    let mut encoded = Vec::with_capacity(pages.len());
    for bytes in &pages {
        encoded.push(Json::String(base64_encode(bytes)));
    }
    let count = Json::Number(pages.len() as f64);
    let pages = Json::Array(encoded);
    Ok(json_obj(vec![("pageCount", count), ("pagesBase64", pages)]))
}

fn compute_page_box(page: &mut WavePage) -> String {
    use style::stylesheets::PagePseudoClassFlags as Flags;
    page.ensure_layout();
    let doc = &page.doc;
    let children = doc.children(doc.root());
    let html = children.into_iter().find(|&n| doc.element(n).is_some());
    let ltr = html.and_then(|h| doc.with_computed_style(h, |s| s.writing_mode.is_bidi_ltr()));
    let (r, l) = (Flags::RIGHT, Flags::LEFT);
    let (odd, even) = if ltr != Some(false) { (r, l) } else { (l, r) };
    let (mut json, sel) = page_box_of(doc, Flags::FIRST | odd);
    if sel {
        let (e, _) = page_box_of(doc, even);
        let (o, _) = page_box_of(doc, odd);
        json.pop();
        json.push_str(&format!(",\"laterPages\":[{e},{o}]}}"));
    }
    json
}

fn page_box_of(doc: &Document, flags: style::stylesheets::PagePseudoClassFlags) -> (String, bool) {
    use style::properties::PropertyDeclaration as Decl;
    use style::stylesheets::Origin;
    use style::values::generics::length::GenericMargin;
    use style::values::generics::page::{GenericPageSize, PageOrientation, PageSizeOrientation};
    use style::values::specified::length::{Length, LengthPercentage, NoCalcLength};
    use style::values::specified::page::{PageSize as SpecifiedPageSize, PaperSize};
    fn nocalc(l: &NoCalcLength) -> Option<f64> {
        l.to_px_if_absolute().map(|px| px as f64 * 0.75)
    }
    fn length(l: &Length) -> Option<f64> {
        let px = l.to_computed_pixel_length_without_context().ok()?;
        Some(px as f64 * 0.75)
    }
    fn margin(v: &GenericMargin<LengthPercentage>) -> Option<f64> {
        match v {
            GenericMargin::Auto => Some(0.0),
            GenericMargin::LengthPercentage(LengthPercentage::Length(nc)) => nocalc(nc),
            _ => None,
        }
    }
    fn page_size(size: &SpecifiedPageSize, a4: (f64, f64)) -> Option<(f64, f64)> {
        let landscape = |o: PageSizeOrientation| o == PageSizeOrientation::Landscape;
        match size {
            GenericPageSize::Auto => None,
            GenericPageSize::Size(s) => Some((length(&s.width.0)?, length(&s.height.0)?)),
            GenericPageSize::Orientation(o) => {
                let pair = if landscape(*o) { (a4.1, a4.0) } else { a4 };
                Some(pair)
            }
            GenericPageSize::PaperSize(p, o) => {
                let short = nocalc(&p.short_edge().0)?;
                let long = nocalc(&p.long_edge().0)?;
                let pair = if landscape(*o) {
                    (long, short)
                } else {
                    (short, long)
                };
                Some(pair)
            }
        }
    }
    let a4 = (
        nocalc(&PaperSize::A4.short_edge().0).expect("paper edge is absolute"),
        nocalc(&PaperSize::A4.long_edge().0).expect("paper edge is absolute"),
    );
    let mut size_pt: Option<(f64, f64)> = None;
    let mut margins = [None; 4];
    let mut orientation = PageOrientation::Upright;
    let mut has_selectors = false;
    let guard = doc.shared_lock().read();
    {
        let mut apply = |decl: &Decl| match decl {
            Decl::Size(size) => size_pt = page_size(size, a4).or(size_pt),
            Decl::PageOrientation(value) => orientation = *value,
            Decl::MarginTop(v) => margins[0] = margin(v).or(margins[0]),
            Decl::MarginRight(v) => margins[1] = margin(v).or(margins[1]),
            Decl::MarginBottom(v) => margins[2] = margin(v).or(margins[2]),
            Decl::MarginLeft(v) => margins[3] = margin(v).or(margins[3]),
            _ => {}
        };
        let origins = doc.stylist().iter_extra_data_origins();
        for (extra_data, _) in origins.filter(|(_, origin)| *origin == Origin::Author) {
            let Some(rules) = extra_data.pages.rules.get(&style::Atom::default()) else {
                continue;
            };
            let mut matched: Vec<_> = rules
                .iter()
                .filter_map(|data| {
                    let rule = data.rule.read_with(&guard);
                    has_selectors |= !rule.selectors.is_empty();
                    Some((rule.match_specificity(flags)?, rule.block.read_with(&guard)))
                })
                .collect();
            matched.sort_by_key(|&(specificity, _)| specificity);
            for important in [false, true] {
                let decls = matched
                    .iter()
                    .flat_map(|(_, b)| b.declaration_importance_iter());
                decls
                    .filter(|(_, f)| f.important() == important)
                    .for_each(|(d, _)| apply(d));
            }
        }
    }
    let had_size = size_pt.is_some();
    let (width_pt, height_pt) = size_pt.unwrap_or((0.0, 0.0));
    let had_margin = margins.iter().any(Option::is_some);
    let orient = match orientation {
        PageOrientation::Upright => "upright",
        PageOrientation::RotateLeft => "rotate-left",
        PageOrientation::RotateRight => "rotate-right",
    };
    let side = |points: Option<f64>| points.map_or(String::from("null"), |pt| pt.to_string());
    let (mt, mr) = (side(margins[0]), side(margins[1]));
    let (mb, ml) = (side(margins[2]), side(margins[3]));
    let json = format!(
        "{{\"hasSize\":{had_size},\"hasMargin\":{had_margin},\"widthPt\":{width_pt},\"heightPt\":{height_pt},\"marginTopPt\":{mt},\"marginRightPt\":{mr},\"marginBottomPt\":{mb},\"marginLeftPt\":{ml},\"orientation\":\"{orient}\"}}"
    );
    (json, has_selectors)
}

pub(super) fn cdp_page_box_json(engine: &mut crate::WaveWindEngine, _params: &Json) -> CdpResult {
    let computed = {
        let mut state = engine.state.borrow_mut();
        let page = &mut state.page;
        panic::catch_unwind(AssertUnwindSafe(|| compute_page_box(page)))
    };
    let f = |e: &str| {
        json_obj(vec![
            ("ok", Json::Bool(false)),
            ("error", Json::String(e.into())),
        ])
    };
    match computed {
        Ok(json) => Ok(json_obj(vec![
            ("ok", Json::Bool(true)),
            ("json", Json::String(json)),
        ])),
        Err(_) => Ok(f("panic")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cdp::json::{Json, parse_json};
    fn u32_at(bytes: &[u8], offset: usize) -> u32 {
        u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
    }
    fn page_box(html: &str) -> Json {
        let mut page = WavePage::new(400.0, 300.0);
        page.load_html(html, "https://example.test/");
        parse_json(&compute_page_box(&mut page)).expect("page box json")
    }
    fn top_pt(json: &Json) -> f64 {
        json.get("marginTopPt").unwrap().as_f64().unwrap()
    }
    #[test]
    fn page_box_reports_size_margins_and_later_pages() {
        let unset = page_box("<html><body></body></html>");
        assert_eq!(unset.get("hasSize").and_then(Json::as_bool), Some(false));
        let css = "<html><head><style>@page{size:A4;margin:1in}</style></head><body></body></html>";
        let a4 = page_box(css);
        let width = a4.get("widthPt").and_then(Json::as_f64).unwrap();
        let height = a4.get("heightPt").and_then(Json::as_f64).unwrap();
        assert!((width - 595.28).abs() < 0.1 && (height - 841.89).abs() < 0.1);
        assert!((top_pt(&a4) - 72.0).abs() < 0.01);
        let sel_css =
            "<style>@page :first{margin:1px}@page{margin:5px}@page :right{margin:2px}</style>";
        let sel = page_box(sel_css);
        let later = match sel.get("laterPages") {
            Some(Json::Array(items)) => items,
            _ => panic!(),
        };
        assert_eq!(
            [top_pt(&sel), top_pt(&later[0]), top_pt(&later[1])],
            [0.75, 3.75, 1.5]
        );
        assert_eq!(content_box([100, 80, 10, 20, 30, 40]), (40, 10, 40, 40));
    }
    #[test]
    fn record_pdf_scenes_emits_page_bands_and_valid_ksc0_headers() {
        let mut page = WavePage::new(400.0, 300.0);
        let html = "<html><body style='margin:0'><div style='width:100px;height:2500px'></div></body></html>";
        page.load_html(html, "https://example.test/");
        let mut sizes = PageSizes::default();
        sizes.first.width = 400;
        sizes.first.height = 300;
        let scenes = record_pdf_scenes(&mut page, &sizes);
        assert_eq!(scenes.len(), 9);
        for (index, bytes) in scenes.iter().enumerate() {
            assert_eq!(&bytes[0..4], b"KSC0");
            assert_eq!((u32_at(bytes, 4), u32_at(bytes, 8)), (19, 400));
            assert!(u32_at(bytes, 36) > 0 && u32_at(bytes, 36) == u32_at(bytes, 12));
            assert_eq!(u32_at(bytes, 32), u32_at(bytes, 20));
            assert_eq!(u32_at(bytes, 20), index as u32 * 300);
        }
    }
}
