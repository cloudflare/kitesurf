// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Range` text extraction, cloning, mutation and live data replacement.

use wave_dom::NodeId;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, get_element};

use crate::state::{with_state, with_state_mut};
use crate::traits::{WaveCharacterData, WaveDocument, WaveNode};

use super::helpers::{
    array_len, get_hidden, node_child_index, registry_get, set_hidden, str_value, this_obj,
    to_bool, wrap_node_value,
};
use super::event_overrides::run_node_pre_remove;
use super::range::{
    RangeNode, compare_node_points, is_char_data_type, light_child_under,
    light_is_inclusive_ancestor, light_parent_node, light_root_node, range_bounds,
    range_char_data_len, range_common_ancestor_light, range_node_length_light, range_node_text,
    set_hidden_range_node,
};
use super::dom_exception::throw_dom_exception;

pub(super) fn slice_units(text: &str, start: usize, end: Option<usize>) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    let end = end.unwrap_or(units.len()).min(units.len());
    if start >= end {
        return String::new();
    }
    String::from_utf16_lossy(&units[start..end])
}

pub(super) fn collect_contained_text(
    page: &crate::traits::WavePage,
    node: NodeId,
    sc: NodeId,
    so: usize,
    ec: NodeId,
    eo: usize,
    out: &mut String,
) {
    if page.node_type(node) == 3 {
        let data = range_node_text(page, node);
        let len = data.encode_utf16().count();
        if compare_node_points(page, node, 0, sc, so) > 0
            && compare_node_points(page, node, len, ec, eo) < 0
        {
            out.push_str(&data);
        }
        return;
    }
    for k in page.child_nodes(node) {
        collect_contained_text(page, k, sc, so, ec, eo, out);
    }
}

pub(super) fn range_text_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<String, JsError> {
    let (sc, so, ec, eo) = range_bounds(vm, host, obj)?;
    let text = match (sc, ec) {
        (RangeNode::Node(sn), RangeNode::Node(en)) => with_state(|s| {
            let page = &s.page;
            if sn == en && page.node_type(sn) == 3 {
                let data = range_node_text(page, sn);
                return slice_units(&data, so, Some(eo));
            }
            let mut out = String::new();
            if page.node_type(sn) == 3 {
                let data = range_node_text(page, sn);
                out.push_str(&slice_units(&data, so, None));
            }
            let root = light_root_node(page, sn);
            collect_contained_text(page, root, sn, so, en, eo, &mut out);
            if page.node_type(en) == 3 {
                let data = range_node_text(page, en);
                out.push_str(&slice_units(&data, 0, Some(eo)));
            }
            out
        }),
        _ => String::new(),
    };
    Ok(text)
}

pub(super) fn range_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let text = range_text_value(vm, host, obj)?;
    Ok(str_value(vm, &text))
}

pub(super) fn range_clone_part(
    page: &mut crate::traits::WavePage,
    node: NodeId,
    offset: usize,
    count: usize,
) -> NodeId {
    let data = range_node_text(page, node);
    let sub = slice_units(&data, offset, Some(offset.saturating_add(count)));
    match page.node_type(node) {
        8 => page.create_comment(&sub),
        _ => page.create_text_node(&sub),
    }
}

pub(super) fn range_node_contained(
    page: &crate::traits::WavePage,
    node: NodeId,
    sc: NodeId,
    so: usize,
    ec: NodeId,
    eo: usize,
) -> bool {
    if light_root_node(page, node) != light_root_node(page, sc) {
        return false;
    }
    let len = range_node_length_light(page, node);
    compare_node_points(page, node, 0, sc, so) > 0
        && compare_node_points(page, node, len, ec, eo) < 0
}

pub(super) fn range_host_clonable(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) -> bool {
    let value = with_state_mut(|s| s.wrap_node(vm, node));
    if let Some(obj) = value.as_object() {
        get_hidden(vm, host, obj, "__ks_clonableShadow")
            .map(|v| to_bool(vm, v))
            .unwrap_or(false)
    } else {
        false
    }
}

