// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Tests for the dom stage; they use crate internals.

mod accessibility;
mod attribute_list;
mod cdp_depth;
mod descendants;
mod element_names;
mod document_base_url;
mod inner_text;
mod font_arrival_reshape;
mod font_face_unicode_range;
mod id_map;
mod import_conditions;
mod lang_selector;
mod node_handle;
mod node_identity;
mod noscript;
mod outer_html;
mod pending_images;
mod reclaim;
mod scan;
mod selector_queries;
mod shadow_dom;
mod startup_scan;
mod target_and_mixed_case;
mod template_resources;
mod text_selection;
mod tree_mutations;
mod xml;
mod xml_document;
