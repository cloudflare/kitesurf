// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSSOM installation entry point.

use wind::HostHooks;
use wind::value::Value;
use wind::vm::Vm;

use crate::state::{install_data, with_state_mut};
use crate::wind_interface;

use super::computed::{js_css_escape, js_css_supports, js_get_computed_style};
use super::extensions::install_cssom_extensions;
use super::typed_om::install_typed_om;
use super::helpers::alloc_ordinary;
use super::style_decl::install_style_decl_proto;
use super::style_sheet::install_style_sheet_proto;
use super::token_list::install_token_list_proto;

wind_interface! {
    fn install_window_css_methods(vm, host, proto) {
        method "getComputedStyle" => js_get_computed_style;
    }
}

wind_interface! {
    fn install_css_object_methods(vm, host, proto) {
        method "escape" => js_css_escape;
        method "supports" => js_css_supports;
    }
}

pub fn install(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let object_proto = vm.intrinsics.object_proto;
    let style_decl_proto = alloc_ordinary(vm, object_proto);
    let token_list_proto = alloc_ordinary(vm, object_proto);
    let style_sheet_base_proto = alloc_ordinary(vm, object_proto);
    let style_sheet_proto = alloc_ordinary(vm, Some(style_sheet_base_proto));

    with_state_mut(|s| {
        s.protos.css_style_declaration = Some(style_decl_proto);
        s.protos.dom_token_list = Some(token_list_proto);
        s.protos.css_style_sheet = Some(style_sheet_proto);
    });

    install_style_decl_proto(vm, host, style_decl_proto);
    install_token_list_proto(vm, host, token_list_proto);
    install_style_sheet_proto(vm, host, style_sheet_proto);

    // window.getComputedStyle and window.CSS
    let global = vm.global_object.expect("global object");
    install_window_css_methods(vm, host, global);
    let css_obj = alloc_ordinary(vm, object_proto);
    install_css_object_methods(vm, host, css_obj);
    install_data(
        vm,
        host,
        global,
        "CSS",
        Value::from_object(css_obj),
        true,
        false,
        true,
    );
    install_cssom_extensions(
        vm,
        host,
        object_proto,
        style_decl_proto,
        token_list_proto,
        style_sheet_proto,
        style_sheet_base_proto,
        css_obj,
    );
    install_typed_om(vm, host);
}