pub(super) fn mark_range_host_clonable(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) {
    let value = with_state_mut(|s| s.wrap_node(vm, node));
    if let Some(obj) = value.as_object() {
        let _ = set_hidden(vm, host, obj, "__ks_clonableShadow", Value::TRUE);
    }
}

pub(super) fn range_clone_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    deep: bool,
) -> NodeId {
    let clone = with_state_mut(|s| s.page.clone_node(node, false));
    if deep {
        let kids = with_state(|s| s.page.child_nodes(node));
        for k in kids {
            let cloned = range_clone_node(vm, host, k, true);
            with_state_mut(|s| {
                s.page.append_child(clone, cloned);
            });
        }
    }
    copy_range_clonable_shadow(vm, host, node, clone);
    clone
}

pub(super) fn copy_range_clonable_shadow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: NodeId,
    dest: NodeId,
) {
    let source_shadow = with_state(|s| {
        let shadow = s.page.doc.element(source).and_then(|el| el.shadow_root())?;
        let mode = s.page.doc.shadow_root_data(shadow).map(|d| d.mode)?;
        Some((shadow, mode))
    });
    let Some((source_shadow, mode)) = source_shadow else {
        return;
    };
    if !range_host_clonable(vm, host, source) {
        return;
    }
    if with_state(|s| {
        s.page
            .doc
            .element(dest)
            .and_then(|el| el.shadow_root())
            .is_some()
    }) {
        return;
    }
    let Some(new_shadow) = with_state_mut(|s| s.page.doc.attach_shadow(dest, mode)) else {
        return;
    };
    mark_range_host_clonable(vm, host, dest);
    let kids = with_state(|s| s.page.child_nodes(source_shadow));
    for k in kids {
        let cloned = range_clone_node(vm, host, k, true);
        with_state_mut(|s| {
            s.page.append_child(new_shadow, cloned);
        });
    }
}

pub(super) fn range_append_fragment_child(frag: NodeId, child: NodeId) {
    with_state_mut(|s| {
        s.page.append_child(frag, child);
    });
}

pub(super) fn range_clone_into(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    frag: NodeId,
    sc: NodeId,
    so: usize,
    ec: NodeId,
    eo: usize,
) -> Result<(), JsError> {
    if sc == ec && so == eo {
        return Ok(());
    }
    let (sc_ty, ec_ty) = with_state(|s| (s.page.node_type(sc), s.page.node_type(ec)));
    if sc == ec && is_char_data_type(sc_ty) {
        let clone =
            with_state_mut(|s| range_clone_part(&mut s.page, sc, so, eo.saturating_sub(so)));
        range_append_fragment_child(frag, clone);
        return Ok(());
    }
    let _ = ec_ty;
    let Some(common) = with_state(|s| range_common_ancestor_light(&s.page, sc, ec)) else {
        return Ok(());
    };
    let (first_partial, last_partial, contained) = with_state(|s| {
        let page = &s.page;
        let first = if !light_is_inclusive_ancestor(page, sc, ec) {
            light_child_under(page, common, sc)
        } else {
            None
        };
        let last = if !light_is_inclusive_ancestor(page, ec, sc) {
            light_child_under(page, common, ec)
        } else {
            None
        };
        let mut contained = Vec::new();
        for child in page.child_nodes(common) {
            if range_node_contained(page, child, sc, so, ec, eo) {
                contained.push(child);
            }
        }
        (first, last, contained)
    });
    for &c in &contained {
        if with_state(|s| s.page.node_type(c)) == 10 {
            return Err(throw_dom_exception(
                vm,
                host,
                "HierarchyRequestError",
                "A doctype cannot be cloned.",
            ));
        }
    }
    if let Some(fp) = first_partial {
        let fp_ty = with_state(|s| s.page.node_type(fp));
        if is_char_data_type(fp_ty) {
            let len = with_state(|s| range_char_data_len(&s.page, sc));
            let clone =
                with_state_mut(|s| range_clone_part(&mut s.page, sc, so, len.saturating_sub(so)));
            range_append_fragment_child(frag, clone);
        } else {
            let clone = range_clone_node(vm, host, fp, false);
            range_append_fragment_child(frag, clone);
            let fp_len = with_state(|s| range_node_length_light(&s.page, fp));
            range_clone_into(vm, host, clone, sc, so, fp, fp_len)?;
        }
    }
    for c in contained {
        let clone = range_clone_node(vm, host, c, true);
        range_append_fragment_child(frag, clone);
    }
    if let Some(lp) = last_partial {
        let lp_ty = with_state(|s| s.page.node_type(lp));
        if is_char_data_type(lp_ty) {
            let clone = with_state_mut(|s| range_clone_part(&mut s.page, ec, 0, eo));
            range_append_fragment_child(frag, clone);
        } else {
            let clone = range_clone_node(vm, host, lp, false);
            range_append_fragment_child(frag, clone);
            range_clone_into(vm, host, clone, lp, 0, ec, eo)?;
        }
    }
    Ok(())
}

