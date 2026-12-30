// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Rust DOM prototype bindings installed directly on Wind.
//! Every getter/setter/method is a bare `NativeFnPtr` that unwraps the 32-byte `DomNode`
//! reflector header and talks straight to `WavePage` through the typed `traits.rs` traits.

mod anchor;
mod anchor_url;
mod animations;
mod aria;
mod canvas_media;
pub(crate) use canvas_media::canvas2d;
mod character_data;
mod collections;
pub(crate) use collections::bump_dom_epoch;
mod document;
mod document_fragments;
mod document_impl;
mod document_nodes;
mod dom_rect;
mod editing;
mod element;
mod element_attrs;
mod element_ops;
mod event_target;
mod form_elements;
mod forms;
mod helpers;
mod html_element;
mod html_elements;
mod iframe;
mod install;
mod install_document;
mod install_element;
mod install_forms;
mod install_html_elements;
mod install_node;
mod macros;
mod mutation;
mod named_props;
mod node;
mod select;
mod xpath;
#[cfg(test)]
mod tests;
pub(crate) use animations::reset_animations;
pub(crate) use document_fragments::mark_subtree_scripts_started;
pub(crate) use mutation::dom_insert_before;
pub(crate) use node::pre_insert_validity;

pub use event_target::dispatch_event_on;
pub use install::install;
pub use named_props::sync_named_properties;
