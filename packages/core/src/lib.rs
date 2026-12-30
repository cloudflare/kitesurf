// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Wasm-facing document core: owns page DOM state and exposes style, layout,
//! paint, and resource APIs.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use wasm_bindgen::prelude::*;
pub(crate) use wave_dom::NodeId;
use wave_dom::{Damage, Document, NodeKind};

use paint::render::{DamageFanout, RbiImageRecency};
use style::transitions::{
    collect_animation_events, AnimationEvent, AnimationStates, TransitionEvent, TransitionStates,
};
use wave_doc::SvgUpdate;

mod dom;
mod js;
mod json_js;
#[cfg(any(target_arch = "wasm32", test))]
mod small_alloc;
#[cfg(any(target_arch = "wasm32", test))]
mod talc_heap;
#[cfg(target_arch = "wasm32")]
mod swap_alloc;

// The counting allocator: it is what lets the store know when wasm memory is under pressure,
// so the store's own paths are the only callers of its hook.
#[cfg(target_arch = "wasm32")]
#[global_allocator]
static ALLOCATOR: swap_alloc::SwapAlloc = swap_alloc::SwapAlloc;
mod ks_tracing;
mod layout;
mod paint;
mod resources;
mod style;
mod style_change;
mod svg_snapshot;
#[cfg(test)]
mod test_assets;
#[cfg(test)]
mod test_support;
mod text_encoding;
#[cfg(test)]
mod tty;
pub(crate) mod wave_doc;
mod zlib_text;

type HandleMap<K, V> = rustc_hash::FxHashMap<K, V>;

const _: () = assert!(std::mem::size_of::<Option<NodeId>>() == 4);
const _: () = assert!(std::mem::size_of::<[Option<NodeId>; 64]>() == 256);
const _: () = assert!(std::mem::size_of::<[u32; 64]>() == 256);

// Dynamic handles span [2^24, 2^30): disjoint from 24-bit slots, strictly greater than any
// gen-1 handle, and within 31-bit signed small-integer range on every JS engine build.
const DYNAMIC_BASE: u32 = 1 << 24;
const MAX_EXTERNAL: u32 = (1 << 30) - 1;
const IDENTITY_CHUNK_SLOTS: usize = 2048;
const IDENTITY_CHUNK_SHIFT: u32 = 11;
const IDENTITY_CHUNK_MASK: usize = IDENTITY_CHUNK_SLOTS - 1;
const IDENTITY_CHUNK_WORDS: usize = IDENTITY_CHUNK_SLOTS / 16;
const DYNAMIC_CHUNK_SLOTS: usize = 64;
const DYNAMIC_CHUNK_SHIFT: u32 = 6;
const DYNAMIC_CHUNK_MASK: usize = DYNAMIC_CHUNK_SLOTS - 1;
const MAX_IDENTITY_GAP: usize = 1 << 20;

const STATE_UNUSED: u32 = 0;
const STATE_GEN1: u32 = 1;
const STATE_RETIRED: u32 = 2;
const STATE_OTHER: u32 = 3;

// Stable u32 handles for nodes given out to JS: first-generation and seeded nodes take handle
// `slot` in 2 bits/slot; later generations and outliers take monotonic slab-chunked handles.
pub(crate) struct NodeHandleMap {
    identity: IdentityHandles,
    next_dynamic: u32,
    dynamic_forward: HandleMap<u32, ForwardChunk>,
    latest_dynamic: HandleMap<u32, LatestChunk>,
    displaced: HandleMap<NodeId, u32>,
}

// 256-byte slab-allocated chunk of 64 dynamic forward entries; freed when `live` reaches zero
// so memory stays bounded by live handles even when an ancient handle stays alive forever.
struct ForwardChunk {
    entries: Box<[Option<NodeId>; DYNAMIC_CHUNK_SLOTS]>,
    live: u8,
}

// 256-byte slab-allocated chunk of 64 latest dynamic reverse entries, freed when `live` hits 0.
// Keying by slot >> 6 also handles forged outlier slots without a separate sparse map.
struct LatestChunk {
    entries: Box<[u32; DYNAMIC_CHUNK_SLOTS]>,
    live: u8,
}

// Chunked 2-bit state per slot (2,048 slots = 512 B/chunk, matching NodeArena::CHUNK_LEN);
// untouched cloned or created slots remain STATE_UNUSED so existing_external answers None.
struct IdentityHandles {
    len: usize,
    chunks: Vec<Option<Box<[u32; IDENTITY_CHUNK_WORDS]>>>,
    other: HandleMap<u32, u8>,
}

impl IdentityHandles {
    fn seeded(len: usize, versions: impl IntoIterator<Item = (usize, u8)>) -> Self {
        let chunk_count = len.div_ceil(IDENTITY_CHUNK_SLOTS);
        let mut handles = Self {
            len,
            chunks: (0..chunk_count).map(|_| None).collect(),
            other: HandleMap::default(),
        };
        for (slot, generation) in versions {
            debug_assert_ne!(generation, 0, "a live node's generation is never 0");
            if generation == 1 {
                handles.set_state(slot, STATE_GEN1);
            } else {
                handles.set_state(slot, STATE_OTHER);
                handles.other.insert(slot as u32, generation);
            }
        }
        handles
    }

    #[cfg(test)]
    #[inline]
    fn len(&self) -> usize {
        self.len
    }

    #[inline]
    fn state(&self, slot: usize) -> u32 {
        let Some(Some(chunk)) = self.chunks.get(slot >> IDENTITY_CHUNK_SHIFT) else {
            return STATE_UNUSED;
        };
        let offset = slot & IDENTITY_CHUNK_MASK;
        (chunk[offset >> 4] >> ((offset & 15) * 2)) & 3
    }

    fn set_state(&mut self, slot: usize, state: u32) {
        let chunk_idx = slot >> IDENTITY_CHUNK_SHIFT;
        if chunk_idx >= self.chunks.len() {
            self.chunks.resize_with(chunk_idx + 1, || None);
        }
        let chunk =
            self.chunks[chunk_idx].get_or_insert_with(|| Box::new([0u32; IDENTITY_CHUNK_WORDS]));
        let offset = slot & IDENTITY_CHUNK_MASK;
        let shift = (offset & 15) * 2;
        let word = &mut chunk[offset >> 4];
        *word = (*word & !(3 << shift)) | ((state & 3) << shift);
        if slot + 1 > self.len {
            self.len = slot + 1;
        }
    }

    #[inline]
    fn resolve(&self, external: u32) -> Option<NodeId> {
        match self.state(external as usize) {
            STATE_GEN1 => NodeId::from_parts(external, 1),
            STATE_OTHER => NodeId::from_parts(external, *self.other.get(&external)?),
            _ => None,
        }
    }
    #[inline]
    fn existing_external(&self, id: NodeId) -> Option<u32> {
        let slot = slot_of(id);
        let generation = id.generation();
        match self.state(slot) {
            STATE_GEN1 if generation == 1 => Some(slot as u32),
            STATE_OTHER if self.other.get(&(slot as u32)) == Some(&generation) => Some(slot as u32),
            _ => None,
        }
    }

    fn retire(&mut self, external: u32) {
        let slot = external as usize;
        let prev = self.state(slot);
        if prev == STATE_OTHER {
            self.other.remove(&external);
        }
        if prev == STATE_GEN1 || prev == STATE_OTHER {
            self.set_state(slot, STATE_RETIRED);
        }
    }
}

#[inline]
fn slot_of(id: NodeId) -> usize {
    id.index() as usize
}

fn trim_chunk_map<V>(map: &mut HandleMap<u32, V>) {
    if map.is_empty() {
        *map = HandleMap::default();
    } else if map.capacity() > 32 && map.len() * 4 < map.capacity() {
        map.shrink_to_fit();
    }
}
impl NodeHandleMap {
    const NO_EXTERNAL: u32 = u32::MAX;
    const DYNAMIC_BASE: u32 = DYNAMIC_BASE;
    const MAX_EXTERNAL: u32 = MAX_EXTERNAL;

    fn seeded(doc: &crate::wave_doc::WaveDoc) -> Self {
        let root = doc.root();
        assert_eq!(slot_of(root), 0, "the document root must be handle 0");
        let slots = doc
            .iter_nodes()
            .map(|(id, _)| slot_of(id))
            .max()
            .map_or(1, |max| max + 1);
        let identity = IdentityHandles::seeded(
            slots,
            doc.iter_nodes()
                .map(|(id, _)| (slot_of(id), id.generation())),
        );
        Self {
            identity,
            next_dynamic: Self::DYNAMIC_BASE,
            dynamic_forward: HandleMap::default(),
            latest_dynamic: HandleMap::default(),
            displaced: HandleMap::default(),
        }
    }

    /// Mark live nodes that have no handle yet, so seeded handles match a whole parse.
    fn seed_missing(&mut self, doc: &crate::wave_doc::WaveDoc) {
        for (id, _) in doc.iter_nodes() {
            if self.existing_external(id).is_some() {
                continue;
            }
            let (slot, generation) = (slot_of(id), id.generation());
            if generation == 1 {
                self.identity.set_state(slot, STATE_GEN1);
            } else {
                self.identity.set_state(slot, STATE_OTHER);
                self.identity.other.insert(slot as u32, generation);
            }
        }
    }

    #[inline]
    pub(crate) fn max_new_external(&self, count: u32) -> u32 {
        self.next_dynamic
            .saturating_add(count)
            .min(Self::MAX_EXTERNAL)
    }

    #[inline]
    fn latest_dynamic(&self, slot: usize) -> Option<u32> {
        if self.latest_dynamic.is_empty() {
            return None;
        }
        let chunk = self
            .latest_dynamic
            .get(&((slot >> DYNAMIC_CHUNK_SHIFT) as u32))?;
        let external = chunk.entries[slot & DYNAMIC_CHUNK_MASK];
        (external != Self::NO_EXTERNAL).then_some(external)
    }

