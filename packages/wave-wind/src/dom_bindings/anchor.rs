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
use crate::wind_interface;

use super::anchor_url::{AnchorResolved, parse_anchor_href};
use super::form_elements::{REFERRER_POLICY_KEYWORDS, enum_attr_pair};
use super::helpers::{arg_str, attr_string, ctor_illegal, set_attr_raw, str_value, this_node};
use super::install::DomProtos;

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

fn strip_tabs_newlines(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect()
}

fn scheme_is_special(scheme: &str) -> bool {
    matches!(scheme, "http" | "https" | "ws" | "wss" | "ftp" | "file")
}

fn host_value_prefix(text: &str, special: bool) -> &str {
    match text.find(|c| c == '/' || c == '?' || c == '#' || (special && c == '\\')) {
        Some(index) => &text[..index],
        None => text,
    }
}

fn split_host_port(text: &str) -> (&str, Option<&str>) {
    let mut in_brackets = false;
    for (index, c) in text.char_indices() {
        match c {
            '[' => in_brackets = true,
            ']' => in_brackets = false,
            ':' if !in_brackets => return (&text[..index], Some(&text[index + 1..])),
            _ => {}
        }
    }
    (text, None)
}

fn apply_protocol(url: &mut Url, raw: &str) {
    let stripped = strip_tabs_newlines(raw);
    let scheme = stripped.split(':').next().unwrap_or("");
    let _ = url.set_scheme(scheme);
}

fn apply_host(url: &mut Url, raw: &str, with_port: bool) {
    let input = strip_tabs_newlines(raw);
    let scheme = url.scheme().to_owned();
    let special = scheme_is_special(&scheme);
    let file = scheme == "file";
    let value = host_value_prefix(&input, special);
    let (host_part, port_part) = split_host_port(value);
    if host_part.is_empty() && port_part.is_some() {
        return;
    }
    if !with_port && port_part.is_some() {
        return;
    }
    if file && port_part.is_some() {
        return;
    }
    if host_part.is_empty() {
        if special && !file {
            return;
        }
        if special {
            let _ = url.set_host(None);
            return;
        }
        let has_credentials =
            !url.username().is_empty() || !url.password().unwrap_or("").is_empty();
        if has_credentials || url.port().is_some() {
            return;
        }
        if url.has_host() {
            let _ = url.set_host(Some(""));
        } else {
            let scheme = url.scheme().to_owned();
            let path = url.path().to_owned();
            let query = url.query().map(|q| format!("?{q}")).unwrap_or_default();
            let fragment = url.fragment().map(|f| format!("#{f}")).unwrap_or_default();
            if let Ok(parsed) = Url::parse(&format!("{scheme}://{path}{query}{fragment}")) {
                *url = parsed;
            }
        }
        return;
    }
    let mut candidate = url.clone();
    if candidate.set_host(Some(host_part)).is_err() {
        return;
    }
    if with_port && let Some(port_text) = port_part {
        let digits: String = port_text
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if let Ok(port) = digits.parse::<u16>() {
            let _ = candidate.set_port(Some(port));
        }
    }
    *url = candidate;
}

fn apply_port(url: &mut Url, raw: &str) {
    if raw.is_empty() {
        let _ = url.set_port(None);
        return;
    }
    let stripped = strip_tabs_newlines(raw);
    if stripped.is_empty() {
        return;
    }
    let digits: String = stripped
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if let Ok(port) = digits.parse::<u16>() {
        let _ = url.set_port(Some(port));
    }
}

fn apply_pathname(url: &mut Url, raw: &str) {
    if url.cannot_be_a_base() {
        return;
    }
    let stripped = strip_tabs_newlines(raw);
    let special = scheme_is_special(url.scheme());
    if stripped.is_empty() {
        if !special && !url.has_host() {
            let scheme_len = url.scheme().len() + 1;
            let has_authority = url
                .as_str()
                .get(scheme_len..)
                .is_some_and(|r| r.starts_with("//"));
            if has_authority {
                url.set_path("");
            } else {
                url.set_path("/");
            }
        } else {
            url.set_path("");
        }
        return;
    }
    let mut input = stripped.replace('^', "%5E");
    if !special {
        input = input.replace('?', "%3F").replace('#', "%23");
    }
    url.set_path(&input);
    if !special && !url.has_host() && url.path().starts_with("//") {
        let scheme = url.scheme().to_owned();
        let rest = url.as_str()[scheme.len() + 1..].to_owned();
        if let Ok(fixed) = Url::parse(&format!("{scheme}:/.{rest}")) {
            *url = fixed;
        }
    }
}

