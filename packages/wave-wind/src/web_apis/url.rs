// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `URL` constructor, static helpers, accessors and prototype installer.

use url::Url;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use crate::state::{
    install_accessor, install_ctor, install_method, make_proto, type_error, with_state,
    with_state_mut,
};

use super::helpers::{
    arg, arg_string, bool_val, define_hidden, get_hidden, get_hidden_string, install_symbol_data,
    new_object_with_proto, proto_of_global, set_hidden, str_value, this_obj, value_to_string,
};

// ---------------------------------------------------------------------------
// URL and URLSearchParams
// ---------------------------------------------------------------------------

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
    let input = value_to_string(vm, host, arg(args, 0))?;
    let base_arg = arg(args, 1);
    if !base_arg.is_undefined() {
        let base_text = value_to_string(vm, host, base_arg)?;
        let Ok(base) = Url::parse(&base_text) else {
            return Ok(None);
        };
        return Ok(base.join(&input).ok());
    }
    Ok(Url::parse(&input).ok())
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
    let input = arg_string(vm, host, args, 0)?;
    let parsed = Url::parse(&input).map_err(|_| type_error("Invalid URL"))?;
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
    let text = url.query().map(|q| format!("?{q}")).unwrap_or_default();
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
    let text = url.fragment().map(|f| format!("#{f}")).unwrap_or_default();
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
    Ok(str_value(vm, &url.origin().ascii_serialization()))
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

pub(super) fn install_url(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    with_state_mut(|s| s.protos.url = Some(proto));
    let ctor = install_ctor(vm, host, "URL", proto, url_ctor);
    install_accessor(
        vm,
        host,
        proto,
        "href",
        Some(url_href_getter),
        Some(url_href_setter),
    );
    install_accessor(
        vm,
        host,
        proto,
        "protocol",
        Some(url_protocol_getter),
        Some(|vm, host, this, args| {
            url_mutate(vm, host, this, args, |u, s| {
                let _ = u.set_scheme(s.trim_end_matches(':'));
            })
        }),
    );
    install_accessor(
        vm,
        host,
        proto,
        "username",
        Some(url_username_getter),
        Some(|vm, host, this, args| {
            url_mutate(vm, host, this, args, |u, s| {
                let _ = u.set_username(s);
            })
        }),
    );
    install_accessor(
        vm,
        host,
        proto,
        "password",
        Some(url_password_getter),
        Some(|vm, host, this, args| {
            url_mutate(vm, host, this, args, |u, s| {
                let _ = u.set_password(if s.is_empty() { None } else { Some(s) });
            })
        }),
    );
    install_accessor(
        vm,
        host,
        proto,
        "host",
        Some(url_host_getter),
        Some(|vm, host, this, args| {
            url_mutate(vm, host, this, args, |u, s| {
                if s.is_empty() {
                    let _ = u.set_host(None);
                } else {
                    let _ = u.set_host(Some(s));
                }
            })
        }),
    );
    install_accessor(
        vm,
        host,
        proto,
        "hostname",
        Some(url_hostname_getter),
        Some(|vm, host, this, args| {
            url_mutate(vm, host, this, args, |u, s| {
                if s.is_empty() {
                    let _ = u.set_host(None);
                } else {
                    let _ = u.set_host(Some(s));
                }
            })
        }),
    );
    install_accessor(
        vm,
        host,
        proto,
        "port",
        Some(url_port_getter),
        Some(|vm, host, this, args| {
            url_mutate(vm, host, this, args, |u, s| {
                if s.is_empty() {
                    let _ = u.set_port(None);
                } else if let Ok(p) = s.parse::<u16>() {
                    let _ = u.set_port(Some(p));
                }
            })
        }),
    );
    install_accessor(
        vm,
        host,
        proto,
        "pathname",
        Some(url_pathname_getter),
        Some(|vm, host, this, args| url_mutate(vm, host, this, args, |u, s| u.set_path(s))),
    );
    install_accessor(
        vm,
        host,
        proto,
        "search",
        Some(url_search_getter),
        Some(|vm, host, this, args| {
            url_mutate(vm, host, this, args, |u, s| {
                let q = s.strip_prefix('?').unwrap_or(s);
                if q.is_empty() {
                    u.set_query(None);
                } else {
                    u.set_query(Some(q));
                }
            })
        }),
    );
    install_accessor(
        vm,
        host,
        proto,
        "hash",
        Some(url_hash_getter),
        Some(|vm, host, this, args| {
            url_mutate(vm, host, this, args, |u, s| {
                let f = s.strip_prefix('#').unwrap_or(s);
                if f.is_empty() {
                    u.set_fragment(None);
                } else {
                    u.set_fragment(Some(f));
                }
            })
        }),
    );
    install_accessor(vm, host, proto, "origin", Some(url_origin_getter), None);
    install_accessor(
        vm,
        host,
        proto,
        "searchParams",
        Some(url_search_params_getter),
        None,
    );
    install_method(vm, host, proto, "toString", url_to_string);
    install_method(vm, host, proto, "toJSON", url_to_string);
    let url_tag = str_value(vm, "URL");
    install_symbol_data(vm, host, proto, "toStringTag", url_tag);
    install_method(vm, host, ctor, "canParse", url_can_parse);
    install_method(vm, host, ctor, "parse", url_parse_static);
    install_method(vm, host, ctor, "createObjectURL", url_create_object_url);
    install_method(vm, host, ctor, "revokeObjectURL", url_revoke_object_url);
}
