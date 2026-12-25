// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Routes resource requests through PageScript's fetch bridge and queues deliveries.

use std::collections::HashMap;
use std::ops::Deref;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use url::Url;
#[cfg(target_arch = "wasm32")]
use wasm_bindgen::prelude::*;
use wave_text::fonts::FontFaceDescriptors;

use crate::resources::fonts::strip_fetched_font_for_session;

const MAX_RESOURCE_EXTENSION_BYTES: usize = 8;

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen]
extern "C" {
    /// Request IDs and resource labels are consumed by PageScript's fetch bridge.
    // FFI: build-wasm rewrites this declaration to a module-private import so page
    // code cannot call or replace the bridge.
    #[wasm_bindgen(js_namespace = ["globalThis", "__ks_state"], js_name = "fetchResource")]
    fn js_fetch_resource(request_id: u32, url: &str, kind: &str, cors_mode: &str);
}

/// Owned byte payload for a resource response.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Bytes(Vec<u8>);

impl Bytes {
    pub fn new() -> Self {
        Self(Vec::new())
    }

    pub fn into_vec(self) -> Vec<u8> {
        self.0
    }
}

impl From<Vec<u8>> for Bytes {
    fn from(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }
}

impl From<&[u8]> for Bytes {
    fn from(bytes: &[u8]) -> Self {
        Self(bytes.to_vec())
    }
}

impl Deref for Bytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl AsRef<[u8]> for Bytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

/// Small header bag carrying the request tags the fetch bridge reads.
#[derive(Clone, Debug, Default)]
pub struct HeaderMap {
    entries: Vec<(String, String)>,
}

impl HeaderMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, name: &str, value: &str) {
        if let Some((_, existing)) = self
            .entries
            .iter_mut()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
        {
            *existing = value.to_string();
            return;
        }
        self.entries.push((name.to_string(), value.to_string()));
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// Resource request handed to a [`NetProvider`].
#[derive(Clone, Debug)]
pub struct Request {
    pub url: Url,
    pub headers: HeaderMap,
    pub content_type: Option<String>,
}

impl Request {
    pub fn get(url: Url) -> Self {
        Self {
            url,
            headers: HeaderMap::new(),
            content_type: None,
        }
    }

    pub fn with_content_type(mut self, content_type: &str) -> Self {
        self.content_type = Some(content_type.to_string());
        self
    }

    pub fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers.insert(name, value);
        self
    }
}

/// Receives the bytes for one resource request.
pub trait NetHandler: Send {
    fn bytes(self: Box<Self>, url: String, bytes: Bytes);

    fn error(self: Box<Self>, url: String, error: String) {
        let _ = error;
        self.bytes(url, Bytes::new());
    }
}

/// Dispatches resource requests to the host fetch bridge.
pub trait NetProvider {
    fn fetch(&self, doc_id: usize, request: Request, handler: Box<dyn NetHandler>);
}

/// One settled resource delivery waiting for the document thread.
#[derive(Clone, Debug)]
pub struct Delivery {
    pub url: String,
    pub bytes: Vec<u8>,
    pub kind: &'static str,
    pub node_id: Option<wave_dom::NodeId>,
    pub font_family: Option<String>,
    pub font_descriptors: Option<FontFaceDescriptors>,
    pub resource_key: u64,
    pub dims: Option<(u32, u32)>,
    pub failed: bool,
}

pub(crate) struct PendingRequest {
    pub(crate) handler: Box<dyn NetHandler>,
    pub(crate) url: String,
    pub(crate) kind: &'static str,
}

pub struct KitesurfNetProvider {
    next_id: Mutex<u32>,
    pending: Mutex<HashMap<u32, PendingRequest>>,
    /// Set when a synchronous data: fetch delivers a non-Image resource
    /// during a resolve pass.
    sync_layout_resource_delivered: AtomicBool,
    /// URLs of synchronous data: images delivered since the last settle pass.
    sync_image_urls: Mutex<Vec<String>>,
    /// Settled deliveries drained by the document on its next handle_messages.
    deliveries: Mutex<Vec<Delivery>>,
}

static LIVE_PROVIDERS: AtomicUsize = AtomicUsize::new(0);

impl Drop for KitesurfNetProvider {
    fn drop(&mut self) {
        if LIVE_PROVIDERS.fetch_sub(1, Ordering::Relaxed) == 1 {
            #[cfg(target_arch = "wasm32")]
            wave_layout::style_extract::clear_interned_calcs();
        }
    }
}