    #[inline]
    pub(crate) fn resolve(&self, external: u32) -> Option<NodeId> {
        if external < Self::DYNAMIC_BASE {
            return self.identity.resolve(external);
        }
        if self.dynamic_forward.is_empty() {
            return None;
        }
        let offset = (external - Self::DYNAMIC_BASE) as usize;
        let chunk = self
            .dynamic_forward
            .get(&((offset >> DYNAMIC_CHUNK_SHIFT) as u32))?;
        chunk.entries[offset & DYNAMIC_CHUNK_MASK]
    }

    #[inline]
    pub(crate) fn external_for_opaque(&self, opaque: usize) -> Option<u32> {
        let id = NodeId::from_raw(opaque as u32)?;
        self.existing_external(id)
    }

    #[inline]
    pub(crate) fn existing_external(&self, id: NodeId) -> Option<u32> {
        if let Some(external) = self.identity.existing_external(id) {
            return Some(external);
        }
        if let Some(external) = self.latest_dynamic(slot_of(id)) {
            if self.resolve(external) == Some(id) {
                return Some(external);
            }
        }
        if self.displaced.is_empty() {
            return None;
        }
        self.displaced.get(&id).copied()
    }

    fn external_for_live_opaque(
        &mut self,
        doc: &crate::wave_doc::WaveDoc,
        opaque: usize,
    ) -> Option<u32> {
        if let Some(external) = self.external_for_opaque(opaque) {
            if self.resolve(external).is_some_and(|internal| {
                internal.raw() as usize == opaque && doc.links(internal).is_some()
            }) {
                return Some(external);
            }
        }
        let internal = doc
            .iter_nodes()
            .find_map(|(id, _)| (id.raw() as usize == opaque).then_some(id))?;
        Some(self.external_for(internal))
    }

    #[inline]
    pub(crate) fn external_for(&mut self, internal: NodeId) -> u32 {
        if let Some(external) = self.existing_external(internal) {
            return external;
        }
        let slot = slot_of(internal);
        if internal.generation() == 1
            && self.identity.state(slot) == STATE_UNUSED
            && slot <= self.identity.len.saturating_add(MAX_IDENTITY_GAP)
        {
            self.identity.set_state(slot, STATE_GEN1);
            return slot as u32;
        }
        self.alloc_dynamic(internal)
    }

    fn alloc_dynamic(&mut self, internal: NodeId) -> u32 {
        let external = self.next_dynamic;
        assert!(
            external <= Self::MAX_EXTERNAL,
            "external node handle space exhausted"
        );
        self.next_dynamic = external + 1;
        self.insert_dynamic_forward(external, internal);
        if let Some(previous) = self.set_latest_dynamic(slot_of(internal), external) {
            // The older dynamic generation still resolves, so keep its handle reachable.
            if let Some(previous_id) = self.resolve(previous) {
                self.displaced.insert(previous_id, previous);
            }
        }
        external
    }

    fn insert_dynamic_forward(&mut self, external: u32, internal: NodeId) {
        let offset = (external - Self::DYNAMIC_BASE) as usize;
        let chunk_id = (offset >> DYNAMIC_CHUNK_SHIFT) as u32;
        let chunk = self
            .dynamic_forward
            .entry(chunk_id)
            .or_insert_with(|| ForwardChunk {
                entries: Box::new([None; DYNAMIC_CHUNK_SLOTS]),
                live: 0,
            });
        chunk.entries[offset & DYNAMIC_CHUNK_MASK] = Some(internal);
        chunk.live += 1;
    }

    fn set_latest_dynamic(&mut self, slot: usize, external: u32) -> Option<u32> {
        let chunk_id = (slot >> DYNAMIC_CHUNK_SHIFT) as u32;
        let chunk = self
            .latest_dynamic
            .entry(chunk_id)
            .or_insert_with(|| LatestChunk {
                entries: Box::new([Self::NO_EXTERNAL; DYNAMIC_CHUNK_SLOTS]),
                live: 0,
            });
        let entry = &mut chunk.entries[slot & DYNAMIC_CHUNK_MASK];
        let previous = std::mem::replace(entry, external);
        if previous == Self::NO_EXTERNAL {
            chunk.live += 1;
            return None;
        }
        Some(previous)
    }

    fn retire(&mut self, internal: NodeId) {
        let Some(external) = self.existing_external(internal) else {
            return;
        };
        if external < Self::DYNAMIC_BASE {
            self.identity.retire(external);
            return;
        }
        self.remove_dynamic_forward(external);
        self.displaced.remove(&internal);
        self.forget_latest_dynamic(slot_of(internal), external);
    }

    fn remove_dynamic_forward(&mut self, external: u32) {
        let offset = (external - Self::DYNAMIC_BASE) as usize;
        let chunk_id = (offset >> DYNAMIC_CHUNK_SHIFT) as u32;
        let Some(chunk) = self.dynamic_forward.get_mut(&chunk_id) else {
            return;
        };
        if chunk.entries[offset & DYNAMIC_CHUNK_MASK].take().is_none() {
            return;
        }
        chunk.live -= 1;
        if chunk.live == 0 {
            self.dynamic_forward.remove(&chunk_id);
            trim_chunk_map(&mut self.dynamic_forward);
        }
    }

    fn forget_latest_dynamic(&mut self, slot: usize, external: u32) {
        let chunk_id = (slot >> DYNAMIC_CHUNK_SHIFT) as u32;
        let Some(chunk) = self.latest_dynamic.get_mut(&chunk_id) else {
            return;
        };
        let entry = &mut chunk.entries[slot & DYNAMIC_CHUNK_MASK];
        if *entry != external {
            return;
        }
        *entry = Self::NO_EXTERNAL;
        chunk.live -= 1;
        if chunk.live == 0 {
            self.latest_dynamic.remove(&chunk_id);
            trim_chunk_map(&mut self.latest_dynamic);
        }
    }

    #[cfg(test)]
    fn dynamic_bytes(&self) -> usize {
        let map_bytes = |cap: usize, entry: usize| cap * (entry + 1);
        let forward_chunks = self.dynamic_forward.len()
            * std::mem::size_of::<[Option<NodeId>; DYNAMIC_CHUNK_SLOTS]>();
        let latest_chunks =
            self.latest_dynamic.len() * std::mem::size_of::<[u32; DYNAMIC_CHUNK_SLOTS]>();
        forward_chunks
            + latest_chunks
            + map_bytes(
                self.dynamic_forward.capacity(),
                std::mem::size_of::<(u32, ForwardChunk)>(),
            )
            + map_bytes(
                self.latest_dynamic.capacity(),
                std::mem::size_of::<(u32, LatestChunk)>(),
            )
            + map_bytes(
                self.displaced.capacity(),
                std::mem::size_of::<(NodeId, u32)>(),
            )
    }
}

#[cfg(test)]
fn wave_node_id(external: u32) -> NodeId {
    NodeId::from_parts(external, 1).expect("test handle fits")
}

#[cfg(test)]
fn wasm_node_id(internal: NodeId) -> u32 {
    internal.index()
}

#[wasm_bindgen(start)]
pub fn start() {
    install_panic_hook();
    ks_tracing::init();
    style::cssom::init_style_prefs();
    #[cfg(target_arch = "wasm32")]
    wind::set_seed_source(crate::js::wind_v8_host::hash_seed_source);
}

/// Start counting time and allocations per probed function, for the profiling build.
#[cfg(hotpath_wasm)]
#[wasm_bindgen]
pub fn ks_profile_start() {
    hotpath::start_totals(swap_alloc::alloc_counters);
}

/// End `ks_profile_start` and return its totals as JSON.
#[cfg(hotpath_wasm)]
#[wasm_bindgen]
pub fn ks_profile_take() -> String {
    hotpath::take_totals()
}

fn install_panic_hook() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        std::panic::set_hook(Box::new(|info| {
            let payload = info.payload();
            let msg: &str = if let Some(s) = payload.downcast_ref::<&str>() {
                s
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.as_str()
            } else {
                ""
            };
            let location = info
                .location()
                .map(|l| format!("{}:{}", l.file(), l.line()))
                .unwrap_or_default();
            let stylo_cascade = location.contains("stylo")
                || location.contains("data.rs")
                || msg.contains("primary_styles")
                || msg.contains("Option::unwrap()` on a `None` value");
            let refcell_cascade =
                msg.contains("RefCell already") || msg.contains("already mutably borrowed");
            if stylo_cascade || refcell_cascade {
                ks_panic_log(&location, msg);
                return;
            }
            #[cfg(feature = "console_error_panic_hook")]
            console_error_panic_hook::hook(info);
        }));
    });
}

// Console-error extern + JS `Error` constructor for stack capture.
// Bare extern matches the technique `console_error_panic_hook` itself
// uses internally (see registry source); keeps the dep graph unchanged.
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = console, js_name = error)]
    fn console_error(msg: &str);

    #[wasm_bindgen(js_namespace = console, js_name = warn)]
    fn console_warn(msg: &str);
}

pub(crate) fn console_warn_str(msg: &str) {
    #[cfg(target_arch = "wasm32")]
    console_warn(msg);
    #[cfg(not(target_arch = "wasm32"))]
    eprintln!("{msg}");
}

#[wasm_bindgen]
extern "C" {

    // FFI: Keep a distinct Rust name because `JsError` is imported; `js_class`
    // still binds this type to the global JavaScript `Error` constructor.
    #[wasm_bindgen(js_name = "Error")]
    type KsPanicError;

    #[wasm_bindgen(constructor, js_class = "Error")]
    fn new() -> KsPanicError;

    #[wasm_bindgen(structural, method, getter, js_class = "Error")]
    fn stack(this: &KsPanicError) -> String;
}

