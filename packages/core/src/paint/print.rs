// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Print output: PDF scenes, the page box, and the print media type.

use std::fmt::Write as _;
use std::panic;

use wasm_bindgen::prelude::*;
use wave_dom::{Damage, Document};

use crate::paint::pdf::{
    evict_outside_page, evict_recorded_page_layouts, plan_pages, record_doc_pdf_page,
    record_doc_pdf_scenes, BandPlanner, PageSize, PageSizes, PdfPageBuffer, PlannedPage,
    EVICT_PAGES,
};
use crate::paint::scene_record::RecordingScene;
use crate::paint::scene_replay::{content_box, later_page_boxes, PageBoxPx};
use crate::wave_doc::WaveDoc;
use crate::{emulated_color_scheme, DomHandle, LayoutMode};

#[wasm_bindgen]
pub struct PdfSceneStream {
    pages: Vec<PlannedPage>,
    next: usize,
    entry_print: bool,
    /// The inline keep extent the document had before the stream set print media.
    entry_keep: Option<(f32, f32)>,
    /// Pages were planned a band at a time, so each page drops rows far from the next.
    banded: bool,
    scene: std::panic::AssertUnwindSafe<RecordingScene>,
    cache: wave_paint::stacking::PlanStyleCache,
    seen_images: Vec<u64>,
}

#[wasm_bindgen]
impl PdfSceneStream {
    #[wasm_bindgen(getter, js_name = "pageCount")]
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    #[wasm_bindgen(js_name = "nextPage")]
    pub fn next_page(&mut self, dom: &DomHandle) -> Result<Vec<u8>, JsError> {
        let Some(planned) = self.pages.get(self.next) else {
            let _restore = ScopedPrintMode::resume(dom, self.entry_print, self.entry_keep);
            return Ok(Vec::new());
        };
        // Armed while the page records: a `?` or a panic must still restore the
        // media type and keep extent the stream entered with.
        let mut mode = ScopedPrintMode::resume(dom, self.entry_print, self.entry_keep);
        let page = record_stream_page(
            dom,
            planned,
            &mut self.scene.0,
            &mut self.cache,
            &mut self.seen_images,
        )?;
        self.next += 1;
        if self.banded && self.next % EVICT_PAGES == 0 {
            if let Ok(mut doc) = dom.doc.try_borrow_mut() {
                let next = self.pages.get(self.next).map(|page| page.main.rows);
                evict_outside_page(&mut doc, next);
            }
        }
        if self.next >= self.pages.len() {
            drop(mode);
        } else {
            mode.disarm();
        }
        Ok(page)
    }
}

// Keep this boundary separate: pinned LLVM WebAssemblyCFGStackify has SIGBUS'd on print codegen.
#[inline(never)]
fn record_stream_page(
    dom: &DomHandle,
    page: &PlannedPage,
    scene: &mut RecordingScene,
    cache: &mut wave_paint::stacking::PlanStyleCache,
    seen_images: &mut Vec<u64>,
) -> Result<Vec<u8>, JsError> {
    let mut doc = dom
        .doc
        .try_borrow_mut()
        .map_err(|_| JsError::new("PDF document busy"))?;
    let mut fonts = dom
        .rbi_font_bytes
        .try_borrow_mut()
        .map_err(|_| JsError::new("PDF font cache busy"))?;
    let mut images = dom
        .rbi_image_cache
        .try_borrow_mut()
        .map_err(|_| JsError::new("PDF image cache busy"))?;
    seen_images.clear();
    let mut out = Vec::new();
    let recorded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        record_doc_pdf_page(
            &mut doc,
            page,
            &mut fonts,
            &mut images,
            seen_images,
            PdfPageBuffer {
                scene,
                out: &mut out,
                cache: Some(cache),
            },
        );
        scene.reset_page();
    }));
    drop(images);
    drop(fonts);
    drop(doc);
    if let Ok(mut recency) = dom.rbi_image_recency.try_borrow_mut() {
        recency.note(seen_images.iter().copied());
    }
    recorded.map_err(|_| JsError::new("PDF page recording panicked"))?;
    Ok(out)
}

// Keep cleanup separate for the same pinned-toolchain WebAssemblyCFGStackify SIGBUS workaround.
#[inline(never)]
fn cleanup_stream_page(doc: &mut WaveDoc) -> std::thread::Result<()> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        evict_recorded_page_layouts(doc);
    }))
}