pub(super) fn range_clone_contents(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let (sc, so, ec, eo) = range_bounds(vm, host, obj)?;
    let frag = with_state_mut(|s| s.page.create_document_fragment());
    if let (RangeNode::Node(sn), RangeNode::Node(en)) = (sc, ec) {
        range_clone_into(vm, host, frag, sn, so, en, eo)?;
    }
    Ok(wrap_node_value(vm, frag))
}

pub(super) fn range_extract_into(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    frag: NodeId,
    start: (NodeId, usize),
    end: (NodeId, usize),
    range_obj: Option<ObjectId>,
) -> Result<(), JsError> {
    let (sc, so) = start;
    let (ec, eo) = end;
    if sc == ec && so == eo {
        return Ok(());
    }
    let (sc_ty, ec_ty) = with_state(|s| (s.page.node_type(sc), s.page.node_type(ec)));
    if sc == ec && is_char_data_type(sc_ty) {
        let clone =
            with_state_mut(|s| range_clone_part(&mut s.page, sc, so, eo.saturating_sub(so)));
        range_append_fragment_child(frag, clone);
        range_replace_data(vm, host, sc, so, eo.saturating_sub(so), "")?;
        return Ok(());
    }
    let _ = ec_ty;
    let Some(common) = with_state(|s| range_common_ancestor_light(&s.page, sc, ec)) else {
        return Ok(());
    };
    let (first_partial, last_partial, contained) = with_state(|s| {
        let page = &s.page;
        let first = if !light_is_inclusive_ancestor(page, sc, ec) {
            light_child_under(page, common, sc)
        } else {
            None
        };
        let last = if !light_is_inclusive_ancestor(page, ec, sc) {
            light_child_under(page, common, ec)
        } else {
            None
        };
        let mut contained = Vec::new();
        for child in page.child_nodes(common) {
            if range_node_contained(page, child, sc, so, ec, eo) {
                contained.push(child);
            }
        }
        (first, last, contained)
    });
    for &c in &contained {
        if with_state(|s| s.page.node_type(c)) == 10 {
            return Err(throw_dom_exception(
                vm,
                host,
                "HierarchyRequestError",
                "A doctype cannot be extracted.",
            ));
        }
    }
    let (new_node, new_offset) = with_state(|s| {
        let page = &s.page;
        if light_is_inclusive_ancestor(page, sc, ec) {
            (sc, so)
        } else {
            let mut reference = sc;
            loop {
                match light_parent_node(page, reference) {
                    Some(p) if !light_is_inclusive_ancestor(page, p, ec) => reference = p,
                    Some(p) => {
                        let index = node_child_index(page, p, reference);
                        break (p, index + 1);
                    }
                    None => break (sc, so),
                }
            }
        }
    });
    if let Some(range_obj) = range_obj {
        set_hidden_range_node(
            vm,
            host,
            range_obj,
            "__ks_start_container",
            RangeNode::Node(new_node),
        )?;
        set_hidden(
            vm,
            host,
            range_obj,
            "__ks_start_offset",
            Value::from_u32(new_offset as u32),
        )?;
        set_hidden_range_node(
            vm,
            host,
            range_obj,
            "__ks_end_container",
            RangeNode::Node(new_node),
        )?;
        set_hidden(
            vm,
            host,
            range_obj,
            "__ks_end_offset",
            Value::from_u32(new_offset as u32),
        )?;
    }
    if let Some(fp) = first_partial {
        let fp_ty = with_state(|s| s.page.node_type(fp));
        if is_char_data_type(fp_ty) {
            let len = with_state(|s| range_char_data_len(&s.page, sc));
            let clone =
                with_state_mut(|s| range_clone_part(&mut s.page, sc, so, len.saturating_sub(so)));
            range_append_fragment_child(frag, clone);
            range_replace_data(vm, host, sc, so, len.saturating_sub(so), "")?;
        } else {
            let clone = range_clone_node(vm, host, fp, false);
            range_append_fragment_child(frag, clone);
            let fp_len = with_state(|s| range_node_length_light(&s.page, fp));
            range_extract_into(vm, host, clone, (sc, so), (fp, fp_len), None)?;
        }
    }
    for c in contained {
        run_node_pre_remove(vm, host, c);
        with_state_mut(|s| {
            s.page.append_child(frag, c);
        });
    }
    if let Some(lp) = last_partial {
        let lp_ty = with_state(|s| s.page.node_type(lp));
        if is_char_data_type(lp_ty) {
            let clone = with_state_mut(|s| range_clone_part(&mut s.page, ec, 0, eo));
            range_append_fragment_child(frag, clone);
            range_replace_data(vm, host, ec, 0, eo, "")?;
        } else {
            let clone = range_clone_node(vm, host, lp, false);
            range_append_fragment_child(frag, clone);
            range_extract_into(vm, host, clone, (lp, 0), (ec, eo), None)?;
        }
    }
    Ok(())
}