fn ks_panic_log(location: &str, msg: &str) {
    let err = KsPanicError::new();
    let stack = err.stack();
    let head = if location.is_empty() {
        format!("[cs panic] {}", msg)
    } else {
        format!("[cs panic] @{} :: {}", location, msg)
    };
    let full = format!("{}\n{}", head, stack);
    console_error(&full);
}

/// What a flush brings up to date. Matrices of SVG elements only depend on boxes, and scripts read
/// one after each change of a chart.
#[derive(Copy, Clone, PartialEq)]
enum Flush {
    Style,
    Boxes,
    All,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
enum LayoutMode {
    Full,
    Off,
}

#[cfg(test)]
pub(crate) static STYLE_CASCADE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

static DIMS_ONLY_IMAGES: AtomicBool = AtomicBool::new(false);

thread_local! {
    static TTY_UA_SHEET: RefCell<Option<String>> = const { RefCell::new(None) };
}

#[wasm_bindgen(js_name = "setTtyUaCss")]
pub fn set_tty_ua_css(css: String) {
    TTY_UA_SHEET.with(|c| {
        *c.borrow_mut() = if css.trim().is_empty() {
            None
        } else {
            Some(css)
        };
    });
}

thread_local! {
    static TTY_CELL: Cell<Option<(f32, f32)>> = const { Cell::new(None) };
}

#[wasm_bindgen(js_name = "setTtyCellGrid")]
pub fn set_tty_cell_grid(w: f32, h: f32) {
    let ok = |v: f32| v.is_finite() && v >= 1.0;
    TTY_CELL.with(|c| c.set(if ok(w) && ok(h) { Some((w, h)) } else { None }));
}

fn tty_ua_sheet() -> Option<String> {
    TTY_UA_SHEET.with(|c| c.borrow().clone())
}

// A page owns its provider, but its pending handlers hold an Arc back to the provider.
// Dropping the last document drops those handlers so the provider itself can go.
impl Drop for crate::wave_doc::WaveDoc {
    fn drop(&mut self) {
        if let Some(provider) = self.net_provider.as_ref() {
            provider.clear_pending();
        }
    }
}

/// Parse `html` into a wave document with the requested scripting flag and viewport.
#[cfg_attr(hotpath_wasm, hotpath::measure)]
pub(crate) fn parse_html_document(
    html: &str,
    base_url: &str,
    scripting: bool,
    width: u32,
    height: u32,
    dark: bool,
) -> crate::wave_doc::WaveDoc {
    let fonts = crate::resources::fonts::clone_wave_font_registry();
    let net_provider = Arc::new(crate::resources::net::KitesurfNetProvider::new());
    let pending_redraw = Arc::new(AtomicBool::new(false));
    crate::wave_doc::WaveDoc::parse_html_parts(
        &[html],
        base_url,
        scripting,
        width,
        height,
        dark,
        fonts,
        net_provider,
        pending_redraw,
        renderer_mode(),
    )
}

const DEFAULT_VIEWPORT_WIDTH: u32 = 1280;
const DEFAULT_VIEWPORT_HEIGHT: u32 = 720;

const UTF8_STRIDE_BYTES: usize = 64;
const UTF8_MAX_TAIL_BYTES: usize = 3;
const UTF8_CONT_MASK: u8 = 0xC0;
const UTF8_CONT_TAG: u8 = 0x80;

/// Whether every byte of a 64-byte stride is ASCII; wasm32 uses four SIMD128 lanes.
#[inline]
fn stride_all_ascii(stride: &[u8; UTF8_STRIDE_BYTES]) -> bool {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use crate::dom::source_scan::load_v128;
        use core::arch::wasm32::{i8x16_bitmask, v128_or};

        let (Ok(b0), Ok(b1), Ok(b2), Ok(b3)) = (
            <&[u8; 16]>::try_from(&stride[0..16]),
            <&[u8; 16]>::try_from(&stride[16..32]),
            <&[u8; 16]>::try_from(&stride[32..48]),
            <&[u8; 16]>::try_from(&stride[48..64]),
        ) else {
            return true;
        };
        let any = v128_or(
            v128_or(load_v128(b0), load_v128(b1)),
            v128_or(load_v128(b2), load_v128(b3)),
        );
        i8x16_bitmask(any) == 0
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        stride.iter().all(|&byte| byte < 0x80)
    }
}

/// Bit `i` is set when byte `i` of the 64-byte stride is non-ASCII.
#[inline]
fn stride_high_mask(stride: &[u8; UTF8_STRIDE_BYTES]) -> u64 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        use crate::dom::source_scan::load_v128;
        use core::arch::wasm32::i8x16_bitmask;

        let (Ok(b0), Ok(b1), Ok(b2), Ok(b3)) = (
            <&[u8; 16]>::try_from(&stride[0..16]),
            <&[u8; 16]>::try_from(&stride[16..32]),
            <&[u8; 16]>::try_from(&stride[32..48]),
            <&[u8; 16]>::try_from(&stride[48..64]),
        ) else {
            return 0;
        };
        let lane_mask = |lane: &[u8; 16]| u64::from(i8x16_bitmask(load_v128(lane)));
        lane_mask(b0) | (lane_mask(b1) << 16) | (lane_mask(b2) << 32) | (lane_mask(b3) << 48)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let mut mask = 0u64;
        for (i, &byte) in stride.iter().enumerate() {
            if byte >= 0x80 {
                mask |= 1u64 << i;
            }
        }
        mask
    }
}

/// Validates `bytes` as UTF-8 using 64-byte wasm SIMD ASCII skips and `core::str::from_utf8` on
/// coalesced non-ASCII spans, falling back to `String::from_utf8_lossy` on invalid UTF-8.
#[cfg_attr(hotpath_wasm, hotpath::measure)]
pub(crate) fn simd_from_utf8_lossy(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    let len = bytes.len();
    let mut rest = bytes;
    let mut pos = 0usize;
    while let Some((stride, next)) = rest.split_first_chunk::<UTF8_STRIDE_BYTES>() {
        if stride_all_ascii(stride) {
            rest = next;
            pos += UTF8_STRIDE_BYTES;
            continue;
        }
        let mask = stride_high_mask(stride);
        let check_start = pos + mask.trailing_zeros() as usize;
        let mut last = pos + (u64::BITS - mask.leading_zeros()) as usize;
        let mut look = next;
        let mut next_pos = pos + UTF8_STRIDE_BYTES;
        while let Some((stride, after)) = look.split_first_chunk::<UTF8_STRIDE_BYTES>() {
            if stride_all_ascii(stride) {
                look = after;
                next_pos += UTF8_STRIDE_BYTES;
                break;
            }
            let mask = stride_high_mask(stride);
            last = next_pos + (u64::BITS - mask.leading_zeros()) as usize;
            look = after;
            next_pos += UTF8_STRIDE_BYTES;
        }
        // A multi-byte char starting at the last high byte may continue past the stride.
        let mut end = last;
        let limit = end.saturating_add(UTF8_MAX_TAIL_BYTES).min(len);
        while end < limit && (bytes[end] & UTF8_CONT_MASK) == UTF8_CONT_TAG {
            end += 1;
        }
        if core::str::from_utf8(&bytes[check_start..end]).is_err() {
            return String::from_utf8_lossy(bytes);
        }
        if end > next_pos {
            look = look.get(end - next_pos..).unwrap_or_default();
        }
        rest = look;
        pos = next_pos.max(end);
    }
    if core::str::from_utf8(rest).is_err() {
        return String::from_utf8_lossy(bytes);
    }
    // SAFETY: Every byte in `bytes` is proven valid UTF-8: ASCII strides hold only bytes below
    // 0x80, and each maximal run of non-ASCII strides is checked by `core::str::from_utf8` from
    // its first high byte through its last (plus any continuation bytes past the stride); invalid
    // input returns `String::from_utf8_lossy`. Bytes between checked spans are ASCII.
    std::borrow::Cow::Borrowed(unsafe { core::str::from_utf8_unchecked(bytes) })
}

static DARK_COLOR_SCHEME: AtomicBool = AtomicBool::new(false);

#[wasm_bindgen(js_name = "setDarkColorScheme")]
pub fn set_dark_color_scheme(dark: bool) {
    DARK_COLOR_SCHEME.store(dark, Ordering::Relaxed);
}

pub(crate) fn dark_color_scheme() -> bool {
    DARK_COLOR_SCHEME.load(Ordering::Relaxed)
}

pub(crate) fn emulated_color_scheme() -> bool {
    dark_color_scheme()
}

#[wasm_bindgen(js_name = "setDimsOnlyImages")]
pub fn set_dims_only_images(enabled: bool) {
    DIMS_ONLY_IMAGES.store(enabled, Ordering::Relaxed);
}

pub(crate) fn renderer_mode() -> bool {
    DIMS_ONLY_IMAGES.load(Ordering::Relaxed)
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    static ANIMATION_CLOCK: Cell<Option<f64>> = const { Cell::new(None) };
}

fn now_for_animations() -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(now) = ANIMATION_CLOCK.get() {
            return now;
        }
        // Local workerd advances Date.now() during synchronous script execution, so layout flushes
        // share one sample until the script yields.
        wasm_bindgen_futures::spawn_local(async {
            ANIMATION_CLOCK.set(None);
        });
        // Date.now() can freeze during execution, so the parent stamps its own clock onto every
        // message and page-script mirrors the max into ksInternals.clockFloorMs. Take whichever
        // clock is further along.
        let mut now_ms = js_sys::Date::now();
        if let Some(floor) = js::internals::get("clockFloorMs").and_then(|v| v.as_f64()) {
            if floor > now_ms {
                now_ms = floor;
            }
        }
        let now = now_ms / 1000.0;
        ANIMATION_CLOCK.set(Some(now));
        now
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0)
    }
}