fn parse_contrast(value: &str) -> Option<sand::dom::PrefersContrast> {
    let keys = [
        ("no-preference", sand::dom::PrefersContrast::NoPreference),
        ("more", sand::dom::PrefersContrast::More),
        ("less", sand::dom::PrefersContrast::Less),
        ("custom", sand::dom::PrefersContrast::Custom),
    ];
    keys.iter()
        .find(|(name, _)| value.eq_ignore_ascii_case(name))
        .map(|(_, contrast)| *contrast)
}

fn parse_gamut(value: &str) -> Option<sand::dom::ColorGamut> {
    let keys = [
        ("srgb", sand::dom::ColorGamut::Srgb),
        ("p3", sand::dom::ColorGamut::P3),
        ("rec2020", sand::dom::ColorGamut::Rec2020),
    ];
    keys.iter()
        .find(|(name, _)| value.eq_ignore_ascii_case(name))
        .map(|(_, gamut)| *gamut)
}

fn viewport_matches(doc: &WaveDoc, content_w: u32, content_h: u32) -> bool {
    let viewport = doc.dom.viewport();
    viewport.width == content_w as f32 && viewport.height == content_h as f32
}

fn page_size([width, height, top, right, bottom, left]: PageBoxPx) -> PageSize {
    let (_, _, width, height) = content_box(width, height, top, right, bottom, left);
    PageSize { width, height }
}

fn keep_all_inline(doc: &WaveDoc) -> bool {
    !doc.layout.boxes().auto_nodes().is_empty() || doc.layout.boxes().root().is_none()
}

/// Switches the document's media type, and says whether that needs a style and layout pass.
/// The two devices differ only in their media type, so a switch that no rule or media attribute
/// can tell apart leaves every style as it was.
fn switch_media_type(doc: &mut WaveDoc, print: bool) -> bool {
    if doc.dom.is_print_media() == print {
        return false;
    }
    let matters = media_type_matters(doc);
    doc.dom.set_media_type(print);
    matters
}

fn media_type_matters(doc: &mut WaveDoc) -> bool {
    use ::style::context::QuirksMode;
    use ::style::device::Device;
    use ::style::media_queries::{MediaList, MediaQuery, MediaQueryType, MediaType};
    use ::style::shared_lock::SharedRwLockReadGuard;
    use ::style::stylesheets::{CssRule, CustomMediaEvaluator, CustomMediaMap};

    /// Judges media query lists against this viewport, whichever media type applies.
    struct Types<'a, 'b> {
        device: &'a Device,
        quirks: QuirksMode,
        custom: CustomMediaEvaluator<'b>,
    }

    impl Types<'_, '_> {
        /// Whether a query list matches on one media type and not the other here. Features are
        /// those of the current viewport, so a query's condition decides whether the type shows.
        fn differs(&mut self, list: &MediaList) -> bool {
            let (device, quirks, custom) = (self.device, self.quirks, &mut self.custom);
            list.media_queries.iter().any(|query| {
                let applies = |media: MediaType| query.media_type.matches(media);
                if applies(MediaType::screen()) == applies(MediaType::print()) {
                    return false;
                }
                let condition = MediaList {
                    media_queries: vec![MediaQuery {
                        qualifier: None,
                        media_type: MediaQueryType::All,
                        condition: query.condition.clone(),
                    }],
                };
                condition.evaluate(device, quirks, &mut *custom)
            })
        }
    }

    /// Whether any rule of the list applies on only one of the two media types.
    fn rules_differ(
        rules: &[CssRule],
        guard: &SharedRwLockReadGuard,
        types: &mut Types<'_, '_>,
    ) -> bool {
        rules.iter().any(|rule| match rule {
            CssRule::Media(media) => {
                let queries = media.media_queries.read_with(guard);
                let children = media.rules.read_with(guard);
                types.differs(queries) || rules_differ(&children.0, guard, types)
            }
            CssRule::Page(_)
            | CssRule::Margin(_)
            | CssRule::Import(_)
            | CssRule::CustomMedia(_) => true,
            _ => rules_differ(rule.children(guard), guard, types),
        })
    }

    doc.dom.settle_style_elements();
    let dom = &doc.dom;
    if dom.has_shadow_roots() {
        return true;
    }
    {
        let guard = dom.shared_lock().read();
        let map = CustomMediaMap::default();
        let mut types = Types {
            device: dom.stylist().device(),
            quirks: dom.quirks_mode(),
            custom: CustomMediaEvaluator::new(&map, &guard),
        };
        for sheet in dom.author_stylesheets() {
            let media = sheet.media.read_with(&guard);
            let contents = sheet.contents.read_with(&guard);
            if types.differs(media) || rules_differ(contents.rules(&guard), &guard, &mut types) {
                return true;
            }
        }
    }
    dom_media_type_matters(dom)
}

