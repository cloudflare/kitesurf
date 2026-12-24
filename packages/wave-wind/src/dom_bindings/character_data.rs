// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CharacterData, Text, Comment, DocumentType and ProcessingInstruction bindings.

use wave_dom::{NodeId, NodeKind};
use wind::error::{ErrorKind, JsError};
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;
use crate::state::{
    install_accessor, install_ctor, install_method, type_error, with_state, with_state_mut,
};
use crate::traits::{WaveCharacterData, WaveDocument};

use super::document_nodes::pi_target;
use super::helpers::{
    arg, arg_webidl_u32, ctor_illegal, ext_notify_character_data, get_internal,
    next_element_sibling_of, next_sibling_of, node_kind, parent_of, prev_element_sibling_of,
    prev_sibling_of, set_internal, str_of, str_value, this_node, throw_dom_exception, wrap_node,
    wrap_opt,
};
use super::install::DomProtos;
use super::mutation::{RelativeInsert, dom_insert_before, dom_remove_child, insert_relative};

pub(super) fn is_char_data_node(vm: &Vm, node: NodeId) -> bool {
    matches!(
        node_kind(vm, node),
        Some(NodeKind::Text | NodeKind::Comment | NodeKind::ProcessingInstruction)
    )
}

/// Current data of a ProcessingInstruction, preferring the mutable JS-side override.
pub(super) fn pi_data_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    node: NodeId,
) -> Value {
    if let Some(v) = get_internal(vm, host, this, "__ks_pi_data") {
        return v;
    }
    let text = with_state(|s| {
        s.page
            .doc
            .pi_info(node)
            .map(|info| info.data.clone())
            .unwrap_or_default()
    });
    str_value(vm, &text)
}

pub(super) fn value_to_utf16(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Vec<u16> {
    if let Some(sid) = value.as_string() {
        return vm.heap.strings.code_units(sid);
    }
    let text = str_of(vm, host, value);
    text.encode_utf16().collect()
}

pub(super) fn char_data_units(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    node: NodeId,
) -> Vec<u16> {
    if let Some(v) = get_internal(vm, host, this, "__ks_char_utf16")
        && let Some(sid) = v.as_string()
    {
        return vm.heap.strings.code_units(sid);
    }
    if node_kind(vm, node) == Some(NodeKind::ProcessingInstruction) {
        let value = pi_data_value(vm, host, this, node);
        return value_to_utf16(vm, host, value);
    }
    let text = with_state(|s| s.page.data(node).map(str::to_owned).unwrap_or_default());
    text.encode_utf16().collect()
}

pub(super) fn write_char_data_units(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    node: NodeId,
    units: &[u16],
) {
    if node_kind(vm, node) == Some(NodeKind::ProcessingInstruction) {
        let old = with_state(|s| s.page.doc.pi_info(node).map(|info| info.data.clone()));
        let value = Value::from_string(vm.heap.strings.intern_utf16(units));
        set_internal(vm, host, this, "__ks_pi_data", value);
        ext_notify_character_data(node, old);
        return;
    }
    let lossy = String::from_utf16_lossy(units);
    let old = with_state_mut(|s| {
        let old = s.page.data(node).map(str::to_owned);
        s.page.set_data(node, &lossy);
        old
    });
    let exact = if lossy.encode_utf16().eq(units.iter().copied()) {
        Value::UNDEFINED
    } else {
        Value::from_string(vm.heap.strings.intern_utf16(units))
    };
    set_internal(vm, host, this, "__ks_char_utf16", exact);
    ext_notify_character_data(node, old);
}

pub(super) fn char_data_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(v) = get_internal(vm, host, this, "__ks_char_utf16")
        && v.is_string()
    {
        return Ok(v);
    }
    if node_kind(vm, node) == Some(NodeKind::ProcessingInstruction) {
        return Ok(pi_data_value(vm, host, this, node));
    }
    let text = with_state(|s| s.page.data(node).map(str::to_owned).unwrap_or_default());
    Ok(str_value(vm, &text))
}

pub(super) fn char_data_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg(args, 0);
    let units = if value.is_null() {
        Vec::new()
    } else {
        value_to_utf16(vm, host, value)
    };
    write_char_data_units(vm, host, this, node, &units);
    Ok(Value::UNDEFINED)
}

pub(super) fn char_data_length(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let len = char_data_units(vm, host, this, node).len();
    Ok(Value::from_u32(len as u32))
}