/// Resolve-pipeline dirtiness. Every change that dirties layout also dirties styles, so a
/// style-only flush (`ensure_style`) stays valid until the next one.
struct LayoutDirty {
    layout: std::cell::Cell<bool>,
    style: std::cell::Cell<bool>,
    pictures: std::cell::Cell<bool>,
}

impl LayoutDirty {
    fn new() -> Self {
        Self {
            layout: std::cell::Cell::new(true),
            style: std::cell::Cell::new(true),
            pictures: std::cell::Cell::new(false),
        }
    }

    fn get(&self) -> bool {
        self.layout.get() || self.pictures.get()
    }

    /// Whether boxes can be outdated, and not only the pictures of inline SVGs in them.
    /// Those are left out of a flush for boxes.
    fn boxes(&self) -> bool {
        self.layout.get()
    }

    fn set(&self, dirty: bool) {
        self.layout.set(dirty);
        self.style.set(dirty);
        self.pictures.set(false);
    }
}

pub(crate) struct PinnedRectsCacheEntry {
    pub(crate) key: (u32, u32, u32),
    pub(crate) rects: Option<Vec<f64>>,
}

/// What the rects on the screen followed from when `geometryEpoch` was last read. A scroll of a box
/// inside the page starts no layout, so the offsets are compared.
#[derive(Default)]
struct SeenGeometry {
    epoch: u32,
    layout: u32,
    moves: u32,
    scroll: wave_layout::query::ScrollState,
}

type PinnedCandidatesCacheEntry = (u32, Option<Rc<[NodeId]>>);

/// Holds one page's DOM and associated mutable state behind the Wasm handle.
/// Dropping the handle releases that state; Wind fast-path references hold only weak links.
#[wasm_bindgen]
pub struct DomHandle {
    // Rc so the Wind fast path (wind_dom_fastpath.rs) can hold a Weak
    // and never dangle if JS frees the handle: upgrade fails → slow path.
    doc: Rc<RefCell<crate::wave_doc::WaveDoc>>,
    /// Maps Wave node IDs to the stable IDs JavaScript and CDP see. Shared with the Wind fast
    /// path, which mints IDs for nodes it returns.
    node_handles: Rc<RefCell<NodeHandleMap>>,
    /// Elements whose aria-hidden the accessibility tree dropped because they held focus. Chrome
    /// keeps such an element exposed after focus moves on, for as long as the document lives.
    pub(crate) ax_discarded_aria_hidden: RefCell<HashSet<u32>>,
    /// Shadow roots that the parser attached from declarative templates. The DOM shim must claim
    /// each one through `attachShadow`, which records its mode, before the page can see it.
    pub(crate) pending_declarative_roots: RefCell<rustc_hash::FxHashSet<wave_dom::NodeId>>,
    /// The document URL; relative URLs resolve against it.
    base_url: String,
    /// Whether the page's scripts run in this document, which decides how `<noscript>` parses,
    /// serializes and renders.
    scripting: bool,
    /// Set by DOM and viewport changes; the next geometry read runs a resolve.
    layout_dirty: Rc<LayoutDirty>,
    /// A transition or animation was running at the last resolve, so later reads resolve again
    /// even when the DOM is unchanged.
    animating: Cell<bool>,
    /// Animation clock of the last resolve. An animating page skips a resolve when the clock has
    /// not advanced.
    last_resolve_now: Cell<f64>,
    /// Bumped by every resolve that can change geometry or overflow, so caches and size
    /// polls can tell "nothing relaid out since I looked" without re-reading geometry.
    layout_epoch: Rc<Cell<u32>>,
    /// What `geometryEpoch` saw last. The epoch only moves when somebody asks for it, so a scroll
    /// does not have to report itself.
    seen_geometry: RefCell<SeenGeometry>,
    /// Bumped only when box construction (`position`) or `background-attachment: fixed` changes.
    pinned_candidates_epoch: Cell<u32>,
    /// Cached pinned rects keyed on `(layout_epoch, scroll_x_bits, scroll_y_bits)`.
    pinned_rects_cache: RefCell<Option<PinnedRectsCacheEntry>>,
    /// Pinned candidates per `pinned_candidates_epoch`: `None` when a node has a fixed
    /// background, so a scroll cannot be shifted at all.
    pinned_candidates_cache: RefCell<Option<PinnedCandidatesCacheEntry>>,
    /// Resolves run so far: `[mutation-driven, animation-only]`. An animation-only resolve
    /// re-cascades every running animation with nothing else to show for it. Reported through
    /// Kitesurf.getMemoryStats.
    resolve_counts: std::cell::Cell<[u32; 2]>,
    #[cfg(test)]
    style_passes: std::cell::Cell<u32>,
    /// Per-(node, property) transition state as of the last resolve.
    /// Diffed against the next one to synthesise the DOM events;
    /// stylo clears `is_new` before we ever see it.
    transition_states: RefCell<TransitionStates>,
    /// Transition events queued for `takeTransitionEvents`.
    transition_events: RefCell<Vec<TransitionEvent>>,
    /// Per-animation phase as of the last resolve, diffed like `transition_states`.
    animation_states: RefCell<AnimationStates>,
    /// Animation events queued for `takeAnimationEvents`.
    animation_events: RefCell<Vec<AnimationEvent>>,
    /// True while the page has an `animation*` listener. Resolves always track animation
    /// phases, but rank and queue events only while this is set.
    animation_events_requested: Cell<bool>,
    /// Element.animate effects. Each resolve samples them into stylo's script animations,
    /// and a running one keeps `animating` set the way a CSS animation does.
    waapi: RefCell<style::waapi::Waapi>,
    /// `Off` skips style and layout entirely, for callers that only need the DOM.
    layout_mode: Cell<LayoutMode>,
    /// `position: sticky` nodes found by the last layout.
    sticky_nodes: RefCell<Vec<NodeId>>,
    /// True once `sticky_nodes` has been collected after layout; only CONSTRUCT damage rescans.
    sticky_collected: Cell<bool>,
    /// True when `set_page_scroll` deferred sticky pin updates while layout was dirty.
    sticky_scroll_dirty: Cell<bool>,
    /// Page scroll position that sticky offsets are computed against.
    page_scroll: Cell<layout::sticky::PageScroll>,
    /// Resolved top, right, bottom, and left sticky insets per node, for computed style.
    sticky_insets: RefCell<HashMap<NodeId, [Option<f32>; 4]>>,
    /// The node holding each template's content once the DOM shim has moved it out of the
    /// element, keyed by the template. Serialization reads the content from there.
    template_contents: RefCell<crate::dom::tree::TemplateContents>,
    /// Queues the document's resource fetches for the host and receives their results.
    net_provider: Arc<crate::resources::net::KitesurfNetProvider>,
    /// Set by `ShellProvider::request_redraw` whenever blitz queues a message or redraw.
    pending_redraw: Arc<AtomicBool>,
    /// Set when a Stylo cascade panics so `prepare_for_paint` sweeps unstyled nodes once.
    cascade_panicked: Cell<bool>,
    /// Backing surfaces for the page's `<canvas>` 2D contexts.
    canvas2d: RefCell<paint::canvas2d::CanvasRegistry>,
    // Resources referenced by recorded scenes, kept so the renderer can fetch the ones it lacks
    // (`getPaintResources`).
    /// Glyph outline paths by glyph hash.
    rbi_glyph_cache: RefCell<HashMap<u64, Vec<u8>>>,
    /// Glyphs whose outlines were already extracted, per font.
    rbi_glyph_seen: RefCell<crate::paint::scene_record::GlyphSeen>,
    /// Reverse cmap and advance tables per font, reused across recordings.
    rbi_font_tables: RefCell<crate::paint::scene_record::FontTableCache>,
    /// Font data and face index by font hash.
    rbi_font_bytes: RefCell<HashMap<u64, (peniko::Blob<u8>, u32)>>,
    /// Encoded images by image hash.
    rbi_image_cache: RefCell<HashMap<u64, crate::paint::scene_record::ImageInfo>>,
    /// Last recording that used each image, for evicting stale entries.
    rbi_image_recency: RefCell<RbiImageRecency>,
    /// The last scene recorded for the host to copy out of linear memory (`stagedScenePtr`).
    staged_scene: RefCell<Vec<u8>>,
    /// Shares blitz's single damage summary between screencast and other readers.
    damage_fanout: RefCell<DamageFanout>,
}

// wasm-bindgen requires this marker for exported receivers. The handle is
// isolate-local, unwinding drops its RefCell guards, and layout recovery clears
// style snapshots and rebuilds inline trees stranded by a panic.
impl std::panic::RefUnwindSafe for DomHandle {}

/// A document parse fed in pieces of UTF-8, so the source never sits in wasm memory whole. It
/// shares its live document with a [`DomHandle`] from the start, so a page can paint while it
/// downloads; `finish` completes the parse and returns the handle.
#[wasm_bindgen]
pub struct DomParse {
    stream: Option<crate::wave_doc::DocumentStream>,
    doc: Rc<RefCell<crate::wave_doc::WaveDoc>>,
    node_handles: Rc<RefCell<NodeHandleMap>>,
    layout_dirty: Rc<LayoutDirty>,
    layout_epoch: Rc<Cell<u32>>,
    resolved_base: String,
    scripting: bool,
    net_provider: Arc<crate::resources::net::KitesurfNetProvider>,
    pending_redraw: Arc<AtomicBool>,
}

// wasm-bindgen requires this marker for exported receivers. The shared document holds no borrows
// between calls, and a panic in feed restores it before unwinding.
impl std::panic::RefUnwindSafe for DomParse {}

