// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Window and Web Platform APIs installed directly on Wind's global object.
//! Native Rust functions back events, timers, URL, storage, media queries, network,
//! ranges, observers, and the browser singletons (navigator/performance/crypto/console).

mod helpers;
mod event_init;
mod event_core;
mod event_types;
mod event_overrides;
mod node_overrides;
mod event_dispatch;
mod timers;
mod url;
mod url_pattern;
mod url_search_params;
mod observable;
mod location_history;
mod storage;
mod match_media;
mod range;
mod range_ops;
mod range_clone;
mod range_mutate;
mod range_overrides;
mod selection;
mod model_context;
mod tree_walker;
mod node_iterator;
mod dom_parser;
mod dom_exception;
mod messaging;
mod platform;
pub(crate) mod encoding;
mod headers;
mod fetch;
mod xhr;
mod worker;
mod form_data;
mod blob;
mod streams;
mod navigator_screen;
mod audio;
mod text_tracks;
mod indexed_db;
mod viewport_navigation;
mod browser_caps;
mod webrtc_fonts;
mod subtle_ws;
pub(crate) mod wasm_bridge;
mod window;
mod install;

pub use event_init::create_event_obj;
pub use install::install;
pub use range::create_range;
pub use selection::get_selection;
pub(crate) use location_history::{seed_history, traverse_history};
pub(crate) use platform::{html_element_ctor, maybe_upgrade_custom_element};
pub(crate) use timers::LoadPageAnimGuard;
pub use timers::{MAX_TIMER_ADVANCE_MS, drain_timers_and_microtasks, tick_animations};
pub use tree_walker::create_tree_walker;
pub(crate) use worker::{WorkerEventDelivery, worker_deliver_event};
pub(crate) use xhr::{XhrReply, xhr_deliver_async};