impl Default for KitesurfNetProvider {
    fn default() -> Self {
        LIVE_PROVIDERS.fetch_add(1, Ordering::Relaxed);
        Self {
            next_id: Mutex::new(1),
            pending: Mutex::new(HashMap::new()),
            sync_layout_resource_delivered: AtomicBool::new(false),
            sync_image_urls: Mutex::new(Vec::new()),
            deliveries: Mutex::new(Vec::new()),
        }
    }
}

impl KitesurfNetProvider {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn take_pending(&self, request_id: u32) -> Option<PendingRequest> {
        self.pending.lock().ok()?.remove(&request_id)
    }

    pub fn take_sync_layout_resource_delivered(&self) -> bool {
        self.sync_layout_resource_delivered
            .swap(false, Ordering::Relaxed)
    }

    pub fn take_sync_image_urls(&self) -> Vec<String> {
        self.sync_image_urls
            .lock()
            .map(|mut urls| std::mem::take(&mut *urls))
            .unwrap_or_default()
    }

    pub fn has_pending_sync_image(&self) -> bool {
        self.sync_image_urls
            .lock()
            .is_ok_and(|urls| !urls.is_empty())
    }

    pub fn has_pending_sync_layout_resource(&self) -> bool {
        self.sync_layout_resource_delivered.load(Ordering::Relaxed)
    }

    pub fn pending_request_count(&self) -> usize {
        self.pending.lock().map_or(0, |pending| pending.len())
    }

    /// Drops every queued request and delivery with the document that owns this provider.
    pub(crate) fn clear_pending(&self) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.clear();
        }
        if let Ok(mut deliveries) = self.deliveries.lock() {
            deliveries.clear();
        }
        if let Ok(mut urls) = self.sync_image_urls.lock() {
            urls.clear();
        }
        self.sync_layout_resource_delivered
            .store(false, Ordering::Relaxed);
    }

    pub fn has_pending_critical_resources(&self) -> bool {
        self.pending.lock().is_ok_and(|pending| {
            pending
                .values()
                .any(|request| request.kind == "Stylesheet" || request.kind == "Font")
        })
    }

    pub(crate) fn push_delivery(&self, delivery: Delivery) {
        if let Ok(mut deliveries) = self.deliveries.lock() {
            deliveries.push(delivery);
        }
    }

    pub(crate) fn take_deliveries(&self) -> Vec<Delivery> {
        self.deliveries
            .lock()
            .map(|mut queue| std::mem::take(&mut *queue))
            .unwrap_or_default()
    }

    pub fn fetch(&self, _doc_id: usize, request: Request, handler: Box<dyn NetHandler>) {
        let url = request.url.to_string();
        let kind = infer_resource_kind(&request);

        if url.starts_with("data:") {
            // PageScript must see data: stylesheets so it records the sheet's CORS verdict and
            // fires the link's load event; other data: kinds stay on the in-Rust fast path.
            // Off wasm32 the fetch bridge is an unusable wasm-bindgen import, so native unit
            // tests keep the synchronous decode for stylesheets too.
            let defer_stylesheet_to_pagescript =
                kind == "Stylesheet" && cfg!(target_arch = "wasm32");
            if !defer_stylesheet_to_pagescript {
                match decode_data_url(&url) {
                    Ok(bytes) => {
                        let bytes = font_bytes_for_session(kind, bytes, &url, 0);
                        self.record_sync_data_delivery(&url, kind);
                        handler.bytes(url, Bytes::from(bytes));
                    }
                    Err(_) => settle_unfetchable(handler, url, kind),
                }
                return;
            }
        } else if !(url.starts_with("http://") || url.starts_with("https://")) {
            settle_unfetchable(handler, url, kind);
            return;
        }

        let id = {
            let mut next = self.next_id.lock().expect("net_provider next_id");
            let id = *next;
            *next = next.wrapping_add(1).max(1);
            id
        };
        {
            let mut pending = self.pending.lock().expect("net_provider pending");
            pending.insert(
                id,
                PendingRequest {
                    handler,
                    url: url.clone(),
                    kind,
                },
            );
        }

        let cors_mode = cors_mode_from_content_type(&request);
        #[cfg(target_arch = "wasm32")]
        js_fetch_resource(id, &url, kind, cors_mode);
        #[cfg(not(target_arch = "wasm32"))]
        let _ = cors_mode;
    }

    fn record_sync_data_delivery(&self, url: &str, kind: &str) {
        if kind != "Image" {
            self.sync_layout_resource_delivered
                .store(true, Ordering::Relaxed);
            return;
        }
        if let Ok(mut urls) = self.sync_image_urls.lock() {
            urls.push(url.to_string());
        }
    }
}