#[wasm_bindgen]
impl DomParse {
    /// Open a parse of a document served from `base_url`. Feed it bytes, then call `finish`.
    #[wasm_bindgen(constructor)]
    pub fn new(
        base_url: &str,
        scripting: bool,
        xml: bool,
        viewport_width: Option<u32>,
        viewport_height: Option<u32>,
    ) -> DomParse {
        let vw = viewport_width
            .filter(|&w| w > 0)
            .unwrap_or(DEFAULT_VIEWPORT_WIDTH);
        let vh = viewport_height
            .filter(|&h| h > 0)
            .unwrap_or(DEFAULT_VIEWPORT_HEIGHT);
        let resolved_base = DomHandle::resolve_base_url(base_url);
        let fonts = crate::resources::fonts::clone_wave_font_registry();
        let net_provider = Arc::new(crate::resources::net::KitesurfNetProvider::new());
        let pending_redraw = Arc::new(AtomicBool::new(false));
        let stream = crate::wave_doc::DocumentStream::open(
            &resolved_base,
            scripting,
            xml,
            vw,
            vh,
            emulated_color_scheme(),
            fonts,
            net_provider.clone(),
            pending_redraw.clone(),
            renderer_mode(),
        );
        let doc = stream.shared_doc();
        let node_handles = Rc::new(RefCell::new(NodeHandleMap::seeded(&doc.borrow())));
        DomParse {
            stream: Some(stream),
            doc,
            node_handles,
            layout_dirty: Rc::new(LayoutDirty::new()),
            layout_epoch: Rc::new(Cell::new(0)),
            resolved_base,
            scripting,
            net_provider,
            pending_redraw,
        }
    }

    /// The handle for the document as it is parsed. It stays valid after `finish`.
    pub fn handle(&self) -> DomHandle {
        DomHandle::from_shared(
            Rc::clone(&self.doc),
            Rc::clone(&self.node_handles),
            Rc::clone(&self.layout_dirty),
            Rc::clone(&self.layout_epoch),
            self.resolved_base.clone(),
            self.net_provider.clone(),
            self.pending_redraw.clone(),
            self.scripting,
        )
    }

    /// Apply the HTTP `Default-Style` response header to the parsed document.
    #[wasm_bindgen(js_name = "setDefaultStyle")]
    pub fn set_default_style(&mut self, value: &str) {
        let Some(stream) = self.stream.as_mut() else {
            panic!("[DomParse] setDefaultStyle called after finish");
        };
        stream.set_default_style(value);
    }

    /// Feed the next bytes of the source, which may end inside a character.
    pub fn feed(&mut self, bytes: &[u8]) {
        self.layout_dirty.set(true);
        let Some(stream) = self.stream.as_mut() else {
            panic!("[DomParse] feed called after finish");
        };
        stream.feed(bytes);
    }

    /// Resolve styles and lay out what the parse has built so far; true when anything changed.
    #[wasm_bindgen(js_name = "layoutPartial")]
    pub fn layout_partial(&mut self) -> bool {
        let Some(stream) = self.stream.as_mut() else {
            panic!("[DomParse] layoutPartial called after finish");
        };
        let changed = stream.layout_partial(0.0);
        self.layout_dirty.set(false);
        if changed {
            let epoch = self.layout_epoch.get().wrapping_add(1);
            self.layout_epoch.set(epoch);
        }
        changed
    }

    /// Finish the parse and return the document handle. The parse is consumed.
    pub fn finish(&mut self) -> DomHandle {
        let Some(stream) = self.stream.take() else {
            panic!("[DomParse] finish called twice");
        };
        let doc = stream.finish();
        let mut doc_ref = doc.borrow_mut();
        DomHandle::finish_parsed_doc(&mut doc_ref);
        self.node_handles.borrow_mut().seed_missing(&doc_ref);
        self.layout_dirty.set(true);
        drop(doc_ref);
        DomHandle::from_shared(
            doc,
            Rc::clone(&self.node_handles),
            Rc::clone(&self.layout_dirty),
            Rc::clone(&self.layout_epoch),
            self.resolved_base.clone(),
            self.net_provider.clone(),
            self.pending_redraw.clone(),
            self.scripting,
        )
    }
}

impl DomHandle {
    pub fn new(html: &str, base_url: &str) -> DomHandle {
        Self::build(html, base_url, false, 1280, 720)
    }

    pub fn scripted(html: &str, base_url: &str) -> DomHandle {
        Self::build(html, base_url, true, 1280, 720)
    }

    /// Marks every styled element for a subtree restyle, for a sheet that left the cascade.
    pub(crate) fn force_full_restyle(&self) -> u32 {
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return 0,
        };
        let nodes: Vec<NodeId> = doc
            .iter_nodes()
            .filter_map(|(id, links)| (links.kind == NodeKind::Element).then_some(id))
            .collect();
        let mut count = 0u32;
        for id in nodes {
            if doc.primary_styles(id).is_some() {
                doc.set_restyle_hint(
                    id,
                    ::style::invalidation::element::restyle_hints::RestyleHint::restyle_subtree(),
                );
                count = count.saturating_add(1);
            }
        }
        self.layout_dirty.set(true);
        count
    }
}

#[cfg(test)]
impl DomHandle {
    /// Parse `head + insert + tail` like [`DomHandle::new`]. Joining here, not in JS, avoids
    /// flattening a document-sized JS string that lives until the next major GC.
    pub fn new_spliced(head: &str, insert: &str, tail: &str, base_url: &str) -> DomHandle {
        Self::build_parts(
            &[head, insert, tail],
            base_url,
            false,
            DEFAULT_VIEWPORT_WIDTH,
            DEFAULT_VIEWPORT_HEIGHT,
        )
    }

    /// Parse a UTF-8 document like [`DomHandle::new_spliced`], with `insert` at byte `insert_at`.
    /// Bytes let PageScript free the source right away; a JS string lives until a major GC.
    /// Optional viewport dimensions let responsive image selection (`sizes`, `<source media>`)
    /// match the real viewport during HTML parse instead of the 1280x720 fallback.
    pub fn new_utf8(
        source: Vec<u8>,
        insert_at: usize,
        insert: &str,
        base_url: &str,
        viewport_width: Option<u32>,
        viewport_height: Option<u32>,
    ) -> DomHandle {
        Self::from_utf8(
            source,
            insert_at,
            insert,
            base_url,
            false,
            viewport_width,
            viewport_height,
        )
    }
}

#[wasm_bindgen]
impl DomHandle {
    #[inline]
    fn resolve_node_id(&self, external: u32) -> Option<NodeId> {
        self.node_handles.borrow().resolve(external)
    }

    #[inline]
    fn external_node_id(&self, internal: NodeId) -> u32 {
        self.node_handles.borrow_mut().external_for(internal)
    }

    #[inline]
    fn external_node_id_i32(&self, internal: NodeId) -> i32 {
        self.external_node_id(internal) as i32
    }

    /// Parse owned `html` into a page document, releasing the buffer before styles settle.
    #[wasm_bindgen(constructor, js_name = "new")]
    pub fn new_owned(html: String, base_url: &str) -> DomHandle {
        Self::parse_owned(html, base_url, false, 1280, 720)
    }

    /// Like `new`, for a document whose scripts run (see [`DomHandle::scripted`]).
    #[wasm_bindgen(js_name = "scripted")]
    pub fn scripted_owned(html: String, base_url: &str) -> DomHandle {
        Self::parse_owned(html, base_url, true, 1280, 720)
    }

    fn build(
        html: &str,
        base_url: &str,
        scripting: bool,
        viewport_w: u32,
        viewport_h: u32,
    ) -> DomHandle {
        Self::build_parts(&[html], base_url, scripting, viewport_w, viewport_h)
    }

    fn resolve_base_url(base_url: &str) -> String {
        match url::Url::parse(base_url) {
            Ok(url) if !url.cannot_be_a_base() => base_url.to_string(),
            Ok(url) => Self::hierarchical_url(url).to_string(),
            Err(_) => "https://kitesurf.local/".to_string(),
        }
    }

    /// `url`, or for one that cannot be a base (`data:`, `about:`) the stand-in that such a
    /// document resolves against, with the fragment of `url` because `:target` follows it.
    pub(crate) fn hierarchical_url(url: url::Url) -> url::Url {
        if !url.cannot_be_a_base() {
            return url;
        }
        let mut stand_in = url::Url::parse("https://kitesurf.local/").expect("static URL parses");
        stand_in.set_fragment(url.fragment());
        stand_in
    }