/// Whether the document holds a table group that the UA print sheet styles (its only print rule
/// is `thead, tfoot { break-inside: avoid }`), or a media or sizes attribute that names screen
/// or print.
fn dom_media_type_matters(dom: &Document) -> bool {
    use html5ever::local_name;
    let (media, sizes) = (local_name!("media"), local_name!("sizes"));
    let mut stack = vec![dom.root()];
    while let Some(node) = stack.pop() {
        if let Some(el) = dom.element(node) {
            let name: &str = dom.tag_name(el);
            if name == "thead" || name == "tfoot" {
                return true;
            }
            let named = [&media, &sizes]
                .iter()
                .any(|attr| dom.attr(node, *attr).is_some_and(mentions_media_type));
            if named {
                return true;
            }
        }
        stack.extend(dom.children(node));
    }
    false
}

/// Whether a media or sizes attribute names screen or print, the only media types that the
/// attribute matcher reads differently.
fn mentions_media_type(value: &str) -> bool {
    value
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| word.eq_ignore_ascii_case("screen") || word.eq_ignore_ascii_case("print"))
}

/// Keep every printed row shaped, or evict rows far from the current page.
fn apply_print_keep(doc: &mut WaveDoc, keep_all: bool) {
    if keep_all {
        doc.layout
            .set_inline_keep_extent(Some((0.0, f32::INFINITY)));
        doc.layout.set_inline_eviction_enabled(false);
    } else {
        doc.layout.set_inline_keep_extent(None);
        doc.layout.set_inline_eviction_enabled(true);
    }
}

/// Print media and the inline keep state held for one print pass, restored when
/// dropped so `?` returns and panic unwinds cannot leak them.
struct ScopedPrintMode<'a> {
    dom: &'a DomHandle,
    entry_print: bool,
    entry_keep: Option<(f32, f32)>,
    armed: bool,
}

impl<'a> ScopedPrintMode<'a> {
    /// Captures the entry state and switches to print media. `None` while the
    /// document is already borrowed.
    fn enter(dom: &'a DomHandle) -> Option<Self> {
        let mut doc = dom.doc.try_borrow_mut().ok()?;
        let entry_print = doc.dom.is_print_media();
        let entry_keep = doc.layout.inline_keep_extent();
        let media_layout = switch_media_type(&mut doc, true);
        drop(doc);
        if media_layout {
            dom.layout_dirty.set(true);
        }
        Some(Self {
            dom,
            entry_print,
            entry_keep,
            armed: true,
        })
    }

    /// Restores a stream's entry state on exit instead of capturing it.
    fn resume(dom: &'a DomHandle, entry_print: bool, entry_keep: Option<(f32, f32)>) -> Self {
        Self {
            dom,
            entry_print,
            entry_keep,
            armed: true,
        }
    }

    /// Keeps inline layouts shaped down to the last printed row. Returns false
    /// when the document is already borrowed.
    fn hold_inline_keep(&self) -> bool {
        let Ok(mut doc) = self.dom.doc.try_borrow_mut() else {
            return false;
        };
        // Auto content must be kept laid out across the printed range before the pass.
        // Other pages evict the far rows after the pass and shape them again per page.
        let keep_all = keep_all_inline(&doc);
        apply_print_keep(&mut doc, keep_all);
        true
    }

    /// Drops the keep extent and page width and re-enables inline eviction.
    fn release_keep(&self) {
        let Ok(mut doc) = self.dom.doc.try_borrow_mut() else {
            return;
        };
        let mut auto_changed = doc.layout.set_inline_keep_extent(self.entry_keep);
        auto_changed |= doc.layout.set_inline_eviction_enabled(true);
        auto_changed |= doc.layout.set_page_width(None);
        if auto_changed {
            doc.mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        }
        drop(doc);
        if auto_changed {
            self.dom.layout_dirty.set(true);
        }
    }