impl NetProvider for KitesurfNetProvider {
    fn fetch(&self, doc_id: usize, request: Request, handler: Box<dyn NetHandler>) {
        KitesurfNetProvider::fetch(self, doc_id, request, handler);
    }
}

fn font_bytes_for_session(kind: &str, bytes: Vec<u8>, url: &str, key: u64) -> Vec<u8> {
    if kind == "Font" {
        strip_fetched_font_for_session(bytes, url, key)
    } else {
        bytes
    }
}

/// Infer the JS/gateway resource kind from tagged MIME, Accept, then URL extension.
/// The returned labels are wire values shared with PageScript; do not rename them.
pub(crate) fn infer_resource_kind(request: &Request) -> &'static str {
    if let Some(ct) = request.content_type.as_deref() {
        let essence = mime_essence(ct);
        if !essence.is_empty() {
            if let Some(kind) = kind_from_mime(essence) {
                return kind;
            }
        }
    }
    if let Some(accept) = request.headers.get("accept") {
        if let Some(kind) = kind_from_accept(accept) {
            return kind;
        }
    }
    if request.url.scheme() == "data" {
        if let Some(kind) = kind_from_data_url(request.url.as_str()) {
            return kind;
        }
    }
    if let Some(kind) = kind_from_extension(request.url.path()) {
        return kind;
    }
    "Other"
}

fn kind_from_data_url(url: &str) -> Option<&'static str> {
    let after_scheme = url.strip_prefix("data:")?;
    let meta = after_scheme.split_once(',')?.0;
    let essence = mime_essence(meta);
    if essence.is_empty() {
        return None;
    }
    kind_from_mime(essence)
}

fn mime_essence(content_type: &str) -> &str {
    match content_type.split_once(';') {
        Some((essence, _)) => essence.trim(),
        None => content_type.trim(),
    }
}

fn cors_mode_from_content_type(request: &Request) -> &'static str {
    let Some(ct) = request.content_type.as_deref() else {
        return "";
    };
    for param in ct.split(';').skip(1) {
        let Some((name, value)) = param.split_once('=') else {
            continue;
        };
        if name.trim() != "ks-cors" {
            continue;
        }
        return match value.trim() {
            "cors" => "cors",
            "no-cors" => "no-cors",
            _ => "",
        };
    }
    ""
}

const MIME_PREFIXES: &[(&str, &str)] = &[
    ("text/css", "Stylesheet"),
    ("image/", "Image"),
    ("font/", "Font"),
    ("audio/", "Media"),
    ("video/", "Media"),
    ("text/html", "Document"),
    ("application/xhtml", "Document"),
];

fn kind_from_mime(mime: &str) -> Option<&'static str> {
    let head = mime.as_bytes();
    for (prefix, kind) in MIME_PREFIXES {
        if head
            .get(..prefix.len())
            .is_some_and(|bytes| bytes.eq_ignore_ascii_case(prefix.as_bytes()))
        {
            return Some(kind);
        }
    }
    if mime.eq_ignore_ascii_case("application/font-woff") {
        return Some("Font");
    }
    if mime.eq_ignore_ascii_case("application/javascript")
        || mime.eq_ignore_ascii_case("text/javascript")
        || mime.eq_ignore_ascii_case("application/ecmascript")
    {
        return Some("Script");
    }
    None
}

fn kind_from_accept(accept: &str) -> Option<&'static str> {
    let first = accept.split(',').next()?.trim();
    let mime = first.split(';').next()?.trim();
    kind_from_mime(mime)
}

fn kind_from_extension(path: &str) -> Option<&'static str> {
    let last_seg = path.rsplit('/').next()?;
    let dot = last_seg.rfind('.')?;
    let ext = &last_seg[dot + 1..];
    let mut buf = [0u8; MAX_RESOURCE_EXTENSION_BYTES];
    if ext.len() > MAX_RESOURCE_EXTENSION_BYTES {
        return None;
    }
    for (i, b) in ext.bytes().enumerate() {
        buf[i] = b.to_ascii_lowercase();
    }
    let lower = &buf[..ext.len()];
    match lower {
        b"css" => Some("Stylesheet"),
        b"png" | b"jpg" | b"jpeg" | b"gif" | b"webp" | b"svg" | b"avif" | b"ico" => Some("Image"),
        b"woff" | b"woff2" | b"ttf" | b"otf" | b"eot" => Some("Font"),
        b"mp3" | b"mp4" | b"webm" | b"ogg" | b"wav" | b"m4a" => Some("Media"),
        b"js" | b"mjs" => Some("Script"),
        b"html" | b"htm" => Some("Document"),
        _ => None,
    }
}