    /// A handle for the document `parse` builds from the handle's configuration, out of a
    /// source of `source_len` bytes.
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub(crate) fn build_with(
        source_len: usize,
        base_url: &str,
        scripting: bool,
        viewport_w: u32,
        viewport_h: u32,
        parse: impl FnOnce(&str, bool, u32, u32) -> Document,
    ) -> DomHandle {
        let _ks_span =
            tracing::info_span!("wasm.parse_document", html_bytes = source_len).entered();
        crate::style::cssom::init_style_prefs();
        let resolved_base = Self::resolve_base_url(base_url);
        let net_provider = Arc::new(crate::resources::net::KitesurfNetProvider::new());
        let pending_redraw = Arc::new(AtomicBool::new(false));
        let dom = parse(&resolved_base, scripting, viewport_w, viewport_h);
        let fonts = crate::resources::fonts::clone_wave_font_registry();
        let mut doc = crate::wave_doc::WaveDoc::from_document_with(
            dom,
            fonts,
            net_provider.clone(),
            pending_redraw.clone(),
            DIMS_ONLY_IMAGES.load(Ordering::Relaxed),
        );
        doc.set_viewport_with_scale(
            viewport_w.max(1) as f32,
            viewport_h.max(1) as f32,
            1.0,
            emulated_color_scheme(),
        );
        doc.scan_initial_resources();
        doc.handle_messages();
        Self::finish_build_doc(doc, resolved_base, net_provider, pending_redraw, scripting)
    }

    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn parse_parts(
        parts: &[&str],
        base_url: &str,
        scripting: bool,
        viewport_w: u32,
        viewport_h: u32,
    ) -> (
        crate::wave_doc::WaveDoc,
        String,
        Arc<crate::resources::net::KitesurfNetProvider>,
        Arc<AtomicBool>,
    ) {
        let html_bytes: usize = parts.iter().map(|s| s.len()).sum();
        let _ks_span = tracing::info_span!("wasm.parse_document", html_bytes).entered();
        crate::style::cssom::init_style_prefs();
        let resolved_base = Self::resolve_base_url(base_url);
        let net_provider = Arc::new(crate::resources::net::KitesurfNetProvider::new());
        let pending_redraw = Arc::new(AtomicBool::new(false));
        let fonts = crate::resources::fonts::clone_wave_font_registry();
        let doc = crate::wave_doc::WaveDoc::parse_html_parts(
            parts,
            &resolved_base,
            scripting,
            viewport_w,
            viewport_h,
            emulated_color_scheme(),
            fonts,
            net_provider.clone(),
            pending_redraw.clone(),
            DIMS_ONLY_IMAGES.load(Ordering::Relaxed),
        );
        (doc, resolved_base, net_provider, pending_redraw)
    }

    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn parse_owned(
        html: String,
        base_url: &str,
        scripting: bool,
        viewport_w: u32,
        viewport_h: u32,
    ) -> DomHandle {
        let html_bytes = html.len();
        let _ks_span = tracing::info_span!("wasm.parse_document", html_bytes).entered();
        crate::style::cssom::init_style_prefs();
        let resolved_base = Self::resolve_base_url(base_url);
        let net_provider = Arc::new(crate::resources::net::KitesurfNetProvider::new());
        let pending_redraw = Arc::new(AtomicBool::new(false));
        let fonts = crate::resources::fonts::clone_wave_font_registry();
        let doc = crate::wave_doc::WaveDoc::parse_html_owned(
            html,
            &resolved_base,
            scripting,
            viewport_w,
            viewport_h,
            emulated_color_scheme(),
            fonts,
            net_provider.clone(),
            pending_redraw.clone(),
            DIMS_ONLY_IMAGES.load(Ordering::Relaxed),
        );
        Self::finish_build_doc(doc, resolved_base, net_provider, pending_redraw, scripting)
    }

