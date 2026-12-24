// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! HTMLAnchorElement, HTMLAreaElement and HTMLBaseElement bindings.

use url::Url;
use wave_dom::NodeId;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;
use crate::state::{install_accessor, install_ctor, install_method};

use super::anchor_url::{AnchorResolved, parse_anchor_href};
use super::helpers::{
    arg, arg_str, attr_reflect_get, attr_string, ctor_illegal, set_attr_raw, str_of, str_value,
    this_node,
};
use super::install::DomProtos;
use super::macros::{attr_string_getter, attr_string_setter};
use super::named_props::sync_named_after_attr;

pub(super) fn anchor_resolved(vm: &Vm, node: NodeId) -> Option<AnchorResolved> {
    let raw = attr_string(vm, node, "href")?;
    parse_anchor_href(&raw)
}

pub(super) fn anchor_href_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let Some(raw) = attr_string(vm, node, "href") else {
        return Ok(str_value(vm, ""));
    };
    match parse_anchor_href(&raw) {
        Some(resolved) => {
            let href = resolved.parts().href;
            Ok(str_value(vm, &href))
        }
        None => Ok(str_value(vm, &raw)),
    }
}

pub(super) fn anchor_href_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    set_attr_raw(vm, node, "href", &value);
    Ok(Value::UNDEFINED)
}

attr_string_getter!(anchor_target_get, "target");
attr_string_setter!(anchor_target_set, "target");
attr_string_getter!(anchor_rel_get, "rel");
attr_string_setter!(anchor_rel_set, "rel");
attr_string_getter!(anchor_download_get, "download");
attr_string_setter!(anchor_download_set, "download");
attr_string_getter!(anchor_type_get, "type");
attr_string_setter!(anchor_type_set, "type");

pub(super) fn anchor_component_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
    which: AnchorPart,
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let Some(resolved) = anchor_resolved(vm, node) else {
        let out = match which {
            AnchorPart::Protocol => ":",
            _ => "",
        };
        return Ok(str_value(vm, out));
    };
    let parts = resolved.parts();
    let out = match which {
        AnchorPart::Protocol => parts.protocol,
        AnchorPart::Username => parts.username,
        AnchorPart::Password => parts.password,
        AnchorPart::Host => parts.host,
        AnchorPart::Hostname => parts.hostname,
        AnchorPart::Port => parts.port,
        AnchorPart::Pathname => parts.pathname,
        AnchorPart::Search => parts.search,
        AnchorPart::Hash => parts.hash,
        AnchorPart::Origin => parts.origin,
    };
    Ok(str_value(vm, &out))
}

#[derive(Clone, Copy)]
pub(super) enum AnchorPart {
    Protocol,
    Username,
    Password,
    Host,
    Hostname,
    Port,
    Pathname,
    Search,
    Hash,
    Origin,
}

macro_rules! anchor_component_getter {
    ($fn_name:ident, $part:ident) => {
        fn $fn_name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            anchor_component_get(vm, host, this, args, AnchorPart::$part)
        }
    };
}

anchor_component_getter!(anchor_protocol_get, Protocol);
anchor_component_getter!(anchor_username_get, Username);
anchor_component_getter!(anchor_password_get, Password);
anchor_component_getter!(anchor_host_get, Host);
anchor_component_getter!(anchor_hostname_get, Hostname);
anchor_component_getter!(anchor_port_get, Port);
anchor_component_getter!(anchor_pathname_get, Pathname);
anchor_component_getter!(anchor_search_get, Search);
anchor_component_getter!(anchor_hash_get, Hash);
anchor_component_getter!(anchor_origin_get, Origin);

pub(super) fn anchor_apply_url_change(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    raw_value: String,
    change: impl FnOnce(&mut Url, &str),
) {
    let Some(resolved) = anchor_resolved(vm, node) else {
        return;
    };
    let Some(mut url) = resolved.into_url() else {
        return;
    };
    change(&mut url, &raw_value);
    let serialized = url.to_string();
    set_attr_raw(vm, node, "href", &serialized);
    let _ = host;
}

