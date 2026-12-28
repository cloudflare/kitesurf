// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Same-origin iframe hosting: frame registry, detached content documents, frame tree and
//! frame-scoped evaluation.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use encoding_rs::{Encoding, UTF_16BE, UTF_16LE, UTF_8, WINDOWS_1252, X_USER_DEFINED};
use url::Url;

use markup5ever::LocalName;
use wave_dom::element::NamespaceId;
use wave_dom::parse::parse_with_options;
use wave_dom::{Document, NodeId, NodeKind, ParseMode, ParseOptions};
use wind::heap::{ObjHeader, ObjectKind, SlabClass};
use wind::value::Value;
use wind::vm::{GlobalBinding, Vm, set_property};

use crate::state::{StateGuard, WaveWindHost};
use crate::traits::{WaveDocument, WaveElement, WaveNode, WavePage};

use super::dispatch::{opt_bool, opt_str, require_str};
use super::json::{CdpError, CdpResult, Json, json_obj};
use super::runtime::{cdp_runtime_call_function_on, cdp_runtime_evaluate};

const EMPTY_DOC_QUIRKS: &str = "<html><head></head><body></body></html>";
const EMPTY_DOC_STANDARDS: &str = "<!doctype html><html><head></head><body></body></html>";

#[derive(Clone, Debug)]
pub(crate) struct FrameRecord {
    pub(crate) frame_id: String,
    pub(crate) owner_node_raw: u32,
    pub(crate) url: String,
    #[allow(dead_code)]
    pub(crate) html: String,
    pub(crate) cross_origin: bool,
    pub(crate) content_doc_root: Option<NodeId>,
    pub(crate) character_set: String,
    pub(crate) quirks_mode: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct AttachedFrameEvent {
    pub(crate) frame_id: String,
    pub(crate) parent_frame_id: String,
    pub(crate) owner_node_raw: u32,
    pub(crate) url: String,
    pub(crate) name: String,
    pub(crate) id: String,
    pub(crate) loading: Option<String>,
    pub(crate) sandbox: Option<String>,
    pub(crate) srcdoc: Option<String>,
    pub(crate) document_url: String,
    pub(crate) from_document: bool,
}

#[derive(Clone, Debug)]
pub(crate) enum FrameLifecycleEvent {
    Attached(Box<AttachedFrameEvent>),
    Detached { frame_id: String },
}

impl FrameLifecycleEvent {
    pub(super) fn to_json(&self) -> Json {
        match self {
            Self::Attached(event) => {
                let mut fields = vec![
                    ("kind", Json::String("attached".to_owned())),
                    ("frameId", Json::String(event.frame_id.clone())),
                    ("parentFrameId", Json::String(event.parent_frame_id.clone())),
                    (
                        "ownerBackendNodeId",
                        Json::Number(f64::from(event.owner_node_raw)),
                    ),
                    ("url", Json::String(event.url.clone())),
                    ("name", Json::String(event.name.clone())),
                    ("id", Json::String(event.id.clone())),
                    ("documentUrl", Json::String(event.document_url.clone())),
                    ("fromDocument", Json::Bool(event.from_document)),
                ];
                if let Some(loading) = &event.loading {
                    fields.push(("loading", Json::String(loading.clone())));
                }
                let sandbox_json = event
                    .sandbox
                    .as_ref()
                    .map_or(Json::Null, |value| Json::String(value.clone()));
                fields.push(("sandbox", sandbox_json));
                if let Some(srcdoc) = &event.srcdoc {
                    fields.push(("srcdoc", Json::String(srcdoc.clone())));
                }
                json_obj(fields)
            }
            Self::Detached { frame_id } => json_obj(vec![
                ("kind", Json::String("detached".to_owned())),
                ("frameId", Json::String(frame_id.clone())),
            ]),
        }
    }
}

#[derive(Default)]
struct FrameRegistry {
    main_url: String,
    frames: Vec<FrameRecord>,
    next_frame_id: u32,
}

thread_local! {
    static FRAME_REGISTRY: RefCell<FrameRegistry> = RefCell::new(FrameRegistry::default());
    static FRAME_EVENTS: RefCell<Vec<FrameLifecycleEvent>> = const { RefCell::new(Vec::new()) };
    static FRAME_SRC_URLS: RefCell<HashMap<u32, String>> = RefCell::new(HashMap::new());
}

fn sync_main_url(url: &str) {
    FRAME_REGISTRY.with(|cell| {
        let mut reg = cell.borrow_mut();
        if reg.main_url != url {
            reg.main_url = url.to_owned();
            reg.frames.clear();
            FRAME_SRC_URLS.with(|urls| urls.borrow_mut().clear());
        }
    });
}

fn frame_is_live(page: &WavePage, record: &FrameRecord) -> bool {
    let Some(owner) = NodeId::from_raw(record.owner_node_raw) else {
        return false;
    };
    if page.doc.links(owner).is_none() {
        return false;
    }
    if page.local_name(owner).map(|name| name.as_ref()) != Some("iframe") {
        return false;
    }
    if let Some(doc) = record.content_doc_root
        && page.doc.links(doc).is_none()
    {
        return false;
    }
    true
}

pub(crate) fn register_frame(record: FrameRecord) {
    let _ = note_src_url(record.owner_node_raw, &record.url);
    FRAME_REGISTRY.with(|cell| {
        let mut reg = cell.borrow_mut();
        reg.frames.retain(|existing| {
            existing.frame_id != record.frame_id && existing.owner_node_raw != record.owner_node_raw
        });
        reg.frames.push(record);
    });
}

fn is_html_iframe(page: &WavePage, node: NodeId) -> bool {
    page.local_name(node).map(|name| name.as_ref()) == Some("iframe")
        && page.namespace(node).is_some_and(|ns| ns.is_html())
}

fn attr_string(page: &WavePage, node: NodeId, name: &str) -> Option<String> {
    page.get_attribute(node, &LocalName::from(name))
        .map(|(_, value)| value.to_owned())
}

fn iframe_resolved_url(page: &WavePage, base_url: &Url, node: NodeId) -> String {
    if page.has_attribute(node, &LocalName::from("srcdoc")) {
        return "about:srcdoc".to_owned();
    }
    let Some((_, src)) = page.get_attribute(node, &LocalName::from("src")) else {
        return "about:blank".to_owned();
    };
    if src.is_empty() {
        return "about:blank".to_owned();
    }
    base_url
        .join(src)
        .map(|url| url.to_string())
        .unwrap_or_else(|_| src.to_owned())
}

fn push_children(page: &WavePage, node: NodeId, stack: &mut Vec<NodeId>) {
    if let Some(shadow) = page.doc.attached_shadow_root_id(node) {
        stack.push(shadow);
    }
    for child in page.child_nodes(node).into_iter().rev() {
        stack.push(child);
    }
}

fn collect_iframes(page: &WavePage, root: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(current) = stack.pop() {
        if is_html_iframe(page, current) {
            out.push(current);
            continue;
        }
        push_children(page, current, &mut stack);
    }
    out
}

fn emit_frame_attached(
    page: &WavePage,
    node: NodeId,
    base_url: &Url,
    frame_id: String,
    url: String,
) {
    let raw = node.raw();
    let name = attr_string(page, node, "name").unwrap_or_default();
    let id = attr_string(page, node, "id").unwrap_or_default();
    let loading = attr_string(page, node, "loading");
    let sandbox = attr_string(page, node, "sandbox");
    let srcdoc = attr_string(page, node, "srcdoc");
    let from_document =
        page.is_initial_iframe(raw) && page.doc.containing_shadow_root_id(node).is_none();
    let event = FrameLifecycleEvent::Attached(Box::new(AttachedFrameEvent {
        frame_id,
        parent_frame_id: "main".to_owned(),
        owner_node_raw: raw,
        url,
        name,
        id,
        loading,
        sandbox,
        srcdoc,
        document_url: base_url.to_string(),
        from_document,
    }));
    FRAME_EVENTS.with(|cell| cell.borrow_mut().push(event));
}

fn note_src_url(raw: u32, url: &str) -> bool {
    FRAME_SRC_URLS.with(|cell| {
        let mut urls = cell.borrow_mut();
        let previous = urls.insert(raw, url.to_owned());
        previous.is_some_and(|previous| previous != url)
    })
}

fn register_attached_iframe(page: &WavePage, node: NodeId, base_url: &Url) {
    let raw = node.raw();
    let url = iframe_resolved_url(page, base_url, node);
    let frame_id = FRAME_REGISTRY.with(|cell| {
        let mut reg = cell.borrow_mut();
        if let Some(record) = reg
            .frames
            .iter_mut()
            .find(|record| record.owner_node_raw == raw)
        {
            if !note_src_url(raw, &url) {
                return None;
            }
            record.url = url.clone();
            record.cross_origin = false;
            record.content_doc_root = None;
            return Some(record.frame_id.clone());
        }
        let _ = note_src_url(raw, &url);
        reg.next_frame_id += 1;
        let frame_id = format!("iframe:{raw}:{}", reg.next_frame_id);
        reg.frames.push(FrameRecord {
            frame_id: frame_id.clone(),
            owner_node_raw: raw,
            url: url.clone(),
            html: String::new(),
            cross_origin: false,
            content_doc_root: None,
            character_set: "UTF-8".to_owned(),
            quirks_mode: false,
        });
        Some(frame_id)
    });
    let Some(frame_id) = frame_id else {
        return;
    };
    emit_frame_attached(page, node, base_url, frame_id, url);
}

fn detach_iframe_record(owner_raw: u32) {
    FRAME_SRC_URLS.with(|cell| {
        cell.borrow_mut().remove(&owner_raw);
    });
    let frame_id = FRAME_REGISTRY.with(|cell| {
        let mut reg = cell.borrow_mut();
        let frame_id = reg
            .frames
            .iter()
            .find(|record| record.owner_node_raw == owner_raw)
            .map(|record| record.frame_id.clone());
        reg.frames
            .retain(|record| record.owner_node_raw != owner_raw);
        frame_id
    });
    let Some(frame_id) = frame_id else {
        return;
    };
    let event = FrameLifecycleEvent::Detached { frame_id };
    FRAME_EVENTS.with(|cell| cell.borrow_mut().push(event));
}

pub(crate) fn on_iframe_inserted(page: &WavePage, node: NodeId, base_url: &Url) {
    if page.node_type(node) != 1 || !page.doc.is_in_document(node) {
        return;
    }
    for iframe in collect_iframes(page, node) {
        register_attached_iframe(page, iframe, base_url);
    }
}

pub(crate) fn on_iframe_removed(page: &WavePage, node: NodeId) {
    if page.node_type(node) != 1 {
        return;
    }
    for iframe in collect_iframes(page, node) {
        detach_iframe_record(iframe.raw());
    }
}

pub(crate) fn drain_frame_events() -> Vec<FrameLifecycleEvent> {
    FRAME_EVENTS.with(|cell| std::mem::take(&mut *cell.borrow_mut()))
}

fn find_frame(page: &WavePage, predicate: impl Fn(&FrameRecord) -> bool) -> Option<FrameRecord> {
    FRAME_REGISTRY.with(|cell| {
        let mut reg = cell.borrow_mut();
        reg.frames.retain(|record| frame_is_live(page, record));
        reg.frames.iter().find(|record| predicate(record)).cloned()
    })
}

pub(crate) fn lookup_owner_in(page: &WavePage, owner_raw: u32) -> Option<FrameRecord> {
    find_frame(page, |record| record.owner_node_raw == owner_raw)
}

pub(crate) fn lookup_owner_dom(owner_raw: u32) -> Option<FrameRecord> {
    crate::state::with_state(|state| {
        sync_main_url(state.url.as_str());
        lookup_owner_in(&state.page, owner_raw)
    })
}

fn resolve_frame_doc(engine: &crate::WaveWindEngine, frame_id: &str) -> Result<NodeId, CdpError> {
    let state = engine.state.borrow();
    sync_main_url(state.url.as_str());
    let record = find_frame(&state.page, |record| record.frame_id == frame_id)
        .ok_or_else(|| CdpError::new(-32000, "Execution context was destroyed."))?;
    if record.cross_origin {
        return Err(CdpError::new(-32000, "Execution context was destroyed."));
    }
    record
        .content_doc_root
        .filter(|node| state.page.doc.links(*node).is_some())
        .ok_or_else(|| CdpError::new(-32000, "Execution context was destroyed."))
}

/// Parses a detached document and returns `(root, character_set, quirks_mode)`.
pub(crate) fn parse_html_into_detached_doc_meta(
    page: &mut WavePage,
    html: &str,
    base_url: &str,
    content_type: Option<&str>,
) -> (NodeId, String, bool) {
    let url = url::Url::parse(base_url)
        .unwrap_or_else(|_| url::Url::parse("about:blank").expect("valid about:blank"));
    let viewport = page.doc.viewport();
    let options = ParseOptions {
        mode: ParseMode::Html,
        scripting_enabled: false,
    };
    let parsed = parse_with_options(html, url, viewport, options);
    let quirks = parsed.is_quirks_mode();
    let doc_node = page.doc.create_node(NodeKind::Document);
    copy_html_document(&mut page.doc, &parsed, doc_node);
    page.mark_mutated();
    let character_set = detect_character_set(page, doc_node, content_type);
    (doc_node, character_set, quirks)
}

/// Replaces all children of an existing detached document and returns its quirks flag.
pub(crate) fn reparse_detached_doc(
    page: &mut WavePage,
    doc_node: NodeId,
    html: &str,
    base_url: &str,
) -> bool {
    let url = url::Url::parse(base_url)
        .unwrap_or_else(|_| url::Url::parse("about:blank").expect("valid about:blank"));
    let viewport = page.doc.viewport();
    let options = ParseOptions {
        mode: ParseMode::Html,
        scripting_enabled: false,
    };
    let parsed = parse_with_options(html, url, viewport, options);
    let quirks = parsed.is_quirks_mode();
    let existing = page.child_nodes(doc_node);
    for child in existing {
        page.remove_child(doc_node, child);
    }
    copy_html_document(&mut page.doc, &parsed, doc_node);
    page.mark_mutated();
    quirks
}

/// Extracts a `charset=...` label from a Content-Type header or meta content value.
fn extract_charset_label(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let pos = lower.find("charset")?;
    let rest = text[pos + "charset".len()..].trim_start();
    let rest = rest.strip_prefix('=')?.trim_start();
    let quote = match rest.as_bytes().first() {
        Some(b'"') => Some('"'),
        Some(b'\'') => Some('\''),
        _ => None,
    };
    let body = if quote.is_some() { &rest[1..] } else { rest };
    let end = body
        .find(|c: char| match quote {
            Some(q) => c == q,
            None => c == ';' || c == '>' || c.is_ascii_whitespace(),
        })
        .unwrap_or(body.len());
    let label = body[..end].trim();
    if label.is_empty() {
        None
    } else {
        Some(label.to_owned())
    }
}

/// Resolves a `<meta>` encoding label; UTF-16 maps to UTF-8 and x-user-defined to windows-1252.
fn meta_label_encoding(label: &str) -> Option<&'static Encoding> {
    let enc = Encoding::for_label(label.trim().as_bytes())?;
    if enc == UTF_16LE || enc == UTF_16BE {
        return Some(UTF_8);
    }
    if enc == X_USER_DEFINED {
        return Some(WINDOWS_1252);
    }
    Some(enc)
}

