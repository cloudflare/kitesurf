// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Zero-copy / cached string and name bridge between Wave and Wind.
//! Pre-interns common HTML tags and attribute names once, caches Wave InternedStr -> Wind StringId
//! in a dense Vec, and borrows ASCII Wind strings in place without heap allocation.

use markup5ever::LocalName;
use rustc_hash::FxHashMap;
use wind::value::{StringId, Value};
use wind::vm::Vm;

/// Common HTML tag and attribute names pre-interned at startup for integer-index lookup.
const COMMON_NAMES: &[&str] = &[
    "html",
    "head",
    "body",
    "title",
    "meta",
    "link",
    "style",
    "script",
    "div",
    "span",
    "p",
    "a",
    "ul",
    "ol",
    "li",
    "section",
    "article",
    "header",
    "footer",
    "main",
    "nav",
    "aside",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "form",
    "input",
    "button",
    "label",
    "select",
    "option",
    "textarea",
    "fieldset",
    "table",
    "thead",
    "tbody",
    "tr",
    "th",
    "td",
    "img",
    "svg",
    "path",
    "g",
    "iframe",
    "template",
    "canvas",
    "video",
    "audio",
    "dialog",
    "details",
    "br",
    "hr",
    "strong",
    "em",
    "code",
    "pre",
    "blockquote",
    "small",
    "figure",
    "figcaption",
    // Common attribute names
    "id",
    "class",
    "href",
    "src",
    "type",
    "value",
    "name",
    "checked",
    "disabled",
    "placeholder",
    "rel",
    "target",
    "alt",
    "role",
    "tabindex",
    "hidden",
    "aria-label",
    "aria-hidden",
    "aria-expanded",
    "aria-selected",
    "data-testid",
    "for",
    "action",
    "method",
    "selected",
    "readonly",
    "required",
    "multiple",
    "open",
    "media",
    "async",
    "defer",
    "crossorigin",
    "integrity",
    "content",
    "charset",
    "lang",
    "dir",
    "width",
    "height",
    "viewbox",
    "d",
    "fill",
    "stroke",
    "xmlns",
    "slot",
    "part",
    "autofocus",
];

pub struct StringBridge {
    /// LocalName table indexed by small u32 id.
    names: Vec<LocalName>,
    name_to_id: FxHashMap<LocalName, u32>,
    /// Lowercase (0) and uppercase (1) Wind JS string values per name id.
    name_js: Vec<[Value; 2]>,
    /// Wind StringId -> name id fast lookup (for repeated getAttribute/createElement calls).
    wind_str_to_name: FxHashMap<StringId, u32>,
    /// Dense Wave InternedStr index -> Wind Value (StringId).
    interned_cache: Vec<Value>,
    /// Cached well-known nodeName strings.
    pub text_node_name: Value,
    pub comment_node_name: Value,
    pub doc_node_name: Value,
    pub frag_node_name: Value,
    pub empty_str: Value,
    pub html_ns_str: Value,
    pub svg_ns_str: Value,
    pub mathml_ns_str: Value,
    /// Counters for telemetry.
    pub attr_cache_hits: u64,
    pub attr_cache_misses: u64,
}

impl StringBridge {
    pub fn new(vm: &mut Vm) -> Self {
        let mut bridge = Self {
            names: Vec::with_capacity(COMMON_NAMES.len() + 64),
            name_to_id: FxHashMap::default(),
            name_js: Vec::with_capacity(COMMON_NAMES.len() + 64),
            wind_str_to_name: FxHashMap::default(),
            interned_cache: Vec::with_capacity(256),
            text_node_name: intern_js_str(vm, "#text"),
            comment_node_name: intern_js_str(vm, "#comment"),
            doc_node_name: intern_js_str(vm, "#document"),
            frag_node_name: intern_js_str(vm, "#document-fragment"),
            empty_str: Value::from_string(StringId::EMPTY),
            html_ns_str: intern_js_str(vm, "http://www.w3.org/1999/xhtml"),
            svg_ns_str: intern_js_str(vm, "http://www.w3.org/2000/svg"),
            mathml_ns_str: intern_js_str(vm, "http://www.w3.org/1998/Math/MathML"),
            attr_cache_hits: 0,
            attr_cache_misses: 0,
        };
        for &name in COMMON_NAMES {
            let local = LocalName::from(name);
            bridge.intern_local_name(vm, local);
        }
        bridge
    }

