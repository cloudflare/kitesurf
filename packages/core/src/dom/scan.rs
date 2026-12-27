// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Tokenizes HTML to collect script, import-map, iframe, and source-font metadata before setup.

use super::source_scan::{DoctypeScanner, SerifScanner, SourceDoctype, SourceScan, SourceScanState};
use html5ever::tendril::StrTendril;
use html5ever::tokenizer::states::RawKind;
use html5ever::tokenizer::{
    BufferQueue, Tag, TagKind, Token, TokenSink, TokenSinkResult, TokenizerOpts,
};
use std::cell::{Cell, RefCell};
use std::fmt::Write as _;
use std::rc::Rc;
use wasm_bindgen::prelude::*;
use wave_dom::parse::{shared_tokenizer, SharedSink, SharedTokenizer, WaveHandle};

mod integration_html;
use integration_html::IntegrationHtml;

/// Initial byte slice size used to settle XHTML sniffing, BOM stripping, and leading DOCTYPE
/// before feeding the rest of a chunk through the tokenizer without extra prefix copies.
const INITIAL_SNIFF_STEP_BYTES: usize = 512;
const MAX_UTF8_CONT_BACKUP_BYTES: usize = 3;
const UTF8_CONT_MASK: u8 = 0xC0;
const UTF8_CONT_TAG: u8 = 0x80;

pub(crate) struct ScanScript {
    pub src: Option<String>,
    pub kind: &'static str,
    pub defer: bool,
    pub is_async: bool,
    pub body: String,
    pub cross_origin: Option<String>,
    pub integrity: Option<String>,
    pub nonce: Option<String>,
    pub script_dom_index: usize,
}

pub(crate) struct ScanIframe {
    pub src: Option<String>,
    pub srcdoc: Option<String>,
    pub sandbox: Option<String>,
    pub name: Option<String>,
    pub id: Option<String>,
    pub loading: Option<String>,
    pub doc_order_index: usize,
}

pub(crate) struct ScanImportMap {
    pub body: String,
    pub script_dom_index: usize,
    pub base_href: Option<String>,
    pub nonce: Option<String>,
}

pub(crate) struct ScanModulePreload {
    pub href: String,
    pub nonce: Option<String>,
    pub integrity: Option<String>,
    pub cross_origin: Option<String>,
}

pub(crate) struct ScanResult {
    pub title: String,
    pub base_href: Option<String>,
    pub meta_csp: Vec<String>,
    pub import_maps: Vec<ScanImportMap>,
    pub scripts: Vec<ScanScript>,
    pub iframes: Vec<ScanIframe>,
    pub module_preloads: Vec<ScanModulePreload>,
    pub source: SourceScan,
}

fn write_string(out: &mut String, value: &str) {
    crate::dom::accessibility::write_string(out, value);
}

fn write_flag(out: &mut String, value: bool) {
    out.push_str(if value { "true" } else { "false" });
}

fn write_index(out: &mut String, value: usize) {
    let _ = write!(out, "{value}");
}

fn write_opt_string(out: &mut String, value: Option<&str>) {
    match value {
        Some(text) => write_string(out, text),
        None => out.push_str("null"),
    }
}

fn write_items<T>(out: &mut String, items: &[T], write: impl Fn(&mut String, &T)) {
    for (index, item) in items.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        write(out, item);
    }
}

fn write_script(out: &mut String, script: &ScanScript) {
    out.push_str("{\"src\":");
    write_opt_string(out, script.src.as_deref());
    out.push_str(",\"kind\":");
    write_string(out, script.kind);
    out.push_str(",\"defer\":");
    write_flag(out, script.defer);
    out.push_str(",\"async\":");
    write_flag(out, script.is_async);
    out.push_str(",\"body\":");
    write_string(out, &script.body);
    out.push_str(",\"crossOrigin\":");
    write_opt_string(out, script.cross_origin.as_deref());
    out.push_str(",\"integrity\":");
    write_opt_string(out, script.integrity.as_deref());
    out.push_str(",\"nonce\":");
    write_opt_string(out, script.nonce.as_deref());
    out.push_str(",\"scriptDomIndex\":");
    write_index(out, script.script_dom_index);
    out.push('}');
}

fn write_iframe(out: &mut String, frame: &ScanIframe) {
    out.push_str("{\"src\":");
    write_opt_string(out, frame.src.as_deref());
    out.push_str(",\"srcdoc\":");
    write_opt_string(out, frame.srcdoc.as_deref());
    out.push_str(",\"sandbox\":");
    write_opt_string(out, frame.sandbox.as_deref());
    out.push_str(",\"name\":");
    write_opt_string(out, frame.name.as_deref());
    out.push_str(",\"id\":");
    write_opt_string(out, frame.id.as_deref());
    out.push_str(",\"loading\":");
    write_opt_string(out, frame.loading.as_deref());
    out.push_str(",\"docOrderIndex\":");
    write_index(out, frame.doc_order_index);
    out.push('}');
}

fn write_import_map(out: &mut String, map: &ScanImportMap) {
    out.push_str("{\"body\":");
    write_string(out, &map.body);
    out.push_str(",\"scriptDomIndex\":");
    write_index(out, map.script_dom_index);
    out.push_str(",\"baseHref\":");
    write_opt_string(out, map.base_href.as_deref());
    out.push_str(",\"nonce\":");
    write_opt_string(out, map.nonce.as_deref());
    out.push('}');
}

fn write_module_preload(out: &mut String, preload: &ScanModulePreload) {
    out.push_str("{\"href\":");
    write_string(out, &preload.href);
    out.push_str(",\"nonce\":");
    write_opt_string(out, preload.nonce.as_deref());
    out.push_str(",\"integrity\":");
    write_opt_string(out, preload.integrity.as_deref());
    out.push_str(",\"crossOrigin\":");
    write_opt_string(out, preload.cross_origin.as_deref());
    out.push('}');
}

fn write_source_scan(out: &mut String, source: &SourceScan) {
    let fonts = &source.fonts;
    out.push_str("{\"fonts\":{\"outline\":");
    write_flag(out, fonts.outline);
    out.push_str(",\"outlineNonLatin\":");
    write_flag(out, fonts.outline_non_latin);
    out.push_str(",\"symbols\":");
    write_flag(out, fonts.symbols);
    out.push_str(",\"symbols2\":");
    write_flag(out, fonts.symbols2);
    out.push_str(",\"math\":");
    write_flag(out, fonts.math);
    out.push_str(",\"emoji\":");
    write_flag(out, fonts.emoji);
    out.push_str(",\"cjk\":");
    write_flag(out, fonts.cjk);
    out.push_str(",\"cjkRegions\":[");
    write_items(out, &fonts.cjk_regions, |out, tag| write_string(out, tag));
    out.push_str("],\"mono\":");
    write_flag(out, fonts.mono);
    out.push_str(",\"serif\":");
    write_flag(out, fonts.serif);
    out.push_str(",\"scripts\":[");
    write_items(out, &fonts.scripts, |out, tag| write_string(out, tag));
    out.push_str("],\"namedRefs\":");
    write_flag(out, fonts.named_refs);
    out.push_str("},\"eventHandlerAttributes\":");
    write_flag(out, source.event_handler_attributes);
    out.push_str(",\"doctype\":");
    match &source.doctype {
        None => out.push_str("null"),
        Some(doctype) => {
            out.push_str("{\"markup\":");
            write_string(out, &doctype.markup);
            out.push_str(",\"utf8End\":");
            write_index(out, doctype.utf8_end);
            out.push_str(",\"name\":");
            write_string(out, &doctype.name);
            out.push_str(",\"publicId\":");
            write_string(out, &doctype.public_id);
            out.push_str(",\"systemId\":");
            write_string(out, &doctype.system_id);
            out.push('}');
        }
    }
    out.push('}');
}