pub(crate) fn decode_data_url(url: &str) -> Result<Vec<u8>, &'static str> {
    let after_scheme = url.strip_prefix("data:").ok_or("not a data: URL")?;
    let comma_idx = after_scheme.find(',').ok_or("no comma in data: URL")?;
    let meta = &after_scheme[..comma_idx];
    let payload = &after_scheme[comma_idx + 1..];
    let is_base64 = meta.split(';').any(|s| s.eq_ignore_ascii_case("base64"));
    let body = percent_decode(payload.as_bytes());
    if is_base64 {
        decode_base64(&body)
    } else {
        Ok(body.into_owned())
    }
}

fn decode_base64(input: &[u8]) -> Result<Vec<u8>, &'static str> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for &b in input {
        if b.is_ascii_whitespace() {
            continue;
        }
        let v: u32 = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a' + 26) as u32,
            b'0'..=b'9' => (b - b'0' + 52) as u32,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return Err("invalid base64 char"),
        };
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Ok(out)
}

/// Decode percent-encoded bytes. A plus sign stays, because only form data uses it for a space,
/// and a large base64 image without any escape is not copied.
fn percent_decode(input: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    if !input.contains(&b'%') {
        return input.into();
    }
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'%' && i + 2 < input.len() {
            let hi = hex_val(input[i + 1]);
            let lo = hex_val(input[i + 2]);
            if let (Some(hi), Some(lo)) = (hi, lo) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(input[i]);
        i += 1;
    }
    out.into()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

thread_local! {
    static PENDING_IMAGE_META: std::cell::Cell<(u64, u32, u32)> =
        const { std::cell::Cell::new((0, 0, 0)) };
}

/// Stage the resource key and dimensions the next delivered image adopts.
pub(crate) fn set_pending_image(key: u64, width: u32, height: u32) {
    PENDING_IMAGE_META.with(|cell| cell.set((key, width, height)));
}

/// Take the staged resource key and dimensions, clearing the staging slot.
pub(crate) fn take_pending_image() -> (u64, u32, u32) {
    PENDING_IMAGE_META.with(|cell| cell.replace((0, 0, 0)))
}

pub fn deliver_bytes(
    provider: &KitesurfNetProvider,
    request_id: u32,
    bytes: Vec<u8>,
    resource_key: u64,
    dims: Option<(u32, u32)>,
) -> bool {
    let Some(req) = provider.take_pending(request_id) else {
        return false;
    };
    let bytes = font_bytes_for_session(req.kind, bytes, &req.url, resource_key);
    let (w, h) = dims.unwrap_or((0, 0));
    set_pending_image(resource_key, w, h);
    req.handler.bytes(req.url, Bytes::from(bytes));
    set_pending_image(0, 0, 0);
    true
}

pub fn drop_pending(provider: &KitesurfNetProvider, request_id: u32) -> Option<&'static str> {
    let req = provider.take_pending(request_id)?;
    let kind = req.kind;
    req.handler.error(req.url, "network error".to_string());
    Some(kind)
}