    /// Roots all cached JS strings so Wind GC never sweeps them.
    pub fn visit_roots(&self, visit: &mut dyn FnMut(Value)) {
        visit(self.text_node_name);
        visit(self.comment_node_name);
        visit(self.doc_node_name);
        visit(self.frag_node_name);
        visit(self.html_ns_str);
        visit(self.svg_ns_str);
        visit(self.mathml_ns_str);
        for pair in &self.name_js {
            visit(pair[0]);
            visit(pair[1]);
        }
        for &val in &self.interned_cache {
            if val.is_string() {
                visit(val);
            }
        }
        for &sid in self.wind_str_to_name.keys() {
            visit(Value::from_string(sid));
        }
    }

    #[inline]
    pub fn intern_local_name(&mut self, vm: &mut Vm, local: LocalName) -> u32 {
        if let Some(&id) = self.name_to_id.get(&local) {
            return id;
        }
        self.intern_local_name_slow(vm, local)
    }

    #[inline(never)]
    fn intern_local_name_slow(&mut self, vm: &mut Vm, local: LocalName) -> u32 {
        let id = self.names.len() as u32;
        let lower = intern_js_str(vm, &local);
        let upper = {
            let text: &str = &local;
            let mut buf = [0u8; 64];
            if let Some(upper) = to_ascii_upper_stack(text, &mut buf) {
                intern_js_str(vm, upper)
            } else {
                let upper_s = text.to_ascii_uppercase();
                intern_js_str(vm, &upper_s)
            }
        };
        self.names.push(local.clone());
        self.name_to_id.insert(local, id);
        self.name_js.push([lower, upper]);
        if let Some(sid) = lower.as_string() {
            self.wind_str_to_name.insert(sid, id);
        }
        id
    }

    #[inline]
    pub fn local_name_of(&self, id: u32) -> &LocalName {
        &self.names[id as usize]
    }

    #[inline]
    pub fn lower_js(&self, id: u32) -> Value {
        self.name_js[id as usize][0]
    }

    #[inline]
    pub fn upper_js(&self, id: u32) -> Value {
        self.name_js[id as usize][1]
    }

    /// Resolves a JS value (typically an attribute/tag string) to a cached LocalName id.
    #[inline]
    pub fn resolve_name_lower(&mut self, vm: &mut Vm, value: Value) -> u32 {
        if let Some(sid) = value.as_string()
            && let Some(&id) = self.wind_str_to_name.get(&sid)
        {
            return id;
        }
        self.resolve_name_lower_slow(vm, value)
    }

    #[inline(never)]
    fn resolve_name_lower_slow(&mut self, vm: &mut Vm, value: Value) -> u32 {
        let local = with_js_str(vm, value, |s| {
            if s.bytes().any(|b| b.is_ascii_uppercase()) {
                let mut buf = [0u8; 64];
                if let Some(lower) = to_ascii_lower_stack(s, &mut buf) {
                    LocalName::from(lower)
                } else {
                    LocalName::from(s.to_ascii_lowercase())
                }
            } else {
                LocalName::from(s)
            }
        });
        let id = self.intern_local_name(vm, local);
        if let Some(sid) = value.as_string()
            && self.wind_str_to_name.len() < 4096
        {
            self.wind_str_to_name.insert(sid, id);
        }
        id
    }