    /// Leaves the document in print mode; the caller owns the restore.
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ScopedPrintMode<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.release_keep();
        self.dom.restore_print_media(self.entry_print);
    }
}

#[wasm_bindgen]
impl DomHandle {
    /// `later_pages` has the boxes of the even and of the odd pages after the first one, if they
    /// differ from it.
    #[wasm_bindgen(js_name = "startPdfSceneStream")]
    #[allow(clippy::too_many_arguments)]
    pub fn start_pdf_scene_stream(
        &self,
        width: u32,
        height: u32,
        margin_top: u32,
        margin_right: u32,
        margin_bottom: u32,
        margin_left: u32,
        later_pages: Option<Vec<u32>>,
    ) -> Option<PdfSceneStream> {
        if self.layout_mode.get() == LayoutMode::Off {
            return None;
        }
        let first = page_size([
            width,
            height,
            margin_top,
            margin_right,
            margin_bottom,
            margin_left,
        ]);
        let later = later_pages
            .as_deref()
            .and_then(later_page_boxes)
            .map(|boxes| boxes.map(page_size));
        let sizes = PageSizes { first, later };
        // Set before the layout pass it protects: the settle below ends with an eviction scan.
        // Auto content and page widths that differ keep every row shaped and plan at once;
        // other documents stream one shaped page band at a time.
        let mut mode = ScopedPrintMode::enter(self)?;
        let (viewport_changed, banded) = {
            let mut doc = self.doc.try_borrow_mut().ok()?;
            let keep_all = keep_all_inline(&doc);
            let multi_width = sizes
                .later
                .is_some_and(|later| later.iter().any(|size| size.width != sizes.first.width));
            apply_print_keep(&mut doc, keep_all || multi_width);
            let viewport_changed = !viewport_matches(&doc, first.width, first.height);
            if viewport_changed {
                doc.set_viewport_with_scale(
                    first.width as f32,
                    first.height as f32,
                    1.0,
                    emulated_color_scheme(),
                );
            }
            (viewport_changed, !keep_all && !multi_width)
        };
        if viewport_changed {
            self.layout_dirty.set(true);
        }
        self.resolve_until_images_settle();
        let mut doc = self.doc.try_borrow_mut().ok()?;
        doc.lay_out_freed_blocks();
        let pages = if banded {
            let mut planner = BandPlanner::new(&doc, sizes);
            let mut pages = Vec::new();
            while let Some(page) = planner.next_page(&mut doc) {
                let end = page.main.rows.1;
                pages.push(page);
                planner.evict_if_due(&mut doc, Some((end, end + f64::from(sizes.tallest()))));
            }
            pages
        } else {
            plan_pages(&mut doc, &sizes)
        };
        drop(doc);
        let (entry_print, entry_keep) = (mode.entry_print, mode.entry_keep);
        mode.disarm();
        Some(PdfSceneStream {
            pages,
            next: 0,
            entry_print,
            entry_keep,
            banded,
            scene: std::panic::AssertUnwindSafe(RecordingScene::for_pdf()),
            cache: wave_paint::stacking::PlanStyleCache::default(),
            seen_images: Vec::new(),
        })
    }

    #[wasm_bindgen(js_name = "recordPdfScenes")]
    pub fn record_pdf_scenes(
        &self,
        width: u32,
        height: u32,
        margin_top: u32,
        margin_right: u32,
        margin_bottom: u32,
        margin_left: u32,
    ) -> Vec<u8> {
        let _ks_span = tracing::info_span!("wasm.record_pdf_scenes", width, height).entered();
        if self.layout_mode.get() == LayoutMode::Off {
            return Vec::new();
        }
        let (_ml, _mt, content_w, content_h) = content_box(
            width,
            height,
            margin_top,
            margin_right,
            margin_bottom,
            margin_left,
        );

        // Set before the layout passes it protects: both the resolve below and the
        // print-viewport layout end with an eviction scan.
        let Some(mode) = ScopedPrintMode::enter(self) else {
            return Vec::new();
        };
        if !mode.hold_inline_keep() {
            return Vec::new();
        }
        let scenes = self.record_pdf_scenes_at(content_w, content_h);
        mode.release_keep();
        let released = self.release_print_only_layouts();
        drop(mode);

        match scenes {
            Some(env)
                if released && env.len() > crate::paint::scene_replay::PDF_ENVELOPE_U32_BYTES =>
            {
                env
            }
            _ => Vec::new(),
        }
    }

