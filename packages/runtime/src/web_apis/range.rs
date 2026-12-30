// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Range types, bounds, live-range tracking and `Range` construction.

use wave_dom::{NodeId, NodeKind};
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, get_element, set_element};

use crate::state::{WaveWindState, make_js_array, type_error, with_state, with_state_mut};
use crate::traits::{WaveDocument, WaveNode};

use super::helpers::{
    arg, array_len, define_hidden, get_hidden, get_hidden_usize, get_prop_named,
    new_object_with_proto, node_child_index, proto_of_global, registry_get, registry_set,
    set_hidden, value_to_number, wrap_node_value,
};
use super::dom_exception::throw_dom_exception;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RangeNode {
    Node(NodeId),
    Attr(ObjectId),
}

pub(super) fn range_node_value(vm: &mut Vm, node: RangeNode) -> Value {
    match node {
        RangeNode::Node(n) => wrap_node_value(vm, n),
        RangeNode::Attr(id) => Value::from_object(id),
    }
}

pub(super) fn unwrap_range_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<RangeNode, JsError> {
    if let Some(node) = WaveWindState::unwrap_node(vm, value) {
        return Ok(RangeNode::Node(node));
    }
    if let Some(id) = value.as_object()
        && let Ok(nt) = get_prop_named(vm, host, value, "nodeType")
        && (nt.as_i32() == Some(2) || nt.as_f64() == Some(2.0))
    {
        return Ok(RangeNode::Attr(id));
    }
    Err(type_error("Parameter is not of type Node"))
}

pub(super) fn get_hidden_range_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    key: &str,
) -> Result<RangeNode, JsError> {
    let value = get_hidden(vm, host, obj, key)?;
    if let Some(i) = value.as_i32() {
        return NodeId::from_raw(i as u32)
            .map(RangeNode::Node)
            .ok_or_else(|| type_error("Invalid node"));
    }
    if let Some(f) = value.as_f64() {
        return NodeId::from_raw(f as u32)
            .map(RangeNode::Node)
            .ok_or_else(|| type_error("Invalid node"));
    }
    if let Some(id) = value.as_object() {
        return Ok(RangeNode::Attr(id));
    }
    Err(type_error("Illegal invocation"))
}

pub(super) fn set_hidden_range_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    key: &str,
    node: RangeNode,
) -> Result<(), JsError> {
    let value = match node {
        RangeNode::Node(n) => Value::from_u32(n.raw()),
        RangeNode::Attr(id) => Value::from_object(id),
    };
    set_hidden(vm, host, obj, key, value)
}

