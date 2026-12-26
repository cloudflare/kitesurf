// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `URL` constructor, static helpers, accessors and prototype installer.

use url::Url;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use crate::state::{install_ctor, make_proto, type_error, with_state, with_state_mut};
use crate::wind_interface;

use super::helpers::{
    arg, arg_string, bool_val, define_hidden, get_hidden, get_hidden_string, install_symbol_data,
    new_object_with_proto, proto_of_global, set_hidden, str_value, this_obj, value_to_string,
};

// ---------------------------------------------------------------------------
// URL and URLSearchParams
// ---------------------------------------------------------------------------

fn strip_tabs_newlines(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect()
}

fn normalize_file_drive_letter(text: &str) -> String {
    let lower = text.get(..5).unwrap_or("").to_ascii_lowercase();
    if lower != "file:" {
        return text.to_owned();
    }
    let bytes = text.as_bytes();
    let mut path_start = 5usize;
    if text[5..].starts_with("//") {
        path_start = 7;
        while path_start < bytes.len() && !matches!(bytes[path_start], b'/' | b'?' | b'#') {
            path_start += 1;
        }
    }
    if path_start + 3 <= bytes.len()
        && bytes[path_start] == b'/'
        && bytes[path_start + 1].is_ascii_alphabetic()
        && bytes[path_start + 2] == b'|'
    {
        let after = path_start + 3;
        if after == bytes.len() || matches!(bytes[after], b'/' | b'?' | b'#') {
            let mut fixed = String::with_capacity(text.len());
            fixed.push_str(&text[..path_start + 2]);
            fixed.push(':');
            fixed.push_str(&text[after..]);
            return fixed;
        }
    }
    text.to_owned()
}

fn normalize_url_input(text: &str) -> String {
    let trimmed = text.trim_matches(|c: char| c <= ' ');
    normalize_file_drive_letter(&strip_tabs_newlines(trimmed))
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

pub(super) fn url_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
) -> Result<Option<ObjectId>, JsError> {
    if let Some(proto) = with_state(|s| s.protos.url) {
        return Ok(Some(proto));
    }
    let proto = proto_of_global(vm, host, "URL")?;
    with_state_mut(|s| s.protos.url = proto);
    Ok(proto)
}

pub(super) fn url_from_obj(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Url, JsError> {
    let text = get_hidden_string(vm, host, obj, "__ks_url")?
        .ok_or_else(|| type_error("Illegal invocation"))?;
    Url::parse(&text).map_err(|_| type_error("Invalid URL"))
}

pub(super) fn url_parse_with_base(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
) -> Result<Option<Url>, JsError> {
    let input = normalize_url_input(&value_to_string(vm, host, arg(args, 0))?);
    let base_arg = arg(args, 1);
    if !base_arg.is_undefined() {
        let base_text = value_to_string(vm, host, base_arg)?;
        let Ok(base) = Url::parse(&base_text) else {
            return Ok(None);
        };
        let mut url = base.join(&input).ok();
        if let Some(url) = url.as_mut() {
            normalize_opaque_path(url);
        }
        return Ok(url);
    }
    let mut url = Url::parse(&input).ok();
    if let Some(url) = url.as_mut() {
        normalize_opaque_path(url);
    }
    Ok(url)
}

pub(super) fn store_url(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    url: &Url,
) -> Result<(), JsError> {
    let text = str_value(vm, url.as_str());
    set_hidden(vm, host, obj, "__ks_url", text)?;
    let params_obj = get_hidden(vm, host, obj, "__ks_params_obj")?;
    if let Some(pid) = params_obj.as_object() {
        let query = url.query().unwrap_or("");
        let query_val = str_value(vm, query);
        set_hidden(vm, host, pid, "__ks_params", query_val)?;
    }
    Ok(())
}

pub(super) fn url_params_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    owner: Option<ObjectId>,
    query: &str,
) -> Result<ObjectId, JsError> {
    let proto = proto_of_global(vm, host, "URLSearchParams")?;
    let obj = new_object_with_proto(vm, proto);
    let encoded = str_value(vm, query);
    define_hidden(vm, host, obj, "__ks_params", encoded);
    if let Some(owner_id) = owner {
        define_hidden(vm, host, obj, "__ks_owner", Value::from_object(owner_id));
    } else {
        define_hidden(vm, host, obj, "__ks_owner", Value::NULL);
    }
    Ok(obj)
}