    /// Releases the text this print rebuilt. Returns false when the eviction panicked
    /// or the document is already borrowed.
    fn release_print_only_layouts(&self) -> bool {
        let Ok(mut doc) = self.doc.try_borrow_mut() else {
            return false;
        };
        cleanup_stream_page(&mut doc).is_ok()
    }

    /// Records the PDF scenes of the document laid out at the paper box.
    fn record_pdf_scenes_at(&self, content_w: u32, content_h: u32) -> Option<Vec<u8>> {
        if !self.fit_print_viewport(content_w, content_h) {
            return None;
        }
        self.resolve_until_images_settle();

        let mut doc = self.doc.try_borrow_mut().ok()?;
        let (Ok(mut fonts), Ok(mut images)) = (
            self.rbi_font_bytes.try_borrow_mut(),
            self.rbi_image_cache.try_borrow_mut(),
        ) else {
            return None;
        };

        let mut pdf_images = Vec::new();
        let scenes = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            record_doc_pdf_scenes(
                &mut doc,
                content_w,
                content_h,
                &mut fonts,
                &mut images,
                &mut pdf_images,
            )
        }));

        if let Ok(mut recency) = self.rbi_image_recency.try_borrow_mut() {
            recency.note(pdf_images);
        }
        scenes.ok()
    }

    /// Sets the paper box as the viewport. Returns false when the document is
    /// already borrowed.
    fn fit_print_viewport(&self, content_w: u32, content_h: u32) -> bool {
        let Ok(mut doc) = self.doc.try_borrow_mut() else {
            return false;
        };
        if viewport_matches(&doc, content_w, content_h) {
            return true;
        }
        doc.set_viewport_with_scale(
            content_w as f32,
            content_h as f32,
            1.0,
            emulated_color_scheme(),
        );
        drop(doc);
        self.layout_dirty.set(true);
        true
    }

    fn set_print_media(&self, print: bool) -> Option<bool> {
        let mut doc = self.doc.try_borrow_mut().ok()?;
        let entry = doc.dom.is_print_media();
        if switch_media_type(&mut doc, print) {
            drop(doc);
            self.layout_dirty.set(true);
        }
        Some(entry)
    }

    fn restore_print_media(&self, entry: bool) {
        let _ = self.set_print_media(entry);
    }

    #[wasm_bindgen(js_name = "setMediaType")]
    pub fn set_media_type(&self, media: &str) {
        let print = match media {
            "print" => true,
            "" | "screen" => false,
            _ => return,
        };
        let _ = self.set_print_media(print);
    }

    // Update the live document's prefers-color-scheme media feature and mark
    // layout dirty so @media (prefers-color-scheme: ...) rules re-evaluate.
    // https://drafts.csswg.org/mediaqueries-5/#prefers-color-scheme
    #[wasm_bindgen(js_name = "setColorScheme")]
    pub fn set_color_scheme(&self, dark: bool) {
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return,
        };
        if doc.dom.is_dark_color_scheme() == dark {
            return;
        }
        doc.dom.set_color_scheme(dark);
        drop(doc);
        self.layout_dirty.set(true);
    }

    /// Update the emulated media features that a client can override.
    #[wasm_bindgen(js_name = "setMediaFeatures")]
    pub fn set_media_features(
        &self,
        reduced_motion: Option<bool>,
        contrast: Option<String>,
        forced_colors: Option<bool>,
        color_gamut: Option<String>,
    ) {
        let Ok(mut doc) = self.doc.try_borrow_mut() else {
            return;
        };
        let mut features = doc.dom.media_features();
        let before = features;
        if let Some(value) = reduced_motion {
            features.reduced_motion = value;
        }
        if let Some(value) = contrast.as_deref().and_then(parse_contrast) {
            features.contrast = value;
        }
        if let Some(value) = forced_colors {
            features.forced_colors = value;
        }
        if let Some(value) = color_gamut.as_deref().and_then(parse_gamut) {
            features.color_gamut = value;
        }
        if features == before {
            return;
        }
        doc.dom.set_media_features(features);
        drop(doc);
        self.layout_dirty.set(true);
    }

    #[wasm_bindgen(js_name = "pageBoxJson")]
    pub fn page_box_json(&self) -> String {
        let computed = panic::catch_unwind(panic::AssertUnwindSafe(|| self.compute_page_box()));
        match computed {
            Ok(Ok(pb)) => pb,
            Ok(Err(e)) => format!(
                "{{\"hasSize\":false,\"hasMargin\":false,\"error\":\"{}\"}}",
                e.replace('"', "'")
            ),
            Err(_) => String::from("{\"hasSize\":false,\"hasMargin\":false,\"error\":\"panic\"}"),
        }
    }
}

