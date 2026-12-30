// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Network installer and the top-level Web API installation entry point.

use wind::error::JsError;
use wind::host::{HostHooks, PropDesc};
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, define_own_property};

use crate::state::{install_accessor, install_data, install_method, make_proto, with_state};
use crate::strings::intern_js_str;
use crate::traits::{WaveDocument, WaveElement};

use super::helpers::{
    get_prop_named, global_object_id, global_object_value, registry_set, setup_iterator_proto,
    wrap_node_value,
};
use super::event_types::{install_data_transfer, install_event_source, install_events};
use super::timers::idle_deadline_time_remaining;
use super::url::install_url;
use super::url_pattern::install_url_pattern;
use super::url_search_params::install_url_search_params;
use super::observable::install_observable;
use super::location_history::{install_history, install_location};
use super::storage::{install_storage, install_storage_proto_accessors};
use super::match_media::install_match_media;
use super::range_overrides::install_range;
use super::selection::install_selection;
use super::model_context::install_model_context;
use super::tree_walker::install_tree_walker;
use super::dom_parser::{install_dom_parser, install_xml_serializer};
use super::dom_exception::{install_abort, install_dom_exception, install_iframe_abort};
use super::messaging::{install_broadcast_channel, install_message_channel};
use super::platform::{
    install_console_override, install_crypto, install_custom_elements, install_performance,
};
use super::encoding::install_text_codecs;
use super::headers::install_headers;
use super::fetch::{fetch_native, install_request, install_response};
use super::xhr::install_xhr;
use super::worker::install_worker;
use super::form_data::install_form_data;
use super::blob::{install_blob, install_file_reader};
use super::streams::install_streams;
use super::navigator_screen::{install_navigator, install_screen};
use super::audio::install_audio;
use super::text_tracks::install_text_tracks;
use super::indexed_db::install_indexed_db;
use super::viewport_navigation::install_viewport_navigation;
use super::browser_caps::install_browser_caps;
use super::webrtc_fonts::install_webrtc_fonts;
use super::subtle_ws::install_subtle_ws;
use super::window::install_window;

fn window_frame_count() -> usize {
    with_state(|s| {
        let root = s.page.document_root();
        s.page.get_elements_by_tag_name(root, "iframe").len()
    })
}

fn window_length_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_u32(window_frame_count() as u32))
}

fn window_frame_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let node = with_state(|s| {
        let root = s.page.document_root();
        s.page
            .get_elements_by_tag_name(root, "iframe")
            .get(magic as usize)
            .copied()
    });
    let Some(node) = node else {
        return Ok(Value::UNDEFINED);
    };
    let element = wrap_node_value(vm, node);
    get_prop_named(vm, host, element, "contentWindow")
}

fn install_window_frames(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let global = global_object_id(vm);
    install_accessor(vm, host, global, "length", Some(window_length_getter), None);
    for index in 0..8u16 {
        let name = index.to_string();
        let atom = vm.intern(&name);
        let getter = vm.register_magic_native(atom, window_frame_get, index);
        let key = intern_js_str(vm, &name);
        let desc = PropDesc {
            value: None,
            writable: None,
            get: Some(getter),
            set: None,
            enumerable: Some(false),
            configurable: Some(true),
        };
        let _ = define_own_property(vm, host, Value::from_object(global), key, &desc);
    }
}

const IFRAME_METHOD_NAMES: [&str; 7] = [
    "addEventListener",
    "removeEventListener",
    "dispatchEvent",
    "postMessage",
    "reportError",
    "setTimeout",
    "clearTimeout",
];

fn hidden_proto_id(vm: &mut Vm, name: &str) -> Option<ObjectId> {
    let atom = vm.intern(name);
    vm.global_binding(atom)
        .map(|binding| binding.value)
        .and_then(|value| value.as_object())
}

fn iframe_window_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let Some(name) = IFRAME_METHOD_NAMES.get(magic as usize).copied() else {
        return Ok(Value::UNDEFINED);
    };
    let global = global_object_value(vm);
    let func = get_prop_named(vm, host, global, name)?;
    if !wind::vm::is_callable(vm, func) {
        return Ok(Value::UNDEFINED);
    }
    vm.call_value(func, global, args, host)
}

fn install_iframe_window_methods(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let Some(proto) = hidden_proto_id(vm, "__ks_iframe_window_proto") else {
        return;
    };
    for (index, name) in IFRAME_METHOD_NAMES.iter().copied().enumerate() {
        let atom = vm.intern(name);
        let func = vm.register_magic_native(atom, iframe_window_method, index as u16);
        install_data(vm, host, proto, name, func, true, false, true);
    }
}

pub(super) fn install_network(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    install_headers(vm, host);
    install_request(vm, host);
    install_response(vm, host);
    install_xhr(vm, host);
    install_form_data(vm, host);
    install_blob(vm, host);
    install_streams(vm, host);
    install_data_transfer(vm, host);
    install_event_source(vm, host);
    install_file_reader(vm, host);
    let global = global_object_id(vm);
    install_method(vm, host, global, "fetch", fetch_native);
}

/// Installs all Window / Web Platform APIs onto Wind's global object.
pub fn install(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let _ = setup_iterator_proto(vm, host);
    let deadline_proto = make_proto(vm, None);
    install_method(
        vm,
        host,
        deadline_proto,
        "timeRemaining",
        idle_deadline_time_remaining,
    );
    let _ = registry_set(
        vm,
        host,
        "deadlineProto",
        Value::from_object(deadline_proto),
    );

    install_events(vm, host);
    install_observable(vm, host);
    install_url(vm, host);
    install_url_pattern(vm, host);
    install_url_search_params(vm, host);
    install_location(vm, host);
    install_history(vm, host);
    install_storage(vm, host);
    install_match_media(vm, host);
    install_range(vm, host);
    install_selection(vm, host);
    install_tree_walker(vm, host);
    install_dom_parser(vm, host);
    install_xml_serializer(vm, host);
    install_dom_exception(vm, host);
    install_abort(vm, host);
    install_iframe_abort(vm, host);
    install_message_channel(vm, host);
    install_broadcast_channel(vm, host);
    install_performance(vm, host);
    install_crypto(vm, host);
    install_console_override(vm, host);
    install_custom_elements(vm, host);
    install_text_codecs(vm, host);
    install_navigator(vm, host);
    install_screen(vm, host);
    install_network(vm, host);
    install_worker(vm, host);
    install_window(vm, host);
    install_storage_proto_accessors(vm, host);
    install_model_context(vm, host);
    let global = global_object_value(vm);
    install_audio(vm, host, global);
    install_indexed_db(vm, host, global);
    install_viewport_navigation(vm, host, global);
    install_browser_caps(vm, host, global);
    install_webrtc_fonts(vm, host, global);
    install_subtle_ws(vm, host, global);
    install_text_tracks(vm, host, global);
    install_window_frames(vm, host);
    install_iframe_window_methods(vm, host);
}
