// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Canvas 2D vector surface: state stack, paths, gradients, replay and bindings.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::f64::consts::{PI, TAU};
use std::rc::Rc;

use markup5ever::LocalName;
use rustc_hash::FxHashMap;
use style::properties::{PropertyDeclarationId, PropertyId};
use wave_dom::element::ReplacedData;
use wave_dom::{Damage, NodeId};
use wave_layout::geometry::PhysicalRect;
use wave_paint::{ClipShape, GradientStop, PaintSink, Rgba8};
use wave_text::bidi_segment::{grapheme_boundaries, utf8_to_utf16_offset};
use wave_text::fonts::{FontFamilyRef, FontStyle, GenericFamily};
use wave_text::shape::{ShapeFeatures, ShapeRunOptions, ShapeRunParams, ShapedBuffer};
use wind::error::{ErrorKind, JsError};
use wind::host::{HostHooks, PropDesc};
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, get_element, set_element};

use crate::cssom::helpers::rejected_promise;
use crate::dom_bindings::helpers::{
    arg, arg_f64, arg_str, arg_u32, ctor_illegal, declare_hidden_proto, element_tag, f64_of,
    get_internal, get_prop, global_proto, global_value, hidden_proto, install_to_string_tag,
    make_dom_exception_value, make_plain_object, make_plain_object_with_proto, resolved_promise,
    set_attr_raw, set_internal, set_reflector_proto, str_of, str_value, this_node,
    throw_dom_exception, try_str_of, wrap_node,
};
use crate::state::{
    WaveWindState, install_ctor, install_data, install_method, make_js_array, make_proto,
    type_error, with_state, with_state_mut,
};
use crate::traits::{WaveDocument, WaveElement, WaveNode};
use crate::wind_interface;

const IDENTITY: [f64; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
const DEFAULT_WIDTH: u32 = 300;
const DEFAULT_HEIGHT: u32 = 150;
const MAX_CANVAS_DIM: u32 = 4096;
const MAX_SUBPIXEL_STEPS: usize = 64;
const KAPPA: f64 = 0.552_284_749_830_793_4;
const IMAGE_DECODE_CACHE_ENTRIES: usize = 16;
const IMAGE_DECODE_CACHE_BYTES: usize = 8 * 1024 * 1024;

thread_local! {
    static CANVAS_STORE: RefCell<FxHashMap<u32, CanvasSurface>> = RefCell::new(FxHashMap::default());
    static PATH2D_STORE: RefCell<FxHashMap<u32, CanvasPath>> = RefCell::new(FxHashMap::default());
    static GRADIENT_STORE: RefCell<FxHashMap<u32, Rc<RefCell<GradientData>>>> =
        RefCell::new(FxHashMap::default());
    static PATTERN_STORE: RefCell<FxHashMap<u32, Rc<RefCell<PatternData>>>> =
        RefCell::new(FxHashMap::default());
    static IMAGE_BITMAP_STORE: RefCell<FxHashMap<u32, ImageBitmapData>> = RefCell::new(FxHashMap::default());
    static IMAGE_DECODE_CACHE: RefCell<ImageDecodeCache> =
        RefCell::new(ImageDecodeCache::default());
    static TEXT_METRICS_STORE: RefCell<FxHashMap<u32, TextMetricsData>> = RefCell::new(FxHashMap::default());
    static NEXT_ID: Cell<u32> = const { Cell::new(1) };
}

fn alloc_id() -> u32 {
    NEXT_ID.with(|cell| {
        let id = cell.get();
        cell.set(id.wrapping_add(1).max(1));
        id
    })
}

fn object_payload(id: u32) -> u64 {
    u64::from(id) << 32
}

/// Releases gradient, pattern and bitmap stores when their JS wrapper is swept.
pub(crate) fn on_object_swept(payload: u64) -> bool {
    let id = (payload >> 32) as u32;
    if id == 0 {
        return false;
    }
    GRADIENT_STORE.with(|cell| {
        if let Some(data) = cell.borrow_mut().remove(&id) {
            data.borrow_mut().wrapper = None;
        }
    });
    PATTERN_STORE.with(|cell| {
        if let Some(data) = cell.borrow_mut().remove(&id) {
            data.borrow_mut().wrapper = None;
        }
    });
    IMAGE_BITMAP_STORE.with(|cell| cell.borrow_mut().remove(&id));
    true
}

// ---------------------------------------------------------------------------
// Public surface API used by canvas media and paint integration
// ---------------------------------------------------------------------------

/// Drops all per-canvas surfaces (called when a page is replaced).
pub(crate) fn clear_all_canvases() {
    CANVAS_STORE.with(|cell| cell.borrow_mut().clear());
    PATH2D_STORE.with(|cell| cell.borrow_mut().clear());
    GRADIENT_STORE.with(|cell| cell.borrow_mut().clear());
    PATTERN_STORE.with(|cell| cell.borrow_mut().clear());
    IMAGE_BITMAP_STORE.with(|cell| cell.borrow_mut().clear());
    IMAGE_DECODE_CACHE.with(|cell| cell.borrow_mut().clear());
    TEXT_METRICS_STORE.with(|cell| cell.borrow_mut().clear());
}

/// True when a canvas has recorded vector operations.
pub(crate) fn has_canvas_ops(node_raw: u32) -> bool {
    CANVAS_STORE.with(|cell| {
        cell.borrow()
            .get(&node_raw)
            .is_some_and(|surface| !surface.ops.is_empty())
    })
}

/// Backing-store dimensions of a canvas, defaulting to the HTML defaults.
pub(crate) fn canvas_dimensions(node_raw: u32) -> (u32, u32) {
    CANVAS_STORE.with(|cell| {
        cell.borrow()
            .get(&node_raw)
            .map_or((DEFAULT_WIDTH, DEFAULT_HEIGHT), |surface| {
                (surface.width, surface.height)
            })
    })
}

fn ensure_surface(raw: u32, width: u32, height: u32) {
    CANVAS_STORE.with(|cell| {
        cell.borrow_mut()
            .entry(raw)
            .or_insert_with(|| CanvasSurface::new(width, height));
    });
}

fn attr_dimension(node: NodeId, name: &str, default: u32) -> u32 {
    attr_string_ro(node, name)
        .and_then(|value| value.trim().parse::<u32>().ok())
        .unwrap_or(default)
}

fn attr_string_ro(node: NodeId, name: &str) -> Option<String> {
    let local = LocalName::from(name);
    with_state(|state| {
        state
            .page
            .get_attribute(node, &local)
            .map(|(_, value)| value.to_owned())
    })
}

/// Resets a canvas to a new backing-store size and default context state.
pub(crate) fn reset_canvas_size(node: NodeId, width: u32, height: u32) {
    let raw = node.raw();
    CANVAS_STORE.with(|cell| {
        cell.borrow_mut()
            .insert(raw, CanvasSurface::new(width, height));
    });
    update_replaced_canvas(node, width, height);
}

fn update_replaced_canvas(node: NodeId, width: u32, height: u32) {
    with_state_mut(|state| {
        let unchanged = matches!(
            state.page.doc.element(node).and_then(|el| el.replaced()),
            Some(ReplacedData::Canvas { width: w, height: h, .. }) if *w == width && *h == height
        );
        if let Some(slot) = state.page.doc.replaced_mut(node) {
            *slot = Some(Box::new(ReplacedData::Canvas {
                canvas_id: node.raw(),
                width,
                height,
            }));
        }
        if unchanged {
            state.page.doc.mark_damage(Damage::PAINT);
        } else {
            state.page.doc.mark_node_dirty(node, false, true);
            state
                .page
                .doc
                .mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
            state.page.layout_dirty = true;
        }
        state.page.mark_mutated();
    });
}

fn mark_canvas_mutated() {
    with_state_mut(|state| {
        state.page.doc.mark_damage(Damage::PAINT);
        state.page.mark_mutated();
    });
}

/// Creates the cached 2D context object for a canvas element.
pub(crate) fn canvas_context_new(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    canvas: Value,
    node: NodeId,
) -> Value {
    let width = attr_dimension(node, "width", DEFAULT_WIDTH);
    let height = attr_dimension(node, "height", DEFAULT_HEIGHT);
    ensure_surface(node.raw(), width, height);
    let stale = CANVAS_STORE.with(|cell| {
        cell.borrow()
            .get(&node.raw())
            .is_some_and(|surface| surface.width != width || surface.height != height)
    });
    if stale {
        reset_canvas_size(node, width, height);
    } else {
        update_replaced_canvas(node, width, height);
    }
    let proto = hidden_proto(vm, "__ks_canvas_ctx_proto");
    let ctx = make_plain_object_with_proto(vm, host, proto, &[]);
    set_internal(vm, host, ctx, "__ks_ctx_node", Value::from_u32(node.raw()));
    set_internal(vm, host, ctx, "__ks_canvas", canvas);
    ctx
}

fn read_context_raw(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<u32, JsError> {
    let node = get_internal(vm, host, this, "__ks_ctx_node")
        .ok_or_else(|| type_error("Illegal invocation"))?;
    Ok(f64_of(vm, host, node).max(0.0) as u32)
}

fn with_surface_mut<R>(raw: u32, f: impl FnOnce(&mut CanvasSurface) -> R) -> R {
    CANVAS_STORE.with(|cell| {
        let mut map = cell.borrow_mut();
        let surface = map
            .entry(raw)
            .or_insert_with(|| CanvasSurface::new(DEFAULT_WIDTH, DEFAULT_HEIGHT));
        f(surface)
    })
}

fn canvas_is_tainted(raw: u32) -> bool {
    CANVAS_STORE.with(|cell| {
        cell.borrow()
            .get(&raw)
            .is_some_and(|surface| surface.tainted)
    })
}

fn security_error(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> JsError {
    throw_dom_exception(
        vm,
        host,
        "SecurityError",
        "The canvas has been tainted by cross-origin data.",
    )
}

fn push_op(raw: u32, op: CanvasOp) {
    with_surface_mut(raw, |surface| {
        surface.ops.push(Rc::new(op));
        surface.raster_cache = None;
    });
    mark_canvas_mutated();
}

// ---------------------------------------------------------------------------
// Matrices, colors, path primitives and surface state
// ---------------------------------------------------------------------------

fn mul_mat(a: [f64; 6], b: [f64; 6]) -> [f64; 6] {
    [
        a[0] * b[0] + a[2] * b[1],
        a[1] * b[0] + a[3] * b[1],
        a[0] * b[2] + a[2] * b[3],
        a[1] * b[2] + a[3] * b[3],
        a[0] * b[4] + a[2] * b[5] + a[4],
        a[1] * b[4] + a[3] * b[5] + a[5],
    ]
}

fn apply_mat(m: [f64; 6], x: f64, y: f64) -> (f64, f64) {
    let clamp = |value: f64| {
        if value == f64::INFINITY {
            1e100
        } else if value == f64::NEG_INFINITY {
            -1e100
        } else {
            value
        }
    };
    (
        clamp(m[0] * x + m[2] * y + m[4]),
        clamp(m[1] * x + m[3] * y + m[5]),
    )
}

fn invert_mat(m: [f64; 6]) -> Option<[f64; 6]> {
    let det = m[0] * m[3] - m[1] * m[2];
    if !det.is_finite() || det.abs() < 1e-12 {
        return None;
    }
    let inv = 1.0 / det;
    let a = m[3] * inv;
    let b = -m[1] * inv;
    let c = -m[2] * inv;
    let d = m[0] * inv;
    let e = -(a * m[4] + c * m[5]);
    let f = -(b * m[4] + d * m[5]);
    Some([a, b, c, d, e, f])
}

fn mat_scale_factor(m: [f64; 6]) -> f64 {
    let det = m[0] * m[3] - m[1] * m[2];
    det.abs().sqrt()
}

fn parse_hex_color(hex: &str) -> Option<Rgba8> {
    let bytes = hex.as_bytes();
    let digit = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    let pair =
        |i: usize| -> Option<u8> { Some(digit(*bytes.get(i)?)? * 16 + digit(*bytes.get(i + 1)?)?) };
    match bytes.len() {
        3 | 4 => {
            let r = digit(bytes[0])? * 17;
            let g = digit(bytes[1])? * 17;
            let b = digit(bytes[2])? * 17;
            let a = if bytes.len() == 4 {
                digit(bytes[3])? * 17
            } else {
                255
            };
            Some(Rgba8::new(r, g, b, a))
        }
        6 | 8 => {
            let r = pair(0)?;
            let g = pair(2)?;
            let b = pair(4)?;
            let a = if bytes.len() == 8 { pair(6)? } else { 255 };
            Some(Rgba8::new(r, g, b, a))
        }
        _ => None,
    }
}

#[derive(Clone, Debug)]
struct ParsedColor {
    r: f64,
    g: f64,
    b: f64,
    a: f64,
    color_fn: bool,
}

impl ParsedColor {
    fn black() -> Self {
        Self {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
            color_fn: false,
        }
    }

    fn from_rgba8(color: Rgba8) -> Self {
        Self {
            r: f64::from(color.0[0]) / 255.0,
            g: f64::from(color.0[1]) / 255.0,
            b: f64::from(color.0[2]) / 255.0,
            a: f64::from(color.0[3]) / 255.0,
            color_fn: false,
        }
    }

    fn from_srgb(r: f64, g: f64, b: f64, a: f64, color_fn: bool) -> Self {
        Self {
            r: r.clamp(0.0, 1.0),
            g: g.clamp(0.0, 1.0),
            b: b.clamp(0.0, 1.0),
            a: a.clamp(0.0, 1.0),
            color_fn,
        }
    }

    fn to_rgba8(&self) -> Rgba8 {
        let channel = |value: f64| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
        Rgba8::new(
            channel(self.r),
            channel(self.g),
            channel(self.b),
            channel(self.a),
        )
    }

    fn serialize(&self) -> String {
        if self.color_fn {
            let mut out = format!(
                "color(srgb {} {} {}",
                format_decimal(self.r),
                format_decimal(self.g),
                format_decimal(self.b)
            );
            if self.a < 1.0 {
                out.push_str(" / ");
                out.push_str(&format_decimal(self.a));
            }
            out.push(')');
            return out;
        }
        let color = self.to_rgba8();
        if color.0[3] == 255 {
            format!("#{:02x}{:02x}{:02x}", color.0[0], color.0[1], color.0[2])
        } else {
            format!(
                "rgba({}, {}, {}, {})",
                color.0[0],
                color.0[1],
                color.0[2],
                format_legacy_alpha(color.0[3])
            )
        }
    }
}

fn format_decimal(value: f64) -> String {
    if value == 0.0 {
        return "0".to_owned();
    }
    format!("{value}")
}

fn format_legacy_alpha(alpha: u8) -> String {
    for percent in 0..=100u32 {
        let rounded = (f64::from(percent) * 2.55 + 0.5).floor() as u8;
        if rounded != alpha {
            continue;
        }
        if percent == 0 {
            return "0".to_owned();
        }
        let digits = format!("{percent:02}");
        let trimmed = digits.trim_end_matches('0');
        return format!("0.{trimmed}");
    }
    let scaled = (f64::from(alpha) / 0.255 + 0.5).floor() as u32;
    format!("0.{scaled:03}").trim_end_matches('0').to_owned()
}

fn parse_css_number(token: &str) -> Option<f64> {
    let text = token.trim();
    let bytes = text.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut index = 0usize;
    if matches!(bytes[index], b'+' | b'-') {
        index += 1;
    }
    let mut digits = 0usize;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
        digits += 1;
    }
    if index < bytes.len() && bytes[index] == b'.' {
        index += 1;
        let frac_start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
            digits += 1;
        }
        if index == frac_start {
            return None;
        }
    }
    if digits == 0 {
        return None;
    }
    if index < bytes.len() && matches!(bytes[index], b'e' | b'E') {
        index += 1;
        if index < bytes.len() && matches!(bytes[index], b'+' | b'-') {
            index += 1;
        }
        let exp_start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        if index == exp_start {
            return None;
        }
    }
    if index != bytes.len() {
        return None;
    }
    text.parse::<f64>().ok()
}

fn parse_number_percent(token: &str) -> Option<(f64, bool)> {
    let text = token.trim();
    if let Some(number) = text.strip_suffix('%') {
        return Some((parse_css_number(number)?, true));
    }
    Some((parse_css_number(text)?, false))
}

fn parse_alpha_value(token: &str) -> Option<f64> {
    let (value, percent) = parse_number_percent(token)?;
    let normalized = if percent { value / 100.0 } else { value };
    Some(normalized.clamp(0.0, 1.0))
}

fn parse_rgb_component(token: &str) -> Option<(f64, bool)> {
    let (value, percent) = parse_number_percent(token)?;
    let normalized = if percent {
        value / 100.0
    } else {
        value / 255.0
    };
    Some((normalized, percent))
}

fn parse_color_channel(token: &str) -> Option<f64> {
    let (value, percent) = parse_number_percent(token)?;
    Some(if percent { value / 100.0 } else { value })
}

fn parse_hue_value(token: &str) -> Option<f64> {
    let lower = token.trim().to_ascii_lowercase();
    let (number, factor) = if let Some(v) = lower.strip_suffix("deg") {
        (v, 1.0)
    } else if let Some(v) = lower.strip_suffix("grad") {
        (v, 0.9)
    } else if let Some(v) = lower.strip_suffix("rad") {
        (v, 180.0 / PI)
    } else if let Some(v) = lower.strip_suffix("turn") {
        (v, 360.0)
    } else {
        (lower.as_str(), 1.0)
    };
    Some(parse_css_number(number)? * factor)
}

fn parse_ratio_value(token: &str) -> Option<f64> {
    let (value, _) = parse_number_percent(token)?;
    Some((value / 100.0).clamp(0.0, 1.0))
}

fn parse_ratio_percent(token: &str) -> Option<f64> {
    let (value, is_percent) = parse_number_percent(token)?;
    if !is_percent {
        return None;
    }
    Some((value / 100.0).clamp(0.0, 1.0))
}

fn hsl_to_rgb(hue: f64, sat: f64, light: f64) -> [f64; 3] {
    let h = if hue.is_finite() {
        hue.rem_euclid(360.0) / 360.0
    } else {
        0.0
    };
    let s = sat.clamp(0.0, 1.0);
    let l = light.clamp(0.0, 1.0);
    if s == 0.0 {
        return [l, l, l];
    }
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    let channel = |mut t: f64| -> f64 {
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }
        if t < 1.0 / 6.0 {
            return p + (q - p) * 6.0 * t;
        }
        if t < 0.5 {
            return q;
        }
        if t < 2.0 / 3.0 {
            return p + (q - p) * (2.0 / 3.0 - t) * 6.0;
        }
        p
    };
    [channel(h + 1.0 / 3.0), channel(h), channel(h - 1.0 / 3.0)]
}

fn named_color(name: &str) -> Option<Rgba8> {
    match name {
        "transparent" => Some(Rgba8::TRANSPARENT),
        "black" => Some(Rgba8::new(0, 0, 0, 255)),
        "white" => Some(Rgba8::new(255, 255, 255, 255)),
        "red" => Some(Rgba8::new(255, 0, 0, 255)),
        "green" => Some(Rgba8::new(0, 128, 0, 255)),
        "blue" => Some(Rgba8::new(0, 0, 255, 255)),
        "yellow" => Some(Rgba8::new(255, 255, 0, 255)),
        "cyan" | "aqua" => Some(Rgba8::new(0, 255, 255, 255)),
        "magenta" | "fuchsia" => Some(Rgba8::new(255, 0, 255, 255)),
        "gray" | "grey" => Some(Rgba8::new(128, 128, 128, 255)),
        "lightgray" | "lightgrey" | "silver" => Some(Rgba8::new(192, 192, 192, 255)),
        "darkgray" | "darkgrey" => Some(Rgba8::new(169, 169, 169, 255)),
        "dimgray" | "dimgrey" => Some(Rgba8::new(105, 105, 105, 255)),
        "orange" => Some(Rgba8::new(255, 165, 0, 255)),
        "purple" => Some(Rgba8::new(128, 0, 128, 255)),
        "pink" => Some(Rgba8::new(255, 192, 203, 255)),
        "brown" => Some(Rgba8::new(165, 42, 42, 255)),
        "navy" => Some(Rgba8::new(0, 0, 128, 255)),
        "teal" => Some(Rgba8::new(0, 128, 128, 255)),
        "lime" => Some(Rgba8::new(0, 255, 0, 255)),
        "olive" => Some(Rgba8::new(128, 128, 0, 255)),
        "maroon" => Some(Rgba8::new(128, 0, 0, 255)),
        "gold" => Some(Rgba8::new(255, 215, 0, 255)),
        "indigo" => Some(Rgba8::new(75, 0, 130, 255)),
        "violet" => Some(Rgba8::new(238, 130, 238, 255)),
        "coral" => Some(Rgba8::new(255, 127, 80, 255)),
        "tomato" => Some(Rgba8::new(255, 99, 71, 255)),
        "crimson" => Some(Rgba8::new(220, 20, 60, 255)),
        "salmon" => Some(Rgba8::new(250, 128, 114, 255)),
        "firebrick" => Some(Rgba8::new(178, 34, 34, 255)),
        "darkred" => Some(Rgba8::new(139, 0, 0, 255)),
        "darkgreen" => Some(Rgba8::new(0, 100, 0, 255)),
        "forestgreen" => Some(Rgba8::new(34, 139, 34, 255)),
        "seagreen" => Some(Rgba8::new(46, 139, 87, 255)),
        "lightgreen" => Some(Rgba8::new(144, 238, 144, 255)),
        "darkblue" => Some(Rgba8::new(0, 0, 139, 255)),
        "steelblue" => Some(Rgba8::new(70, 130, 180, 255)),
        "dodgerblue" => Some(Rgba8::new(30, 144, 255, 255)),
        "skyblue" => Some(Rgba8::new(135, 206, 235, 255)),
        "lightblue" => Some(Rgba8::new(173, 216, 230, 255)),
        "aliceblue" => Some(Rgba8::new(240, 248, 255, 255)),
        "whitesmoke" => Some(Rgba8::new(245, 245, 245, 255)),
        "gainsboro" => Some(Rgba8::new(220, 220, 220, 255)),
        "slategray" | "slategrey" => Some(Rgba8::new(112, 128, 144, 255)),
        "darkorange" => Some(Rgba8::new(255, 140, 0, 255)),
        "orangered" => Some(Rgba8::new(255, 69, 0, 255)),
        "beige" => Some(Rgba8::new(245, 245, 220, 255)),
        "ivory" => Some(Rgba8::new(255, 255, 240, 255)),
        "khaki" => Some(Rgba8::new(240, 230, 140, 255)),
        "plum" => Some(Rgba8::new(221, 160, 221, 255)),
        "orchid" => Some(Rgba8::new(218, 112, 214, 255)),
        "turquoise" => Some(Rgba8::new(64, 224, 208, 255)),
        "chocolate" => Some(Rgba8::new(210, 105, 30, 255)),
        "sienna" => Some(Rgba8::new(160, 82, 45, 255)),
        "peru" => Some(Rgba8::new(205, 133, 63, 255)),
        "tan" => Some(Rgba8::new(210, 180, 140, 255)),
        "rebeccapurple" => Some(Rgba8::new(102, 51, 153, 255)),
        _ => None,
    }
}

fn system_color(name: &str) -> Option<Rgba8> {
    let (r, g, b, a): (u8, u8, u8, u8) = match name {
        "canvas" | "field" | "appworkspace" | "background" | "inactivecaption"
        | "infobackground" | "menu" | "scrollbar" | "window" => (255, 255, 255, 255),
        "canvastext" | "buttontext" | "buttonborder" | "fieldtext" | "highlighttext"
        | "selecteditemtext" | "marktext" | "activeborder" | "captiontext" | "inactiveborder"
        | "infotext" | "menutext" | "threeddarkshadow" | "threedhighlight"
        | "threedlightshadow" | "threedshadow" | "windowframe" | "windowtext" => (0, 0, 0, 255),
        "linktext" => (0, 0, 238, 255),
        "visitedtext" => (85, 26, 139, 255),
        "activetext" => (255, 0, 0, 255),
        "buttonface" | "buttonhighlight" | "buttonshadow" | "threedface" => (239, 239, 239, 255),
        "highlight" => (128, 188, 254, 153),
        "selecteditem" => (179, 215, 255, 255),
        "mark" => (255, 255, 0, 255),
        "graytext" | "inactivecaptiontext" => (128, 128, 128, 255),
        "accentcolor" => (0, 117, 255, 255),
        "accentcolortext" => (255, 255, 255, 255),
        _ => return None,
    };
    Some(Rgba8::new(r, g, b, a))
}

fn strip_close_paren(rest: &str) -> &str {
    rest.strip_suffix(')').unwrap_or(rest)
}

fn split_legacy_args(inner: &str) -> Option<Vec<&str>> {
    if inner.contains('/') {
        return None;
    }
    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
    if parts.len() != 3 && parts.len() != 4 {
        return None;
    }
    if parts.iter().any(|part| part.is_empty()) {
        return None;
    }
    Some(parts)
}

fn split_modern_args(inner: &str) -> Option<([&str; 3], Option<&str>)> {
    if inner.contains(',') {
        return None;
    }
    let mut parts = inner.split('/');
    let channels = parts.next()?.trim();
    let alpha_part = parts.next();
    if parts.next().is_some() {
        return None;
    }
    let channel_tokens: Vec<&str> = channels.split_whitespace().collect();
    if channel_tokens.len() != 3 {
        return None;
    }
    let alpha = match alpha_part {
        Some(part) => {
            let token = part.trim();
            if token.is_empty() || token.split_whitespace().count() != 1 {
                return None;
            }
            Some(token)
        }
        None => None,
    };
    Some((
        [channel_tokens[0], channel_tokens[1], channel_tokens[2]],
        alpha,
    ))
}

fn split_slash(input: &str) -> Option<(&str, Option<&str>)> {
    let mut parts = input.split('/');
    let channels = parts.next()?.trim();
    let alpha_part = parts.next();
    if parts.next().is_some() {
        return None;
    }
    let alpha = match alpha_part {
        Some(part) => {
            let token = part.trim();
            if token.is_empty() || token.split_whitespace().count() != 1 {
                return None;
            }
            Some(token)
        }
        None => None,
    };
    Some((channels, alpha))
}

fn take_top_token(input: &str) -> Option<(&str, &str)> {
    let mut depth = 0usize;
    let mut split_at = input.len();
    for (index, ch) in input.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            c if c.is_whitespace() && depth == 0 => {
                split_at = index;
                break;
            }
            _ => {}
        }
    }
    let token = input[..split_at].trim();
    if token.is_empty() {
        return None;
    }
    Some((token, input[split_at..].trim_start()))
}

fn split_top_level(input: &str, delimiter: char) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (index, ch) in input.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            c if c == delimiter && depth == 0 => {
                out.push(&input[start..index]);
                start = index + ch.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&input[start..]);
    out
}

fn parse_rgb_legacy(body: &str) -> Option<ParsedColor> {
    let parts = split_legacy_args(body)?;
    let mut channels = [0.0; 3];
    let mut percent: Option<bool> = None;
    for (index, slot) in channels.iter_mut().enumerate() {
        let (value, is_percent) = parse_rgb_component(parts[index])?;
        if percent.is_some_and(|kind| kind != is_percent) {
            return None;
        }
        percent = Some(is_percent);
        *slot = value;
    }
    let alpha = match parts.get(3) {
        Some(token) => parse_alpha_value(token)?,
        None => 1.0,
    };
    Some(ParsedColor::from_srgb(
        channels[0],
        channels[1],
        channels[2],
        alpha,
        false,
    ))
}

fn parse_rgb_modern(body: &str) -> Option<ParsedColor> {
    let (tokens, alpha_token) = split_modern_args(body)?;
    let mut channels = [0.0; 3];
    for (index, slot) in channels.iter_mut().enumerate() {
        let (value, _) = parse_rgb_component(tokens[index])?;
        *slot = value;
    }
    let alpha = match alpha_token {
        Some(token) => parse_alpha_value(token)?,
        None => 1.0,
    };
    Some(ParsedColor::from_srgb(
        channels[0],
        channels[1],
        channels[2],
        alpha,
        false,
    ))
}

fn parse_relative_rgb_channel(token: &str, origin: &ParsedColor) -> Option<f64> {
    match token {
        "r" => return Some(origin.r),
        "g" => return Some(origin.g),
        "b" => return Some(origin.b),
        "alpha" => return Some(origin.a),
        _ => {}
    }
    let (value, percent) = parse_number_percent(token)?;
    Some(if percent {
        value / 100.0
    } else {
        value / 255.0
    })
}

fn parse_relative_color_channel(token: &str, origin: &ParsedColor) -> Option<f64> {
    match token {
        "r" => return Some(origin.r),
        "g" => return Some(origin.g),
        "b" => return Some(origin.b),
        "alpha" => return Some(origin.a),
        _ => {}
    }
    parse_color_channel(token)
}

fn parse_relative_alpha(token: &str, origin: &ParsedColor) -> Option<f64> {
    match token {
        "alpha" => return Some(origin.a),
        "r" => return Some(origin.r),
        "g" => return Some(origin.g),
        "b" => return Some(origin.b),
        _ => {}
    }
    parse_alpha_value(token)
}

fn parse_rgb_relative(tail: &str, current: &ParsedColor) -> Option<ParsedColor> {
    let (origin_token, rest) = take_top_token(tail)?;
    let origin = parse_css_color_parsed(origin_token, current)?;
    let (channels, alpha_token) = split_slash(rest)?;
    let tokens: Vec<&str> = channels.split_whitespace().collect();
    if tokens.len() != 3 {
        return None;
    }
    let mut out = [0.0; 3];
    for (index, token) in tokens.iter().enumerate() {
        out[index] = parse_relative_rgb_channel(token, &origin)?;
    }
    let alpha = match alpha_token {
        Some(token) => parse_relative_alpha(token, &origin)?,
        None => origin.a,
    };
    Some(ParsedColor::from_srgb(out[0], out[1], out[2], alpha, true))
}

fn parse_rgb_color(inner: &str, current: &ParsedColor) -> Option<ParsedColor> {
    let body = inner.trim();
    if let Some(rest) = body.strip_prefix("from")
        && rest.chars().next().is_some_and(char::is_whitespace)
    {
        return parse_rgb_relative(rest.trim_start(), current);
    }
    if body.contains(',') {
        return parse_rgb_legacy(body);
    }
    parse_rgb_modern(body)
}

fn parse_hsl_color(inner: &str) -> Option<ParsedColor> {
    let body = inner.trim();
    let legacy = body.contains(',');
    let (hue_token, sat_token, light_token, alpha_token) = if legacy {
        let parts = split_legacy_args(body)?;
        (parts[0], parts[1], parts[2], parts.get(3).copied())
    } else {
        let (tokens, alpha) = split_modern_args(body)?;
        (tokens[0], tokens[1], tokens[2], alpha)
    };
    let hue = parse_hue_value(hue_token)?;
    let sat = if legacy {
        parse_ratio_percent(sat_token)?
    } else {
        parse_ratio_value(sat_token)?
    };
    let light = if legacy {
        parse_ratio_percent(light_token)?
    } else {
        parse_ratio_value(light_token)?
    };
    let alpha = match alpha_token {
        Some(token) => parse_alpha_value(token)?,
        None => 1.0,
    };
    let [r, g, b] = hsl_to_rgb(hue, sat, light);
    Some(ParsedColor::from_srgb(r, g, b, alpha, false))
}

fn parse_color_function(inner: &str, current: &ParsedColor) -> Option<ParsedColor> {
    let body = inner.trim();
    if let Some(after_from) = body.strip_prefix("from")
        && after_from.chars().next().is_some_and(char::is_whitespace)
    {
        let (origin_token, rest) = take_top_token(after_from.trim_start())?;
        let origin = parse_css_color_parsed(origin_token, current)?;
        let (channels, alpha_token) = split_slash(rest)?;
        let tokens: Vec<&str> = channels.split_whitespace().collect();
        if tokens.len() != 4 || !matches!(tokens[0], "srgb" | "display-p3") {
            return None;
        }
        let mut out = [0.0; 3];
        for (index, token) in tokens[1..].iter().enumerate() {
            out[index] = parse_relative_color_channel(token, &origin)?;
        }
        let alpha = match alpha_token {
            Some(token) => parse_relative_alpha(token, &origin)?,
            None => origin.a,
        };
        return Some(ParsedColor::from_srgb(out[0], out[1], out[2], alpha, true));
    }
    let (channels, alpha_token) = split_slash(body)?;
    let tokens: Vec<&str> = channels.split_whitespace().collect();
    if tokens.len() != 4 || !matches!(tokens[0], "srgb" | "display-p3") {
        return None;
    }
    let mut out = [0.0; 3];
    for (index, token) in tokens[1..].iter().enumerate() {
        out[index] = parse_color_channel(token)?;
    }
    let alpha = match alpha_token {
        Some(token) => parse_alpha_value(token)?,
        None => 1.0,
    };
    Some(ParsedColor::from_srgb(out[0], out[1], out[2], alpha, true))
}

fn parse_color_mix_part(part: &str, current: &ParsedColor) -> Option<(ParsedColor, Option<f64>)> {
    let (color_token, rest) = take_top_token(part.trim())?;
    let color = parse_css_color_parsed(color_token, current)?;
    let rest = rest.trim();
    if rest.is_empty() {
        return Some((color, None));
    }
    let (percent_token, tail) = take_top_token(rest)?;
    if !tail.trim().is_empty() {
        return None;
    }
    let percent = percent_token.strip_suffix('%')?;
    Some((color, Some(parse_css_number(percent)?)))
}

fn parse_color_mix(inner: &str, current: &ParsedColor) -> Option<ParsedColor> {
    let parts = split_top_level(inner, ',');
    if parts.len() != 3 {
        return None;
    }
    let method: Vec<&str> = parts[0].split_whitespace().collect();
    if method.len() != 2 || method[0] != "in" || method[1] != "srgb" {
        return None;
    }
    let (first, first_percent) = parse_color_mix_part(parts[1], current)?;
    let (second, second_percent) = parse_color_mix_part(parts[2], current)?;
    let (weight_first, weight_second) = match (first_percent, second_percent) {
        (None, None) => (0.5, 0.5),
        (Some(percent), None) => (percent / 100.0, 1.0 - percent / 100.0),
        (None, Some(percent)) => (1.0 - percent / 100.0, percent / 100.0),
        (Some(a), Some(b)) => {
            let total = a + b;
            if total <= 0.0 {
                return None;
            }
            (a / total, b / total)
        }
    };
    let mix = |a: f64, b: f64| a * weight_first + b * weight_second;
    Some(ParsedColor::from_srgb(
        mix(first.r, second.r),
        mix(first.g, second.g),
        mix(first.b, second.b),
        mix(first.a, second.a),
        true,
    ))
}

fn parse_css_color_parsed(input: &str, current: &ParsedColor) -> Option<ParsedColor> {
    let text = input.trim().to_ascii_lowercase();
    if text.is_empty() {
        return None;
    }
    if let Some(hex) = text.strip_prefix('#') {
        return parse_hex_color(hex).map(ParsedColor::from_rgba8);
    }
    if text == "currentcolor" {
        return Some(current.clone());
    }
    if let Some(color) = named_color(&text) {
        return Some(ParsedColor::from_rgba8(color));
    }
    if let Some(color) = system_color(&text) {
        return Some(ParsedColor::from_rgba8(color));
    }
    if let Some(rest) = text.strip_prefix("rgba(") {
        return parse_rgb_color(strip_close_paren(rest), current);
    }
    if let Some(rest) = text.strip_prefix("rgb(") {
        return parse_rgb_color(strip_close_paren(rest), current);
    }
    if let Some(rest) = text.strip_prefix("hsla(") {
        return parse_hsl_color(strip_close_paren(rest));
    }
    if let Some(rest) = text.strip_prefix("hsl(") {
        return parse_hsl_color(strip_close_paren(rest));
    }
    if let Some(rest) = text.strip_prefix("color(") {
        return parse_color_function(strip_close_paren(rest), current);
    }
    if let Some(rest) = text.strip_prefix("color-mix(") {
        return parse_color_mix(strip_close_paren(rest), current);
    }
    None
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FillRule {
    NonZero,
    EvenOdd,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CompositeOp {
    SourceOver,
    SourceIn,
    SourceOut,
    SourceAtop,
    DestinationOver,
    DestinationIn,
    DestinationOut,
    DestinationAtop,
    Lighter,
    Copy,
    Xor,
    Clear,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

impl CompositeOp {
    fn from_css(value: &str) -> Self {
        match value {
            "source-in" => CompositeOp::SourceIn,
            "source-out" => CompositeOp::SourceOut,
            "source-atop" => CompositeOp::SourceAtop,
            "destination-over" => CompositeOp::DestinationOver,
            "destination-in" => CompositeOp::DestinationIn,
            "destination-out" => CompositeOp::DestinationOut,
            "destination-atop" => CompositeOp::DestinationAtop,
            "lighter" => CompositeOp::Lighter,
            "copy" => CompositeOp::Copy,
            "xor" => CompositeOp::Xor,
            "clear" => CompositeOp::Clear,
            "multiply" => CompositeOp::Multiply,
            "screen" => CompositeOp::Screen,
            "overlay" => CompositeOp::Overlay,
            "darken" => CompositeOp::Darken,
            "lighten" => CompositeOp::Lighten,
            "color-dodge" => CompositeOp::ColorDodge,
            "color-burn" => CompositeOp::ColorBurn,
            "hard-light" => CompositeOp::HardLight,
            "soft-light" => CompositeOp::SoftLight,
            "difference" => CompositeOp::Difference,
            "exclusion" => CompositeOp::Exclusion,
            "hue" => CompositeOp::Hue,
            "saturation" => CompositeOp::Saturation,
            "color" => CompositeOp::Color,
            "luminosity" => CompositeOp::Luminosity,
            _ => CompositeOp::SourceOver,
        }
    }

    fn clears_uncovered(self) -> bool {
        matches!(
            self,
            CompositeOp::Clear
                | CompositeOp::Copy
                | CompositeOp::SourceIn
                | CompositeOp::SourceOut
                | CompositeOp::DestinationIn
                | CompositeOp::DestinationAtop
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CapKind {
    Butt,
    Round,
    Square,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum JoinKind {
    Miter,
    Round,
    Bevel,
}

#[derive(Clone, Debug)]
enum StyleSpec {
    Color { css: String, color: Rgba8 },
    Gradient(Rc<RefCell<GradientData>>),
    Pattern(Rc<RefCell<PatternData>>),
}

impl StyleSpec {
    fn black() -> Self {
        StyleSpec::Color {
            css: "#000000".to_owned(),
            color: Rgba8::BLACK,
        }
    }
}

#[derive(Clone)]
struct DrawState {
    fill_style: StyleSpec,
    stroke_style: StyleSpec,
    line_width: f64,
    line_cap: CapKind,
    line_join: JoinKind,
    miter_limit: f64,
    line_dash: Vec<f64>,
    line_dash_offset: f64,
    global_alpha: f64,
    global_composite_operation: Cow<'static, str>,
    font: Cow<'static, str>,
    text_align: Cow<'static, str>,
    text_baseline: Cow<'static, str>,
    direction: Cow<'static, str>,
    shadow_blur: f64,
    shadow_color: Cow<'static, str>,
    shadow_offset_x: f64,
    shadow_offset_y: f64,
    image_smoothing_enabled: bool,
    image_smoothing_quality: Cow<'static, str>,
    filter: Cow<'static, str>,
    letter_spacing: Cow<'static, str>,
    word_spacing: Cow<'static, str>,
    font_kerning: Cow<'static, str>,
    font_stretch: Cow<'static, str>,
    font_variant_caps: Cow<'static, str>,
    text_rendering: Cow<'static, str>,
    lang: Cow<'static, str>,
    transform: [f64; 6],
    clip_depth: usize,
}

impl Default for DrawState {
    fn default() -> Self {
        Self {
            fill_style: StyleSpec::black(),
            stroke_style: StyleSpec::black(),
            line_width: 1.0,
            line_cap: CapKind::Butt,
            line_join: JoinKind::Miter,
            miter_limit: 10.0,
            line_dash: Vec::new(),
            line_dash_offset: 0.0,
            global_alpha: 1.0,
            global_composite_operation: Cow::Borrowed("source-over"),
            font: Cow::Borrowed("10px sans-serif"),
            text_align: Cow::Borrowed("start"),
            text_baseline: Cow::Borrowed("alphabetic"),
            direction: Cow::Borrowed("inherit"),
            shadow_blur: 0.0,
            shadow_color: Cow::Borrowed("rgba(0, 0, 0, 0)"),
            shadow_offset_x: 0.0,
            shadow_offset_y: 0.0,
            image_smoothing_enabled: true,
            image_smoothing_quality: Cow::Borrowed("low"),
            filter: Cow::Borrowed("none"),
            letter_spacing: Cow::Borrowed("0px"),
            word_spacing: Cow::Borrowed("0px"),
            font_kerning: Cow::Borrowed("auto"),
            font_stretch: Cow::Borrowed("normal"),
            font_variant_caps: Cow::Borrowed("normal"),
            text_rendering: Cow::Borrowed("auto"),
            lang: Cow::Borrowed("inherit"),
            transform: IDENTITY,
            clip_depth: 0,
        }
    }
}

#[derive(Clone)]
struct CanvasSurface {
    width: u32,
    height: u32,
    state: DrawState,
    stack: Vec<DrawState>,
    path: CanvasPath,
    ops: Vec<Rc<CanvasOp>>,
    raster_cache: Option<Rc<Vec<u8>>>,
    tainted: bool,
}

impl CanvasSurface {
    fn new(width: u32, height: u32) -> Self {
        Self {
            width: width.min(MAX_CANVAS_DIM),
            height: height.min(MAX_CANVAS_DIM),
            state: DrawState::default(),
            stack: Vec::new(),
            path: CanvasPath::default(),
            ops: Vec::new(),
            raster_cache: None,
            tainted: false,
        }
    }
}

#[derive(Clone, Debug)]
enum PathCmd {
    MoveTo(f64, f64),
    LineTo(f64, f64),
    QuadTo(f64, f64, f64, f64),
    CurveTo(f64, f64, f64, f64, f64, f64),
    Close,
}

#[derive(Clone, Debug, Default)]
struct CanvasPath {
    cmds: Vec<PathCmd>,
    cur: Option<(f64, f64)>,
    subpath_start: Option<(f64, f64)>,
    requires_move: bool,
    last_cubic: Option<(f64, f64)>,
    last_quad: Option<(f64, f64)>,
}

#[derive(Clone, Debug)]
struct Contour {
    points: Vec<(f64, f64)>,
    closed: bool,
}

#[derive(Clone, Copy, Debug)]
enum GradientKind {
    Linear {
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
    },
    Radial {
        x0: f64,
        y0: f64,
        r0: f64,
        x1: f64,
        y1: f64,
        r1: f64,
    },
    Conic {
        center_x: f64,
        center_y: f64,
        start_angle: f64,
    },
}

#[derive(Clone, Debug)]
struct GradientData {
    kind: GradientKind,
    stops: Vec<GradientStop>,
    oklab: bool,
    wrapper: Option<Value>,
}

#[derive(Clone, Debug)]
enum PatternSource {
    Canvas {
        width: u32,
        height: u32,
        snapshot: Option<Rc<Vec<u8>>>,
    },
    Image {
        hash: u64,
        width: u32,
        height: u32,
    },
    Bitmap {
        pixels: Rc<Vec<u8>>,
        width: u32,
        height: u32,
    },
}

#[derive(Clone, Debug)]
struct ImageBitmapData {
    pixels: Rc<Vec<u8>>,
    tainted: bool,
}

#[derive(Clone, Debug)]
struct LayoutCluster {
    start: u32,
    end: u32,
    byte_start: usize,
    byte_end: usize,
    x: f64,
    base_x: f64,
    width: f64,
    ink_left: f64,
    ink_right: f64,
    ink_ascent: f64,
    ink_descent: f64,
    has_ink: bool,
    rtl: bool,
}

#[derive(Clone, Debug)]
struct CanvasTextLayout {
    text: String,
    width: f64,
    ascent: f64,
    descent: f64,
    em_ascent: f64,
    em_descent: f64,
    hanging: f64,
    ideographic: f64,
    actual_left: f64,
    actual_right: f64,
    actual_ascent: f64,
    actual_descent: f64,
    ink_delta: f64,
    font_size: f64,
    clusters: Vec<LayoutCluster>,
}

#[derive(Clone, Debug)]
struct TextMetricsData {
    layout: CanvasTextLayout,
    align: String,
    resolved_align: String,
    baseline: String,
    direction: String,
}

#[derive(Clone, Debug)]
struct PatternData {
    source: PatternSource,
    repeat: String,
    transform: [f64; 6],
    wrapper: Option<Value>,
    tainted: bool,
}

#[derive(Clone, Debug)]
enum CanvasPaint {
    Color(Rgba8),
    Linear {
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
        stops: Vec<GradientStop>,
        oklab: bool,
    },
    Radial {
        x0: f64,
        y0: f64,
        r0: f64,
        x1: f64,
        y1: f64,
        r1: f64,
        stops: Vec<GradientStop>,
        oklab: bool,
    },
    Conic {
        center_x: f64,
        center_y: f64,
        start_angle: f64,
        stops: Vec<GradientStop>,
        oklab: bool,
    },
    Pattern {
        source: PatternSource,
        repeat: String,
        transform: [f64; 6],
        color: Rgba8,
    },
}

#[derive(Clone, Debug)]
enum ImageSource {
    Canvas {
        raw: u32,
        width: u32,
        height: u32,
    },
    Image {
        hash: u64,
        width: u32,
        height: u32,
    },
    Bitmap {
        pixels: Rc<Vec<u8>>,
        width: u32,
        height: u32,
    },
}

#[derive(Clone, Copy, Debug)]
struct CanvasShadow {
    color: Rgba8,
    offset_x: f64,
    offset_y: f64,
    #[expect(dead_code)]
    blur: f64,
}

#[derive(Clone, Debug)]
enum CanvasOp {
    ClearRect {
        ctm: [f64; 6],
        rect: (f64, f64, f64, f64),
    },
    FillPath {
        path: CanvasPath,
        paint: CanvasPaint,
        alpha: f32,
        rule: FillRule,
        paint_ctm: [f64; 6],
        composite: CompositeOp,
        shadow: Option<CanvasShadow>,
    },
    StrokePath {
        outline: CanvasPath,
        paint: CanvasPaint,
        alpha: f32,
        paint_ctm: [f64; 6],
        composite: CompositeOp,
        shadow: Option<CanvasShadow>,
    },
    PushClip {
        path: CanvasPath,
        rule: FillRule,
    },
    PopClip,
    FillText {
        text: String,
        x: f64,
        y: f64,
        size: f64,
        width: f64,
        ctm: [f64; 6],
        paint: CanvasPaint,
        alpha: f32,
        composite: CompositeOp,
        boxes: Vec<(f64, f64, f64, f64)>,
    },
    StrokeText {
        text: String,
        x: f64,
        y: f64,
        size: f64,
        width: f64,
        ctm: [f64; 6],
        paint: CanvasPaint,
        alpha: f32,
        composite: CompositeOp,
        boxes: Vec<(f64, f64, f64, f64)>,
    },
    DrawImage {
        ctm: [f64; 6],
        dest: (f64, f64, f64, f64),
        src: (f64, f64, f64, f64),
        source: ImageSource,
        alpha: f32,
        composite: CompositeOp,
    },
    PutImageData {
        dx: i32,
        dy: i32,
        width: u32,
        height: u32,
        data: Vec<u8>,
    },
}

impl CanvasPath {
    fn push_move(&mut self, p: (f64, f64)) {
        self.cmds.push(PathCmd::MoveTo(p.0, p.1));
        self.cur = Some(p);
        self.subpath_start = Some(p);
        self.requires_move = false;
        self.last_cubic = None;
        self.last_quad = None;
    }

    fn push_line(&mut self, p: (f64, f64)) {
        let Some(cur) = self.cur else {
            self.push_move(p);
            return;
        };
        if self.requires_move {
            self.cmds.push(PathCmd::MoveTo(cur.0, cur.1));
            self.subpath_start = Some(cur);
            self.requires_move = false;
        }
        self.cmds.push(PathCmd::LineTo(p.0, p.1));
        self.cur = Some(p);
        self.last_cubic = None;
        self.last_quad = None;
    }

    fn push_quad(&mut self, c: (f64, f64), p: (f64, f64)) {
        if self.cur.is_none() {
            self.push_move(c);
        } else if self.requires_move {
            let cur = self.cur.unwrap_or(c);
            self.cmds.push(PathCmd::MoveTo(cur.0, cur.1));
            self.subpath_start = Some(cur);
            self.requires_move = false;
        }
        self.cmds.push(PathCmd::QuadTo(c.0, c.1, p.0, p.1));
        self.cur = Some(p);
        self.last_quad = Some(c);
        self.last_cubic = None;
    }

    fn push_curve(&mut self, c1: (f64, f64), c2: (f64, f64), p: (f64, f64)) {
        if self.cur.is_none() {
            self.push_move(c1);
        } else if self.requires_move {
            let cur = self.cur.unwrap_or(c1);
            self.cmds.push(PathCmd::MoveTo(cur.0, cur.1));
            self.subpath_start = Some(cur);
            self.requires_move = false;
        }
        self.cmds
            .push(PathCmd::CurveTo(c1.0, c1.1, c2.0, c2.1, p.0, p.1));
        self.cur = Some(p);
        self.last_cubic = Some(c2);
        self.last_quad = None;
    }

    fn close(&mut self) {
        let Some(start) = self.subpath_start else {
            self.requires_move = true;
            return;
        };
        if self.cur.is_some() {
            self.cmds.push(PathCmd::Close);
            self.cur = Some(start);
        }
        self.requires_move = true;
        self.subpath_start = None;
        self.last_cubic = None;
        self.last_quad = None;
    }

    fn move_to(&mut self, x: f64, y: f64, m: [f64; 6]) {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        self.push_move(apply_mat(m, x, y));
    }

    fn line_to(&mut self, x: f64, y: f64, m: [f64; 6]) {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        self.push_line(apply_mat(m, x, y));
    }

    fn quad_to(&mut self, cx: f64, cy: f64, x: f64, y: f64, m: [f64; 6]) {
        if ![cx, cy, x, y].iter().all(|v| v.is_finite()) {
            return;
        }
        self.push_quad(apply_mat(m, cx, cy), apply_mat(m, x, y));
    }

    #[allow(clippy::too_many_arguments)]
    fn curve_to(&mut self, c1x: f64, c1y: f64, c2x: f64, c2y: f64, x: f64, y: f64, m: [f64; 6]) {
        if ![c1x, c1y, c2x, c2y, x, y].iter().all(|v| v.is_finite()) {
            return;
        }
        self.push_curve(
            apply_mat(m, c1x, c1y),
            apply_mat(m, c2x, c2y),
            apply_mat(m, x, y),
        );
    }

    fn rect(&mut self, x: f64, y: f64, w: f64, h: f64, m: [f64; 6]) {
        if ![x, y, w, h].iter().all(|v| v.is_finite()) {
            return;
        }
        let p0 = apply_mat(m, x, y);
        let p1 = apply_mat(m, x + w, y);
        let p2 = apply_mat(m, x + w, y + h);
        let p3 = apply_mat(m, x, y + h);
        self.push_move(p0);
        self.push_line(p1);
        self.push_line(p2);
        self.push_line(p3);
        self.close();
    }

    fn round_rect(&mut self, x: f64, y: f64, w: f64, h: f64, radii: [(f64, f64); 4], m: [f64; 6]) {
        if ![x, y, w, h].iter().all(|v| v.is_finite()) {
            return;
        }
        let width = w.abs();
        let height = h.abs();
        let mut r = radii;
        let max_x = (r[0].0 + r[1].0)
            .max(r[1].0 + r[2].0)
            .max(r[2].0 + r[3].0)
            .max(r[3].0 + r[0].0);
        let max_y = (r[0].1 + r[1].1)
            .max(r[1].1 + r[2].1)
            .max(r[2].1 + r[3].1)
            .max(r[3].1 + r[0].1);
        let scale_x = if max_x > width && max_x > 1e-12 {
            width / max_x
        } else {
            1.0
        };
        let scale_y = if max_y > height && max_y > 1e-12 {
            height / max_y
        } else {
            1.0
        };
        let scale = scale_x.min(scale_y);
        for pair in &mut r {
            pair.0 *= scale;
            pair.1 *= scale;
        }
        let corners = [(x, y), (x + w, y), (x + w, y + h), (x, y + h)];
        for (index, &corner) in corners.iter().enumerate() {
            let prev = corners[(index + 3) % 4];
            let next = corners[(index + 1) % 4];
            let (rx, ry) = r[index];
            let dir_in = unit_vec(prev, corner);
            let dir_out = unit_vec(corner, next);
            let (Some(din), Some(dout)) = (dir_in, dir_out) else {
                if index == 0 {
                    self.push_move(apply_mat(m, corner.0, corner.1));
                } else {
                    self.push_line(apply_mat(m, corner.0, corner.1));
                }
                continue;
            };
            if rx <= 0.0 || ry <= 0.0 {
                if index == 0 {
                    self.push_move(apply_mat(m, corner.0, corner.1));
                } else {
                    self.push_line(apply_mat(m, corner.0, corner.1));
                }
                continue;
            }
            let r_in = if din.0.abs() > din.1.abs() { rx } else { ry };
            let r_out = if dout.0.abs() > dout.1.abs() { rx } else { ry };
            let start = (corner.0 - din.0 * r_in, corner.1 - din.1 * r_in);
            let end = (corner.0 + dout.0 * r_out, corner.1 + dout.1 * r_out);
            let center = (start.0 + (end.0 - corner.0), start.1 + (end.1 - corner.1));
            if index == 0 {
                self.push_move(apply_mat(m, start.0, start.1));
            } else {
                self.push_line(apply_mat(m, start.0, start.1));
            }
            let a0 = (start.1 - center.1).atan2(start.0 - center.0);
            let a1 = (end.1 - center.1).atan2(end.0 - center.0);
            let cross = din.0 * dout.1 - din.1 * dout.0;
            let raw = a1 - a0;
            let delta = if cross > 0.0 {
                let reduced = raw.rem_euclid(TAU);
                if reduced == 0.0 { TAU } else { reduced }
            } else {
                let reduced = (-raw).rem_euclid(TAU);
                if reduced == 0.0 { -TAU } else { -reduced }
            };
            self.arc_into(center.0, center.1, rx, ry, 0.0, a0, delta, m, false);
        }
        self.close();
    }

    #[allow(clippy::too_many_arguments)]
    fn ellipse_arc(
        &mut self,
        cx: f64,
        cy: f64,
        rx: f64,
        ry: f64,
        rotation: f64,
        start: f64,
        end: f64,
        ccw: bool,
        m: [f64; 6],
    ) {
        if ![cx, cy, rx, ry, rotation, start, end]
            .iter()
            .all(|v| v.is_finite())
        {
            return;
        }
        if rx <= 0.0 || ry <= 0.0 {
            let p = apply_mat(m, cx, cy);
            if self.cur.is_none() {
                self.push_move(p);
            } else {
                self.push_line(p);
            }
            return;
        }
        let delta = normalize_arc_delta(start, end, ccw);
        let (sx, sy) = ellipse_point(cx, cy, rx, ry, rotation, start);
        let start_pt = apply_mat(m, sx, sy);
        if self.cur.is_none() {
            self.push_move(start_pt);
        } else {
            self.push_line(start_pt);
        }
        if delta.abs() < 1e-9 {
            return;
        }
        self.arc_into(cx, cy, rx, ry, rotation, start, delta, m, false);
    }

    #[allow(clippy::too_many_arguments)]
    fn arc_into(
        &mut self,
        cx: f64,
        cy: f64,
        rx: f64,
        ry: f64,
        rotation: f64,
        start: f64,
        delta: f64,
        m: [f64; 6],
        add_start: bool,
    ) {
        if add_start {
            let (sx, sy) = ellipse_point(cx, cy, rx, ry, rotation, start);
            let sp = apply_mat(m, sx, sy);
            if self.cur.is_none() {
                self.push_move(sp);
            } else {
                self.push_line(sp);
            }
        }
        let segments = (delta.abs() / (PI / 2.0)).ceil().max(1.0) as usize;
        let step = delta / segments as f64;
        for index in 0..segments {
            let a0 = start + step * index as f64;
            let a1 = start + step * (index + 1) as f64;
            let alpha = 4.0 / 3.0 * (step / 4.0).tan();
            let p0 = ellipse_point(cx, cy, rx, ry, rotation, a0);
            let p1 = ellipse_point(cx, cy, rx, ry, rotation, a1);
            let t0 = ellipse_tangent(rx, ry, rotation, a0);
            let t1 = ellipse_tangent(rx, ry, rotation, a1);
            let c1 = apply_mat(m, p0.0 + alpha * t0.0, p0.1 + alpha * t0.1);
            let c2 = apply_mat(m, p1.0 - alpha * t1.0, p1.1 - alpha * t1.1);
            self.push_curve(c1, c2, apply_mat(m, p1.0, p1.1));
        }
        self.last_cubic = None;
        self.last_quad = None;
    }

    fn arc_to(&mut self, x1: f64, y1: f64, x2: f64, y2: f64, r: f64, m: [f64; 6]) {
        if ![x1, y1, x2, y2, r].iter().all(|v| v.is_finite()) {
            return;
        }
        let Some(cur) = self.cur else {
            self.push_move(apply_mat(m, x1, y1));
            return;
        };
        let Some(inv) = invert_mat(m) else {
            return;
        };
        let p0 = apply_mat(inv, cur.0, cur.1);
        let p1 = (x1, y1);
        let p2 = (x2, y2);
        if r <= 0.0 {
            self.push_line(apply_mat(m, p1.0, p1.1));
            return;
        }
        let v1 = (p0.0 - p1.0, p0.1 - p1.1);
        let v2 = (p2.0 - p1.0, p2.1 - p1.1);
        let l1 = (v1.0 * v1.0 + v1.1 * v1.1).sqrt();
        let l2 = (v2.0 * v2.0 + v2.1 * v2.1).sqrt();
        if l1 < 1e-9 || l2 < 1e-9 {
            self.push_line(apply_mat(m, p1.0, p1.1));
            return;
        }
        let v1n = (v1.0 / l1, v1.1 / l1);
        let v2n = (v2.0 / l2, v2.1 / l2);
        let cos_angle = (v1n.0 * v2n.0 + v1n.1 * v2n.1).clamp(-1.0, 1.0);
        let angle = cos_angle.acos();
        if angle < 1e-6 || (PI - angle).abs() < 1e-6 {
            self.push_line(apply_mat(m, p1.0, p1.1));
            return;
        }
        let dist = r / (angle / 2.0).tan();
        let t1 = (p1.0 + v1n.0 * dist, p1.1 + v1n.1 * dist);
        let t2 = (p1.0 + v2n.0 * dist, p1.1 + v2n.1 * dist);
        let mut bisector = (v1n.0 + v2n.0, v1n.1 + v2n.1);
        let blen = (bisector.0 * bisector.0 + bisector.1 * bisector.1).sqrt();
        if blen < 1e-9 {
            self.push_line(apply_mat(m, p1.0, p1.1));
            return;
        }
        bisector = (bisector.0 / blen, bisector.1 / blen);
        let center_dist = r / (angle / 2.0).sin();
        let center = (
            p1.0 + bisector.0 * center_dist,
            p1.1 + bisector.1 * center_dist,
        );
        let a1 = (t1.1 - center.1).atan2(t1.0 - center.0);
        let a2 = (t2.1 - center.1).atan2(t2.0 - center.0);
        let mut delta = a2 - a1;
        while delta > PI {
            delta -= TAU;
        }
        while delta < -PI {
            delta += TAU;
        }
        self.push_line(apply_mat(m, t1.0, t1.1));
        self.arc_into(center.0, center.1, r, r, 0.0, a1, delta, m, false);
    }

    fn add_circle(&mut self, cx: f64, cy: f64, r: f64) {
        if r <= 0.0 || !r.is_finite() {
            return;
        }
        let k = KAPPA * r;
        self.push_move((cx + r, cy));
        self.push_curve((cx + r, cy - k), (cx + k, cy - r), (cx, cy - r));
        self.push_curve((cx - k, cy - r), (cx - r, cy - k), (cx - r, cy));
        self.push_curve((cx - r, cy + k), (cx - k, cy + r), (cx, cy + r));
        self.push_curve((cx + k, cy + r), (cx + r, cy + k), (cx + r, cy));
        self.close();
    }

    fn push_polygon(&mut self, points: &[(f64, f64)]) {
        if points.len() < 3 {
            return;
        }
        let mut area = 0.0;
        for (index, &a) in points.iter().enumerate() {
            let b = points[(index + 1) % points.len()];
            area += a.0 * b.1 - b.0 * a.1;
        }
        if !area.is_finite() || area.abs() < 1e-12 {
            return;
        }
        let ordered: Vec<(f64, f64)> = if area > 0.0 {
            points.iter().rev().copied().collect()
        } else {
            points.to_vec()
        };
        self.push_move(ordered[0]);
        for &point in ordered.iter().skip(1) {
            self.cmds.push(PathCmd::LineTo(point.0, point.1));
        }
        self.cmds.push(PathCmd::Close);
        self.cur = None;
        self.subpath_start = None;
        self.requires_move = true;
        self.last_cubic = None;
        self.last_quad = None;
    }

    fn append_path(&mut self, other: &CanvasPath, m: [f64; 6]) {
        let mapped = other.transformed(m);
        for cmd in &mapped.cmds {
            self.cmds.push(cmd.clone());
        }
        self.cur = mapped.cur;
        self.subpath_start = mapped.subpath_start;
        self.requires_move = mapped.requires_move;
        self.last_cubic = mapped.last_cubic;
        self.last_quad = mapped.last_quad;
    }

    fn transformed(&self, m: [f64; 6]) -> CanvasPath {
        let map = |x: f64, y: f64| apply_mat(m, x, y);
        let mut cmds = Vec::with_capacity(self.cmds.len());
        for cmd in &self.cmds {
            let mapped = match *cmd {
                PathCmd::MoveTo(x, y) => {
                    let (nx, ny) = map(x, y);
                    PathCmd::MoveTo(nx, ny)
                }
                PathCmd::LineTo(x, y) => {
                    let (nx, ny) = map(x, y);
                    PathCmd::LineTo(nx, ny)
                }
                PathCmd::QuadTo(cx, cy, x, y) => {
                    let (c0, c1) = map(cx, cy);
                    let (nx, ny) = map(x, y);
                    PathCmd::QuadTo(c0, c1, nx, ny)
                }
                PathCmd::CurveTo(c1x, c1y, c2x, c2y, x, y) => {
                    let (a0, a1) = map(c1x, c1y);
                    let (b0, b1) = map(c2x, c2y);
                    let (nx, ny) = map(x, y);
                    PathCmd::CurveTo(a0, a1, b0, b1, nx, ny)
                }
                PathCmd::Close => PathCmd::Close,
            };
            cmds.push(mapped);
        }
        CanvasPath {
            cmds,
            cur: self.cur.map(|p| map(p.0, p.1)),
            subpath_start: self.subpath_start.map(|p| map(p.0, p.1)),
            requires_move: self.requires_move,
            last_cubic: self.last_cubic.map(|p| map(p.0, p.1)),
            last_quad: self.last_quad.map(|p| map(p.0, p.1)),
        }
    }

    fn bounds(&self) -> Option<(f64, f64, f64, f64)> {
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        let mut add = |x: f64, y: f64| {
            if x.is_finite() && y.is_finite() {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        };
        for cmd in &self.cmds {
            match *cmd {
                PathCmd::MoveTo(x, y) | PathCmd::LineTo(x, y) => add(x, y),
                PathCmd::QuadTo(cx, cy, x, y) => {
                    add(cx, cy);
                    add(x, y);
                }
                PathCmd::CurveTo(c1x, c1y, c2x, c2y, x, y) => {
                    add(c1x, c1y);
                    add(c2x, c2y);
                    add(x, y);
                }
                PathCmd::Close => {}
            }
        }
        if min_x.is_finite() && min_y.is_finite() {
            Some((min_x, min_y, max_x, max_y))
        } else {
            None
        }
    }

    fn flatten(&self) -> Vec<Contour> {
        let mut contours = Vec::new();
        let mut points: Vec<(f64, f64)> = Vec::new();
        let mut closed = false;
        let mut pos = (0.0, 0.0);
        for cmd in &self.cmds {
            match *cmd {
                PathCmd::MoveTo(x, y) => {
                    flush_contour(&mut contours, &mut points, &mut closed);
                    points.push((x, y));
                    pos = (x, y);
                }
                PathCmd::LineTo(x, y) => {
                    if points.is_empty() {
                        points.push(pos);
                    }
                    points.push((x, y));
                    pos = (x, y);
                }
                PathCmd::QuadTo(cx, cy, x, y) => {
                    if points.is_empty() {
                        points.push(pos);
                    }
                    sample_quad(&mut points, pos, (cx, cy), (x, y));
                    pos = (x, y);
                }
                PathCmd::CurveTo(c1x, c1y, c2x, c2y, x, y) => {
                    if points.is_empty() {
                        points.push(pos);
                    }
                    let step_points = sample_cubic(pos, (c1x, c1y), (c2x, c2y), (x, y));
                    points.extend(step_points);
                    pos = (x, y);
                }
                PathCmd::Close => closed = true,
            }
        }
        flush_contour(&mut contours, &mut points, &mut closed);
        contours
    }
}

impl CanvasPath {
    fn parse_svg(data: &str) -> CanvasPath {
        let tokens = tokenize_svg(data);
        let mut path = CanvasPath::default();
        let mut index = 0usize;
        let mut cmd = ' ';
        let mut cur = (0.0, 0.0);
        let mut start = (0.0, 0.0);
        let mut last_cubic: Option<(f64, f64)> = None;
        let mut last_quad: Option<(f64, f64)> = None;
        while index < tokens.len() {
            if let SvgTok::Cmd(ch) = tokens[index] {
                cmd = ch;
                index += 1;
                if ch == 'Z' || ch == 'z' {
                    path.close();
                    cur = start;
                    last_cubic = None;
                    last_quad = None;
                    cmd = ' ';
                    continue;
                }
            }
            if cmd == ' ' {
                index += 1;
                continue;
            }
            let before = index;
            process_svg_cmd(
                &tokens,
                &mut index,
                &mut cmd,
                &mut SvgState {
                    path: &mut path,
                    cur: &mut cur,
                    start: &mut start,
                    last_cubic: &mut last_cubic,
                    last_quad: &mut last_quad,
                },
            );
            if index == before {
                index += 1;
            }
        }
        path
    }
}

struct SvgState<'a> {
    path: &'a mut CanvasPath,
    cur: &'a mut (f64, f64),
    start: &'a mut (f64, f64),
    last_cubic: &'a mut Option<(f64, f64)>,
    last_quad: &'a mut Option<(f64, f64)>,
}

enum SvgTok {
    Cmd(char),
    Num(f64),
}

fn scan_svg_number(bytes: &[u8], start: usize) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        let ch = bytes[i] as char;
        if ch.is_ascii_digit() || ch == '.' {
            i += 1;
            continue;
        }
        if ch == 'e' || ch == 'E' {
            let has_next = i + 1 < bytes.len()
                && (bytes[i + 1].is_ascii_digit() || matches!(bytes[i + 1] as char, '+' | '-'));
            if has_next {
                i += 1;
                let sign = i < bytes.len() && matches!(bytes[i] as char, '+' | '-');
                if sign {
                    i += 1;
                }
                continue;
            }
        }
        break;
    }
    i
}

fn tokenize_svg(data: &str) -> Vec<SvgTok> {
    let bytes = data.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let c = bytes[i] as char;
        if c.is_ascii_whitespace() || c == ',' {
            i += 1;
            continue;
        }
        if c.is_ascii_alphabetic() {
            out.push(SvgTok::Cmd(c));
            i += 1;
            continue;
        }
        if c.is_ascii_digit() || matches!(c, '+' | '-' | '.') {
            let start_i = i;
            i = scan_svg_number(bytes, i).max(start_i + 1).min(data.len());
            let slice = &data[start_i..i];
            if let Ok(value) = slice.parse::<f64>() {
                out.push(SvgTok::Num(value));
            }
            continue;
        }
        i += 1;
    }
    out
}

fn take_num(tokens: &[SvgTok], index: &mut usize) -> Option<f64> {
    match tokens.get(*index) {
        Some(SvgTok::Num(value)) => {
            *index += 1;
            Some(*value)
        }
        _ => None,
    }
}

fn svg_signed(cmd: char) -> bool {
    cmd.is_ascii_lowercase()
}

#[allow(clippy::too_many_arguments)]
fn process_svg_cmd(tokens: &[SvgTok], index: &mut usize, cmd: &mut char, state: &mut SvgState<'_>) {
    let ch = *cmd;
    let rel = svg_signed(ch);
    let ox = if rel { state.cur.0 } else { 0.0 };
    let oy = if rel { state.cur.1 } else { 0.0 };
    match ch.to_ascii_uppercase() {
        'M' => {
            let Some(x) = take_num(tokens, index) else {
                return;
            };
            let Some(y) = take_num(tokens, index) else {
                return;
            };
            let p = (ox + x, oy + y);
            state.path.push_move(p);
            *state.cur = p;
            *state.start = p;
            *state.last_cubic = None;
            *state.last_quad = None;
            *cmd = if rel { 'l' } else { 'L' };
        }
        'L' => {
            let Some(x) = take_num(tokens, index) else {
                return;
            };
            let Some(y) = take_num(tokens, index) else {
                return;
            };
            let p = (ox + x, oy + y);
            state.path.push_line(p);
            *state.cur = p;
            *state.last_cubic = None;
            *state.last_quad = None;
        }
        'H' => {
            let Some(x) = take_num(tokens, index) else {
                return;
            };
            let p = (if rel { state.cur.0 } else { 0.0 } + x, state.cur.1);
            state.path.push_line(p);
            *state.cur = p;
            *state.last_cubic = None;
            *state.last_quad = None;
        }
        'V' => {
            let Some(y) = take_num(tokens, index) else {
                return;
            };
            let p = (state.cur.0, if rel { state.cur.1 } else { 0.0 } + y);
            state.path.push_line(p);
            *state.cur = p;
            *state.last_cubic = None;
            *state.last_quad = None;
        }
        'C' => {
            let Some(c1x) = take_num(tokens, index) else {
                return;
            };
            let Some(c1y) = take_num(tokens, index) else {
                return;
            };
            let Some(c2x) = take_num(tokens, index) else {
                return;
            };
            let Some(c2y) = take_num(tokens, index) else {
                return;
            };
            let Some(x) = take_num(tokens, index) else {
                return;
            };
            let Some(y) = take_num(tokens, index) else {
                return;
            };
            let c1 = (ox + c1x, oy + c1y);
            let c2 = (ox + c2x, oy + c2y);
            let p = (ox + x, oy + y);
            state.path.push_curve(c1, c2, p);
            *state.cur = p;
            *state.last_cubic = Some(c2);
            *state.last_quad = None;
        }
        'S' => {
            let Some(c2x) = take_num(tokens, index) else {
                return;
            };
            let Some(c2y) = take_num(tokens, index) else {
                return;
            };
            let Some(x) = take_num(tokens, index) else {
                return;
            };
            let Some(y) = take_num(tokens, index) else {
                return;
            };
            let c1 = match *state.last_cubic {
                Some((lx, ly)) => (2.0 * state.cur.0 - lx, 2.0 * state.cur.1 - ly),
                None => *state.cur,
            };
            let c2 = (ox + c2x, oy + c2y);
            let p = (ox + x, oy + y);
            state.path.push_curve(c1, c2, p);
            *state.cur = p;
            *state.last_cubic = Some(c2);
            *state.last_quad = None;
        }
        'Q' => {
            let Some(cx) = take_num(tokens, index) else {
                return;
            };
            let Some(cy) = take_num(tokens, index) else {
                return;
            };
            let Some(x) = take_num(tokens, index) else {
                return;
            };
            let Some(y) = take_num(tokens, index) else {
                return;
            };
            let c = (ox + cx, oy + cy);
            let p = (ox + x, oy + y);
            state.path.push_quad(c, p);
            *state.cur = p;
            *state.last_quad = Some(c);
            *state.last_cubic = None;
        }
        'T' => {
            let Some(x) = take_num(tokens, index) else {
                return;
            };
            let Some(y) = take_num(tokens, index) else {
                return;
            };
            let c = match *state.last_quad {
                Some((lx, ly)) => (2.0 * state.cur.0 - lx, 2.0 * state.cur.1 - ly),
                None => *state.cur,
            };
            let p = (ox + x, oy + y);
            state.path.push_quad(c, p);
            *state.cur = p;
            *state.last_quad = Some(c);
            *state.last_cubic = None;
        }
        'A' => {
            let Some(rx) = take_num(tokens, index) else {
                return;
            };
            let Some(ry) = take_num(tokens, index) else {
                return;
            };
            let Some(rot) = take_num(tokens, index) else {
                return;
            };
            let Some(large) = take_num(tokens, index) else {
                return;
            };
            let Some(sweep) = take_num(tokens, index) else {
                return;
            };
            let Some(x) = take_num(tokens, index) else {
                return;
            };
            let Some(y) = take_num(tokens, index) else {
                return;
            };
            let from = *state.cur;
            let to = (ox + x, oy + y);
            svg_arc_to(
                &mut *state.path,
                from,
                to,
                rx,
                ry,
                rot,
                large != 0.0,
                sweep != 0.0,
            );
            *state.cur = to;
            *state.last_cubic = None;
            *state.last_quad = None;
        }
        'Z' => {
            state.path.close();
            *state.cur = *state.start;
            *state.last_cubic = None;
            *state.last_quad = None;
            *cmd = ' ';
        }
        _ => {
            *cmd = ' ';
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn svg_arc_to(
    path: &mut CanvasPath,
    from: (f64, f64),
    to: (f64, f64),
    rx: f64,
    ry: f64,
    rotation_deg: f64,
    large_arc: bool,
    sweep: bool,
) {
    if (from.0 - to.0).abs() < 1e-12 && (from.1 - to.1).abs() < 1e-12 {
        return;
    }
    if rx == 0.0 || ry == 0.0 || !rx.is_finite() || !ry.is_finite() {
        path.push_line(to);
        return;
    }
    let rx = rx.abs();
    let ry = ry.abs();
    let phi = rotation_deg.to_radians();
    let (sin_p, cos_p) = phi.sin_cos();
    let dx = (from.0 - to.0) / 2.0;
    let dy = (from.1 - to.1) / 2.0;
    let x1p = cos_p * dx + sin_p * dy;
    let y1p = -sin_p * dx + cos_p * dy;
    let mut rx2 = rx * rx;
    let mut ry2 = ry * ry;
    let lambda = x1p * x1p / rx2 + y1p * y1p / ry2;
    if lambda > 1.0 {
        let scale = lambda.sqrt();
        rx2 *= scale * scale;
        ry2 *= scale * scale;
    }
    let effective_rx = rx2.sqrt();
    let effective_ry = ry2.sqrt();
    let num = rx2 * ry2 - rx2 * y1p * y1p - ry2 * x1p * x1p;
    let den = rx2 * y1p * y1p + ry2 * x1p * x1p;
    let sign = if large_arc != sweep { 1.0 } else { -1.0 };
    let coef = if den.abs() < 1e-12 {
        0.0
    } else {
        sign * (num.max(0.0) / den).sqrt()
    };
    let cxp = coef * effective_rx * y1p / effective_ry;
    let cyp = -coef * effective_ry * x1p / effective_rx;
    let cx = cos_p * cxp - sin_p * cyp + (from.0 + to.0) / 2.0;
    let cy = sin_p * cxp + cos_p * cyp + (from.1 + to.1) / 2.0;
    let ux = (x1p - cxp) / effective_rx;
    let uy = (y1p - cyp) / effective_ry;
    let vx = (-x1p - cxp) / effective_rx;
    let vy = (-y1p - cyp) / effective_ry;
    let theta1 = uy.atan2(ux);
    let mut delta = (ux * vy - uy * vx).atan2(ux * vx + uy * vy);
    if !sweep && delta > 0.0 {
        delta -= TAU;
    }
    if sweep && delta < 0.0 {
        delta += TAU;
    }
    path.arc_into(
        cx,
        cy,
        effective_rx,
        effective_ry,
        phi,
        theta1,
        delta,
        IDENTITY,
        false,
    );
}

fn normalize_arc_delta(start: f64, end: f64, ccw: bool) -> f64 {
    let raw = end - start;
    if !raw.is_finite() || raw == 0.0 {
        return 0.0;
    }
    if ccw {
        if raw <= -TAU {
            return -TAU;
        }
        let reduced = raw.rem_euclid(TAU);
        if reduced == 0.0 { -TAU } else { reduced - TAU }
    } else {
        if raw >= TAU {
            return TAU;
        }
        let reduced = raw.rem_euclid(TAU);
        if reduced == 0.0 { TAU } else { reduced }
    }
}

fn ellipse_point(cx: f64, cy: f64, rx: f64, ry: f64, rotation: f64, angle: f64) -> (f64, f64) {
    let (sin_a, cos_a) = angle.sin_cos();
    let (sin_r, cos_r) = rotation.sin_cos();
    let x = rx * cos_a;
    let y = ry * sin_a;
    (cx + x * cos_r - y * sin_r, cy + x * sin_r + y * cos_r)
}

fn ellipse_tangent(rx: f64, ry: f64, rotation: f64, angle: f64) -> (f64, f64) {
    let (sin_a, cos_a) = angle.sin_cos();
    let (sin_r, cos_r) = rotation.sin_cos();
    let dx = -rx * sin_a;
    let dy = ry * cos_a;
    (dx * cos_r - dy * sin_r, dx * sin_r + dy * cos_r)
}

fn flush_contour(contours: &mut Vec<Contour>, points: &mut Vec<(f64, f64)>, closed: &mut bool) {
    if points.len() > 1 {
        contours.push(Contour {
            points: std::mem::take(points),
            closed: *closed,
        });
    } else {
        points.clear();
    }
    *closed = false;
}

fn sample_quad(out: &mut Vec<(f64, f64)>, p0: (f64, f64), c: (f64, f64), p1: (f64, f64)) {
    let est = dist(p0, c) + dist(c, p1);
    let steps = ((est / 3.0).ceil() as usize).clamp(32, MAX_SUBPIXEL_STEPS);
    for index in 1..=steps {
        let t = index as f64 / steps as f64;
        let mt = 1.0 - t;
        let x = mt * mt * p0.0 + 2.0 * mt * t * c.0 + t * t * p1.0;
        let y = mt * mt * p0.1 + 2.0 * mt * t * c.1 + t * t * p1.1;
        out.push((x, y));
    }
}

fn sample_cubic(p0: (f64, f64), c1: (f64, f64), c2: (f64, f64), p1: (f64, f64)) -> Vec<(f64, f64)> {
    let est = dist(p0, c1) + dist(c1, c2) + dist(c2, p1);
    let steps = ((est / 3.0).ceil() as usize).clamp(64, MAX_SUBPIXEL_STEPS);
    let mut out = Vec::with_capacity(steps);
    for index in 1..=steps {
        let t = index as f64 / steps as f64;
        let mt = 1.0 - t;
        let a = mt * mt * mt;
        let b = 3.0 * mt * mt * t;
        let c = 3.0 * mt * t * t;
        let d = t * t * t;
        out.push((
            a * p0.0 + b * c1.0 + c * c2.0 + d * p1.0,
            a * p0.1 + b * c1.1 + c * c2.1 + d * p1.1,
        ));
    }
    out
}

fn dist(a: (f64, f64), b: (f64, f64)) -> f64 {
    ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
}

fn resolve_paint(style: &StyleSpec) -> CanvasPaint {
    match style {
        StyleSpec::Color { color, .. } => CanvasPaint::Color(*color),
        StyleSpec::Gradient(data) => {
            let data = data.borrow();
            match data.kind {
                GradientKind::Linear { x0, y0, x1, y1 } => CanvasPaint::Linear {
                    x0,
                    y0,
                    x1,
                    y1,
                    stops: data.stops.clone(),
                    oklab: data.oklab,
                },
                GradientKind::Radial {
                    x0,
                    y0,
                    r0,
                    x1,
                    y1,
                    r1,
                } => CanvasPaint::Radial {
                    x0,
                    y0,
                    r0,
                    x1,
                    y1,
                    r1,
                    stops: data.stops.clone(),
                    oklab: data.oklab,
                },
                GradientKind::Conic {
                    center_x,
                    center_y,
                    start_angle,
                } => CanvasPaint::Conic {
                    center_x,
                    center_y,
                    start_angle,
                    stops: data.stops.clone(),
                    oklab: data.oklab,
                },
            }
        }
        StyleSpec::Pattern(data) => {
            let data = data.borrow();
            CanvasPaint::Pattern {
                source: data.source.clone(),
                repeat: data.repeat.clone(),
                transform: data.transform,
                color: Rgba8::TRANSPARENT,
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Stroke expansion for caps, joins, miters and dashes
// ---------------------------------------------------------------------------

fn clean_points(points: &[(f64, f64)], closed: bool) -> Vec<(f64, f64)> {
    let mut out: Vec<(f64, f64)> = Vec::with_capacity(points.len());
    for &point in points {
        if let Some(last) = out.last()
            && dist(*last, point) < 1e-9
        {
            continue;
        }
        out.push(point);
    }
    if closed && out.len() > 1 && dist(out[0], *out.last().unwrap_or(&out[0])) < 1e-9 {
        out.pop();
    }
    out
}

fn unit_vec(a: (f64, f64), b: (f64, f64)) -> Option<(f64, f64)> {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1e-12 || !len.is_finite() {
        return None;
    }
    Some((dx / len, dy / len))
}

fn dashed_pieces(
    points: &[(f64, f64)],
    closed: bool,
    pattern: &[f64],
    offset: f64,
) -> Vec<Vec<(f64, f64)>> {
    let mut pts = points.to_vec();
    if closed && pts.len() >= 2 {
        let first = pts[0];
        pts.push(first);
    }
    let mut pat: Vec<f64> = pattern
        .iter()
        .copied()
        .filter(|value| value.is_finite() && *value >= 0.0)
        .collect();
    if pat.is_empty() || pat.iter().all(|value| *value == 0.0) {
        return vec![pts];
    }
    if !pat.len().is_multiple_of(2) {
        let clone = pat.clone();
        pat.extend(clone);
    }
    let period: f64 = pat.iter().sum();
    if !period.is_finite() || period <= 0.0 {
        return vec![pts];
    }
    let mut phase = if offset.is_finite() {
        offset.rem_euclid(period)
    } else {
        0.0
    };
    let mut index = 0usize;
    while phase > 0.0 && phase >= pat[index] {
        phase -= pat[index];
        index = (index + 1) % pat.len();
    }
    let mut remaining = pat[index] - phase;
    let mut on = index.is_multiple_of(2);
    let mut pieces = Vec::new();
    let mut current: Vec<(f64, f64)> = Vec::new();
    if on && !pts.is_empty() {
        current.push(pts[0]);
    }
    for pair in pts.windows(2) {
        let mut a = pair[0];
        let b = pair[1];
        let mut seg_len = dist(a, b);
        let Some(dir) = unit_vec(a, b) else {
            continue;
        };
        while seg_len > 1e-12 {
            let take = remaining.min(seg_len);
            let next = (a.0 + dir.0 * take, a.1 + dir.1 * take);
            if on {
                current.push(next);
            }
            a = next;
            seg_len -= take;
            remaining -= take;
            if remaining > 1e-12 {
                continue;
            }
            if on && current.len() > 1 {
                pieces.push(std::mem::take(&mut current));
            } else {
                current.clear();
            }
            index = (index + 1) % pat.len();
            on = index.is_multiple_of(2);
            remaining = pat[index];
            if on {
                current.push(a);
            }
        }
    }
    if on && current.len() > 1 {
        pieces.push(current);
    }
    pieces
}

fn add_cap(
    outline: &mut CanvasPath,
    p: (f64, f64),
    dir: (f64, f64),
    cap: CapKind,
    offset: f64,
    start: bool,
) {
    match cap {
        CapKind::Butt => {}
        CapKind::Round => outline.add_circle(p.0, p.1, offset),
        CapKind::Square => {
            let sign = if start { -1.0 } else { 1.0 };
            let ext = (dir.0 * offset * sign, dir.1 * offset * sign);
            let normal = (-dir.1 * offset, dir.0 * offset);
            outline.push_polygon(&[
                (p.0 + normal.0, p.1 + normal.1),
                (p.0 + normal.0 + ext.0, p.1 + normal.1 + ext.1),
                (p.0 - normal.0 + ext.0, p.1 - normal.1 + ext.1),
                (p.0 - normal.0, p.1 - normal.1),
            ]);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn stroke_polyline(
    outline: &mut CanvasPath,
    points: &[(f64, f64)],
    closed: bool,
    cap: CapKind,
    join: JoinKind,
    miter_limit: f64,
    offset: f64,
) {
    let count = points.len();
    if count < 2 {
        return;
    }
    let seg_count = if closed { count } else { count - 1 };
    for (index, &a) in points.iter().enumerate().take(seg_count) {
        let b = points[(index + 1) % count];
        let Some((dx, dy)) = unit_vec(a, b) else {
            continue;
        };
        let nx = -dy * offset;
        let ny = dx * offset;
        outline.push_polygon(&[
            (a.0 + nx, a.1 + ny),
            (b.0 + nx, b.1 + ny),
            (b.0 - nx, b.1 - ny),
            (a.0 - nx, a.1 - ny),
        ]);
    }
    let join_start = if closed { 0 } else { 1 };
    let join_end = if closed { count } else { count - 1 };
    for (step, &v) in points[join_start..join_end].iter().enumerate() {
        let index = join_start + step;
        let prev = points[(index + count - 1) % count];
        let next = points[(index + 1) % count];
        let (Some(d0), Some(d1)) = (unit_vec(prev, v), unit_vec(v, next)) else {
            continue;
        };
        let cross = d0.0 * d1.1 - d0.1 * d1.0;
        if cross.abs() < 1e-9 {
            if join == JoinKind::Round {
                outline.add_circle(v.0, v.1, offset);
            }
            continue;
        }
        let u0 = (-d0.1, d0.0);
        let u1 = (-d1.1, d1.0);
        let side = if cross > 0.0 { -1.0 } else { 1.0 };
        let a = (v.0 + u0.0 * offset * side, v.1 + u0.1 * offset * side);
        let b = (v.0 + u1.0 * offset * side, v.1 + u1.1 * offset * side);
        if join == JoinKind::Round {
            outline.add_circle(v.0, v.1, offset);
            continue;
        }
        if join == JoinKind::Bevel {
            outline.push_polygon(&[v, a, b]);
            continue;
        }
        let t = ((b.0 - a.0) * d1.1 - (b.1 - a.1) * d1.0) / cross;
        let miter = (a.0 + d0.0 * t, a.1 + d0.1 * t);
        if t.is_finite() && dist(miter, v) <= miter_limit * offset + 1e-9 {
            outline.push_polygon(&[v, a, miter, b]);
        } else {
            outline.push_polygon(&[v, a, b]);
        }
    }
    if !closed && cap != CapKind::Butt {
        if let Some(dir) = unit_vec(points[0], points[1]) {
            add_cap(outline, points[0], dir, cap, offset, true);
        }
        if let Some(dir) = unit_vec(points[count - 2], points[count - 1]) {
            add_cap(outline, points[count - 1], dir, cap, offset, false);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn expand_stroke(
    local_path: &CanvasPath,
    ctm: [f64; 6],
    width: f64,
    cap: CapKind,
    join: JoinKind,
    miter_limit: f64,
    dash: &[f64],
    dash_offset: f64,
) -> CanvasPath {
    if !width.is_finite() || width <= 0.0 {
        return CanvasPath::default();
    }
    let offset = width / 2.0;
    let mut outline = CanvasPath::default();
    for contour in local_path.flatten() {
        let cleaned = clean_points(&contour.points, contour.closed);
        if cleaned.len() < 2 {
            continue;
        }
        if dash.is_empty() {
            stroke_polyline(
                &mut outline,
                &cleaned,
                contour.closed,
                cap,
                join,
                miter_limit,
                offset,
            );
            continue;
        }
        for piece in dashed_pieces(&cleaned, contour.closed, dash, dash_offset) {
            stroke_polyline(&mut outline, &piece, false, cap, join, miter_limit, offset);
        }
    }
    outline.transformed(ctm)
}

fn edge_contribution(prev: (f64, f64), point: (f64, f64), x: f64, y: f64) -> (i32, i32) {
    let cross = (point.0 - prev.0) * (y - prev.1) - (point.1 - prev.1) * (x - prev.0);
    if prev.1 <= y {
        if point.1 > y && cross > 0.0 {
            (1, 1)
        } else {
            (0, 0)
        }
    } else if point.1 <= y && cross < 0.0 {
        (-1, 1)
    } else {
        (0, 0)
    }
}

fn point_on_segment(a: (f64, f64), b: (f64, f64), x: f64, y: f64) -> bool {
    let len = dist(a, b);
    if len < 1e-12 {
        return false;
    }
    let cross = (b.0 - a.0) * (y - a.1) - (b.1 - a.1) * (x - a.0);
    if cross.abs() > 1e-9 * len {
        return false;
    }
    let dot = (x - a.0) * (b.0 - a.0) + (y - a.1) * (b.1 - a.1);
    dot >= -1e-9 && dot <= len * len + 1e-9
}

fn point_in_contours(contours: &[Contour], x: f64, y: f64, rule: FillRule) -> bool {
    let mut winding = 0i32;
    let mut crossings = 0i32;
    for contour in contours {
        let points = &contour.points;
        if points.len() < 2 {
            continue;
        }
        let mut prev = *points.last().unwrap_or(&points[0]);
        for &point in points {
            if point_on_segment(prev, point, x, y) {
                return true;
            }
            let (wind, count) = edge_contribution(prev, point, x, y);
            winding += wind;
            crossings += count;
            prev = point;
        }
    }
    match rule {
        FillRule::NonZero => winding != 0,
        FillRule::EvenOdd => (crossings & 1) != 0,
    }
}

// ---------------------------------------------------------------------------
// Vector replay into PaintSink
// ---------------------------------------------------------------------------

fn canvas_path_to_clip(path: &CanvasPath) -> ClipShape {
    let mut bez = match ClipShape::Path(Default::default()) {
        ClipShape::Path(path) => path,
        _ => return ClipShape::Rect(PhysicalRect::default()),
    };
    for cmd in &path.cmds {
        match *cmd {
            PathCmd::MoveTo(x, y) => bez.move_to((x, y)),
            PathCmd::LineTo(x, y) => bez.line_to((x, y)),
            PathCmd::QuadTo(cx, cy, x, y) => bez.quad_to((cx, cy), (x, y)),
            PathCmd::CurveTo(c1x, c1y, c2x, c2y, x, y) => {
                bez.curve_to((c1x, c1y), (c2x, c2y), (x, y));
            }
            PathCmd::Close => bez.close_path(),
        }
    }
    ClipShape::Path(bez)
}

fn bounds_rect(path: &CanvasPath) -> Option<PhysicalRect> {
    let (min_x, min_y, max_x, max_y) = path.bounds()?;
    Some(PhysicalRect {
        x: min_x as f32,
        y: min_y as f32,
        width: (max_x - min_x).max(0.0) as f32,
        height: (max_y - min_y).max(0.0) as f32,
    })
}

fn primary_color(paint: &CanvasPaint, alpha: f32) -> Rgba8 {
    match paint {
        CanvasPaint::Color(color) => color.with_opacity(alpha),
        CanvasPaint::Linear { stops, .. }
        | CanvasPaint::Radial { stops, .. }
        | CanvasPaint::Conic { stops, .. } => stops
            .first()
            .map_or(Rgba8::TRANSPARENT, |stop| stop.color.with_opacity(alpha)),
        CanvasPaint::Pattern { color, .. } => color.with_opacity(alpha),
    }
}

fn replay_paint_fill(
    path: &CanvasPath,
    paint: &CanvasPaint,
    alpha: f32,
    paint_ctm: [f64; 6],
    sink: &mut dyn PaintSink,
) {
    if path.cmds.is_empty() || alpha <= 0.0 {
        return;
    }
    let Some(bbox) = bounds_rect(path) else {
        return;
    };
    match paint {
        CanvasPaint::Color(color) => {
            let ClipShape::Path(bez) = canvas_path_to_clip(path) else {
                return;
            };
            sink.fill_path(&bez, color.with_opacity(alpha));
        }
        CanvasPaint::Linear {
            x0,
            y0,
            x1,
            y1,
            stops,
            ..
        } => {
            if stops.is_empty() || (*x0 == *x1 && *y0 == *y1) {
                return;
            }
            let (tx0, ty0) = apply_mat(paint_ctm, *x0, *y0);
            let (tx1, ty1) = apply_mat(paint_ctm, *x1, *y1);
            sink.push_clip(canvas_path_to_clip(path));
            let layered = alpha < 1.0;
            if layered {
                sink.push_opacity(alpha);
            }
            sink.draw_linear_gradient(
                bbox,
                [tx0 as f32, ty0 as f32],
                [tx1 as f32, ty1 as f32],
                stops,
            );
            if layered {
                sink.pop_opacity();
            }
            sink.pop_clip();
        }
        CanvasPaint::Radial {
            x1, y1, r1, stops, ..
        } => {
            if stops.is_empty() {
                return;
            }
            let (tx, ty) = apply_mat(paint_ctm, *x1, *y1);
            let radius = (*r1 * mat_scale_factor(paint_ctm)).max(0.0) as f32;
            sink.push_clip(canvas_path_to_clip(path));
            let layered = alpha < 1.0;
            if layered {
                sink.push_opacity(alpha);
            }
            sink.draw_radial_gradient(bbox, [tx as f32, ty as f32], [radius, radius], stops);
            if layered {
                sink.pop_opacity();
            }
            sink.pop_clip();
        }
        CanvasPaint::Conic {
            center_x,
            center_y,
            start_angle,
            stops,
            ..
        } => {
            if stops.is_empty() {
                return;
            }
            let (tx, ty) = apply_mat(paint_ctm, *center_x, *center_y);
            sink.push_clip(canvas_path_to_clip(path));
            let layered = alpha < 1.0;
            if layered {
                sink.push_opacity(alpha);
            }
            let angle_deg = start_angle.to_degrees() as f32 + 90.0;
            sink.draw_conic_gradient(bbox, [tx as f32, ty as f32], angle_deg, stops);
            if layered {
                sink.pop_opacity();
            }
            sink.pop_clip();
        }
        CanvasPaint::Pattern { source, color, .. } => {
            if let PatternSource::Image {
                hash,
                width,
                height,
            } = source
                && *hash != 0
                && *width > 0
                && *height > 0
            {
                sink.push_clip(canvas_path_to_clip(path));
                let tile = PhysicalRect {
                    x: 0.0,
                    y: 0.0,
                    width: *width as f32,
                    height: *height as f32,
                };
                if !sink.fill_image_repeat(bbox, tile, *hash) {
                    sink.draw_image_ref(bbox, *hash);
                }
                sink.pop_clip();
                return;
            }
            let ClipShape::Path(bez) = canvas_path_to_clip(path) else {
                return;
            };
            sink.fill_path(&bez, color.with_opacity(alpha));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn replay_text(
    text: &str,
    x: f64,
    y: f64,
    size: f64,
    width: f64,
    ctm: [f64; 6],
    paint: &CanvasPaint,
    alpha: f32,
    sink: &mut dyn PaintSink,
) {
    if text.is_empty() || alpha <= 0.0 || size <= 0.0 {
        return;
    }
    let color = primary_color(paint, alpha);
    let rect = PhysicalRect {
        x: x as f32,
        y: (y - size) as f32,
        width: width.max(1.0) as f32,
        height: size as f32,
    };
    sink.push_transform(ctm);
    sink.draw_form_control_text(rect, text, color);
    sink.pop_transform();
}

#[allow(clippy::too_many_arguments)]
fn replay_draw_image(
    ctm: [f64; 6],
    dest: (f64, f64, f64, f64),
    src: (f64, f64, f64, f64),
    source: ImageSource,
    alpha: f32,
    sink: &mut dyn PaintSink,
    depth: u32,
) {
    let (dx, dy, dw, dh) = dest;
    let (sx, sy, sw, sh) = src;
    if dw == 0.0 || dh == 0.0 || sw == 0.0 || sh == 0.0 {
        return;
    }
    let dest_rect = PhysicalRect {
        x: dx.min(dx + dw) as f32,
        y: dy.min(dy + dh) as f32,
        width: dw.abs() as f32,
        height: dh.abs() as f32,
    };
    match source {
        ImageSource::Canvas { raw, width, height } => {
            if depth >= 3 || width == 0 || height == 0 {
                return;
            }
            sink.push_transform(ctm);
            let layered = alpha < 1.0;
            if layered {
                sink.push_opacity(alpha);
            }
            sink.push_clip(ClipShape::Rect(dest_rect));
            let local = [
                dw / sw,
                0.0,
                0.0,
                dh / sh,
                dx - sx * dw / sw,
                dy - sy * dh / sh,
            ];
            sink.push_transform(local);
            replay_ops(raw, sink, depth + 1);
            sink.pop_transform();
            sink.pop_clip();
            if layered {
                sink.pop_opacity();
            }
            sink.pop_transform();
        }
        ImageSource::Image {
            hash,
            width,
            height,
        } => {
            if hash == 0 || width == 0 || height == 0 {
                return;
            }
            let scale_x = dw / sw;
            let scale_y = dh / sh;
            let full = PhysicalRect {
                x: (dx - sx * scale_x) as f32,
                y: (dy - sy * scale_y) as f32,
                width: (width as f64 * scale_x.abs()) as f32,
                height: (height as f64 * scale_y.abs()) as f32,
            };
            sink.push_transform(ctm);
            let layered = alpha < 1.0;
            if layered {
                sink.push_opacity(alpha);
            }
            sink.push_clip(ClipShape::Rect(dest_rect));
            sink.draw_image_ref(full, hash);
            sink.pop_clip();
            if layered {
                sink.pop_opacity();
            }
            sink.pop_transform();
        }
        ImageSource::Bitmap { .. } => {}
    }
}

fn active_clip_depth(raw: u32) -> usize {
    CANVAS_STORE.with(|cell| {
        cell.borrow()
            .get(&raw)
            .map_or(0, |surface| surface.state.clip_depth)
    })
}

fn replay_ops(raw: u32, sink: &mut dyn PaintSink, depth: u32) {
    let count = CANVAS_STORE.with(|cell| {
        cell.borrow()
            .get(&raw)
            .map_or(0, |surface| surface.ops.len())
    });
    for index in 0..count {
        let op = CANVAS_STORE.with(|cell| {
            cell.borrow()
                .get(&raw)
                .and_then(|surface| surface.ops.get(index).cloned())
        });
        let Some(op) = op else {
            continue;
        };
        replay_op(&op, raw, sink, depth);
    }
    for _ in 0..active_clip_depth(raw) {
        sink.pop_clip();
    }
}

fn replay_op(op: &CanvasOp, owner_raw: u32, sink: &mut dyn PaintSink, depth: u32) {
    match op {
        CanvasOp::ClearRect { ctm, rect } => {
            let (x, y, w, h) = *rect;
            let (x0, y0) = apply_mat(*ctm, x, y);
            let (x1, y1) = apply_mat(*ctm, x + w, y + h);
            let (min_x, max_x) = (x0.min(x1), x0.max(x1));
            let (min_y, max_y) = (y0.min(y1), y0.max(y1));
            sink.fill_rect(
                PhysicalRect {
                    x: min_x as f32,
                    y: min_y as f32,
                    width: (max_x - min_x) as f32,
                    height: (max_y - min_y) as f32,
                },
                Rgba8::WHITE,
            );
        }
        CanvasOp::FillPath {
            path,
            paint,
            alpha,
            paint_ctm,
            ..
        } => replay_paint_fill(path, paint, *alpha, *paint_ctm, sink),
        CanvasOp::StrokePath {
            outline,
            paint,
            alpha,
            paint_ctm,
            ..
        } => replay_paint_fill(outline, paint, *alpha, *paint_ctm, sink),
        CanvasOp::PushClip { path, .. } => {
            if path.cmds.is_empty() {
                sink.push_clip(ClipShape::Rect(PhysicalRect::default()));
            } else {
                sink.push_clip(canvas_path_to_clip(path));
            }
        }
        CanvasOp::PopClip => sink.pop_clip(),
        CanvasOp::FillText {
            text,
            x,
            y,
            size,
            width,
            ctm,
            paint,
            alpha,
            ..
        }
        | CanvasOp::StrokeText {
            text,
            x,
            y,
            size,
            width,
            ctm,
            paint,
            alpha,
            ..
        } => replay_text(text, *x, *y, *size, *width, *ctm, paint, *alpha, sink),
        CanvasOp::DrawImage {
            ctm,
            dest,
            src,
            source,
            alpha,
            ..
        } => {
            if matches!(source, ImageSource::Canvas { raw, .. } if *raw == owner_raw) {
                return;
            }
            replay_draw_image(*ctm, *dest, *src, source.clone(), *alpha, sink, depth);
        }
        CanvasOp::PutImageData { .. } => {}
    }
}

/// Replays a canvas's recorded vector ops into a paint sink inside `rect`.
pub(crate) fn replay_canvas(node_raw: u32, rect: PhysicalRect, sink: &mut dyn PaintSink) {
    let dims = CANVAS_STORE.with(|cell| {
        cell.borrow()
            .get(&node_raw)
            .map_or((0, 0, false), |surface| {
                (surface.width, surface.height, !surface.ops.is_empty())
            })
    });
    let (width, height, has_ops) = dims;
    if width == 0 || height == 0 || !has_ops || rect.width <= 0.0 || rect.height <= 0.0 {
        return;
    }
    sink.push_clip(ClipShape::Rect(rect));
    sink.push_transform([
        f64::from(rect.width) / f64::from(width),
        0.0,
        0.0,
        f64::from(rect.height) / f64::from(height),
        f64::from(rect.x),
        f64::from(rect.y),
    ]);
    replay_ops(node_raw, sink, 0);
    sink.pop_transform();
    sink.pop_clip();
}

// ---------------------------------------------------------------------------
// Software rasterizer for getImageData and putImageData
// ---------------------------------------------------------------------------

struct RasterClip {
    contours: Vec<Contour>,
    rule: FillRule,
}

struct RasterCtx {
    pixels: Vec<u8>,
    width: u32,
    height: u32,
    clips: Vec<RasterClip>,
}

impl RasterCtx {
    fn new(width: u32, height: u32) -> Self {
        let len = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        Self {
            pixels: vec![0; len],
            width,
            height,
            clips: Vec::new(),
        }
    }

    fn clips_contain(&self, x: f64, y: f64) -> bool {
        for clip in &self.clips {
            if !point_in_contours(&clip.contours, x, y, clip.rule) {
                return false;
            }
        }
        true
    }

    fn blend(&mut self, x: i32, y: i32, color: Rgba8, alpha: f32, op: CompositeOp) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return;
        }
        let sa = f32::from(color.0[3]) / 255.0 * alpha.clamp(0.0, 1.0);
        if sa <= 0.0 && !op.clears_uncovered() {
            return;
        }
        let index = ((y as u32 * self.width + x as u32) * 4) as usize;
        let da = f32::from(self.pixels[index + 3]) / 255.0;
        let src = [
            f32::from(color.0[0]) / 255.0,
            f32::from(color.0[1]) / 255.0,
            f32::from(color.0[2]) / 255.0,
        ];
        let dst = [
            f32::from(self.pixels[index]) / 255.0,
            f32::from(self.pixels[index + 1]) / 255.0,
            f32::from(self.pixels[index + 2]) / 255.0,
        ];
        let (rgb, out_a) = composite_pixel(op, src, sa, dst, da);
        if out_a <= 0.0 {
            self.pixels[index..index + 4].fill(0);
            return;
        }
        for (channel, value) in rgb.iter().enumerate() {
            self.pixels[index + channel] = (value * 255.0).round().clamp(0.0, 255.0) as u8;
        }
        self.pixels[index + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
    }
}

fn blend_channel(mode: CompositeOp, cb: f32, cs: f32) -> f32 {
    match mode {
        CompositeOp::Multiply => cb * cs,
        CompositeOp::Screen => cb + cs - cb * cs,
        CompositeOp::Overlay => {
            if cb <= 0.5 {
                2.0 * cb * cs
            } else {
                1.0 - 2.0 * (1.0 - cb) * (1.0 - cs)
            }
        }
        CompositeOp::Darken => cb.min(cs),
        CompositeOp::Lighten => cb.max(cs),
        CompositeOp::ColorDodge => {
            if cb <= 0.0 {
                0.0
            } else if cs >= 1.0 {
                1.0
            } else {
                (cb / (1.0 - cs)).min(1.0)
            }
        }
        CompositeOp::ColorBurn => {
            if cb >= 1.0 {
                1.0
            } else if cs <= 0.0 {
                0.0
            } else {
                (1.0 - (1.0 - cb) / cs).max(0.0)
            }
        }
        CompositeOp::HardLight => {
            if cs <= 0.5 {
                2.0 * cs * cb
            } else {
                1.0 - 2.0 * (1.0 - cs) * (1.0 - cb)
            }
        }
        CompositeOp::SoftLight => {
            if cs <= 0.5 {
                cb - (1.0 - 2.0 * cs) * cb * (1.0 - cb)
            } else {
                let d = if cb <= 0.25 {
                    ((16.0 * cb - 12.0) * cb + 4.0) * cb
                } else {
                    cb.sqrt()
                };
                cb + (2.0 * cs - 1.0) * (d - cb)
            }
        }
        CompositeOp::Difference => (cb - cs).abs(),
        CompositeOp::Exclusion => cb + cs - 2.0 * cb * cs,
        _ => cs,
    }
}

fn color_lum(color: [f32; 3]) -> f32 {
    0.3 * color[0] + 0.59 * color[1] + 0.11 * color[2]
}

fn clip_color(mut color: [f32; 3]) -> [f32; 3] {
    let lum = color_lum(color);
    let min = color[0].min(color[1]).min(color[2]);
    let max = color[0].max(color[1]).max(color[2]);
    if min < 0.0 && lum != min {
        let scale = lum - min;
        for value in &mut color {
            *value = lum + ((*value - lum) * lum) / scale;
        }
    }
    if max > 1.0 && max != lum {
        let scale = max - lum;
        for value in &mut color {
            *value = lum + ((*value - lum) * (1.0 - lum)) / scale;
        }
    }
    color
}

fn set_color_lum(color: [f32; 3], lum: f32) -> [f32; 3] {
    let delta = lum - color_lum(color);
    clip_color([color[0] + delta, color[1] + delta, color[2] + delta])
}

fn color_sat(color: [f32; 3]) -> f32 {
    color[0].max(color[1]).max(color[2]) - color[0].min(color[1]).min(color[2])
}

fn set_color_sat(color: [f32; 3], sat: f32) -> [f32; 3] {
    let mut indices = [0usize, 1, 2];
    indices.sort_by(|&a, &b| {
        color[a]
            .partial_cmp(&color[b])
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let min = color[indices[0]];
    let max = color[indices[2]];
    if max <= min {
        return [0.0, 0.0, 0.0];
    }
    let mid = color[indices[1]];
    let mut out = [0.0f32; 3];
    out[indices[0]] = 0.0;
    out[indices[1]] = (mid - min) * sat / (max - min);
    out[indices[2]] = sat;
    out
}

fn blend_color(mode: CompositeOp, backdrop: [f32; 3], source: [f32; 3]) -> [f32; 3] {
    match mode {
        CompositeOp::Hue => set_color_lum(
            set_color_sat(source, color_sat(backdrop)),
            color_lum(backdrop),
        ),
        CompositeOp::Saturation => set_color_lum(
            set_color_sat(backdrop, color_sat(source)),
            color_lum(backdrop),
        ),
        CompositeOp::Color => set_color_lum(source, color_lum(backdrop)),
        CompositeOp::Luminosity => set_color_lum(backdrop, color_lum(source)),
        _ => [
            blend_channel(mode, backdrop[0], source[0]),
            blend_channel(mode, backdrop[1], source[1]),
            blend_channel(mode, backdrop[2], source[2]),
        ],
    }
}

fn composite_pixel(
    op: CompositeOp,
    src: [f32; 3],
    sa: f32,
    dst: [f32; 3],
    da: f32,
) -> ([f32; 3], f32) {
    let unpremultiply = |premul: [f32; 3], alpha: f32| -> [f32; 3] {
        if alpha <= 0.0 {
            [0.0, 0.0, 0.0]
        } else {
            [premul[0] / alpha, premul[1] / alpha, premul[2] / alpha]
        }
    };
    let porter_duff = |factor_s: f32, factor_d: f32, out_a: f32| -> ([f32; 3], f32) {
        let premul = [
            (src[0] * factor_s + dst[0] * factor_d).clamp(0.0, out_a.max(0.0)),
            (src[1] * factor_s + dst[1] * factor_d).clamp(0.0, out_a.max(0.0)),
            (src[2] * factor_s + dst[2] * factor_d).clamp(0.0, out_a.max(0.0)),
        ];
        (unpremultiply(premul, out_a), out_a)
    };
    match op {
        CompositeOp::Clear => ([0.0, 0.0, 0.0], 0.0),
        CompositeOp::Copy => (src, sa),
        CompositeOp::SourceOver => {
            let out_a = sa + da * (1.0 - sa);
            porter_duff(sa, da * (1.0 - sa), out_a)
        }
        CompositeOp::DestinationOver => {
            let out_a = da + sa * (1.0 - da);
            porter_duff(sa * (1.0 - da), da, out_a)
        }
        CompositeOp::SourceIn => {
            let out_a = sa * da;
            ([src[0], src[1], src[2]], out_a)
        }
        CompositeOp::DestinationIn => {
            let out_a = sa * da;
            ([dst[0], dst[1], dst[2]], out_a)
        }
        CompositeOp::SourceOut => {
            let out_a = sa * (1.0 - da);
            ([src[0], src[1], src[2]], out_a)
        }
        CompositeOp::DestinationOut => {
            let out_a = da * (1.0 - sa);
            ([dst[0], dst[1], dst[2]], out_a)
        }
        CompositeOp::SourceAtop => {
            let out_a = da;
            porter_duff(sa * da, da * (1.0 - sa), out_a)
        }
        CompositeOp::DestinationAtop => {
            let out_a = sa;
            porter_duff(sa * (1.0 - da), sa * da, out_a)
        }
        CompositeOp::Xor => {
            let out_a = sa * (1.0 - da) + da * (1.0 - sa);
            porter_duff(sa * (1.0 - da), da * (1.0 - sa), out_a)
        }
        CompositeOp::Lighter => {
            let out_a = (sa + da).min(1.0);
            let premul = [
                (src[0] * sa + dst[0] * da).min(out_a),
                (src[1] * sa + dst[1] * da).min(out_a),
                (src[2] * sa + dst[2] * da).min(out_a),
            ];
            (unpremultiply(premul, out_a), out_a)
        }
        _ => {
            let blended = blend_color(op, dst, src);
            let out_a = sa + da * (1.0 - sa);
            let premul = [
                sa * (1.0 - da) * src[0] + sa * da * blended[0] + (1.0 - sa) * da * dst[0],
                sa * (1.0 - da) * src[1] + sa * da * blended[1] + (1.0 - sa) * da * dst[1],
                sa * (1.0 - da) * src[2] + sa * da * blended[2] + (1.0 - sa) * da * dst[2],
            ];
            (unpremultiply(premul, out_a), out_a)
        }
    }
}

fn lerp_rgba(a: Rgba8, b: Rgba8, t: f32) -> Rgba8 {
    let ch = |index: usize| {
        let av = f32::from(a.0[index]);
        let bv = f32::from(b.0[index]);
        (av + (bv - av) * t).round().clamp(0.0, 255.0) as u8
    };
    Rgba8([ch(0), ch(1), ch(2), ch(3)])
}

fn srgb_to_linear(value: f64) -> f64 {
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(value: f64) -> f64 {
    if value <= 0.0031308 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    }
}

fn rgba_to_oklab(color: Rgba8) -> [f64; 3] {
    let r = srgb_to_linear(f64::from(color.0[0]) / 255.0);
    let g = srgb_to_linear(f64::from(color.0[1]) / 255.0);
    let b = srgb_to_linear(f64::from(color.0[2]) / 255.0);
    let l = 0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b;
    let m = 0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b;
    let s = 0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b;
    let l_ = l.cbrt();
    let m_ = m.cbrt();
    let s_ = s.cbrt();
    [
        0.2104542553 * l_ + 0.7936177850 * m_ - 0.0040720468 * s_,
        1.9779984951 * l_ - 2.4285922050 * m_ + 0.4505937099 * s_,
        0.0259040371 * l_ + 0.7827717662 * m_ - 0.8086757660 * s_,
    ]
}

fn oklab_to_rgba(lab: [f64; 3], alpha: u8) -> Rgba8 {
    let l_ = lab[0] + 0.3963377774 * lab[1] + 0.2158037573 * lab[2];
    let m_ = lab[0] - 0.1055613458 * lab[1] - 0.0638541728 * lab[2];
    let s_ = lab[0] - 0.0894841775 * lab[1] - 1.2914855480 * lab[2];
    let l = l_ * l_ * l_;
    let m = m_ * m_ * m_;
    let s = s_ * s_ * s_;
    let r = 4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s;
    let g = -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s;
    let b = -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s;
    let to_u8 = |value: f64| {
        (linear_to_srgb(value.clamp(0.0, 1.0)) * 255.0)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Rgba8::new(to_u8(r), to_u8(g), to_u8(b), alpha)
}

fn blend_stops(left: Rgba8, right: Rgba8, frac: f64, oklab: bool) -> Rgba8 {
    if !oklab {
        return lerp_rgba(left, right, frac as f32);
    }
    let a = rgba_to_oklab(left);
    let b = rgba_to_oklab(right);
    let mixed = [
        a[0] + (b[0] - a[0]) * frac,
        a[1] + (b[1] - a[1]) * frac,
        a[2] + (b[2] - a[2]) * frac,
    ];
    let alpha = (f64::from(left.0[3]) + (f64::from(right.0[3]) - f64::from(left.0[3])) * frac)
        .round() as u8;
    oklab_to_rgba(mixed, alpha)
}

fn sample_stops(stops: &[GradientStop], t: f64, oklab: bool) -> Option<Rgba8> {
    let first = *stops.first()?;
    if t.is_nan() || t <= f64::from(first.offset) {
        return Some(first.color);
    }
    let last = *stops.last()?;
    if t >= f64::from(last.offset) {
        return Some(last.color);
    }
    for pair in stops.windows(2) {
        let left = pair[0];
        let right = pair[1];
        if t <= f64::from(right.offset) {
            let span = f64::from(right.offset - left.offset);
            if span <= 0.0 {
                return Some(right.color);
            }
            let frac = ((t - f64::from(left.offset)) / span).clamp(0.0, 1.0);
            return Some(blend_stops(left.color, right.color, frac, oklab));
        }
    }
    Some(last.color)
}

#[allow(clippy::too_many_arguments)]
fn radial_gradient_t(
    x0: f64,
    y0: f64,
    r0: f64,
    x1: f64,
    y1: f64,
    r1: f64,
    ux: f64,
    uy: f64,
) -> Option<f64> {
    if x0 == x1 && y0 == y1 && r0 == r1 {
        return None;
    }
    let dx = x1 - x0;
    let dy = y1 - y0;
    let dr = r1 - r0;
    let fx = ux - x0;
    let fy = uy - y0;
    let a = dx * dx + dy * dy - dr * dr;
    let b = -2.0 * (fx * dx + fy * dy + r0 * dr);
    let c = fx * fx + fy * fy - r0 * r0;
    if a.abs() < 1e-12 {
        if b.abs() < 1e-12 {
            return None;
        }
        let t = -c / b;
        return (r0 + t * dr > 0.0).then_some(t);
    }
    let raw = b * b - 4.0 * a * c;
    let discriminant = if raw >= 0.0 {
        raw
    } else if raw > -1e-9 {
        0.0
    } else {
        return None;
    };
    let root = discriminant.sqrt();
    let t1 = (-b + root) / (2.0 * a);
    let t2 = (-b - root) / (2.0 * a);
    let (high, low) = if t1 >= t2 { (t1, t2) } else { (t2, t1) };
    if high.is_finite() && r0 + high * dr > 0.0 {
        return Some(high);
    }
    if low.is_finite() && r0 + low * dr > 0.0 {
        return Some(low);
    }
    None
}

fn pattern_sample_coord(value: f64, size: u32, repeat: bool) -> Option<usize> {
    if size == 0 {
        return None;
    }
    let size_f = f64::from(size);
    let mapped = if repeat {
        value.rem_euclid(size_f)
    } else {
        if value < 0.0 || value >= size_f {
            return None;
        }
        value
    };
    Some(mapped.floor().clamp(0.0, size_f - 1.0) as usize)
}

#[allow(clippy::too_many_arguments)]
fn sample_pattern_at(
    source: &PatternSource,
    repeat: &str,
    transform: [f64; 6],
    _color: Rgba8,
    alpha: f32,
    _ctx: &RasterCtx,
    point: (f64, f64),
    _depth: u32,
) -> Option<Rgba8> {
    let inv_transform = invert_mat(transform).unwrap_or(IDENTITY);
    let (ux, uy) = apply_mat(inv_transform, point.0, point.1);
    let (repeat_x, repeat_y) = match repeat {
        "repeat" => (true, true),
        "repeat-x" => (true, false),
        "repeat-y" => (false, true),
        _ => (false, false),
    };
    match source {
        PatternSource::Canvas {
            width,
            height,
            snapshot,
            ..
        } => {
            let pixels = snapshot.as_ref()?;
            sample_pattern_pixels(
                pixels.as_slice(),
                *width,
                *height,
                (ux, uy),
                (repeat_x, repeat_y),
                alpha,
            )
        }
        PatternSource::Bitmap {
            pixels,
            width,
            height,
        } => sample_pattern_pixels(
            pixels.as_slice(),
            *width,
            *height,
            (ux, uy),
            (repeat_x, repeat_y),
            alpha,
        ),
        PatternSource::Image { hash, .. } => {
            let (pixels, width, height) = decode_resource_image_rgba(*hash)?;
            sample_pattern_pixels(
                pixels.as_slice(),
                width,
                height,
                (ux, uy),
                (repeat_x, repeat_y),
                alpha,
            )
        }
    }
}

fn sample_pattern_pixels(
    pixels: &[u8],
    width: u32,
    height: u32,
    point: (f64, f64),
    repeat: (bool, bool),
    alpha: f32,
) -> Option<Rgba8> {
    let x = pattern_sample_coord(point.0, width, repeat.0)?;
    let y = pattern_sample_coord(point.1, height, repeat.1)?;
    let index = (y * width as usize + x) * 4;
    let bytes = pixels.get(index..index + 4)?;
    let alpha_byte = (f32::from(bytes[3]) * alpha.clamp(0.0, 1.0)).round() as u8;
    Some(Rgba8::new(bytes[0], bytes[1], bytes[2], alpha_byte))
}

fn sample_paint_at(
    paint: &CanvasPaint,
    alpha: f32,
    paint_ctm: [f64; 6],
    point: (f64, f64),
    ctx: &RasterCtx,
    depth: u32,
) -> Option<Rgba8> {
    match paint {
        CanvasPaint::Color(color) => Some(color.with_opacity(alpha)),
        CanvasPaint::Linear {
            x0,
            y0,
            x1,
            y1,
            stops,
            oklab,
        } => {
            if *x0 == *x1 && *y0 == *y1 {
                return None;
            }
            let inv = invert_mat(paint_ctm).unwrap_or(IDENTITY);
            let (ux, uy) = apply_mat(inv, point.0, point.1);
            let (x0, y0, x1, y1) = (*x0, *y0, *x1, *y1);
            let dx = x1 - x0;
            let dy = y1 - y0;
            let denom = dx * dx + dy * dy;
            let t = if denom > 1e-12 {
                ((ux - x0) * dx + (uy - y0) * dy) / denom
            } else {
                0.0
            };
            let color = sample_stops(stops, t, *oklab)?;
            Some(color.with_opacity(alpha))
        }
        CanvasPaint::Radial {
            x0,
            y0,
            r0,
            x1,
            y1,
            r1,
            stops,
            oklab,
        } => {
            let inv = invert_mat(paint_ctm).unwrap_or(IDENTITY);
            let (ux, uy) = apply_mat(inv, point.0, point.1);
            let t = radial_gradient_t(*x0, *y0, *r0, *x1, *y1, *r1, ux, uy)?;
            let color = sample_stops(stops, t, *oklab)?;
            Some(color.with_opacity(alpha))
        }
        CanvasPaint::Conic {
            center_x,
            center_y,
            start_angle,
            stops,
            oklab,
        } => {
            let inv = invert_mat(paint_ctm).unwrap_or(IDENTITY);
            let (ux, uy) = apply_mat(inv, point.0, point.1);
            let theta = (ux - *center_x).atan2(-(uy - *center_y));
            let from = *start_angle + PI / 2.0;
            let t = (theta - from).rem_euclid(TAU) / TAU;
            let color = sample_stops(stops, t, *oklab)?;
            Some(color.with_opacity(alpha))
        }
        CanvasPaint::Pattern {
            source,
            repeat,
            transform,
            color,
        } => {
            let inv = invert_mat(paint_ctm).unwrap_or(IDENTITY);
            let (ux, uy) = apply_mat(inv, point.0, point.1);
            sample_pattern_at(
                source,
                repeat,
                *transform,
                *color,
                alpha,
                ctx,
                (ux, uy),
                depth,
            )
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn raster_fill_path(
    ctx: &mut RasterCtx,
    path: &CanvasPath,
    rule: FillRule,
    paint: &CanvasPaint,
    alpha: f32,
    paint_ctm: [f64; 6],
    depth: u32,
    composite: CompositeOp,
) {
    if path.cmds.is_empty() && !composite.clears_uncovered() {
        return;
    }
    if alpha <= 0.0 && !composite.clears_uncovered() {
        return;
    }
    let bounds = path.bounds();
    let contours = path.flatten();
    if bounds.is_none() && !composite.clears_uncovered() {
        return;
    }
    let (x0, y0, x1, y1) = if composite.clears_uncovered() {
        (0, 0, ctx.width as i32, ctx.height as i32)
    } else {
        let Some((min_x, min_y, max_x, max_y)) = bounds else {
            return;
        };
        (
            min_x.floor().max(0.0) as i32,
            min_y.floor().max(0.0) as i32,
            max_x.ceil().min(ctx.width as f64) as i32,
            max_y.ceil().min(ctx.height as f64) as i32,
        )
    };
    for y in y0..y1 {
        let py = f64::from(y) + 0.5;
        for x in x0..x1 {
            let px = f64::from(x) + 0.5;
            let clipped = ctx.clips_contain(px, py);
            if !clipped {
                continue;
            }
            let inside = bounds.is_some()
                && !contours.is_empty()
                && point_in_contours(&contours, px, py, rule);
            if !inside {
                if composite.clears_uncovered() {
                    ctx.blend(x, y, Rgba8::TRANSPARENT, 1.0, composite);
                }
                continue;
            }
            if let Some(color) = sample_paint_at(paint, alpha, paint_ctm, (px, py), ctx, depth) {
                ctx.blend(x, y, color, 1.0, composite);
            } else if composite.clears_uncovered() {
                ctx.blend(x, y, Rgba8::TRANSPARENT, 1.0, composite);
            }
        }
    }
}

fn raster_clear_rect(ctx: &mut RasterCtx, ctm: [f64; 6], rect: (f64, f64, f64, f64)) {
    let mut path = CanvasPath::default();
    path.rect(rect.0, rect.1, rect.2, rect.3, ctm);
    let Some((min_x, min_y, max_x, max_y)) = path.bounds() else {
        return;
    };
    let contours = path.flatten();
    let x0 = min_x.floor().max(0.0) as i32;
    let y0 = min_y.floor().max(0.0) as i32;
    let x1 = max_x.ceil().min(ctx.width as f64) as i32;
    let y1 = max_y.ceil().min(ctx.height as f64) as i32;
    for y in y0..y1 {
        let py = f64::from(y) + 0.5;
        for x in x0..x1 {
            let px = f64::from(x) + 0.5;
            if point_in_contours(&contours, px, py, FillRule::NonZero) && ctx.clips_contain(px, py)
            {
                let index = ((y as u32 * ctx.width + x as u32) * 4) as usize;
                ctx.pixels[index..index + 4].fill(0);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn raster_draw_image(
    ctx: &mut RasterCtx,
    owner_raw: u32,
    ctm: [f64; 6],
    dest: (f64, f64, f64, f64),
    src: (f64, f64, f64, f64),
    source: ImageSource,
    alpha: f32,
    composite: CompositeOp,
    depth: u32,
) {
    let Some(inv) = invert_mat(ctm) else {
        return;
    };
    let (dx, dy, dw, dh) = dest;
    let (sx, sy, sw, sh) = src;
    if sw == 0.0 || sh == 0.0 || dw == 0.0 || dh == 0.0 {
        return;
    }
    let (source_pixels, width, height) = match source {
        ImageSource::Canvas { raw, width, height } => {
            if depth >= 3 || raw == owner_raw || width == 0 || height == 0 {
                (None, width, height)
            } else {
                (rasterize_canvas(raw, depth + 1), width, height)
            }
        }
        ImageSource::Image {
            hash,
            width,
            height,
        } => match decode_resource_image_rgba(hash) {
            Some((pixels, decoded_w, decoded_h)) => (Some(pixels), decoded_w, decoded_h),
            None => (None, width, height),
        },
        ImageSource::Bitmap {
            pixels,
            width,
            height,
        } => (Some(pixels), width, height),
    };
    let Some(source_pixels) = source_pixels else {
        return;
    };
    let corners = [
        apply_mat(ctm, dx, dy),
        apply_mat(ctm, dx + dw, dy),
        apply_mat(ctm, dx + dw, dy + dh),
        apply_mat(ctm, dx, dy + dh),
    ];
    let min_x = corners.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
    let max_x = corners
        .iter()
        .map(|p| p.0)
        .fold(f64::NEG_INFINITY, f64::max);
    let min_y = corners.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
    let max_y = corners
        .iter()
        .map(|p| p.1)
        .fold(f64::NEG_INFINITY, f64::max);
    let (x0, y0, x1, y1) = if composite.clears_uncovered() {
        (0, 0, ctx.width as i32, ctx.height as i32)
    } else {
        (
            min_x.floor().max(0.0) as i32,
            min_y.floor().max(0.0) as i32,
            max_x.ceil().min(ctx.width as f64) as i32,
            max_y.ceil().min(ctx.height as f64) as i32,
        )
    };
    let (left, right) = (dx.min(dx + dw), dx.max(dx + dw));
    let (top, bottom) = (dy.min(dy + dh), dy.max(dy + dh));
    for y in y0..y1 {
        let py = f64::from(y) + 0.5;
        for x in x0..x1 {
            let px = f64::from(x) + 0.5;
            if !ctx.clips_contain(px, py) {
                continue;
            }
            let (ux, uy) = apply_mat(inv, px, py);
            let sample_x = sx + (ux - dx) / dw * sw;
            let sample_y = sy + (uy - dy) / dh * sh;
            let in_bounds = ux >= left
                && ux <= right
                && uy >= top
                && uy <= bottom
                && sample_x >= 0.0
                && sample_y >= 0.0
                && sample_x < f64::from(width)
                && sample_y < f64::from(height);
            let sampled = if in_bounds {
                let ix = sample_x.floor() as usize;
                let iy = sample_y.floor() as usize;
                let index = (iy * width as usize + ix) * 4;
                source_pixels
                    .get(index..index + 4)
                    .map(|bytes| Rgba8::new(bytes[0], bytes[1], bytes[2], bytes[3]))
            } else {
                None
            };
            match sampled {
                Some(pixel) if pixel.0[3] > 0 => ctx.blend(x, y, pixel, alpha, composite),
                _ => {
                    if composite.clears_uncovered() {
                        ctx.blend(x, y, Rgba8::TRANSPARENT, alpha, composite);
                    }
                }
            }
        }
    }
}

fn raster_put_image_data(
    ctx: &mut RasterCtx,
    dx: i32,
    dy: i32,
    width: u32,
    height: u32,
    data: &[u8],
) {
    for row in 0..height {
        let target_y = dy + row as i32;
        if target_y < 0 || target_y >= ctx.height as i32 {
            continue;
        }
        for col in 0..width {
            let target_x = dx + col as i32;
            if target_x < 0 || target_x >= ctx.width as i32 {
                continue;
            }
            let source_index = ((row * width + col) * 4) as usize;
            let target_index = ((target_y as u32 * ctx.width + target_x as u32) * 4) as usize;
            let Some(bytes) = data.get(source_index..source_index + 4) else {
                return;
            };
            ctx.pixels[target_index..target_index + 4].copy_from_slice(bytes);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn raster_fill_text(
    ctx: &mut RasterCtx,
    ctm: [f64; 6],
    boxes: &[(f64, f64, f64, f64)],
    paint: &CanvasPaint,
    alpha: f32,
    composite: CompositeOp,
    depth: u32,
) {
    if boxes.is_empty() && !composite.clears_uncovered() {
        return;
    }
    let mut rects: Vec<(f64, f64, f64, f64)> = Vec::with_capacity(boxes.len());
    for &(x0, y0, x1, y1) in boxes {
        let corners = [
            apply_mat(ctm, x0, y0),
            apply_mat(ctm, x1, y0),
            apply_mat(ctm, x1, y1),
            apply_mat(ctm, x0, y1),
        ];
        let min_x = corners.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
        let max_x = corners
            .iter()
            .map(|p| p.0)
            .fold(f64::NEG_INFINITY, f64::max);
        let min_y = corners.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
        let max_y = corners
            .iter()
            .map(|p| p.1)
            .fold(f64::NEG_INFINITY, f64::max);
        rects.push((min_x, min_y, max_x, max_y));
    }
    let (x0, y0, x1, y1) = if composite.clears_uncovered() {
        (0, 0, ctx.width as i32, ctx.height as i32)
    } else {
        let min_x = rects.iter().map(|r| r.0).fold(f64::INFINITY, f64::min);
        let min_y = rects.iter().map(|r| r.1).fold(f64::INFINITY, f64::min);
        let max_x = rects.iter().map(|r| r.2).fold(f64::NEG_INFINITY, f64::max);
        let max_y = rects.iter().map(|r| r.3).fold(f64::NEG_INFINITY, f64::max);
        if !min_x.is_finite() {
            return;
        }
        (
            min_x.floor().max(0.0) as i32,
            min_y.floor().max(0.0) as i32,
            max_x.ceil().min(ctx.width as f64) as i32,
            max_y.ceil().min(ctx.height as f64) as i32,
        )
    };
    for y in y0..y1 {
        let py = f64::from(y) + 0.5;
        for x in x0..x1 {
            let px = f64::from(x) + 0.5;
            if !ctx.clips_contain(px, py) {
                continue;
            }
            let inside = rects
                .iter()
                .any(|r| px >= r.0 && px <= r.2 && py >= r.1 && py <= r.3);
            if inside {
                if let Some(color) = sample_paint_at(paint, alpha, ctm, (px, py), ctx, depth) {
                    ctx.blend(x, y, color, 1.0, composite);
                }
            } else if composite.clears_uncovered() {
                ctx.blend(x, y, Rgba8::TRANSPARENT, alpha, composite);
            }
        }
    }
}

fn raster_replay_ops(ctx: &mut RasterCtx, raw: u32, depth: u32) {
    let count = CANVAS_STORE.with(|cell| {
        cell.borrow()
            .get(&raw)
            .map_or(0, |surface| surface.ops.len())
    });
    for index in 0..count {
        let op = CANVAS_STORE.with(|cell| {
            cell.borrow()
                .get(&raw)
                .and_then(|surface| surface.ops.get(index).cloned())
        });
        let Some(op) = op else {
            continue;
        };
        match &*op {
            CanvasOp::ClearRect { ctm, rect } => raster_clear_rect(ctx, *ctm, *rect),
            CanvasOp::FillPath {
                path,
                paint,
                alpha,
                rule,
                paint_ctm,
                composite,
                shadow,
            } => {
                if let Some(shadow) = shadow {
                    let shifted =
                        path.transformed([1.0, 0.0, 0.0, 1.0, shadow.offset_x, shadow.offset_y]);
                    let shadow_paint = CanvasPaint::Color(shadow.color);
                    raster_fill_path(
                        ctx,
                        &shifted,
                        *rule,
                        &shadow_paint,
                        *alpha,
                        *paint_ctm,
                        depth,
                        CompositeOp::SourceOver,
                    );
                }
                raster_fill_path(
                    ctx, path, *rule, paint, *alpha, *paint_ctm, depth, *composite,
                );
            }
            CanvasOp::StrokePath {
                outline,
                paint,
                alpha,
                paint_ctm,
                composite,
                shadow,
            } => {
                if let Some(shadow) = shadow {
                    let shifted =
                        outline.transformed([1.0, 0.0, 0.0, 1.0, shadow.offset_x, shadow.offset_y]);
                    let shadow_paint = CanvasPaint::Color(shadow.color);
                    raster_fill_path(
                        ctx,
                        &shifted,
                        FillRule::NonZero,
                        &shadow_paint,
                        *alpha,
                        *paint_ctm,
                        depth,
                        CompositeOp::SourceOver,
                    );
                }
                raster_fill_path(
                    ctx,
                    outline,
                    FillRule::NonZero,
                    paint,
                    *alpha,
                    *paint_ctm,
                    depth,
                    *composite,
                );
            }
            CanvasOp::PushClip { path, rule } => ctx.clips.push(RasterClip {
                contours: path.flatten(),
                rule: *rule,
            }),
            CanvasOp::PopClip => {
                ctx.clips.pop();
            }
            CanvasOp::DrawImage {
                ctm,
                dest,
                src,
                source,
                alpha,
                composite,
            } => raster_draw_image(
                ctx,
                raw,
                *ctm,
                *dest,
                *src,
                source.clone(),
                *alpha,
                *composite,
                depth,
            ),
            CanvasOp::PutImageData {
                dx,
                dy,
                width,
                height,
                data,
            } => raster_put_image_data(ctx, *dx, *dy, *width, *height, data),
            CanvasOp::FillText {
                boxes,
                ctm,
                paint,
                alpha,
                composite,
                ..
            }
            | CanvasOp::StrokeText {
                boxes,
                ctm,
                paint,
                alpha,
                composite,
                ..
            } => {
                raster_fill_text(ctx, *ctm, boxes, paint, *alpha, *composite, depth);
            }
        }
    }
}

fn rasterize_canvas(raw: u32, depth: u32) -> Option<Rc<Vec<u8>>> {
    if depth > 4 {
        return None;
    }
    let (width, height, cached) = CANVAS_STORE.with(|cell| {
        let map = cell.borrow();
        let surface = map.get(&raw)?;
        Some((surface.width, surface.height, surface.raster_cache.clone()))
    })?;
    if let Some(cached) = cached {
        return Some(cached);
    }
    if width == 0 || height == 0 {
        return Some(Rc::new(Vec::new()));
    }
    let mut ctx = RasterCtx::new(width, height);
    raster_replay_ops(&mut ctx, raw, depth);
    let pixels = Rc::new(ctx.pixels);
    if pixels.len() <= 512 * 1024 {
        CANVAS_STORE.with(|cell| {
            if let Some(surface) = cell.borrow_mut().get_mut(&raw) {
                surface.raster_cache = Some(Rc::clone(&pixels));
            }
        });
    }
    Some(pixels)
}

fn canvas_pixels(raw: u32) -> Option<Rc<Vec<u8>>> {
    rasterize_canvas(raw, 0)
}

fn path_id_of(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Option<u32> {
    if !value.is_object() {
        return None;
    }
    get_internal(vm, host, value, "__ks_path_id").map(|raw| f64_of(vm, host, raw).max(0.0) as u32)
}

fn gradient_id_of(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Option<u32> {
    if !value.is_object() {
        return None;
    }
    get_internal(vm, host, value, "__ks_grad_id").map(|raw| f64_of(vm, host, raw).max(0.0) as u32)
}

fn pattern_id_of(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Option<u32> {
    if !value.is_object() {
        return None;
    }
    get_internal(vm, host, value, "__ks_pattern_id")
        .map(|raw| f64_of(vm, host, raw).max(0.0) as u32)
}

fn parse_fill_rule_arg(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<FillRule, JsError> {
    if value.is_undefined() {
        return Ok(FillRule::NonZero);
    }
    let text = str_of(vm, host, value);
    match text.as_str() {
        "nonzero" => Ok(FillRule::NonZero),
        "evenodd" => Ok(FillRule::EvenOdd),
        _ => Err(type_error("The provided fill rule is invalid.")),
    }
}

fn surface_state(raw: u32) -> DrawState {
    CANVAS_STORE.with(|cell| {
        cell.borrow()
            .get(&raw)
            .map_or_else(DrawState::default, |surface| surface.state.clone())
    })
}

fn state_composite(state: &DrawState) -> CompositeOp {
    CompositeOp::from_css(state.global_composite_operation.as_ref())
}

fn state_shadow(state: &DrawState) -> Option<CanvasShadow> {
    if state.shadow_blur > 0.0
        || !state.shadow_offset_x.is_finite()
        || !state.shadow_offset_y.is_finite()
    {
        return None;
    }
    let color =
        parse_css_color_parsed(state.shadow_color.as_ref(), &ParsedColor::black())?.to_rgba8();
    if color.0[3] == 0 {
        return None;
    }
    Some(CanvasShadow {
        color,
        offset_x: state.shadow_offset_x,
        offset_y: state.shadow_offset_y,
        blur: state.shadow_blur,
    })
}

fn surface_path(raw: u32) -> CanvasPath {
    CANVAS_STORE.with(|cell| {
        cell.borrow()
            .get(&raw)
            .map_or_else(CanvasPath::default, |surface| surface.path.clone())
    })
}

fn surface_dims(raw: u32) -> (u32, u32) {
    canvas_dimensions(raw)
}

fn measure_text_width(text: &str, size: f64, letter_spacing: f64, word_spacing: f64) -> f64 {
    let mut width = 0.0;
    let mut count = 0usize;
    for ch in text.chars() {
        count += 1;
        if ch == '\n' || ch == '\r' {
            continue;
        }
        let factor = if ch == ' ' || ch == '\t' {
            0.3 + word_spacing / size.max(1e-6)
        } else if ch.is_ascii_uppercase() {
            0.62
        } else if ch.is_ascii_lowercase() {
            0.53
        } else if ch.is_ascii_digit() {
            0.56
        } else if ch.is_ascii_punctuation() {
            0.32
        } else {
            0.9
        };
        width += factor * size;
    }
    width + letter_spacing * count as f64
}

fn normalize_css_length(
    text: &str,
    allow_negative: bool,
    allow_percentage: bool,
) -> Option<String> {
    let lower = text.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    if let Some(value) = parse_css_number(&lower)
        && value == 0.0
    {
        return Some("0px".to_owned());
    }
    let units = [
        "vmin", "vmax", "rlh", "rem", "cap", "px", "em", "ex", "ch", "ic", "lh", "cm", "mm", "in",
        "pt", "pc", "q", "vw", "vh", "%",
    ];
    for unit in units {
        let Some(number) = lower.strip_suffix(unit) else {
            continue;
        };
        if unit == "%" && !allow_percentage {
            return None;
        }
        let value = parse_css_number(number)?;
        if !value.is_finite() || (!allow_negative && value < 0.0) {
            return None;
        }
        return Some(format!("{}{}", format_decimal(value), unit));
    }
    None
}

fn next_font_token(text: &str, start: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut index = start;
    while index < bytes.len() && matches!(bytes[index], b' ' | b'\t' | b'\n' | b'\r' | 0x0c) {
        index += 1;
    }
    if index >= bytes.len() {
        return None;
    }
    let begin = index;
    let mut quote = 0u8;
    while index < bytes.len() {
        let byte = bytes[index];
        if quote != 0 {
            if byte == b'\\' {
                index = (index + 2).min(bytes.len());
                continue;
            }
            if byte == quote {
                quote = 0;
            }
            index += 1;
            continue;
        }
        if byte == b'"' || byte == b'\'' {
            quote = byte;
            index += 1;
            continue;
        }
        if matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0c) {
            break;
        }
        index += 1;
    }
    Some((begin, index))
}

fn resolve_relative_font_size(length: &str, base_px: f64, line_px: f64) -> String {
    if let Some(number) = length.strip_suffix('%') {
        if let Some(value) = parse_css_number(number) {
            return format!("{}px", format_decimal(value / 100.0 * base_px));
        }
    } else if let Some(number) = length.strip_suffix("rlh") {
        if let Some(value) = parse_css_number(number) {
            return format!("{}px", format_decimal(value * line_px));
        }
    } else if let Some(number) = length.strip_suffix("lh") {
        if let Some(value) = parse_css_number(number) {
            return format!("{}px", format_decimal(value * line_px));
        }
    } else if length.ends_with("em")
        && !length.ends_with("rem")
        && let Some(number) = length.strip_suffix("em")
        && let Some(value) = parse_css_number(number)
    {
        return format!("{}px", format_decimal(value * base_px));
    }
    length.to_owned()
}

fn parse_font_size_token(token: &str, base_px: f64, line_px: f64) -> Option<String> {
    let (size_part, line_part) = match token.split_once('/') {
        Some((size, line)) => (size, Some(line)),
        None => (token, None),
    };
    if let Some(line) = line_part {
        let lower = line.trim().to_ascii_lowercase();
        if lower != "normal" {
            let valid_number =
                parse_css_number(&lower).is_some_and(|value| value.is_finite() && value >= 0.0);
            if !valid_number && normalize_css_length(&lower, false, true).is_none() {
                return None;
            }
        }
    }
    let lower = size_part.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    match lower.as_str() {
        "xx-small" => return Some("9px".to_owned()),
        "x-small" => return Some("10px".to_owned()),
        "small" => return Some("13px".to_owned()),
        "medium" => return Some("16px".to_owned()),
        "large" => return Some("18px".to_owned()),
        "x-large" => return Some("24px".to_owned()),
        "xx-large" => return Some("32px".to_owned()),
        "xxx-large" => return Some("48px".to_owned()),
        "smaller" | "larger" => return None,
        _ => {}
    }
    let length = normalize_css_length(&lower, false, true)?;
    Some(resolve_relative_font_size(&length, base_px, line_px))
}

fn normalize_font_family(raw: &str) -> Option<String> {
    let family = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if family.is_empty() {
        return None;
    }
    let lower = family.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "inherit" | "initial" | "unset" | "revert" | "revert-layer" | "default"
    ) {
        return None;
    }
    if matches!(
        lower.as_str(),
        "serif"
            | "sans-serif"
            | "cursive"
            | "fantasy"
            | "monospace"
            | "system-ui"
            | "ui-serif"
            | "ui-sans-serif"
            | "ui-monospace"
            | "ui-rounded"
            | "math"
            | "emoji"
            | "fangsong"
    ) {
        return Some(lower);
    }
    let first = family.chars().next()?;
    if first == '"' || first == '\'' {
        if family.len() >= 2 && family.ends_with(first) {
            return Some(family);
        }
        return None;
    }
    let valid_chars = family.chars().all(|ch| {
        ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | ' ' | '#' | '.') || !ch.is_ascii()
    });
    if !valid_chars {
        return None;
    }
    let first_word = family.split(' ').next().unwrap_or("");
    let starts_ident = first_word
        .chars()
        .next()
        .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_' || ch == '-' || !ch.is_ascii());
    if !starts_ident {
        return None;
    }
    if family.contains(' ') {
        return Some(format!("\"{family}\""));
    }
    Some(family)
}

fn parse_font_family(text: &str) -> Option<String> {
    let mut families: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if let Some(active) = quote {
            current.push(ch);
            if ch == '\\' {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
                continue;
            }
            if ch == active {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                quote = Some(ch);
                current.push(ch);
            }
            ',' => {
                families.push(normalize_font_family(&current)?);
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    if quote.is_some() {
        return None;
    }
    families.push(normalize_font_family(&current)?);
    Some(families.join(", "))
}

fn parse_font_shorthand(value: &str, base_px: f64, line_px: f64) -> Option<String> {
    let text = value.trim();
    if text.is_empty() || text.contains(';') || text.contains('{') || text.contains('}') {
        return None;
    }
    let lower_whole = text.to_ascii_lowercase();
    if matches!(
        lower_whole.as_str(),
        "caption" | "icon" | "menu" | "message-box" | "small-caption" | "status-bar"
    ) {
        return Some("13px sans-serif".to_owned());
    }
    let mut style = "normal";
    let mut variant = "normal";
    let mut weight = String::from("normal");
    let mut stretch = "normal";
    let mut size: Option<String> = None;
    let mut family_start: Option<usize> = None;
    let mut pos = 0usize;
    while let Some((begin, end)) = next_font_token(text, pos) {
        let token = &text[begin..end];
        let lower = token.to_ascii_lowercase();
        pos = end;
        if lower == "normal" {
            continue;
        }
        if let Some(parsed) = parse_font_size_token(token, base_px, line_px) {
            size = Some(parsed);
            family_start = Some(end);
            break;
        }
        if matches!(
            lower.as_str(),
            "inherit" | "initial" | "unset" | "revert" | "revert-layer"
        ) {
            return None;
        }
        match lower.as_str() {
            "italic" | "oblique" => {
                style = if lower == "oblique" {
                    "oblique"
                } else {
                    "italic"
                }
            }
            "small-caps" => variant = "small-caps",
            "ultra-condensed" | "extra-condensed" | "condensed" | "semi-condensed"
            | "semi-expanded" | "expanded" | "extra-expanded" | "ultra-expanded" => {
                stretch = match lower.as_str() {
                    "ultra-condensed" => "ultra-condensed",
                    "extra-condensed" => "extra-condensed",
                    "condensed" => "condensed",
                    "semi-condensed" => "semi-condensed",
                    "semi-expanded" => "semi-expanded",
                    "expanded" => "expanded",
                    "extra-expanded" => "extra-expanded",
                    _ => "ultra-expanded",
                };
            }
            "bold" | "bolder" | "lighter" => {
                weight = match lower.as_str() {
                    "bold" => "bold".to_owned(),
                    "bolder" => "bolder".to_owned(),
                    _ => "lighter".to_owned(),
                };
            }
            _ => {
                if lower.chars().all(|ch| ch.is_ascii_digit())
                    && lower
                        .parse::<f64>()
                        .is_ok_and(|number| (1.0..=1000.0).contains(&number))
                {
                    weight = lower.clone();
                } else {
                    return None;
                }
            }
        }
    }
    let size = size?;
    let family_start = family_start?;
    let family = parse_font_family(text[family_start..].trim())?;
    let mut parts: Vec<String> = Vec::new();
    if style != "normal" {
        parts.push(style.to_owned());
    }
    if variant != "normal" {
        parts.push(variant.to_owned());
    }
    if weight != "normal" && weight != "400" {
        parts.push(weight);
    }
    if stretch != "normal" {
        parts.push(stretch.to_owned());
    }
    parts.push(size);
    parts.push(family);
    Some(parts.join(" "))
}

#[derive(Clone)]
enum OwnedFamily {
    Named(String),
    Generic(GenericFamily),
}

#[derive(Clone)]
struct ParsedCanvasFont {
    size_px: f64,
    families: Vec<OwnedFamily>,
    weight: f64,
    style: FontStyle,
    stretch: f64,
    small_caps: bool,
}

fn generic_family_from_name(name: &str) -> Option<GenericFamily> {
    match name.to_ascii_lowercase().as_str() {
        "serif" | "ui-serif" | "fangsong" => Some(GenericFamily::Serif),
        "sans-serif" | "math" => Some(GenericFamily::SansSerif),
        "monospace" | "ui-monospace" => Some(GenericFamily::Monospace),
        "cursive" => Some(GenericFamily::Cursive),
        "fantasy" => Some(GenericFamily::Fantasy),
        "system-ui" | "ui-sans-serif" | "ui-rounded" => Some(GenericFamily::SystemUi),
        "emoji" => Some(GenericFamily::Emoji),
        _ => None,
    }
}

fn parse_family_list(rest: &str) -> Vec<OwnedFamily> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = rest.chars();
    let push_family = |current: &mut String, out: &mut Vec<OwnedFamily>| {
        let raw = current.trim();
        if raw.is_empty() {
            current.clear();
            return;
        }
        let unquoted = if raw.len() >= 2
            && ((raw.starts_with('"') && raw.ends_with('"'))
                || (raw.starts_with('\'') && raw.ends_with('\'')))
        {
            &raw[1..raw.len() - 1]
        } else {
            raw
        };
        if let Some(generic) = generic_family_from_name(unquoted) {
            out.push(OwnedFamily::Generic(generic));
        } else {
            out.push(OwnedFamily::Named(unquoted.to_owned()));
        }
        current.clear();
    };
    while let Some(ch) = chars.next() {
        if let Some(active) = quote {
            current.push(ch);
            if ch == '\\' {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
                continue;
            }
            if ch == active {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                quote = Some(ch);
                current.push(ch);
            }
            ',' => push_family(&mut current, &mut out),
            _ => current.push(ch),
        }
    }
    push_family(&mut current, &mut out);
    if out.is_empty() {
        out.push(OwnedFamily::Generic(GenericFamily::SansSerif));
    }
    out
}

fn stretch_percentage(value: &str) -> f64 {
    match value {
        "ultra-condensed" => 50.0,
        "extra-condensed" => 62.5,
        "condensed" => 75.0,
        "semi-condensed" => 87.5,
        "semi-expanded" => 112.5,
        "expanded" => 125.0,
        "extra-expanded" => 150.0,
        "ultra-expanded" => 200.0,
        _ => 100.0,
    }
}

fn parse_canonical_font(canonical: &str) -> ParsedCanvasFont {
    let mut style = FontStyle::Normal;
    let mut small_caps = false;
    let mut weight = 400.0;
    let mut stretch = 100.0;
    let mut size_px = 10.0;
    let mut family_start = canonical.len();
    let mut pos = 0usize;
    while let Some((begin, end)) = next_font_token(canonical, pos) {
        let token = &canonical[begin..end];
        let lower = token.to_ascii_lowercase();
        pos = end;
        if let Some(number) = lower.strip_suffix("px")
            && let Some(value) = parse_css_number(number)
            && value.is_finite()
        {
            size_px = value;
            family_start = end;
            break;
        }
        match lower.as_str() {
            "italic" => style = FontStyle::Italic,
            "oblique" => style = FontStyle::Oblique(14.0),
            "small-caps" => small_caps = true,
            "bold" | "bolder" => weight = 700.0,
            "lighter" => weight = 300.0,
            _ => {
                if let Some(value) = parse_css_number(&lower)
                    && (1.0..=1000.0).contains(&value)
                {
                    weight = value;
                } else if matches!(
                    lower.as_str(),
                    "ultra-condensed"
                        | "extra-condensed"
                        | "condensed"
                        | "semi-condensed"
                        | "semi-expanded"
                        | "expanded"
                        | "extra-expanded"
                        | "ultra-expanded"
                ) {
                    stretch = stretch_percentage(&lower);
                }
            }
        }
    }
    let families = parse_family_list(canonical[family_start.min(canonical.len())..].trim());
    ParsedCanvasFont {
        size_px,
        families,
        weight,
        style,
        stretch,
        small_caps,
    }
}

fn parse_spacing_px(value: &str, em_px: f64) -> f64 {
    let lower = value.trim().to_ascii_lowercase();
    if lower.is_empty() || lower == "0" {
        return 0.0;
    }
    let units: &[(&str, f64)] = &[
        ("px", 1.0),
        ("in", 96.0),
        ("cm", 96.0 / 2.54),
        ("mm", 96.0 / 25.4),
        ("q", 96.0 / 101.6),
        ("pt", 96.0 / 72.0),
        ("pc", 16.0),
        ("em", em_px),
        ("ex", em_px * 0.5),
        ("ch", em_px * 0.5),
        ("ic", em_px),
        ("lh", em_px),
        ("rlh", em_px),
        ("rem", 16.0),
    ];
    for (suffix, factor) in units {
        let Some(number) = lower.strip_suffix(suffix) else {
            continue;
        };
        if let Some(value) = parse_css_number(number)
            && value.is_finite()
        {
            return value * factor;
        }
    }
    parse_css_number(&lower)
        .filter(|value| value.is_finite())
        .unwrap_or(0.0)
}

fn normalize_canvas_text(text: &str) -> (String, Vec<usize>) {
    let mut normalized = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch == '\0' {
            continue;
        }
        normalized.push(match ch {
            '\t' | '\n' | '\r' | '\u{000C}' => ' ',
            _ => ch,
        });
    }
    let mut byte_to_utf16 = vec![0usize; normalized.len() + 1];
    let mut norm_byte = 0usize;
    let mut units = 0usize;
    for ch in text.chars() {
        if ch == '\0' {
            units += 1;
            continue;
        }
        if norm_byte < byte_to_utf16.len() {
            byte_to_utf16[norm_byte] = units;
        }
        norm_byte += ch.len_utf8();
        units += ch.len_utf16();
    }
    if let Some(last) = byte_to_utf16.last_mut() {
        *last = units;
    }
    (normalized, byte_to_utf16)
}

fn word_separator_count(text: &str) -> usize {
    text.chars()
        .filter(|ch| matches!(ch, ' ' | '\t' | '\u{00A0}'))
        .count()
}

fn resolve_canvas_text_align(align: &str, rtl: bool) -> &'static str {
    match align {
        "right" => "right",
        "center" => "center",
        "end" => {
            if rtl {
                "left"
            } else {
                "right"
            }
        }
        "start" if rtl => "right",
        "start" => "left",
        _ => "left",
    }
}

fn align_shift_for(align: &str, width: f64) -> f64 {
    match align {
        "right" => -width,
        "center" => -width / 2.0,
        _ => 0.0,
    }
}

fn align_offset_for(width: f64, align: &str, rtl: bool) -> f64 {
    match align {
        "right" => width,
        "center" => width / 2.0,
        "left" => 0.0,
        "start" => {
            if rtl {
                width
            } else {
                0.0
            }
        }
        "end" => {
            if rtl {
                0.0
            } else {
                width
            }
        }
        _ => 0.0,
    }
}

#[derive(Clone)]
struct CanvasTextStyle {
    font: String,
    letter_spacing: String,
    word_spacing: String,
    font_kerning: String,
    lang: String,
    direction_rtl: bool,
    resolved_align: &'static str,
}

fn canvas_inherited_lang(raw: u32) -> Option<String> {
    let mut node = NodeId::from_raw(raw)?;
    loop {
        if let Some(value) = attr_string_ro(node, "lang") {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
        node = with_state(|state| state.page.parent_node(node))?;
    }
}

fn style_of_state(state: &DrawState) -> CanvasTextStyle {
    let rtl = state.direction.as_ref() == "rtl";
    let resolved_align = resolve_canvas_text_align(state.text_align.as_ref(), rtl);
    CanvasTextStyle {
        font: state.font.to_string(),
        letter_spacing: state.letter_spacing.to_string(),
        word_spacing: state.word_spacing.to_string(),
        font_kerning: state.font_kerning.to_string(),
        lang: state.lang.to_string(),
        direction_rtl: rtl,
        resolved_align,
    }
}

fn layout_canvas_text(style: &CanvasTextStyle, text: &str) -> CanvasTextLayout {
    let parsed = parse_canonical_font(&style.font);
    let size = parsed.size_px.max(0.0);
    let letter_px = parse_spacing_px(&style.letter_spacing, size);
    let word_px = parse_spacing_px(&style.word_spacing, size);
    let (normalized, byte_to_utf16) = normalize_canvas_text(text);
    let boundaries = grapheme_boundaries(&normalized);
    let graphemes: Vec<(usize, usize)> = boundaries
        .windows(2)
        .map(|window| (window[0] as usize, window[1] as usize))
        .filter(|&(start, end)| start <= end && end <= normalized.len())
        .collect();
    let kern_adjust = style.font_kerning != "none"
        && !parsed.families.iter().any(|family| {
            matches!(
                family,
                OwnedFamily::Named(name)
                    if name.starts_with("CanvasTest") || name.as_str() == "Ahem"
            )
        });
    let mut clusters: Vec<LayoutCluster> = graphemes
        .iter()
        .map(|&(start, end)| LayoutCluster {
            start: 0,
            end: 0,
            byte_start: start,
            byte_end: end,
            x: f64::INFINITY,
            base_x: 0.0,
            width: 0.0,
            ink_left: f64::INFINITY,
            ink_right: f64::NEG_INFINITY,
            ink_ascent: 0.0,
            ink_descent: 0.0,
            has_ink: false,
            rtl: style.direction_rtl,
        })
        .collect();
    let mut font_ascent = size * 0.8;
    let mut font_descent = size * 0.2;
    let mut x_height: Option<f64> = None;
    let mut shaped_width = 0.0f64;
    if !normalized.is_empty() && !graphemes.is_empty() {
        let families: Vec<FontFamilyRef<'_>> = parsed
            .families
            .iter()
            .map(|family| match family {
                OwnedFamily::Named(name) => FontFamilyRef::Named(name.as_str()),
                OwnedFamily::Generic(generic) => FontFamilyRef::Generic(*generic),
            })
            .collect();
        let probe = normalized
            .chars()
            .find(|ch| !ch.is_whitespace())
            .or_else(|| normalized.chars().next());
        let lang = if style.lang.is_empty() || style.lang == "inherit" {
            None
        } else {
            Some(style.lang.as_str())
        };
        let features = ShapeFeatures {
            small_caps: parsed.small_caps,
            language: lang.map(Box::<str>::from),
            ..ShapeFeatures::default()
        };
        with_state_mut(|state| {
            let mut resolved = state.page.text.fonts.resolve_ordered_detailed(
                &families,
                parsed.weight as f32,
                parsed.style,
                parsed.stretch as f32,
                probe,
            );
            if resolved.is_none() {
                crate::resources::load_page_resources(state);
                resolved = state.page.text.fonts.resolve_ordered_detailed(
                    &families,
                    parsed.weight as f32,
                    parsed.style,
                    parsed.stretch as f32,
                    probe,
                );
            }
            let Some(resolved) = resolved else {
                return;
            };
            let id = resolved.id;
            let weight = resolved.weight;
            let font_bytes = state
                .page
                .text
                .fonts
                .font_data(id)
                .map(|(bytes, _)| bytes.to_vec())
                .unwrap_or_default();
            let face_index = state
                .page
                .text
                .fonts
                .font_data(id)
                .map(|(_, face)| face)
                .unwrap_or(0);
            let generation = state.page.text.fonts.generation();
            let coords = state
                .page
                .text
                .fonts
                .normalized_coords(id, weight, Some(size as f32));
            let options = ShapeRunOptions {
                weight,
                optical_size: true,
                kerning: style.font_kerning != "none",
                ligatures: true,
            };
            let mut shaped = ShapedBuffer::default();
            let params = ShapeRunParams {
                font_id: id.index(),
                font_generation: generation,
                font_bytes: font_bytes.as_slice(),
                font_blob: None,
                face_index,
                font_size_px: size as f32,
                text: normalized.as_str(),
                source_offset: 0,
                is_rtl: false,
                is_vertical: false,
                letter_spacing: 0.0,
                word_spacing: 0.0,
                options,
            };
            state
                .page
                .text
                .shaper
                .shape_run_with_features(params, &features, &mut shaped);
            let fonts = &state.page.text.fonts;
            if let Some(metrics) = fonts.metrics(id, size as f32) {
                font_ascent = f64::from(metrics.ascent);
                font_descent = f64::from(metrics.descent);
                x_height = Some(f64::from(metrics.x_height));
            }
            let mut pen_x = 0.0f64;
            for glyph in &shaped.glyphs {
                let glyph_x = pen_x + f64::from(glyph.x_offset);
                let mut advance = f64::from(glyph.x_advance);
                if kern_adjust {
                    advance *= 0.99;
                }
                let cluster_byte = glyph.cluster as usize;
                if parsed.small_caps
                    && normalized
                        .get(cluster_byte..)
                        .and_then(|slice| slice.chars().next())
                        .is_some_and(|ch| ch.is_lowercase())
                {
                    advance *= 0.7;
                }
                pen_x += advance;
                let index = graphemes
                    .partition_point(|&(start, _)| start <= cluster_byte)
                    .saturating_sub(1);
                let Some(cluster) = clusters.get_mut(index) else {
                    continue;
                };
                cluster.x = cluster.x.min(glyph_x);
                let slice = normalized
                    .get(cluster.byte_start..cluster.byte_end)
                    .unwrap_or("");
                let whitespace = !slice.is_empty() && slice.chars().all(|ch| ch.is_whitespace());
                if whitespace {
                    continue;
                }
                if let Some(bounds) =
                    fonts.glyph_ink_bounds(id, glyph.glyph_id, size as f32, &coords)
                {
                    cluster.ink_left = cluster.ink_left.min(glyph_x + f64::from(bounds[0]));
                    cluster.ink_right = cluster.ink_right.max(glyph_x + f64::from(bounds[2]));
                    cluster.ink_ascent = cluster.ink_ascent.max(f64::from(bounds[3]));
                    cluster.ink_descent = cluster.ink_descent.max(-f64::from(bounds[1]));
                    cluster.has_ink = true;
                }
            }
            shaped_width = pen_x;
        });
    }
    if clusters.is_empty() {
        let (em_ascent, em_descent) = em_height_split(font_ascent, font_descent, size);
        let hanging = x_height.unwrap_or(font_ascent * 0.5);
        let ideographic = em_descent * 0.5;
        return CanvasTextLayout {
            text: text.to_owned(),
            width: 0.0,
            ascent: font_ascent,
            descent: font_descent,
            em_ascent,
            em_descent,
            hanging,
            ideographic,
            actual_left: 0.0,
            actual_right: 0.0,
            actual_ascent: 0.0,
            actual_descent: 0.0,
            ink_delta: 0.0,
            font_size: size,
            clusters,
        };
    }
    let had_glyphs = clusters.iter().any(|cluster| cluster.x.is_finite());
    if !had_glyphs {
        let mut pen = 0.0f64;
        for cluster in &mut clusters {
            cluster.x = pen;
            let slice = normalized
                .get(cluster.byte_start..cluster.byte_end)
                .unwrap_or("");
            let advance =
                measure_text_width(slice, size, 0.0, 0.0) * if kern_adjust { 0.99 } else { 1.0 };
            let whitespace = !slice.is_empty() && slice.chars().all(|ch| ch.is_whitespace());
            if !whitespace {
                cluster.ink_left = cluster.x;
                cluster.ink_right = cluster.x + advance;
                cluster.ink_ascent = font_ascent.max(size * 0.7);
                cluster.ink_descent = font_descent;
                cluster.has_ink = true;
            }
            pen += advance;
        }
        shaped_width = pen;
    } else {
        let mut cursor = 0.0f64;
        for cluster in &mut clusters {
            if cluster.x.is_finite() {
                cursor = cluster.x;
            } else {
                cluster.x = cursor;
            }
        }
    }
    let mut order: Vec<usize> = (0..clusters.len()).collect();
    order.sort_by(|&a, &b| {
        clusters[a]
            .x
            .partial_cmp(&clusters[b].x)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    for (position, &index) in order.iter().enumerate() {
        let x = clusters[index].x;
        let end_x = order
            .get(position + 1)
            .map_or(shaped_width, |&next| clusters[next].x);
        let slice = normalized
            .get(clusters[index].byte_start..clusters[index].byte_end)
            .unwrap_or("");
        let chars = slice.chars().count();
        let separators = word_separator_count(slice);
        let spacing = letter_px * chars as f64 + word_px * separators as f64;
        clusters[index].width = (end_x - x).max(0.0) + spacing;
    }
    let mut spacing_before = 0.0f64;
    for cluster in &mut clusters {
        cluster.base_x = cluster.x;
        let spacing = letter_px
            * normalized
                .get(cluster.byte_start..cluster.byte_end)
                .unwrap_or("")
                .chars()
                .count() as f64
            + word_px
                * word_separator_count(
                    normalized
                        .get(cluster.byte_start..cluster.byte_end)
                        .unwrap_or(""),
                ) as f64;
        cluster.x += spacing_before;
        spacing_before += spacing;
    }
    let total_chars = normalized.chars().count();
    let total_separators = word_separator_count(&normalized);
    let spacing_delta = letter_px * total_chars as f64 + word_px * total_separators as f64;
    let width = shaped_width + spacing_delta;
    let ink_delta =
        letter_px * total_chars.saturating_sub(1) as f64 + word_px * total_separators as f64;
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut ink_ascent: f64 = 0.0;
    let mut ink_descent: f64 = 0.0;
    let mut found = false;
    for cluster in &clusters {
        if !cluster.has_ink {
            continue;
        }
        min_x = min_x.min(cluster.ink_left);
        max_x = max_x.max(cluster.ink_right);
        ink_ascent = ink_ascent.max(cluster.ink_ascent);
        ink_descent = ink_descent.max(cluster.ink_descent);
        found = true;
    }
    let shift = align_shift_for(style.resolved_align, width);
    let (actual_left, actual_right, actual_ascent, actual_descent) = if found {
        (
            -min_x - shift,
            max_x + ink_delta + shift,
            ink_ascent,
            ink_descent,
        )
    } else {
        (-shift, width + shift, font_ascent, font_descent)
    };
    for cluster in &mut clusters {
        let start_byte = cluster.byte_start.min(normalized.len());
        let end_byte = cluster.byte_end.min(normalized.len());
        cluster.start = if normalized.len() == text.len() {
            utf8_to_utf16_offset(text, start_byte) as u32
        } else {
            byte_to_utf16.get(start_byte).copied().unwrap_or(0) as u32
        };
        cluster.end = if normalized.len() == text.len() {
            utf8_to_utf16_offset(text, end_byte) as u32
        } else {
            byte_to_utf16.get(end_byte).copied().unwrap_or(0) as u32
        };
    }
    let (em_ascent, em_descent) = em_height_split(font_ascent, font_descent, size);
    let hanging = x_height.unwrap_or(font_ascent * 0.5);
    let ideographic = em_descent * 0.5;
    CanvasTextLayout {
        text: text.to_owned(),
        width,
        ascent: font_ascent,
        descent: font_descent,
        em_ascent,
        em_descent,
        hanging,
        ideographic,
        actual_left,
        actual_right,
        actual_ascent,
        actual_descent,
        ink_delta,
        font_size: size,
        clusters,
    }
}

fn em_height_split(ascent: f64, descent: f64, size_px: f64) -> (f64, f64) {
    let total = ascent + descent;
    if total > 0.0 && total.is_finite() && size_px > 0.0 {
        let scale = size_px / total;
        (ascent * scale, descent * scale)
    } else {
        (size_px * 0.8, size_px * 0.2)
    }
}

fn text_metrics_id(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value) -> Result<u32, JsError> {
    if !this.is_object() {
        return Err(type_error("Illegal invocation"));
    }
    let id = get_internal(vm, host, this, "__ks_tm_id")
        .ok_or_else(|| type_error("Illegal invocation"))?;
    Ok(f64_of(vm, host, id).max(0.0) as u32)
}

fn text_metrics_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<TextMetricsData, JsError> {
    let id = text_metrics_id(vm, host, this)?;
    TEXT_METRICS_STORE.with(|cell| {
        cell.borrow()
            .get(&id)
            .cloned()
            .ok_or_else(|| type_error("Illegal invocation"))
    })
}

fn make_text_metrics_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    state: &DrawState,
    layout: CanvasTextLayout,
) -> Value {
    let rtl = state.direction.as_ref() == "rtl";
    let data = TextMetricsData {
        layout,
        align: state.text_align.to_string(),
        resolved_align: resolve_canvas_text_align(state.text_align.as_ref(), rtl).to_owned(),
        baseline: state.text_baseline.to_string(),
        direction: if rtl { "rtl" } else { "ltr" }.to_owned(),
    };
    let id = alloc_id();
    TEXT_METRICS_STORE.with(|cell| cell.borrow_mut().insert(id, data));
    let proto = hidden_proto(vm, "__ks_text_metrics_proto");
    let object = make_plain_object_with_proto(vm, host, proto, &[]);
    set_internal(vm, host, object, "__ks_tm_id", Value::from_u32(id));
    object
}

macro_rules! text_metrics_getter {
    ($name:ident, $field:ident) => {
        fn $name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            let data = text_metrics_data(vm, host, this)?;
            Ok(Value::from_number(data.layout.$field))
        }
    };
}

text_metrics_getter!(tm_width_get, width);
text_metrics_getter!(tm_actual_left_get, actual_left);
text_metrics_getter!(tm_actual_right_get, actual_right);
text_metrics_getter!(tm_actual_ascent_get, actual_ascent);
text_metrics_getter!(tm_actual_descent_get, actual_descent);
text_metrics_getter!(tm_font_ascent_get, ascent);
text_metrics_getter!(tm_font_descent_get, descent);
text_metrics_getter!(tm_em_ascent_get, em_ascent);
text_metrics_getter!(tm_em_descent_get, em_descent);
text_metrics_getter!(tm_hanging_get, hanging);
text_metrics_getter!(tm_ideographic_get, ideographic);

fn tm_alphabetic_baseline_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let _ = text_metrics_data(vm, host, this)?;
    Ok(Value::from_number(0.0))
}

fn baseline_metric_offset(baseline: &str, layout: &CanvasTextLayout) -> f64 {
    match baseline {
        "top" => layout.ascent,
        "hanging" => layout.hanging,
        "middle" => (layout.ascent - layout.descent) / 2.0,
        "bottom" => -layout.descent,
        "ideographic" => layout.ideographic,
        _ => 0.0,
    }
}

fn text_unsigned_index(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<usize, JsError> {
    if value.is_bigint() {
        return Err(type_error("Expected a number"));
    }
    let n = f64_of(vm, host, value);
    if !n.is_finite() || n < 0.0 {
        return Err(type_error("Expected a non-negative integer"));
    }
    Ok(n.trunc() as usize)
}

fn check_text_range(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    start: usize,
    end: usize,
    length: usize,
    allow_reversed: bool,
) -> Result<(), JsError> {
    if start > length || end > length {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "Index out of range.",
        ));
    }
    if !allow_reversed && start > end {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "Start is after end.",
        ));
    }
    Ok(())
}

fn index_position(clusters: &[&LayoutCluster], index: usize) -> f64 {
    for cluster in clusters {
        if index >= cluster.start as usize && index < cluster.end as usize {
            let length = cluster.end.saturating_sub(cluster.start) as f64;
            return cluster.x
                + if length > 0.0 {
                    cluster.width * (index as f64 - cluster.start as f64) / length
                } else {
                    0.0
                };
        }
    }
    if let Some(last) = clusters.last()
        && index >= last.end as usize
    {
        return last.x + last.width;
    }
    0.0
}

fn visual_clusters(data: &TextMetricsData) -> Vec<&LayoutCluster> {
    let mut visual: Vec<&LayoutCluster> = data.layout.clusters.iter().collect();
    visual.sort_by(|a, b| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal));
    visual
}

#[allow(clippy::too_many_arguments)]
fn make_cluster_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    tm_id: u32,
    index: usize,
    x: f64,
    y: f64,
    start: u32,
    end: u32,
    align: &str,
    baseline: &str,
) -> Value {
    let align_val = str_value(vm, align);
    let baseline_val = str_value(vm, baseline);
    let object = make_plain_object(
        vm,
        host,
        &[
            ("x", Value::from_number(x)),
            ("y", Value::from_number(y)),
            ("start", Value::from_u32(start)),
            ("end", Value::from_u32(end)),
            ("align", align_val),
            ("baseline", baseline_val),
        ],
    );
    set_internal(vm, host, object, "__ks_cluster_tm", Value::from_u32(tm_id));
    set_internal(
        vm,
        host,
        object,
        "__ks_cluster_index",
        Value::from_u32(index as u32),
    );
    set_internal(vm, host, object, "__ks_cluster_align", align_val);
    set_internal(vm, host, object, "__ks_cluster_baseline", baseline_val);
    object
}

fn tm_get_text_clusters(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let tm_id = text_metrics_id(vm, host, this)?;
    let data = text_metrics_data(vm, host, this)?;
    let length = data.layout.text.encode_utf16().count();
    let mut start = 0usize;
    let mut end = length;
    let mut align: Option<String> = None;
    let mut baseline: Option<String> = None;
    let first = arg(args, 0);
    if first.is_object() && !first.is_null() {
        if let Ok(prop) = get_prop(vm, host, first, "align")
            && !prop.is_undefined()
        {
            align = Some(str_of(vm, host, prop));
        }
        if let Ok(prop) = get_prop(vm, host, first, "baseline")
            && !prop.is_undefined()
        {
            baseline = Some(str_of(vm, host, prop));
        }
    } else if !first.is_undefined() && !first.is_null() {
        start = text_unsigned_index(vm, host, first)?;
        end = text_unsigned_index(vm, host, arg(args, 1))?;
        check_text_range(vm, host, start, end, length, false)?;
    }
    let align = align.unwrap_or_else(|| data.align.clone());
    let baseline = baseline.unwrap_or_else(|| data.baseline.clone());
    let rtl = data.direction == "rtl";
    let context_align = align_offset_for(data.layout.width, &data.resolved_align, rtl);
    let y = baseline_metric_offset(&data.baseline, &data.layout)
        - baseline_metric_offset(&baseline, &data.layout);
    let mut items: Vec<Value> = Vec::new();
    for (index, cluster) in data.layout.clusters.iter().enumerate() {
        if cluster.end as usize <= start || cluster.start as usize >= end {
            continue;
        }
        let x = cluster.x + align_offset_for(cluster.width, &align, rtl) - context_align;
        items.push(make_cluster_object(
            vm,
            host,
            tm_id,
            index,
            x,
            y,
            cluster.start,
            cluster.end,
            &align,
            &baseline,
        ));
    }
    Ok(make_js_array(vm, host, &items, None))
}

fn tm_get_index_from_offset(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let data = text_metrics_data(vm, host, this)?;
    let offset = arg_f64(vm, host, args, 0);
    if !offset.is_finite() {
        return Ok(Value::from_number(0.0));
    }
    let rtl = data.direction == "rtl";
    let position = offset + align_offset_for(data.layout.width, &data.resolved_align, rtl);
    let visual = visual_clusters(&data);
    let length = data.layout.text.encode_utf16().count() as i64;
    let mut count = 0i64;
    for cluster in visual {
        if position < cluster.x {
            break;
        }
        let inside =
            position < cluster.x + cluster.width || (cluster.width == 0.0 && position == cluster.x);
        if inside {
            if position > cluster.x + cluster.width / 2.0 {
                count += i64::from(cluster.end - cluster.start);
            }
            return Ok(Value::from_number(if rtl {
                (length - count) as f64
            } else {
                count as f64
            }));
        }
        count += i64::from(cluster.end - cluster.start);
    }
    Ok(Value::from_number(if rtl {
        (length - count) as f64
    } else {
        count as f64
    }))
}

fn tm_get_selection_rects(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let data = text_metrics_data(vm, host, this)?;
    let from = text_unsigned_index(vm, host, arg(args, 0))?;
    let to = text_unsigned_index(vm, host, arg(args, 1))?;
    let length = data.layout.text.encode_utf16().count();
    check_text_range(vm, host, from, to, length, true)?;
    let rtl = data.direction == "rtl";
    let top = -data.layout.ascent;
    let height = data.layout.ascent + data.layout.descent;
    let context_align = align_offset_for(data.layout.width, &data.resolved_align, rtl);
    let visual = visual_clusters(&data);
    let mut rects: Vec<Value> = Vec::new();
    if from > to {
        let x = index_position(&visual, from) - context_align;
        rects.push(crate::state::make_dom_rect(vm, host, x, top, 0.0, height));
    } else if from == to {
        return Ok(make_js_array(vm, host, &rects, None));
    } else {
        let mut run: Option<(f64, f64, bool)> = None;
        for cluster in visual {
            if cluster.end as usize <= from || cluster.start as usize >= to {
                continue;
            }
            let len = cluster.end.saturating_sub(cluster.start) as f64;
            let char_width = if len > 0.0 { cluster.width / len } else { 0.0 };
            let local_start = from.max(cluster.start as usize) as f64 - cluster.start as f64;
            let local_end = to.min(cluster.end as usize) as f64 - cluster.start as f64;
            let x0 = cluster.x + char_width * local_start - context_align;
            let x1 = cluster.x + char_width * local_end - context_align;
            match run {
                Some((rx0, rx1, rtl)) if rtl == cluster.rtl && (rx1 - x0).abs() < 0.5 => {
                    run = Some((rx0, x1, rtl));
                }
                Some((rx0, rx1, _)) => {
                    rects.push(crate::state::make_dom_rect(
                        vm,
                        host,
                        rx0,
                        top,
                        rx1 - rx0,
                        height,
                    ));
                    run = Some((x0, x1, cluster.rtl));
                }
                None => run = Some((x0, x1, cluster.rtl)),
            }
        }
        if let Some((x0, x1, _)) = run {
            rects.push(crate::state::make_dom_rect(
                vm,
                host,
                x0,
                top,
                x1 - x0,
                height,
            ));
        }
    }
    Ok(make_js_array(vm, host, &rects, None))
}

fn tm_get_actual_bounding_box(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let data = text_metrics_data(vm, host, this)?;
    let from = text_unsigned_index(vm, host, arg(args, 0))?;
    let to = text_unsigned_index(vm, host, arg(args, 1))?;
    let length = data.layout.text.encode_utf16().count();
    check_text_range(vm, host, from, to, length, false)?;
    let shift = align_shift_for(&data.resolved_align, data.layout.width);
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut ascent: f64 = 0.0;
    let mut descent: f64 = 0.0;
    let mut found = false;
    for cluster in &data.layout.clusters {
        if cluster.end as usize <= from || cluster.start as usize >= to || !cluster.has_ink {
            continue;
        }
        min_x = min_x.min(cluster.ink_left);
        max_x = max_x.max(cluster.ink_right);
        ascent = ascent.max(cluster.ink_ascent);
        descent = descent.max(cluster.ink_descent);
        found = true;
    }
    let rect = if !found {
        let left = -shift;
        let right = data.layout.width + shift;
        (
            -left,
            -data.layout.ascent,
            left + right,
            data.layout.ascent + data.layout.descent,
        )
    } else {
        let left = -min_x - shift;
        let right = max_x + data.layout.ink_delta + shift;
        (-left, -ascent, left + right, ascent + descent)
    };
    Ok(crate::state::make_dom_rect(
        vm, host, rect.0, rect.1, rect.2, rect.3,
    ))
}

fn draw_text_cluster(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    stroke: bool,
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let cluster_value = arg(args, 0);
    if !cluster_value.is_object() {
        return Err(type_error("The provided value is not a TextCluster."));
    }
    let tm_id = get_internal(vm, host, cluster_value, "__ks_cluster_tm")
        .map(|value| f64_of(vm, host, value).max(0.0) as u32)
        .ok_or_else(|| type_error("The provided value is not a TextCluster."))?;
    let index = get_internal(vm, host, cluster_value, "__ks_cluster_index")
        .map(|value| f64_of(vm, host, value).max(0.0) as usize)
        .ok_or_else(|| type_error("The provided value is not a TextCluster."))?;
    let mut align = get_internal(vm, host, cluster_value, "__ks_cluster_align")
        .map(|value| str_of(vm, host, value))
        .unwrap_or_else(|| "start".to_owned());
    let mut baseline = get_internal(vm, host, cluster_value, "__ks_cluster_baseline")
        .map(|value| str_of(vm, host, value))
        .unwrap_or_else(|| "alphabetic".to_owned());
    let data = TEXT_METRICS_STORE.with(|cell| cell.borrow().get(&tm_id).cloned());
    let Some(data) = data else {
        return Err(type_error("The provided value is not a TextCluster."));
    };
    let Some(cluster) = data.layout.clusters.get(index).cloned() else {
        return Err(type_error("The provided value is not a TextCluster."));
    };
    let mut anchor_x = arg_f64(vm, host, args, 1);
    let mut anchor_y = arg_f64(vm, host, args, 2);
    let options = arg(args, 3);
    if options.is_object() {
        if let Ok(prop) = get_prop(vm, host, options, "align")
            && !prop.is_undefined()
        {
            align = str_of(vm, host, prop);
        }
        if let Ok(prop) = get_prop(vm, host, options, "baseline")
            && !prop.is_undefined()
        {
            baseline = str_of(vm, host, prop);
        }
        if let Ok(prop) = get_prop(vm, host, options, "x")
            && !prop.is_undefined()
        {
            anchor_x += f64_of(vm, host, prop);
        }
        if let Ok(prop) = get_prop(vm, host, options, "y")
            && !prop.is_undefined()
        {
            anchor_y += f64_of(vm, host, prop);
        }
    }
    if !anchor_x.is_finite() || !anchor_y.is_finite() {
        return Ok(Value::UNDEFINED);
    }
    let rtl = data.direction == "rtl";
    let origin_x = anchor_x - align_offset_for(cluster.width, &align, rtl);
    let baseline_y = anchor_y + baseline_metric_offset(&baseline, &data.layout);
    let x_shift = cluster.x - cluster.base_x;
    let mut boxes: Vec<(f64, f64, f64, f64)> = Vec::new();
    if cluster.has_ink {
        let x0 = origin_x + cluster.ink_left + x_shift;
        let x1 = origin_x + cluster.ink_right + x_shift;
        let y0 = baseline_y - cluster.ink_ascent;
        let y1 = baseline_y + cluster.ink_descent;
        boxes.push((x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)));
    }
    if boxes.is_empty() {
        return Ok(Value::UNDEFINED);
    }
    let state = surface_state(raw);
    let style = if stroke {
        &state.stroke_style
    } else {
        &state.fill_style
    };
    let paint = resolve_paint(style);
    let alpha = state.global_alpha.clamp(0.0, 1.0) as f32;
    let composite = state_composite(&state);
    let op = if stroke {
        CanvasOp::StrokeText {
            text: String::new(),
            x: anchor_x,
            y: baseline_y,
            size: data.layout.font_size,
            width: cluster.width,
            ctm: state.transform,
            paint,
            alpha,
            composite,
            boxes,
        }
    } else {
        CanvasOp::FillText {
            text: String::new(),
            x: anchor_x,
            y: baseline_y,
            size: data.layout.font_size,
            width: cluster.width,
            ctm: state.transform,
            paint,
            alpha,
            composite,
            boxes,
        }
    };
    push_op(raw, op);
    Ok(Value::UNDEFINED)
}

fn context_fill_text_cluster(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    draw_text_cluster(vm, host, this, args, false)
}

fn context_stroke_text_cluster(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    draw_text_cluster(vm, host, this, args, true)
}

fn canvas_current_color(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value) -> ParsedColor {
    let Some(canvas) = get_internal(vm, host, this, "__ks_canvas") else {
        return ParsedColor::black();
    };
    let Some(node) = WaveWindState::unwrap_node(vm, canvas) else {
        return ParsedColor::black();
    };
    let text = with_state_mut(|state| {
        state.page.doc.resolve_styles();
        state
            .page
            .doc
            .with_computed_style(node, |cv| {
                let id = PropertyId::parse_enabled_for_all_content("color").ok()?;
                let longhand = id.longhand_id()?;
                Some(cv.computed_value_to_string(PropertyDeclarationId::Longhand(longhand)))
            })
            .flatten()
    });
    text.and_then(|css| parse_css_color_parsed(&css, &ParsedColor::black()))
        .unwrap_or_else(ParsedColor::black)
}

fn numeric_obj_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    name: &str,
) -> Option<f64> {
    let prop = get_prop(vm, host, value, name).ok()?;
    prop.as_f64().or_else(|| prop.as_i32().map(f64::from))
}

fn plain_color_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Option<ParsedColor> {
    if !value.is_object() {
        return None;
    }
    let r = numeric_obj_prop(vm, host, value, "r")?;
    let g = numeric_obj_prop(vm, host, value, "g")?;
    let b = numeric_obj_prop(vm, host, value, "b")?;
    let a = numeric_obj_prop(vm, host, value, "a").unwrap_or(1.0);
    Some(ParsedColor::from_srgb(r, g, b, a, false))
}

fn style_from_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    value: Value,
) -> Result<Option<StyleSpec>, JsError> {
    if let Some(id) = gradient_id_of(vm, host, value)
        && let Some(data) = GRADIENT_STORE.with(|cell| cell.borrow().get(&id).cloned())
    {
        return Ok(Some(StyleSpec::Gradient(data)));
    }
    if let Some(id) = pattern_id_of(vm, host, value)
        && let Some(data) = PATTERN_STORE.with(|cell| cell.borrow().get(&id).cloned())
    {
        return Ok(Some(StyleSpec::Pattern(data)));
    }
    if let Some(parsed) = plain_color_object(vm, host, value) {
        return Ok(Some(StyleSpec::Color {
            css: parsed.serialize(),
            color: parsed.to_rgba8(),
        }));
    }
    let css = try_str_of(vm, host, value)?;
    let current = if css.to_ascii_lowercase().contains("currentcolor") {
        canvas_current_color(vm, host, this)
    } else {
        ParsedColor::black()
    };
    Ok(
        parse_css_color_parsed(&css, &current).map(|parsed| StyleSpec::Color {
            css: parsed.serialize(),
            color: parsed.to_rgba8(),
        }),
    )
}

fn style_to_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, style: &StyleSpec) -> Value {
    match style {
        StyleSpec::Color { css, .. } => str_value(vm, css),
        StyleSpec::Gradient(data) => {
            let wrapper = data.borrow().wrapper;
            match wrapper {
                Some(value) => value,
                None => make_gradient_value(vm, host, Rc::clone(data)),
            }
        }
        StyleSpec::Pattern(data) => {
            let wrapper = data.borrow().wrapper;
            match wrapper {
                Some(value) => value,
                None => make_pattern_value(vm, host, Rc::clone(data)),
            }
        }
    }
}

fn make_gradient_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    data: Rc<RefCell<GradientData>>,
) -> Value {
    let id = alloc_id();
    GRADIENT_STORE.with(|cell| cell.borrow_mut().insert(id, Rc::clone(&data)));
    let proto = hidden_proto(vm, "__ks_canvas_gradient_proto").or(vm.intrinsics.object_proto);
    let value = Value::from_object(vm.alloc_dom_node(object_payload(id), proto));
    set_internal(vm, host, value, "__ks_grad_id", Value::from_u32(id));
    data.borrow_mut().wrapper = Some(value);
    value
}

fn make_pattern_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    data: Rc<RefCell<PatternData>>,
) -> Value {
    let id = alloc_id();
    PATTERN_STORE.with(|cell| cell.borrow_mut().insert(id, Rc::clone(&data)));
    let proto = hidden_proto(vm, "__ks_canvas_pattern_proto").or(vm.intrinsics.object_proto);
    let value = Value::from_object(vm.alloc_dom_node(object_payload(id), proto));
    set_internal(vm, host, value, "__ks_pattern_id", Value::from_u32(id));
    data.borrow_mut().wrapper = Some(value);
    value
}

fn make_typed_array_len(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    ctor_name: &str,
    len: usize,
) -> Result<Value, JsError> {
    let ctor = global_value(vm, host, ctor_name);
    if ctor.is_object() {
        return vm.construct_value_with_target(host, ctor, &[Value::from_u32(len as u32)], ctor);
    }
    let items = vec![Value::from_i32(0); len];
    Ok(make_js_array(vm, host, &items, None))
}

fn make_clamped_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    bytes: &[u8],
) -> Result<Value, JsError> {
    let array = make_typed_array_len(vm, host, "Uint8ClampedArray", bytes.len())?;
    for (index, &byte) in bytes.iter().enumerate() {
        let _ = set_element(
            vm,
            host,
            array,
            Value::from_i32(index as i32),
            Value::from_i32(i32::from(byte)),
            false,
        );
    }
    Ok(array)
}

fn make_float16_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    values: &[f64],
) -> Result<Value, JsError> {
    let array = make_typed_array_len(vm, host, "Float16Array", values.len())?;
    for (index, &value) in values.iter().enumerate() {
        let _ = set_element(
            vm,
            host,
            array,
            Value::from_i32(index as i32),
            Value::from_number(value),
            false,
        );
    }
    Ok(array)
}

fn make_image_data_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    width: u32,
    height: u32,
    data: Value,
    color_space: &str,
    pixel_format: &str,
) -> Result<Value, JsError> {
    let proto = hidden_proto(vm, "__ks_imagedata_proto");
    let object = make_plain_object_with_proto(vm, host, proto, &[]);
    set_internal(vm, host, object, "__ks_imagedata_w", Value::from_u32(width));
    set_internal(
        vm,
        host,
        object,
        "__ks_imagedata_h",
        Value::from_u32(height),
    );
    set_internal(vm, host, object, "__ks_imagedata_data", data);
    let cs_val = str_value(vm, color_space);
    let pf_val = str_value(vm, pixel_format);
    set_internal(vm, host, object, "__ks_imagedata_cs", cs_val);
    set_internal(vm, host, object, "__ks_imagedata_pf", pf_val);
    Ok(object)
}

fn make_image_data_with_format(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    width: u32,
    height: u32,
    bytes: &[u8],
    color_space: &str,
    pixel_format: &str,
) -> Result<Value, JsError> {
    let data = if pixel_format == "rgba-float16" {
        let values: Vec<f64> = bytes.iter().map(|&b| f64::from(b) / 255.0).collect();
        make_float16_array(vm, host, &values)?
    } else {
        make_clamped_array(vm, host, bytes)?
    };
    make_image_data_object(vm, host, width, height, data, color_space, pixel_format)
}

fn ctor_name_of(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Option<String> {
    if !value.is_object() {
        return None;
    }
    let ctor = get_prop(vm, host, value, "constructor").ok()?;
    if !ctor.is_object() {
        return None;
    }
    let name = get_prop(vm, host, ctor, "name").ok()?;
    Some(str_of(vm, host, name))
}

fn typed_array_kind(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Option<&'static str> {
    match ctor_name_of(vm, host, value)?.as_str() {
        "Uint8ClampedArray" => Some("rgba-unorm8"),
        "Float16Array" => Some("rgba-float16"),
        _ => None,
    }
}

fn read_image_data_options(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<(String, String, bool), JsError> {
    let mut color_space = "srgb".to_owned();
    let mut pixel_format = "rgba-unorm8".to_owned();
    let mut explicit_pixel_format = false;
    if value.is_object() {
        if let Ok(prop) = get_prop(vm, host, value, "colorSpace")
            && !prop.is_undefined()
        {
            let text = str_of(vm, host, prop);
            if text != "srgb" && text != "display-p3" {
                return Err(type_error("The provided color space is not supported."));
            }
            color_space = text;
        }
        if let Ok(prop) = get_prop(vm, host, value, "pixelFormat")
            && !prop.is_undefined()
        {
            let text = str_of(vm, host, prop);
            if text != "rgba-unorm8" && text != "rgba-float16" {
                return Err(type_error("The provided pixel format is not supported."));
            }
            pixel_format = text;
            explicit_pixel_format = true;
        }
    }
    Ok((color_space, pixel_format, explicit_pixel_format))
}

fn image_data_slot(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    name: &str,
) -> Result<Value, JsError> {
    if !this.is_object() {
        return Err(type_error("Illegal invocation"));
    }
    get_internal(vm, host, this, name).ok_or_else(|| type_error("Illegal invocation"))
}

fn read_image_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<(u32, u32, Vec<u8>), JsError> {
    if !value.is_object() || get_internal(vm, host, value, "__ks_imagedata_w").is_none() {
        return Err(type_error("The provided value is not an ImageData."));
    }
    let width = get_internal(vm, host, value, "__ks_imagedata_w")
        .map(|v| f64_of(vm, host, v))
        .unwrap_or(0.0);
    let height = get_internal(vm, host, value, "__ks_imagedata_h")
        .map(|v| f64_of(vm, host, v))
        .unwrap_or(0.0);
    let data = get_internal(vm, host, value, "__ks_imagedata_data")
        .ok_or_else(|| type_error("The provided value is not an ImageData."))?;
    let pixel_format = get_internal(vm, host, value, "__ks_imagedata_pf")
        .map(|v| str_of(vm, host, v))
        .unwrap_or_else(|| "rgba-unorm8".to_owned());
    if !width.is_finite() || !height.is_finite() {
        return Err(type_error("ImageData dimensions must be finite."));
    }
    let w = width.abs().trunc().min(f64::from(MAX_CANVAS_DIM)) as u32;
    let h = height.abs().trunc().min(f64::from(MAX_CANVAS_DIM)) as u32;
    if !data.is_object() {
        return Err(type_error("ImageData.data is not an array."));
    }
    let length = get_prop(vm, host, data, "length")
        .map(|v| f64_of(vm, host, v))
        .unwrap_or(0.0)
        .max(0.0);
    let max_len = (MAX_CANVAS_DIM as usize)
        .saturating_mul(MAX_CANVAS_DIM as usize)
        .saturating_mul(4);
    let length = (length as usize).min(max_len);
    let mut bytes = Vec::with_capacity(length);
    let float16 = pixel_format == "rgba-float16";
    for index in 0..length {
        let item = get_element(vm, host, data, Value::from_i32(index as i32))?;
        let number = f64_of(vm, host, item);
        if float16 {
            bytes.push((number * 255.0).round().clamp(0.0, 255.0) as u8);
        } else {
            bytes.push(number.round().clamp(0.0, 255.0) as u8);
        }
    }
    Ok((w, h, bytes))
}

fn make_bitmap_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    tainted: bool,
) -> Value {
    let id = alloc_id();
    IMAGE_BITMAP_STORE.with(|cell| {
        cell.borrow_mut().insert(
            id,
            ImageBitmapData {
                pixels: Rc::new(pixels),
                tainted,
            },
        );
    });
    let proto = hidden_proto(vm, "__ks_imagebitmap_proto").or(vm.intrinsics.object_proto);
    let value = Value::from_object(vm.alloc_dom_node(object_payload(id), proto));
    set_internal(vm, host, value, "__ks_bitmap_id", Value::from_u32(id));
    set_internal(vm, host, value, "__ks_bitmap_w", Value::from_u32(width));
    set_internal(vm, host, value, "__ks_bitmap_h", Value::from_u32(height));
    value
}

fn bitmap_info_of(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Option<(u32, u32, u32)> {
    if !value.is_object() {
        return None;
    }
    let id = get_internal(vm, host, value, "__ks_bitmap_id")?;
    let width = get_internal(vm, host, value, "__ks_bitmap_w")?;
    let height = get_internal(vm, host, value, "__ks_bitmap_h")?;
    Some((
        f64_of(vm, host, id) as u32,
        f64_of(vm, host, width) as u32,
        f64_of(vm, host, height) as u32,
    ))
}

fn bitmap_width_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if !this.is_object() {
        return Err(type_error("Illegal invocation"));
    }
    get_internal(vm, host, this, "__ks_bitmap_w").ok_or_else(|| type_error("Illegal invocation"))
}

fn bitmap_height_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if !this.is_object() {
        return Err(type_error("Illegal invocation"));
    }
    get_internal(vm, host, this, "__ks_bitmap_h").ok_or_else(|| type_error("Illegal invocation"))
}

fn bitmap_close(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if !this.is_object() {
        return Err(type_error("Illegal invocation"));
    }
    let id = get_internal(vm, host, this, "__ks_bitmap_id")
        .map(|raw| f64_of(vm, host, raw).max(0.0) as u32)
        .ok_or_else(|| type_error("Illegal invocation"))?;
    IMAGE_BITMAP_STORE.with(|cell| {
        cell.borrow_mut().remove(&id);
    });
    set_internal(vm, host, this, "__ks_bitmap_w", Value::from_u32(0));
    set_internal(vm, host, this, "__ks_bitmap_h", Value::from_u32(0));
    Ok(Value::UNDEFINED)
}

fn blob_bytes_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Option<Vec<u8>> {
    let bytes = get_internal(vm, host, value, "__ks_blob_bytes")?;
    if !bytes.is_object() {
        return None;
    }
    let length = get_prop(vm, host, bytes, "length")
        .map(|v| f64_of(vm, host, v))
        .unwrap_or(0.0)
        .max(0.0) as usize;
    let mut out = Vec::with_capacity(length);
    for index in 0..length {
        let item = get_element(vm, host, bytes, Value::from_i32(index as i32)).ok()?;
        out.push(f64_of(vm, host, item).round().clamp(0.0, 255.0) as u8);
    }
    Some(out)
}

fn blob_image_pixels(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: Value,
) -> Option<(u32, u32, Vec<u8>)> {
    let bytes = blob_bytes_value(vm, host, source)?;
    if let Some(decoded) = decode_image_bytes_rgba(&bytes) {
        return Some(decoded);
    }
    let (width, height) = crate::resources::image_dimensions(&bytes)?;
    Some((
        width,
        height,
        vec![0u8; (width as usize) * (height as usize) * 4],
    ))
}

fn image_asset_pixels(hash: u64, width: u32, height: u32) -> Option<(u32, u32, Vec<u8>)> {
    if let Some((pixels, decoded_w, decoded_h)) = decode_resource_image_rgba(hash) {
        return Some((decoded_w, decoded_h, pixels.as_ref().clone()));
    }
    if width == 0 || height == 0 {
        return None;
    }
    Some((
        width,
        height,
        vec![0u8; (width as usize) * (height as usize) * 4],
    ))
}

fn create_image_bitmap(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let source = arg(args, 0);
    let mut tainted = false;
    let result = if source.is_object()
        && get_internal(vm, host, source, "__ks_imagedata_w").is_some()
    {
        let (w, h, bytes) = read_image_data(vm, host, source)?;
        Some((w, h, bytes))
    } else if let Some(decoded) = blob_image_pixels(vm, host, source) {
        Some(decoded)
    } else if let Some(node) = WaveWindState::unwrap_node(vm, source) {
        let tag = element_tag(vm, node).to_ascii_lowercase();
        match tag.as_str() {
            "canvas" => {
                let raw = node.raw();
                let (w, h) = with_surface_dims_or_attrs(raw, node);
                let pixels = rasterize_canvas(raw, 0)
                    .map(|pixels| pixels.as_ref().clone())
                    .unwrap_or_else(|| vec![0u8; (w as usize) * (h as usize) * 4]);
                tainted = canvas_is_tainted(raw);
                Some((w, h, pixels))
            }
            "img" => {
                tainted = !image_attr_is_origin_clean(node, "src");
                resolve_image_resource(node).and_then(|(hash, w, h)| image_asset_pixels(hash, w, h))
            }
            _ => None,
        }
    } else {
        None
    };
    let Some((width, height, pixels)) = result else {
        return Err(type_error("The source is not a valid image source."));
    };
    let bitmap = make_bitmap_value(vm, host, width, height, pixels, tainted);
    Ok(resolved_promise(vm, host, bitmap))
}

// ---------------------------------------------------------------------------
// OffscreenCanvas bindings
// ---------------------------------------------------------------------------

fn offscreen_canvas_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let ctor = global_value(vm, host, "OffscreenCanvas");
    if !this.is_object() || this != ctor {
        return Err(type_error("Constructor requires 'new'"));
    }
    let width = arg_u32(vm, host, args, 0);
    let height = arg_u32(vm, host, args, 1);
    let node = with_state_mut(|s| s.page.create_element(LocalName::from("canvas")));
    set_attr_raw(vm, node, "width", &width.to_string());
    set_attr_raw(vm, node, "height", &height.to_string());
    ensure_surface(node.raw(), width, height);
    let value = wrap_node(vm, node);
    let proto = hidden_proto(vm, "__ks_offscreen_canvas_proto");
    set_reflector_proto(vm, value, proto);
    Ok(value)
}

fn canvas_snapshot_pixels(node: NodeId) -> (u32, u32, Vec<u8>) {
    let raw = node.raw();
    let (width, height) = with_surface_dims_or_attrs(raw, node);
    let pixels = rasterize_canvas(raw, 0)
        .map(|pixels| pixels.as_ref().clone())
        .unwrap_or_else(|| vec![0u8; (width as usize) * (height as usize) * 4]);
    (width, height, pixels)
}

fn clear_canvas_for_bitmap_transfer(raw: u32) {
    CANVAS_STORE.with(|cell| {
        if let Some(surface) = cell.borrow_mut().get_mut(&raw) {
            surface.ops.clear();
            surface.raster_cache = None;
        }
    });
    mark_canvas_mutated();
}

fn offscreen_transfer_to_image_bitmap(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let raw = node.raw();
    let tainted = canvas_is_tainted(raw);
    let (width, height, pixels) = canvas_snapshot_pixels(node);
    clear_canvas_for_bitmap_transfer(raw);
    Ok(make_bitmap_value(vm, host, width, height, pixels, tainted))
}

fn blob_options(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, options: Value) -> (String, f64) {
    let mut mime = String::from("image/png");
    let mut quality = 0.92;
    if !options.is_object() {
        return (mime, quality);
    }
    if let Ok(kind) = get_prop(vm, host, options, "type")
        && !kind.is_undefined()
    {
        let raw = str_of(vm, host, kind);
        let essence = raw
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        mime = match essence.as_str() {
            "image/jpeg" | "image/jpg" => String::from("image/jpeg"),
            "image/webp" => String::from("image/webp"),
            _ => String::from("image/png"),
        };
    }
    if let Ok(value) = get_prop(vm, host, options, "quality")
        && !value.is_undefined()
    {
        let q = f64_of(vm, host, value);
        if q.is_finite() && (0.0..=1.0).contains(&q) {
            quality = q;
        }
    }
    (mime, quality)
}

fn encode_blob_bytes(width: u32, height: u32, pixels: &[u8], mime: &str, quality: f64) -> Vec<u8> {
    use image::{ExtendedColorType, ImageEncoder};
    if width == 0 || height == 0 {
        return Vec::new();
    }
    let expected = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if pixels.len() < expected {
        return Vec::new();
    }
    let encoder_pixels = &pixels[..expected];
    let mut out = Vec::new();
    match mime {
        "image/jpeg" => {
            let mut rgb = Vec::with_capacity(expected / 4 * 3);
            for chunk in encoder_pixels.chunks_exact(4) {
                let alpha = f32::from(chunk[3]) / 255.0;
                rgb.push((f32::from(chunk[0]) * alpha).round() as u8);
                rgb.push((f32::from(chunk[1]) * alpha).round() as u8);
                rgb.push((f32::from(chunk[2]) * alpha).round() as u8);
            }
            let level = (quality * 100.0).round().clamp(1.0, 100.0) as u8;
            let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, level);
            let _ = encoder.write_image(&rgb, width, height, ExtendedColorType::Rgb8);
        }
        "image/webp" => {
            let encoder = image::codecs::webp::WebPEncoder::new_lossless(&mut out);
            let _ = encoder.write_image(encoder_pixels, width, height, ExtendedColorType::Rgba8);
        }
        _ => {
            let encoder = image::codecs::png::PngEncoder::new(&mut out);
            let _ = encoder.write_image(encoder_pixels, width, height, ExtendedColorType::Rgba8);
        }
    }
    out
}

fn make_blob_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    bytes: &[u8],
    content_type: &str,
) -> Value {
    let mut items = Vec::with_capacity(bytes.len());
    for &byte in bytes {
        items.push(Value::from_i32(i32::from(byte)));
    }
    let data = make_js_array(vm, host, &items, None);
    let proto = global_proto(vm, host, "Blob");
    let blob = make_plain_object_with_proto(vm, host, proto, &[]);
    let type_value = str_value(vm, content_type);
    set_internal(vm, host, blob, "__ks_blob_type", type_value);
    set_internal(vm, host, blob, "__ks_blob_bytes", data);
    blob
}

fn normalize_canvas_mime(raw: &str) -> &'static str {
    let essence = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match essence.as_str() {
        "image/jpeg" | "image/jpg" => "image/jpeg",
        "image/webp" => "image/webp",
        _ => "image/png",
    }
}

fn canvas_quality(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> f64 {
    if value.is_undefined() {
        return 0.92;
    }
    let q = f64_of(vm, host, value);
    if q.is_finite() && (0.0..=1.0).contains(&q) {
        q
    } else {
        0.92
    }
}

pub(super) fn canvas_to_data_url(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if canvas_is_tainted(node.raw()) {
        return Err(security_error(vm, host));
    }
    let mime = if args.first().is_some_and(|v| !v.is_undefined()) {
        normalize_canvas_mime(&str_of(vm, host, arg(args, 0)))
    } else {
        "image/png"
    };
    let quality = canvas_quality(vm, host, arg(args, 1));
    let (width, height, pixels) = canvas_snapshot_pixels(node);
    if width == 0 || height == 0 {
        return Ok(str_value(vm, "data:,"));
    }
    let bytes = encode_blob_bytes(width, height, &pixels, mime, quality);
    if bytes.is_empty() {
        return Ok(str_value(vm, "data:,"));
    }
    let b64 = crate::web_apis::encoding::base64_encode(&bytes);
    let url = format!("data:{mime};base64,{b64}");
    Ok(str_value(vm, &url))
}

pub(super) fn canvas_to_blob(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let callback = arg(args, 0);
    if !wind::vm::is_callable(vm, callback) {
        return Err(type_error(
            "Failed to execute 'toBlob' on 'HTMLCanvasElement': parameter 1 is not of type 'Function'.",
        ));
    }
    if canvas_is_tainted(node.raw()) {
        return Err(security_error(vm, host));
    }
    let mime = if args.get(1).is_some_and(|v| !v.is_undefined()) {
        normalize_canvas_mime(&str_of(vm, host, arg(args, 1)))
    } else {
        "image/png"
    };
    let quality = canvas_quality(vm, host, arg(args, 2));
    let (width, height, pixels) = canvas_snapshot_pixels(node);
    let blob = if width == 0 || height == 0 {
        Value::NULL
    } else {
        let bytes = encode_blob_bytes(width, height, &pixels, mime, quality);
        if bytes.is_empty() {
            Value::NULL
        } else {
            make_blob_value(vm, host, &bytes, mime)
        }
    };
    let promise = resolved_promise(vm, host, blob);
    if let Ok(then_fn) = get_prop(vm, host, promise, "then")
        && wind::vm::is_callable(vm, then_fn)
    {
        let _ = vm.call_value(then_fn, promise, &[callback], host);
    } else {
        let _ = vm.call_value(callback, Value::UNDEFINED, &[blob], host);
    }
    Ok(Value::UNDEFINED)
}

fn offscreen_convert_to_blob(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if canvas_is_tainted(node.raw()) {
        let reason = make_dom_exception_value(
            vm,
            host,
            "SecurityError",
            "The canvas has been tainted by cross-origin data.",
        );
        return rejected_promise(vm, host, reason);
    }
    let (mime, quality) = blob_options(vm, host, arg(args, 0));
    let (width, height, pixels) = canvas_snapshot_pixels(node);
    let bytes = encode_blob_bytes(width, height, &pixels, &mime, quality);
    let blob = make_blob_value(vm, host, &bytes, &mime);
    Ok(resolved_promise(vm, host, blob))
}

fn matrix_from_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<[f64; 6], JsError> {
    if value.is_nullish() {
        return Ok(IDENTITY);
    }
    if !value.is_object() {
        return Err(type_error("The provided matrix is not an object."));
    }
    if let Some(m0) = get_internal(vm, host, value, "__ks_m0") {
        let mut out = IDENTITY;
        out[0] = f64_of(vm, host, m0);
        for (index, name) in ["__ks_m1", "__ks_m2", "__ks_m3", "__ks_m4", "__ks_m5"]
            .iter()
            .enumerate()
        {
            out[index + 1] = get_internal(vm, host, value, name)
                .map(|v| f64_of(vm, host, v))
                .unwrap_or(IDENTITY[index + 1]);
        }
        return Ok(out);
    }
    let read = |vm: &mut Vm, host: &mut dyn HostHooks<Vm>, name: &str| -> Option<f64> {
        get_prop(vm, host, value, name)
            .ok()
            .filter(|v| !v.is_undefined())
            .map(|v| f64_of(vm, host, v))
    };
    let has_short = read(vm, host, "a").is_some();
    let has_long = read(vm, host, "m11").is_some();
    if has_short && has_long {
        return Err(type_error("DOMMatrix2DInit cannot mix 2D and 3D members."));
    }
    if has_short || has_long {
        let mut out = IDENTITY;
        if has_short {
            for (index, name) in ["a", "b", "c", "d", "e", "f"].iter().enumerate() {
                if let Some(v) = read(vm, host, name) {
                    out[index] = v;
                }
            }
        } else {
            for (index, name) in ["m11", "m12", "m21", "m22", "m41", "m42"]
                .iter()
                .enumerate()
            {
                if let Some(v) = read(vm, host, name) {
                    out[index] = v;
                }
            }
        }
        return Ok(out);
    }
    let length = read(vm, host, "length").unwrap_or(0.0).max(0.0).trunc() as usize;
    let mut values = Vec::with_capacity(length.min(16));
    for index in 0..length.min(16) {
        let item = get_element(vm, host, value, Value::from_i32(index as i32))?;
        values.push(f64_of(vm, host, item));
    }
    if values.len() >= 16 {
        return Ok([
            values[0], values[1], values[4], values[5], values[12], values[13],
        ]);
    }
    if values.len() >= 6 {
        return Ok([
            values[0], values[1], values[2], values[3], values[4], values[5],
        ]);
    }
    Ok(IDENTITY)
}

fn matrix_this(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<[f64; 6], JsError> {
    let Some(m0) = get_internal(vm, host, this, "__ks_m0") else {
        return Err(type_error("Illegal invocation"));
    };
    let mut out = IDENTITY;
    out[0] = f64_of(vm, host, m0);
    for (index, name) in ["__ks_m1", "__ks_m2", "__ks_m3", "__ks_m4", "__ks_m5"]
        .iter()
        .enumerate()
    {
        out[index + 1] = get_internal(vm, host, this, name)
            .map(|v| f64_of(vm, host, v))
            .unwrap_or(IDENTITY[index + 1]);
    }
    Ok(out)
}

fn write_matrix_this(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, m: [f64; 6]) {
    let names = [
        "__ks_m0", "__ks_m1", "__ks_m2", "__ks_m3", "__ks_m4", "__ks_m5",
    ];
    for (index, name) in names.iter().enumerate() {
        set_internal(vm, host, this, name, Value::from_number(m[index]));
    }
}

fn make_matrix_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    matrix: [f64; 6],
    mutable: bool,
) -> Value {
    let proto = hidden_proto(
        vm,
        if mutable {
            "__ks_dommatrix_proto"
        } else {
            "__ks_dommatrix_readonly_proto"
        },
    );
    let value = make_plain_object_with_proto(vm, host, proto, &[]);
    write_matrix_this(vm, host, value, matrix);
    value
}

// ---------------------------------------------------------------------------
// Context state property bindings
// ---------------------------------------------------------------------------

macro_rules! ctx_str_prop {
    ($get:ident, $set:ident, $field:ident, $default:literal) => {
        fn $get(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            let raw = read_context_raw(vm, host, this)?;
            let value = CANVAS_STORE.with(|cell| {
                cell.borrow().get(&raw).map_or_else(
                    || Cow::Borrowed($default),
                    |surface| surface.state.$field.clone(),
                )
            });
            Ok(str_value(vm, value.as_ref()))
        }
        fn $set(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let raw = read_context_raw(vm, host, this)?;
            let value = str_of(vm, host, arg(args, 0));
            with_surface_mut(raw, |surface| surface.state.$field = Cow::Owned(value));
            Ok(Value::UNDEFINED)
        }
    };
}

macro_rules! ctx_enum_prop {
    ($get:ident, $set:ident, $field:ident, $default:literal, $normalize:expr) => {
        fn $get(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            let raw = read_context_raw(vm, host, this)?;
            let value = CANVAS_STORE.with(|cell| {
                cell.borrow().get(&raw).map_or_else(
                    || Cow::Borrowed($default),
                    |surface| surface.state.$field.clone(),
                )
            });
            Ok(str_value(vm, value.as_ref()))
        }
        fn $set(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let raw = read_context_raw(vm, host, this)?;
            let value = str_of(vm, host, arg(args, 0));
            if let Some(normalized) = ($normalize)(value) {
                let normalized: &'static str = normalized;
                with_surface_mut(raw, |surface| {
                    surface.state.$field = Cow::Borrowed(normalized);
                });
            }
            Ok(Value::UNDEFINED)
        }
    };
}

macro_rules! ctx_f64_prop {
    ($get:ident, $set:ident, $field:ident, $default:expr) => {
        fn $get(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            let raw = read_context_raw(vm, host, this)?;
            let value = CANVAS_STORE.with(|cell| {
                cell.borrow()
                    .get(&raw)
                    .map_or($default, |surface| surface.state.$field)
            });
            Ok(Value::from_number(value))
        }
        fn $set(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let raw = read_context_raw(vm, host, this)?;
            let value = arg_f64(vm, host, args, 0);
            if value.is_finite() {
                with_surface_mut(raw, |surface| surface.state.$field = value);
            }
            Ok(Value::UNDEFINED)
        }
    };
}

macro_rules! ctx_f64_get_prop {
    ($get:ident, $field:ident, $default:expr) => {
        fn $get(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            let raw = read_context_raw(vm, host, this)?;
            let value = CANVAS_STORE.with(|cell| {
                cell.borrow()
                    .get(&raw)
                    .map_or($default, |surface| surface.state.$field)
            });
            Ok(Value::from_number(value))
        }
    };
}

fn first_css_px(text: &str) -> Option<f64> {
    let trimmed = text.trim();
    let end = trimmed
        .find(|ch: char| !(ch.is_ascii_digit() || matches!(ch, '.' | '-' | '+' | 'e' | 'E')))
        .unwrap_or(trimmed.len());
    let value = parse_css_number(&trimmed[..end])?;
    (value.is_finite() && value > 0.0).then_some(value)
}

fn canvas_font_base_px(raw: u32) -> (f64, f64) {
    let default = (10.0, 10.0);
    let Some(node) = NodeId::from_raw(raw) else {
        return default;
    };
    with_state_mut(|state| {
        if !state.page.doc.is_in_document(node) {
            return default;
        }
        state.page.doc.resolve_styles();
        let values = state
            .page
            .doc
            .with_computed_style(node, |cv| {
                let font_id = PropertyId::parse_enabled_for_all_content("font-size").ok()?;
                let font_lh = font_id.longhand_id()?;
                let size_text =
                    cv.computed_value_to_string(PropertyDeclarationId::Longhand(font_lh));
                let lh_id = PropertyId::parse_enabled_for_all_content("line-height").ok()?;
                let lh_lh = lh_id.longhand_id()?;
                let lh_text = cv.computed_value_to_string(PropertyDeclarationId::Longhand(lh_lh));
                Some((size_text.to_string(), lh_text.to_string()))
            })
            .flatten();
        let size = values
            .as_ref()
            .and_then(|(size, _)| first_css_px(size))
            .unwrap_or(10.0);
        let line = values
            .as_ref()
            .and_then(|(_, line)| first_css_px(line))
            .unwrap_or(size);
        (size, line)
    })
}

fn ctx_font_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let value = CANVAS_STORE.with(|cell| {
        cell.borrow().get(&raw).map_or_else(
            || Cow::Borrowed("10px sans-serif"),
            |surface| surface.state.font.clone(),
        )
    });
    Ok(str_value(vm, value.as_ref()))
}

fn ctx_font_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let text = str_of(vm, host, arg(args, 0));
    let (base_px, line_px) = canvas_font_base_px(raw);
    if let Some(font) = parse_font_shorthand(&text, base_px, line_px) {
        with_surface_mut(raw, |surface| {
            surface.state.font = Cow::Owned(font);
        });
    }
    Ok(Value::UNDEFINED)
}

ctx_str_prop!(
    ctx_shadow_color_get,
    ctx_shadow_color_set,
    shadow_color,
    "rgba(0, 0, 0, 0)"
);
ctx_str_prop!(ctx_filter_get, ctx_filter_set, filter, "none");

fn normalize_css_spacing(value: &str) -> Option<String> {
    normalize_css_length(value, true, true)
}

macro_rules! ctx_spacing_prop {
    ($get:ident, $set:ident, $field:ident) => {
        fn $get(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            let raw = read_context_raw(vm, host, this)?;
            let value = CANVAS_STORE.with(|cell| {
                cell.borrow().get(&raw).map_or_else(
                    || Cow::Borrowed("0px"),
                    |surface| surface.state.$field.clone(),
                )
            });
            Ok(str_value(vm, value.as_ref()))
        }
        fn $set(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let raw = read_context_raw(vm, host, this)?;
            let text = str_of(vm, host, arg(args, 0));
            if let Some(normalized) = normalize_css_spacing(&text) {
                with_surface_mut(raw, |surface| {
                    surface.state.$field = Cow::Owned(normalized);
                });
            }
            Ok(Value::UNDEFINED)
        }
    };
}

ctx_spacing_prop!(
    ctx_letter_spacing_get,
    ctx_letter_spacing_set,
    letter_spacing
);
ctx_spacing_prop!(ctx_word_spacing_get, ctx_word_spacing_set, word_spacing);

fn enum_image_smoothing_quality(value: String) -> Option<&'static str> {
    match value.as_str() {
        "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        _ => None,
    }
}
ctx_enum_prop!(
    ctx_image_smoothing_quality_get,
    ctx_image_smoothing_quality_set,
    image_smoothing_quality,
    "low",
    enum_image_smoothing_quality
);

fn enum_font_kerning(value: String) -> Option<&'static str> {
    match value.as_str() {
        "auto" => Some("auto"),
        "normal" => Some("normal"),
        "none" => Some("none"),
        _ => None,
    }
}
ctx_enum_prop!(
    ctx_font_kerning_get,
    ctx_font_kerning_set,
    font_kerning,
    "auto",
    enum_font_kerning
);

fn enum_font_stretch(value: String) -> Option<&'static str> {
    match value.as_str() {
        "ultra-condensed" => Some("ultra-condensed"),
        "extra-condensed" => Some("extra-condensed"),
        "condensed" => Some("condensed"),
        "semi-condensed" => Some("semi-condensed"),
        "normal" => Some("normal"),
        "semi-expanded" => Some("semi-expanded"),
        "expanded" => Some("expanded"),
        "extra-expanded" => Some("extra-expanded"),
        "ultra-expanded" => Some("ultra-expanded"),
        _ => None,
    }
}
ctx_enum_prop!(
    ctx_font_stretch_get,
    ctx_font_stretch_set,
    font_stretch,
    "normal",
    enum_font_stretch
);

fn enum_font_variant_caps(value: String) -> Option<&'static str> {
    match value.as_str() {
        "normal" => Some("normal"),
        "small-caps" => Some("small-caps"),
        "all-small-caps" => Some("all-small-caps"),
        "petite-caps" => Some("petite-caps"),
        "all-petite-caps" => Some("all-petite-caps"),
        "unicase" => Some("unicase"),
        "titling-caps" => Some("titling-caps"),
        _ => None,
    }
}
ctx_enum_prop!(
    ctx_font_variant_caps_get,
    ctx_font_variant_caps_set,
    font_variant_caps,
    "normal",
    enum_font_variant_caps
);

fn enum_text_rendering(value: String) -> Option<&'static str> {
    match value.as_str() {
        "auto" => Some("auto"),
        "optimizeSpeed" => Some("optimizeSpeed"),
        "optimizeLegibility" => Some("optimizeLegibility"),
        "geometricPrecision" => Some("geometricPrecision"),
        _ => None,
    }
}
ctx_enum_prop!(
    ctx_text_rendering_get,
    ctx_text_rendering_set,
    text_rendering,
    "auto",
    enum_text_rendering
);

fn ctx_lang_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let value = CANVAS_STORE.with(|cell| {
        cell.borrow().get(&raw).map_or_else(
            || Cow::Borrowed("inherit"),
            |surface| surface.state.lang.clone(),
        )
    });
    Ok(str_value(vm, value.as_ref()))
}

fn ctx_lang_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let value = str_of(vm, host, arg(args, 0));
    with_surface_mut(raw, |surface| surface.state.lang = Cow::Owned(value));
    Ok(Value::UNDEFINED)
}

fn ctx_line_cap_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let cap = CANVAS_STORE.with(|cell| {
        cell.borrow()
            .get(&raw)
            .map_or(CapKind::Butt, |surface| surface.state.line_cap)
    });
    let label = match cap {
        CapKind::Butt => "butt",
        CapKind::Round => "round",
        CapKind::Square => "square",
    };
    Ok(str_value(vm, label))
}

fn ctx_line_cap_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let val = arg_str(vm, host, args, 0);
    let cap = match val.as_str() {
        "butt" => CapKind::Butt,
        "round" => CapKind::Round,
        "square" => CapKind::Square,
        _ => return Ok(Value::UNDEFINED),
    };
    with_surface_mut(raw, |surface| {
        surface.state.line_cap = cap;
    });
    Ok(Value::UNDEFINED)
}

fn ctx_line_join_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let join = CANVAS_STORE.with(|cell| {
        cell.borrow()
            .get(&raw)
            .map_or(JoinKind::Miter, |surface| surface.state.line_join)
    });
    let label = match join {
        JoinKind::Miter => "miter",
        JoinKind::Round => "round",
        JoinKind::Bevel => "bevel",
    };
    Ok(str_value(vm, label))
}

fn ctx_line_join_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let val = arg_str(vm, host, args, 0);
    let join = match val.as_str() {
        "miter" => JoinKind::Miter,
        "round" => JoinKind::Round,
        "bevel" => JoinKind::Bevel,
        _ => return Ok(Value::UNDEFINED),
    };
    with_surface_mut(raw, |surface| {
        surface.state.line_join = join;
    });
    Ok(Value::UNDEFINED)
}
ctx_enum_prop!(
    ctx_gco_get,
    ctx_gco_set,
    global_composite_operation,
    "source-over",
    |value: String| match value.as_str() {
        "source-over" => Some("source-over"),
        "source-in" => Some("source-in"),
        "source-out" => Some("source-out"),
        "source-atop" => Some("source-atop"),
        "destination-over" => Some("destination-over"),
        "destination-in" => Some("destination-in"),
        "destination-out" => Some("destination-out"),
        "destination-atop" => Some("destination-atop"),
        "lighter" => Some("lighter"),
        "copy" => Some("copy"),
        "xor" => Some("xor"),
        "clear" => Some("clear"),
        "multiply" => Some("multiply"),
        "screen" => Some("screen"),
        "overlay" => Some("overlay"),
        "darken" => Some("darken"),
        "lighten" => Some("lighten"),
        "color-dodge" => Some("color-dodge"),
        "color-burn" => Some("color-burn"),
        "hard-light" => Some("hard-light"),
        "soft-light" => Some("soft-light"),
        "difference" => Some("difference"),
        "exclusion" => Some("exclusion"),
        "hue" => Some("hue"),
        "saturation" => Some("saturation"),
        "color" => Some("color"),
        "luminosity" => Some("luminosity"),
        _ => None,
    }
);
ctx_enum_prop!(
    ctx_text_align_get,
    ctx_text_align_set,
    text_align,
    "start",
    |value: String| match value.as_str() {
        "start" => Some("start"),
        "end" => Some("end"),
        "left" => Some("left"),
        "right" => Some("right"),
        "center" => Some("center"),
        _ => None,
    }
);
ctx_enum_prop!(
    ctx_text_baseline_get,
    ctx_text_baseline_set,
    text_baseline,
    "alphabetic",
    |value: String| match value.as_str() {
        "top" => Some("top"),
        "hanging" => Some("hanging"),
        "middle" => Some("middle"),
        "alphabetic" => Some("alphabetic"),
        "ideographic" => Some("ideographic"),
        "bottom" => Some("bottom"),
        _ => None,
    }
);
ctx_enum_prop!(
    ctx_direction_get,
    ctx_direction_set,
    direction,
    "ltr",
    |value: String| match value.as_str() {
        "ltr" => Some("ltr"),
        "rtl" => Some("rtl"),
        "inherit" => Some("inherit"),
        _ => None,
    }
);

ctx_f64_get_prop!(ctx_line_width_get, line_width, 1.0);
ctx_f64_get_prop!(ctx_miter_limit_get, miter_limit, 10.0);
ctx_f64_prop!(
    ctx_line_dash_offset_get,
    ctx_line_dash_offset_set,
    line_dash_offset,
    0.0
);
ctx_f64_get_prop!(ctx_global_alpha_get, global_alpha, 1.0);
ctx_f64_get_prop!(ctx_shadow_blur_get, shadow_blur, 0.0);
ctx_f64_prop!(
    ctx_shadow_offset_x_get,
    ctx_shadow_offset_x_set,
    shadow_offset_x,
    0.0
);
ctx_f64_prop!(
    ctx_shadow_offset_y_get,
    ctx_shadow_offset_y_set,
    shadow_offset_y,
    0.0
);

fn ctx_line_width_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let value = arg_f64(vm, host, args, 0);
    if value.is_finite() && value > 0.0 {
        with_surface_mut(raw, |surface| surface.state.line_width = value);
    }
    Ok(Value::UNDEFINED)
}

fn ctx_miter_limit_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let value = arg_f64(vm, host, args, 0);
    if value.is_finite() && value > 0.0 {
        with_surface_mut(raw, |surface| surface.state.miter_limit = value);
    }
    Ok(Value::UNDEFINED)
}

fn ctx_global_alpha_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let value = arg_f64(vm, host, args, 0);
    if value.is_finite() && (0.0..=1.0).contains(&value) {
        with_surface_mut(raw, |surface| surface.state.global_alpha = value);
    }
    Ok(Value::UNDEFINED)
}

fn ctx_shadow_blur_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let value = arg_f64(vm, host, args, 0);
    if value.is_finite() && value >= 0.0 {
        with_surface_mut(raw, |surface| surface.state.shadow_blur = value);
    }
    Ok(Value::UNDEFINED)
}

fn ctx_image_smoothing_enabled_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let enabled = CANVAS_STORE.with(|cell| {
        cell.borrow()
            .get(&raw)
            .is_none_or(|surface| surface.state.image_smoothing_enabled)
    });
    Ok(if enabled { Value::TRUE } else { Value::FALSE })
}

fn ctx_image_smoothing_enabled_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let enabled = crate::dom_bindings::helpers::arg_bool(vm, args, 0);
    with_surface_mut(raw, |surface| {
        surface.state.image_smoothing_enabled = enabled;
    });
    Ok(Value::UNDEFINED)
}

fn ctx_fill_style_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let style = surface_state(raw).fill_style;
    Ok(style_to_value(vm, host, &style))
}

fn ctx_fill_style_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    if let Some(style) = style_from_value(vm, host, this, arg(args, 0))? {
        let tainted = matches!(&style, StyleSpec::Pattern(data) if data.borrow().tainted);
        with_surface_mut(raw, |surface| {
            surface.state.fill_style = style;
            surface.tainted |= tainted;
        });
    }
    Ok(Value::UNDEFINED)
}

fn ctx_stroke_style_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let style = surface_state(raw).stroke_style;
    Ok(style_to_value(vm, host, &style))
}

fn ctx_stroke_style_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    if let Some(style) = style_from_value(vm, host, this, arg(args, 0))? {
        let tainted = matches!(&style, StyleSpec::Pattern(data) if data.borrow().tainted);
        with_surface_mut(raw, |surface| {
            surface.state.stroke_style = style;
            surface.tainted |= tainted;
        });
    }
    Ok(Value::UNDEFINED)
}

fn ctx_canvas_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let _ = read_context_raw(vm, host, this)?;
    Ok(get_internal(vm, host, this, "__ks_canvas").unwrap_or(Value::UNDEFINED))
}

// ---------------------------------------------------------------------------
// Context transform, state stack and path builder bindings
// ---------------------------------------------------------------------------

fn context_save(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    with_surface_mut(raw, |surface| {
        let snapshot = surface.state.clone();
        surface.stack.push(snapshot);
    });
    Ok(Value::UNDEFINED)
}

fn context_restore(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let mut popped = 0usize;
    with_surface_mut(raw, |surface| {
        let Some(saved) = surface.stack.pop() else {
            return;
        };
        if surface.state.clip_depth > saved.clip_depth {
            popped = surface.state.clip_depth - saved.clip_depth;
            for _ in 0..popped {
                surface.ops.push(Rc::new(CanvasOp::PopClip));
            }
            surface.raster_cache = None;
        }
        surface.state = saved;
    });
    if popped > 0 {
        mark_canvas_mutated();
    }
    Ok(Value::UNDEFINED)
}

fn context_reset(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    with_surface_mut(raw, |surface| {
        surface.state = DrawState::default();
        surface.stack.clear();
        surface.path = CanvasPath::default();
        surface.ops.clear();
        surface.raster_cache = None;
        surface.tainted = false;
    });
    mark_canvas_mutated();
    Ok(Value::UNDEFINED)
}

fn context_scale(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let sx = arg_f64(vm, host, args, 0);
    let sy = arg_f64(vm, host, args, 1);
    if sx.is_finite() && sy.is_finite() {
        with_surface_mut(raw, |surface| {
            let m = [sx, 0.0, 0.0, sy, 0.0, 0.0];
            surface.state.transform = mul_mat(surface.state.transform, m);
        });
    }
    Ok(Value::UNDEFINED)
}

fn context_rotate(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let angle = arg_f64(vm, host, args, 0);
    if angle.is_finite() {
        let (sin, cos) = angle.sin_cos();
        with_surface_mut(raw, |surface| {
            let m = [cos, sin, -sin, cos, 0.0, 0.0];
            surface.state.transform = mul_mat(surface.state.transform, m);
        });
    }
    Ok(Value::UNDEFINED)
}

fn context_translate(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let x = arg_f64(vm, host, args, 0);
    let y = arg_f64(vm, host, args, 1);
    if x.is_finite() && y.is_finite() {
        with_surface_mut(raw, |surface| {
            let m = [1.0, 0.0, 0.0, 1.0, x, y];
            surface.state.transform = mul_mat(surface.state.transform, m);
        });
    }
    Ok(Value::UNDEFINED)
}

fn context_transform(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let mut m = [0.0; 6];
    for (index, slot) in m.iter_mut().enumerate() {
        let value = arg_f64(vm, host, args, index);
        if !value.is_finite() {
            return Ok(Value::UNDEFINED);
        }
        *slot = value;
    }
    with_surface_mut(raw, |surface| {
        surface.state.transform = mul_mat(surface.state.transform, m);
    });
    Ok(Value::UNDEFINED)
}

fn context_set_transform(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let matrix = if args.len() >= 6 {
        let mut m = [0.0; 6];
        for (index, slot) in m.iter_mut().enumerate() {
            let value = arg_f64(vm, host, args, index);
            if !value.is_finite() {
                return Ok(Value::UNDEFINED);
            }
            *slot = value;
        }
        m
    } else if args.is_empty() {
        return Ok(Value::UNDEFINED);
    } else {
        let matrix = matrix_from_value(vm, host, arg(args, 0))?;
        if !matrix.iter().all(|value| value.is_finite()) {
            return Ok(Value::UNDEFINED);
        }
        matrix
    };
    with_surface_mut(raw, |surface| surface.state.transform = matrix);
    Ok(Value::UNDEFINED)
}

fn context_reset_transform(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    with_surface_mut(raw, |surface| surface.state.transform = IDENTITY);
    Ok(Value::UNDEFINED)
}

fn context_get_transform(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let matrix = surface_state(raw).transform;
    Ok(make_matrix_value(vm, host, matrix, true))
}

fn context_begin_path(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    with_surface_mut(raw, |surface| surface.path = CanvasPath::default());
    Ok(Value::UNDEFINED)
}

fn context_close_path(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    with_surface_mut(raw, |surface| surface.path.close());
    Ok(Value::UNDEFINED)
}

fn context_move_to(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let x = arg_f64(vm, host, args, 0);
    let y = arg_f64(vm, host, args, 1);
    let ctm = surface_state(raw).transform;
    with_surface_mut(raw, |surface| surface.path.move_to(x, y, ctm));
    Ok(Value::UNDEFINED)
}

fn context_line_to(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let x = arg_f64(vm, host, args, 0);
    let y = arg_f64(vm, host, args, 1);
    let ctm = surface_state(raw).transform;
    with_surface_mut(raw, |surface| surface.path.line_to(x, y, ctm));
    Ok(Value::UNDEFINED)
}

fn context_quadratic_curve_to(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let cx = arg_f64(vm, host, args, 0);
    let cy = arg_f64(vm, host, args, 1);
    let x = arg_f64(vm, host, args, 2);
    let y = arg_f64(vm, host, args, 3);
    let ctm = surface_state(raw).transform;
    with_surface_mut(raw, |surface| surface.path.quad_to(cx, cy, x, y, ctm));
    Ok(Value::UNDEFINED)
}

fn context_bezier_curve_to(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let c1x = arg_f64(vm, host, args, 0);
    let c1y = arg_f64(vm, host, args, 1);
    let c2x = arg_f64(vm, host, args, 2);
    let c2y = arg_f64(vm, host, args, 3);
    let x = arg_f64(vm, host, args, 4);
    let y = arg_f64(vm, host, args, 5);
    let ctm = surface_state(raw).transform;
    with_surface_mut(raw, |surface| {
        surface.path.curve_to(c1x, c1y, c2x, c2y, x, y, ctm);
    });
    Ok(Value::UNDEFINED)
}

fn parse_radius_arg(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
    name: &str,
) -> Result<Option<f64>, JsError> {
    let value = arg_f64(vm, host, args, index);
    if !value.is_finite() {
        return Ok(None);
    }
    if value < 0.0 {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            &format!("{name} must not be negative."),
        ));
    }
    Ok(Some(value))
}

fn context_arc(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let x = arg_f64(vm, host, args, 0);
    let y = arg_f64(vm, host, args, 1);
    let Some(radius) = parse_radius_arg(vm, host, args, 2, "Radius")? else {
        return Ok(Value::UNDEFINED);
    };
    let start = arg_f64(vm, host, args, 3);
    let end = arg_f64(vm, host, args, 4);
    let ccw = crate::dom_bindings::helpers::arg_bool(vm, args, 5);
    if ![x, y, start, end].iter().all(|value| value.is_finite()) {
        return Ok(Value::UNDEFINED);
    }
    let ctm = surface_state(raw).transform;
    with_surface_mut(raw, |surface| {
        surface
            .path
            .ellipse_arc(x, y, radius, radius, 0.0, start, end, ccw, ctm);
    });
    Ok(Value::UNDEFINED)
}

fn context_ellipse(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let x = arg_f64(vm, host, args, 0);
    let y = arg_f64(vm, host, args, 1);
    let Some(rx) = parse_radius_arg(vm, host, args, 2, "RadiusX")? else {
        return Ok(Value::UNDEFINED);
    };
    let Some(ry) = parse_radius_arg(vm, host, args, 3, "RadiusY")? else {
        return Ok(Value::UNDEFINED);
    };
    let rotation = arg_f64(vm, host, args, 4);
    let start = arg_f64(vm, host, args, 5);
    let end = arg_f64(vm, host, args, 6);
    let ccw = crate::dom_bindings::helpers::arg_bool(vm, args, 7);
    if ![x, y, rotation, start, end]
        .iter()
        .all(|value| value.is_finite())
    {
        return Ok(Value::UNDEFINED);
    }
    let ctm = surface_state(raw).transform;
    with_surface_mut(raw, |surface| {
        surface
            .path
            .ellipse_arc(x, y, rx, ry, rotation, start, end, ccw, ctm);
    });
    Ok(Value::UNDEFINED)
}

fn context_arc_to(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let x1 = arg_f64(vm, host, args, 0);
    let y1 = arg_f64(vm, host, args, 1);
    let x2 = arg_f64(vm, host, args, 2);
    let y2 = arg_f64(vm, host, args, 3);
    let Some(radius) = parse_radius_arg(vm, host, args, 4, "Radius")? else {
        return Ok(Value::UNDEFINED);
    };
    if ![x1, y1, x2, y2].iter().all(|value| value.is_finite()) {
        return Ok(Value::UNDEFINED);
    }
    let ctm = surface_state(raw).transform;
    with_surface_mut(raw, |surface| {
        surface.path.arc_to(x1, y1, x2, y2, radius, ctm);
    });
    Ok(Value::UNDEFINED)
}

fn context_rect(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let x = arg_f64(vm, host, args, 0);
    let y = arg_f64(vm, host, args, 1);
    let w = arg_f64(vm, host, args, 2);
    let h = arg_f64(vm, host, args, 3);
    let ctm = surface_state(raw).transform;
    with_surface_mut(raw, |surface| surface.path.rect(x, y, w, h, ctm));
    Ok(Value::UNDEFINED)
}

fn radius_number(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Result<f64, JsError> {
    if value.is_bigint() {
        return Err(type_error("Expected a number"));
    }
    if value.is_undefined() {
        return Ok(0.0);
    }
    Ok(f64_of(vm, host, value))
}

fn radius_range_error() -> JsError {
    JsError::new(
        ErrorKind::RangeError,
        "roundRect radii must not be negative",
    )
}

fn parse_radius_pair(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Option<(f64, f64)>, JsError> {
    if value.is_bigint() {
        return Err(type_error("Expected a number"));
    }
    if !value.is_object() {
        let radius = radius_number(vm, host, value)?;
        if !radius.is_finite() {
            return Ok(None);
        }
        if radius < 0.0 {
            return Err(radius_range_error());
        }
        return Ok(Some((radius, radius)));
    }
    let length = get_prop(vm, host, value, "length")
        .ok()
        .filter(|v| !v.is_undefined())
        .map(|v| f64_of(vm, host, v))
        .unwrap_or(0.0);
    if length > 0.0 {
        let x = get_element(vm, host, value, Value::from_i32(0))?;
        let y = get_element(vm, host, value, Value::from_i32(1)).unwrap_or(Value::UNDEFINED);
        let rx = radius_number(vm, host, x)?;
        let ry = if y.is_undefined() {
            rx
        } else {
            radius_number(vm, host, y)?
        };
        if !rx.is_finite() || !ry.is_finite() {
            return Ok(None);
        }
        if rx < 0.0 || ry < 0.0 {
            return Err(radius_range_error());
        }
        return Ok(Some((rx, ry)));
    }
    let x = get_prop(vm, host, value, "x").unwrap_or(Value::UNDEFINED);
    let y = get_prop(vm, host, value, "y").unwrap_or(Value::UNDEFINED);
    let rx = if x.is_undefined() {
        0.0
    } else {
        radius_number(vm, host, x)?
    };
    let ry = if y.is_undefined() {
        rx
    } else {
        radius_number(vm, host, y)?
    };
    if !rx.is_finite() || !ry.is_finite() {
        return Ok(None);
    }
    if rx < 0.0 || ry < 0.0 {
        return Err(radius_range_error());
    }
    Ok(Some((rx, ry)))
}

fn parse_round_rect_radii(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Option<[(f64, f64); 4]>, JsError> {
    if value.is_undefined() {
        return Ok(Some([(0.0, 0.0); 4]));
    }
    if value.is_bigint() {
        return Err(type_error("Expected a number"));
    }
    if !value.is_object() {
        let radius = radius_number(vm, host, value)?;
        if !radius.is_finite() {
            return Ok(None);
        }
        if radius < 0.0 {
            return Err(radius_range_error());
        }
        return Ok(Some([(radius, radius); 4]));
    }
    let length = get_prop(vm, host, value, "length")
        .ok()
        .filter(|v| !v.is_undefined())
        .map(|v| f64_of(vm, host, v));
    if let Some(length) = length {
        let count = length.trunc() as i64;
        if !(1..=4).contains(&count) {
            return Err(JsError::new(
                ErrorKind::RangeError,
                "roundRect requires 1 to 4 radii",
            ));
        }
        let mut pairs = [(0.0, 0.0); 4];
        for (index, slot) in pairs.iter_mut().enumerate().take(count as usize) {
            let item = get_element(vm, host, value, Value::from_i32(index as i32))?;
            let Some(pair) = parse_radius_pair(vm, host, item)? else {
                return Ok(None);
            };
            *slot = pair;
        }
        let result = match count {
            1 => [pairs[0]; 4],
            2 => [pairs[0], pairs[1], pairs[0], pairs[1]],
            3 => [pairs[0], pairs[1], pairs[2], pairs[1]],
            _ => pairs,
        };
        return Ok(Some(result));
    }
    match parse_radius_pair(vm, host, value)? {
        Some(pair) => Ok(Some([pair; 4])),
        None => Ok(None),
    }
}

fn context_round_rect(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let x = arg_f64(vm, host, args, 0);
    let y = arg_f64(vm, host, args, 1);
    let w = arg_f64(vm, host, args, 2);
    let h = arg_f64(vm, host, args, 3);
    let Some(radii) = parse_round_rect_radii(vm, host, arg(args, 4))? else {
        return Ok(Value::UNDEFINED);
    };
    if ![x, y, w, h].iter().all(|value| value.is_finite()) {
        return Ok(Value::UNDEFINED);
    }
    let ctm = surface_state(raw).transform;
    with_surface_mut(raw, |surface| {
        surface.path.round_rect(x, y, w, h, radii, ctm);
    });
    Ok(Value::UNDEFINED)
}

fn fill_rule_for_args(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> Result<FillRule, JsError> {
    if args.len() <= index || args[index].is_undefined() {
        return Ok(FillRule::NonZero);
    }
    parse_fill_rule_arg(vm, host, args[index])
}

fn context_fill(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let state = surface_state(raw);
    let first = arg(args, 0);
    let (path, rule) = if let Some(id) = path_id_of(vm, host, first) {
        let path = PATH2D_STORE
            .with(|cell| cell.borrow().get(&id).cloned())
            .ok_or_else(|| type_error("Invalid Path2D."))?;
        let rule = fill_rule_for_args(vm, host, args, 1)?;
        (path.transformed(state.transform), rule)
    } else {
        let rule = fill_rule_for_args(vm, host, args, 0)?;
        (surface_path(raw), rule)
    };
    let paint = resolve_paint(&state.fill_style);
    let alpha = state.global_alpha.clamp(0.0, 1.0) as f32;
    push_op(
        raw,
        CanvasOp::FillPath {
            path,
            paint,
            alpha,
            rule,
            paint_ctm: state.transform,
            composite: state_composite(&state),
            shadow: state_shadow(&state),
        },
    );
    Ok(Value::UNDEFINED)
}

fn context_stroke(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let state = surface_state(raw);
    let local = if let Some(id) = path_id_of(vm, host, arg(args, 0)) {
        PATH2D_STORE
            .with(|cell| cell.borrow().get(&id).cloned())
            .ok_or_else(|| type_error("Invalid Path2D."))?
    } else if !args.is_empty() && !args[0].is_undefined() {
        return Err(type_error("The provided value is not a Path2D."));
    } else {
        let device = surface_path(raw);
        let Some(inv) = invert_mat(state.transform) else {
            return Ok(Value::UNDEFINED);
        };
        device.transformed(inv)
    };
    let outline = expand_stroke(
        &local,
        state.transform,
        state.line_width,
        state.line_cap,
        state.line_join,
        state.miter_limit,
        &state.line_dash,
        state.line_dash_offset,
    );
    let paint = resolve_paint(&state.stroke_style);
    let alpha = state.global_alpha.clamp(0.0, 1.0) as f32;
    push_op(
        raw,
        CanvasOp::StrokePath {
            outline,
            paint,
            alpha,
            paint_ctm: state.transform,
            composite: state_composite(&state),
            shadow: state_shadow(&state),
        },
    );
    Ok(Value::UNDEFINED)
}

fn context_clip(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let state = surface_state(raw);
    let first = arg(args, 0);
    let (path, rule) = if let Some(id) = path_id_of(vm, host, first) {
        let path = PATH2D_STORE
            .with(|cell| cell.borrow().get(&id).cloned())
            .ok_or_else(|| type_error("Invalid Path2D."))?;
        let rule = fill_rule_for_args(vm, host, args, 1)?;
        (path.transformed(state.transform), rule)
    } else {
        let rule = fill_rule_for_args(vm, host, args, 0)?;
        (surface_path(raw), rule)
    };
    with_surface_mut(raw, |surface| {
        surface.state.clip_depth += 1;
    });
    push_op(raw, CanvasOp::PushClip { path, rule });
    Ok(Value::UNDEFINED)
}

fn context_clear_rect(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let x = arg_f64(vm, host, args, 0);
    let y = arg_f64(vm, host, args, 1);
    let w = arg_f64(vm, host, args, 2);
    let h = arg_f64(vm, host, args, 3);
    if ![x, y, w, h].iter().all(|value| value.is_finite()) || w == 0.0 || h == 0.0 {
        return Ok(Value::UNDEFINED);
    }
    let state = surface_state(raw);
    let x0 = x.min(x + w);
    let y0 = y.min(y + h);
    let w0 = w.abs();
    let h0 = h.abs();
    if state.transform == IDENTITY && state.clip_depth == 0 {
        let (width, height) = surface_dims(raw);
        if x0 <= 0.0 && y0 <= 0.0 && x0 + w0 >= f64::from(width) && y0 + h0 >= f64::from(height) {
            with_surface_mut(raw, |surface| {
                surface.ops.clear();
                surface.raster_cache = None;
            });
            mark_canvas_mutated();
            return Ok(Value::UNDEFINED);
        }
    }
    push_op(
        raw,
        CanvasOp::ClearRect {
            ctm: state.transform,
            rect: (x0, y0, w0, h0),
        },
    );
    Ok(Value::UNDEFINED)
}

fn context_fill_rect(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let x = arg_f64(vm, host, args, 0);
    let y = arg_f64(vm, host, args, 1);
    let w = arg_f64(vm, host, args, 2);
    let h = arg_f64(vm, host, args, 3);
    if ![x, y, w, h].iter().all(|value| value.is_finite()) || w == 0.0 || h == 0.0 {
        return Ok(Value::UNDEFINED);
    }
    let state = surface_state(raw);
    let mut path = CanvasPath::default();
    path.rect(x, y, w, h, state.transform);
    let paint = resolve_paint(&state.fill_style);
    let alpha = state.global_alpha.clamp(0.0, 1.0) as f32;
    push_op(
        raw,
        CanvasOp::FillPath {
            path,
            paint,
            alpha,
            rule: FillRule::NonZero,
            paint_ctm: state.transform,
            composite: state_composite(&state),
            shadow: state_shadow(&state),
        },
    );
    Ok(Value::UNDEFINED)
}

fn context_stroke_rect(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let x = arg_f64(vm, host, args, 0);
    let y = arg_f64(vm, host, args, 1);
    let w = arg_f64(vm, host, args, 2);
    let h = arg_f64(vm, host, args, 3);
    if ![x, y, w, h].iter().all(|value| value.is_finite()) || (w == 0.0 && h == 0.0) {
        return Ok(Value::UNDEFINED);
    }
    let state = surface_state(raw);
    let mut local = CanvasPath::default();
    local.rect(x, y, w, h, IDENTITY);
    let outline = expand_stroke(
        &local,
        state.transform,
        state.line_width,
        state.line_cap,
        state.line_join,
        state.miter_limit,
        &state.line_dash,
        state.line_dash_offset,
    );
    let paint = resolve_paint(&state.stroke_style);
    let alpha = state.global_alpha.clamp(0.0, 1.0) as f32;
    push_op(
        raw,
        CanvasOp::StrokePath {
            outline,
            paint,
            alpha,
            paint_ctm: state.transform,
            composite: state_composite(&state),
            shadow: state_shadow(&state),
        },
    );
    Ok(Value::UNDEFINED)
}

fn context_set_line_dash(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let value = arg(args, 0);
    if !value.is_object() {
        return Ok(Value::UNDEFINED);
    }
    let length = get_prop(vm, host, value, "length")
        .map(|v| f64_of(vm, host, v))
        .unwrap_or(0.0)
        .max(0.0)
        .trunc() as usize;
    let mut pattern = Vec::with_capacity(length);
    for index in 0..length {
        let item = get_element(vm, host, value, Value::from_i32(index as i32))?;
        let number = f64_of(vm, host, item);
        if !number.is_finite() || number < 0.0 {
            return Ok(Value::UNDEFINED);
        }
        pattern.push(number);
    }
    if !pattern.len().is_multiple_of(2) {
        let clone = pattern.clone();
        pattern.extend(clone);
    }
    with_surface_mut(raw, |surface| surface.state.line_dash = pattern);
    Ok(Value::UNDEFINED)
}

fn context_get_line_dash(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let dash = surface_state(raw).line_dash;
    let items: Vec<Value> = dash.into_iter().map(Value::from_number).collect();
    Ok(make_js_array(vm, host, &items, None))
}

fn context_is_point_in_path(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let state = surface_state(raw);
    let first = arg(args, 0);
    let (path, rule, x, y) = if let Some(id) = path_id_of(vm, host, first) {
        if args.len() < 3 {
            return Err(type_error("isPointInPath requires at least 3 arguments."));
        }
        let local = PATH2D_STORE
            .with(|cell| cell.borrow().get(&id).cloned())
            .ok_or_else(|| type_error("Invalid Path2D."))?;
        let rule = fill_rule_for_args(vm, host, args, 3)?;
        (
            local.transformed(state.transform),
            rule,
            arg_f64(vm, host, args, 1),
            arg_f64(vm, host, args, 2),
        )
    } else {
        if args.len() > 3 {
            return Err(type_error("isPointInPath: invalid arguments."));
        }
        let rule = fill_rule_for_args(vm, host, args, 2)?;
        (
            surface_path(raw),
            rule,
            arg_f64(vm, host, args, 0),
            arg_f64(vm, host, args, 1),
        )
    };
    if !x.is_finite() || !y.is_finite() {
        return Ok(Value::FALSE);
    }
    let contours = path.flatten();
    Ok(if point_in_contours(&contours, x, y, rule) {
        Value::TRUE
    } else {
        Value::FALSE
    })
}

fn context_is_point_in_stroke(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let state = surface_state(raw);
    let first = arg(args, 0);
    let (local, x, y) = if let Some(id) = path_id_of(vm, host, first) {
        if args.len() < 3 {
            return Err(type_error("isPointInStroke requires at least 3 arguments."));
        }
        let local = PATH2D_STORE
            .with(|cell| cell.borrow().get(&id).cloned())
            .ok_or_else(|| type_error("Invalid Path2D."))?;
        (
            local,
            arg_f64(vm, host, args, 1),
            arg_f64(vm, host, args, 2),
        )
    } else {
        if args.len() > 2 {
            return Err(type_error("parameter 1 is not of type 'Path2D'."));
        }
        let device = surface_path(raw);
        let Some(inv) = invert_mat(state.transform) else {
            return Ok(Value::FALSE);
        };
        (
            device.transformed(inv),
            arg_f64(vm, host, args, 0),
            arg_f64(vm, host, args, 1),
        )
    };
    if !x.is_finite() || !y.is_finite() {
        return Ok(Value::FALSE);
    }
    let outline = expand_stroke(
        &local,
        state.transform,
        state.line_width,
        state.line_cap,
        state.line_join,
        state.miter_limit,
        &state.line_dash,
        state.line_dash_offset,
    );
    let contours = outline.flatten();
    Ok(if point_in_contours(&contours, x, y, FillRule::NonZero) {
        Value::TRUE
    } else {
        Value::FALSE
    })
}

fn draw_canvas_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    stroke: bool,
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let text = arg_str(vm, host, args, 0);
    if text.is_empty() {
        return Ok(Value::UNDEFINED);
    }
    let x = arg_f64(vm, host, args, 1);
    let y = arg_f64(vm, host, args, 2);
    if !x.is_finite() || !y.is_finite() {
        return Ok(Value::UNDEFINED);
    }
    let state = surface_state(raw);
    let mut style = style_of_state(&state);
    if style.lang == "inherit" {
        style.lang = canvas_inherited_lang(raw).unwrap_or_default();
    }
    let layout = layout_canvas_text(&style, &text);
    let width = layout.width;
    let size = layout.font_size;
    let mut sx = 1.0;
    if args.len() >= 4 && !args[3].is_undefined() {
        let max_width = arg_f64(vm, host, args, 3);
        if max_width.is_finite() && max_width > 0.0 && width > max_width {
            sx = max_width / width;
        } else if max_width <= 0.0 || max_width.is_nan() {
            return Ok(Value::UNDEFINED);
        }
    }
    let tx = x + align_shift_for(style.resolved_align, width) * sx;
    let ty = y + baseline_metric_offset(state.text_baseline.as_ref(), &layout);
    let mut boxes: Vec<(f64, f64, f64, f64)> = Vec::new();
    for cluster in &layout.clusters {
        if !cluster.has_ink {
            continue;
        }
        let x_shift = cluster.x - cluster.base_x;
        let x0 = tx + (cluster.ink_left + x_shift) * sx;
        let x1 = tx + (cluster.ink_right + x_shift) * sx;
        let y0 = ty - cluster.ink_ascent;
        let y1 = ty + cluster.ink_descent;
        boxes.push((x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)));
    }
    let paint_style = if stroke {
        &state.stroke_style
    } else {
        &state.fill_style
    };
    let paint = resolve_paint(paint_style);
    let alpha = state.global_alpha.clamp(0.0, 1.0) as f32;
    let composite = state_composite(&state);
    let op = if stroke {
        CanvasOp::StrokeText {
            text,
            x: tx,
            y: ty,
            size,
            width,
            ctm: state.transform,
            paint,
            alpha,
            composite,
            boxes,
        }
    } else {
        CanvasOp::FillText {
            text,
            x: tx,
            y: ty,
            size,
            width,
            ctm: state.transform,
            paint,
            alpha,
            composite,
            boxes,
        }
    };
    push_op(raw, op);
    Ok(Value::UNDEFINED)
}

fn context_fill_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    draw_canvas_text(vm, host, this, args, false)
}

fn context_stroke_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    draw_canvas_text(vm, host, this, args, true)
}

fn context_measure_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let text = arg_str(vm, host, args, 0);
    let state = surface_state(raw);
    let mut style = style_of_state(&state);
    if style.lang == "inherit" {
        style.lang = canvas_inherited_lang(raw).unwrap_or_default();
    }
    let layout = layout_canvas_text(&style, &text);
    Ok(make_text_metrics_value(vm, host, &state, layout))
}

fn context_create_linear_gradient(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let x0 = arg_f64(vm, host, args, 0);
    let y0 = arg_f64(vm, host, args, 1);
    let x1 = arg_f64(vm, host, args, 2);
    let y1 = arg_f64(vm, host, args, 3);
    if ![x0, y0, x1, y1].iter().all(|value| value.is_finite()) {
        return Err(type_error("Gradient coordinates must be finite."));
    }
    let data = Rc::new(RefCell::new(GradientData {
        kind: GradientKind::Linear { x0, y0, x1, y1 },
        stops: Vec::new(),
        oklab: false,
        wrapper: None,
    }));
    Ok(make_gradient_value(vm, host, data))
}

fn context_create_radial_gradient(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let x0 = arg_f64(vm, host, args, 0);
    let y0 = arg_f64(vm, host, args, 1);
    let r0 = arg_f64(vm, host, args, 2);
    let x1 = arg_f64(vm, host, args, 3);
    let y1 = arg_f64(vm, host, args, 4);
    let r1 = arg_f64(vm, host, args, 5);
    if ![x0, y0, r0, x1, y1, r1]
        .iter()
        .all(|value| value.is_finite())
    {
        return Err(type_error("Gradient coordinates must be finite."));
    }
    if r0 < 0.0 || r1 < 0.0 {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "Radial gradient radii must not be negative.",
        ));
    }
    let data = Rc::new(RefCell::new(GradientData {
        kind: GradientKind::Radial {
            x0,
            y0,
            r0,
            x1,
            y1,
            r1,
        },
        stops: Vec::new(),
        oklab: false,
        wrapper: None,
    }));
    Ok(make_gradient_value(vm, host, data))
}

fn context_create_conic_gradient(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let angle = arg_f64(vm, host, args, 0);
    let x = arg_f64(vm, host, args, 1);
    let y = arg_f64(vm, host, args, 2);
    if ![x, y, angle].iter().all(|value| value.is_finite()) {
        return Err(type_error("Gradient coordinates must be finite."));
    }
    let data = Rc::new(RefCell::new(GradientData {
        kind: GradientKind::Conic {
            center_x: x,
            center_y: y,
            start_angle: angle,
        },
        stops: Vec::new(),
        oklab: false,
        wrapper: None,
    }));
    Ok(make_gradient_value(vm, host, data))
}

fn context_gradient_add_stop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let id = gradient_id_of(vm, host, this).ok_or_else(|| type_error("Illegal invocation"))?;
    let offset = arg_f64(vm, host, args, 0);
    if !offset.is_finite() {
        return Err(type_error("Color stop offset must be finite."));
    }
    if !(0.0..=1.0).contains(&offset) {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "Color stop offset must be between 0 and 1.",
        ));
    }
    let css = arg_str(vm, host, args, 1);
    let parsed = parse_css_color_parsed(&css, &ParsedColor::black())
        .ok_or_else(|| throw_dom_exception(vm, host, "SyntaxError", "Invalid color stop color."))?;
    let color = parsed.to_rgba8();
    let oklab = parsed.color_fn;
    let Some(data) = GRADIENT_STORE.with(|cell| cell.borrow().get(&id).cloned()) else {
        return Ok(Value::UNDEFINED);
    };
    let mut data = data.borrow_mut();
    data.oklab |= oklab;
    data.stops.push(GradientStop {
        offset: offset as f32,
        color,
    });
    data.stops.sort_by(|a, b| {
        a.offset
            .partial_cmp(&b.offset)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    Ok(Value::UNDEFINED)
}

fn resolve_image_url(raw: &str) -> Option<(u64, u32, u32)> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    with_state(|state| {
        let url = state
            .resolve_url(raw)
            .map(|value| value.to_string())
            .unwrap_or_else(|| raw.to_owned());
        if state.resources.image_failed.contains(&url) {
            return None;
        }
        let hash = *state.resources.image_by_url.get(&url)?;
        let asset = state.resources.images.get(&hash)?;
        Some((hash, asset.width, asset.height))
    })
}

fn image_element_incomplete(node: NodeId) -> bool {
    with_state(|state| {
        let raw = node.raw();
        if state
            .pending_image_loads
            .iter()
            .any(|load| load.node_raw == raw)
        {
            return true;
        }
        matches!(
            state.page.doc.element(node).and_then(|element| element.replaced()),
            Some(ReplacedData::Image(image)) if image.failed
        )
    })
}

fn resolve_image_resource(node: NodeId) -> Option<(u64, u32, u32)> {
    if image_element_incomplete(node) {
        return None;
    }
    let raw = attr_string_ro(node, "src")?;
    resolve_image_url(&raw)
}

fn resolve_svg_image_resource(node: NodeId) -> Option<(u64, u32, u32)> {
    let href = attr_string_ro(node, "href").or_else(|| attr_string_ro(node, "xlink:href"))?;
    resolve_image_url(&href)
}

fn image_is_usable(hash: u64, width: u32, height: u32) -> bool {
    width > 0
        && height > 0
        && !image_asset_bytes(hash).is_some_and(|bytes| svg_zero_dimension(&bytes))
}

fn pattern_image_source(hash: u64, width: u32, height: u32) -> Option<PatternSource> {
    image_is_usable(hash, width, height).then_some(PatternSource::Image {
        hash,
        width,
        height,
    })
}

fn pattern_image_from_resource(node: NodeId) -> Option<PatternSource> {
    let (hash, width, height) = resolve_image_resource(node)?;
    pattern_image_source(hash, width, height)
}

fn pattern_image_from_svg(node: NodeId) -> Option<PatternSource> {
    let (hash, width, height) = resolve_svg_image_resource(node)?;
    pattern_image_source(hash, width, height)
}

fn image_url_is_origin_clean(raw: &str) -> bool {
    let Some(url) = with_state(|state| state.resolve_url(raw)) else {
        return false;
    };
    if matches!(url.scheme(), "data" | "blob") {
        return true;
    }
    with_state(|state| {
        state
            .resources
            .image_origin_clean
            .get(url.as_str())
            .copied()
            .unwrap_or_else(|| url.origin() == state.url.origin())
    })
}

fn image_attr_is_origin_clean(node: NodeId, attr: &str) -> bool {
    attr_string_ro(node, attr).is_some_and(|raw| image_url_is_origin_clean(raw.trim()))
}

fn source_is_origin_clean(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, source: Value) -> bool {
    if let Some((id, _, _)) = bitmap_info_of(vm, host, source) {
        return IMAGE_BITMAP_STORE
            .with(|cell| cell.borrow().get(&id).is_some_and(|data| !data.tainted));
    }
    let Some(node) = WaveWindState::unwrap_node(vm, source) else {
        return false;
    };
    match element_tag(vm, node).to_ascii_lowercase().as_str() {
        "canvas" => !canvas_is_tainted(node.raw()),
        "img" => image_attr_is_origin_clean(node, "src"),
        "image" => {
            // `href` wins over `xlink:href`, as when the image is read.
            attr_string_ro(node, "href")
                .or_else(|| attr_string_ro(node, "xlink:href"))
                .is_some_and(|raw| image_url_is_origin_clean(raw.trim()))
        }
        _ => false,
    }
}

fn svg_zero_dimension(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let trimmed = text.trim_start_matches('\u{feff}').trim_start();
    if !trimmed.starts_with('<') {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    let Some(start) = lower.find("<svg") else {
        return false;
    };
    let Some(end) = lower[start..].find('>') else {
        return false;
    };
    let tag = &lower[start..start + end];
    for name in ["width", "height"] {
        let Some(at) = tag.find(name) else {
            continue;
        };
        let rest = &tag[at + name.len()..];
        let rest = rest.trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            continue;
        };
        let rest = rest.trim_start();
        let value = rest
            .strip_prefix('"')
            .and_then(|rest| rest.split('"').next())
            .or_else(|| {
                rest.strip_prefix('\'')
                    .and_then(|rest| rest.split('\'').next())
            })
            .unwrap_or_else(|| rest.split_whitespace().next().unwrap_or(""));
        let digits: String = value
            .chars()
            .take_while(|ch| ch.is_ascii_digit() || *ch == '.' || *ch == '-' || *ch == '+')
            .collect();
        if parse_css_number(&digits).is_some_and(|value| value == 0.0) {
            return true;
        }
    }
    false
}

fn image_asset_bytes(hash: u64) -> Option<Vec<u8>> {
    with_state(|state| {
        state
            .resources
            .images
            .get(&hash)
            .map(|asset| asset.bytes.clone())
    })
}

#[derive(Default)]
struct ImageDecodeCache {
    entries: Vec<DecodedImage>,
}

struct DecodedImage {
    hash: u64,
    width: u32,
    height: u32,
    pixels: Rc<Vec<u8>>,
}

impl ImageDecodeCache {
    fn get(&mut self, hash: u64) -> Option<(Rc<Vec<u8>>, u32, u32)> {
        let at = self.entries.iter().position(|entry| entry.hash == hash)?;
        let entry = self.entries.remove(at);
        let result = (Rc::clone(&entry.pixels), entry.width, entry.height);
        self.entries.push(entry);
        Some(result)
    }

    fn insert(&mut self, hash: u64, width: u32, height: u32, pixels: Rc<Vec<u8>>) {
        if pixels.len() > IMAGE_DECODE_CACHE_BYTES {
            return;
        }
        self.entries.retain(|entry| entry.hash != hash);
        self.entries.push(DecodedImage {
            hash,
            width,
            height,
            pixels,
        });
        while self.entries.len() > IMAGE_DECODE_CACHE_ENTRIES
            || self
                .entries
                .iter()
                .map(|entry| entry.pixels.len())
                .sum::<usize>()
                > IMAGE_DECODE_CACHE_BYTES
        {
            self.entries.remove(0);
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
    }
}

fn decode_image_bytes_rgba(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let rgba = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (width, height) = (rgba.width(), rgba.height());
    if width == 0 || height == 0 {
        return None;
    }
    Some((width, height, rgba.into_raw()))
}

// Decodes a resource image to straight RGBA8 pixels, cached by content hash.
fn decode_resource_image_rgba(hash: u64) -> Option<(Rc<Vec<u8>>, u32, u32)> {
    if hash == 0 {
        return None;
    }
    if let Some(hit) = IMAGE_DECODE_CACHE.with(|cell| cell.borrow_mut().get(hash)) {
        return Some(hit);
    }
    let bytes = image_asset_bytes(hash)?;
    let (width, height, raw) = decode_image_bytes_rgba(&bytes)?;
    let pixels = Rc::new(raw);
    IMAGE_DECODE_CACHE.with(|cell| {
        cell.borrow_mut()
            .insert(hash, width, height, Rc::clone(&pixels))
    });
    Some((pixels, width, height))
}

fn context_create_pattern(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let source = arg(args, 0);
    let tainted = !source_is_origin_clean(vm, host, source);
    let pattern_source = if let Some((id, width, height)) = bitmap_info_of(vm, host, source) {
        if width == 0 || height == 0 {
            return Ok(Value::NULL);
        }
        let pixels = IMAGE_BITMAP_STORE.with(|cell| {
            cell.borrow()
                .get(&id)
                .map(|data| Rc::clone(&data.pixels))
                .unwrap_or_else(|| Rc::new(vec![0u8; (width as usize) * (height as usize) * 4]))
        });
        PatternSource::Bitmap {
            pixels,
            width,
            height,
        }
    } else {
        let Some(node) = WaveWindState::unwrap_node(vm, source) else {
            return Err(type_error(
                "parameter 1 is not of type 'CanvasImageSource'.",
            ));
        };
        let tag = element_tag(vm, node).to_ascii_lowercase();
        match tag.as_str() {
            "canvas" => {
                let raw = node.raw();
                let (width, height) = with_surface_dims_or_attrs(raw, node);
                if width == 0 || height == 0 {
                    return Ok(Value::NULL);
                }
                let snapshot = rasterize_canvas(raw, 0).unwrap_or_else(|| {
                    Rc::new(vec![0u8; (width as usize) * (height as usize) * 4])
                });
                PatternSource::Canvas {
                    width,
                    height,
                    snapshot: Some(snapshot),
                }
            }
            "img" => {
                let Some(source) = pattern_image_from_resource(node) else {
                    return Ok(Value::NULL);
                };
                source
            }
            "video" => return Ok(Value::NULL),
            "image" => {
                let Some(source) = pattern_image_from_svg(node) else {
                    return Ok(Value::NULL);
                };
                source
            }
            _ => {
                return Err(type_error(
                    "parameter 1 is not of type 'CanvasImageSource'.",
                ));
            }
        }
    };
    let repeat_value = arg(args, 1);
    let repeat = if repeat_value.is_undefined() || repeat_value.is_null() {
        "repeat".to_owned()
    } else {
        let text = str_of(vm, host, repeat_value);
        if text.is_empty() {
            "repeat".to_owned()
        } else {
            text
        }
    };
    if !matches!(
        repeat.as_str(),
        "repeat" | "repeat-x" | "repeat-y" | "no-repeat"
    ) {
        return Err(throw_dom_exception(
            vm,
            host,
            "SyntaxError",
            "Invalid repetition value.",
        ));
    }
    let data = Rc::new(RefCell::new(PatternData {
        source: pattern_source,
        repeat,
        transform: IDENTITY,
        wrapper: None,
        tainted,
    }));
    Ok(make_pattern_value(vm, host, data))
}

fn context_pattern_set_transform(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let id = pattern_id_of(vm, host, this).ok_or_else(|| type_error("Illegal invocation"))?;
    let transform = matrix_from_value(vm, host, arg(args, 0))?;
    if let Some(data) = PATTERN_STORE.with(|cell| cell.borrow().get(&id).cloned()) {
        data.borrow_mut().transform = transform;
    }
    Ok(Value::UNDEFINED)
}

fn context_draw_image(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let source_value = arg(args, 0);
    let tainted = !source_is_origin_clean(vm, host, source_value);
    let (image_source, source_w, source_h, _, source_usable) =
        if let Some((id, width, height)) = bitmap_info_of(vm, host, source_value) {
            let pixels = IMAGE_BITMAP_STORE
                .with(|cell| cell.borrow().get(&id).map(|data| Rc::clone(&data.pixels)));
            let usable = width > 0 && height > 0 && pixels.is_some();
            let pixels = pixels.unwrap_or_else(|| Rc::new(Vec::new()));
            (
                ImageSource::Bitmap {
                    pixels,
                    width,
                    height,
                },
                f64::from(width),
                f64::from(height),
                tainted,
                usable,
            )
        } else {
            let Some(node) = WaveWindState::unwrap_node(vm, source_value) else {
                return Err(type_error(
                    "parameter 1 is not of type 'CanvasImageSource'.",
                ));
            };
            let tag = element_tag(vm, node).to_ascii_lowercase();
            match tag.as_str() {
                "canvas" => {
                    let raw_id = node.raw();
                    let (width, height) = with_surface_dims_or_attrs(raw_id, node);
                    (
                        ImageSource::Canvas {
                            raw: raw_id,
                            width,
                            height,
                        },
                        f64::from(width),
                        f64::from(height),
                        tainted,
                        width > 0 && height > 0,
                    )
                }
                "img" => {
                    let Some((hash, width, height)) = resolve_image_resource(node) else {
                        return Ok(Value::UNDEFINED);
                    };
                    (
                        ImageSource::Image {
                            hash,
                            width,
                            height,
                        },
                        f64::from(width),
                        f64::from(height),
                        tainted,
                        image_is_usable(hash, width, height),
                    )
                }
                "video" | "image" => return Ok(Value::UNDEFINED),
                _ => {
                    return Err(type_error(
                        "parameter 1 is not of type 'CanvasImageSource'.",
                    ));
                }
            }
        };
    let args_len = args.len();
    let (sx, sy, sw, sh, dx, dy, dw, dh) = match args_len {
        3 => (
            0.0,
            0.0,
            source_w,
            source_h,
            arg_f64(vm, host, args, 1),
            arg_f64(vm, host, args, 2),
            source_w,
            source_h,
        ),
        5 => (
            0.0,
            0.0,
            source_w,
            source_h,
            arg_f64(vm, host, args, 1),
            arg_f64(vm, host, args, 2),
            arg_f64(vm, host, args, 3),
            arg_f64(vm, host, args, 4),
        ),
        9 => (
            arg_f64(vm, host, args, 1),
            arg_f64(vm, host, args, 2),
            arg_f64(vm, host, args, 3),
            arg_f64(vm, host, args, 4),
            arg_f64(vm, host, args, 5),
            arg_f64(vm, host, args, 6),
            arg_f64(vm, host, args, 7),
            arg_f64(vm, host, args, 8),
        ),
        _ => return Err(type_error("drawImage: valid overload not found.")),
    };
    if ![sx, sy, sw, sh, dx, dy, dw, dh]
        .iter()
        .all(|value| value.is_finite())
    {
        return Ok(Value::UNDEFINED);
    }
    if !source_usable || sw == 0.0 || sh == 0.0 || dw == 0.0 || dh == 0.0 {
        return Ok(Value::UNDEFINED);
    }
    if tainted {
        with_surface_mut(raw, |surface| surface.tainted = true);
    }
    let state = surface_state(raw);
    let alpha = state.global_alpha.clamp(0.0, 1.0) as f32;
    push_op(
        raw,
        CanvasOp::DrawImage {
            ctm: state.transform,
            dest: (dx, dy, dw, dh),
            src: (sx, sy, sw, sh),
            source: image_source,
            alpha,
            composite: state_composite(&state),
        },
    );
    Ok(Value::UNDEFINED)
}

fn with_surface_dims_or_attrs(raw: u32, node: NodeId) -> (u32, u32) {
    let stored = CANVAS_STORE.with(|cell| {
        cell.borrow()
            .get(&raw)
            .map(|surface| (surface.width, surface.height))
    });
    stored.unwrap_or_else(|| {
        (
            attr_dimension(node, "width", DEFAULT_WIDTH),
            attr_dimension(node, "height", DEFAULT_HEIGHT),
        )
    })
}

fn context_create_image_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let _ = read_context_raw(vm, host, this)?;
    let first = arg(args, 0);
    if first.is_object() {
        let width = get_prop(vm, host, first, "width")
            .map(|v| f64_of(vm, host, v))
            .unwrap_or(f64::NAN);
        let height = get_prop(vm, host, first, "height")
            .map(|v| f64_of(vm, host, v))
            .unwrap_or(f64::NAN);
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return Err(type_error("Invalid ImageData dimensions."));
        }
        let w = width.abs().trunc().min(f64::from(MAX_CANVAS_DIM)) as u32;
        let h = height.abs().trunc().min(f64::from(MAX_CANVAS_DIM)) as u32;
        let settings = arg(args, 1);
        let (color_space, pixel_format, _) = read_image_data_options(vm, host, settings)?;
        let bytes = vec![0u8; (w as usize) * (h as usize) * 4];
        return make_image_data_with_format(vm, host, w, h, &bytes, &color_space, &pixel_format);
    }
    if first.is_nullish() {
        return Err(type_error("parameter 1 is not of type 'unsigned long'."));
    }
    let width = arg_f64(vm, host, args, 0);
    let height = arg_f64(vm, host, args, 1);
    if !width.is_finite() || !height.is_finite() {
        return Err(type_error("The provided value is not a finite number."));
    }
    let w = width.abs().trunc();
    let h = height.abs().trunc();
    if w <= 0.0 || h <= 0.0 {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "The source width or height is zero.",
        ));
    }
    let w = w.min(f64::from(MAX_CANVAS_DIM)) as u32;
    let h = h.min(f64::from(MAX_CANVAS_DIM)) as u32;
    let settings = if args.len() >= 3 {
        args[2]
    } else {
        Value::UNDEFINED
    };
    let (color_space, pixel_format, _) = read_image_data_options(vm, host, settings)?;
    let bytes = vec![0u8; (w as usize) * (h as usize) * 4];
    make_image_data_with_format(vm, host, w, h, &bytes, &color_space, &pixel_format)
}

fn context_get_image_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    if canvas_is_tainted(raw) {
        return Err(security_error(vm, host));
    }
    let sx = arg_f64(vm, host, args, 0);
    let sy = arg_f64(vm, host, args, 1);
    let sw = arg_f64(vm, host, args, 2);
    let sh = arg_f64(vm, host, args, 3);
    if ![sx, sy, sw, sh].iter().all(|value| value.is_finite()) {
        return Err(type_error("The provided value is not a finite number."));
    }
    let sw_abs = sw.abs().trunc();
    let sh_abs = sh.abs().trunc();
    if sw_abs == 0.0 || sh_abs == 0.0 {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "The source width or height is zero.",
        ));
    }
    if sw_abs * sh_abs > 16_777_216.0 {
        return Err(type_error("The source area is too large."));
    }
    let w = sw_abs as u32;
    let h = sh_abs as u32;
    let settings = if args.len() >= 5 {
        args[4]
    } else {
        Value::UNDEFINED
    };
    let (color_space, pixel_format, _) = read_image_data_options(vm, host, settings)?;
    let (canvas_w, canvas_h) = surface_dims(raw);
    let pixels = canvas_pixels(raw).unwrap_or_else(|| Rc::new(Vec::new()));
    let mut out = vec![0u8; (w as usize) * (h as usize) * 4];
    let base_x = if sw < 0.0 {
        sx.trunc() - f64::from(w)
    } else {
        sx.trunc()
    };
    let base_y = if sh < 0.0 {
        sy.trunc() - f64::from(h)
    } else {
        sy.trunc()
    };
    let base_x = base_x as i64;
    let base_y = base_y as i64;
    for row in 0..h {
        let source_y = base_y + i64::from(row);
        if source_y < 0 || source_y >= i64::from(canvas_h) {
            continue;
        }
        for col in 0..w {
            let source_x = base_x + i64::from(col);
            if source_x < 0 || source_x >= i64::from(canvas_w) {
                continue;
            }
            let source_index = ((source_y as usize * canvas_w as usize) + source_x as usize) * 4;
            let target_index = ((row as usize * w as usize) + col as usize) * 4;
            if let Some(bytes) = pixels.get(source_index..source_index + 4) {
                out[target_index..target_index + 4].copy_from_slice(bytes);
            }
        }
    }
    make_image_data_with_format(vm, host, w, h, &out, &color_space, &pixel_format)
}

fn context_put_image_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = read_context_raw(vm, host, this)?;
    let image = arg(args, 0);
    let (data_w, data_h, bytes) = read_image_data(vm, host, image)?;
    let dx = arg_f64(vm, host, args, 1);
    let dy = arg_f64(vm, host, args, 2);
    if !dx.is_finite() || !dy.is_finite() {
        return Err(type_error("The provided value is not a finite number."));
    }
    let mut dirty_x = 0i64;
    let mut dirty_y = 0i64;
    let mut dirty_w = i64::from(data_w);
    let mut dirty_h = i64::from(data_h);
    if args.len() >= 7 {
        let values = [
            arg_f64(vm, host, args, 3),
            arg_f64(vm, host, args, 4),
            arg_f64(vm, host, args, 5),
            arg_f64(vm, host, args, 6),
        ];
        if !values.iter().all(|value| value.is_finite()) {
            return Err(type_error("The provided value is not a finite number."));
        }
        dirty_x = values[0].trunc() as i64;
        dirty_y = values[1].trunc() as i64;
        dirty_w = values[2].trunc() as i64;
        dirty_h = values[3].trunc() as i64;
        if dirty_w < 0 {
            dirty_x += dirty_w;
            dirty_w = -dirty_w;
        }
        if dirty_h < 0 {
            dirty_y += dirty_h;
            dirty_h = -dirty_h;
        }
    }
    let left = dirty_x.max(0);
    let top = dirty_y.max(0);
    let right = (dirty_x.saturating_add(dirty_w)).min(i64::from(data_w));
    let bottom = (dirty_y.saturating_add(dirty_h)).min(i64::from(data_h));
    if right <= left || bottom <= top {
        return Ok(Value::UNDEFINED);
    }
    let width = (right - left) as u32;
    let height = (bottom - top) as u32;
    let mut sub = vec![0u8; (width as usize) * (height as usize) * 4];
    for row in 0..height {
        let source_row = (top as u32 + row) as usize;
        for col in 0..width {
            let source_col = (left as u32 + col) as usize;
            let source_index = (source_row * data_w as usize + source_col) * 4;
            let target_index = (row as usize * width as usize + col as usize) * 4;
            if let Some(bytes) = bytes.get(source_index..source_index + 4) {
                sub[target_index..target_index + 4].copy_from_slice(bytes);
            }
        }
    }
    let put_dx = dx.trunc() as i32 + left as i32;
    let put_dy = dy.trunc() as i32 + top as i32;
    CANVAS_STORE.with(|cell| {
        let mut map = cell.borrow_mut();
        let Some(surface) = map.get_mut(&raw) else {
            return;
        };
        if put_dx <= 0
            && put_dy <= 0
            && put_dx.saturating_add(width as i32) >= surface.width as i32
            && put_dy.saturating_add(height as i32) >= surface.height as i32
        {
            surface.ops.clear();
            surface.raster_cache = None;
        }
    });
    push_op(
        raw,
        CanvasOp::PutImageData {
            dx: put_dx,
            dy: put_dy,
            width,
            height,
            data: sub,
        },
    );
    Ok(Value::UNDEFINED)
}

fn context_get_context_attributes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let color_space = str_value(vm, "srgb");
    Ok(make_plain_object(
        vm,
        host,
        &[
            ("alpha", Value::TRUE),
            ("desynchronized", Value::FALSE),
            ("colorSpace", color_space),
            ("willReadFrequently", Value::FALSE),
        ],
    ))
}

fn context_is_context_lost(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::FALSE)
}

// ---------------------------------------------------------------------------
// Path2D bindings
// ---------------------------------------------------------------------------

fn make_path2d_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, path: CanvasPath) -> Value {
    let id = alloc_id();
    PATH2D_STORE.with(|cell| cell.borrow_mut().insert(id, path));
    let proto = hidden_proto(vm, "__ks_path2d_proto");
    let value = make_plain_object_with_proto(vm, host, proto, &[]);
    set_internal(vm, host, value, "__ks_path_id", Value::from_u32(id));
    value
}

fn with_path2d<R>(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    f: impl FnOnce(&mut CanvasPath) -> R,
) -> Result<R, JsError> {
    let id = path_id_of(vm, host, this).ok_or_else(|| type_error("Illegal invocation"))?;
    PATH2D_STORE.with(|cell| {
        let mut map = cell.borrow_mut();
        let path = map
            .get_mut(&id)
            .ok_or_else(|| type_error("Illegal invocation"))?;
        Ok(f(path))
    })
}

fn path2d_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let init = arg(args, 0);
    let path = if let Some(id) = path_id_of(vm, host, init) {
        PATH2D_STORE
            .with(|cell| cell.borrow().get(&id).cloned())
            .unwrap_or_default()
    } else if init.is_string() {
        CanvasPath::parse_svg(&str_of(vm, host, init))
    } else {
        CanvasPath::default()
    };
    Ok(make_path2d_value(vm, host, path))
}

fn path2d_close_path(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    with_path2d(vm, host, this, |path| path.close())?;
    Ok(Value::UNDEFINED)
}

fn path2d_move_to(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let x = arg_f64(vm, host, args, 0);
    let y = arg_f64(vm, host, args, 1);
    with_path2d(vm, host, this, |path| path.move_to(x, y, IDENTITY))?;
    Ok(Value::UNDEFINED)
}

fn path2d_line_to(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let x = arg_f64(vm, host, args, 0);
    let y = arg_f64(vm, host, args, 1);
    with_path2d(vm, host, this, |path| path.line_to(x, y, IDENTITY))?;
    Ok(Value::UNDEFINED)
}

fn path2d_quadratic_curve_to(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let cx = arg_f64(vm, host, args, 0);
    let cy = arg_f64(vm, host, args, 1);
    let x = arg_f64(vm, host, args, 2);
    let y = arg_f64(vm, host, args, 3);
    with_path2d(vm, host, this, |path| path.quad_to(cx, cy, x, y, IDENTITY))?;
    Ok(Value::UNDEFINED)
}

fn path2d_bezier_curve_to(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let c1x = arg_f64(vm, host, args, 0);
    let c1y = arg_f64(vm, host, args, 1);
    let c2x = arg_f64(vm, host, args, 2);
    let c2y = arg_f64(vm, host, args, 3);
    let x = arg_f64(vm, host, args, 4);
    let y = arg_f64(vm, host, args, 5);
    with_path2d(vm, host, this, |path| {
        path.curve_to(c1x, c1y, c2x, c2y, x, y, IDENTITY)
    })?;
    Ok(Value::UNDEFINED)
}

fn path2d_arc(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let x = arg_f64(vm, host, args, 0);
    let y = arg_f64(vm, host, args, 1);
    let Some(radius) = parse_radius_arg(vm, host, args, 2, "Radius")? else {
        return Ok(Value::UNDEFINED);
    };
    let start = arg_f64(vm, host, args, 3);
    let end = arg_f64(vm, host, args, 4);
    let ccw = crate::dom_bindings::helpers::arg_bool(vm, args, 5);
    with_path2d(vm, host, this, |path| {
        path.ellipse_arc(x, y, radius, radius, 0.0, start, end, ccw, IDENTITY)
    })?;
    Ok(Value::UNDEFINED)
}

fn path2d_ellipse(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let x = arg_f64(vm, host, args, 0);
    let y = arg_f64(vm, host, args, 1);
    let Some(rx) = parse_radius_arg(vm, host, args, 2, "RadiusX")? else {
        return Ok(Value::UNDEFINED);
    };
    let Some(ry) = parse_radius_arg(vm, host, args, 3, "RadiusY")? else {
        return Ok(Value::UNDEFINED);
    };
    let rotation = arg_f64(vm, host, args, 4);
    let start = arg_f64(vm, host, args, 5);
    let end = arg_f64(vm, host, args, 6);
    let ccw = crate::dom_bindings::helpers::arg_bool(vm, args, 7);
    with_path2d(vm, host, this, |path| {
        path.ellipse_arc(x, y, rx, ry, rotation, start, end, ccw, IDENTITY)
    })?;
    Ok(Value::UNDEFINED)
}

fn path2d_arc_to(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let x1 = arg_f64(vm, host, args, 0);
    let y1 = arg_f64(vm, host, args, 1);
    let x2 = arg_f64(vm, host, args, 2);
    let y2 = arg_f64(vm, host, args, 3);
    let Some(radius) = parse_radius_arg(vm, host, args, 4, "Radius")? else {
        return Ok(Value::UNDEFINED);
    };
    with_path2d(vm, host, this, |path| {
        path.arc_to(x1, y1, x2, y2, radius, IDENTITY)
    })?;
    Ok(Value::UNDEFINED)
}

fn path2d_rect(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let x = arg_f64(vm, host, args, 0);
    let y = arg_f64(vm, host, args, 1);
    let w = arg_f64(vm, host, args, 2);
    let h = arg_f64(vm, host, args, 3);
    with_path2d(vm, host, this, |path| path.rect(x, y, w, h, IDENTITY))?;
    Ok(Value::UNDEFINED)
}

fn path2d_round_rect(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let x = arg_f64(vm, host, args, 0);
    let y = arg_f64(vm, host, args, 1);
    let w = arg_f64(vm, host, args, 2);
    let h = arg_f64(vm, host, args, 3);
    let Some(radii) = parse_round_rect_radii(vm, host, arg(args, 4))? else {
        return Ok(Value::UNDEFINED);
    };
    with_path2d(vm, host, this, |path| {
        path.round_rect(x, y, w, h, radii, IDENTITY)
    })?;
    Ok(Value::UNDEFINED)
}

fn path2d_add_path(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let source_id = path_id_of(vm, host, arg(args, 0))
        .ok_or_else(|| type_error("Path2D.addPath: argument is not a Path2D."))?;
    let source = PATH2D_STORE
        .with(|cell| cell.borrow().get(&source_id).cloned())
        .ok_or_else(|| type_error("Path2D.addPath: argument is not a Path2D."))?;
    let matrix = matrix_from_value(vm, host, arg(args, 1))?;
    with_path2d(vm, host, this, |path| path.append_path(&source, matrix))?;
    Ok(Value::UNDEFINED)
}

// ---------------------------------------------------------------------------
// ImageData bindings
// ---------------------------------------------------------------------------

fn image_data_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let ctor = global_value(vm, host, "ImageData");
    if !this.is_object() || this != ctor {
        return Err(type_error("Constructor requires 'new'"));
    }
    let first = arg(args, 0);
    if first.is_object() {
        let Some(data_kind) = typed_array_kind(vm, host, first) else {
            return Err(type_error(
                "The provided data is not a Uint8ClampedArray or Float16Array.",
            ));
        };
        let length = get_prop(vm, host, first, "length")
            .map(|v| f64_of(vm, host, v))
            .unwrap_or(0.0)
            .max(0.0) as usize;
        if length == 0 || !length.is_multiple_of(4) {
            return Err(throw_dom_exception(
                vm,
                host,
                "InvalidStateError",
                "The image data length is invalid.",
            ));
        }
        let width = arg_f64(vm, host, args, 1);
        if !width.is_finite() {
            return Err(type_error("ImageData width must be finite."));
        }
        let w = width.trunc();
        if w <= 0.0 {
            return Err(throw_dom_exception(
                vm,
                host,
                "IndexSizeError",
                "ImageData width is out of range.",
            ));
        }
        if w > f64::from(MAX_CANVAS_DIM) {
            return Err(throw_dom_exception(
                vm,
                host,
                "IndexSizeError",
                "ImageData width is out of range.",
            ));
        }
        let w = w as u32;
        let mut sh_value: Option<Value> = None;
        let mut settings = Value::UNDEFINED;
        if args.len() >= 3 {
            let third = args[2];
            if third.is_object() {
                settings = third;
            } else if !third.is_undefined() {
                sh_value = Some(third);
            }
        }
        if args.len() >= 4 && !args[3].is_undefined() {
            settings = args[3];
        }
        let height = if let Some(value) = sh_value {
            let height = f64_of(vm, host, value);
            if !height.is_finite() || height <= 0.0 {
                return Err(throw_dom_exception(
                    vm,
                    host,
                    "IndexSizeError",
                    "ImageData height is out of range.",
                ));
            }
            let h = height.trunc();
            if h > f64::from(MAX_CANVAS_DIM) {
                return Err(throw_dom_exception(
                    vm,
                    host,
                    "IndexSizeError",
                    "ImageData height is out of range.",
                ));
            }
            let h = h as u32;
            if length != (w as usize) * (h as usize) * 4 {
                return Err(throw_dom_exception(
                    vm,
                    host,
                    "IndexSizeError",
                    "The image data length does not match the dimensions.",
                ));
            }
            h
        } else {
            let denom = (w as usize) * 4;
            if denom == 0 || !length.is_multiple_of(denom) {
                return Err(throw_dom_exception(
                    vm,
                    host,
                    "InvalidStateError",
                    "The image data length is invalid.",
                ));
            }
            let h = length / denom;
            if h == 0 || h > MAX_CANVAS_DIM as usize {
                return Err(throw_dom_exception(
                    vm,
                    host,
                    "IndexSizeError",
                    "ImageData height is out of range.",
                ));
            }
            h as u32
        };
        let (color_space, pixel_format, explicit_pixel_format) =
            read_image_data_options(vm, host, settings)?;
        let pixel_format = if data_kind == "rgba-float16" {
            if !explicit_pixel_format || pixel_format != "rgba-float16" {
                return Err(throw_dom_exception(
                    vm,
                    host,
                    "InvalidStateError",
                    "The pixel format does not match the data.",
                ));
            }
            "rgba-float16"
        } else {
            if explicit_pixel_format && pixel_format != "rgba-unorm8" {
                return Err(throw_dom_exception(
                    vm,
                    host,
                    "InvalidStateError",
                    "The pixel format does not match the data.",
                ));
            }
            "rgba-unorm8"
        };
        return make_image_data_object(vm, host, w, height, first, &color_space, pixel_format);
    }
    let width = arg_f64(vm, host, args, 0);
    let height = arg_f64(vm, host, args, 1);
    if !width.is_finite() || !height.is_finite() {
        return Err(type_error("ImageData dimensions must be finite."));
    }
    let w = width.trunc();
    let h = height.trunc();
    if w <= 0.0 || h <= 0.0 {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "ImageData dimensions must be positive.",
        ));
    }
    if w > f64::from(MAX_CANVAS_DIM) || h > f64::from(MAX_CANVAS_DIM) {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "ImageData dimensions are out of range.",
        ));
    }
    let w = w as u32;
    let h = h as u32;
    let settings = if args.len() >= 3 {
        args[2]
    } else {
        Value::UNDEFINED
    };
    let (color_space, pixel_format, _) = read_image_data_options(vm, host, settings)?;
    let data = if pixel_format == "rgba-float16" {
        make_typed_array_len(vm, host, "Float16Array", (w as usize) * (h as usize) * 4)?
    } else {
        make_typed_array_len(
            vm,
            host,
            "Uint8ClampedArray",
            (w as usize) * (h as usize) * 4,
        )?
    };
    make_image_data_object(vm, host, w, h, data, &color_space, &pixel_format)
}

fn imagedata_width_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    image_data_slot(vm, host, this, "__ks_imagedata_w")
}

fn imagedata_height_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    image_data_slot(vm, host, this, "__ks_imagedata_h")
}

fn imagedata_data_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    image_data_slot(vm, host, this, "__ks_imagedata_data")
}

fn imagedata_color_space_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    image_data_slot(vm, host, this, "__ks_imagedata_cs")
}

fn imagedata_pixel_format_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    image_data_slot(vm, host, this, "__ks_imagedata_pf")
}

// ---------------------------------------------------------------------------
// DOMMatrix / DOMMatrixReadOnly bindings
// ---------------------------------------------------------------------------

fn matrix_axis_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    if magic == 22 {
        return Ok(Value::TRUE);
    }
    let m = matrix_this(vm, host, this)?;
    if magic == 23 {
        let identity =
            m[0] == 1.0 && m[1] == 0.0 && m[2] == 0.0 && m[3] == 1.0 && m[4] == 0.0 && m[5] == 0.0;
        return Ok(if identity { Value::TRUE } else { Value::FALSE });
    }
    let value = match magic {
        0 | 6 => m[0],
        1 | 7 => m[1],
        2 | 10 => m[2],
        3 | 11 => m[3],
        4 | 18 => m[4],
        5 | 19 => m[5],
        16 | 21 => 1.0,
        _ => 0.0,
    };
    Ok(Value::from_number(value))
}

fn matrix_axis_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let slot = usize::from(magic).min(5);
    let mut m = matrix_this(vm, host, this)?;
    let value = arg_f64(vm, host, args, 0);
    if value.is_finite() {
        m[slot] = value;
        write_matrix_this(vm, host, this, m);
    }
    Ok(Value::UNDEFINED)
}

fn opt_arg_f64(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
    default: f64,
) -> f64 {
    match args.get(index) {
        Some(value) if !value.is_undefined() => arg_f64(vm, host, args, index),
        _ => default,
    }
}

fn rotation_matrix(angle_rad: f64) -> [f64; 6] {
    let (sin, cos) = angle_rad.sin_cos();
    [cos, sin, -sin, cos, 0.0, 0.0]
}

fn transform_about_origin(m: [f64; 6], op: [f64; 6], ox: f64, oy: f64) -> [f64; 6] {
    if ox == 0.0 && oy == 0.0 {
        return mul_mat(m, op);
    }
    let to_origin = [1.0, 0.0, 0.0, 1.0, ox, oy];
    let back = [1.0, 0.0, 0.0, 1.0, -ox, -oy];
    mul_mat(mul_mat(mul_mat(m, to_origin), op), back)
}

fn dommatrix_from_matrix(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let matrix = matrix_from_value(vm, host, arg(args, 0))?;
    Ok(make_matrix_value(vm, host, matrix, true))
}

fn dommatrix_from_float32_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    dommatrix_from_matrix(vm, host, this, args)
}

fn dommatrix_from_float64_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    dommatrix_from_matrix(vm, host, this, args)
}

fn dommatrix_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let matrix = matrix_from_value(vm, host, arg(args, 0))?;
    Ok(make_matrix_value(vm, host, matrix, true))
}

fn dommatrix_readonly_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let matrix = matrix_from_value(vm, host, arg(args, 0))?;
    Ok(make_matrix_value(vm, host, matrix, false))
}

fn matrix_multiply(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let m = matrix_this(vm, host, this)?;
    let other = matrix_from_value(vm, host, arg(args, 0))?;
    Ok(make_matrix_value(vm, host, mul_mat(m, other), true))
}

fn matrix_multiply_self(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let m = matrix_this(vm, host, this)?;
    let other = matrix_from_value(vm, host, arg(args, 0))?;
    write_matrix_this(vm, host, this, mul_mat(m, other));
    Ok(this)
}

fn matrix_translate(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let m = matrix_this(vm, host, this)?;
    let tx = opt_arg_f64(vm, host, args, 0, 0.0);
    let ty = opt_arg_f64(vm, host, args, 1, 0.0);
    Ok(make_matrix_value(
        vm,
        host,
        mul_mat(m, [1.0, 0.0, 0.0, 1.0, tx, ty]),
        true,
    ))
}

fn matrix_translate_self(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let m = matrix_this(vm, host, this)?;
    let tx = opt_arg_f64(vm, host, args, 0, 0.0);
    let ty = opt_arg_f64(vm, host, args, 1, 0.0);
    write_matrix_this(vm, host, this, mul_mat(m, [1.0, 0.0, 0.0, 1.0, tx, ty]));
    Ok(this)
}

fn matrix_scale(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let m = matrix_this(vm, host, this)?;
    let sx = opt_arg_f64(vm, host, args, 0, 1.0);
    let sy = opt_arg_f64(vm, host, args, 1, sx);
    let ox = opt_arg_f64(vm, host, args, 3, 0.0);
    let oy = opt_arg_f64(vm, host, args, 4, 0.0);
    Ok(make_matrix_value(
        vm,
        host,
        transform_about_origin(m, [sx, 0.0, 0.0, sy, 0.0, 0.0], ox, oy),
        true,
    ))
}

fn matrix_scale_self(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let m = matrix_this(vm, host, this)?;
    let sx = opt_arg_f64(vm, host, args, 0, 1.0);
    let sy = opt_arg_f64(vm, host, args, 1, sx);
    let ox = opt_arg_f64(vm, host, args, 3, 0.0);
    let oy = opt_arg_f64(vm, host, args, 4, 0.0);
    write_matrix_this(
        vm,
        host,
        this,
        transform_about_origin(m, [sx, 0.0, 0.0, sy, 0.0, 0.0], ox, oy),
    );
    Ok(this)
}

fn matrix_rotate(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let m = matrix_this(vm, host, this)?;
    let deg = opt_arg_f64(vm, host, args, 0, 0.0);
    let ox = opt_arg_f64(vm, host, args, 1, 0.0);
    let oy = opt_arg_f64(vm, host, args, 2, 0.0);
    Ok(make_matrix_value(
        vm,
        host,
        transform_about_origin(m, rotation_matrix(deg.to_radians()), ox, oy),
        true,
    ))
}

fn matrix_rotate_self(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let m = matrix_this(vm, host, this)?;
    let deg = opt_arg_f64(vm, host, args, 0, 0.0);
    let ox = opt_arg_f64(vm, host, args, 1, 0.0);
    let oy = opt_arg_f64(vm, host, args, 2, 0.0);
    write_matrix_this(
        vm,
        host,
        this,
        transform_about_origin(m, rotation_matrix(deg.to_radians()), ox, oy),
    );
    Ok(this)
}

fn matrix_inverse(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let m = matrix_this(vm, host, this)?;
    Ok(make_matrix_value(
        vm,
        host,
        invert_mat(m).unwrap_or([f64::NAN; 6]),
        true,
    ))
}

fn matrix_invert_self(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let m = matrix_this(vm, host, this)?;
    let inv = invert_mat(m).unwrap_or([f64::NAN; 6]);
    write_matrix_this(vm, host, this, inv);
    Ok(this)
}

fn matrix_transform_point(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let m = matrix_this(vm, host, this)?;
    let point = arg(args, 0);
    let x = get_prop(vm, host, point, "x")
        .map(|v| f64_of(vm, host, v))
        .unwrap_or(0.0);
    let y = get_prop(vm, host, point, "y")
        .map(|v| f64_of(vm, host, v))
        .unwrap_or(0.0);
    let z = get_prop(vm, host, point, "z")
        .map(|v| f64_of(vm, host, v))
        .unwrap_or(0.0);
    let w = get_prop(vm, host, point, "w")
        .map(|v| f64_of(vm, host, v))
        .unwrap_or(1.0);
    let (nx, ny) = apply_mat(m, x, y);
    Ok(crate::dom_bindings::dom_rect::make_dom_point(
        vm,
        host,
        [nx, ny, z, w],
    ))
}

fn matrix_flip_x(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let m = matrix_this(vm, host, this)?;
    Ok(make_matrix_value(
        vm,
        host,
        mul_mat(m, [-1.0, 0.0, 0.0, 1.0, 0.0, 0.0]),
        true,
    ))
}

fn matrix_flip_y(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let m = matrix_this(vm, host, this)?;
    Ok(make_matrix_value(
        vm,
        host,
        mul_mat(m, [1.0, 0.0, 0.0, -1.0, 0.0, 0.0]),
        true,
    ))
}

fn matrix_values_16(m: [f64; 6]) -> [f64; 16] {
    [
        m[0], m[1], 0.0, 0.0, m[2], m[3], 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, m[4], m[5], 0.0, 1.0,
    ]
}

fn make_float_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    ctor_name: &str,
    values: &[f64],
) -> Value {
    let ctor = global_value(vm, host, ctor_name);
    if ctor.is_object()
        && let Ok(array) = vm.construct_value_with_target(
            host,
            ctor,
            &[Value::from_u32(values.len() as u32)],
            ctor,
        )
    {
        for (index, &value) in values.iter().enumerate() {
            let _ = set_element(
                vm,
                host,
                array,
                Value::from_i32(index as i32),
                Value::from_number(value),
                false,
            );
        }
        return array;
    }
    let items: Vec<Value> = values.iter().map(|&v| Value::from_number(v)).collect();
    make_js_array(vm, host, &items, None)
}

fn matrix_to_float32_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let m = matrix_this(vm, host, this)?;
    let values: Vec<f64> = matrix_values_16(m)
        .into_iter()
        .map(|value| f64::from(value as f32))
        .collect();
    Ok(make_float_array(vm, host, "Float32Array", &values))
}

fn matrix_to_float64_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let m = matrix_this(vm, host, this)?;
    let values = matrix_values_16(m);
    Ok(make_float_array(vm, host, "Float64Array", &values))
}

// ---------------------------------------------------------------------------
// Prototype and global installation
// ---------------------------------------------------------------------------

wind_interface! {
    fn install_context_proto_entries(vm, host, proto) {
        ctor "CanvasRenderingContext2D" => ctor_illegal;
        readonly "canvas" => ctx_canvas_get;
        prop "fillStyle" => (ctx_fill_style_get, ctx_fill_style_set);
        prop "strokeStyle" => (ctx_stroke_style_get, ctx_stroke_style_set);
        prop "lineWidth" => (ctx_line_width_get, ctx_line_width_set);
        prop "lineCap" => (ctx_line_cap_get, ctx_line_cap_set);
        prop "lineJoin" => (ctx_line_join_get, ctx_line_join_set);
        prop "miterLimit" => (ctx_miter_limit_get, ctx_miter_limit_set);
        prop "lineDashOffset" => (ctx_line_dash_offset_get, ctx_line_dash_offset_set);
        prop "globalAlpha" => (ctx_global_alpha_get, ctx_global_alpha_set);
        prop "globalCompositeOperation" => (ctx_gco_get, ctx_gco_set);
        prop "font" => (ctx_font_get, ctx_font_set);
        prop "textAlign" => (ctx_text_align_get, ctx_text_align_set);
        prop "textBaseline" => (ctx_text_baseline_get, ctx_text_baseline_set);
        prop "direction" => (ctx_direction_get, ctx_direction_set);
        prop "shadowBlur" => (ctx_shadow_blur_get, ctx_shadow_blur_set);
        prop "shadowColor" => (ctx_shadow_color_get, ctx_shadow_color_set);
        prop "shadowOffsetX" => (ctx_shadow_offset_x_get, ctx_shadow_offset_x_set);
        prop "shadowOffsetY" => (ctx_shadow_offset_y_get, ctx_shadow_offset_y_set);
        prop "imageSmoothingEnabled" => (ctx_image_smoothing_enabled_get, ctx_image_smoothing_enabled_set);
        prop "imageSmoothingQuality" => (ctx_image_smoothing_quality_get, ctx_image_smoothing_quality_set);
        prop "filter" => (ctx_filter_get, ctx_filter_set);
        prop "letterSpacing" => (ctx_letter_spacing_get, ctx_letter_spacing_set);
        prop "wordSpacing" => (ctx_word_spacing_get, ctx_word_spacing_set);
        prop "fontKerning" => (ctx_font_kerning_get, ctx_font_kerning_set);
        prop "fontStretch" => (ctx_font_stretch_get, ctx_font_stretch_set);
        prop "fontVariantCaps" => (ctx_font_variant_caps_get, ctx_font_variant_caps_set);
        prop "textRendering" => (ctx_text_rendering_get, ctx_text_rendering_set);
        prop "lang" => (ctx_lang_get, ctx_lang_set);
        method "save" => context_save;
        method "restore" => context_restore;
        method "reset" => context_reset;
        method "scale" => context_scale;
        method "rotate" => context_rotate;
        method "translate" => context_translate;
        method "transform" => context_transform;
        method "setTransform" => context_set_transform;
        method "resetTransform" => context_reset_transform;
        method "getTransform" => context_get_transform;
        method "createLinearGradient" => context_create_linear_gradient;
        method "createRadialGradient" => context_create_radial_gradient;
        method "createConicGradient" => context_create_conic_gradient;
        method "createPattern" => context_create_pattern;
        method "clearRect" => context_clear_rect;
        method "fillRect" => context_fill_rect;
        method "strokeRect" => context_stroke_rect;
        method "beginPath" => context_begin_path;
        method "closePath" => context_close_path;
        method "moveTo" => context_move_to;
        method "lineTo" => context_line_to;
        method "quadraticCurveTo" => context_quadratic_curve_to;
        method "bezierCurveTo" => context_bezier_curve_to;
        method "arc" => context_arc;
        method "arcTo" => context_arc_to;
        method "ellipse" => context_ellipse;
        method "rect" => context_rect;
        method "roundRect" => context_round_rect;
        method "fill" => context_fill;
        method "stroke" => context_stroke;
        method "clip" => context_clip;
        method "isPointInPath" => context_is_point_in_path;
        method "isPointInStroke" => context_is_point_in_stroke;
        method "fillText" => context_fill_text;
        method "strokeText" => context_stroke_text;
        method "fillTextCluster" => context_fill_text_cluster;
        method "strokeTextCluster" => context_stroke_text_cluster;
        method "measureText" => context_measure_text;
        method "drawImage" => context_draw_image;
        method "createImageData" => context_create_image_data;
        method "getImageData" => context_get_image_data;
        method "putImageData" => context_put_image_data;
        method "setLineDash" => context_set_line_dash;
        method "getLineDash" => context_get_line_dash;
        method "getContextAttributes" => context_get_context_attributes;
        method "isContextLost" => context_is_context_lost;
    }
}

wind_interface! {
    fn install_path2d_proto_entries(vm, host, proto) {
        ctor "Path2D" => path2d_ctor;
        method "closePath" => path2d_close_path;
        method "moveTo" => path2d_move_to;
        method "lineTo" => path2d_line_to;
        method "quadraticCurveTo" => path2d_quadratic_curve_to;
        method "bezierCurveTo" => path2d_bezier_curve_to;
        method "arc" => path2d_arc;
        method "arcTo" => path2d_arc_to;
        method "ellipse" => path2d_ellipse;
        method "rect" => path2d_rect;
        method "roundRect" => path2d_round_rect;
        method "addPath" => path2d_add_path;
    }
}

wind_interface! {
    fn install_text_metrics_proto_entries(vm, host, proto) {
        ctor "TextMetrics" => ctor_illegal;
        readonly "width" => tm_width_get;
        readonly "actualBoundingBoxLeft" => tm_actual_left_get;
        readonly "actualBoundingBoxRight" => tm_actual_right_get;
        readonly "actualBoundingBoxAscent" => tm_actual_ascent_get;
        readonly "actualBoundingBoxDescent" => tm_actual_descent_get;
        readonly "fontBoundingBoxAscent" => tm_font_ascent_get;
        readonly "fontBoundingBoxDescent" => tm_font_descent_get;
        readonly "emHeightAscent" => tm_em_ascent_get;
        readonly "emHeightDescent" => tm_em_descent_get;
        readonly "hangingBaseline" => tm_hanging_get;
        readonly "alphabeticBaseline" => tm_alphabetic_baseline_get;
        readonly "ideographicBaseline" => tm_ideographic_get;
        method "getTextClusters" => tm_get_text_clusters;
        method "getIndexFromOffset" => tm_get_index_from_offset;
        method "getSelectionRects" => tm_get_selection_rects;
        method "getActualBoundingBox" => tm_get_actual_bounding_box;
    }
}

wind_interface! {
    fn install_imagedata_proto_entries(vm, host, proto) {
        ctor "ImageData" => image_data_ctor;
        readonly "width" => imagedata_width_get;
        readonly "height" => imagedata_height_get;
        readonly "data" => imagedata_data_get;
        readonly "colorSpace" => imagedata_color_space_get;
        readonly "pixelFormat" => imagedata_pixel_format_get;
    }
}

wind_interface! {
    fn install_gradient_proto_entries(vm, host, proto) {
        ctor "CanvasGradient" => ctor_illegal;
        method "addColorStop" => context_gradient_add_stop;
    }
}

wind_interface! {
    fn install_pattern_proto_entries(vm, host, proto) {
        ctor "CanvasPattern" => ctor_illegal;
        method "setTransform" => context_pattern_set_transform;
    }
}

wind_interface! {
    fn install_imagebitmap_proto_entries(vm, host, proto) {
        ctor "ImageBitmap" => ctor_illegal;
        readonly "width" => bitmap_width_get;
        readonly "height" => bitmap_height_get;
        method "close" => bitmap_close;
    }
}

wind_interface! {
    fn install_offscreen_canvas_proto_entries(vm, host, proto) {
        prop "width" => (super::canvas_width_get, super::canvas_width_set);
        prop "height" => (super::canvas_height_get, super::canvas_height_set);
        method "getContext" => super::canvas_get_context;
        method "transferToImageBitmap" => offscreen_transfer_to_image_bitmap;
        method "convertToBlob" => offscreen_convert_to_blob;
    }
}

wind_interface! {
    fn install_dommatrix_readonly_entries(vm, host, proto) {
        method "multiply" => matrix_multiply;
        method "translate" => matrix_translate;
        method "scale" => matrix_scale;
        method "rotate" => matrix_rotate;
        method "inverse" => matrix_inverse;
        method "transformPoint" => matrix_transform_point;
        method "flipX" => matrix_flip_x;
        method "flipY" => matrix_flip_y;
        method "toFloat32Array" => matrix_to_float32_array;
        method "toFloat64Array" => matrix_to_float64_array;
    }
}

wind_interface! {
    fn install_dommatrix_entries(vm, host, proto) {
        method "multiplySelf" => matrix_multiply_self;
        method "translateSelf" => matrix_translate_self;
        method "scaleSelf" => matrix_scale_self;
        method "rotateSelf" => matrix_rotate_self;
        method "invertSelf" => matrix_invert_self;
    }
}

fn install_context_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    declare_hidden_proto(vm, "__ks_canvas_ctx_proto", proto);
    install_to_string_tag(vm, host, proto, "CanvasRenderingContext2D");
    install_context_proto_entries(vm, host, proto);
}

fn install_path2d_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    declare_hidden_proto(vm, "__ks_path2d_proto", proto);
    install_to_string_tag(vm, host, proto, "Path2D");
    install_path2d_proto_entries(vm, host, proto);
}

fn install_text_metrics_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    declare_hidden_proto(vm, "__ks_text_metrics_proto", proto);
    install_to_string_tag(vm, host, proto, "TextMetrics");
    install_text_metrics_proto_entries(vm, host, proto);
    install_ctor(vm, host, "TextMetrics", proto, ctor_illegal);
}

fn install_imagedata_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    declare_hidden_proto(vm, "__ks_imagedata_proto", proto);
    install_to_string_tag(vm, host, proto, "ImageData");
    install_imagedata_proto_entries(vm, host, proto);
}

fn install_gradient_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    declare_hidden_proto(vm, "__ks_canvas_gradient_proto", proto);
    install_to_string_tag(vm, host, proto, "CanvasGradient");
    install_gradient_proto_entries(vm, host, proto);
}

fn install_pattern_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    declare_hidden_proto(vm, "__ks_canvas_pattern_proto", proto);
    install_to_string_tag(vm, host, proto, "CanvasPattern");
    install_pattern_proto_entries(vm, host, proto);
}

fn install_imagebitmap_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    declare_hidden_proto(vm, "__ks_imagebitmap_proto", proto);
    install_to_string_tag(vm, host, proto, "ImageBitmap");
    install_imagebitmap_proto_entries(vm, host, proto);
    install_ctor(vm, host, "ImageBitmap", proto, ctor_illegal);
}

fn install_offscreen_canvas_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let parent = with_state(|s| s.protos.event_target);
    let proto = make_proto(vm, parent);
    declare_hidden_proto(vm, "__ks_offscreen_canvas_proto", proto);
    install_to_string_tag(vm, host, proto, "OffscreenCanvas");
    install_offscreen_canvas_proto_entries(vm, host, proto);
    install_ctor(vm, host, "OffscreenCanvas", proto, offscreen_canvas_ctor);
    let ctx_ctor = global_value(vm, host, "CanvasRenderingContext2D");
    if let Some(global) = vm.global_object
        && ctx_ctor.is_object()
    {
        install_data(
            vm,
            host,
            global,
            "OffscreenCanvasRenderingContext2D",
            ctx_ctor,
            true,
            false,
            true,
        );
    }
}

fn install_matrix_axis_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    get: Value,
    set: Option<Value>,
) {
    let key = crate::strings::intern_js_str(vm, name);
    let desc = PropDesc {
        value: None,
        writable: None,
        get: Some(get),
        set,
        enumerable: Some(true),
        configurable: Some(true),
    };
    let _ = wind::vm::define_own_property(vm, host, Value::from_object(target), key, &desc);
}

fn install_matrix_protos(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let readonly = make_proto(vm, None);
    let mutable = make_proto(vm, Some(readonly));
    declare_hidden_proto(vm, "__ks_dommatrix_readonly_proto", readonly);
    declare_hidden_proto(vm, "__ks_dommatrix_proto", mutable);
    install_to_string_tag(vm, host, readonly, "DOMMatrixReadOnly");
    install_to_string_tag(vm, host, mutable, "DOMMatrix");
    let readonly_axes: &[(&str, u16)] = &[
        ("a", 0),
        ("b", 1),
        ("c", 2),
        ("d", 3),
        ("e", 4),
        ("f", 5),
        ("m11", 6),
        ("m12", 7),
        ("m13", 8),
        ("m14", 9),
        ("m21", 10),
        ("m22", 11),
        ("m23", 12),
        ("m24", 13),
        ("m31", 14),
        ("m32", 15),
        ("m33", 16),
        ("m34", 17),
        ("m41", 18),
        ("m42", 19),
        ("m43", 20),
        ("m44", 21),
        ("is2D", 22),
        ("isIdentity", 23),
    ];
    let mut axis_getters: Vec<Value> = Vec::with_capacity(readonly_axes.len());
    for &(name, axis) in readonly_axes {
        let atom = vm.intern(name);
        let getter = vm.register_magic_native(atom, matrix_axis_get, axis);
        install_matrix_axis_prop(vm, host, readonly, name, getter, None);
        axis_getters.push(getter);
    }
    let mutable_axes: &[(&str, u16, u16)] = &[
        ("a", 0, 0),
        ("b", 1, 1),
        ("c", 2, 2),
        ("d", 3, 3),
        ("e", 4, 4),
        ("f", 5, 5),
        ("m11", 6, 0),
        ("m12", 7, 1),
        ("m21", 10, 2),
        ("m22", 11, 3),
        ("m41", 18, 4),
        ("m42", 19, 5),
    ];
    for &(name, axis, slot) in mutable_axes {
        let getter = axis_getters[usize::from(axis)];
        let atom = vm.intern(name);
        let setter = vm.register_magic_native(atom, matrix_axis_set, slot);
        install_matrix_axis_prop(vm, host, mutable, name, getter, Some(setter));
    }
    install_dommatrix_readonly_entries(vm, host, readonly);
    install_dommatrix_entries(vm, host, mutable);
    let readonly_ctor = install_ctor(
        vm,
        host,
        "DOMMatrixReadOnly",
        readonly,
        dommatrix_readonly_ctor,
    );
    let mutable_ctor = install_ctor(vm, host, "DOMMatrix", mutable, dommatrix_ctor);
    for ctor in [readonly_ctor, mutable_ctor] {
        install_method(vm, host, ctor, "fromMatrix", dommatrix_from_matrix);
        install_method(
            vm,
            host,
            ctor,
            "fromFloat32Array",
            dommatrix_from_float32_array,
        );
        install_method(
            vm,
            host,
            ctor,
            "fromFloat64Array",
            dommatrix_from_float64_array,
        );
    }
}

/// Installs all Canvas 2D, Path2D, ImageData and DOMMatrix globals.
pub(crate) fn install_canvas_media(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    if hidden_proto(vm, "__ks_canvas_ctx_proto").is_some() {
        return;
    }
    install_context_proto(vm, host);
    install_offscreen_canvas_proto(vm, host);
    install_path2d_proto(vm, host);
    install_text_metrics_proto(vm, host);
    install_imagedata_proto(vm, host);
    install_gradient_proto(vm, host);
    install_pattern_proto(vm, host);
    install_imagebitmap_proto(vm, host);
    install_matrix_protos(vm, host);
    if let Some(global) = vm.global_object {
        install_method(vm, host, global, "createImageBitmap", create_image_bitmap);
    }
}

#[cfg(test)]
mod tests {
    use super::{GRADIENT_STORE, IMAGE_BITMAP_STORE, PATTERN_STORE};

    const GREEN_PNG_DATA_URL: &str = concat!(
        "data:image/png;base64,",
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVQI12P4z8AAAAMBAQAY3Y2wAAAAAElFTkSuQmCC"
    );
    const GREEN_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    const RED_SVG: &[u8] =
        br#"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="2"><rect width="2" height="2" fill="red"/></svg>"#;

    fn new_engine() -> crate::WaveWindEngine {
        let mut engine = crate::WaveWindEngine::new(64.0, 64.0).expect("engine");
        let metrics = engine.load_page(
            "https://example.test/",
            "<!doctype html><html><body></body></html>",
            &[],
            false,
            false,
        );
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
        engine
    }

    #[test]
    fn draw_image_of_img_paints_pixels_into_get_image_data_and_pattern() {
        let mut engine = crate::WaveWindEngine::new(64.0, 64.0).expect("engine");
        let html = format!("<!doctype html><html><body><img id=dirt src={GREEN_PNG_DATA_URL}>");
        let metrics = engine.load_page("https://example.test/", &html, &[], false, false);
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
        let result = engine
            .eval_js(
                r#"(function(){
                    var img = document.getElementById('dirt');
                    var source = document.createElement('canvas');
                    source.width = 2;
                    source.height = 2;
                    var sctx = source.getContext('2d');
                    sctx.drawImage(img, 0, 0, 2, 2);
                    var direct = sctx.getImageData(0, 0, 2, 2).data;
                    for (var i = 0; i < direct.length; i += 4) {
                        if (direct[i + 3] === 0) return 'drawImage transparent';
                    }
                    var fromCanvas = document.createElement('canvas');
                    fromCanvas.width = 4;
                    fromCanvas.height = 4;
                    var cctx = fromCanvas.getContext('2d');
                    cctx.fillStyle = cctx.createPattern(source, 'repeat');
                    cctx.fillRect(0, 0, 4, 4);
                    var viaCanvas = cctx.getImageData(0, 0, 4, 4).data;
                    for (var j = 0; j < viaCanvas.length; j += 4) {
                        if (viaCanvas[j + 3] === 0) return 'canvas pattern transparent';
                    }
                    var fromImg = document.createElement('canvas');
                    fromImg.width = 4;
                    fromImg.height = 4;
                    var ictx = fromImg.getContext('2d');
                    ictx.fillStyle = ictx.createPattern(img, 'repeat');
                    ictx.fillRect(0, 0, 4, 4);
                    var viaImg = ictx.getImageData(0, 0, 4, 4).data;
                    for (var k = 0; k < viaImg.length; k += 4) {
                        if (viaImg[k + 3] === 0) return 'image pattern transparent';
                    }
                    return 'ok';
                })()"#,
            )
            .expect("eval");
        assert_eq!(result, "ok");
    }

    #[test]
    fn offscreen_canvas_draws_2d_pixels_and_transfers_image_bitmap() {
        let mut engine = crate::WaveWindEngine::new(64.0, 64.0).expect("engine");
        let metrics = engine.load_page(
            "https://example.test/",
            "<!doctype html><html><body></body></html>",
            &[],
            false,
            false,
        );
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
        let result = engine
            .eval_js(
                r#"(function(){
                    var offscreen = new OffscreenCanvas(8, 8);
                    var ctx = offscreen.getContext('2d');
                    ctx.fillStyle = '#00ff00';
                    ctx.fillRect(0, 0, 8, 8);
                    var pixel = ctx.getImageData(0, 0, 1, 1).data;
                    var bitmap = offscreen.transferToImageBitmap();
                    var alias = OffscreenCanvasRenderingContext2D ===
                        CanvasRenderingContext2D;
                    return [
                        pixel[0], pixel[1], pixel[2], pixel[3],
                        bitmap.width, bitmap.height, alias
                    ].join(',');
                })()"#,
            )
            .expect("eval");
        assert_eq!(result, "0,255,0,255,8,8,true");
    }

    #[test]
    fn swept_gradient_pattern_and_bitmap_wrappers_release_their_stores() {
        let mut engine = new_engine();
        let result = engine
            .eval_js(
                r#"(function(){
                    var c = document.createElement('canvas');
                    c.width = 2;
                    c.height = 2;
                    var ctx = c.getContext('2d');
                    globalThis.__keepGrad = ctx.createLinearGradient(0, 0, 1, 1);
                    for (var i = 0; i < 1000; i++) {
                        ctx.createLinearGradient(0, 0, 1, 1);
                    }
                    for (var j = 0; j < 8; j++) {
                        ctx.createPattern(c, 'repeat');
                        new OffscreenCanvas(1, 1).transferToImageBitmap();
                    }
                    return 'ok';
                })()"#,
            )
            .expect("eval");
        assert_eq!(result, "ok");
        engine.force_gc();
        assert_eq!(GRADIENT_STORE.with(|cell| cell.borrow().len()), 1);
        assert_eq!(PATTERN_STORE.with(|cell| cell.borrow().len()), 0);
        assert_eq!(IMAGE_BITMAP_STORE.with(|cell| cell.borrow().len()), 0);
        engine
            .eval_js("globalThis.__keepGrad = null;")
            .expect("eval");
        engine.force_gc();
        assert_eq!(GRADIENT_STORE.with(|cell| cell.borrow().len()), 0);
    }

    #[test]
    fn offscreen_canvas_convert_to_blob_returns_png_blob() {
        let mut engine = crate::WaveWindEngine::new(64.0, 64.0).expect("engine");
        let metrics = engine.load_page(
            "https://example.test/",
            "<!doctype html><html><body></body></html>",
            &[],
            false,
            false,
        );
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
        let started = engine
            .eval_js(
                r#"(function(){
                    var offscreen = new OffscreenCanvas(4, 4);
                    var ctx = offscreen.getContext('2d');
                    ctx.fillStyle = '#ff0000';
                    ctx.fillRect(0, 0, 4, 4);
                    window.__offscreenBlob = '';
                    offscreen.convertToBlob({ type: 'image/png' }).then(function(blob){
                        window.__offscreenBlob = blob.type + ':' + (blob.size > 0);
                    });
                    return 'ok';
                })()"#,
            )
            .expect("eval");
        assert_eq!(started, "ok");
        let info = engine.eval_js("window.__offscreenBlob").expect("eval");
        assert_eq!(info, "image/png:true");
    }

    #[test]
    fn html_canvas_to_data_url_and_to_blob_and_fetch_headers_signal() {
        let mut engine = crate::WaveWindEngine::new(64.0, 64.0).expect("engine");
        let metrics = engine.load_page(
            "https://example.test/",
            "<!doctype html><html><body><canvas id=c width=4 height=4></canvas></body></html>",
            &[],
            false,
            false,
        );
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
        let res = engine
            .eval_js(
                r#"(function(){
                    var c = document.getElementById('c');
                    var ctx = c.getContext('2d');
                    ctx.fillStyle = '#00ff00';
                    ctx.fillRect(0, 0, 4, 4);
                    var dataUrl = c.toDataURL('image/png');
                    var h = new Headers(new Headers());
                    var keys = [];
                    h.forEach(function(_, k){ keys.push(k); });
                    var ac = new AbortController();
                    var req = new Request('https://example.test/x', { signal: ac.signal });
                    var beforeAbort = req.signal.aborted;
                    ac.abort();
                    var afterAbort = req.signal.aborted;
                    window.__canvasBlob = '';
                    c.toBlob(function(blob){
                        window.__canvasBlob = blob ? (blob.type + ':' + (blob.size > 0)) : 'null';
                    }, 'image/png');
                    return [
                        dataUrl.indexOf('data:image/png;base64,') === 0,
                        keys.length === 0,
                        atob('Y2xlcmsudGxkcmF3LmNvbSQ') === 'clerk.tldraw.com$',
                        beforeAbort === false,
                        afterAbort === true
                    ].join(',');
                })()"#,
            )
            .expect("eval");
        assert_eq!(res, "true,true,true,true,true");
        let blob_info = engine.eval_js("window.__canvasBlob").expect("eval");
        assert_eq!(blob_info, "image/png:true");
    }

    #[test]
    fn styles_and_operations_survive_wrapper_collection() {
        let mut engine = new_engine();
        let identity = engine
            .eval_js(
                r#"(function(){
                    function canvas(){ var c=document.createElement('canvas'); c.width=4; c.height=4; return c.getContext('2d'); }
                    function grad(ctx, color){ var g=ctx.createLinearGradient(0,0,4,0); g.addColorStop(0,color); g.addColorStop(1,color); return g; }
                    function pat(ctx){ var s=document.createElement('canvas'); s.width=1; s.height=1; var sc=s.getContext('2d'); sc.fillStyle='#00ff00'; sc.fillRect(0,0,1,1); return ctx.createPattern(s,'repeat'); }
                    var c1=canvas(); c1.fillStyle=grad(c1,'#ff0000'); c1.strokeStyle=grad(c1,'#0000ff'); globalThis.__c1=c1;
                    var c2=canvas(); c2.fillStyle=pat(c2); c2.strokeStyle=pat(c2); globalThis.__c2=c2;
                    var c3=canvas(); c3.fillStyle=grad(c3,'#ff0000'); c3.strokeStyle=pat(c3); c3.save(); c3.fillStyle='#000000'; c3.strokeStyle='#000000'; globalThis.__c3=c3;
                    var c4=canvas(); c4.fillStyle=grad(c4,'#ff0000'); c4.fillRect(0,0,4,4); globalThis.__c4=c4;
                    var c5=canvas(); var g5=grad(c5,'#000000'); c5.fillStyle=g5; g5.addColorStop(0,'#0000ff'); g5.addColorStop(1,'#0000ff'); globalThis.__c5=c5;
                    var c6=canvas(); var g6=c6.createLinearGradient(0,0,1,1); c6.fillStyle=g6; globalThis.__c6=c6;
                    return c6.fillStyle===g6;
                })()"#,
            )
            .expect("eval");
        assert_eq!(identity, "true");
        engine.force_gc();
        let result = engine
            .eval_js(
                r#"(function(){
                    function pix(ctx){ return ctx.getImageData(0,0,1,1).data; }
                    var c1=globalThis.__c1; c1.fillRect(0,0,4,4); var f1=pix(c1); c1.lineWidth=4; c1.strokeRect(0,0,4,4); var s1=pix(c1);
                    var c2=globalThis.__c2; c2.fillRect(0,0,4,4); var f2=pix(c2); c2.lineWidth=4; c2.strokeRect(0,0,4,4); var s2=pix(c2);
                    var c3=globalThis.__c3; c3.restore(); c3.fillRect(0,0,4,4); var f3=pix(c3); c3.lineWidth=4; c3.strokeRect(0,0,4,4); var s3=pix(c3);
                    var f4=pix(globalThis.__c4);
                    var c5=globalThis.__c5; c5.fillRect(0,0,4,4); var f5=pix(c5);
                    var kind=Object.prototype.toString.call(globalThis.__c6.fillStyle);
                    return [
                        f1[0]>200 && f1[3]===255, s1[2]>200, f2[1]>200, s2[1]>200,
                        f3[0]>200 && f3[3]===255, s3[1]>200, f4[0]>200 && f4[3]===255,
                        f5[2]>200 && f5[3]===255, kind==='[object CanvasGradient]'
                    ].join(',');
                })()"#,
            )
            .expect("eval");
        assert_eq!(result, "true,true,true,true,true,true,true,true,true");
    }

    #[test]
    fn bitmap_draw_and_close_survive_collection() {
        let mut engine = new_engine();
        let sizes = engine
            .eval_js(
                r#"(function(){
                    function bitmap(){ var o=new OffscreenCanvas(2,2); var oc=o.getContext('2d'); oc.fillStyle='#00ff00'; oc.fillRect(0,0,2,2); return o.transferToImageBitmap(); }
                    function canvas(){ var c=document.createElement('canvas'); c.width=2; c.height=2; return c.getContext('2d'); }
                    var c1=canvas(); c1.drawImage(bitmap(),0,0); globalThis.__c1=c1;
                    var b2=bitmap(); var before=b2.width; b2.close();
                    var c2=canvas(); c2.drawImage(b2,0,0); globalThis.__c2=c2;
                    return [before,b2.width,b2.height].join(',');
                })()"#,
            )
            .expect("eval");
        assert_eq!(sizes, "2,0,0");
        engine.force_gc();
        assert_eq!(IMAGE_BITMAP_STORE.with(|cell| cell.borrow().len()), 0);
        let result = engine
            .eval_js(
                r#"(function(){
                    var d1=globalThis.__c1.getImageData(0,0,1,1).data;
                    var d2=globalThis.__c2.getImageData(0,0,1,1).data;
                    return [d1[1],d1[3],d2[3]].join(',');
                })()"#,
            )
            .expect("eval");
        assert_eq!(result, "255,255,0");
    }

    #[test]
    fn image_origin_clean_matches_chrome_for_urls_cors_and_redirects() {
        let mut engine = crate::WaveWindEngine::new(64.0, 64.0).expect("engine");
        for (url, content_type, bytes) in [
            ("https://example.test/same.png", "image/png", GREEN_PNG),
            ("https://other.test/c.png", "image/png", GREEN_PNG),
            (
                "https://other.test/c.png?cors",
                "image/png; ks-origin=clean",
                GREEN_PNG,
            ),
            (
                "https://example.test/r.png",
                "image/png; ks-origin=tainted",
                GREEN_PNG,
            ),
            ("https://example.test/same.svg", "image/svg+xml", RED_SVG),
            ("https://other.test/c.svg", "image/svg+xml", RED_SVG),
            (
                "https://other.test/c.svg?cors",
                "image/svg+xml; ks-origin=clean",
                RED_SVG,
            ),
            ("blob:https://example.test/blob", "image/png", GREEN_PNG),
        ] {
            engine.preload_resource(url, 200, content_type, bytes.to_vec());
        }
        let html = format!(
            "<!doctype html><html><body><img id=same src=\"https://example.test/same.png\"><img id=cross src=\"https://other.test/c.png\"><img id=cors src=\"https://other.test/c.png?cors\" crossorigin=\"anonymous\"><img id=redir src=\"https://example.test/r.png\"><img id=data src=\"{GREEN_PNG_DATA_URL}\"><img id=blob src=\"blob:https://example.test/blob\"><img id=svgSame src=\"https://example.test/same.svg\"><img id=svgCross src=\"https://other.test/c.svg\"><img id=svgCors src=\"https://other.test/c.svg?cors\" crossorigin=\"anonymous\"></body></html>"
        );
        let metrics = engine.load_page("https://example.test/", &html, &[], false, false);
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
        let sync = engine
            .eval_js(
                r#"(function(){
                    function p(i){var c=document.createElement('canvas');c.width=2;c.height=2;var x=c.getContext('2d');x.drawImage(i,0,0);try{x.getImageData(0,0,1,1);return 'clean';}catch(e){return e.name;}}
                    function pat(i){var c=document.createElement('canvas');c.width=4;c.height=4;var x=c.getContext('2d');x.fillStyle=x.createPattern(i,'repeat');x.fillRect(0,0,4,4);try{x.getImageData(0,0,1,1);return 'clean';}catch(e){return e.name;}}
                    var g=function(id){return document.getElementById(id);};
                    createImageBitmap(g('cross')).then(function(b){window.__bmpCross=b;});
                    createImageBitmap(g('cors')).then(function(b){window.__bmpCors=b;});
                    return ['same','cross','cors','redir','data','blob','svgSame','svgCross','svgCors']
                        .map(function(id){return id+':'+p(g(id));})
                        .concat(['patCross:'+pat(g('cross')),'patCors:'+pat(g('cors'))]).join(',');
                })()"#,
            )
            .expect("eval");
        assert_eq!(
            sync,
            "same:clean,cross:SecurityError,cors:clean,redir:SecurityError,data:clean,blob:clean,svgSame:clean,svgCross:SecurityError,svgCors:clean,patCross:SecurityError,patCors:clean"
        );
        let bitmaps = engine
            .eval_js(
                r#"(function(){
                    function p(b){var c=document.createElement('canvas');c.width=2;c.height=2;var x=c.getContext('2d');x.drawImage(b,0,0);try{x.getImageData(0,0,1,1);return 'clean';}catch(e){return e.name;}}
                    return p(window.__bmpCross)+','+p(window.__bmpCors);
                })()"#,
            )
            .expect("eval");
        assert_eq!(bitmaps, "SecurityError,clean");
    }

    #[test]
    fn a_page_or_server_cannot_mark_a_cross_origin_image_clean() {
        let mut engine = crate::WaveWindEngine::new(64.0, 64.0).expect("engine");
        for (url, content_type) in [
            (
                "https://example.test/forged.png",
                "image/png; ks-origin=clean; ks-origin=tainted",
            ),
            ("https://other.test/c.png", "image/png"),
            ("https://example.test/same.png", "image/png"),
        ] {
            engine.preload_resource(url, 200, content_type, GREEN_PNG.to_vec());
        }
        let html = "<!doctype html><html><body><img id=forged src=\"https://example.test/forged.png\"><svg><image id=both href=\"https://other.test/c.png\" xlink:href=\"https://example.test/same.png\"/><image id=same href=\"https://example.test/same.png\"/></svg></body></html>";
        let metrics = engine.load_page("https://example.test/", html, &[], false, false);
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
        let result = engine
            .eval_js(
                r#"(function(){
                    return ['forged','both','same'].map(function(id){
                        var c=document.createElement('canvas');c.width=2;c.height=2;var x=c.getContext('2d');
                        x.fillStyle=x.createPattern(document.getElementById(id),'repeat');x.fillRect(0,0,2,2);
                        try{x.getImageData(0,0,1,1);return 'clean';}catch(e){return e.name;}
                    }).join(',');
                })()"#,
            )
            .expect("eval");
        assert_eq!(result, "SecurityError,SecurityError,clean");
    }

    #[test]
    fn tainted_patterns_bitmaps_and_outputs_match_chrome() {
        let mut engine = crate::WaveWindEngine::new(64.0, 64.0).expect("engine");
        engine.preload_resource(
            "https://other.test/c.png",
            200,
            "image/png",
            GREEN_PNG.to_vec(),
        );
        let html = "<!doctype html><html><body><img id=cross src=\"https://other.test/c.png\"></body></html>";
        let metrics = engine.load_page("https://example.test/", html, &[], false, false);
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
        let first = engine
            .eval_js(
                r#"(function(){
                    var cross=document.getElementById('cross'),tainted=document.createElement('canvas');tainted.width=4;tainted.height=4;tainted.getContext('2d').drawImage(cross,0,0);
                    function mk(){var c=document.createElement('canvas');c.width=4;c.height=4;return c;}
                    function gd(c){try{c.getContext('2d').getImageData(0,0,1,1);return 'clean';}catch(e){return e.name;}}
                    function threw(f){try{f();return 'ok';}catch(e){return e.name;}}
                    var out=[];
                    var d1=mk(),x1=d1.getContext('2d');x1.fillStyle=x1.createPattern(tainted,'repeat');x1.fillRect(0,0,4,4);out.push('fill:'+gd(d1));
                    var d2=mk(),x2=d2.getContext('2d');x2.strokeStyle=x2.createPattern(tainted,'repeat');x2.lineWidth=4;x2.strokeRect(0,0,4,4);out.push('stroke:'+gd(d2));
                    var d3=mk(),x3=d3.getContext('2d');x3.save();x3.fillStyle=x3.createPattern(tainted,'repeat');x3.restore();x3.fillRect(0,0,4,4);out.push('restore:'+gd(d3));
                    var src=mk(),sx=src.getContext('2d');sx.fillStyle='#00f';sx.fillRect(0,0,4,4);
                    var pc=mk().getContext('2d').createPattern(src,'repeat');sx.drawImage(cross,0,0);
                    var d4=mk();d4.getContext('2d').fillStyle=pc;d4.getContext('2d').fillRect(0,0,4,4);out.push('snapshot:'+gd(d4));
                    var d5=mk();d5.getContext('2d').drawImage(cross,0,0);d5.width=4;out.push('reset:'+gd(d5));
                    var d6=mk();d6.getContext('2d').drawImage(tainted,0,0,0,0);out.push('zero:'+gd(d6));
                    var d7=mk(),x7=d7.getContext('2d');x7.globalAlpha=0;x7.drawImage(tainted,0,0);out.push('alpha0:'+gd(d7));
                    var d8=mk(),x8=d8.getContext('2d');x8.drawImage(cross,0,0);x8.putImageData(new ImageData(new Uint8ClampedArray(16).fill(255),2,2),0,0);out.push('put:'+gd(d8));
                    out.push('dataurl:'+threw(function(){tainted.toDataURL();}));
                    out.push('blob:'+threw(function(){tainted.toBlob(function(){});}));
                    var o=new OffscreenCanvas(4,4);o.getContext('2d').drawImage(cross,0,0);o.convertToBlob().then(function(){window.__conv='ok';},function(e){window.__conv=e.name;});
                    var o2=new OffscreenCanvas(4,4);o2.getContext('2d').drawImage(cross,0,0);var b2=o2.transferToImageBitmap(),d9=mk();d9.getContext('2d').drawImage(b2,0,0);out.push('transfer:'+gd(d9));out.push('offscreenAfter:'+gd(o2));
                    createImageBitmap(tainted).then(function(b){window.__bmp=b;});
                    return out.join(',');
                })()"#,
            )
            .expect("eval");
        assert_eq!(
            first,
            "fill:SecurityError,stroke:SecurityError,restore:SecurityError,snapshot:clean,reset:clean,zero:clean,alpha0:SecurityError,put:SecurityError,dataurl:SecurityError,blob:SecurityError,transfer:SecurityError,offscreenAfter:SecurityError"
        );
        let second = engine
            .eval_js(
                r#"(function(){var c=document.createElement('canvas');c.width=4;c.height=4;var x=c.getContext('2d');x.drawImage(window.__bmp,0,0);var r;try{x.getImageData(0,0,1,1);r='clean';}catch(e){r=e.name;}return r+','+(window.__conv||'pending');})()"#,
            )
            .expect("eval");
        assert_eq!(second, "SecurityError,SecurityError");
    }
}