fn apply_search(url: &mut Url, raw: &str) {
    if raw.is_empty() {
        url.set_query(None);
        return;
    }
    let query = raw.strip_prefix('?').unwrap_or(raw);
    url.set_query(Some(query));
}

fn apply_hash(url: &mut Url, raw: &str) {
    if raw.is_empty() {
        url.set_fragment(None);
        return;
    }
    let fragment = raw.strip_prefix('#').unwrap_or(raw);
    url.set_fragment(Some(fragment));
}

fn normalize_opaque_path(url: &mut Url) {
    if !url.cannot_be_a_base() {
        return;
    }
    let path = url.path();
    if !path.ends_with(' ') {
        return;
    }
    let mut normalized = path.to_owned();
    normalized.pop();
    normalized.push_str("%20");
    url.set_path(&normalized);
}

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
    normalize_opaque_path(&mut url);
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
    anchor_apply_url_change(vm, host, node, value, apply_protocol);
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
        apply_host(url, value, true);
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
        apply_host(url, value, false);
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
    anchor_apply_url_change(vm, host, node, value, apply_port);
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
    anchor_apply_url_change(vm, host, node, value, apply_pathname);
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
    anchor_apply_url_change(vm, host, node, value, apply_search);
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
    anchor_apply_url_change(vm, host, node, value, apply_hash);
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

enum_attr_pair!(
    anchor_referrer_policy_get,
    anchor_referrer_policy_set,
    "referrerpolicy",
    REFERRER_POLICY_KEYWORDS,
    "",
    ""
);

wind_interface! {
    fn install_anchor_shared(vm, host, proto) {
        prop "href" => (anchor_href_get, anchor_href_set);
        reflect {
            string "target" => "target";
            string "rel" => "rel";
            string "download" => "download";
            string "type" => "type";
            string "ping" => "ping";
            string "hreflang" => "hreflang";
            string "coords" => "coords";
            string "shape" => "shape";
            string "charset" => "charset";
            string "rev" => "rev";
        }
        prop "referrerPolicy" => (
            anchor_referrer_policy_get,
            anchor_referrer_policy_set
        );
        prop "protocol" => (anchor_protocol_get, anchor_protocol_set);
        prop "username" => (anchor_username_get, anchor_username_set);
        prop "password" => (anchor_password_get, anchor_password_set);
        prop "host" => (anchor_host_get, anchor_host_set);
        prop "hostname" => (anchor_hostname_get, anchor_hostname_set);
        prop "port" => (anchor_port_get, anchor_port_set);
        prop "pathname" => (anchor_pathname_get, anchor_pathname_set);
        prop "search" => (anchor_search_get, anchor_search_set);
        prop "hash" => (anchor_hash_get, anchor_hash_set);
        readonly "origin" => anchor_origin_get;
        method "toString" => anchor_to_string;
    }
}

wind_interface! {
    fn install_anchor_attrs(vm, host, proto) {
        reflect {
            string "name" => "name";
        }
    }
}

wind_interface! {
    fn install_area_attrs(vm, host, proto) {
        reflect {
            string "alt" => "alt";
            bool "noHref" => "nohref";
        }
    }
}

wind_interface! {
    fn install_base_proto(vm, host, proto) {
        ctor "HTMLBaseElement" => ctor_illegal;
        reflect {
            string "href" => "href";
            string "target" => "target";
        }
    }
}

pub(super) fn install_anchor_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, protos: &DomProtos) {
    crate::state::install_ctor(
        vm,
        host,
        "HTMLAnchorElement",
        protos.html_anchor,
        ctor_illegal,
    );
    install_anchor_shared(vm, host, protos.html_anchor);
    install_anchor_attrs(vm, host, protos.html_anchor);
    crate::state::install_ctor(vm, host, "HTMLAreaElement", protos.html_area, ctor_illegal);
    install_anchor_shared(vm, host, protos.html_area);
    install_area_attrs(vm, host, protos.html_area);
    install_base_proto(vm, host, protos.html_base);
}
