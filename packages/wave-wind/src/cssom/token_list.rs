// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! DOMTokenList helpers and native methods.

use std::cell::RefCell;
use std::rc::Rc;

use markup5ever::LocalName;
use wave_dom::NodeId;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;

use crate::state::{WaveWindState, type_error, with_state, with_state_mut};
use crate::strings::{intern_js_str, with_js_str};
use crate::traits::WaveElement;
use crate::wind_interface;

use super::helpers::{REL_TOKENS, arg_i32, arg_str, is_truthy, throw_dom_exception, token_target};

fn parse_token_list_value(value: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    for token in value.split_ascii_whitespace() {
        if !tokens.iter().any(|t| t == token) {
            tokens.push(token.to_owned());
        }
    }
    tokens
}

pub(super) fn token_list_tokens(
    state: &Rc<RefCell<WaveWindState>>,
    node: NodeId,
    attr: &'static str,
) -> Vec<String> {
    let s = state.borrow();
    s.page
        .get_attribute(node, &LocalName::from(attr))
        .map(|(_, value)| parse_token_list_value(value))
        .unwrap_or_default()
}

pub(super) fn validate_token(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    token: &str,
) -> Result<(), JsError> {
    if token.is_empty() {
        return Err(throw_dom_exception(
            vm,
            host,
            "SyntaxError",
            "The token provided must not be empty.",
        ));
    }
    validate_token_chars(vm, host, token)
}

fn validate_token_chars(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    token: &str,
) -> Result<(), JsError> {
    if token.chars().any(char::is_whitespace) {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidCharacterError",
            "The token provided contains HTML space characters, which are not valid in tokens.",
        ));
    }
    Ok(())
}

fn validate_replace_tokens(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    token: &str,
    new_token: &str,
) -> Result<(), JsError> {
    if token.is_empty() || new_token.is_empty() {
        return Err(throw_dom_exception(
            vm,
            host,
            "SyntaxError",
            "The token provided must not be empty.",
        ));
    }
    validate_token_chars(vm, host, token)?;
    validate_token_chars(vm, host, new_token)
}

pub(super) fn token_list_set(
    state: &Rc<RefCell<WaveWindState>>,
    node: NodeId,
    attr: &'static str,
    tokens: &[String],
) {
    let old = {
        let s = state.borrow();
        s.page
            .get_attribute(node, &LocalName::from(attr))
            .map(|(_, value)| value.to_owned())
    };
    let joined = tokens.join(" ");
    {
        let mut s = state.borrow_mut();
        let _ = s.page.set_attribute(node, LocalName::from(attr), &joined);
    }
    crate::observers::notify_attribute(node, attr, old);
}

fn token_list_read(node: NodeId, attr: &'static str) -> Vec<String> {
    with_state(|s| {
        s.page
            .get_attribute(node, &LocalName::from(attr))
            .map(|(_, value)| parse_token_list_value(value))
            .unwrap_or_default()
    })
}

fn token_list_update(node: NodeId, attr: &'static str, tokens: &[String]) {
    let old = with_state(|s| {
        s.page
            .get_attribute(node, &LocalName::from(attr))
            .map(|(_, value)| value.to_owned())
    });
    let joined = tokens.join(" ");
    with_state_mut(|s| {
        let _ = s.page.set_attribute(node, LocalName::from(attr), &joined);
    });
    crate::observers::notify_attribute(node, attr, old);
}
fn js_dom_token_list_ctor(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Err(type_error("Illegal constructor"))
}

fn js_token_list_value_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let value = with_state(|s| {
        s.page
            .get_attribute(node, &LocalName::from(attr))
            .map(|(_, value)| value.to_owned())
            .unwrap_or_default()
    });
    Ok(intern_js_str(vm, &value))
}

fn js_token_list_value_set(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let value = arg_str(vm, args, 0);
    let old = with_state(|s| {
        s.page
            .get_attribute(node, &LocalName::from(attr))
            .map(|(_, value)| value.to_owned())
    });
    with_state_mut(|s| {
        let _ = s.page.set_attribute(node, LocalName::from(attr), &value);
    });
    crate::observers::notify_attribute(node, attr, old);
    Ok(Value::UNDEFINED)
}

fn js_token_list_length_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let len = token_list_read(node, attr).len();
    Ok(Value::from_i32(len as i32))
}

fn js_token_list_item(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let index = arg_i32(vm, args, 0, 0);
    if index < 0 {
        return Ok(Value::NULL);
    }
    let tokens = token_list_read(node, attr);
    Ok(match tokens.get(index as usize) {
        Some(token) => intern_js_str(vm, token),
        None => Value::NULL,
    })
}