fn charset_from_content_type(content_type: &str) -> Option<String> {
    let label = extract_charset_label(content_type)?;
    let enc = Encoding::for_label(label.trim().as_bytes())?;
    Some(enc.name().to_owned())
}

fn meta_charset_in_doc(page: &WavePage, doc_root: NodeId) -> Option<String> {
    let nodes = page.get_elements_by_tag_name(doc_root, "meta");
    for node in nodes.into_iter().take(64) {
        if let Some((_, value)) = page.get_attribute(node, &LocalName::from("charset"))
            && let Some(enc) = meta_label_encoding(value)
        {
            return Some(enc.name().to_owned());
        }
        let is_content_type = page
            .get_attribute(node, &LocalName::from("http-equiv"))
            .is_some_and(|(_, value)| value.trim().eq_ignore_ascii_case("content-type"));
        if is_content_type
            && let Some((_, content)) = page.get_attribute(node, &LocalName::from("content"))
            && let Some(label) = extract_charset_label(content)
            && let Some(enc) = meta_label_encoding(&label)
        {
            return Some(enc.name().to_owned());
        }
    }
    None
}

fn detect_character_set(page: &WavePage, doc_root: NodeId, content_type: Option<&str>) -> String {
    if let Some(content_type) = content_type
        && let Some(encoding) = charset_from_content_type(content_type)
    {
        return encoding;
    }
    meta_charset_in_doc(page, doc_root).unwrap_or_else(|| "UTF-8".to_owned())
}