/// The scan as JSON. Absent optional values are `null`, as the startup probe expects.
pub(crate) fn write_scan_json(result: &ScanResult) -> String {
    let mut out = String::with_capacity(512);
    out.push_str("{\"title\":");
    write_string(&mut out, &result.title);
    out.push_str(",\"baseHref\":");
    write_opt_string(&mut out, result.base_href.as_deref());
    out.push_str(",\"metaCsp\":[");
    write_items(&mut out, &result.meta_csp, |out, value| {
        write_string(out, value)
    });
    out.push_str("],\"importMaps\":[");
    write_items(&mut out, &result.import_maps, write_import_map);
    out.push_str("],\"scripts\":[");
    write_items(&mut out, &result.scripts, write_script);
    out.push_str("],\"iframes\":[");
    write_items(&mut out, &result.iframes, write_iframe);
    out.push_str("],\"modulePreloads\":[");
    write_items(&mut out, &result.module_preloads, write_module_preload);
    out.push_str("],\"source\":");
    write_source_scan(&mut out, &result.source);
    out.push('}');
    out
}

enum Capture {
    Script {
        attrs: ScriptAttrs,
        body: String,
        index: Option<usize>,
        foreign: bool,
        nesting: usize,
    },
    Title {
        text: String,
    },
}

/// Script attributes `finish_script` reads, resolved in one pass over `tag.attrs`.
#[derive(Default)]
struct ScriptAttrs {
    type_: Option<String>,
    src: Option<String>,
    cross_origin: Option<String>,
    integrity: Option<String>,
    nonce: Option<String>,
    nomodule: bool,
    defer: bool,
    is_async: bool,
}

impl ScriptAttrs {
    fn new(tag: &Tag) -> Self {
        let mut attrs = ScriptAttrs::default();
        for attr in &tag.attrs {
            let name: &str = attr.name.local.as_ref();
            let value: &str = attr.value.as_ref();
            match name {
                "type" if attrs.type_.is_none() => {
                    attrs.type_ = Some(value.trim().to_ascii_lowercase());
                }
                "src" if attrs.src.is_none() => attrs.src = Some(value.trim().to_string()),
                "crossorigin" if attrs.cross_origin.is_none() => {
                    attrs.cross_origin = Some(value.to_string());
                }
                "integrity" if attrs.integrity.is_none() => {
                    let trimmed = value.trim();
                    if !trimmed.is_empty() {
                        attrs.integrity = Some(trimmed.to_string());
                    }
                }
                "nonce" if attrs.nonce.is_none() => {
                    if !value.is_empty() {
                        attrs.nonce = Some(value.to_string());
                    }
                }
                "nomodule" => attrs.nomodule = true,
                "defer" => attrs.defer = true,
                "async" => attrs.is_async = true,
                _ => {}
            }
        }
        attrs
    }
}

fn tag_attr<'a>(tag: &'a Tag, name: &str) -> Option<&'a str> {
    tag.attrs
        .iter()
        .find(|a| &*a.name.local == name)
        .map(|a| a.value.as_ref())
}

#[inline]
fn rel_has_modulepreload(rel: &[u8]) -> bool {
    rel.split(|b| b.is_ascii_whitespace())
        .any(|token| token.eq_ignore_ascii_case(b"modulepreload"))
}

/// HTML start-tag behavior for the raw fast path; other tags only scan attributes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FastTag {
    Other,
    RawText,
    Base,
    Meta,
    Link,
    Canvas,
    ListMarker,
    Mono,
    Svg,
    Math,
    Template,
}

#[inline(always)]
fn classify_fast_tag(name: &[u8]) -> FastTag {
    match name {
        b"script" | b"style" | b"title" | b"iframe" | b"textarea" | b"xmp" | b"noembed"
        | b"noframes" | b"noscript" | b"plaintext" => FastTag::RawText,
        b"base" => FastTag::Base,
        b"meta" => FastTag::Meta,
        b"link" => FastTag::Link,
        b"canvas" => FastTag::Canvas,
        b"ul" | b"ol" | b"li" => FastTag::ListMarker,
        b"code" | b"samp" | b"pre" | b"kbd" | b"tt" | b"listing" => FastTag::Mono,
        b"svg" => FastTag::Svg,
        b"math" => FastTag::Math,
        b"template" => FastTag::Template,
        _ => FastTag::Other,
    }
}

/// WHATWG foreign-content HTML breakout start tags (`html5ever` `rules.rs:1638-1642`).
fn is_foreign_breakout_tag(name: &[u8]) -> bool {
    const BREAKOUT: &[&[u8]] = &[
        b"b",
        b"big",
        b"blockquote",
        b"body",
        b"br",
        b"center",
        b"code",
        b"dd",
        b"div",
        b"dl",
        b"dt",
        b"em",
        b"embed",
        b"h1",
        b"h2",
        b"h3",
        b"h4",
        b"h5",
        b"h6",
        b"head",
        b"hr",
        b"i",
        b"img",
        b"li",
        b"listing",
        b"menu",
        b"meta",
        b"nobr",
        b"ol",
        b"p",
        b"pre",
        b"ruby",
        b"s",
        b"small",
        b"span",
        b"strike",
        b"strong",
        b"sub",
        b"sup",
        b"table",
        b"tt",
        b"u",
        b"ul",
        b"var",
    ];
    BREAKOUT.binary_search(&name).is_ok()
}

fn is_foreign_breakout_start(tag: &Tag) -> bool {
    let name: &str = tag.name.as_ref();
    is_foreign_breakout_tag(name.as_bytes())
        || (name == "font"
            && tag
                .attrs
                .iter()
                .any(|a| matches!(a.name.local.as_ref(), "color" | "face" | "size")))
}

const FOREIGN_SCOPE_COUNT: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum ForeignScope {
    Svg = 0,
    Math = 1,
    MathMglyph = 2,
    MathMalignmark = 3,
    SvgForeignObject = 4,
    SvgDesc = 5,
    SvgTitle = 6,
    MathMi = 7,
    MathMo = 8,
    MathMn = 9,
    MathMs = 10,
    MathMtext = 11,
    MathAnnotationXml = 12,
    MathAnnotationXmlHtml = 13,
    OtherSvg = 14,
    OtherMath = 15,
}