fn settle_unfetchable(handler: Box<dyn NetHandler>, url: String, kind: &str) {
    if matches!(kind, "Font" | "Stylesheet") {
        handler.bytes(url, Bytes::new());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_base64_roundtrip() {
        let bytes = decode_base64(b"SGVsbG8=").unwrap();
        assert_eq!(bytes, b"Hello");
    }

    #[test]
    fn data_url_base64() {
        let bytes = decode_data_url("data:text/plain;base64,SGVsbG8=").unwrap();
        assert_eq!(bytes, b"Hello");
    }

    #[test]
    fn data_url_url_encoded() {
        let bytes = decode_data_url("data:text/plain,Hello%20world").unwrap();
        assert_eq!(bytes, b"Hello world");
    }

    #[test]
    fn data_url_keeps_plus_and_unescapes_base64() {
        for (url, expected) in [
            ("data:text/css,i+b%2Bu%20p", "i+b+u p"),
            ("data:text/plain;base64,SGVsbG8%3D", "Hello"),
            ("data:text/plain;base64,Pj4+", ">>>"),
            ("data:text/plain;base64,Pj4%2B", ">>>"),
        ] {
            let bytes = decode_data_url(url).unwrap();
            assert_eq!(bytes, expected.as_bytes(), "{url}");
        }
    }

    #[test]
    fn data_url_no_meta() {
        let bytes = decode_data_url("data:,Hi").unwrap();
        assert_eq!(bytes, b"Hi");
    }

    #[test]
    fn data_url_base64_with_whitespace() {
        let bytes = decode_data_url("data:image/png;base64,SGVs\n  bG8=").unwrap();
        assert_eq!(bytes, b"Hello");
    }

    #[test]
    fn image_crate_decodes_red_png() {
        let red_png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAIAAABLbSncAAAAEklEQVR4nGP4z8CAFWEXHbQSACj/P8Fu7N9hAAAAAElFTkSuQmCC";
        let bytes = decode_base64(red_png_b64.as_bytes()).unwrap();
        assert_eq!(&bytes[0..8], b"\x89PNG\r\n\x1a\n");
        let img = image::ImageReader::new(std::io::Cursor::new(&bytes))
            .with_guessed_format()
            .expect("guessed format")
            .decode()
            .expect("png decode");
        assert_eq!(img.width(), 8);
        assert_eq!(img.height(), 8);
    }

    fn req_with_accept(accept: &str, url: &str) -> Request {
        let mut r = Request::get(url::Url::parse(url).unwrap());
        if !accept.is_empty() {
            r.headers.insert("accept", accept);
        }
        r
    }

    #[test]
    fn infer_kind_accept_css() {
        let r = req_with_accept("text/css,*/*;q=0.1", "https://example.com/a.css");
        assert_eq!(infer_resource_kind(&r), "Stylesheet");
    }

    #[test]
    fn infer_kind_accept_image() {
        let r = req_with_accept("image/avif,image/webp,*/*", "https://example.com/x");
        assert_eq!(infer_resource_kind(&r), "Image");
    }

    #[test]
    fn infer_kind_accept_font() {
        let r = req_with_accept("font/woff2", "https://example.com/x");
        assert_eq!(infer_resource_kind(&r), "Font");
    }

    #[test]
    fn infer_kind_accept_media() {
        let r = req_with_accept("audio/webm", "https://example.com/x");
        assert_eq!(infer_resource_kind(&r), "Media");
    }

    #[test]
    fn infer_kind_accept_document() {
        let r = req_with_accept(
            "text/html,application/xhtml+xml,application/xml;q=0.9",
            "https://example.com/",
        );
        assert_eq!(infer_resource_kind(&r), "Document");
    }

    #[test]
    fn infer_kind_extension_fallback_woff2() {
        let r = req_with_accept("", "https://cdn.example.com/static/Noto.woff2");
        assert_eq!(infer_resource_kind(&r), "Font");
    }

    #[test]
    fn infer_kind_extension_fallback_css() {
        let r = req_with_accept("*/*", "https://cdn.example.com/site.css");
        assert_eq!(infer_resource_kind(&r), "Stylesheet");
    }

    #[test]
    fn infer_kind_extension_uppercase() {
        let r = req_with_accept("*/*", "https://cdn.example.com/Image.PNG");
        assert_eq!(infer_resource_kind(&r), "Image");
    }

    #[test]
    fn infer_kind_no_signal() {
        let r = req_with_accept("*/*", "https://api.example.com/endpoint");
        assert_eq!(infer_resource_kind(&r), "Other");
    }

    #[test]
    fn infer_kind_content_type_css() {
        let mut r = Request::get(
            url::Url::parse("https://en.wikipedia.org/w/load.php?lang=en&modules=skins").unwrap(),
        );
        r.content_type = Some("text/css".to_string());
        assert_eq!(infer_resource_kind(&r), "Stylesheet");
    }

    #[test]
    fn infer_kind_content_type_image() {
        let mut r = Request::get(
            url::Url::parse("https://upload.wikimedia.org/thumb.php?f=Foo.jpg").unwrap(),
        );
        r.content_type = Some("image/*".to_string());
        assert_eq!(infer_resource_kind(&r), "Image");
    }

    #[test]
    fn infer_kind_content_type_wins_over_extension() {
        let mut r = Request::get(url::Url::parse("https://example.com/foo.png").unwrap());
        r.content_type = Some("text/css".to_string());
        assert_eq!(infer_resource_kind(&r), "Stylesheet");
    }

    #[test]
    fn infer_kind_data_url_mime() {
        let svg = Request::get(
            url::Url::parse("data:image/svg+xml,%3Csvg%20xmlns='http://www.w3.org/2000/svg'/%3E")
                .unwrap(),
        );
        assert_eq!(infer_resource_kind(&svg), "Image");

        let png = Request::get(url::Url::parse("data:image/png;base64,AA==").unwrap());
        assert_eq!(infer_resource_kind(&png), "Image");

        let font = Request::get(url::Url::parse("data:font/woff2;base64,AA==").unwrap());
        assert_eq!(infer_resource_kind(&font), "Font");

        let css = Request::get(url::Url::parse("data:text/css,body{}").unwrap());
        assert_eq!(infer_resource_kind(&css), "Stylesheet");

        let plain = Request::get(url::Url::parse("data:,hello").unwrap());
        assert_eq!(infer_resource_kind(&plain), "Other");
    }

    mod settle_policy {
        use super::super::settle_unfetchable;
        use super::super::{Bytes, NetHandler};
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };

        struct Spy(Arc<AtomicBool>);
        impl NetHandler for Spy {
            fn bytes(self: Box<Self>, _url: String, _bytes: Bytes) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        fn settled(kind: &str) -> bool {
            let flag = Arc::new(AtomicBool::new(false));
            settle_unfetchable(Box::new(Spy(flag.clone())), "x:y".to_string(), kind);
            flag.load(Ordering::SeqCst)
        }

        #[test]
        fn font_and_stylesheet_settle_other_kinds_drop() {
            assert!(settled("Font"), "an unsettled face blocks its family");
            assert!(settled("Stylesheet"), "an unsettled sheet parks paint");
            assert!(!settled("Image"), "an image holds its pre-load look");
            assert!(!settled("Other"));
        }

        #[test]
        fn deliver_resource_error_skips_layout_for_failed_image_but_not_stylesheet() {
            use super::super::PendingRequest;
            use crate::DomHandle;
            use std::sync::Arc;

            let dom = DomHandle::new("<p>hello</p>", "https://test.example/");
            dom.set_viewport(800, 600);
            dom.resolve_layout();
            let before = dom.resolve_counts()[0];

            let flag_img = Arc::new(AtomicBool::new(false));
            dom.net_provider.pending.lock().expect("lock").insert(
                1,
                PendingRequest {
                    handler: Box::new(Spy(flag_img)),
                    url: "https://test.example/a.png".to_string(),
                    kind: "Image",
                },
            );
            assert!(dom.deliver_resource_error(1));
            dom.resolve_layout();
            assert_eq!(
                dom.resolve_counts()[0],
                before,
                "failed Image error must not mark layout_dirty"
            );

            // Negative control: failed Stylesheet error must still mark layout_dirty.
            let flag_css = Arc::new(AtomicBool::new(false));
            dom.net_provider.pending.lock().expect("lock").insert(
                2,
                PendingRequest {
                    handler: Box::new(Spy(flag_css)),
                    url: "https://test.example/a.css".to_string(),
                    kind: "Stylesheet",
                },
            );
            assert!(dom.deliver_resource_error(2));
            dom.resolve_layout();
            assert_eq!(
                dom.resolve_counts()[0],
                before + 1,
                "failed Stylesheet error must mark layout_dirty"
            );
        }
    }

    #[test]
    fn data_url_fetch_delivers_synchronously() {
        let provider = KitesurfNetProvider::new();
        let delivered = std::sync::Arc::new(std::sync::Mutex::new(None));
        let slot = delivered.clone();
        struct Capture(std::sync::Arc<std::sync::Mutex<Option<Vec<u8>>>>);
        impl NetHandler for Capture {
            fn bytes(self: Box<Self>, _url: String, bytes: Bytes) {
                *self.0.lock().expect("lock") = Some(bytes.into_vec());
            }
        }
        provider.fetch(
            0,
            Request::get(url::Url::parse("data:image/png;base64,SGVsbG8=").unwrap()),
            Box::new(Capture(slot)),
        );
        assert_eq!(
            delivered.lock().expect("lock").clone(),
            Some(b"Hello".to_vec())
        );
        assert_eq!(
            provider.take_sync_image_urls(),
            vec!["data:image/png;base64,SGVsbG8=".to_string()]
        );
    }
}