/// Returns the preloaded response Content-Type for `url`, if any.
pub(crate) fn preloaded_content_type(url: &str) -> Option<String> {
    crate::state::with_state(|state| {
        state
            .preloaded_resources
            .get(url)
            .map(|response| response.content_type.clone())
            .filter(|value| !value.is_empty())
    })
}

/// Looks up the character set and quirks flag stored for a detached frame document.
pub(crate) fn doc_metadata(doc_node: NodeId) -> Option<(String, bool)> {
    crate::state::with_state(|state| {
        sync_main_url(state.url.as_str());
        FRAME_REGISTRY.with(|cell| {
            let reg = cell.borrow();
            reg.frames
                .iter()
                .find(|record| record.content_doc_root == Some(doc_node))
                .map(|record| (record.character_set.clone(), record.quirks_mode))
        })
    })
}

/// Updates the quirks flag stored for a detached frame document.
pub(crate) fn set_doc_quirks(doc_node: NodeId, quirks: bool) {
    FRAME_REGISTRY.with(|cell| {
        let mut reg = cell.borrow_mut();
        for record in reg.frames.iter_mut() {
            if record.content_doc_root == Some(doc_node) {
                record.quirks_mode = quirks;
            }
        }
    });
}

fn copy_html_document(dst: &mut Document, src: &Document, doc_node: NodeId) {
    for child in src.children(src.root()) {
        if let Some(copied) = copy_html_node(dst, src, child) {
            dst.append_child(doc_node, copied);
        }
    }
}