pub(super) fn range_bounds(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<(RangeNode, usize, RangeNode, usize), JsError> {
    let sc = get_hidden_range_node(vm, host, obj, "__ks_start_container")?;
    let so = get_hidden_usize(vm, host, obj, "__ks_start_offset")?;
    let ec = get_hidden_range_node(vm, host, obj, "__ks_end_container")?;
    let eo = get_hidden_usize(vm, host, obj, "__ks_end_offset")?;
    Ok((sc, so, ec, eo))
}

pub(super) fn range_node_type(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: RangeNode) -> u16 {
    match node {
        RangeNode::Node(n) => with_state(|s| s.page.node_type(n)),
        RangeNode::Attr(id) => {
            if let Ok(nt) = get_prop_named(vm, host, Value::from_object(id), "nodeType")
                && let Some(i) = nt.as_i32()
            {
                i as u16
            } else {
                2
            }
        }
    }
}

pub(super) fn is_char_data_type(ty: u16) -> bool {
    matches!(ty, 3 | 4 | 7 | 8)
}

pub(super) fn is_shadow_root_node(page: &crate::traits::WavePage, node: NodeId) -> bool {
    matches!(
        page.doc.links(node).map(|l| l.kind),
        Some(NodeKind::ShadowRoot)
    )
}

/// Light-tree parent: a ShadowRoot is a tree root, never a child of its host.
pub(super) fn light_parent_node(page: &crate::traits::WavePage, node: NodeId) -> Option<NodeId> {
    if is_shadow_root_node(page, node) {
        return None;
    }
    page.parent_node(node)
}

pub(super) fn light_root_node(page: &crate::traits::WavePage, node: NodeId) -> NodeId {
    let mut cur = node;
    while let Some(parent) = light_parent_node(page, cur) {
        cur = parent;
    }
    cur
}

pub(super) fn light_is_inclusive_ancestor(
    page: &crate::traits::WavePage,
    ancestor: NodeId,
    node: NodeId,
) -> bool {
    let mut cur = Some(node);
    while let Some(n) = cur {
        if n == ancestor {
            return true;
        }
        cur = light_parent_node(page, n);
    }
    false
}

pub(super) fn light_child_under(
    page: &crate::traits::WavePage,
    ancestor: NodeId,
    descendant: NodeId,
) -> Option<NodeId> {
    let mut cur = descendant;
    while let Some(parent) = light_parent_node(page, cur) {
        if parent == ancestor {
            return Some(cur);
        }
        cur = parent;
    }
    None
}

pub(super) fn light_node_index(page: &crate::traits::WavePage, node: NodeId) -> usize {
    light_parent_node(page, node)
        .map(|p| node_child_index(page, p, node))
        .unwrap_or(0)
}

pub(super) fn compare_node_points(
    page: &crate::traits::WavePage,
    a_node: NodeId,
    a_off: usize,
    b_node: NodeId,
    b_off: usize,
) -> i32 {
    if a_node == b_node {
        return match a_off.cmp(&b_off) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        };
    }
    if light_is_inclusive_ancestor(page, a_node, b_node) {
        if let Some(child) = light_child_under(page, a_node, b_node) {
            let idx = node_child_index(page, a_node, child);
            if a_off <= idx { -1 } else { 1 }
        } else {
            -1
        }
    } else if light_is_inclusive_ancestor(page, b_node, a_node) {
        if let Some(child) = light_child_under(page, b_node, a_node) {
            let idx = node_child_index(page, b_node, child);
            if b_off <= idx { 1 } else { -1 }
        } else {
            1
        }
    } else {
        let mut ancestors = Vec::new();
        let mut cur = Some(a_node);
        while let Some(n) = cur {
            ancestors.push(n);
            cur = light_parent_node(page, n);
        }
        let mut common = None;
        let mut cur = Some(b_node);
        while let Some(n) = cur {
            if ancestors.contains(&n) {
                common = Some(n);
                break;
            }
            cur = light_parent_node(page, n);
        }
        if let Some(common) = common
            && let Some(ca) = light_child_under(page, common, a_node)
            && let Some(cb) = light_child_under(page, common, b_node)
        {
            let ia = node_child_index(page, common, ca);
            let ib = node_child_index(page, common, cb);
            return match ia.cmp(&ib) {
                std::cmp::Ordering::Less => -1,
                std::cmp::Ordering::Equal => 0,
                std::cmp::Ordering::Greater => 1,
            };
        }
        let ra = light_root_node(page, a_node);
        let rb = light_root_node(page, b_node);
        match ra.raw().cmp(&rb.raw()) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        }
    }
}

pub(super) fn range_node_length(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: RangeNode,
) -> Result<usize, JsError> {
    let _ = (vm, host);
    match node {
        RangeNode::Attr(_) => Ok(0),
        RangeNode::Node(n) => Ok(with_state(|s| range_node_length_light(&s.page, n))),
    }
}

pub(super) fn range_node_length_light(page: &crate::traits::WavePage, node: NodeId) -> usize {
    if is_char_data_type(page.node_type(node)) {
        range_char_data_len(page, node)
    } else {
        page.child_nodes(node).len()
    }
}

pub(super) fn range_node_text(page: &crate::traits::WavePage, node: NodeId) -> String {
    if page.node_type(node) == 7 {
        page.doc
            .pi_info(node)
            .map(|info| info.data.clone())
            .unwrap_or_default()
    } else {
        page.text_content(node)
    }
}