impl ForeignScope {
    #[inline]
    fn is_foreign_content(self) -> bool {
        matches!(
            self,
            Self::Svg
                | Self::Math
                | Self::MathMglyph
                | Self::MathMalignmark
                | Self::MathAnnotationXml
                | Self::OtherSvg
                | Self::OtherMath
        )
    }

    #[inline]
    fn is_svg_content(self) -> bool {
        matches!(
            self,
            Self::Svg | Self::SvgForeignObject | Self::SvgDesc | Self::SvgTitle | Self::OtherSvg
        )
    }

    #[inline]
    fn is_mathml_content(self) -> bool {
        matches!(
            self,
            Self::Math
                | Self::MathMglyph
                | Self::MathMalignmark
                | Self::MathAnnotationXml
                | Self::OtherMath
        )
    }

    #[inline]
    fn is_mathml_text_integration(self) -> bool {
        matches!(
            self,
            Self::MathMi | Self::MathMo | Self::MathMn | Self::MathMs | Self::MathMtext
        )
    }

    #[inline]
    fn tag_name(self) -> &'static [u8] {
        match self {
            Self::Svg => b"svg",
            Self::Math => b"math",
            Self::MathMglyph => b"mglyph",
            Self::MathMalignmark => b"malignmark",
            Self::SvgForeignObject => b"foreignobject",
            Self::SvgDesc => b"desc",
            Self::SvgTitle => b"title",
            Self::MathMi => b"mi",
            Self::MathMo => b"mo",
            Self::MathMn => b"mn",
            Self::MathMs => b"ms",
            Self::MathMtext => b"mtext",
            Self::MathAnnotationXml | Self::MathAnnotationXmlHtml => b"annotation-xml",
            Self::OtherSvg | Self::OtherMath => b"",
        }
    }
}

/// Inline tag name for anonymous foreign elements, spilling to the heap past 16 bytes.
#[derive(Clone, PartialEq, Eq, Hash)]
enum ForeignTagName {
    Inline { bytes: [u8; 16], len: u8 },
    Heap(Box<[u8]>),
}

impl ForeignTagName {
    fn new(name: &[u8]) -> Self {
        if name.len() <= 16 {
            let mut bytes = [0u8; 16];
            for (dst, &src) in bytes.iter_mut().zip(name) {
                *dst = src.to_ascii_lowercase();
            }
            Self::Inline {
                bytes,
                len: name.len() as u8,
            }
        } else {
            Self::Heap(
                name.iter()
                    .map(|b| b.to_ascii_lowercase())
                    .collect::<Vec<_>>()
                    .into_boxed_slice(),
            )
        }
    }

    #[inline]
    fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Inline { bytes, len } => &bytes[..*len as usize],
            Self::Heap(bytes) => bytes,
        }
    }
}

/// Per-name counts of anonymous foreign elements in the current integration segment. There are
/// normally few distinct names, so a flat list beats a map.
#[derive(Default)]
struct OtherCounts(Vec<(ForeignTagName, u32)>);

impl OtherCounts {
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn increment(&mut self, name: &ForeignTagName) {
        if let Some((_, count)) = self.0.iter_mut().find(|(key, _)| key == name) {
            *count += 1;
        } else {
            self.0.push((name.clone(), 1));
        }
    }

    fn decrement(&mut self, name: &ForeignTagName) {
        if let Some(index) = self.0.iter().position(|(key, _)| key == name) {
            self.0[index].1 -= 1;
            if self.0[index].1 == 0 {
                self.0.remove(index);
            }
        }
    }

    fn contains(&self, name: &ForeignTagName) -> bool {
        self.0.iter().any(|(key, count)| key == name && *count > 0)
    }
}

/// Scope a foreign-content element name pushes or closes, per `html5ever`'s foreign rules.
#[inline]
fn foreign_scope_of(name: &[u8]) -> Option<ForeignScope> {
    Some(match name {
        b"svg" => ForeignScope::Svg,
        b"math" => ForeignScope::Math,
        b"foreignobject" => ForeignScope::SvgForeignObject,
        b"desc" => ForeignScope::SvgDesc,
        b"title" => ForeignScope::SvgTitle,
        b"mi" => ForeignScope::MathMi,
        b"mo" => ForeignScope::MathMo,
        b"mn" => ForeignScope::MathMn,
        b"ms" => ForeignScope::MathMs,
        b"mtext" => ForeignScope::MathMtext,
        b"mglyph" => ForeignScope::MathMglyph,
        b"malignmark" => ForeignScope::MathMalignmark,
        _ => return None,
    })
}

#[derive(Clone)]
struct ForeignFrame {
    scope: ForeignScope,
    other_name: Option<ForeignTagName>,
    html_open: Option<Box<IntegrationHtml>>,
    foreign_templates: usize,
}

impl ForeignFrame {
    #[inline]
    fn tag_name(&self) -> &[u8] {
        match &self.other_name {
            Some(name) => name.as_bytes(),
            None => self.scope.tag_name(),
        }
    }
}

#[derive(Clone, Copy)]
struct HtmlTemplateContext {
    foreign_len: usize,
    html_open_len: usize,
}

#[derive(Default)]
struct ScanState {
    title: Option<String>,
    base_href: Option<String>,
    meta_csp: Vec<String>,
    import_maps: Vec<ScanImportMap>,
    scripts: Vec<ScanScript>,
    iframes: Vec<ScanIframe>,
    module_preloads: Vec<ScanModulePreload>,
    capture: Option<Capture>,
    html_templates: Vec<HtmlTemplateContext>,
    foreign_stack: Vec<ForeignFrame>,
    /// Per-scope counts in the trailing integration-HTML-empty segment, keeping mismatched
    /// closes O(1).
    segment_counts: [u32; FOREIGN_SCOPE_COUNT],
    saved_segment_counts: Vec<[u32; FOREIGN_SCOPE_COUNT]>,
    /// Per-name counts for anonymous foreign elements in the same trailing segment.
    other_counts: OtherCounts,
    saved_other_counts: Vec<OtherCounts>,
    in_html_title: bool,
    script_counter: usize,
    is_xhtml: bool,
    in_style: bool,
    style_foreign_depth: Option<usize>,
    source: SourceScanState,
}

impl ScanState {
    #[inline]
    fn template_depth(&self) -> usize {
        self.html_templates.len()
    }

    #[inline]
    fn open_html_template(&mut self) {
        let html_open_len = self.foreign_stack.last().map_or(0, |frame| {
            frame
                .html_open
                .as_ref()
                .map_or(0, |html_open| html_open.len())
        });
        self.html_templates.push(HtmlTemplateContext {
            foreign_len: self.foreign_stack.len(),
            html_open_len,
        });
        if let Some(frame) = self.foreign_stack.last_mut() {
            frame
                .html_open
                .get_or_insert_with(|| Box::new(IntegrationHtml::new()))
                .push_template_barrier();
        }
    }