fn copy_html_node(dst: &mut Document, src: &Document, node: NodeId) -> Option<NodeId> {
    let links = src.links(node)?;
    match links.kind {
        NodeKind::Element => copy_html_element(dst, src, node),
        NodeKind::Text => Some(dst.create_text(src.text(node).unwrap_or(""))),
        NodeKind::Comment => Some(dst.create_comment(src.text(node).unwrap_or(""))),
        NodeKind::DocumentType => {
            let info = src.doctype_info(node)?;
            Some(dst.create_document_type(&info.name, &info.public_id, &info.system_id))
        }
        NodeKind::ProcessingInstruction => {
            let info = src.pi_info(node)?;
            Some(dst.create_processing_instruction(&info.target, &info.data))
        }
        _ => None,
    }
}

fn copy_html_element(dst: &mut Document, src: &Document, node: NodeId) -> Option<NodeId> {
    let element = src.element(node)?;
    let created = dst.create_element(
        element.local_name.clone(),
        element.ns,
        element.prefix().cloned(),
    );
    if element.ns == NamespaceId::Custom
        && let Some(ns) = element.custom_namespace()
    {
        dst.set_element_custom_namespace(created, ns.clone());
    }
    copy_html_attrs(dst, src, node, created);
    for child in src.children(node) {
        if let Some(copied) = copy_html_node(dst, src, child) {
            dst.append_child(created, copied);
        }
    }
    Some(created)
}

