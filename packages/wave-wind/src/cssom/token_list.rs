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

use crate::binding_macros::{FromJs, IntoJs, from_js_arg};
use crate::idl::BindingContext;
use crate::idl::types::DomTokenListIdl;
use crate::state::{WaveWindState, type_error, with_state, with_state_mut};
use crate::strings::intern_js_str;
use crate::traits::WaveElement;
use crate::wind_interface;

use super::helpers::{REL_TOKENS, throw_dom_exception, token_target};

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

/// Zero-heap receiver for the generated `DOMTokenListIdl` trait.
struct DomTokenListBinding<'a> {
    ctx: BindingContext<'a>,
    node: NodeId,
    attr: &'static str,
}

#[allow(non_snake_case)]
impl DomTokenListIdl for DomTokenListBinding<'_> {
    fn length(&self) -> Result<u32, JsError> {
        Ok(token_list_read(self.node, self.attr).len() as u32)
    }

    fn item(&self, index: u32) -> Result<Option<String>, JsError> {
        Ok(token_list_read(self.node, self.attr)
            .get(index as usize)
            .cloned())
    }

    fn contains(&self, token: String) -> Result<bool, JsError> {
        Ok(token_list_read(self.node, self.attr)
            .iter()
            .any(|t| t == &token))
    }

    fn add(&self, tokens: &[String]) -> Result<(), JsError> {
        self.ctx.with(|vm, host| {
            for token in tokens {
                validate_token(vm, host, token)?;
            }
            let mut existing = token_list_read(self.node, self.attr);
            for token in tokens {
                if !existing.iter().any(|t| t == token) {
                    existing.push(token.clone());
                }
            }
            token_list_update(self.node, self.attr, &existing);
            Ok(())
        })
    }

    fn remove(&self, tokens: &[String]) -> Result<(), JsError> {
        self.ctx.with(|vm, host| {
            for token in tokens {
                validate_token(vm, host, token)?;
            }
            let attr_present = with_state(|s| {
                s.page
                    .get_attribute(self.node, &LocalName::from(self.attr))
                    .is_some()
            });
            let existing = token_list_read(self.node, self.attr);
            let next: Vec<String> = existing
                .into_iter()
                .filter(|token| !tokens.iter().any(|r| r == token))
                .collect();
            if attr_present || !next.is_empty() {
                token_list_update(self.node, self.attr, &next);
            }
            Ok(())
        })
    }

    fn toggle(&self, token: String, force: Option<bool>) -> Result<bool, JsError> {
        self.ctx.with(|vm, host| {
            validate_token(vm, host, &token)?;
            let mut tokens = token_list_read(self.node, self.attr);
            let present = tokens.contains(&token);
            let result = match force {
                Some(force) => {
                    if force {
                        if !present {
                            tokens.push(token);
                            token_list_update(self.node, self.attr, &tokens);
                        }
                        true
                    } else {
                        if present {
                            tokens.retain(|t| t != &token);
                            token_list_update(self.node, self.attr, &tokens);
                        }
                        false
                    }
                }
                None => {
                    if present {
                        tokens.retain(|t| t != &token);
                        token_list_update(self.node, self.attr, &tokens);
                        false
                    } else {
                        tokens.push(token);
                        token_list_update(self.node, self.attr, &tokens);
                        true
                    }
                }
            };
            Ok(result)
        })
    }

    fn replace(&self, token: String, newToken: String) -> Result<bool, JsError> {
        self.ctx.with(|vm, host| {
            validate_replace_tokens(vm, host, &token, &newToken)?;
            let mut tokens = token_list_read(self.node, self.attr);
            let Some(position) = tokens.iter().position(|t| t == &token) else {
                return Ok(false);
            };
            // `replace` moves `old_token` to `new_token` only when `new_token` is absent; an
            // existing `new_token` keeps its earlier position and `old_token` is removed.
            if tokens.iter().any(|t| t == &newToken) {
                tokens.remove(position);
            } else {
                tokens[position] = newToken;
            }
            token_list_update(self.node, self.attr, &tokens);
            Ok(true)
        })
    }

    fn supports(&self, token: String) -> Result<bool, JsError> {
        if self.attr == "class" {
            return Err(type_error("DOMTokenList has no supported tokens."));
        }
        let token = token.to_ascii_lowercase();
        Ok(REL_TOKENS.iter().any(|known| *known == token))
    }

    fn value(&self) -> Result<String, JsError> {
        Ok(with_state(|s| {
            s.page
                .get_attribute(self.node, &LocalName::from(self.attr))
                .map(|(_, value)| value.to_owned())
                .unwrap_or_default()
        }))
    }

    fn set_value(&self, value: String) -> Result<(), JsError> {
        let old = with_state(|s| {
            s.page
                .get_attribute(self.node, &LocalName::from(self.attr))
                .map(|(_, value)| value.to_owned())
        });
        with_state_mut(|s| {
            let _ = s
                .page
                .set_attribute(self.node, LocalName::from(self.attr), &value);
        });
        crate::observers::notify_attribute(self.node, self.attr, old);
        Ok(())
    }

    fn toString(&self) -> Result<String, JsError> {
        self.value()
    }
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
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let value = {
        let binding = DomTokenListBinding {
            ctx: BindingContext::new(vm, host),
            node,
            attr,
        };
        <DomTokenListBinding as DomTokenListIdl>::value(&binding)?
    };
    value.into_js(vm, host)
}