pub(super) fn range_char_data_len(page: &crate::traits::WavePage, node: NodeId) -> usize {
    range_node_text(page, node).encode_utf16().count()
}

pub(super) fn range_node_parent(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    node: RangeNode,
) -> Option<RangeNode> {
    match node {
        RangeNode::Attr(_) => None,
        RangeNode::Node(n) => with_state(|s| light_parent_node(&s.page, n)).map(RangeNode::Node),
    }
}

pub(super) fn range_node_index(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    node: RangeNode,
) -> usize {
    match node {
        RangeNode::Attr(_) => 0,
        RangeNode::Node(n) => with_state(|s| light_node_index(&s.page, n)),
    }
}

pub(super) fn range_nodes_same_root(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    a: RangeNode,
    b: RangeNode,
) -> bool {
    match (a, b) {
        (RangeNode::Attr(x), RangeNode::Attr(y)) => x == y,
        (RangeNode::Node(x), RangeNode::Node(y)) => {
            with_state(|s| light_root_node(&s.page, x) == light_root_node(&s.page, y))
        }
        _ => {
            let _ = (vm, host);
            false
        }
    }
}

pub(super) fn range_common_ancestor_light(
    page: &crate::traits::WavePage,
    start: NodeId,
    end: NodeId,
) -> Option<NodeId> {
    let mut container = start;
    loop {
        if light_is_inclusive_ancestor(page, container, end) {
            return Some(container);
        }
        container = light_parent_node(page, container)?;
    }
}

pub(super) fn range_compare_points(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    a: RangeNode,
    a_off: usize,
    b: RangeNode,
    b_off: usize,
) -> i32 {
    let _ = (vm, host);
    match (a, b) {
        (RangeNode::Attr(x), RangeNode::Attr(y)) => {
            if x == y {
                match a_off.cmp(&b_off) {
                    std::cmp::Ordering::Less => -1,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 1,
                }
            } else if x.raw() < y.raw() {
                -1
            } else {
                1
            }
        }
        (RangeNode::Attr(_), _) => -1,
        (_, RangeNode::Attr(_)) => 1,
        (RangeNode::Node(an), RangeNode::Node(bn)) => {
            with_state(|s| compare_node_points(&s.page, an, a_off, bn, b_off))
        }
    }
}

pub(super) fn webidl_unsigned_long(n: f64) -> u32 {
    if n.is_nan() || n.is_infinite() || n == 0.0 {
        return 0;
    }
    n.trunc().rem_euclid(4294967296.0) as u32
}

pub(super) fn webidl_unsigned_short(n: f64) -> u16 {
    if n.is_nan() || n.is_infinite() || n == 0.0 {
        return 0;
    }
    n.trunc().rem_euclid(65536.0) as u16
}

pub(super) fn range_arg_offset(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> usize {
    let n = value_to_number(vm, host, arg(args, index)).unwrap_or(0.0);
    webidl_unsigned_long(n) as usize
}

pub(super) fn range_set_boundary(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    node: RangeNode,
    offset: usize,
    is_start: bool,
) -> Result<(), JsError> {
    if range_node_type(vm, host, node) == 10 {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidNodeTypeError",
            "Range boundary point cannot be a doctype.",
        ));
    }
    let len = range_node_length(vm, host, node)?;
    if offset > len {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "Range boundary offset exceeds node length.",
        ));
    }
    let (sc, so, ec, eo) = range_bounds(vm, host, obj)?;
    if is_start {
        if !range_nodes_same_root(vm, host, sc, node)
            || range_compare_points(vm, host, node, offset, ec, eo) > 0
        {
            set_hidden_range_node(vm, host, obj, "__ks_end_container", node)?;
            set_hidden(
                vm,
                host,
                obj,
                "__ks_end_offset",
                Value::from_u32(offset as u32),
            )?;
        }
        set_hidden_range_node(vm, host, obj, "__ks_start_container", node)?;
        set_hidden(
            vm,
            host,
            obj,
            "__ks_start_offset",
            Value::from_u32(offset as u32),
        )?;
    } else {
        if !range_nodes_same_root(vm, host, sc, node)
            || range_compare_points(vm, host, node, offset, sc, so) < 0
        {
            set_hidden_range_node(vm, host, obj, "__ks_start_container", node)?;
            set_hidden(
                vm,
                host,
                obj,
                "__ks_start_offset",
                Value::from_u32(offset as u32),
            )?;
        }
        set_hidden_range_node(vm, host, obj, "__ks_end_container", node)?;
        set_hidden(
            vm,
            host,
            obj,
            "__ks_end_offset",
            Value::from_u32(offset as u32),
        )?;
    }
    Ok(())
}