impl DomHandle {
    /// The box of the first page. If `@page` rules with pseudo-classes exist, `laterPages` has
    /// those of the even and of the odd pages after it.
    fn compute_page_box(&self) -> Result<String, String> {
        use ::style::stylesheets::PagePseudoClassFlags as Flags;

        // @page descriptors live in the CascadeData, which only a resolve rebuilds, so a <style>
        // edit or media change since the last one is not visible until layout is flushed.
        self.ensure_layout();
        let doc = self
            .doc
            .try_borrow()
            .map_err(|_| String::from("doc locked"))?;
        let dom = &doc.dom;
        let html = dom
            .children(dom.root())
            .into_iter()
            .find(|&node| dom.element(node).is_some());
        let is_ltr = html
            .and_then(|html| dom.with_computed_style(html, |s| s.writing_mode.is_bidi_ltr()))
            .unwrap_or(true);
        let (odd, even) = if is_ltr {
            (Flags::RIGHT, Flags::LEFT)
        } else {
            (Flags::LEFT, Flags::RIGHT)
        };
        let (mut json, has_selectors) = Self::page_box_of(&doc, Flags::FIRST | odd);
        if has_selectors {
            let (even, _) = Self::page_box_of(&doc, even);
            let (odd, _) = Self::page_box_of(&doc, odd);
            json.pop();
            json.push_str(",\"laterPages\":[");
            json.push_str(&even);
            json.push(',');
            json.push_str(&odd);
            json.push_str("]}");
        }
        Ok(json)
    }

