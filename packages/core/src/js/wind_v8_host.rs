// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Wasm32 V8 host bridge for Wind: host callbacks, value conversion, CDP evaluation, module
//! loading, and the DOM fast-path binding.

#[path = "wind_v8_host/prng.rs"]
mod prng;
#[path = "wind_v8_host/handles.rs"]
mod handles;
#[path = "wind_v8_host/roots.rs"]
mod roots;
#[path = "wind_v8_host/ffi_guard.rs"]
mod ffi_guard;
#[path = "wind_v8_host/gray.rs"]
mod gray;
#[path = "wind_v8_host/realm.rs"]
mod realm;
#[path = "wind_v8_host/convert.rs"]
mod convert;
#[path = "wind_v8_host/classes.rs"]
mod classes;
#[path = "wind_v8_host/glue.rs"]
mod glue;
#[path = "wind_v8_host/proxy_traps.rs"]
mod proxy_traps;
#[path = "wind_v8_host/backend.rs"]
mod backend;
#[path = "wind_v8_host/dom.rs"]
mod dom;
#[path = "wind_v8_host/locale.rs"]
mod locale;
#[path = "wind_v8_host/modules.rs"]
mod modules;
#[path = "wind_v8_host/error.rs"]
mod error;
#[path = "wind_v8_host/cc.rs"]
mod cc;
#[path = "wind_v8_host/runtime.rs"]
mod runtime;
#[path = "wind_v8_host/store.rs"]
mod store;
#[path = "wind_v8_host/construct_result.rs"]
mod construct_result;
#[path = "wind_v8_host/buffers.rs"]
mod buffers;
#[path = "wind_v8_host/buffer_calls.rs"]
mod buffer_calls;

pub(crate) use dom::{
    bind as fastpath_bind, evict_node_verdict as fastpath_evict_node,
    mark_special as fastpath_mark_special,
};
pub(crate) use dom::stats_json as fastpath_stats;
pub(crate) use ffi_guard::{catch_ffi_result, catch_ffi_value};
pub(crate) use glue::seal_boot;
pub(crate) use handles::snapshot_v8_intrinsics;
pub(crate) use locale::capture_intl;
pub(crate) use modules::spawn_import as import_module;
pub(crate) use realm::prepare_realm;
pub(crate) use runtime::{
    BridgeStats, bridge_ever_minted, bridge_stats, code_stats, cycle_collect, cycle_stats,
    error_to_js, eval_page, eval_sync, force_collect, is_bridged, release_frame_realm,
    run_page_jobs, set_code_store, set_promise_rejection_hook, spawn_call_cdp, spawn_eval_cdp,
};

#[wasm_bindgen::prelude::wasm_bindgen]
extern "C" {
    #[wasm_bindgen(thread_local_v2, js_name = globalThis)]
    static GLOBAL_THIS: wasm_bindgen::JsValue;
}

/// Returns the page isolate's globalThis. `js_sys::global()` picks `self`, which PageScript sets
/// to the window proxy, so its own properties would shadow the page's globals.
pub(crate) fn global_this() -> wasm_bindgen::JsValue {
    GLOBAL_THIS.with(Clone::clone)
}

/// Returns a fresh 64-bit hash seed directly from platform CSPRNG (`getrandom`).
#[allow(dead_code)]
pub(crate) fn page_hash_seed() -> Result<u64, getrandom::Error> {
    prng::page_hash_seed()
}

pub(crate) use prng::hash_seed_source;