pub(super) fn range_live_register(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, range: ObjectId) {
    if let Ok(existing) = registry_get(vm, host, "liveRanges")
        && existing.is_object()
    {
        let len = array_len(vm, host, existing);
        let _ = set_element(
            vm,
            host,
            existing,
            Value::from_i32(len as i32),
            Value::from_object(range),
            false,
        );
        return;
    }
    let value = Value::from_object(range);
    let array = make_js_array(vm, host, &[value], None);
    let _ = registry_set(vm, host, "liveRanges", array);
}

pub(super) fn set_range_live_bounds(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    range_obj: ObjectId,
    start: (RangeNode, usize),
    end: (RangeNode, usize),
) {
    let _ = set_hidden_range_node(vm, host, range_obj, "__ks_start_container", start.0);
    let _ = set_hidden(
        vm,
        host,
        range_obj,
        "__ks_start_offset",
        Value::from_u32(start.1 as u32),
    );
    let _ = set_hidden_range_node(vm, host, range_obj, "__ks_end_container", end.0);
    let _ = set_hidden(
        vm,
        host,
        range_obj,
        "__ks_end_offset",
        Value::from_u32(end.1 as u32),
    );
}

pub(super) fn range_live_remove_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    removed: NodeId,
    parent: NodeId,
    index: usize,
) {
    let Ok(ranges_val) = registry_get(vm, host, "liveRanges") else {
        return;
    };
    if !ranges_val.is_object() {
        return;
    }
    let len = array_len(vm, host, ranges_val);
    for i in 0..len {
        let Ok(range_val) = get_element(vm, host, ranges_val, Value::from_i32(i as i32)) else {
            continue;
        };
        let Some(range_obj) = range_val.as_object() else {
            continue;
        };
        let Ok((sc, so, ec, eo)) = range_bounds(vm, host, range_obj) else {
            continue;
        };
        let mut start = (sc, so);
        let mut end = (ec, eo);
        let start_desc = matches!(sc, RangeNode::Node(n)
            if with_state(|s| light_is_inclusive_ancestor(&s.page, removed, n)));
        let end_desc = matches!(ec, RangeNode::Node(n)
            if with_state(|s| light_is_inclusive_ancestor(&s.page, removed, n)));
        if start_desc {
            start = (RangeNode::Node(parent), index);
        } else if matches!(sc, RangeNode::Node(n) if n == parent) && so > index {
            start.1 = so - 1;
        }
        if end_desc {
            end = (RangeNode::Node(parent), index);
        } else if matches!(ec, RangeNode::Node(n) if n == parent) && eo > index {
            end.1 = eo - 1;
        }
        if start != (sc, so) || end != (ec, eo) {
            set_range_live_bounds(vm, host, range_obj, start, end);
        }
    }
}

pub(super) fn range_live_pre_remove(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, removed: NodeId) {
    let (parent, index) = with_state(|s| {
        let parent = light_parent_node(&s.page, removed);
        let index = parent
            .map(|p| node_child_index(&s.page, p, removed))
            .unwrap_or(0);
        (parent, index)
    });
    let Some(parent) = parent else {
        return;
    };
    range_live_remove_node(vm, host, removed, parent, index);
}

