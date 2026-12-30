// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sends Wasm tracing spans through the host callback with the engine trace parent.

use std::cell::RefCell;
use std::fmt;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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
    static CURRENT_SPAN: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };

    static JS_SPANS: RefCell<Vec<Option<tracing::span::EnteredSpan>>> =
        const { RefCell::new(Vec::new()) };
}

enum AttrValue {
    Bool(bool),
    Int(i64),
    Double(f64),
    Str(String),
}

fn push_json_string(out: &mut String, value: &str) {
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 => {
                const HEX: &[u8; 16] = b"0123456789abcdef";
                let code = ch as u32;
                out.push_str("\\u00");
                out.push(HEX[(code >> 4) as usize] as char);
                out.push(HEX[(code & 0xf) as usize] as char);
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
}

impl AttrValue {
    fn write_json(&self, out: &mut String) {
        match self {
            Self::Bool(value) => {
                out.push_str("{\"boolValue\":");
                out.push_str(if *value { "true" } else { "false" });
                out.push('}');
            }
            Self::Int(value) => {
                out.push_str("{\"intValue\":\"");
                let _ = write!(out, "{value}");
                out.push_str("\"}");
            }
            Self::Double(value) => {
                out.push_str("{\"doubleValue\":");
                if value.is_finite() {
                    let _ = write!(out, "{value}");
                } else {
                    out.push_str("null");
                }
                out.push('}');
            }
            Self::Str(value) => {
                out.push_str("{\"stringValue\":");
                push_json_string(out, value);
                out.push('}');
            }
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
    parent: u64,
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
    seed.wrapping_add(NEXT_SPAN.fetch_add(1, Ordering::Relaxed) << 1) | 1
}

#[cfg(target_arch = "wasm32")]
fn now_nanos() -> u128 {
    let ms = js_sys::Date::now();
    if ms.is_finite() && ms > 0.0 {
        (ms as u128) * 1_000_000
    } else {
        0
    }
}

#[cfg(not(target_arch = "wasm32"))]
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
    let parent = rec.parent;
    let mut line = String::with_capacity(256);
    line.push_str("{\"attributes\":[");
    let mut first = true;
    for (key, value) in &rec.attrs {
        if op.is_some() && *key == "op" {
            continue;
        }
        if !first {
            line.push(',');
        }
        first = false;
        line.push_str("{\"key\":");
        push_json_string(&mut line, key);
        line.push_str(",\"value\":");
        value.write_json(&mut line);
        line.push('}');
    }
    line.push_str("],\"endTimeUnixNano\":\"");
    let _ = write!(&mut line, "{}", now_nanos());
    line.push_str("\",\"name\":");
    push_json_string(&mut line, op.unwrap_or(rec.name));
    line.push_str(",\"parentSpanId\":");
    if parent != 0 {
        line.push('"');
        let _ = write!(&mut line, "{parent:016x}");
        line.push('"');
    } else {
        line.push_str("null");
    }
    line.push_str(",\"spanId\":\"");
    let _ = write!(&mut line, "{:016x}", rec.id);
    line.push_str("\",\"startTimeUnixNano\":\"");
    let _ = write!(&mut line, "{}", rec.start);
    line.push_str("\",\"traceId\":\"");
    let _ = write!(&mut line, "{:032x}", syn_trace_id());
    line.push_str("\"}");
    let hooked = EMIT_HOOK.with(|hook| {
        if let Some(f) = hook.borrow().as_ref() {
            f.call1(&JsValue::NULL, &JsValue::from_str(&line)).is_ok()
        } else {
            false
        }
    });
    if !hooked {
        let mut message = String::from("[ks-otel-span] ");
        message.push_str(&line);
        console_log(&message);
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
        let parent = CURRENT_SPAN
            .with(|stack| stack.borrow().last().copied())
            .unwrap_or_else(|| PARENT_SPAN.load(Ordering::Relaxed));
        let rec = SpanRec {
            id,
            parent,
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

    fn enter(&self, span: &Id) {
        CURRENT_SPAN.with(|stack| stack.borrow_mut().push(span.into_u64()));
    }

    fn exit(&self, span: &Id) {
        let target = span.into_u64();
        CURRENT_SPAN.with(|stack| {
            let mut stack = stack.borrow_mut();
            if let Some(pos) = stack.iter().rposition(|&id| id == target) {
                stack.remove(pos);
            }
        });
    }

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