fn copy_html_attrs(dst: &mut Document, src: &Document, src_node: NodeId, dst_node: NodeId) {
    let Some(element) = src.element(src_node) else {
        return;
    };
    let pool = src.attr_pool();
    let strings = src.strings();
    for (index, entry) in element.attrs(pool).iter().enumerate() {
        let slot = element.attr_start + index as u32;
        let prefix = pool.prefix(slot).cloned();
        let custom = pool.custom_attr_ns(slot).cloned();
        let value = strings.get(entry.value);
        if entry.ns == NamespaceId::Custom {
            dst.set_attr_with_custom_ns_public(
                dst_node,
                entry.local.clone(),
                entry.ns,
                prefix,
                custom.as_ref(),
                value,
            );
        } else {
            dst.set_attr(dst_node, entry.local.clone(), entry.ns, prefix, value);
        }
    }
}

fn ok_bool(value: bool) -> CdpResult {
    Ok(json_obj(vec![("ok", Json::Bool(value))]))
}

fn resolved_iframe_url(page: &WavePage, main_url: &str, node: NodeId) -> String {
    if page.has_attribute(node, &LocalName::from("srcdoc")) {
        return "about:srcdoc".to_owned();
    }
    let Some((_, src)) = page.get_attribute(node, &LocalName::from("src")) else {
        return "about:blank".to_owned();
    };
    if src.is_empty() {
        return "about:blank".to_owned();
    }
    url::Url::parse(main_url)
        .and_then(|base| base.join(src))
        .map(|url| url.to_string())
        .unwrap_or_else(|_| src.to_owned())
}

fn frame_tree_child(page: &WavePage, main_url: &str, node: NodeId) -> Json {
    let raw = node.raw();
    let record = lookup_owner_in(page, raw);
    let frame_id = match &record {
        Some(record) => record.frame_id.clone(),
        None => format!("iframe:{raw}"),
    };
    let url = match &record {
        Some(record) if !record.url.is_empty() => record.url.clone(),
        _ => resolved_iframe_url(page, main_url, node),
    };
    let name = page
        .get_attribute(node, &LocalName::from("name"))
        .map(|(_, value)| value.to_owned())
        .unwrap_or_default();
    let mut fields = vec![
        ("id", Json::String(frame_id)),
        ("parentId", Json::String("main".to_owned())),
        ("url", Json::String(url)),
        ("mimeType", Json::String("text/html".to_owned())),
    ];
    if !name.is_empty() {
        fields.push(("name", Json::String(name)));
    }
    json_obj(fields)
}

fn is_in_shadow_root(page: &WavePage, node: NodeId) -> bool {
    page.doc.containing_shadow_root_id(node).is_some()
}