    /// The box of a page with these pseudo-classes, and whether any rule selects pages by them.
    fn page_box_of(
        doc: &WaveDoc,
        flags: ::style::stylesheets::PagePseudoClassFlags,
    ) -> (String, bool) {
        use ::style::properties::PropertyDeclaration;
        use ::style::stylesheets::Origin;
        use ::style::values::generics::length::GenericMargin;
        use ::style::values::generics::page::{GenericPageSize, PageOrientation, PageSizeOrientation};
        use ::style::values::specified::length::{Length, LengthPercentage, NoCalcLength};
        use ::style::values::specified::page::PaperSize;

        fn px_to_pt(px: f32) -> f64 {
            px as f64 * 0.75
        }
        fn nocalc_to_pt(l: &NoCalcLength) -> Option<f64> {
            l.to_px_if_absolute().map(px_to_pt)
        }
        fn length_to_pt(l: &Length) -> Option<f64> {
            l.to_computed_pixel_length_without_context()
                .ok()
                .map(px_to_pt)
        }
        fn margin_to_pt(v: &GenericMargin<LengthPercentage>) -> Option<f64> {
            match v {
                GenericMargin::Auto => Some(0.0),
                GenericMargin::LengthPercentage(LengthPercentage::Length(nc)) => nocalc_to_pt(nc),
                _ => None,
            }
        }
        fn paper_edges(paper: PaperSize) -> (f64, f64) {
            let short = nocalc_to_pt(&paper.short_edge().0).unwrap_or(0.0);
            let long = nocalc_to_pt(&paper.long_edge().0).unwrap_or(0.0);
            (short, long)
        }
        fn oriented(edges: (f64, f64), value: PageSizeOrientation) -> (f64, f64) {
            if value == PageSizeOrientation::Landscape {
                (edges.1, edges.0)
            } else {
                edges
            }
        }
        fn set_margin(slot: &mut Option<f64>, value: &GenericMargin<LengthPercentage>) {
            if let Some(points) = margin_to_pt(value) {
                *slot = Some(points);
            }
        }
        #[derive(Default)]
        struct Margins {
            top: Option<f64>,
            right: Option<f64>,
            bottom: Option<f64>,
            left: Option<f64>,
        }

        let mut size_pt: Option<(f64, f64)> = None;
        let mut margins = Margins::default();
        let mut orientation = PageOrientation::Upright;

        let mut has_selectors = false;
        let guard = doc.dom.shared_lock().read();
        {
            let mut apply_declaration = |decl: &PropertyDeclaration| match decl {
                PropertyDeclaration::Size(size) => {
                    let sized = match size {
                        GenericPageSize::Auto => None,
                        GenericPageSize::Size(size2d) => {
                            length_to_pt(&size2d.width.0).zip(length_to_pt(&size2d.height.0))
                        }
                        GenericPageSize::Orientation(value) => {
                            Some(oriented(paper_edges(PaperSize::A4), *value))
                        }
                        GenericPageSize::PaperSize(paper, value) => {
                            Some(oriented(paper_edges(*paper), *value))
                        }
                    };
                    if let Some(pts) = sized {
                        size_pt = Some(pts);
                    }
                }
                PropertyDeclaration::PageOrientation(value) => orientation = *value,
                PropertyDeclaration::MarginTop(value) => set_margin(&mut margins.top, value),
                PropertyDeclaration::MarginRight(value) => set_margin(&mut margins.right, value),
                PropertyDeclaration::MarginBottom(value) => set_margin(&mut margins.bottom, value),
                PropertyDeclaration::MarginLeft(value) => set_margin(&mut margins.left, value),
                _ => {}
            };

            for (extra_data, origin) in doc.dom.stylist().iter_extra_data_origins() {
                if origin != Origin::Author {
                    continue;
                }
                let empty_atom = ::stylo_atoms::Atom::default();
                let Some(rules) = extra_data.pages.rules.get(&empty_atom) else {
                    continue;
                };
                let mut matched = Vec::new();
                for rule_data in rules.iter() {
                    let page_rule = rule_data.rule.read_with(&guard);
                    has_selectors |= !page_rule.selectors.is_empty();
                    if let Some(specificity) = page_rule.match_specificity(flags) {
                        matched.push((specificity, page_rule.block.read_with(&guard)));
                    }
                }
                let order =
                    crate::paint::scene_record::sorted_indices(matched.len(), &mut |&a, &b| {
                        matched[a].0.cmp(&matched[b].0)
                    });
                for is_important in [false, true] {
                    order
                        .iter()
                        .flat_map(|&index| matched[index].1.declaration_importance_iter())
                        .filter(|(_, importance)| importance.important() == is_important)
                        .for_each(|(decl, _)| apply_declaration(decl));
                }
            }
        }

        let had_size = size_pt.is_some();
        let had_margin = [margins.top, margins.right, margins.bottom, margins.left]
            .iter()
            .any(|points| points.is_some());
        let orient_str = match orientation {
            PageOrientation::Upright => "upright",
            PageOrientation::RotateLeft => "rotate-left",
            PageOrientation::RotateRight => "rotate-right",
        };

        fn push_side(json: &mut String, value: Option<f64>) {
            match value {
                Some(points) => {
                    let _ = write!(json, "{points}");
                }
                None => json.push_str("null"),
            }
        }
        let mut json = String::new();
        json.push_str("{\"hasSize\":");
        json.push_str(if had_size { "true" } else { "false" });
        json.push_str(",\"hasMargin\":");
        json.push_str(if had_margin { "true" } else { "false" });
        json.push_str(",\"widthPt\":");
        let _ = write!(&mut json, "{}", size_pt.map_or(0.0, |size| size.0));
        json.push_str(",\"heightPt\":");
        let _ = write!(&mut json, "{}", size_pt.map_or(0.0, |size| size.1));
        json.push_str(",\"marginTopPt\":");
        push_side(&mut json, margins.top);
        json.push_str(",\"marginRightPt\":");
        push_side(&mut json, margins.right);
        json.push_str(",\"marginBottomPt\":");
        push_side(&mut json, margins.bottom);
        json.push_str(",\"marginLeftPt\":");
        push_side(&mut json, margins.left);
        json.push_str(",\"orientation\":\"");
        json.push_str(orient_str);
        json.push_str("\"}");
        (json, has_selectors)
    }
}