    /// Returns a cached Wind JS string for a Wave InternedStr slot, avoiding copies on repeat reads.
    #[inline]
    pub fn js_for_wave_interned(&mut self, vm: &mut Vm, interned_raw: u32, text: &str) -> Value {
        let idx = interned_raw as usize;
        if let Some(&v) = self.interned_cache.get(idx)
            && v.is_string()
        {
            self.attr_cache_hits += 1;
            return v;
        }
        self.attr_cache_misses += 1;
        let v = intern_js_str(vm, text);
        if self.interned_cache.len() <= idx {
            self.interned_cache.resize(
                (idx + 1).max(self.interned_cache.len() * 2),
                Value::UNDEFINED,
            );
        }
        self.interned_cache[idx] = v;
        v
    }

    /// Clears the Wave InternedStr cache (call if Wave compacts its StringInterner).
    pub fn clear_interned_cache(&mut self) {
        self.interned_cache.clear();
    }
}

/// Allocates a Wind JS string from a Rust `&str`.
#[inline]
pub fn intern_js_str(vm: &mut Vm, text: &str) -> Value {
    if text.is_empty() {
        return Value::from_string(StringId::EMPTY);
    }
    Value::from_string(vm.heap.strings.intern_str(text))
}

/// Borrows an ASCII Wind string in place with zero allocation; falls back to owned String for
/// non-ASCII or non-string JS values.
#[inline]
pub fn with_js_str<T>(vm: &Vm, value: Value, f: impl FnOnce(&str) -> T) -> T {
    if let Some(sid) = value.as_string() {
        if sid == StringId::EMPTY {
            return f("");
        }
        if let Some(s) = vm.heap.strings.try_flat_ascii(sid) {
            return f(s);
        }
        let owned = vm.heap.strings.to_rust_string_lossy(sid);
        return f(&owned);
    }
    if let Some(n) = value.as_i32() {
        let mut buf = [0u8; 16];
        let s = fmt_i32(n, &mut buf);
        return f(s);
    }
    if value == Value::UNDEFINED {
        return f("undefined");
    }
    if value == Value::NULL {
        return f("null");
    }
    if value == Value::TRUE {
        return f("true");
    }
    if value == Value::FALSE {
        return f("false");
    }
    if let Some(n) = value.as_f64() {
        if n.fract() == 0.0 && n >= f64::from(i32::MIN) && n <= f64::from(i32::MAX) {
            let mut buf = [0u8; 16];
            let s = fmt_i32(n as i32, &mut buf);
            return f(s);
        }
        let owned = n.to_string();
        return f(&owned);
    }
    f("[object Object]")
}

/// Uppercases ASCII bytes of `s` into `buf` without heap allocation; returns `None` when `s`
/// does not fit. Non-ASCII bytes pass through unchanged.
#[inline]
fn to_ascii_upper_stack<'a>(s: &str, buf: &'a mut [u8; 64]) -> Option<&'a str> {
    let bytes = s.as_bytes();
    if bytes.len() > buf.len() {
        return None;
    }
    for (dst, &src) in buf.iter_mut().zip(bytes) {
        *dst = src.to_ascii_uppercase();
    }
    std::str::from_utf8(&buf[..bytes.len()]).ok()
}

/// Lowercases ASCII bytes of `s` into `buf` without heap allocation; returns `None` when `s`
/// does not fit. Non-ASCII bytes pass through unchanged.
#[inline]
fn to_ascii_lower_stack<'a>(s: &str, buf: &'a mut [u8; 64]) -> Option<&'a str> {
    let bytes = s.as_bytes();
    if bytes.len() > buf.len() {
        return None;
    }
    for (dst, &src) in buf.iter_mut().zip(bytes) {
        *dst = src.to_ascii_lowercase();
    }
    std::str::from_utf8(&buf[..bytes.len()]).ok()
}

fn fmt_i32(mut n: i32, buf: &mut [u8; 16]) -> &str {
    if n == 0 {
        return "0";
    }
    let neg = n < 0;
    let mut u = n.unsigned_abs();
    let mut i = buf.len();
    while u > 0 {
        i -= 1;
        buf[i] = b'0' + (u % 10) as u8;
        u /= 10;
    }
    if neg {
        i -= 1;
        buf[i] = b'-';
    }
    std::str::from_utf8(&buf[i..]).unwrap_or("0")
}
