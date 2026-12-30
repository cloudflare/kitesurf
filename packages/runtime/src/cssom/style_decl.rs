// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSSStyleDeclaration native methods and prototype installer.

use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use crate::state::{
    install_accessor, install_ctor, install_method, type_error, with_state, with_state_mut,
};
use crate::strings::intern_js_str;

use super::computed::{computed_get_css_text, computed_get_value};
use super::helpers::{COMPUTED_CORE_PROPS, arg_i32, arg_str, style_target};
use super::inline_style::{
    decl_id_name, inline_get_css_text, inline_get_priority, inline_get_value,
    inline_remove_property, inline_set_css_text, inline_set_property, normalize_css_prop_name,
    style_attr_text,
};
use super::rules::{sync_adopted_style_sheets, sync_rule_from_style_node};

fn js_css_style_declaration_ctor(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Err(type_error("Illegal constructor"))
}

fn js_style_css_text_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (node, computed) = style_target(vm, this)?;
    if computed {
        sync_adopted_style_sheets(vm, host);
    }
    let text = with_state_mut(|s| {
        if computed {
            computed_get_css_text(&mut s.page, node)
        } else {
            inline_get_css_text(&mut s.page, node)
        }
    });
    Ok(intern_js_str(vm, &text))
}

fn js_style_css_text_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, computed) = style_target(vm, this)?;
    if computed {
        return Ok(Value::UNDEFINED);
    }
    let text = arg_str(vm, args, 0);
    let old = with_state(|s| style_attr_text(&s.page, node));
    let _ = with_state_mut(|s| inline_set_css_text(&mut s.page, node, &text));
    crate::observers::notify_attribute(node, "style", old);
    sync_rule_from_style_node(vm, host, node);
    Ok(Value::UNDEFINED)
}

fn js_style_length_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (node, computed) = style_target(vm, this)?;
    let length = if computed {
        COMPUTED_CORE_PROPS.len() as i32
    } else {
        with_state_mut(|s| {
            s.page
                .doc
                .read_inline_style(node, |block| block.len() as i32)
                .unwrap_or(0)
        })
    };
    Ok(Value::from_i32(length))
}

fn js_style_item(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, computed) = style_target(vm, this)?;
    let index = arg_i32(vm, args, 0, 0);
    if index < 0 {
        return Ok(intern_js_str(vm, ""));
    }
    let name = with_state_mut(|s| {
        if computed {
            COMPUTED_CORE_PROPS
                .get(index as usize)
                .map(|prop| (*prop).to_owned())
        } else {
            s.page
                .doc
                .read_inline_style(node, |block| {
                    block
                        .declarations()
                        .get(index as usize)
                        .map(|declaration| decl_id_name(declaration.id()))
                })
                .flatten()
        }
    });
    Ok(match name {
        Some(name) => intern_js_str(vm, &name),
        None => intern_js_str(vm, ""),
    })
}

fn js_style_get_property_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, computed) = style_target(vm, this)?;
    let prop = normalize_css_prop_name(&arg_str(vm, args, 0));
    if computed {
        sync_adopted_style_sheets(vm, host);
    }
    let value = with_state_mut(|s| {
        if computed {
            computed_get_value(&mut s.page, node, &prop)
        } else {
            inline_get_value(&mut s.page, node, &prop)
        }
    });
    Ok(intern_js_str(vm, &value))
}

fn js_style_get_property_priority(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, computed) = style_target(vm, this)?;
    if computed {
        return Ok(intern_js_str(vm, ""));
    }
    let prop = normalize_css_prop_name(&arg_str(vm, args, 0));
    let priority = with_state_mut(|s| inline_get_priority(&mut s.page, node, &prop));
    Ok(intern_js_str(vm, &priority))
}

fn js_style_set_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, computed) = style_target(vm, this)?;
    if computed {
        return Ok(Value::UNDEFINED);
    }
    let prop = normalize_css_prop_name(&arg_str(vm, args, 0));
    let value = arg_str(vm, args, 1);
    let priority = if args.get(2).is_none_or(|v| v.is_undefined()) {
        String::new()
    } else {
        arg_str(vm, args, 2)
    };
    if !priority.is_empty() && !priority.eq_ignore_ascii_case("important") {
        return Ok(Value::UNDEFINED);
    }
    let old = with_state(|s| style_attr_text(&s.page, node));
    let changed =
        with_state_mut(|s| inline_set_property(&mut s.page, node, &prop, &value, &priority));
    if changed {
        crate::observers::notify_attribute(node, "style", old);
    }
    sync_rule_from_style_node(vm, host, node);
    Ok(Value::UNDEFINED)
}

fn js_style_remove_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, computed) = style_target(vm, this)?;
    if computed {
        return Ok(intern_js_str(vm, ""));
    }
    let prop = normalize_css_prop_name(&arg_str(vm, args, 0));
    let old = with_state(|s| style_attr_text(&s.page, node));
    let removed = with_state_mut(|s| inline_remove_property(&mut s.page, node, &prop));
    sync_rule_from_style_node(vm, host, node);
    match removed {
        Some(value) => {
            crate::observers::notify_attribute(node, "style", old);
            Ok(intern_js_str(vm, &value))
        }
        None => Ok(intern_js_str(vm, "")),
    }
}

fn js_style_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    js_style_css_text_get(vm, host, this, args)
}

pub(super) fn install_style_decl_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, proto: ObjectId) {
    install_accessor(
        vm,
        host,
        proto,
        "cssText",
        Some(js_style_css_text_get),
        Some(js_style_css_text_set),
    );
    install_accessor(vm, host, proto, "length", Some(js_style_length_get), None);
    install_method(vm, host, proto, "item", js_style_item);
    install_method(
        vm,
        host,
        proto,
        "getPropertyValue",
        js_style_get_property_value,
    );
    install_method(
        vm,
        host,
        proto,
        "getPropertyPriority",
        js_style_get_property_priority,
    );
    install_method(vm, host, proto, "setProperty", js_style_set_property);
    install_method(vm, host, proto, "removeProperty", js_style_remove_property);
    install_method(vm, host, proto, "toString", js_style_to_string);
    install_ctor(
        vm,
        host,
        "CSSStyleDeclaration",
        proto,
        js_css_style_declaration_ctor,
    );
}