pub(super) fn cdp_page_get_frame_tree(
    engine: &mut crate::WaveWindEngine,
    _params: &Json,
) -> CdpResult {
    let state = engine.state.borrow();
    sync_main_url(state.url.as_str());
    let main_url = state.url.to_string();
    let page = &state.page;
    let main_frame = json_obj(vec![
        ("id", Json::String("main".to_owned())),
        ("url", Json::String(main_url.clone())),
        ("mimeType", Json::String("text/html".to_owned())),
    ]);
    let root = page.document_root();
    let base_url = page.doc.base_url().clone();
    let children: Vec<Json> = collect_iframes(page, root)
        .into_iter()
        .map(|node| {
            if is_in_shadow_root(page, node) {
                register_attached_iframe(page, node, &base_url);
            }
            frame_tree_child(page, &main_url, node)
        })
        .collect();
    let mut tree_fields = vec![("frame", main_frame)];
    if !children.is_empty() {
        tree_fields.push(("childFrames", Json::Array(children)));
    }
    Ok(json_obj(vec![("frameTree", json_obj(tree_fields))]))
}

pub(super) fn cdp_install_iframe_content(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let frame_id = require_str(params, "frameId")?.to_owned();
    let Some(owner_raw) = params.get("ownerBackendNodeId").and_then(Json::as_u32) else {
        return ok_bool(false);
    };
    let html = opt_str(params, "html").unwrap_or("").to_owned();
    let raw_url = opt_str(params, "url").unwrap_or("about:blank").to_owned();
    let cross_origin = opt_bool(params, "crossOrigin").unwrap_or(false);
    let failed = opt_bool(params, "failed").unwrap_or(false);
    let mut state = engine.state.borrow_mut();
    sync_main_url(state.url.as_str());
    let fallback_base = state.url.to_string();
    let base_url = opt_str(params, "baseUrl")
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if raw_url.is_empty() || raw_url == "about:blank" {
                fallback_base
            } else {
                raw_url.clone()
            }
        });
    let Some(owner) = NodeId::from_raw(owner_raw) else {
        return ok_bool(false);
    };
    if state.page.doc.links(owner).is_none() {
        return ok_bool(false);
    }
    if state.page.local_name(owner).map(|name| name.as_ref()) != Some("iframe") {
        return ok_bool(true);
    }
    let content_type = iframe_content_type(params, &raw_url, &base_url, &state);
    let (content_doc_root, character_set, quirks_mode) = if cross_origin {
        (None, "UTF-8".to_owned(), false)
    } else {
        let source = if !failed && !html.is_empty() {
            html.as_str()
        } else if raw_url.is_empty() || raw_url == "about:blank" {
            EMPTY_DOC_QUIRKS
        } else {
            EMPTY_DOC_STANDARDS
        };
        let (doc_node, charset, quirks) = parse_html_into_detached_doc_meta(
            &mut state.page,
            source,
            &base_url,
            content_type.as_deref(),
        );
        (Some(doc_node), charset, quirks)
    };
    let url = if raw_url.is_empty() {
        "about:blank".to_owned()
    } else {
        raw_url
    };
    register_frame(FrameRecord {
        frame_id,
        owner_node_raw: owner_raw,
        url,
        html,
        cross_origin,
        content_doc_root,
        character_set,
        quirks_mode,
    });
    ok_bool(true)
}

fn iframe_content_type(
    params: &Json,
    raw_url: &str,
    base_url: &str,
    state: &crate::state::WaveWindState,
) -> Option<String> {
    if let Some(value) = opt_str(params, "contentType").filter(|s| !s.is_empty()) {
        return Some(value.to_owned());
    }
    if let Some(value) = opt_str(params, "mimeType")
        && extract_charset_label(value).is_some()
    {
        return Some(value.to_owned());
    }
    if raw_url.is_empty() || raw_url == "about:blank" || raw_url == "about:srcdoc" {
        return None;
    }
    let mut urls = vec![raw_url];
    if base_url != raw_url {
        urls.push(base_url);
    }
    for url in urls {
        if let Some(response) = state.preloaded_resources.get(url)
            && !response.content_type.is_empty()
        {
            return Some(response.content_type.clone());
        }
    }
    None
}

fn frame_values(
    engine: &mut crate::WaveWindEngine,
    doc_node: NodeId,
) -> Result<(Value, Value), CdpError> {
    let state = Rc::clone(&engine.state);
    let mut host = WaveWindHost::new(Rc::clone(&state));
    let _guard = StateGuard::enter(&state);
    let vm = &mut engine.realm.vm;
    let doc_val = state.borrow_mut().wrap_node(vm, doc_node);
    let win_val = vm.with_rooted([doc_val], |vm| make_frame_window(vm, &mut host, doc_val));
    Ok((doc_val, win_val))
}