    #[inline]
    fn close_html_template(&mut self) {
        let Some(context) = self.html_templates.pop() else {
            return;
        };
        while self.foreign_stack.len() > context.foreign_len {
            if let Some(frame) = self.foreign_stack.last_mut() {
                if let Some(html_open) = frame.html_open.as_mut() {
                    html_open.clear();
                }
            }
            self.pop_foreign_frame();
        }
        if let Some(frame) = self.foreign_stack.last_mut() {
            if let Some(html_open) = frame.html_open.as_mut() {
                html_open.truncate(context.html_open_len);
            }
        }
    }

    #[inline]
    fn close_foreign_template(&mut self) -> bool {
        if !self.in_foreign_content() {
            return false;
        }
        let Some(top) = self.foreign_stack.last_mut() else {
            return false;
        };
        if top.foreign_templates == 0 {
            return false;
        }
        top.foreign_templates -= 1;
        true
    }

    #[inline(always)]
    fn apply_simple_start_tag(&mut self, tag: FastTag, self_closing: bool, xml_closed: bool) {
        match tag {
            FastTag::Canvas => self.source.on_full_outline(),
            FastTag::ListMarker => self.source.on_list_marker(),
            FastTag::Mono => self.source.mono = true,
            FastTag::Svg => {
                if !self_closing {
                    self.push_foreign_scope(ForeignScope::Svg);
                }
            }
            FastTag::Math => {
                if !self_closing {
                    self.push_foreign_scope(ForeignScope::Math);
                }
            }
            FastTag::Template if !xml_closed => {
                self.open_html_template();
            }
            _ => {}
        }
    }

    #[inline]
    fn in_foreign_content(&self) -> bool {
        self.foreign_stack
            .last()
            .is_some_and(|frame| frame.scope.is_foreign_content())
    }

    #[inline]
    fn in_integration_html(&self) -> bool {
        self.foreign_stack.last().is_some_and(|frame| {
            frame
                .html_open
                .as_ref()
                .is_some_and(|html_open| !html_open.is_empty())
        })
    }

    #[inline]
    fn current_node_is_foreign(&self) -> bool {
        !self.foreign_stack.is_empty() && !self.in_integration_html()
    }

    #[inline]
    fn in_mathml_text_integration_direct(&self) -> bool {
        self.foreign_stack.last().is_some_and(|frame| {
            frame
                .html_open
                .as_ref()
                .is_none_or(|html_open| html_open.is_empty())
                && frame.scope.is_mathml_text_integration()
        })
    }

    #[inline]
    fn push_foreign_scope(&mut self, scope: ForeignScope) {
        self.push_foreign_frame(scope, None);
    }

    #[inline]
    fn push_other_foreign_scope(&mut self, name: &[u8]) {
        let scope = if self
            .foreign_stack
            .last()
            .is_some_and(|frame| frame.scope.is_svg_content())
        {
            ForeignScope::OtherSvg
        } else {
            ForeignScope::OtherMath
        };
        let key = ForeignTagName::new(name);
        self.push_foreign_frame(scope, Some(key));
    }

    #[inline]
    fn push_foreign_frame(&mut self, scope: ForeignScope, other_name: Option<ForeignTagName>) {
        if self.in_integration_html() {
            self.saved_segment_counts.push(self.segment_counts);
            self.segment_counts = [0; FOREIGN_SCOPE_COUNT];
            self.saved_other_counts
                .push(std::mem::take(&mut self.other_counts));
        }
        if let Some(name) = &other_name {
            self.other_counts.increment(name);
        } else {
            self.segment_counts[scope as usize] += 1;
        }
        self.foreign_stack.push(ForeignFrame {
            scope,
            other_name,
            html_open: None,
            foreign_templates: 0,
        });
        if scope == ForeignScope::Svg {
            self.source.on_svg_start();
        }
    }

    #[inline]
    fn pop_foreign_frame(&mut self) {
        let Some(frame) = self.foreign_stack.pop() else {
            return;
        };
        debug_assert!(frame
            .html_open
            .as_ref()
            .is_none_or(|html_open| html_open.is_empty()));
        if let Some(name) = &frame.other_name {
            self.other_counts.decrement(name);
        } else {
            self.segment_counts[frame.scope as usize] -= 1;
        }
        if frame.scope == ForeignScope::Svg {
            self.source.on_svg_end();
        }
        if self.in_integration_html() {
            self.segment_counts = self
                .saved_segment_counts
                .pop()
                .unwrap_or([0; FOREIGN_SCOPE_COUNT]);
            self.other_counts = self.saved_other_counts.pop().unwrap_or_default();
        }
    }

    #[inline]
    fn end_style(&mut self) {
        self.in_style = false;
        self.style_foreign_depth = None;
        self.source.reset_style_mono();
    }

    #[inline]
    fn leave_foreign_element(&mut self) {
        if self
            .style_foreign_depth
            .is_some_and(|depth| self.foreign_stack.len() < depth)
        {
            self.end_style();
        }
    }

    #[inline]
    fn exit_foreign_content(&mut self) {
        while self.in_foreign_content() {
            self.pop_foreign_frame();
        }
        self.leave_foreign_element();
    }

    #[inline]
    fn segment_has_tag(&self, name: &[u8]) -> bool {
        if name == b"annotation-xml"
            && (self.segment_counts[ForeignScope::MathAnnotationXml as usize] > 0
                || self.segment_counts[ForeignScope::MathAnnotationXmlHtml as usize] > 0)
        {
            return true;
        }
        if let Some(scope) = foreign_scope_of(name) {
            if self.segment_counts[scope as usize] > 0 {
                return true;
            }
        }
        if self.other_counts.is_empty() {
            return false;
        }
        let key = ForeignTagName::new(name);
        self.other_counts.contains(&key)
    }

    fn close_foreign_tag(&mut self, name: &[u8]) {
        if !self.current_node_is_foreign() || !self.segment_has_tag(name) {
            return;
        }
        let idx = self
            .foreign_stack
            .iter()
            .enumerate()
            .rev()
            .take_while(|(_, frame)| {
                frame
                    .html_open
                    .as_ref()
                    .is_none_or(|html_open| html_open.is_empty())
            })
            .find(|(_, frame)| frame.tag_name().eq_ignore_ascii_case(name))
            .map(|(i, _)| i);
        let Some(idx) = idx else {
            return;
        };
        while self.foreign_stack.len() > idx {
            self.pop_foreign_frame();
        }
        self.leave_foreign_element();
    }