    /// Apply the UA stylesheet and terminal grid, then settle pools, once the parse is complete.
    fn finish_parsed_doc(doc: &mut crate::wave_doc::WaveDoc) {
        doc.dom.settle_parsed_pools();
        if let Some(sheet) = tty_ua_sheet() {
            doc.add_ua_stylesheet(&sheet);
        }
        if let Some((cw, ch)) = TTY_CELL.with(|c| c.get()) {
            doc.set_round_grid(cw, ch);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn from_shared(
        doc: Rc<RefCell<crate::wave_doc::WaveDoc>>,
        node_handles: Rc<RefCell<NodeHandleMap>>,
        layout_dirty: Rc<LayoutDirty>,
        layout_epoch: Rc<Cell<u32>>,
        base_url: String,
        net_provider: Arc<crate::resources::net::KitesurfNetProvider>,
        pending_redraw: Arc<AtomicBool>,
        scripting: bool,
    ) -> DomHandle {
        DomHandle {
            doc,
            node_handles,
            ax_discarded_aria_hidden: RefCell::default(),
            pending_declarative_roots: RefCell::default(),
            base_url,
            scripting,
            layout_dirty,
            animating: Cell::new(false),
            last_resolve_now: Cell::new(f64::NEG_INFINITY),
            layout_epoch,
            seen_geometry: RefCell::default(),
            pinned_candidates_epoch: Cell::new(0),
            pinned_rects_cache: RefCell::new(None),
            pinned_candidates_cache: RefCell::new(None),
            resolve_counts: Cell::new([0, 0]),
            #[cfg(test)]
            style_passes: std::cell::Cell::new(0),
            transition_states: RefCell::new(TransitionStates::default()),
            transition_events: RefCell::new(Vec::new()),
            animation_states: RefCell::new(AnimationStates::default()),
            animation_events: RefCell::new(Vec::new()),
            animation_events_requested: Cell::new(false),
            waapi: RefCell::new(style::waapi::Waapi::default()),
            sticky_nodes: RefCell::new(Vec::new()),
            sticky_collected: Cell::new(false),
            sticky_scroll_dirty: Cell::new(false),
            page_scroll: Cell::new(Default::default()),
            sticky_insets: RefCell::new(HashMap::new()),
            template_contents: RefCell::new(HashMap::new()),
            layout_mode: Cell::new(LayoutMode::Full),
            net_provider,
            pending_redraw,
            cascade_panicked: Cell::new(false),
            canvas2d: RefCell::new(paint::canvas2d::CanvasRegistry::default()),
            rbi_glyph_cache: RefCell::new(HashMap::new()),
            rbi_glyph_seen: RefCell::new(Default::default()),
            rbi_font_tables: RefCell::new(Default::default()),
            rbi_font_bytes: RefCell::new(HashMap::new()),
            rbi_image_cache: RefCell::new(HashMap::new()),
            rbi_image_recency: RefCell::new(RbiImageRecency::default()),
            staged_scene: RefCell::new(Vec::new()),
            damage_fanout: RefCell::new(DamageFanout::default()),
        }
    }

    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn finish_build_doc(
        mut doc: crate::wave_doc::WaveDoc,
        resolved_base: String,
        net_provider: Arc<crate::resources::net::KitesurfNetProvider>,
        pending_redraw: Arc<AtomicBool>,
        scripting: bool,
    ) -> DomHandle {
        Self::finish_parsed_doc(&mut doc);
        let node_handles = NodeHandleMap::seeded(&doc);
        Self::from_shared(
            Rc::new(RefCell::new(doc)),
            Rc::new(RefCell::new(node_handles)),
            Rc::new(LayoutDirty::new()),
            Rc::new(Cell::new(0)),
            resolved_base,
            net_provider,
            pending_redraw,
            scripting,
        )
    }

    fn build_parts(
        parts: &[&str],
        base_url: &str,
        scripting: bool,
        viewport_w: u32,
        viewport_h: u32,
    ) -> DomHandle {
        let (doc, resolved_base, net_provider, pending_redraw) =
            Self::parse_parts(parts, base_url, scripting, viewport_w, viewport_h);
        Self::finish_build_doc(doc, resolved_base, net_provider, pending_redraw, scripting)
    }

    #[cfg(test)]
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn from_utf8(
        source: Vec<u8>,
        insert_at: usize,
        insert: &str,
        base_url: &str,
        scripting: bool,
        viewport_width: Option<u32>,
        viewport_height: Option<u32>,
    ) -> DomHandle {
        let vw = viewport_width
            .filter(|&w| w > 0)
            .unwrap_or(DEFAULT_VIEWPORT_WIDTH);
        let vh = viewport_height
            .filter(|&h| h > 0)
            .unwrap_or(DEFAULT_VIEWPORT_HEIGHT);
        let text = String::from_utf8(source)
            .unwrap_or_else(|error| simd_from_utf8_lossy(error.as_bytes()).into_owned());
        if insert.is_empty() || insert_at > text.len() || !text.is_char_boundary(insert_at) {
            return Self::parse_owned(text, base_url, scripting, vw, vh);
        }
        let (head, tail) = text.split_at(insert_at);
        let (doc, resolved_base, net_provider, pending_redraw) =
            Self::parse_parts(&[head, insert, tail], base_url, scripting, vw, vh);
        Self::finish_build_doc(doc, resolved_base, net_provider, pending_redraw, scripting)
    }

    #[wasm_bindgen(js_name = "nodeCount")]
    pub fn node_count(&self) -> usize {
        match self.doc.try_borrow() {
            Ok(d) => d.node_count(),
            Err(_) => 0,
        }
    }

    #[wasm_bindgen(js_name = "isPoisoned")]
    pub fn is_poisoned(&self) -> bool {
        self.doc.try_borrow().is_err()
    }

    #[wasm_bindgen(js_name = "panicProbe")]
    pub fn panic_probe(&self, kind: &str) -> i32 {
        match kind {
            "borrow-mut-then-panic" => {
                let _guard = self.doc.borrow_mut();
                panic!("[panic-probe] deliberate panic with borrow_mut guard live");
            }
            "noop" => 0,
            _ => -1,
        }
    }

    #[wasm_bindgen(js_name = "hasPendingCriticalResources")]
    pub fn has_pending_critical_resources(&self) -> bool {
        match self.doc.try_borrow() {
            Ok(d) => d.has_pending_critical_resources(),
            Err(_) => false,
        }
    }

    #[wasm_bindgen(js_name = "mayPaintNow")]
    pub fn may_paint_now(&self) -> bool {
        match self.doc.try_borrow() {
            Ok(d) => d.may_paint_now(),
            Err(_) => false,
        }
    }

    #[wasm_bindgen(js_name = "isScriptBlockedByPendingStylesheet")]
    pub fn is_script_blocked_by_pending_stylesheet(&self, node_id: u32) -> bool {
        let Some(node) = self.resolve_node_id(node_id) else {
            return false;
        };
        match self.doc.try_borrow() {
            Ok(d) => d.is_script_blocked_by_pending_stylesheet(node),
            Err(_) => false,
        }
    }

    #[wasm_bindgen(js_name = "documentNodeId")]
    pub fn document_node_id(&self) -> u32 {
        0
    }

    #[wasm_bindgen(js_name = "prepareForPaint")]
    pub fn prepare_for_paint(&self, width: u32, height: u32) -> u32 {
        let _ks_span = tracing::info_span!("wasm.prepare_for_paint", width, height).entered();

        let Ok(mut doc) = self.doc.try_borrow_mut() else {
            return 0;
        };
        let mut changed = false;
        let current = doc.viewport();
        if current.width != width as f32
            || current.height != height as f32
            || current.hidpi_scale != 1.0
        {
            doc.set_viewport_with_scale(width as f32, height as f32, 1.0, emulated_color_scheme());
            changed = true;
        }
        if self.layout_mode.get() != LayoutMode::Full {
            self.layout_mode.set(LayoutMode::Full);
            changed = true;
        }
        let cleared = if self.cascade_panicked.replace(false) {
            clear_unstyled_cascade(&mut doc)
        } else {
            0
        };
        drop(doc);
        if changed || cleared > 0 {
            self.layout_dirty.set(true);
        }
        cleared
    }

    fn flush_slot_assignments(&self) {
        if let Ok(mut doc) = self.doc.try_borrow_mut() {
            doc.dom.flush_slot_assignments();
            doc.dom.refresh_form_validity();
        }
    }

    fn resolve_until_images_settle(&self) {
        self.resolve_until_images_settle_with(Flush::All);
    }

    /// Like `resolve_until_images_settle`, but leaves inline SVG pictures for the clip to refresh.
    fn resolve_until_images_settle_boxes(&self) {
        self.resolve_until_images_settle_with(Flush::Boxes);
    }

    fn resolve_until_images_settle_with(&self, flush: Flush) {
        const MAX_RESOURCE_SETTLE_PASSES: usize = 3;
        for _ in 0..MAX_RESOURCE_SETTLE_PASSES {
            self.flush_resolve(flush);
            let sync_image_urls = self.net_provider.take_sync_image_urls();
            let mut layout_image_applied = false;
            if let Ok(mut d) = self.doc.try_borrow_mut() {
                // Replaced images (ImageType::Image) change a box's intrinsic size; background and
                // mask layers do not. Check waiters before draining, which consumes them.
                layout_image_applied = sync_image_urls
                    .iter()
                    .any(|url| !d.pending_image_nodes(url).is_empty());
                // Drain synchronous data: URI responses queued during resolve or before a clean
                // ensure_layout that returned without draining them.
                self.drain_document_messages(&mut *d);
            }
            if !layout_image_applied && !self.net_provider.take_sync_layout_resource_delivered() {
                break;
            }
            self.layout_dirty.set(true);
        }
    }

    /// Clear the redraw flag and drain queued resource deliveries as one atomic step.
    pub(crate) fn drain_document_messages(&self, doc: &mut crate::wave_doc::WaveDoc) {
        self.pending_redraw.store(false, Ordering::Relaxed);
        doc.handle_messages();
    }

    /// Ensure layout for geometry/paint reads without ticking animation-only work when clean.
    pub(crate) fn ensure_layout_for_read(&self) {
        if self.layout_dirty.get() {
            self.ensure_layout();
        }
    }

    /// Lay out the descendants of the offscreen `content-visibility: auto` boxes that hold
    /// `internal`, so a geometry read inside a skipped box matches the browser.
    pub(crate) fn materialize_skipped_ancestors(&self, internal: Option<NodeId>) {
        let Some(node) = internal else {
            return;
        };
        self.ensure_layout();
        let Ok(mut doc) = self.doc.try_borrow_mut() else {
            return;
        };
        let crate::wave_doc::WaveDoc {
            dom, layout, text, ..
        } = &mut *doc;
        layout.ensure_skipped_descendant_laid_out(dom, text, node);
        // A script can read all of a long page between two frames.
        layout.evict_far_text();
        layout.ensure_block_materialized(dom, text, node);
    }

    /// Lay out freed blocks whose box meets the visible band, so paint and hit tests see them.
    pub(crate) fn materialize_visible_blocks(&self) {
        if self.layout_mode.get() == LayoutMode::Off {
            return;
        }
        self.ensure_layout();
        let Ok(mut doc) = self.doc.try_borrow_mut() else {
            return;
        };
        let crate::wave_doc::WaveDoc {
            dom, layout, text, ..
        } = &mut *doc;
        layout.ensure_visible_inline_shaped(dom, text);
    }

    fn ensure_layout(&self) {
        self.flush_resolve(Flush::All);
    }

    /// For readers of boxes only. The inline SVGs that changed get their pictures with the next
    /// paint or read of what is in them.
    fn ensure_boxes(&self) {
        self.flush_resolve(Flush::Boxes);
    }

    /// For readers of computed values only: restyles without layout, which waits for the next
    /// geometry read or paint.
    fn ensure_style(&self) {
        self.flush_resolve(Flush::Style);
    }

    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn flush_resolve(&self, flush: Flush) {
        if self.layout_mode.get() == LayoutMode::Off {
            return;
        }
        let requested_style_only = flush == Flush::Style;
        let dirty = match flush {
            Flush::Boxes => self.layout_dirty.boxes(),
            Flush::Style | Flush::All => self.layout_dirty.get(),
        };
        if !dirty && !self.animating.get() {
            return;
        }
        let styles_fresh = requested_style_only && dirty && !self.layout_dirty.style.get();
        if styles_fresh && !self.animating.get() {
            return;
        }
        let now = now_for_animations();
        // Within one clock sample, a clean or already restyled document has nothing new to show.
        if (!dirty || styles_fresh) && now <= self.last_resolve_now.get() {
            return;
        }
        // An animation-only refresh keeps the full resolve it always ran.
        let style_only = requested_style_only && dirty;
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return,
        };
        if !style_only {
            self.count_resolve(!dirty);
        }
        #[cfg(test)]
        let _cascade_guard = STYLE_CASCADE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let waapi_running = {
                let mut waapi = self.waapi.borrow_mut();
                !waapi.is_empty() && waapi.sample(&mut doc.dom, now * 1000.0)
            };
            self.pending_redraw.store(false, Ordering::Relaxed);
            if doc.dom.has_size_container() {
                let _ = sync_container_sizes(&mut doc);
            }
            let svg_update = match flush {
                _ if doc.dom.has_size_container() => SvgUpdate::Draw,
                Flush::Style if style_only => SvgUpdate::None,
                Flush::Boxes => SvgUpdate::Size,
                Flush::Style | Flush::All => SvgUpdate::Draw,
            };
            let mut style_done = doc.flush_style(now, svg_update);
            // Apply data: deliveries queued by style and font demand before layout, so the
            // first layout sees their bytes and a settle pass does not relayout after paint.
            for _ in 0..3 {
                if !self.net_provider.has_pending_sync_image()
                    && !self.net_provider.has_pending_sync_layout_resource()
                {
                    break;
                }
                let epoch = doc.dom.style_text_epoch();
                let font_pending = doc.pending_font_invalidation;
                let replaced = doc.replaced_layout_dirty;
                self.drain_document_messages(&mut doc);
                let _ = self.net_provider.take_sync_image_urls();
                let _ = self.net_provider.take_sync_layout_resource_delivered();
                let restyle = doc.dom.style_text_epoch() != epoch
                    || (!font_pending && doc.pending_font_invalidation)
                    || (!replaced && doc.replaced_layout_dirty);
                if !restyle {
                    break;
                }
                style_done = doc.flush_style(now, svg_update);
            }
            let has_container = doc.dom.has_size_container();
            let laid_out = !style_only || !style_done || has_container;
            if laid_out {
                if style_only {
                    self.count_resolve(false);
                }
                if svg_update == SvgUpdate::None {
                    let _ = doc.resolve_style_only(now);
                }
                self.pending_redraw.store(false, Ordering::Relaxed);
                doc.layout_only();
                if has_container {
                    let main_damage = doc.last_resolve_damage;
                    let main_layout = doc.last_resolve_layout_changed;
                    let main_construct = doc.last_resolve_had_construct_damage;
                    let (settle_damage, settle_layout, settle_construct) =
                        settle_container_queries(&mut doc, now);
                    doc.last_resolve_damage = main_damage.union(settle_damage);
                    doc.last_resolve_layout_changed = main_layout || settle_layout;
                    doc.last_resolve_had_construct_damage = main_construct || settle_construct;
                }
            } else if doc.last_resolve_had_construct_damage || doc.last_resolve_layout_changed {
                doc.dom.keep_damage();
            }
            // Inside the same borrow: stylo retires a finished transition
            // during resolve, so the diff has to run before anything else.
            let animating = doc.dom.has_active_animations() || waapi_running;
            // Mint the external handle while the target's live generation is
            // still available, so removed slots keep their event handles.
            let mut states = self.transition_states.borrow_mut();
            let mut events = self.transition_events.borrow_mut();
            let mut node_handles = self.node_handles.borrow_mut();
            style::transitions::collect_events(&doc.dom, now, &mut states, &mut events, |opaque| {
                node_handles.external_for_live_opaque(&doc, opaque)
            });
            struct ResolveOutcome {
                animating: bool,
                laid_out: bool,
                damage: Damage,
                layout_changed: bool,
                had_construct_damage: bool,
                bg_attachment_changed: bool,
                may_reach_further: bool,
                has_outdated_svgs: bool,
            }
            let (damage, layout_changed, had_construct_damage, bg_attachment_changed) = if laid_out
            {
                (
                    doc.last_resolve_damage,
                    doc.last_resolve_layout_changed,
                    doc.last_resolve_had_construct_damage,
                    doc.dom.take_background_attachment_changed(),
                )
            } else {
                (Damage::NONE, false, false, false)
            };
            let mut animation_states = self.animation_states.borrow_mut();
            if self.animation_events_requested.get() {
                let mut animation_events = self.animation_events.borrow_mut();
                collect_animation_events(
                    &doc.dom,
                    now,
                    &mut animation_states,
                    true,
                    doc.last_resolve_had_construct_damage,
                    &mut animation_events,
                    |opaque| node_handles.external_for_live_opaque(&doc, opaque),
                );
            } else {
                let mut discard = Vec::new();
                collect_animation_events(
                    &doc.dom,
                    now,
                    &mut animation_states,
                    false,
                    false,
                    &mut discard,
                    |opaque| node_handles.external_for_live_opaque(&doc, opaque),
                );
            }
            ResolveOutcome {
                animating,
                laid_out,
                damage,
                layout_changed,
                had_construct_damage,
                bg_attachment_changed,
                may_reach_further: doc.may_reach_further(),
                has_outdated_svgs: svg_update == SvgUpdate::Size && doc.has_outdated_svgs(),
            }
        }));
        drop(doc);
        match result {
            // A style-only flush keeps layout dirty for the next geometry read or paint.
            Ok(outcome) if !outcome.laid_out => {
                #[cfg(test)]
                self.style_passes.set(self.style_passes.get() + 1);
                self.layout_dirty.style.set(false);
                self.animating.set(outcome.animating);
                self.last_resolve_now.set(now);
            }
            // A full resolve clears both flags and advances the epoch only when geometry,
            // overflow, or box construction could have changed.
            Ok(outcome) => {
                self.layout_dirty.set(false);
                self.layout_dirty.pictures.set(outcome.has_outdated_svgs);
                self.animating.set(outcome.animating);
                self.last_resolve_now.set(now);
                let has_non_repaint = outcome.damage.contains(Damage::LAYOUT)
                    || outcome.damage.contains(Damage::CONSTRUCT_BOX)
                    || outcome.damage.contains(Damage::SLOTS)
                    || outcome.damage.contains(Damage::COUNTERS);
                let initial_resolve = self.layout_epoch.get() == 0;
                if initial_resolve || outcome.had_construct_damage || outcome.bg_attachment_changed
                {
                    self.pinned_candidates_epoch
                        .set(self.pinned_candidates_epoch.get().wrapping_add(1));
                }
                if initial_resolve || outcome.layout_changed || has_non_repaint {
                    self.layout_epoch
                        .set(self.layout_epoch.get().wrapping_add(1));
                } else if outcome.may_reach_further || outcome.bg_attachment_changed {
                    // Paint-only resolves keep layout_epoch warm so scroll excess survives
                    // spinners; refresh pinned ink rects for outline/box-shadow/filter edits.
                    if let Ok(mut cache) = self.pinned_rects_cache.try_borrow_mut() {
                        *cache = None;
                        drop(cache);
                    }
                }
                let sticky_mode = if !self.sticky_collected.get() || outcome.had_construct_damage {
                    crate::layout::scroll::StickyResolve::RescanAndApply
                } else if outcome.layout_changed
                    || has_non_repaint
                    || self.sticky_scroll_dirty.get()
                {
                    crate::layout::scroll::StickyResolve::ApplyOnly
                } else {
                    crate::layout::scroll::StickyResolve::Skip
                };
                self.apply_sticky_after_resolve(sticky_mode);
            }
            Err(_) => {
                self.cascade_panicked.set(true);
                if let Ok(mut d) = self.doc.try_borrow_mut() {
                    d.recover_from_layout_panic();
                }
            }
        }
    }

    /// Count one resolve in the mutation-driven or animation-only slot.
    fn count_resolve(&self, animation_only: bool) {
        let mut counts = self.resolve_counts.get();
        let slot = usize::from(animation_only);
        counts[slot] = counts[slot].saturating_add(1);
        self.resolve_counts.set(counts);
    }

    /// Restyles without layout when styles are dirty, starting any pending `@font-face` fetches.
    #[wasm_bindgen(js_name = "flushStyles")]
    pub fn flush_styles(&self) {
        if self.layout_mode.get() == LayoutMode::Off || !self.layout_dirty.style.get() {
            return;
        }
        self.ensure_style();
    }

    /// `document.fonts.load(font, text)`: fetch the pending faces matching the requested families,
    /// style, weight, and text, without turning on a sticky load-all mode.
    #[wasm_bindgen(js_name = "loadFontFaces")]
    pub fn load_font_faces(&self, families: Vec<String>, italic: bool, weight: u16, text: &str) {
        if let Ok(mut doc) = self.doc.try_borrow_mut() {
            doc.demand_font_faces(&families, italic, weight, text);
        }
    }

    /// `[mutationResolves, animationResolves]` since the document was built.
    #[wasm_bindgen(js_name = "resolveCounts")]
    pub fn resolve_counts(&self) -> Vec<u32> {
        self.resolve_counts.get().to_vec()
    }

    #[wasm_bindgen(js_name = "resolveLayout")]
    pub fn resolve_layout(&self) {
        self.ensure_layout();
    }

    #[wasm_bindgen(js_name = "isAnimating")]
    pub fn is_animating(&self) -> bool {
        self.animating.get()
    }

    /// Never resolves itself. With layoutClean, a poll whose epoch is
    /// unchanged knows no box moved, so it can skip its geometry reads.
    #[wasm_bindgen(js_name = "layoutEpoch")]
    pub fn layout_epoch(&self) -> u32 {
        self.layout_epoch.get()
    }

    /// Another number after any layout, scroll or clip that can move a rect or what of it shows.
    /// Like `layoutEpoch` it never resolves, so a caller can skip its reads while it stays.
    #[wasm_bindgen(js_name = "geometryEpoch")]
    pub fn geometry_epoch(&self) -> u32 {
        let mut seen = self.seen_geometry.borrow_mut();
        let Ok(doc) = self.doc.try_borrow() else {
            seen.epoch = seen.epoch.wrapping_add(1);
            return seen.epoch;
        };
        let (layout, moves) = (self.layout_epoch.get(), doc.moves_without_layout);
        let scroll = doc.layout.scroll();
        if (seen.layout, seen.moves) != (layout, moves) || seen.scroll != *scroll {
            *seen = SeenGeometry {
                epoch: seen.epoch.wrapping_add(1),
                layout,
                moves,
                scroll: scroll.clone(),
            };
        }
        seen.epoch
    }

    /// Deliberately does NOT resolve: IntersectionObserver samples the last committed layout.
    #[wasm_bindgen(js_name = "layoutClean")]
    pub fn layout_clean(&self) -> bool {
        self.layout_mode.get() == LayoutMode::Full && !self.layout_dirty.get()
    }

    #[cfg(test)]
    pub(crate) fn doc_for_test(&self) -> &RefCell<crate::wave_doc::WaveDoc> {
        &self.doc
    }
}

