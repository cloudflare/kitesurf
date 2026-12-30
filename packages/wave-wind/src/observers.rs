// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `MutationObserver`, `ResizeObserver`, `IntersectionObserver`, `PerformanceObserver` and
//! `ReportingObserver`, plus the notification hooks called by `dom_bindings` and the event loop.

mod common;
mod install;
mod layout;
mod mutation;

pub use install::install;
pub use layout::flush_layout_observers;
pub use mutation::{
    flush_mutation_observers, notify_attribute, notify_character_data, notify_child_list,
};