pub(super) fn anchor_protocol_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    anchor_apply_url_change(vm, host, node, value, |url, value| {
        let scheme = value.trim_end_matches(':');
        let _ = url.set_scheme(scheme);
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn anchor_username_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    anchor_apply_url_change(vm, host, node, value, |url, value| {
        if url.cannot_be_a_base() || url.host_str().is_none() {
            return;
        }
        let _ = url.set_username(value);
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn anchor_password_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    anchor_apply_url_change(vm, host, node, value, |url, value| {
        if url.cannot_be_a_base() || url.host_str().is_none() {
            return;
        }
        let _ = url.set_password(if value.is_empty() { None } else { Some(value) });
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn anchor_host_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    anchor_apply_url_change(vm, host, node, value, |url, value| {
        if url.cannot_be_a_base() {
            return;
        }
        let trimmed = value.trim_matches(|c: char| (c as u32) <= 0x20);
        if trimmed.is_empty() {
            let _ = url.set_host(None);
            return;
        }
        let (host_part, port_part) = if trimmed.starts_with('[') {
            match trimmed.find(']') {
                Some(i) => (&trimmed[..=i], trimmed[i + 1..].strip_prefix(':')),
                None => (trimmed, None),
            }
        } else if let Some((h, p)) = trimmed.rsplit_once(':') {
            (h, Some(p))
        } else {
            (trimmed, None)
        };
        if url.set_host(Some(host_part)).is_ok()
            && let Some(p) = port_part
        {
            if p.is_empty() {
                let _ = url.set_port(None);
            } else if let Ok(port) = p.parse::<u16>() {
                let _ = url.set_port(Some(port));
            }
        }
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn anchor_hostname_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    anchor_apply_url_change(vm, host, node, value, |url, value| {
        if url.cannot_be_a_base() {
            return;
        }
        let trimmed = value.trim_matches(|c: char| (c as u32) <= 0x20);
        if trimmed.is_empty() {
            let _ = url.set_host(None);
            return;
        }
        if !trimmed.starts_with('[') && trimmed.contains(':') {
            return;
        }
        let _ = url.set_host(Some(trimmed));
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn anchor_port_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    anchor_apply_url_change(vm, host, node, value, |url, value| {
        if url.cannot_be_a_base() || url.host_str().is_none() {
            return;
        }
        if value.is_empty() {
            let _ = url.set_port(None);
        } else if let Ok(port) = value.parse::<u16>() {
            let _ = url.set_port(Some(port));
        }
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn anchor_pathname_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    anchor_apply_url_change(vm, host, node, value, |url, value| {
        if url.cannot_be_a_base() {
            return;
        }
        url.set_path(value);
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn anchor_search_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    anchor_apply_url_change(vm, host, node, value, |url, value| {
        if value.is_empty() {
            url.set_query(None);
        } else {
            let query = value.strip_prefix('?').unwrap_or(value);
            url.set_query(Some(query));
        }
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn anchor_hash_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    anchor_apply_url_change(vm, host, node, value, |url, value| {
        if value.is_empty() {
            url.set_fragment(None);
        } else {
            let frag = value.strip_prefix('#').unwrap_or(value);
            url.set_fragment(Some(frag));
        }
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn anchor_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    anchor_href_get(vm, host, this, args)
}

// HTMLBaseElement href/target reflect content attributes.
attr_string_getter!(base_href_get, "href");
attr_string_setter!(base_href_set, "href");
attr_string_getter!(base_target_get, "target");
attr_string_setter!(base_target_set, "target");

pub(super) fn install_anchor_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, protos: &DomProtos) {
    install_ctor(
        vm,
        host,
        "HTMLAnchorElement",
        protos.html_anchor,
        ctor_illegal,
    );
    install_accessor(
        vm,
        host,
        protos.html_anchor,
        "href",
        Some(anchor_href_get),
        Some(anchor_href_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_anchor,
        "target",
        Some(anchor_target_get),
        Some(anchor_target_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_anchor,
        "rel",
        Some(anchor_rel_get),
        Some(anchor_rel_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_anchor,
        "download",
        Some(anchor_download_get),
        Some(anchor_download_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_anchor,
        "type",
        Some(anchor_type_get),
        Some(anchor_type_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_anchor,
        "protocol",
        Some(anchor_protocol_get),
        Some(anchor_protocol_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_anchor,
        "username",
        Some(anchor_username_get),
        Some(anchor_username_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_anchor,
        "password",
        Some(anchor_password_get),
        Some(anchor_password_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_anchor,
        "host",
        Some(anchor_host_get),
        Some(anchor_host_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_anchor,
        "hostname",
        Some(anchor_hostname_get),
        Some(anchor_hostname_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_anchor,
        "port",
        Some(anchor_port_get),
        Some(anchor_port_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_anchor,
        "pathname",
        Some(anchor_pathname_get),
        Some(anchor_pathname_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_anchor,
        "search",
        Some(anchor_search_get),
        Some(anchor_search_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_anchor,
        "hash",
        Some(anchor_hash_get),
        Some(anchor_hash_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_anchor,
        "origin",
        Some(anchor_origin_get),
        None,
    );
    install_method(vm, host, protos.html_anchor, "toString", anchor_to_string);

    install_ctor(vm, host, "HTMLAreaElement", protos.html_area, ctor_illegal);
    install_accessor(
        vm,
        host,
        protos.html_area,
        "href",
        Some(anchor_href_get),
        Some(anchor_href_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_area,
        "target",
        Some(anchor_target_get),
        Some(anchor_target_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_area,
        "rel",
        Some(anchor_rel_get),
        Some(anchor_rel_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_area,
        "download",
        Some(anchor_download_get),
        Some(anchor_download_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_area,
        "type",
        Some(anchor_type_get),
        Some(anchor_type_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_area,
        "protocol",
        Some(anchor_protocol_get),
        Some(anchor_protocol_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_area,
        "username",
        Some(anchor_username_get),
        Some(anchor_username_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_area,
        "password",
        Some(anchor_password_get),
        Some(anchor_password_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_area,
        "host",
        Some(anchor_host_get),
        Some(anchor_host_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_area,
        "hostname",
        Some(anchor_hostname_get),
        Some(anchor_hostname_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_area,
        "port",
        Some(anchor_port_get),
        Some(anchor_port_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_area,
        "pathname",
        Some(anchor_pathname_get),
        Some(anchor_pathname_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_area,
        "search",
        Some(anchor_search_get),
        Some(anchor_search_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_area,
        "hash",
        Some(anchor_hash_get),
        Some(anchor_hash_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_area,
        "origin",
        Some(anchor_origin_get),
        None,
    );
    install_method(vm, host, protos.html_area, "toString", anchor_to_string);

    install_ctor(vm, host, "HTMLBaseElement", protos.html_base, ctor_illegal);
    install_accessor(
        vm,
        host,
        protos.html_base,
        "href",
        Some(base_href_get),
        Some(base_href_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_base,
        "target",
        Some(base_target_get),
        Some(base_target_set),
    );
}