    /// Handles a start tag in foreign content (not inside an HTML integration point).
    /// Returns `true` if handled in foreign mode, or `false` after breaking out to HTML.
    fn on_foreign_start_tag(&mut self, tag: &Tag) -> bool {
        if !self.is_xhtml && is_foreign_breakout_start(tag) {
            self.exit_foreign_content();
            return false;
        }
        let top = self.foreign_stack.last().map(|f| f.scope);
        let in_svg = top.is_some_and(ForeignScope::is_svg_content);
        let in_math = top.is_some_and(ForeignScope::is_mathml_content);
        let name: &str = tag.name.as_ref();
        let name_bytes = name.as_bytes();
        if name == "text" && in_svg {
            self.source.on_svg_text();
        }
        let known_scope = foreign_scope_of(name_bytes);
        let annotation_xml = in_math && name == "annotation-xml";
        if annotation_xml {
            if !tag.self_closing {
                let encoding = tag_attr(tag, "encoding").unwrap_or("");
                let scope = if encoding.eq_ignore_ascii_case("text/html")
                    || encoding.eq_ignore_ascii_case("application/xhtml+xml")
                {
                    ForeignScope::MathAnnotationXmlHtml
                } else {
                    ForeignScope::MathAnnotationXml
                };
                self.push_foreign_scope(scope);
            }
        } else if let Some(scope) = known_scope {
            // `mglyph`/`malignmark` only nest inside MathML text integration points.
            let nests = !matches!(
                scope,
                ForeignScope::MathMglyph | ForeignScope::MathMalignmark
            );
            let parent_ok = if scope.is_svg_content() {
                in_svg
            } else {
                in_math
            };
            if nests && parent_ok && !tag.self_closing {
                self.push_foreign_scope(scope);
            }
        }
        if top == Some(ForeignScope::MathAnnotationXml) && name == "svg" && !tag.self_closing {
            self.push_foreign_scope(ForeignScope::Svg);
        }
        if !tag.self_closing
            && known_scope.is_none()
            && !annotation_xml
            && !matches!(name, "script" | "template")
        {
            self.push_other_foreign_scope(name_bytes);
        }
        match name {
            "canvas" => self.source.on_full_outline(),
            "iframe" if tag_attr(tag, "srcdoc").is_some_and(|v| !v.is_empty()) => {
                self.source.on_full_outline();
            }
            "style" if !tag.self_closing && !self.in_style => {
                self.in_style = true;
                self.style_foreign_depth = Some(self.foreign_stack.len());
            }
            "script" => self.start_script(tag, true),
            "template" if !tag.self_closing => {
                if let Some(top) = self.foreign_stack.last_mut() {
                    top.foreign_templates += 1;
                }
            }
            _ => {}
        }
        true
    }

    #[inline(never)]
    fn on_end_tag_bytes(&mut self, name: &[u8]) {
        if self.in_integration_html() {
            match name {
                b"style" => {
                    self.end_style();
                    return;
                }
                b"title" => {
                    self.in_html_title = false;
                    return;
                }
                b"template" => {
                    self.close_html_template();
                    return;
                }
                _ => {}
            }
            let html_rules = !self.is_xhtml;
            if let Some(top) = self.foreign_stack.last_mut() {
                if let Some(html_open) = top.html_open.as_mut() {
                    html_open.close_end(name, html_rules);
                }
            }
            return;
        }

        if matches!(name, b"p" | b"br") && !self.is_xhtml && self.in_foreign_content() {
            self.exit_foreign_content();
            return;
        }
        if name == b"style" {
            self.close_foreign_tag(name);
            self.end_style();
            return;
        }
        if name == b"title" {
            if self.in_html_title {
                self.in_html_title = false;
            } else {
                self.close_foreign_tag(name);
            }
            return;
        }
        if name == b"template" {
            if !self.close_foreign_template() {
                self.close_html_template();
            }
            return;
        }
        if self.current_node_is_foreign() {
            self.close_foreign_tag(name);
        }
    }

    fn finish_capture(&mut self) {
        match self.capture.take() {
            Some(Capture::Script {
                attrs, body, index, ..
            }) => {
                self.source.scan_script_mono(body.as_bytes());
                self.source.scan_script_numeric_refs(body.as_bytes());
                self.source.scan_script_named_refs(body.as_bytes());
                self.finish_script(attrs, body, index);
            }
            Some(Capture::Title { text }) if self.title.is_none() => {
                self.title = Some(text);
            }
            Some(Capture::Title { .. }) | None => {}
        }
    }

    fn finish_script(&mut self, attrs: ScriptAttrs, body: String, index: Option<usize>) {
        let Some(index) = index else { return };
        let raw_type = attrs.type_.as_deref().unwrap_or("");
        if raw_type == "importmap" {
            if attrs.src.is_none() && !body.trim().is_empty() {
                self.import_maps.push(ScanImportMap {
                    body,
                    script_dom_index: index,
                    base_href: self.base_href.clone(),
                    nonce: attrs.nonce,
                });
            }
            return;
        }
        if !raw_type.is_empty()
            && raw_type != "text/javascript"
            && raw_type != "application/javascript"
            && raw_type != "module"
        {
            return;
        }
        // A browser that runs modules skips a classic script marked nomodule: no fetch, no events.
        if raw_type != "module" && attrs.nomodule {
            return;
        }
        let src = attrs.src.filter(|src| !src.is_empty());
        let body = if src.is_some() { String::new() } else { body };
        if src.is_none() && body.trim().is_empty() {
            return;
        }
        self.scripts.push(ScanScript {
            src,
            kind: if raw_type == "module" {
                "module"
            } else {
                "classic"
            },
            defer: attrs.defer,
            is_async: attrs.is_async,
            body,
            cross_origin: attrs.cross_origin,
            integrity: attrs.integrity,
            nonce: attrs.nonce,
            script_dom_index: index,
        });
    }

    fn start_script(&mut self, tag: &Tag, foreign: bool) {
        // Count non-template scripts before filtering type.
        // Indices therefore follow the document's script order.
        let index = if self.template_depth() == 0 {
            let i = self.script_counter;
            self.script_counter += 1;
            Some(i)
        } else {
            None
        };
        let attrs = ScriptAttrs::new(tag);
        if (foreign || self.is_xhtml) && tag.self_closing {
            self.finish_script(attrs, String::new(), index);
            return;
        }
        self.capture = Some(Capture::Script {
            attrs,
            body: String::new(),
            index,
            foreign,
            nesting: 0,
        });
    }

    fn capture_link_preload(&mut self, tag: &Tag) {
        let is_modulepreload = tag_attr(tag, "rel")
            .map(str::as_bytes)
            .is_some_and(rel_has_modulepreload);
        let script_destination = tag_attr(tag, "as")
            .map(|value| value.is_empty() || value.eq_ignore_ascii_case("script"))
            .unwrap_or(true);
        if let Some(href) = tag_attr(tag, "href").filter(|href| !href.is_empty()) {
            if is_modulepreload && script_destination {
                self.module_preloads.push(ScanModulePreload {
                    href: href.to_string(),
                    nonce: tag_attr(tag, "nonce").map(str::to_string),
                    integrity: tag_attr(tag, "integrity").map(str::to_string),
                    cross_origin: tag_attr(tag, "crossorigin").map(str::to_string),
                });
            }
        }
    }