fn make_frame_window(vm: &mut Vm, host: &mut WaveWindHost, doc_val: Value) -> Value {
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = vm.intrinsics.object_proto;
    let id = vm.heap.alloc_object(SlabClass::Class0, header);
    let window = Value::from_object(id);
    vm.with_rooted([window], |vm| {
        for (name, value) in [("document", doc_val), ("window", window), ("self", window)] {
            let atom = vm.intern(name);
            let _ = set_property(vm, host, window, atom, value, false);
        }
    });
    window
}

fn save_page_globals(
    engine: &mut crate::WaveWindEngine,
) -> (Option<GlobalBinding>, Option<GlobalBinding>) {
    let vm = &mut engine.realm.vm;
    let doc_atom = vm.intern("document");
    let doc_binding = vm.global_binding(doc_atom);
    let win_atom = vm.intern("window");
    let win_binding = vm.global_binding(win_atom);
    (doc_binding, win_binding)
}

fn restore_page_globals(
    engine: &mut crate::WaveWindEngine,
    saved: (Option<GlobalBinding>, Option<GlobalBinding>),
) {
    let vm = &mut engine.realm.vm;
    for (name, binding) in [("document", saved.0), ("window", saved.1)] {
        let atom = vm.intern(name);
        match binding {
            Some(binding) => vm.declare_global(atom, binding.value, binding.defined),
            None => vm.remove_binding(atom),
        }
    }
}

pub(super) fn cdp_evaluate_in_frame(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let frame_id = require_str(params, "frameId")?.to_owned();
    let expression = require_str(params, "expression")?;
    let return_by_value = opt_bool(params, "returnByValue").unwrap_or(false);
    let await_promise = opt_bool(params, "awaitPromise").unwrap_or(false);
    let doc_node = resolve_frame_doc(engine, &frame_id)?;
    let (doc_val, win_val) = frame_values(engine, doc_node)?;
    let saved = save_page_globals(engine);
    let vm = &mut engine.realm.vm;
    let doc_atom = vm.intern("document");
    let win_atom = vm.intern("window");
    vm.declare_global(doc_atom, doc_val, true);
    vm.declare_global(win_atom, win_val, true);
    let inner = json_obj(vec![
        ("expression", Json::String(expression.to_owned())),
        ("returnByValue", Json::Bool(return_by_value)),
        ("awaitPromise", Json::Bool(await_promise)),
    ]);
    let result = cdp_runtime_evaluate(engine, &inner);
    restore_page_globals(engine, saved);
    result
}

pub(super) fn cdp_call_function_on_in_frame(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let frame_id = require_str(params, "frameId")?.to_owned();
    let doc_node = resolve_frame_doc(engine, &frame_id)?;
    let (doc_val, win_val) = frame_values(engine, doc_node)?;
    let saved = save_page_globals(engine);
    let vm = &mut engine.realm.vm;
    let doc_atom = vm.intern("document");
    let win_atom = vm.intern("window");
    vm.declare_global(doc_atom, doc_val, true);
    vm.declare_global(win_atom, win_val, true);
    let result = cdp_runtime_call_function_on(engine, params);
    restore_page_globals(engine, saved);
    result
}

#[cfg(test)]
mod tests {
    use super::super::dispatch_cdp;
    use super::super::json::{Json, json_quote, parse_json};
    use crate::WaveWindEngine;

    fn call(engine: &mut WaveWindEngine, method: &str, params: &str) -> Json {
        let response = dispatch_cdp(engine, method, params);
        parse_json(&response).expect("valid response JSON")
    }

    fn result_of(response: &Json) -> &Json {
        response.get("result").expect("result envelope")
    }

    fn value_str(response: &Json) -> &str {
        result_of(response)
            .get("result")
            .and_then(|remote| remote.get("value"))
            .and_then(Json::as_str)
            .unwrap_or("")
    }

    fn eval(engine: &mut WaveWindEngine, expression: &str) -> String {
        let params = format!(
            r#"{{"expression":{},"returnByValue":true}}"#,
            json_quote(expression)
        );
        let response = call(engine, "Runtime.evaluate", &params);
        value_str(&response).to_owned()
    }

