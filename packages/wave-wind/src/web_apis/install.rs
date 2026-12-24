// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Network installer and the top-level Web API installation entry point.

use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;

use crate::state::{install_method, make_proto};

use super::helpers::{global_object_id, registry_set, setup_iterator_proto};
use super::event_types::install_events;
use super::timers::idle_deadline_time_remaining;
use super::url::install_url;
use super::url_search_params::install_url_search_params;
use super::location_history::{install_history, install_location};
use super::storage::install_storage;
use super::match_media::install_match_media;
use super::range_overrides::install_range;
use super::selection::install_selection;
use super::tree_walker::install_tree_walker;
use super::dom_parser::{install_dom_parser, install_xml_serializer};
use super::dom_exception::{install_abort, install_dom_exception};
use super::messaging::{install_broadcast_channel, install_message_channel};
use super::platform::{
    install_console_override, install_crypto, install_custom_elements, install_performance,
};
use super::encoding::install_text_codecs;
use super::headers::install_headers;
use super::fetch::{fetch_native, install_request, install_response};
use super::xhr::install_xhr;
use super::form_data::install_form_data;
use super::blob::{install_blob, install_file_reader};
use super::navigator_screen::{install_navigator, install_screen};
use super::window::install_window;

pub(super) fn install_network(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    install_headers(vm, host);
    install_request(vm, host);
    install_response(vm, host);
    install_xhr(vm, host);
    install_form_data(vm, host);
    install_blob(vm, host);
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
    install_url(vm, host);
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
    install_window(vm, host);
}