    fn capture_meta_csp(&mut self, tag: &Tag) {
        let equiv = tag_attr(tag, "http-equiv")
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if equiv != "content-security-policy" {
            return;
        }
        if let Some(content) = tag_attr(tag, "content") {
            let content = content.trim();
            if !content.is_empty() {
                self.meta_csp.push(content.to_string());
            }
        }
    }
    #[cold]
    #[inline(never)]
    fn on_text_slice_slow(&mut self, text: &str, known_ascii: bool) {
        self.source
            .scan_text_with_ascii(text.as_bytes(), self.in_style, known_ascii);
        if let Some(capture) = &mut self.capture {
            match capture {
                Capture::Script { body, .. } => body.push_str(text),
                Capture::Title { text: title } => title.push_str(text),
            }
        }
    }
}

#[derive(Default)]
struct ScanSink {
    state: RefCell<ScanState>,
    /// Cached `in_style || capture.is_some()` so ASCII text skips the RefCell borrow.
    text_slow: Cell<bool>,
}

fn raw_result(disabled: bool, kind: RawKind) -> TokenSinkResult<WaveHandle> {
    if disabled {
        TokenSinkResult::Continue
    } else {
        TokenSinkResult::RawData(kind)
    }
}

impl TokenSink for ScanSink {
    type Handle = WaveHandle;

    // The scan ignores token line numbers, so the tokenizer skips newline tracking.
    const TRACK_LINES: bool = false;

    fn adjusted_current_node_present_but_not_in_html_namespace(&self) -> bool {
        let s = self.state.borrow();
        s.is_xhtml || s.current_node_is_foreign()
    }

    #[inline(always)]
    fn process_text_slice(&self, text: &str, _line_number: u64, known_ascii: bool) {
        if known_ascii && !self.text_slow.get() {
            return;
        }
        let mut s = self.state.borrow_mut();
        s.on_text_slice_slow(text, known_ascii);
    }

    #[inline(always)]
    fn try_pop_end_tag(&self, name_bytes: &[u8]) -> bool {
        let mut s = self.state.borrow_mut();
        if s.capture.is_some() {
            return false;
        }
        if s.foreign_stack.is_empty() && !s.in_style && !s.in_html_title && s.template_depth() == 0
        {
            return true;
        }
        s.on_end_tag_bytes(name_bytes);
        self.text_slow.set(s.in_style || s.capture.is_some());
        true
    }

    const USE_RAW_START_TAG: bool = true;

    #[inline]
    fn try_process_fast_start_tag_raw(
        &self,
        name_bytes: &[u8],
        tag_has_upper: bool,
        buf: &[u8],
        attr_spans: &[(u32, u32, u32, u32, bool, bool)],
        all_vals_ascii: bool,
        self_closing: bool,
    ) -> bool {
        if tag_has_upper {
            return false;
        }
        let mut s = self.state.borrow_mut();
        if s.capture.is_some() {
            return false;
        }
        if !s.foreign_stack.is_empty() {
            if !s.in_foreign_content() {
                return false;
            }
            if foreign_scope_of(name_bytes).is_some()
                || matches!(
                    name_bytes,
                    b"annotation-xml"
                        | b"style"
                        | b"script"
                        | b"text"
                        | b"canvas"
                        | b"iframe"
                        | b"template"
                )
                || (!s.is_xhtml && (is_foreign_breakout_tag(name_bytes) || name_bytes == b"font"))
            {
                return false;
            }
            if !self_closing {
                s.push_other_foreign_scope(name_bytes);
            }
        } else {
            let tag = classify_fast_tag(name_bytes);
            if tag == FastTag::RawText {
                return false;
            }
            match tag {
                FastTag::Base if s.base_href.is_none() && s.template_depth() == 0 => {
                    return false;
                }
                FastTag::Meta
                    if s.template_depth() == 0
                        && attr_spans.iter().any(|&(ns, ne, _, _, _, _)| {
                            buf.get(ns as usize..ne as usize)
                                .is_some_and(|n| n.eq_ignore_ascii_case(b"http-equiv"))
                        }) =>
                {
                    return false;
                }
                FastTag::Link
                    if s.template_depth() == 0
                        && attr_spans.iter().any(|&(ns, ne, vs, ve, _, _)| {
                            buf.get(ns as usize..ne as usize)
                                .is_some_and(|n| n.eq_ignore_ascii_case(b"rel"))
                                && buf
                                    .get(vs as usize..ve as usize)
                                    .is_some_and(rel_has_modulepreload)
                        }) =>
                {
                    return false;
                }
                _ => {}
            }
            let xml_closed = s.is_xhtml && self_closing;
            s.apply_simple_start_tag(tag, self_closing, xml_closed);
        }
        if !attr_spans.is_empty() {
            let scan_cp = !all_vals_ascii && s.source.needs_codepoint_scan();
            for &(ns, ne, vs, ve, _, _) in attr_spans {
                let attr_name = buf.get(ns as usize..ne as usize).unwrap_or(&[]);
                let val = if ve <= vs {
                    &[][..]
                } else {
                    buf.get(vs as usize..ve as usize).unwrap_or(&[])
                };
                s.source.scan_attr_bytes(attr_name, val, scan_cp);
            }
        }
        true
    }