pub(super) fn char_data_whole_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if node_kind(vm, node) != Some(NodeKind::Text) {
        let units = char_data_units(vm, host, this, node);
        return Ok(Value::from_string(vm.heap.strings.intern_utf16(&units)));
    }
    let mut start = node;
    while let Some(prev) = prev_sibling_of(vm, start) {
        if node_kind(vm, prev) == Some(NodeKind::Text) {
            start = prev;
        } else {
            break;
        }
    }
    let mut out: Vec<u16> = Vec::new();
    let mut cur = Some(start);
    while let Some(n) = cur {
        if node_kind(vm, n) != Some(NodeKind::Text) {
            break;
        }
        let val = wrap_node(vm, n);
        out.extend_from_slice(&char_data_units(vm, host, val, n));
        cur = next_sibling_of(vm, n);
    }
    Ok(Value::from_string(vm.heap.strings.intern_utf16(&out)))
}

pub(super) fn char_data_substring_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.len() < 2 {
        return Err(type_error("substringData requires 2 arguments"));
    }
    let node = this_node(vm, this)?;
    let offset = arg_webidl_u32(vm, host, args, 0) as usize;
    let count = arg_webidl_u32(vm, host, args, 1) as usize;
    let units = char_data_units(vm, host, this, node);
    if offset > units.len() {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "The offset is larger than the node's length.",
        ));
    }
    let end = offset.saturating_add(count).min(units.len());
    Ok(Value::from_string(
        vm.heap.strings.intern_utf16(&units[offset..end]),
    ))
}

pub(super) fn char_data_append_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error("appendData requires 1 argument"));
    }
    let node = this_node(vm, this)?;
    let mut units = char_data_units(vm, host, this, node);
    units.extend(value_to_utf16(vm, host, arg(args, 0)));
    write_char_data_units(vm, host, this, node, &units);
    Ok(Value::UNDEFINED)
}

pub(super) fn char_data_insert_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.len() < 2 {
        return Err(type_error("insertData requires 2 arguments"));
    }
    let node = this_node(vm, this)?;
    let offset = arg_webidl_u32(vm, host, args, 0) as usize;
    let mut units = char_data_units(vm, host, this, node);
    if offset > units.len() {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "The offset is larger than the node's length.",
        ));
    }
    let extra = value_to_utf16(vm, host, arg(args, 1));
    units.splice(offset..offset, extra);
    write_char_data_units(vm, host, this, node, &units);
    Ok(Value::UNDEFINED)
}

pub(super) fn char_data_delete_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.len() < 2 {
        return Err(type_error("deleteData requires 2 arguments"));
    }
    let node = this_node(vm, this)?;
    let offset = arg_webidl_u32(vm, host, args, 0) as usize;
    let count = arg_webidl_u32(vm, host, args, 1) as usize;
    let mut units = char_data_units(vm, host, this, node);
    if offset > units.len() {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "The offset is larger than the node's length.",
        ));
    }
    let end = offset.saturating_add(count).min(units.len());
    units.drain(offset..end);
    write_char_data_units(vm, host, this, node, &units);
    Ok(Value::UNDEFINED)
}

pub(super) fn char_data_replace_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.len() < 3 {
        return Err(type_error("replaceData requires 3 arguments"));
    }
    let node = this_node(vm, this)?;
    let offset = arg_webidl_u32(vm, host, args, 0) as usize;
    let count = arg_webidl_u32(vm, host, args, 1) as usize;
    let mut units = char_data_units(vm, host, this, node);
    if offset > units.len() {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "The offset is larger than the node's length.",
        ));
    }
    let end = offset.saturating_add(count).min(units.len());
    let extra = value_to_utf16(vm, host, arg(args, 2));
    units.splice(offset..end, extra);
    write_char_data_units(vm, host, this, node, &units);
    Ok(Value::UNDEFINED)
}

pub(super) fn char_data_split_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error("splitText requires 1 argument"));
    }
    let node = this_node(vm, this)?;
    if node_kind(vm, node) != Some(NodeKind::Text) {
        return Err(JsError::new(
            ErrorKind::Error,
            "splitText requires a Text node",
        ));
    }
    let offset = arg_webidl_u32(vm, host, args, 0) as usize;
    let units = char_data_units(vm, host, this, node);
    if offset > units.len() {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "The offset is larger than the node's length.",
        ));
    }
    let tail = units[offset..].to_vec();
    write_char_data_units(vm, host, this, node, &units[..offset]);
    let tail_lossy = String::from_utf16_lossy(&tail);
    let new_node = with_state_mut(|s| s.page.create_text_node(&tail_lossy));
    let new_val = wrap_node(vm, new_node);
    if !tail_lossy.encode_utf16().eq(tail.iter().copied()) {
        let exact = Value::from_string(vm.heap.strings.intern_utf16(&tail));
        set_internal(vm, host, new_val, "__ks_char_utf16", exact);
    }
    if let Some(parent) = parent_of(vm, node) {
        let reference = next_sibling_of(vm, node);
        dom_insert_before(vm, host, parent, new_node, reference)?;
    }
    Ok(new_val)
}