fn js_token_list_value_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let value: String = from_js_arg(vm, host, args, 0)?;
    {
        let binding = DomTokenListBinding {
            ctx: BindingContext::new(vm, host),
            node,
            attr,
        };
        <DomTokenListBinding as DomTokenListIdl>::set_value(&binding, value)?;
    }
    Ok(Value::UNDEFINED)
}

fn js_token_list_length_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let length = {
        let binding = DomTokenListBinding {
            ctx: BindingContext::new(vm, host),
            node,
            attr,
        };
        <DomTokenListBinding as DomTokenListIdl>::length(&binding)?
    };
    length.into_js(vm, host)
}

fn js_token_list_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let index: u32 = from_js_arg(vm, host, args, 0)?;
    let value = {
        let binding = DomTokenListBinding {
            ctx: BindingContext::new(vm, host),
            node,
            attr,
        };
        <DomTokenListBinding as DomTokenListIdl>::item(&binding, index)?
    };
    value.into_js(vm, host)
}

fn js_token_list_contains(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let token: String = from_js_arg(vm, host, args, 0)?;
    let contains = {
        let binding = DomTokenListBinding {
            ctx: BindingContext::new(vm, host),
            node,
            attr,
        };
        <DomTokenListBinding as DomTokenListIdl>::contains(&binding, token)?
    };
    contains.into_js(vm, host)
}

fn js_token_list_add(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let tokens = args
        .iter()
        .map(|value| String::from_js(vm, host, *value))
        .collect::<Result<Vec<_>, _>>()?;
    {
        let binding = DomTokenListBinding {
            ctx: BindingContext::new(vm, host),
            node,
            attr,
        };
        <DomTokenListBinding as DomTokenListIdl>::add(&binding, &tokens)?;
    }
    Ok(Value::UNDEFINED)
}

fn js_token_list_remove(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let tokens = args
        .iter()
        .map(|value| String::from_js(vm, host, *value))
        .collect::<Result<Vec<_>, _>>()?;
    {
        let binding = DomTokenListBinding {
            ctx: BindingContext::new(vm, host),
            node,
            attr,
        };
        <DomTokenListBinding as DomTokenListIdl>::remove(&binding, &tokens)?;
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
    let token: String = from_js_arg(vm, host, args, 0)?;
    let force = match args.get(1).copied() {
        Some(value) if !value.is_undefined() => Some(bool::from_js(vm, host, value)?),
        _ => None,
    };
    let toggled = {
        let binding = DomTokenListBinding {
            ctx: BindingContext::new(vm, host),
            node,
            attr,
        };
        <DomTokenListBinding as DomTokenListIdl>::toggle(&binding, token, force)?
    };
    toggled.into_js(vm, host)
}

fn js_token_list_replace(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let old_token: String = from_js_arg(vm, host, args, 0)?;
    let new_token: String = from_js_arg(vm, host, args, 1)?;
    let replaced = {
        let binding = DomTokenListBinding {
            ctx: BindingContext::new(vm, host),
            node,
            attr,
        };
        <DomTokenListBinding as DomTokenListIdl>::replace(&binding, old_token, new_token)?
    };
    replaced.into_js(vm, host)
}

fn js_token_list_supports(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let token: String = from_js_arg(vm, host, args, 0)?;
    let supported = {
        let binding = DomTokenListBinding {
            ctx: BindingContext::new(vm, host),
            node,
            attr,
        };
        <DomTokenListBinding as DomTokenListIdl>::supports(&binding, token)?
    };
    supported.into_js(vm, host)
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
    let (node, attr) = token_target(vm, this)?;
    let value = {
        let binding = DomTokenListBinding {
            ctx: BindingContext::new(vm, host),
            node,
            attr,
        };
        <DomTokenListBinding as DomTokenListIdl>::toString(&binding)?
    };
    value.into_js(vm, host)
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