    fn process_token(&self, token: Token, _line_number: u64) -> TokenSinkResult<WaveHandle> {
        let s = &mut *self.state.borrow_mut();

        if let Token::TagToken(tag) = &token {
            if tag.kind == TagKind::StartTag {
                let scan_cp = s.source.needs_codepoint_scan();
                for a in &tag.attrs {
                    s.source
                        .scan_attr_bytes(a.name.local.as_bytes(), a.value.as_bytes(), scan_cp);
                }
            }
        }

        if s.capture.is_some() {
            let is_xhtml = s.is_xhtml;
            let done = match (&mut s.capture, &token) {
                (Some(Capture::Script { body, .. }), Token::CharacterTokens(t)) => {
                    s.source.scan_text(t.as_bytes(), false);
                    body.push_str(t);
                    false
                }
                (Some(Capture::Script { body, .. }), Token::NullCharacterToken) => {
                    body.push('\u{FFFD}');
                    false
                }
                (
                    Some(Capture::Script {
                        foreign, nesting, ..
                    }),
                    Token::TagToken(tag),
                ) if &*tag.name == "script" => match tag.kind {
                    // Only reachable for foreign or XHTML scripts: raw-text
                    // script content never tokenizes nested tags.
                    TagKind::StartTag => {
                        if (*foreign || is_xhtml) && !tag.self_closing {
                            *nesting += 1;
                        }
                        false
                    }
                    TagKind::EndTag => {
                        if *nesting > 0 {
                            *nesting -= 1;
                            false
                        } else {
                            true
                        }
                    }
                },
                (Some(Capture::Title { text }), Token::CharacterTokens(t)) => {
                    s.source.scan_text(t.as_bytes(), false);
                    text.push_str(t);
                    false
                }
                (Some(Capture::Title { text }), Token::NullCharacterToken) => {
                    text.push('\u{FFFD}');
                    false
                }
                (Some(Capture::Title { .. }), Token::TagToken(tag))
                    if tag.kind == TagKind::EndTag && &*tag.name == "title" =>
                {
                    true
                }
                (Some(_), Token::EOFToken) => true,
                _ => false,
            };
            if done {
                s.finish_capture();
            }
            self.text_slow.set(s.in_style || s.capture.is_some());
            return TokenSinkResult::Continue;
        }

        match &token {
            Token::CharacterTokens(t) => {
                s.source.scan_text(t.as_bytes(), s.in_style);
                TokenSinkResult::Continue
            }
            Token::TagToken(tag) => {
                let name: &str = tag.name.as_ref();
                if tag.kind == TagKind::EndTag {
                    s.on_end_tag_bytes(name.as_bytes());
                    self.text_slow.set(s.in_style || s.capture.is_some());
                    return TokenSinkResult::Continue;
                }
                if s.in_foreign_content() {
                    let handled = s.on_foreign_start_tag(tag);
                    self.text_slow.set(s.in_style || s.capture.is_some());
                    if handled {
                        return TokenSinkResult::Continue;
                    }
                }
                if s.in_mathml_text_integration_direct() {
                    match name {
                        "mglyph" => {
                            if !tag.self_closing {
                                s.push_foreign_scope(ForeignScope::MathMglyph);
                            }
                            return TokenSinkResult::Continue;
                        }
                        "malignmark" => {
                            if !tag.self_closing {
                                s.push_foreign_scope(ForeignScope::MathMalignmark);
                            }
                            return TokenSinkResult::Continue;
                        }
                        _ => {}
                    }
                }

                let xml_closed = s.is_xhtml && tag.self_closing;
                if !s.foreign_stack.is_empty()
                    && !xml_closed
                    && !matches!(
                        name,
                        "svg" | "math" | "script" | "title" | "style" | "template"
                    )
                {
                    let html_rules = !s.is_xhtml;
                    if let Some(top) = s.foreign_stack.last_mut() {
                        top.html_open
                            .get_or_insert_with(|| Box::new(IntegrationHtml::new()))
                            .push_start(name.as_bytes(), html_rules);
                    }
                }
                match name {
                    "script" => {
                        s.start_script(tag, false);
                        self.text_slow.set(s.in_style || s.capture.is_some());
                        raw_result(xml_closed || s.is_xhtml, RawKind::ScriptData)
                    }
                    "title" => {
                        if xml_closed {
                            return TokenSinkResult::Continue;
                        }
                        if s.title.is_none() && s.template_depth() == 0 {
                            s.capture = Some(Capture::Title {
                                text: String::new(),
                            });
                        } else {
                            s.in_html_title = true;
                        }
                        self.text_slow.set(s.in_style || s.capture.is_some());
                        raw_result(s.is_xhtml, RawKind::Rcdata)
                    }
                    "style" => {
                        if xml_closed {
                            return TokenSinkResult::Continue;
                        }
                        s.in_style = true;
                        self.text_slow.set(s.in_style || s.capture.is_some());
                        raw_result(s.is_xhtml, RawKind::Rawtext)
                    }
                    "textarea" if !xml_closed => {
                        s.source.mono = true;
                        raw_result(s.is_xhtml, RawKind::Rcdata)
                    }
                    "xmp" => {
                        s.source.mono = true;
                        raw_result(xml_closed || s.is_xhtml, RawKind::Rawtext)
                    }
                    "noembed" | "noframes" | "noscript" if !xml_closed => {
                        raw_result(s.is_xhtml, RawKind::Rawtext)
                    }
                    "plaintext" => {
                        s.source.mono = true;
                        if xml_closed || s.is_xhtml {
                            TokenSinkResult::Continue
                        } else {
                            TokenSinkResult::Plaintext
                        }
                    }
                    "iframe" => {
                        if tag_attr(tag, "srcdoc").is_some_and(|v| !v.is_empty()) {
                            s.source.on_full_outline();
                        }
                        if s.template_depth() == 0 {
                            let idx = s.iframes.len();
                            s.iframes.push(ScanIframe {
                                src: tag_attr(tag, "src").map(str::to_string),
                                srcdoc: tag_attr(tag, "srcdoc").map(str::to_string),
                                sandbox: tag_attr(tag, "sandbox").map(str::to_string),
                                name: tag_attr(tag, "name").map(str::to_string),
                                id: tag_attr(tag, "id").map(str::to_string),
                                loading: tag_attr(tag, "loading").map(str::to_string),
                                doc_order_index: idx,
                            });
                        }
                        raw_result(xml_closed || s.is_xhtml, RawKind::Rawtext)
                    }
                    "template" | "svg" | "math" | "canvas" | "ul" | "ol" | "li" | "code"
                    | "samp" | "pre" | "kbd" | "tt" | "listing" => {
                        let fast = classify_fast_tag(name.as_bytes());
                        s.apply_simple_start_tag(fast, tag.self_closing, xml_closed);
                        TokenSinkResult::Continue
                    }
                    "base" if s.base_href.is_none() && s.template_depth() == 0 => {
                        if let Some(href) = tag_attr(tag, "href") {
                            s.base_href = Some(href.to_string());
                        }
                        TokenSinkResult::Continue
                    }
                    "link" if s.template_depth() == 0 => {
                        s.capture_link_preload(tag);
                        TokenSinkResult::Continue
                    }
                    "meta" if s.template_depth() == 0 => {
                        s.capture_meta_csp(tag);
                        TokenSinkResult::Continue
                    }
                    _ => TokenSinkResult::Continue,
                }
            }
            _ => TokenSinkResult::Continue,
        }
    }
}

/// Splits `text` into pieces of about `chunk_bytes`, never inside a character.
#[cfg(test)]
fn str_chunks(mut text: &str, chunk_bytes: usize) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        let mut end = chunk_bytes.max(1).min(text.len());
        while !text.is_char_boundary(end) {
            end += 1;
        }
        let (chunk, rest) = text.split_at(end);
        text = rest;
        Some(chunk)
    })
}

#[cfg(test)]
pub(crate) fn scan_document_in_chunks(html: &str, chunk_bytes: usize) -> ScanResult {
    let mut scanner = DocScanner::new();
    for chunk in str_chunks(html, chunk_bytes) {
        scanner.push_str(chunk);
    }
    scanner.finish_scan()
}