pub(super) fn new_url_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    url: &Url,
) -> Result<ObjectId, JsError> {
    let proto = url_proto(vm, host)?;
    let obj = new_object_with_proto(vm, proto);
    let text = str_value(vm, url.as_str());
    define_hidden(vm, host, obj, "__ks_url", text);
    let query = url.query().unwrap_or("");
    let params = url_params_object(vm, host, Some(obj), query)?;
    define_hidden(vm, host, obj, "__ks_params_obj", Value::from_object(params));
    Ok(obj)
}

pub(super) fn url_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error("Invalid URL"));
    }
    let url = url_parse_with_base(vm, host, args)?.ok_or_else(|| type_error("Invalid URL"))?;
    Ok(Value::from_object(new_url_object(vm, host, &url)?))
}

pub(super) fn url_can_parse(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let ok = url_parse_with_base(vm, host, args)?.is_some();
    Ok(bool_val(ok))
}

pub(super) fn url_parse_static(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    match url_parse_with_base(vm, host, args)? {
        Some(url) => Ok(Value::from_object(new_url_object(vm, host, &url)?)),
        None => Ok(Value::NULL),
    }
}

pub(super) fn url_create_object_url(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let r = with_state_mut(|s| s.next_random_u64());
    Ok(str_value(
        vm,
        &format!("blob:https://kitesurf.invalid/{r:016x}"),
    ))
}

pub(super) fn url_revoke_object_url(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

pub(super) fn url_href_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let url = url_from_obj(vm, host, obj)?;
    Ok(str_value(vm, url.as_str()))
}

pub(super) fn url_href_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let _ = url_from_obj(vm, host, obj)?;
    let input = normalize_url_input(&arg_string(vm, host, args, 0)?);
    let mut parsed = Url::parse(&input).map_err(|_| type_error("Invalid URL"))?;
    normalize_opaque_path(&mut parsed);
    store_url(vm, host, obj, &parsed)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn url_mutate(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    f: impl FnOnce(&mut Url, &str),
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let input = arg_string(vm, host, args, 0)?;
    let mut url = url_from_obj(vm, host, obj)?;
    f(&mut url, &input);
    normalize_opaque_path(&mut url);
    store_url(vm, host, obj, &url)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn url_protocol_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let url = url_from_obj(vm, host, obj)?;
    Ok(str_value(vm, &format!("{}:", url.scheme())))
}

pub(super) fn url_username_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let url = url_from_obj(vm, host, obj)?;
    Ok(str_value(vm, url.username()))
}

pub(super) fn url_password_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let url = url_from_obj(vm, host, obj)?;
    Ok(str_value(vm, url.password().unwrap_or("")))
}

pub(super) fn url_host_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let url = url_from_obj(vm, host, obj)?;
    let text = match url.host_str() {
        Some(hostname) => match url.port() {
            Some(port) => format!("{hostname}:{port}"),
            None => hostname.to_owned(),
        },
        None => String::new(),
    };
    Ok(str_value(vm, &text))
}

pub(super) fn url_hostname_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let url = url_from_obj(vm, host, obj)?;
    Ok(str_value(vm, url.host_str().unwrap_or("")))
}

pub(super) fn url_port_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let url = url_from_obj(vm, host, obj)?;
    let text = url.port().map(|p| p.to_string()).unwrap_or_default();
    Ok(str_value(vm, &text))
}

pub(super) fn url_pathname_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let url = url_from_obj(vm, host, obj)?;
    Ok(str_value(vm, url.path()))
}