pub(super) fn range_extract_contents(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let (sc, so, ec, eo) = range_bounds(vm, host, obj)?;
    let frag = with_state_mut(|s| s.page.create_document_fragment());
    if let (RangeNode::Node(sn), RangeNode::Node(en)) = (sc, ec) {
        range_extract_into(vm, host, frag, (sn, so), (en, eo), Some(obj))?;
    }
    Ok(wrap_node_value(vm, frag))
}

pub(super) fn collect_nodes_to_remove(
    page: &crate::traits::WavePage,
    node: NodeId,
    sc: NodeId,
    so: usize,
    ec: NodeId,
    eo: usize,
    out: &mut Vec<NodeId>,
) {
    for child in page.child_nodes(node) {
        if range_node_contained(page, child, sc, so, ec, eo) {
            out.push(child);
        } else {
            collect_nodes_to_remove(page, child, sc, so, ec, eo, out);
        }
    }
}

pub(super) fn range_delete_bounds(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    sc: NodeId,
    so: usize,
    ec: NodeId,
    eo: usize,
    range_obj: Option<ObjectId>,
) -> Result<(), JsError> {
    if sc == ec && so == eo {
        return Ok(());
    }
    let (sc_ty, ec_ty) = with_state(|s| (s.page.node_type(sc), s.page.node_type(ec)));
    if sc == ec && is_char_data_type(sc_ty) {
        range_replace_data(vm, host, sc, so, eo.saturating_sub(so), "")?;
        return Ok(());
    }
    let Some(common) = with_state(|s| range_common_ancestor_light(&s.page, sc, ec)) else {
        return Ok(());
    };
    let mut nodes_to_remove = Vec::new();
    with_state(|s| {
        collect_nodes_to_remove(&s.page, common, sc, so, ec, eo, &mut nodes_to_remove);
    });
    let (new_node, new_offset) = with_state(|s| {
        let page = &s.page;
        if light_is_inclusive_ancestor(page, sc, ec) {
            (sc, so)
        } else {
            let mut reference = sc;
            loop {
                match light_parent_node(page, reference) {
                    Some(p) if !light_is_inclusive_ancestor(page, p, ec) => reference = p,
                    Some(p) => {
                        let index = node_child_index(page, p, reference);
                        break (p, index + 1);
                    }
                    None => break (sc, so),
                }
            }
        }
    });
    if let Some(range_obj) = range_obj {
        set_hidden_range_node(
            vm,
            host,
            range_obj,
            "__ks_start_container",
            RangeNode::Node(new_node),
        )?;
        set_hidden(
            vm,
            host,
            range_obj,
            "__ks_start_offset",
            Value::from_u32(new_offset as u32),
        )?;
        set_hidden_range_node(
            vm,
            host,
            range_obj,
            "__ks_end_container",
            RangeNode::Node(new_node),
        )?;
        set_hidden(
            vm,
            host,
            range_obj,
            "__ks_end_offset",
            Value::from_u32(new_offset as u32),
        )?;
    }
    if is_char_data_type(sc_ty) {
        let len = with_state(|s| range_char_data_len(&s.page, sc));
        range_replace_data(vm, host, sc, so, len.saturating_sub(so), "")?;
    }
    for node in nodes_to_remove {
        run_node_pre_remove(vm, host, node);
        let parent = with_state(|s| light_parent_node(&s.page, node));
        if let Some(parent) = parent {
            with_state_mut(|s| {
                s.page.remove_child(parent, node);
            });
        }
    }
    if is_char_data_type(ec_ty) {
        range_replace_data(vm, host, ec, 0, eo, "")?;
    }
    Ok(())
}