pub(super) fn range_live_insert_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    parent: NodeId,
    index: usize,
) {
    let Ok(ranges_val) = registry_get(vm, host, "liveRanges") else {
        return;
    };
    if !ranges_val.is_object() {
        return;
    }
    let len = array_len(vm, host, ranges_val);
    for i in 0..len {
        let Ok(range_val) = get_element(vm, host, ranges_val, Value::from_i32(i as i32)) else {
            continue;
        };
        let Some(range_obj) = range_val.as_object() else {
            continue;
        };
        let Ok((sc, so, ec, eo)) = range_bounds(vm, host, range_obj) else {
            continue;
        };
        let mut start = (sc, so);
        let mut end = (ec, eo);
        if matches!(sc, RangeNode::Node(n) if n == parent) && so > index {
            start.1 = so + 1;
        }
        if matches!(ec, RangeNode::Node(n) if n == parent) && eo > index {
            end.1 = eo + 1;
        }
        if start != (sc, so) || end != (ec, eo) {
            set_range_live_bounds(vm, host, range_obj, start, end);
        }
    }
}

pub(super) fn range_live_split_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    old_node: NodeId,
    old_len: usize,
    offset: usize,
    parent_info: Option<(NodeId, usize)>,
    new_node: NodeId,
) {
    let Ok(ranges_val) = registry_get(vm, host, "liveRanges") else {
        return;
    };
    if !ranges_val.is_object() {
        return;
    }
    let len = array_len(vm, host, ranges_val);
    for i in 0..len {
        let Ok(range_val) = get_element(vm, host, ranges_val, Value::from_i32(i as i32)) else {
            continue;
        };
        let Some(range_obj) = range_val.as_object() else {
            continue;
        };
        let Ok((sc, so, ec, eo)) = range_bounds(vm, host, range_obj) else {
            continue;
        };
        let mut start = (sc, so);
        let mut end = (ec, eo);
        if let Some((parent, old_index)) = parent_info {
            if matches!(sc, RangeNode::Node(n) if n == old_node) && so > offset {
                start = (RangeNode::Node(new_node), so - offset);
            } else if matches!(sc, RangeNode::Node(n) if n == parent) && so > old_index {
                start.1 = so + 1;
            }
            if matches!(ec, RangeNode::Node(n) if n == old_node) && eo > offset {
                end = (RangeNode::Node(new_node), eo - offset);
            } else if matches!(ec, RangeNode::Node(n) if n == parent) && eo > old_index {
                end.1 = eo + 1;
            }
        } else {
            if matches!(sc, RangeNode::Node(n) if n == old_node) && so > offset && so <= old_len {
                start.1 = offset;
            }
            if matches!(ec, RangeNode::Node(n) if n == old_node) && eo > offset && eo <= old_len {
                end.1 = offset;
            }
        }
        if start != (sc, so) || end != (ec, eo) {
            set_range_live_bounds(vm, host, range_obj, start, end);
        }
    }
}

pub(super) fn create_range_impl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
) -> Result<ObjectId, JsError> {
    let proto = match with_state(|s| s.protos.range) {
        Some(p) => Some(p),
        None => {
            let p = proto_of_global(vm, host, "Range")?;
            with_state_mut(|s| s.protos.range = p);
            p
        }
    };
    let root = with_state(|s| s.page.document_root());
    let obj = new_object_with_proto(vm, proto);
    define_hidden(
        vm,
        host,
        obj,
        "__ks_start_container",
        Value::from_u32(root.raw()),
    );
    define_hidden(vm, host, obj, "__ks_start_offset", Value::from_i32(0));
    define_hidden(
        vm,
        host,
        obj,
        "__ks_end_container",
        Value::from_u32(root.raw()),
    );
    define_hidden(vm, host, obj, "__ks_end_offset", Value::from_i32(0));
    range_live_register(vm, host, obj);
    Ok(obj)
}

pub fn create_range(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Value {
    match create_range_impl(vm, host) {
        Ok(id) => Value::from_object(id),
        Err(_) => Value::NULL,
    }
}