/// Update recorded query-container sizes from the laid-out fragments.
fn sync_container_sizes(doc: &mut crate::wave_doc::WaveDoc) -> Vec<NodeId> {
    let nodes = doc.dom.size_container_nodes();
    let mut entries = Vec::with_capacity(nodes.len());
    {
        let tree = doc.layout.fragments();
        for node in nodes {
            let Some(&frag_id) = tree.fragments_for_node(node).first() else {
                continue;
            };
            let Some(fragment) = tree.get(frag_id) else {
                continue;
            };
            let rect = fragment.content_rect(tree);
            entries.push((node, rect.width.max(0.0), rect.height.max(0.0)));
        }
    }
    doc.dom.set_container_sizes(&entries)
}

/// Sizes that size containers had in the passes of one settle loop.
#[derive(Default)]
struct ContainerSizeHistory(rustc_hash::FxHashMap<NodeId, Vec<(f32, f32)>>);

impl ContainerSizeHistory {
    /// Record the sizes of `changed`. A size seen in an earlier pass means that the query changes
    /// its own container, so the container gets the largest of its sizes and this returns true.
    fn record(&mut self, doc: &mut crate::wave_doc::WaveDoc, changed: &[NodeId]) -> bool {
        let mut largest = rustc_hash::FxHashMap::default();
        for &node in changed {
            let Some(size) = doc.dom.container_size(node) else {
                continue;
            };
            let seen = self.0.entry(node).or_default();
            if seen.contains(&size) {
                let best = seen
                    .iter()
                    .copied()
                    .fold(size, |a, b| if b > a { b } else { a });
                largest.insert(node, best);
            } else {
                seen.push(size);
            }
        }
        if largest.is_empty() {
            return false;
        }
        let sizes: Vec<(NodeId, f32, f32)> = doc
            .dom
            .size_container_nodes()
            .into_iter()
            .filter_map(|node| {
                let size = largest.get(&node).copied();
                let (width, height) = size.or_else(|| doc.dom.container_size(node))?;
                Some((node, width, height))
            })
            .collect();
        let _ = doc.dom.set_container_sizes(&sizes);
        true
    }
}

/// Restyle and lay out until every query container matches the size it was styled against.
fn settle_container_queries(doc: &mut crate::wave_doc::WaveDoc, now: f64) -> (Damage, bool, bool) {
    const MAX_SETTLE_PASSES: usize = 8;
    let mut damage = Damage::NONE;
    let mut layout_changed = false;
    let mut construct_changed = false;
    let mut history = ContainerSizeHistory::default();
    for _ in 0..MAX_SETTLE_PASSES {
        let changed = sync_container_sizes(doc);
        if changed.is_empty() {
            break;
        }
        let repeats = history.record(doc, &changed);
        if !doc.dom.restyle_for_container_sizes(&changed) {
            break;
        }
        let _ = doc.resolve_style_only(now);
        damage = damage.union(doc.last_resolve_damage);
        layout_changed |= doc.last_resolve_layout_changed;
        construct_changed |= doc.last_resolve_had_construct_damage;
        doc.layout_only();
        if repeats {
            break;
        }
    }
    (damage, layout_changed, construct_changed)
}

fn clear_unstyled_cascade(doc: &mut crate::wave_doc::WaveDoc) -> u32 {
    let nodes: Vec<NodeId> = doc
        .iter_nodes()
        .filter_map(|(id, links)| (links.kind == NodeKind::Element).then_some(id))
        .collect();
    let mut count = 0u32;
    for id in nodes {
        let unstyled = doc
            .stylo_data(id)
            .is_some_and(|data| data.borrow().styles.primary.is_none());
        if !unstyled {
            continue;
        }
        if let Some(data) = doc.stylo_data(id) {
            *data.borrow_mut() = Default::default();
        }
        doc.mark_node_dirty(id, true, true);
        count = count.saturating_add(1);
    }
    count
}