pub(super) fn char_data_remove(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(parent) = parent_of(vm, node) {
        dom_remove_child(vm, host, parent, node)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn char_data_before(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    insert_relative(vm, host, node, args, RelativeInsert::Before)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn char_data_after(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    insert_relative(vm, host, node, args, RelativeInsert::After)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn char_data_replace_with(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    insert_relative(vm, host, node, args, RelativeInsert::ReplaceWith)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn char_data_next_element_sibling(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(wrap_opt(vm, next_element_sibling_of(vm, node)))
}

pub(super) fn char_data_prev_element_sibling(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(wrap_opt(vm, prev_element_sibling_of(vm, node)))
}

pub(super) fn doctype_name(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let name = with_state(|s| {
        s.page
            .doc
            .doctype_info(node)
            .map(|d| d.name.clone())
            .unwrap_or_default()
    });
    Ok(str_value(vm, &name))
}

pub(super) fn doctype_public_id(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let id = with_state(|s| {
        s.page
            .doc
            .doctype_info(node)
            .map(|d| d.public_id.clone())
            .unwrap_or_default()
    });
    Ok(str_value(vm, &id))
}

pub(super) fn doctype_system_id(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let id = with_state(|s| {
        s.page
            .doc
            .doctype_info(node)
            .map(|d| d.system_id.clone())
            .unwrap_or_default()
    });
    Ok(str_value(vm, &id))
}

pub(super) fn text_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let data = match args.first() {
        Some(v) if !v.is_undefined() => str_of(vm, host, *v),
        _ => String::new(),
    };
    let node = with_state_mut(|s| s.page.create_text_node(&data));
    Ok(wrap_node(vm, node))
}

pub(super) fn comment_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let data = match args.first() {
        Some(v) if !v.is_undefined() => str_of(vm, host, *v),
        _ => String::new(),
    };
    let node = with_state_mut(|s| s.page.create_comment(&data));
    Ok(wrap_node(vm, node))
}

pub(super) fn install_character_data_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    protos: &DomProtos,
) {
    // ---- CharacterData / Text / Comment / DocumentType ----
    install_ctor(
        vm,
        host,
        "CharacterData",
        protos.character_data,
        ctor_illegal,
    );
    install_accessor(
        vm,
        host,
        protos.character_data,
        "data",
        Some(char_data_get),
        Some(char_data_set),
    );
    install_accessor(
        vm,
        host,
        protos.character_data,
        "length",
        Some(char_data_length),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.character_data,
        "wholeText",
        Some(char_data_whole_text),
        None,
    );
    install_method(
        vm,
        host,
        protos.character_data,
        "substringData",
        char_data_substring_data,
    );
    install_method(
        vm,
        host,
        protos.character_data,
        "appendData",
        char_data_append_data,
    );
    install_method(
        vm,
        host,
        protos.character_data,
        "insertData",
        char_data_insert_data,
    );
    install_method(
        vm,
        host,
        protos.character_data,
        "deleteData",
        char_data_delete_data,
    );
    install_method(
        vm,
        host,
        protos.character_data,
        "replaceData",
        char_data_replace_data,
    );
    install_method(
        vm,
        host,
        protos.character_data,
        "splitText",
        char_data_split_text,
    );
    install_method(vm, host, protos.character_data, "remove", char_data_remove);
    install_method(vm, host, protos.character_data, "before", char_data_before);
    install_method(vm, host, protos.character_data, "after", char_data_after);
    install_method(
        vm,
        host,
        protos.character_data,
        "replaceWith",
        char_data_replace_with,
    );
    install_accessor(
        vm,
        host,
        protos.character_data,
        "nextElementSibling",
        Some(char_data_next_element_sibling),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.character_data,
        "previousElementSibling",
        Some(char_data_prev_element_sibling),
        None,
    );

    install_ctor(vm, host, "Text", protos.text, text_ctor);
    install_ctor(vm, host, "CDATASection", protos.cdata_section, ctor_illegal);
    install_ctor(vm, host, "Comment", protos.comment, comment_ctor);
    install_ctor(
        vm,
        host,
        "ProcessingInstruction",
        protos.processing_instruction,
        ctor_illegal,
    );
    install_accessor(
        vm,
        host,
        protos.processing_instruction,
        "target",
        Some(pi_target),
        None,
    );
    install_ctor(vm, host, "DocumentType", protos.document_type, ctor_illegal);
    install_accessor(
        vm,
        host,
        protos.document_type,
        "name",
        Some(doctype_name),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.document_type,
        "publicId",
        Some(doctype_public_id),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.document_type,
        "systemId",
        Some(doctype_system_id),
        None,
    );
    install_method(vm, host, protos.document_type, "remove", char_data_remove);
    install_method(vm, host, protos.document_type, "before", char_data_before);
    install_method(vm, host, protos.document_type, "after", char_data_after);
    install_method(
        vm,
        host,
        protos.document_type,
        "replaceWith",
        char_data_replace_with,
    );
}