    fn load(engine: &mut WaveWindEngine, html: &str) {
        let params = format!(r#"{{"html":{}}}"#, json_quote(html));
        let response = call(engine, "Page.setDocumentContent", &params);
        assert!(response.get("error").is_none());
    }

    fn iframe_node_id(engine: &mut WaveWindEngine, selector: &str) -> u32 {
        let params = format!(r#"{{"selector":"{selector}"}}"#);
        let response = call(engine, "DOM.querySelector", &params);
        result_of(&response)
            .get("nodeId")
            .and_then(Json::as_u32)
            .unwrap_or(0)
    }

    fn child_frames(engine: &mut WaveWindEngine) -> Vec<Json> {
        let tree = call(engine, "Page.getFrameTree", "{}");
        match result_of(&tree)
            .get("frameTree")
            .and_then(|tree| tree.get("childFrames"))
        {
            Some(Json::Array(items)) => items.clone(),
            _ => Vec::new(),
        }
    }

    #[test]
    fn install_iframe_content_hosts_document_and_evaluates_in_frame() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        load(
            &mut engine,
            r#"<!doctype html><html><head><title>host</title></head><body><iframe id="f"></iframe></body></html>"#,
        );
        let iframe_id = iframe_node_id(&mut engine, "#f");
        assert!(iframe_id > 0);
        let child = "<!doctype html><html><head><title>sub</title></head><body><p id=\"p\">inside-frame</p></body></html>";
        let install = format!(
            r#"{{"frameId":"frame-1","ownerBackendNodeId":{iframe_id},"html":{},"url":"about:srcdoc","crossOrigin":false,"failed":false}}"#,
            json_quote(child)
        );
        let response = call(&mut engine, "__ks.installIframeContent", &install);
        assert_eq!(
            result_of(&response).get("ok").and_then(Json::as_bool),
            Some(true)
        );

        let frames = child_frames(&mut engine);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].get("id").and_then(Json::as_str), Some("frame-1"));
        assert_eq!(
            frames[0].get("url").and_then(Json::as_str),
            Some("about:srcdoc")
        );
        assert_eq!(
            eval(
                &mut engine,
                "document.getElementById('f').contentDocument.getElementById('p').textContent"
            ),
            "inside-frame"
        );
        assert_eq!(
            eval(
                &mut engine,
                "document.getElementById('f').contentWindow.document.getElementById('p').textContent"
            ),
            "inside-frame"
        );

        let in_frame = call(
            &mut engine,
            "Runtime.evaluate",
            r#"{"expression":"document.getElementById('p').textContent","frameId":"frame-1","returnByValue":true}"#,
        );
        assert_eq!(value_str(&in_frame), "inside-frame");
        let title = call(
            &mut engine,
            "__ks.evaluateInFrame",
            r#"{"expression":"document.title","frameId":"frame-1","returnByValue":true}"#,
        );
        assert_eq!(value_str(&title), "sub");

        let described = call(
            &mut engine,
            "DOM.describeNode",
            &format!(r#"{{"nodeId":{iframe_id},"depth":1}}"#),
        );
        let node = result_of(&described).get("node").expect("node");
        assert_eq!(node.get("frameId").and_then(Json::as_str), Some("frame-1"));
        let doc = node.get("contentDocument").expect("contentDocument");
        assert_eq!(doc.get("nodeType").and_then(Json::as_f64), Some(9.0));
    }

    #[test]
    fn srcdoc_iframe_content_document_parses_lazily() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        load(
            &mut engine,
            r#"<!doctype html><html><head><title>host</title></head><body><iframe id="s" srcdoc="<!doctype html><html><head><title>lazy</title></head><body><p id='q'>lazy-text</p></body></html>"></iframe></body></html>"#,
        );
        assert_eq!(
            eval(
                &mut engine,
                "document.getElementById('s').contentDocument.getElementById('q').textContent"
            ),
            "lazy-text"
        );
        assert_eq!(
            eval(
                &mut engine,
                "document.getElementById('s').contentDocument.title"
            ),
            "lazy"
        );
        let frames = child_frames(&mut engine);
        assert_eq!(frames.len(), 1);
        assert_eq!(
            frames[0].get("url").and_then(Json::as_str),
            Some("about:srcdoc")
        );
        assert!(
            frames[0]
                .get("id")
                .and_then(Json::as_str)
                .unwrap_or("")
                .starts_with("iframe:")
        );
    }

    #[test]
    fn cross_origin_iframe_has_null_content_document() {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        load(
            &mut engine,
            r#"<!doctype html><html><head><title>host</title></head><body><iframe id="x"></iframe></body></html>"#,
        );
        let iframe_id = iframe_node_id(&mut engine, "#x");
        let install = format!(
            r#"{{"frameId":"frame-x","ownerBackendNodeId":{iframe_id},"html":"","url":"https://other.test/","crossOrigin":true,"failed":false}}"#
        );
        let response = call(&mut engine, "__ks.installIframeContent", &install);
        assert_eq!(
            result_of(&response).get("ok").and_then(Json::as_bool),
            Some(true)
        );
        assert_eq!(
            eval(
                &mut engine,
                "String(document.getElementById('x').contentDocument === null)"
            ),
            "true"
        );
    }
}
