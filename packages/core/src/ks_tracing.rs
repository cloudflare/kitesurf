// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sends Wasm tracing spans through the host callback with the engine trace parent.

use std::cell::RefCell;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value as Json};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};
use tracing_core::{Interest, LevelFilter};
use wasm_bindgen::prelude::*;

static ENABLED: AtomicBool = AtomicBool::new(false);
static PARENT_SPAN: AtomicU64 = AtomicU64::new(0);
static NEXT_SPAN: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static EMIT_HOOK: RefCell<Option<js_sys::Function>> = const { RefCell::new(None) };

    static SPANS: RefCell<Vec<SpanRec>> = const { RefCell::new(Vec::new()) };

    static JS_SPANS: RefCell<Vec<Option<tracing::span::EnteredSpan>>> =
        const { RefCell::new(Vec::new()) };
}

enum AttrValue {
    Bool(bool),
    Int(i64),
    Double(f64),
    Str(String),
}

impl AttrValue {
    fn to_json(&self) -> Json {
        match self {
            Self::Bool(value) => json!({ "boolValue": value }),
            Self::Int(value) => json!({ "intValue": value.to_string() }),
            Self::Double(value) => json!({ "doubleValue": value }),
            Self::Str(value) => json!({ "stringValue": value }),
        }
    }

    fn as_str(&self) -> Option<&str> {
        if let Self::Str(value) = self {
            return Some(value);
        }
        None
    }
}

struct SpanRec {
    id: u64,
    refs: u32,
    name: &'static str,
    start: u128,
    attrs: Vec<(&'static str, AttrValue)>,
}

struct FieldVisitor<'a> {
    attrs: &'a mut Vec<(&'static str, AttrValue)>,
}

impl FieldVisitor<'_> {
    fn set(&mut self, field: &Field, value: AttrValue) {
        let key = field.name();
        if let Some((_, existing)) = self.attrs.iter_mut().find(|(name, _)| *name == key) {
            *existing = value;
        } else {
            self.attrs.push((key, value));
        }
    }
}

impl Visit for FieldVisitor<'_> {
    fn record_bool(&mut self, field: &Field, value: bool) {
        self.set(field, AttrValue::Bool(value));
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        self.set(field, AttrValue::Double(value));
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.set(field, AttrValue::Int(value));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.set(field, AttrValue::Str(value.to_string()));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.set(field, AttrValue::Str(format!("{value:?}")));
    }
}

fn syn_trace_id() -> u128 {
    static ID: OnceLock<u128> = OnceLock::new();
    *ID.get_or_init(|| {
        let mut bytes = [0u8; 16];
        let _ = getrandom::getrandom(&mut bytes);
        bytes[0] |= 1;
        u128::from_be_bytes(bytes)
    })
}

fn next_span_id() -> u64 {
    static SEED: OnceLock<u64> = OnceLock::new();
    let seed = *SEED.get_or_init(|| {
        let mut bytes = [0u8; 8];
        let _ = getrandom::getrandom(&mut bytes);
        u64::from_be_bytes(bytes)
    });
    seed.wrapping_add(NEXT_SPAN.fetch_add(1, Ordering::Relaxed)) | 1
}

fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_nanos()
}

fn emit(rec: SpanRec) {
    let op = (rec.name == "dom.op")
        .then(|| {
            rec.attrs
                .iter()
                .find(|(key, _)| *key == "op")
                .and_then(|(_, value)| value.as_str())
        })
        .flatten();
    let attributes: Vec<Json> = rec
        .attrs
        .iter()
        .filter(|(key, _)| !(op.is_some() && *key == "op"))
        .map(|(key, value)| json!({ "key": key, "value": value.to_json() }))
        .collect();
    let parent = PARENT_SPAN.load(Ordering::Relaxed);
    let json = json!({
        "name": op.unwrap_or(rec.name),
        "traceId": format!("{:032x}", syn_trace_id()),
        "spanId": format!("{:016x}", rec.id),
        "parentSpanId": (parent != 0).then(|| format!("{parent:016x}")),
        "startTimeUnixNano": rec.start.to_string(),
        "endTimeUnixNano": now_nanos().to_string(),
        "attributes": attributes,
    });
    let line = json.to_string();
    let hooked = EMIT_HOOK.with(|hook| {
        if let Some(f) = hook.borrow().as_ref() {
            f.call1(&JsValue::NULL, &JsValue::from_str(&line)).is_ok()
        } else {
            false
        }
    });
    if !hooked {
        console_log(&format!("[ks-otel-span] {line}"));
    }
}