pub(super) fn url_search_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let url = url_from_obj(vm, host, obj)?;
    let text = match url.query() {
        Some(q) if !q.is_empty() => format!("?{q}"),
        _ => String::new(),
    };
    Ok(str_value(vm, &text))
}

pub(super) fn url_hash_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let url = url_from_obj(vm, host, obj)?;
    let text = match url.fragment() {
        Some(f) if !f.is_empty() => format!("#{f}"),
        _ => String::new(),
    };
    Ok(str_value(vm, &text))
}

pub(super) fn url_origin_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let url = url_from_obj(vm, host, obj)?;
    let origin = if url.scheme() == "blob" {
        match Url::parse(url.path()) {
            Ok(inner) if matches!(inner.scheme(), "http" | "https" | "file") => {
                inner.origin().ascii_serialization()
            }
            _ => "null".to_owned(),
        }
    } else {
        url.origin().ascii_serialization()
    };
    Ok(str_value(vm, &origin))
}

pub(super) fn url_search_params_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let existing = get_hidden(vm, host, obj, "__ks_params_obj")?;
    if let Some(id) = existing.as_object() {
        return Ok(Value::from_object(id));
    }
    let url = url_from_obj(vm, host, obj)?;
    let query = url.query().unwrap_or("");
    let params = url_params_object(vm, host, Some(obj), query)?;
    define_hidden(vm, host, obj, "__ks_params_obj", Value::from_object(params));
    Ok(Value::from_object(params))
}

pub(super) fn url_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    url_href_getter(vm, host, this, &[])
}

wind_interface! {
    fn install_url_proto(vm, host, proto) {
        prop "href" => (url_href_getter, url_href_setter);
        prop "protocol" => (url_protocol_getter, |vm, host, this, args| {
            url_mutate(vm, host, this, args, apply_protocol)
        });
        prop "username" => (url_username_getter, |vm, host, this, args| {
            url_mutate(vm, host, this, args, |u, s| {
                let _ = u.set_username(s);
            })
        });
        prop "password" => (url_password_getter, |vm, host, this, args| {
            url_mutate(vm, host, this, args, |u, s| {
                let _ = u.set_password(if s.is_empty() { None } else { Some(s) });
            })
        });
        prop "host" => (url_host_getter, |vm, host, this, args| {
            url_mutate(vm, host, this, args, |u, s| apply_host(u, s, true))
        });
        prop "hostname" => (url_hostname_getter, |vm, host, this, args| {
            url_mutate(vm, host, this, args, |u, s| apply_host(u, s, false))
        });
        prop "port" => (url_port_getter, |vm, host, this, args| {
            url_mutate(vm, host, this, args, apply_port)
        });
        prop "pathname" => (url_pathname_getter, |vm, host, this, args| {
            url_mutate(vm, host, this, args, apply_pathname)
        });
        prop "search" => (url_search_getter, |vm, host, this, args| {
            url_mutate(vm, host, this, args, apply_search)
        });
        prop "hash" => (url_hash_getter, |vm, host, this, args| {
            url_mutate(vm, host, this, args, apply_hash)
        });
        readonly "origin" => url_origin_getter;
        readonly "searchParams" => url_search_params_getter;
        method "toString" => url_to_string;
        method "toJSON" => url_to_string;
    }
}

wind_interface! {
    fn install_url_statics(vm, host, ctor) {
        method "canParse" => url_can_parse;
        method "parse" => url_parse_static;
        method "createObjectURL" => url_create_object_url;
        method "revokeObjectURL" => url_revoke_object_url;
    }
}

pub(super) fn install_url(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    with_state_mut(|s| s.protos.url = Some(proto));
    let ctor = install_ctor(vm, host, "URL", proto, url_ctor);
    install_url_proto(vm, host, proto);
    let url_tag = str_value(vm, "URL");
    install_symbol_data(vm, host, proto, "toStringTag", url_tag);
    install_url_statics(vm, host, ctor);
}