fn js_token_list_contains(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let token = arg_str(vm, args, 0);
    let contains = token_list_read(node, attr)
        .iter()
        .any(|t| t == token.as_str());
    Ok(if contains { Value::TRUE } else { Value::FALSE })
}

fn js_token_list_add(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let mut tokens = token_list_read(node, attr);
    for value in args {
        let token = with_js_str(vm, *value, |s| s.to_owned());
        validate_token(vm, host, &token)?;
        if !tokens.iter().any(|t| t == &token) {
            tokens.push(token);
        }
    }
    token_list_update(node, attr, &tokens);
    Ok(Value::UNDEFINED)
}

fn js_token_list_remove(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let mut requested = Vec::with_capacity(args.len());
    for value in args {
        let token = with_js_str(vm, *value, |s| s.to_owned());
        validate_token(vm, host, &token)?;
        requested.push(token);
    }
    let attr_present = with_state(|s| s.page.get_attribute(node, &LocalName::from(attr)).is_some());
    let tokens = token_list_read(node, attr);
    let next: Vec<String> = tokens
        .into_iter()
        .filter(|token| !requested.iter().any(|r| r == token))
        .collect();
    if attr_present || !next.is_empty() {
        token_list_update(node, attr, &next);
    }
    Ok(Value::UNDEFINED)
}

fn js_token_list_toggle(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let token = arg_str(vm, args, 0);
    validate_token(vm, host, &token)?;
    let force = args.get(1).copied().filter(|value| !value.is_undefined());
    let mut tokens = token_list_read(node, attr);
    let present = tokens.contains(&token);
    let result = match force {
        Some(value) => {
            let force = is_truthy(value);
            if force {
                if !present {
                    tokens.push(token);
                    token_list_update(node, attr, &tokens);
                }
                true
            } else {
                if present {
                    tokens.retain(|t| *t != token);
                    token_list_update(node, attr, &tokens);
                }
                false
            }
        }
        None => {
            if present {
                tokens.retain(|t| *t != token);
                token_list_update(node, attr, &tokens);
                false
            } else {
                tokens.push(token);
                token_list_update(node, attr, &tokens);
                true
            }
        }
    };
    Ok(if result { Value::TRUE } else { Value::FALSE })
}

fn js_token_list_replace(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let old_token = arg_str(vm, args, 0);
    let new_token = arg_str(vm, args, 1);
    validate_replace_tokens(vm, host, &old_token, &new_token)?;
    let tokens = token_list_read(node, attr);
    let Some(position) = tokens.iter().position(|t| *t == old_token) else {
        return Ok(Value::FALSE);
    };
    let insert_at = tokens[..position]
        .iter()
        .filter(|t| *t != &old_token && *t != &new_token)
        .count();
    let mut next: Vec<String> = tokens
        .into_iter()
        .filter(|t| t != &old_token && t != &new_token)
        .collect();
    next.insert(insert_at.min(next.len()), new_token);
    token_list_update(node, attr, &next);
    Ok(Value::TRUE)
}

fn js_token_list_supports(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (_node, attr) = token_target(vm, this)?;
    if attr == "class" {
        return Err(type_error("DOMTokenList has no supported tokens."));
    }
    let token = arg_str(vm, args, 0).to_ascii_lowercase();
    let supported = REL_TOKENS.iter().any(|known| *known == token);
    Ok(if supported { Value::TRUE } else { Value::FALSE })
}

fn js_token_list_for_each(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let callback = args.first().copied().unwrap_or(Value::UNDEFINED);
    if !wind::vm::is_callable(vm, callback) {
        return Err(type_error("parameter 1 is not of type 'Function'"));
    }
    let this_arg = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let tokens = token_list_read(node, attr);
    for (index, token) in tokens.iter().enumerate() {
        let token_value = intern_js_str(vm, token);
        let _ = vm.call_value(
            callback,
            this_arg,
            &[token_value, Value::from_i32(index as i32), this],
            host,
        )?;
    }
    Ok(Value::UNDEFINED)
}

fn js_token_list_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    js_token_list_value_get(vm, host, this, &[])
}

wind_interface! {
    pub(super) fn install_token_list_proto(vm, host, proto) {
        prop "value" => (js_token_list_value_get, js_token_list_value_set);
        readonly "length" => js_token_list_length_get;
        method "item" => js_token_list_item;
        method "contains" => js_token_list_contains;
        method "add" => js_token_list_add;
        method "remove" => js_token_list_remove;
        method "toggle" => js_token_list_toggle;
        method "replace" => js_token_list_replace;
        method "supports" => js_token_list_supports;
        method "forEach" => js_token_list_for_each;
        method "toString" => js_token_list_to_string;
        ctor "DOMTokenList" => js_dom_token_list_ctor;
    }
}