struct KsSubscriber;

impl Subscriber for KsSubscriber {
    fn register_callsite(&self, _meta: &'static Metadata<'static>) -> Interest {
        Interest::sometimes()
    }

    fn enabled(&self, _meta: &Metadata<'_>) -> bool {
        ENABLED.load(Ordering::Relaxed)
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        None
    }

    fn new_span(&self, attrs: &Attributes<'_>) -> Id {
        let id = next_span_id();
        let mut fields = Vec::new();
        attrs.record(&mut FieldVisitor { attrs: &mut fields });
        let rec = SpanRec {
            id,
            refs: 1,
            name: attrs.metadata().name(),
            start: now_nanos(),
            attrs: fields,
        };
        SPANS.with(|spans| spans.borrow_mut().push(rec));
        Id::from_u64(id)
    }

    fn record(&self, span: &Id, values: &Record<'_>) {
        SPANS.with(|spans| {
            let mut spans = spans.borrow_mut();
            if let Some(rec) = spans.iter_mut().find(|rec| rec.id == span.into_u64()) {
                values.record(&mut FieldVisitor {
                    attrs: &mut rec.attrs,
                });
            }
        });
    }

    fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

    fn event(&self, _event: &Event<'_>) {}

    fn enter(&self, _span: &Id) {}

    fn exit(&self, _span: &Id) {}

    fn clone_span(&self, id: &Id) -> Id {
        SPANS.with(|spans| {
            let mut spans = spans.borrow_mut();
            if let Some(rec) = spans.iter_mut().find(|rec| rec.id == id.into_u64()) {
                rec.refs = rec.refs.saturating_add(1);
            }
        });
        id.clone()
    }

    fn try_close(&self, id: Id) -> bool {
        let rec = SPANS.with(|spans| {
            let mut spans = spans.borrow_mut();
            let pos = spans.iter().position(|rec| rec.id == id.into_u64())?;
            if spans[pos].refs > 1 {
                spans[pos].refs -= 1;
                return None;
            }
            Some(spans.swap_remove(pos))
        });
        if let Some(rec) = rec {
            emit(rec);
            return true;
        }
        false
    }
}

#[wasm_bindgen]
pub fn ks_set_emit_hook(f: Option<js_sys::Function>) {
    EMIT_HOOK.with(|h| *h.borrow_mut() = f);
}

#[wasm_bindgen]
pub fn set_ks_trace_parent(span_id_hex: &str) {
    let id = match u64::from_str_radix(span_id_hex, 16) {
        Ok(id) => id,
        Err(_) => 0,
    };
    PARENT_SPAN.store(id, Ordering::Relaxed);
}

#[wasm_bindgen]
pub fn ks_js_span_enter(op: &str, bytes: f64, detail: &str) -> u32 {
    let span = tracing::info_span!(
        "dom.op",
        op = %op,
        bytes = tracing::field::Empty,
        detail = tracing::field::Empty,
    );
    if bytes >= 0.0 {
        span.record("bytes", bytes as u64);
    }
    if !detail.is_empty() {
        span.record("detail", detail);
    }
    let entered = span.entered();
    JS_SPANS.with(|s| {
        let mut v = s.borrow_mut();
        if let Some(i) = v.iter().position(Option::is_none) {
            v[i] = Some(entered);
            i as u32
        } else {
            v.push(Some(entered));
            (v.len() - 1) as u32
        }
    })
}

#[wasm_bindgen]
pub fn ks_js_span_exit(slot: u32) {
    JS_SPANS.with(|s| {
        let mut v = s.borrow_mut();
        if let Some(e) = v.get_mut(slot as usize) {
            *e = None;
        }
    });
}

#[wasm_bindgen]
pub fn set_ks_tracing(enabled: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
}

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = console, js_name = log)]
    fn console_log(s: &str);
}

pub fn init() {
    let _ = tracing::subscriber::set_global_default(KsSubscriber);
}
