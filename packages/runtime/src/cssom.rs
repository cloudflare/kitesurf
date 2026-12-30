// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSSOM bindings: `CSSStyleDeclaration`, `DOMTokenList`, `CSSStyleSheet`, `window.CSS` and
//! `window.getComputedStyle`, plus the dynamic host-object property traps used by
//! `WaveWindHost` for style, dataset, token lists, stylesheets and storage.

mod computed;
mod extensions;
mod font_feature_values;
mod helpers;
mod host_traps;
mod inline_style;
mod install;
mod rule_methods;
pub(crate) mod rule_text;
mod rules;
mod style_decl;
mod style_sheet;
mod stylesheet;
mod token_list;
mod typed_om;

pub use host_traps::{
    create_computed_style_decl, create_rel_list, create_style_sheet, get_or_create_class_list,
    get_or_create_dataset, get_or_create_style_decl, host_define_own_prop, host_delete_prop,
    host_get_elem, host_get_own_prop_desc, host_get_prop, host_get_prop_dynamic, host_get_proto,
    host_has_prop, host_is_extensible, host_own_keys, host_set_elem, host_set_prop, host_set_proto,
};
pub use install::install;