pub(super) fn range_delete_contents(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let (sc, so, ec, eo) = range_bounds(vm, host, obj)?;
    if let (RangeNode::Node(sn), RangeNode::Node(en)) = (sc, ec) {
        range_delete_bounds(vm, host, sn, so, en, eo, Some(obj))?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn adjust_data_offset(
    offset: usize,
    replace_at: usize,
    count: usize,
    new_len: usize,
) -> usize {
    if offset > replace_at && offset <= replace_at.saturating_add(count) {
        replace_at
    } else if offset > replace_at.saturating_add(count) {
        offset + new_len - count
    } else {
        offset
    }
}

pub(super) fn range_live_replace_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    replace_at: usize,
    count: usize,
    new_len: usize,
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
        let mut changed = false;
        if matches!(sc, RangeNode::Node(n) if n == node) {
            let adjusted = adjust_data_offset(so, replace_at, count, new_len);
            if adjusted != so {
                start.1 = adjusted;
                changed = true;
            }
        }
        if matches!(ec, RangeNode::Node(n) if n == node) {
            let adjusted = adjust_data_offset(eo, replace_at, count, new_len);
            if adjusted != eo {
                end.1 = adjusted;
                changed = true;
            }
        }
        if changed {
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
    }
}

pub(super) fn range_replace_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    replace_at: usize,
    count: usize,
    replacement: &str,
) -> Result<(), JsError> {
    let new_len = replacement.encode_utf16().count();
    range_live_replace_data(vm, host, node, replace_at, count, new_len);
    let new_data = with_state(|s| {
        let data = range_node_text(&s.page, node);
        let mut out = String::new();
        out.push_str(&slice_units(&data, 0, Some(replace_at)));
        out.push_str(replacement);
        out.push_str(&slice_units(&data, replace_at.saturating_add(count), None));
        out
    });
    with_state_mut(|s| {
        s.page.set_data(node, &new_data);
    });
    Ok(())
}