/// Scans a page pushed in parts, so the page is never copied into wasm whole: wasm memory
/// never shrinks, and a whole copy kept the page's size in the engine for the session.
#[wasm_bindgen]
pub struct DocScanner {
    tokenizer: SharedTokenizer,
    sink: Rc<ScanSink>,
    input: BufferQueue,
    /// The page's start, held until it settles whether the page is XHTML, which decides how
    /// its tokens are read. `None` once the tokenizer has started.
    pending: Option<String>,
    /// Pending length at which the sniff runs next; doubling keeps a long prolog linear.
    next_sniff: usize,
    /// Whether the document's own leading U+FEFF is still to be dropped.
    strip_bom: bool,
    doctype: DoctypeScanner,
    serif: SerifScanner,
}

// wasm-bindgen requires this marker for exported receivers. A panic leaves the tokenizer
// half-updated, but `scanDocument` frees a scanner whose push threw and never reads it again.
impl std::panic::RefUnwindSafe for DocScanner {}
impl std::panic::UnwindSafe for DocScanner {}

impl Default for DocScanner {
    fn default() -> Self {
        Self::new()
    }
}

#[wasm_bindgen]
impl DocScanner {
    #[wasm_bindgen(constructor)]
    pub fn new() -> DocScanner {
        let opts = TokenizerOpts {
            exact_errors: false,
            discard_bom: false,
            ..Default::default()
        };
        let sink = Rc::new(ScanSink::default());
        DocScanner {
            tokenizer: shared_tokenizer(SharedSink::external(sink.clone()), opts),
            sink,
            input: BufferQueue::default(),
            pending: Some(String::new()),
            next_sniff: 0,
            strip_bom: true,
            doctype: DoctypeScanner::default(),
            serif: SerifScanner::default(),
        }
    }

    /// Adds the next part of the page as UTF-8. A part must not split a character.
    pub fn push(&mut self, chunk: &[u8]) {
        // Settle XHTML sniffing, BOM stripping, and leading DOCTYPE on a small prefix first so a
        // large initial chunk avoids full-buffer `pending` copying.
        let mut offset = 0;
        let mut step = INITIAL_SNIFF_STEP_BYTES;
        while offset < chunk.len() {
            if self.pending.is_none() && self.doctype.is_done() && !self.strip_bom {
                let rest = &chunk[offset..];
                self.serif.push(rest);
                let text = crate::simd_from_utf8_lossy(rest);
                self.feed_str(&text);
                return;
            }
            let raw_end = (offset + step).min(chunk.len());
            let mut end = raw_end;
            if raw_end < chunk.len() {
                let mut back = 0;
                while back < MAX_UTF8_CONT_BACKUP_BYTES
                    && end > offset
                    && (chunk[end] & UTF8_CONT_MASK) == UTF8_CONT_TAG
                {
                    end -= 1;
                    back += 1;
                }
                let boundary_is_not_continuation =
                    end > offset && (chunk[end] & UTF8_CONT_MASK) != UTF8_CONT_TAG;
                if !boundary_is_not_continuation {
                    end = raw_end;
                }
            }
            let piece = &chunk[offset..end];
            let text = crate::simd_from_utf8_lossy(piece);
            self.push_str(&text);
            offset = end;
            step = step.saturating_mul(2);
        }
    }

    /// The scan of everything pushed, as JSON.
    pub fn finish(self) -> String {
        write_scan_json(&self.finish_scan())
    }

    /// The scan of everything pushed: JSON with inline script bodies blanked, plus those bodies
    /// by script index, so large inline scripts never round-trip through JSON.
    #[wasm_bindgen(js_name = "finishParts")]
    pub fn finish_parts(self) -> js_sys::Array {
        let (meta_json, bodies) = self.finish_parts_raw();
        let js_bodies = js_sys::Array::new_with_length(bodies.len() as u32);
        for (i, body) in bodies.into_iter().enumerate() {
            if !body.is_empty() {
                js_bodies.set(i as u32, JsValue::from_str(&body));
            }
        }
        let out = js_sys::Array::new_with_length(2);
        out.set(0, JsValue::from_str(&meta_json));
        out.set(1, js_bodies.into());
        out
    }
}

#[inline(never)]
fn end_tokenizer(tokenizer: &SharedTokenizer) {
    tokenizer.end();
}

#[inline(never)]
fn finish_doctype(doctype: DoctypeScanner) -> Option<SourceDoctype> {
    doctype.finish()
}

#[inline(never)]
fn finish_source(
    source: SourceScanState,
    serif: bool,
    doctype: Option<SourceDoctype>,
) -> SourceScan {
    source.finish(serif, doctype)
}

impl DocScanner {
    #[inline]
    fn feed_str(&mut self, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        self.input.push_back(StrTendril::from_slice(chunk));
        let _ = self.tokenizer.feed(&self.input);
    }

    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn push_str(&mut self, chunk: &str) {
        self.doctype.push(chunk);
        self.serif.push(chunk.as_bytes());
        let chunk = if self.strip_bom && !chunk.is_empty() {
            self.strip_bom = false;
            chunk.strip_prefix('\u{feff}').unwrap_or(chunk)
        } else {
            chunk
        };
        let Some(pending) = &mut self.pending else {
            self.feed_str(chunk);
            return;
        };
        pending.push_str(chunk);
        if pending.len() < self.next_sniff {
            return;
        }
        match wave_dom::is_xhtml_document_prefix(pending) {
            Some(is_xhtml) => self.start(is_xhtml),
            None => self.next_sniff = pending.len() * 2,
        }
    }

    fn start(&mut self, is_xhtml: bool) {
        let pending = self.pending.take().unwrap_or_default();
        self.sink.state.borrow_mut().is_xhtml = is_xhtml;
        self.feed_str(&pending);
    }

    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn finish_scan(mut self) -> ScanResult {
        if let Some(pending) = &self.pending {
            let is_xhtml = wave_dom::is_xhtml_document(pending);
            self.start(is_xhtml);
        }
        let DocScanner {
            tokenizer,
            sink,
            mut serif,
            doctype,
            ..
        } = self;
        end_tokenizer(&tokenizer);
        let serif = serif.finish();
        let doctype = finish_doctype(doctype);
        drop(tokenizer);
        let Ok(sink) = Rc::try_unwrap(sink) else {
            unreachable!("tokenizer still holds the scan sink");
        };
        let s = sink.state.into_inner();
        let source = finish_source(s.source, serif, doctype);
        ScanResult {
            title: s.title.unwrap_or_default(),
            base_href: s.base_href,
            meta_csp: s.meta_csp,
            import_maps: s.import_maps,
            scripts: s.scripts,
            iframes: s.iframes,
            module_preloads: s.module_preloads,
            source,
        }
    }

    /// The scan's JSON with every script body blanked, plus those bodies in script order.
    pub(crate) fn finish_parts_raw(self) -> (String, Vec<String>) {
        let mut result = self.finish_scan();
        let mut bodies = Vec::with_capacity(result.scripts.len());
        for script in &mut result.scripts {
            bodies.push(std::mem::take(&mut script.body));
        }
        (write_scan_json(&result), bodies)
    }
}
