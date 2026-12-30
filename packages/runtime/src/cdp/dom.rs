// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! DOM, runtime, page and CSS CDP handlers.

use std::cell::Cell;
use std::rc::Rc;

use markup5ever::LocalName;
use style::properties::{PropertyDeclarationId, PropertyId};
use wave_dom::flat_tree::flat_parent;
use wave_dom::{NodeId, Viewport};
use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use crate::events::TargetKey;
use crate::state::{
    StateGuard, WaveWindHost, WaveWindState, install_accessor, install_method, make_js_array,
    with_state, with_state_mut,
};
use crate::traits::{WaveDocument, WaveElement, WaveGeometry, WaveNode, WavePage};

use super::dispatch::{
    node_id_list, opt_bool, opt_f64, opt_i64, opt_str, optional_scope_node, raw_node_id_param,
    require_node, require_str,
};
use super::json::{CdpError, CdpResult, Json, json_obj};
use super::runtime::{format_remote_object, lookup_remote_object};

const COMPUTED_STYLE_PROPS: &[&str] = &[
    "display",
    "position",
    "visibility",
    "opacity",
    "color",
    "background-color",
    "background-image",
    "font-size",
    "font-weight",
    "font-style",
    "font-family",
    "line-height",
    "letter-spacing",
    "text-align",
    "text-transform",
    "white-space",
    "width",
    "height",
    "min-width",
    "min-height",
    "max-width",
    "max-height",
    "margin-top",
    "margin-right",
    "margin-bottom",
    "margin-left",
    "padding-top",
    "padding-right",
    "padding-bottom",
    "padding-left",
    "border-top-width",
    "border-right-width",
    "border-bottom-width",
    "border-left-width",
    "border-top-color",
    "border-right-color",
    "border-bottom-color",
    "border-left-color",
    "overflow-x",
    "overflow-y",
    "z-index",
    "box-sizing",
    "flex-direction",
    "align-items",
    "justify-content",
    "pointer-events",
    "cursor",
    "transform",
    "float",
    "clear",
    "direction",
    "top",
    "right",
    "bottom",
    "left",
];

thread_local! {
    static EMULATED_DARK: Cell<Option<bool>> = const { Cell::new(None) };
    static COMPAT_READY: Cell<bool> = const { Cell::new(false) };
}

const MATCH_MEDIA_PATCH: &str = r#"(function (g, ks) {
  var orig = g.matchMedia;
  if (typeof orig !== "function") return false;
  var re = /\(\s*prefers-color-scheme\s*:\s*(dark|light)\s*\)/gi;
  g.matchMedia = function (query) {
    var text = String(query == null ? "" : query);
    if (text.toLowerCase().indexOf("prefers-color-scheme") >= 0) {
      var dark = !!ks.darkScheme;
      text = text.replace(re, function (_, value) {
        var wantDark = String(value).toLowerCase() === "dark";
        var ok = wantDark === dark;
        return ok ? "(prefers-color-scheme: light)" : "(prefers-color-scheme: dark)";
      });
    }
    return orig.call(g, text);
  };
  return true;
})"#;

const COMPAT_SCRIPT: &str = r#"(function (g, ks) {
  var slotGet = ks.slotGet, slotSet = ks.slotSet, slotHas = ks.slotHas;
  function patchQuery(proto) {
    if (!proto || slotHas(proto, "__ks_compatPatched")) return;
    var origAll = proto.querySelectorAll;
    if (typeof origAll !== "function") return;
    slotSet(proto, "__ks_compatPatched", true);
    function inTemplate(node, scope) {
      var p = node && node.parentNode;
      while (p && p !== scope) {
        if (p.nodeType === 1 && String(p.localName || p.tagName || "").toLowerCase() === "template")
          return true;
        p = p.parentNode;
      }
      return false;
    }
    proto.querySelectorAll = function (selector) {
      var list = origAll.call(this, selector);
      var out = [];
      for (var i = 0; i < list.length; i++)
        if (!inTemplate(list[i], this)) out.push(list[i]);
      try {
        var protoOut = Object.getPrototypeOf(list);
        if (protoOut) Object.setPrototypeOf(out, protoOut);
      } catch (e) {}
      return out;
    };
    if (typeof proto.querySelector === "function") {
      proto.querySelector = function (selector) {
        var list = origAll.call(this, selector);
        for (var i = 0; i < list.length; i++)
          if (!inTemplate(list[i], this)) return list[i];
        return null;
      };
    }
  }
  try {
    patchQuery(g.Document && g.Document.prototype);
    patchQuery(g.Element && g.Element.prototype);
    patchQuery(g.DocumentFragment && g.DocumentFragment.prototype);
    patchQuery(g.ShadowRoot && g.ShadowRoot.prototype);
  } catch (e) {}
  function wrapBuiltins(b) {
    if (!b || typeof b.setTimeout !== "function" || slotHas(b, "__ksCompat")) return b;
    var origSet = b.setTimeout;
    var origClear = typeof b.clearTimeout === "function" ? b.clearTimeout : null;
    var tokens = {};
    var seq = 0;
    slotSet(b, "__ksCompat", true);
    b.setTimeout = function (fn, delay) {
      var ms = Number(delay) || 0;
      var ready = !g.document || g.document.readyState === "complete";
      if (typeof fn !== "function" || ms <= 1000 || !ready) return origSet.apply(null, arguments);
      var id = -(++seq);
      var steps = Math.max(1, Math.ceil(ms / 1000) * 8);
      var token = { cancelled: false, timer: 0, steps: steps, fn: fn, args: [] };
      for (var i = 2; i < arguments.length; i++) token.args.push(arguments[i]);
      tokens[id] = token;
      var step = function () {
        if (token.cancelled) return;
        token.steps -= 1;
        if (token.steps <= 0) {
          delete tokens[id];
          token.fn.apply(g, token.args);
        } else {
          token.timer = origSet(step, 1000);
        }
      };
      token.timer = origSet(step, 1000);
      return id;
    };
    b.clearTimeout = function (id) {
      var token = tokens[id];
      if (token) {
        token.cancelled = true;
        if (origClear && token.timer) origClear(token.timer);
        delete tokens[id];
        return;
      }
      if (origClear) origClear(id);
    };
    return b;
  }
  try {
    var current = g.builtins;
    var wrapped = wrapBuiltins(current);
    Object.defineProperty(g, "builtins", {
      configurable: true,
      enumerable: true,
      get: function () { return wrapped; },
      set: function (v) { wrapped = wrapBuiltins(v); },
    });
    if (wrapped !== current) g.builtins = wrapped;
  } catch (e) {
    try { if (g.builtins) wrapBuiltins(g.builtins); } catch (e2) {}
  }
})"#;

fn page_tag(page: &WavePage, node: NodeId) -> String {
    page.local_name(node)
        .map(|name| {
            let s: &str = name.as_ref();
            s.to_ascii_lowercase()
        })
        .unwrap_or_default()
}

fn tree_root(page: &WavePage, node: NodeId) -> NodeId {
    let mut cur = node;
    while let Some(parent) = page.parent_node(cur) {
        if page.node_type(parent) == 11 {
            return parent;
        }
        cur = parent;
    }
    cur
}

fn cdp_labelable(page: &WavePage, node: NodeId) -> bool {
    if page.node_type(node) != 1 {
        return false;
    }
    match page_tag(page, node).as_str() {
        "input" => !page
            .get_attribute(node, &LocalName::from("type"))
            .is_some_and(|(_, value)| value.trim().eq_ignore_ascii_case("hidden")),
        "button" | "select" | "textarea" | "meter" | "output" | "progress" => true,
        _ => false,
    }
}

fn cdp_first_labelable(page: &WavePage, parent: NodeId) -> Option<NodeId> {
    let mut stack = page.child_nodes(parent);
    stack.reverse();
    while let Some(node) = stack.pop() {
        if cdp_labelable(page, node) {
            return Some(node);
        }
        let children = page.child_nodes(node);
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
    None
}

fn cdp_label_control(page: &WavePage, label: NodeId) -> Option<NodeId> {
    if let Some((_, raw_for)) = page.get_attribute(label, &LocalName::from("for")) {
        let id = raw_for.trim();
        if id.is_empty() {
            return None;
        }
        let root = tree_root(page, label);
        return page
            .get_elements_by_tag_name(root, "*")
            .into_iter()
            .find(|&node| cdp_label_matches(page, node, label, id));
    }
    cdp_first_labelable(page, label)
}

fn cdp_label_matches(page: &WavePage, node: NodeId, label: NodeId, id: &str) -> bool {
    node != label
        && page
            .get_attribute(node, &LocalName::from("id"))
            .is_some_and(|(_, value)| value == id)
        && cdp_labelable(page, node)
}

fn compat_labels_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let Some(node) = WaveWindState::unwrap_node(vm, this) else {
        return Ok(Value::NULL);
    };
    let labels = with_state(|s| {
        let page = &s.page;
        let root = tree_root(page, node);
        page.get_elements_by_tag_name(root, "label")
            .into_iter()
            .filter(|&label| cdp_label_control(page, label) == Some(node))
            .collect::<Vec<_>>()
    });
    let items: Vec<Value> = labels
        .into_iter()
        .map(|label| with_state_mut(|s| s.wrap_node(vm, label)))
        .collect();
    Ok(make_js_array(vm, host, &items, None))
}

fn compat_label_control_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let Some(node) = WaveWindState::unwrap_node(vm, this) else {
        return Ok(Value::NULL);
    };
    let control = with_state(|s| cdp_label_control(&s.page, node));
    Ok(match control {
        Some(control) => with_state_mut(|s| s.wrap_node(vm, control)),
        None => Value::NULL,
    })
}

fn value_truthy(vm: &Vm, value: Value) -> bool {
    if let Some(b) = value.as_bool() {
        return b;
    }
    if value.is_nullish() {
        return false;
    }
    if let Some(n) = value.as_f64() {
        return n != 0.0 && !n.is_nan();
    }
    if let Some(sid) = value.as_string() {
        return vm.heap.string_len(sid) != 0;
    }
    true
}

fn compat_fieldset_disabled_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let Some(node) = WaveWindState::unwrap_node(vm, this) else {
        return Ok(Value::FALSE);
    };
    let disabled = with_state(|s| s.page.has_attribute(node, &LocalName::from("disabled")));
    Ok(if disabled { Value::TRUE } else { Value::FALSE })
}

fn compat_fieldset_disabled_set(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(node) = WaveWindState::unwrap_node(vm, this) else {
        return Ok(Value::UNDEFINED);
    };
    let on = args.first().copied().is_some_and(|v| value_truthy(vm, v));
    with_state_mut(|s| {
        let page = &mut s.page;
        if on {
            let _ = page.set_attribute(node, LocalName::from("disabled"), "");
        } else {
            let _ = page.remove_attribute(node, &LocalName::from("disabled"));
        }
    });
    Ok(Value::UNDEFINED)
}

fn compat_shadow_active_element_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let Some(root) = WaveWindState::unwrap_node(vm, this) else {
        return Ok(Value::NULL);
    };
    let focused = with_state(|s| {
        let page = &s.page;
        let focused = page.doc.get_focussed_node_id()?;
        (page.doc.containing_shadow_root_id(focused) == Some(root)).then_some(focused)
    });
    Ok(match focused {
        Some(node) => with_state_mut(|s| s.wrap_node(vm, node)),
        None => Value::NULL,
    })
}

fn compat_document_active_element_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let active = with_state(|s| {
        let page = &s.page;
        let mut node = page.active_element()?;
        while let Some(shadow) = page.doc.containing_shadow_root_id(node) {
            let Some(host) = page.doc.shadow_root_data(shadow).map(|data| data.host) else {
                break;
            };
            node = host;
        }
        Some(node)
    });
    Ok(match active {
        Some(node) => with_state_mut(|s| s.wrap_node(vm, node)),
        None => Value::NULL,
    })
}

fn compat_shadow_parent_null(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::NULL)
}

/// Walks the flat tree from a hit node to the deepest element in `scope`'s tree.
fn scoped_hit_element(page: &WavePage, mut node: NodeId, scope: Option<NodeId>) -> Option<NodeId> {
    loop {
        if page.node_type(node) == 1 {
            let is_slot = page.local_name(node).is_some_and(|name| {
                let tag: &str = name.as_ref();
                tag == "slot"
            });
            let in_scope = match scope {
                Some(root) => page.doc.containing_shadow_root_id(node) == Some(root),
                None => page.doc.containing_shadow_root_id(node).is_none(),
            };
            if in_scope {
                if is_slot && let Some(parent) = flat_parent(&page.doc, node) {
                    node = parent;
                    continue;
                }
                return Some(node);
            }
        }
        node = flat_parent(&page.doc, node)?;
    }
}

fn shadow_root_scope(vm: &Vm, this: Value) -> Option<NodeId> {
    let root = WaveWindState::unwrap_node(vm, this)?;
    let is_shadow = with_state(|s| s.page.doc.shadow_root_data(root).is_some());
    is_shadow.then_some(root)
}

fn compat_shadow_element_from_point(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(scope) = shadow_root_scope(vm, this) else {
        return Ok(Value::NULL);
    };
    let x = args
        .first()
        .copied()
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0) as f32;
    let y = args.get(1).copied().and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
    let found = with_state_mut(|s| {
        s.page.doc.flush_slot_assignments();
        s.page.ensure_layout();
        let hits = s.page.layout.hit_test_stack(PhysicalPoint { x, y });
        for hit in hits {
            let Some(node) = hit.node_id else {
                continue;
            };
            return scoped_hit_element(&s.page, node, Some(scope));
        }
        None
    });
    Ok(match found {
        Some(node) => with_state_mut(|s| s.wrap_node(vm, node)),
        None => Value::NULL,
    })
}

fn compat_shadow_elements_from_point(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(scope) = shadow_root_scope(vm, this) else {
        let items: Vec<Value> = Vec::new();
        return Ok(make_js_array(vm, host, &items, None));
    };
    let x = args
        .first()
        .copied()
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0) as f32;
    let y = args.get(1).copied().and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
    let nodes = with_state_mut(|s| {
        s.page.doc.flush_slot_assignments();
        s.page.ensure_layout();
        let mut out = Vec::new();
        let hits = s.page.layout.hit_test_stack(PhysicalPoint { x, y });
        for hit in hits {
            let Some(start) = hit.node_id else {
                continue;
            };
            if let Some(node) = scoped_hit_element(&s.page, start, Some(scope))
                && !out.contains(&node)
            {
                out.push(node);
            }
        }
        out
    });
    let items: Vec<Value> = nodes
        .into_iter()
        .map(|node| with_state_mut(|s| s.wrap_node(vm, node)))
        .collect();
    Ok(make_js_array(vm, host, &items, None))
}

fn install_labels_accessor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, proto: Option<ObjectId>) {
    if let Some(proto) = proto {
        install_accessor(vm, host, proto, "labels", Some(compat_labels_get), None);
    }
}

fn install_compat_accessors(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let (button, textarea, select, output, label, fieldset, document, shadow_root) =
        with_state(|s| {
            (
                s.protos.html_button,
                s.protos.html_textarea,
                s.protos.html_select,
                s.protos.tag_protos.get("output").copied(),
                s.protos.html_label,
                s.protos.tag_protos.get("fieldset").copied(),
                s.protos.document,
                s.protos.shadow_root,
            )
        });
    install_labels_accessor(vm, host, button);
    install_labels_accessor(vm, host, textarea);
    install_labels_accessor(vm, host, select);
    install_labels_accessor(vm, host, output);
    if let Some(proto) = label {
        install_accessor(
            vm,
            host,
            proto,
            "control",
            Some(compat_label_control_get),
            None,
        );
    }
    if let Some(proto) = fieldset {
        install_accessor(
            vm,
            host,
            proto,
            "disabled",
            Some(compat_fieldset_disabled_get),
            Some(compat_fieldset_disabled_set),
        );
    }
    if let Some(proto) = document {
        install_accessor(
            vm,
            host,
            proto,
            "activeElement",
            Some(compat_document_active_element_get),
            None,
        );
    }
    if let Some(proto) = shadow_root {
        install_accessor(
            vm,
            host,
            proto,
            "activeElement",
            Some(compat_shadow_active_element_get),
            None,
        );
        install_accessor(
            vm,
            host,
            proto,
            "parentNode",
            Some(compat_shadow_parent_null),
            None,
        );
        install_accessor(
            vm,
            host,
            proto,
            "parentElement",
            Some(compat_shadow_parent_null),
            None,
        );
        install_method(
            vm,
            host,
            proto,
            "elementFromPoint",
            compat_shadow_element_from_point,
        );
        install_method(
            vm,
            host,
            proto,
            "elementsFromPoint",
            compat_shadow_elements_from_point,
        );
    }
}

fn ensure_page_compat(engine: &mut crate::WaveWindEngine, dark: bool) {
    let mut host = WaveWindHost::new(Rc::clone(&engine.state));
    let _guard = StateGuard::enter(&engine.state);
    let vm = &mut engine.realm.vm;
    if !COMPAT_READY.with(Cell::get) {
        install_compat_accessors(vm, &mut host);
        let hooks = crate::state::hooks_object(vm);
        let global = vm
            .global_object
            .map(Value::from_object)
            .unwrap_or(Value::UNDEFINED);
        if let Ok(func) = vm.eval_source(MATCH_MEDIA_PATCH, &mut host) {
            let _ = vm.call_value(func, Value::UNDEFINED, &[global, hooks], &mut host);
        }
        if let Ok(func) = vm.eval_source(COMPAT_SCRIPT, &mut host) {
            let _ = vm.call_value(func, Value::UNDEFINED, &[global, hooks], &mut host);
        }
        COMPAT_READY.with(|cell| cell.set(true));
    }
    let dark_value = if dark { Value::TRUE } else { Value::FALSE };
    crate::state::hooks_set(vm, &mut host, "darkScheme", dark_value);
}

fn apply_persisted_media(engine: &mut crate::WaveWindEngine) {
    let Some(dark) = EMULATED_DARK.with(Cell::get) else {
        return;
    };
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    if page.doc.is_dark_color_scheme() != dark {
        page.doc.set_color_scheme(dark);
        page.layout_dirty = true;
    }
}

pub(super) fn local_name_string(page: &WavePage, node: NodeId) -> String {
    match page.local_name(node) {
        Some(name) => {
            let text: &str = name.as_ref();
            text.to_owned()
        }
        None => String::new(),
    }
}

fn attr_f64(page: &WavePage, node: NodeId, name: &str) -> Option<f64> {
    page.get_attribute(node, &LocalName::from(name))
        .and_then(|(_, value)| value.trim().parse::<f64>().ok())
}

fn svg_root_ancestor(page: &WavePage, node: NodeId) -> Option<NodeId> {
    let mut current = Some(node);
    while let Some(candidate) = current {
        if page.node_type(candidate) == 1
            && page.namespace(candidate).is_some_and(|ns| ns.is_svg())
            && local_name_string(page, candidate) == "svg"
        {
            return Some(candidate);
        }
        current = page.parent_node(candidate);
    }
    None
}

fn svg_view_box(page: &WavePage, svg: NodeId) -> Option<(f64, f64, f64, f64)> {
    let raw = page
        .get_attribute(svg, &LocalName::from("viewBox"))
        .map(|(_, value)| value.to_owned())?;
    let nums: Vec<f64> = raw
        .split(|ch: char| ch == ',' || ch.is_whitespace())
        .filter(|part| !part.is_empty())
        .filter_map(|part| part.parse::<f64>().ok())
        .collect();
    if nums.len() == 4 && nums[2] > 0.0 && nums[3] > 0.0 {
        Some((nums[0], nums[1], nums[2], nums[3]))
    } else {
        None
    }
}

fn svg_shape_rect(page: &WavePage, node: NodeId) -> Option<PhysicalRect> {
    let tag = local_name_string(page, node);
    let num = |name: &str| attr_f64(page, node, name).unwrap_or(0.0);
    let rect = match tag.as_str() {
        "rect" | "image" | "use" => PhysicalRect {
            x: num("x") as f32,
            y: num("y") as f32,
            width: num("width") as f32,
            height: num("height") as f32,
        },
        "circle" => {
            let r = num("r");
            PhysicalRect {
                x: (num("cx") - r) as f32,
                y: (num("cy") - r) as f32,
                width: (r * 2.0) as f32,
                height: (r * 2.0) as f32,
            }
        }
        "ellipse" => {
            let rx = num("rx");
            let ry = num("ry");
            PhysicalRect {
                x: (num("cx") - rx) as f32,
                y: (num("cy") - ry) as f32,
                width: (rx * 2.0) as f32,
                height: (ry * 2.0) as f32,
            }
        }
        "line" => {
            let (x1, y1) = (num("x1"), num("y1"));
            let (x2, y2) = (num("x2"), num("y2"));
            PhysicalRect {
                x: x1.min(x2) as f32,
                y: y1.min(y2) as f32,
                width: (x1 - x2).abs() as f32,
                height: (y1 - y2).abs() as f32,
            }
        }
        _ => return None,
    };
    (rect.width > 0.0 || rect.height > 0.0).then_some(rect)
}

fn svg_child_rect(page: &mut WavePage, node: NodeId) -> Option<PhysicalRect> {
    let svg = svg_root_ancestor(page, node)?;
    if svg == node {
        return None;
    }
    let root = page.bounding_client_rect(svg);
    if root.width <= 0.0 && root.height <= 0.0 {
        return None;
    }
    let Some(local) = svg_shape_rect(page, node) else {
        return Some(root);
    };
    let (vx, vy, vw, vh) = svg_view_box(page, svg).unwrap_or((
        0.0,
        0.0,
        f64::from(root.width).max(1.0),
        f64::from(root.height).max(1.0),
    ));
    let sx = f64::from(root.width) / vw;
    let sy = f64::from(root.height) / vh;
    Some(PhysicalRect {
        x: root.x + ((f64::from(local.x) - vx) * sx) as f32,
        y: root.y + ((f64::from(local.y) - vy) * sy) as f32,
        width: (f64::from(local.width) * sx) as f32,
        height: (f64::from(local.height) * sy) as f32,
    })
}

pub(super) fn client_rect_for_node(page: &mut WavePage, node: NodeId) -> PhysicalRect {
    let svg = svg_child_rect(page, node);
    if let Some(rect) = svg
        && rect.width > 0.0
        && rect.height > 0.0
    {
        return rect;
    }
    let rect = page.bounding_client_rect(node);
    if rect.width > 0.0 || rect.height > 0.0 {
        return rect;
    }
    svg.unwrap_or(rect)
}

fn client_rects_for_node(page: &mut WavePage, node: NodeId) -> Vec<PhysicalRect> {
    if let Some(rect) = svg_child_rect(page, node)
        && rect.width > 0.0
        && rect.height > 0.0
    {
        return vec![rect];
    }
    let rects = page.client_rects(node);
    if !rects.is_empty() {
        return rects;
    }
    let rect = client_rect_for_node(page, node);
    if rect.width > 0.0 || rect.height > 0.0 {
        vec![rect]
    } else {
        Vec::new()
    }
}

fn first_summary_child(page: &WavePage, details: NodeId) -> Option<NodeId> {
    page.child_nodes(details)
        .into_iter()
        .find(|&child| page.node_type(child) == 1 && local_name_string(page, child) == "summary")
}

fn hidden_by_closed_details(page: &WavePage, node: NodeId) -> bool {
    let mut child = node;
    let mut current = page.parent_node(node);
    while let Some(parent) = current {
        if page.node_type(parent) == 1
            && local_name_string(page, parent) == "details"
            && !page.has_attribute(parent, &LocalName::from("open"))
            && first_summary_child(page, parent) != Some(child)
        {
            return true;
        }
        child = parent;
        current = page.parent_node(parent);
    }
    false
}

pub(super) fn svg_descendant_at_point(
    page: &mut WavePage,
    svg: NodeId,
    x: f32,
    y: f32,
) -> Option<NodeId> {
    let root = page.bounding_client_rect(svg);
    let inside = |rect: PhysicalRect| {
        x >= rect.x && x <= rect.x + rect.width && y >= rect.y && y <= rect.y + rect.height
    };
    if !inside(root) {
        return None;
    }
    let nodes = page.get_elements_by_tag_name(svg, "*");
    for node in nodes.into_iter().rev() {
        if !page.namespace(node).is_some_and(|ns| ns.is_svg()) {
            continue;
        }
        let tag = local_name_string(page, node);
        if !matches!(
            tag.as_str(),
            "circle"
                | "rect"
                | "ellipse"
                | "line"
                | "polygon"
                | "polyline"
                | "path"
                | "image"
                | "use"
                | "text"
                | "tspan"
        ) {
            continue;
        }
        let rect = match svg_child_rect(page, node) {
            Some(rect) => rect,
            None => page.bounding_client_rect(node),
        };
        if (rect.width > 0.0 || rect.height > 0.0) && inside(rect) {
            return Some(node);
        }
    }
    None
}

fn node_attributes_json(page: &WavePage, node: NodeId) -> Json {
    let mut attrs = Vec::new();
    for name in page.attribute_names(node) {
        let value = page
            .get_attribute(node, &LocalName::from(name.as_str()))
            .map(|(_, value)| value.to_owned())
            .unwrap_or_default();
        attrs.push(Json::String(name));
        attrs.push(Json::String(value));
    }
    Json::Array(attrs)
}

fn serialize_node(
    page: &WavePage,
    node: NodeId,
    depth: i64,
    document_url: Option<&str>,
    pierce: bool,
) -> Json {
    let node_type = page.node_type(node);
    let children = page.child_nodes(node);
    let raw = f64::from(node.raw());
    let (node_name, local_name, node_value) = node_identity(page, node, node_type);
    let mut fields = vec![
        ("nodeId", Json::Number(raw)),
        ("backendNodeId", Json::Number(raw)),
        ("nodeType", Json::Number(f64::from(node_type))),
        ("nodeName", Json::String(node_name)),
        ("localName", Json::String(local_name.clone())),
        ("nodeValue", Json::String(node_value)),
    ];
    if let Some(url) = document_url
        && node_type == 9
    {
        fields.push(("documentURL", Json::String(url.to_owned())));
    }
    if node_type == 1 {
        fields.push(("attributes", node_attributes_json(page, node)));
    }
    if node_type == 1
        && local_name == "iframe"
        && page.namespace(node).is_some_and(|ns| ns.is_html())
    {
        append_iframe_fields(&mut fields, page, node, depth, pierce);
    }
    fields.push(("childNodeCount", Json::Number(children.len() as f64)));
    append_children(&mut fields, page, children, depth, pierce);
    json_obj(fields)
}

fn append_iframe_fields(
    fields: &mut Vec<(&str, Json)>,
    page: &WavePage,
    node: NodeId,
    depth: i64,
    pierce: bool,
) {
    let Some(record) = super::frames::lookup_owner_in(page, node.raw()) else {
        return;
    };
    if record.cross_origin {
        return;
    }
    let Some(doc_root) = record.content_doc_root else {
        return;
    };
    fields.push(("frameId", Json::String(record.frame_id.clone())));
    if depth == 0 && !pierce {
        return;
    }
    let child_depth = if depth < 0 { -1 } else { depth - 1 };
    let content_doc = serialize_node(page, doc_root, child_depth, Some(&record.url), pierce);
    fields.push(("contentDocument", content_doc));
}

fn node_identity(page: &WavePage, node: NodeId, node_type: u16) -> (String, String, String) {
    match node_type {
        1 => element_identity(page, node),
        3 => ("#text".to_owned(), String::new(), page.text_content(node)),
        7 => (
            "#processing-instruction".to_owned(),
            String::new(),
            page.text_content(node),
        ),
        8 => (
            "#comment".to_owned(),
            String::new(),
            page.text_content(node),
        ),
        9 => ("#document".to_owned(), String::new(), String::new()),
        10 => ("html".to_owned(), String::new(), String::new()),
        11 => (
            "#document-fragment".to_owned(),
            String::new(),
            String::new(),
        ),
        _ => ("#unknown".to_owned(), String::new(), String::new()),
    }
}

fn element_identity(page: &WavePage, node: NodeId) -> (String, String, String) {
    let local = local_name_string(page, node);
    let is_html = page.namespace(node).is_some_and(|ns| ns.is_html());
    if is_html {
        return (
            local.to_ascii_uppercase(),
            local.to_ascii_lowercase(),
            String::new(),
        );
    }
    (local.clone(), local, String::new())
}

fn append_children(
    fields: &mut Vec<(&str, Json)>,
    page: &WavePage,
    children: Vec<NodeId>,
    depth: i64,
    pierce: bool,
) {
    if depth == 0 || children.is_empty() {
        return;
    }
    let child_depth = if depth < 0 { -1 } else { depth - 1 };
    let child_json = children
        .into_iter()
        .map(|child| serialize_node(page, child, child_depth, None, pierce))
        .collect();
    fields.push(("children", Json::Array(child_json)));
}

pub(super) fn cdp_page_set_document_content(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let html = require_str(params, "html")?;
    let url = engine.state.borrow().url.to_string();
    let _metrics = engine.load_page(&url, html, &[], true, true);
    Ok(json_obj(Vec::new()))
}

fn layout_viewport_json(page_x: f64, page_y: f64, width: f64, height: f64) -> Json {
    json_obj(vec![
        ("pageX", Json::Number(page_x)),
        ("pageY", Json::Number(page_y)),
        ("clientWidth", Json::Number(width)),
        ("clientHeight", Json::Number(height)),
    ])
}

fn visual_viewport_json(scroll_x: f64, scroll_y: f64, width: f64, height: f64) -> Json {
    json_obj(vec![
        ("offsetX", Json::Number(0.0)),
        ("offsetY", Json::Number(0.0)),
        ("pageX", Json::Number(scroll_x)),
        ("pageY", Json::Number(scroll_y)),
        ("clientWidth", Json::Number(width)),
        ("clientHeight", Json::Number(height)),
        ("scale", Json::Number(1.0)),
        ("zoom", Json::Number(1.0)),
    ])
}

fn content_size_json(width: f64, height: f64) -> Json {
    json_obj(vec![
        ("x", Json::Number(0.0)),
        ("y", Json::Number(0.0)),
        ("width", Json::Number(width)),
        ("height", Json::Number(height)),
    ])
}

pub(super) fn cdp_page_get_layout_metrics(engine: &mut crate::WaveWindEngine) -> CdpResult {
    let mut state = engine.state.borrow_mut();
    let scroll_x = state.scroll_x;
    let scroll_y = state.scroll_y;
    let page = &mut state.page;
    page.ensure_layout();
    let viewport = page.doc.viewport();
    let width = f64::from(viewport.width);
    let height = f64::from(viewport.height);
    let doc_el = page.document_element();
    let metrics = doc_el.and_then(|el| page.scroll_metrics(el));
    let (content_width, content_height) = match metrics {
        Some(m) => (
            f64::from(m.scroll_width.max(viewport.width)),
            f64::from(m.scroll_height.max(viewport.height)),
        ),
        None => (width, height),
    };
    let layout_viewport = layout_viewport_json(scroll_x, scroll_y, width, height);
    let visual_viewport = visual_viewport_json(scroll_x, scroll_y, width, height);
    let content_size = content_size_json(content_width, content_height);
    Ok(json_obj(vec![
        ("layoutViewport", layout_viewport.clone()),
        ("visualViewport", visual_viewport.clone()),
        ("contentSize", content_size.clone()),
        ("cssLayoutViewport", layout_viewport),
        ("cssVisualViewport", visual_viewport),
        ("cssContentSize", content_size),
    ]))
}

fn emulated_color_scheme(params: &Json) -> Option<bool> {
    let Some(Json::Array(features)) = params.get("features") else {
        return None;
    };
    for feature in features {
        let Some(name) = feature.get("name").and_then(Json::as_str) else {
            continue;
        };
        if !name.eq_ignore_ascii_case("prefers-color-scheme") {
            continue;
        }
        let value = feature.get("value").and_then(Json::as_str).unwrap_or("");
        return match value.to_ascii_lowercase().as_str() {
            "dark" => Some(true),
            "light" => Some(false),
            _ => None,
        };
    }
    None
}

pub(super) fn cdp_emulation_set_emulated_media(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let media = opt_str(params, "media").map(str::to_owned);
    let color_scheme = emulated_color_scheme(params);
    if let Some(dark) = color_scheme {
        EMULATED_DARK.with(|cell| cell.set(Some(dark)));
    }
    let dark = {
        let mut state = engine.state.borrow_mut();
        let page = &mut state.page;
        if let Some(media) = media {
            page.doc.set_media_type(media.eq_ignore_ascii_case("print"));
            page.layout_dirty = true;
        }
        if let Some(dark) = color_scheme {
            page.doc.set_color_scheme(dark);
            page.layout_dirty = true;
        }
        page.doc.is_dark_color_scheme()
    };
    {
        let mut host = crate::state::WaveWindHost::new(std::rc::Rc::clone(&engine.state));
        let _guard = crate::state::StateGuard::enter(&engine.state);
        crate::observers::flush_layout_observers(&mut engine.realm.vm, &mut host);
        let _ = crate::web_apis::drain_timers_and_microtasks(
            &mut engine.realm.vm,
            &mut host,
            256,
            false,
            0.0,
        );
    }
    ensure_page_compat(engine, dark);
    Ok(json_obj(Vec::new()))
}

pub(super) fn cdp_emulation_set_device_metrics_override(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let width = opt_f64(params, "width")
        .ok_or_else(|| CdpError::new(-32602, "Missing or invalid parameter: width"))?;
    let height = opt_f64(params, "height")
        .ok_or_else(|| CdpError::new(-32602, "Missing or invalid parameter: height"))?;
    let scale = opt_f64(params, "deviceScaleFactor");
    {
        let mut state = engine.state.borrow_mut();
        let page = &mut state.page;
        let current = page.doc.viewport();
        page.doc.set_viewport(Viewport {
            width: width.max(0.0) as f32,
            height: height.max(0.0) as f32,
            hidpi_scale: scale
                .map(|value| value.max(0.0) as f32)
                .unwrap_or(current.hidpi_scale),
        });
        page.layout_dirty = true;
    }
    let mut host = crate::state::WaveWindHost::new(std::rc::Rc::clone(&engine.state));
    let _guard = crate::state::StateGuard::enter(&engine.state);
    crate::observers::flush_layout_observers(&mut engine.realm.vm, &mut host);
    let _ = crate::web_apis::drain_timers_and_microtasks(
        &mut engine.realm.vm,
        &mut host,
        256,
        false,
        0.0,
    );
    Ok(json_obj(Vec::new()))
}

pub(super) fn cdp_dom_get_document(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let depth = opt_i64(params, "depth").unwrap_or(1);
    let pierce = opt_bool(params, "pierce").unwrap_or(false);
    apply_persisted_media(engine);
    let dark = engine.state.borrow().page.doc.is_dark_color_scheme();
    ensure_page_compat(engine, dark);
    let state = engine.state.borrow();
    let root = state.page.document_root();
    let url = state.url.to_string();
    let node = serialize_node(&state.page, root, depth, Some(&url), pierce);
    Ok(json_obj(vec![("root", node)]))
}

pub(super) fn cdp_dom_query_selector(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let selector = require_str(params, "selector")?;
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    let scope = optional_scope_node(page, params)?;
    let found = page
        .query_selector(scope, selector)
        .map_err(|err| CdpError::new(-32000, err))?;
    let node_id = found.map(|node| node.raw()).unwrap_or(0);
    Ok(json_obj(vec![("nodeId", Json::Number(f64::from(node_id)))]))
}

pub(super) fn cdp_dom_query_selector_all(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let selector = require_str(params, "selector")?;
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    let scope = optional_scope_node(page, params)?;
    let nodes = page
        .query_selector_all(scope, selector)
        .map_err(|err| CdpError::new(-32000, err))?;
    let ids = nodes
        .into_iter()
        .map(|node| Json::Number(f64::from(node.raw())))
        .collect();
    Ok(json_obj(vec![("nodeIds", Json::Array(ids))]))
}

pub(super) fn cdp_dom_get_outer_html(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let node = resolve_target_node(engine, params)?;
    let state = engine.state.borrow();
    let page = &state.page;
    let html = page.outer_html(node);
    Ok(json_obj(vec![("outerHTML", Json::String(html))]))
}

pub(super) fn cdp_dom_get_attributes(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let node = resolve_target_node(engine, params)?;
    let state = engine.state.borrow();
    let page = &state.page;
    Ok(json_obj(vec![(
        "attributes",
        node_attributes_json(page, node),
    )]))
}

pub(super) fn cdp_dom_set_attribute_value(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let name = require_str(params, "name")?;
    let value = opt_str(params, "value").unwrap_or("");
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    let node = require_node(page, params)?;
    if page.local_name(node).is_none() {
        return Err(CdpError::new(-32000, "Node is not an Element"));
    }
    if !page.set_attribute(node, LocalName::from(name), value) {
        return Err(CdpError::new(-32000, "Failed to set attribute"));
    }
    Ok(json_obj(Vec::new()))
}

pub(super) fn cdp_dom_remove_attribute(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let name = require_str(params, "name")?;
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    let node = require_node(page, params)?;
    if page.local_name(node).is_none() {
        return Err(CdpError::new(-32000, "Node is not an Element"));
    }
    let _ = page.remove_attribute(node, &LocalName::from(name));
    Ok(json_obj(Vec::new()))
}

pub(super) fn cdp_dom_remove_node(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    let node = require_node(page, params)?;
    if node == page.document_root() {
        return Err(CdpError::new(-32000, "Cannot remove document node"));
    }
    if let Some(parent) = page.parent_node(node) {
        let _ = page.remove_child(parent, node);
    }
    Ok(json_obj(Vec::new()))
}

fn rect_quad(rect: PhysicalRect) -> Json {
    let x = f64::from(rect.x);
    let y = f64::from(rect.y);
    let width = f64::from(rect.width);
    let height = f64::from(rect.height);
    Json::Array(vec![
        Json::Number(x),
        Json::Number(y),
        Json::Number(x + width),
        Json::Number(y),
        Json::Number(x + width),
        Json::Number(y + height),
        Json::Number(x),
        Json::Number(y + height),
    ])
}

fn safe_click_axis(start: f64, size: f64, center: f64) -> f64 {
    let floor = center.floor();
    if floor >= start && floor < start + size {
        return center;
    }
    let end = start + size;
    let integer = start.ceil();
    if integer >= end {
        return center;
    }
    let edge = end.min(integer + 1.0);
    (integer + edge) * 0.5
}

fn safe_click_rect(rect: PhysicalRect) -> PhysicalRect {
    let x = f64::from(rect.x);
    let y = f64::from(rect.y);
    let width = f64::from(rect.width);
    let height = f64::from(rect.height);
    let cx = safe_click_axis(x, width, x + width * 0.5);
    let cy = safe_click_axis(y, height, y + height * 0.5);
    PhysicalRect {
        x: (cx - width * 0.5) as f32,
        y: (cy - height * 0.5) as f32,
        width: rect.width,
        height: rect.height,
    }
}

fn box_model_rect(page: &mut WavePage, node: NodeId) -> PhysicalRect {
    let rects: Vec<PhysicalRect> = client_rects_for_node(page, node)
        .into_iter()
        .filter(|rect| rect.width > 0.0 && rect.height > 0.0)
        .collect();
    match rects.first() {
        Some(&rect) if rects.len() > 1 => rect,
        _ => client_rect_for_node(page, node),
    }
}

pub(super) fn cdp_dom_get_box_model(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let node = resolve_target_node(engine, params)?;
    let mut state = engine.state.borrow_mut();
    sync_page_scroll(&mut state);
    let page = &mut state.page;
    if hidden_by_closed_details(page, node) {
        return Err(CdpError::new(-32000, "Could not compute box model."));
    }
    let rect = box_model_rect(page, node);
    let content = rect_quad(safe_click_rect(rect));
    let quad = rect_quad(rect);
    let model = json_obj(vec![
        ("content", content),
        ("padding", quad.clone()),
        ("border", quad.clone()),
        ("margin", quad),
        ("width", Json::Number(f64::from(rect.width))),
        ("height", Json::Number(f64::from(rect.height))),
    ]);
    Ok(json_obj(vec![("model", model)]))
}

fn node_from_object_id(
    engine: &mut crate::WaveWindEngine,
    object_id: &str,
) -> Result<NodeId, CdpError> {
    let node = {
        let mut host = WaveWindHost::new(Rc::clone(&engine.state));
        let _guard = StateGuard::enter(&engine.state);
        let vm = &mut engine.realm.vm;
        let value = lookup_remote_object(vm, &mut host, object_id)
            .ok_or_else(|| CdpError::new(-32000, format!("No node with objectId {object_id}")))?;
        WaveWindState::unwrap_node(&*vm, value)
            .ok_or_else(|| CdpError::new(-32000, "Object is not a DOM node"))?
    };
    if engine.state.borrow().page.doc.links(node).is_none() {
        return Err(CdpError::new(-32000, "No node with given id found"));
    }
    Ok(node)
}

pub(super) fn resolve_target_node(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> Result<NodeId, CdpError> {
    if let Some(raw) = raw_node_id_param(params).filter(|raw| *raw != 0) {
        let state = engine.state.borrow();
        let node = NodeId::from_raw(raw).ok_or_else(|| CdpError::new(-32000, "Invalid nodeId"))?;
        if state.page.doc.links(node).is_none() {
            return Err(CdpError::new(-32000, "No node with given id found"));
        }
        return Ok(node);
    }
    let object_id = opt_str(params, "objectId")
        .ok_or_else(|| CdpError::new(-32602, "Missing nodeId, backendNodeId or objectId"))?;
    node_from_object_id(engine, object_id)
}

pub(super) fn cdp_dom_request_node(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let object_id = require_str(params, "objectId")?;
    let node = node_from_object_id(engine, object_id)?;
    Ok(json_obj(vec![(
        "nodeId",
        Json::Number(f64::from(node.raw())),
    )]))
}

fn element_at_point(page: &mut WavePage, x: f64, y: f64) -> NodeId {
    let mut current = page.element_from_point(x as f32, y as f32);
    while let Some(node) = current {
        if page.node_type(node) == 1 {
            return node;
        }
        current = page.parent_node(node);
    }
    page.body_element()
        .or_else(|| page.document_element())
        .unwrap_or_else(|| page.document_root())
}

pub(super) fn cdp_dom_get_node_for_location(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let x = opt_f64(params, "x")
        .ok_or_else(|| CdpError::new(-32602, "Missing or invalid parameter: x"))?;
    let y = opt_f64(params, "y")
        .ok_or_else(|| CdpError::new(-32602, "Missing or invalid parameter: y"))?;
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    let node = element_at_point(page, x, y);
    let raw = f64::from(node.raw());
    Ok(json_obj(vec![
        ("nodeId", Json::Number(raw)),
        ("backendNodeId", Json::Number(raw)),
        ("frameId", Json::String("main".to_owned())),
    ]))
}

fn add_frame_id(node: Json) -> Json {
    match node {
        Json::Object(mut entries) => {
            if !entries.iter().any(|(key, _)| key == "frameId") {
                entries.push(("frameId".to_owned(), Json::String("main".to_owned())));
            }
            Json::Object(entries)
        }
        other => other,
    }
}

fn is_html_iframe(page: &WavePage, node: NodeId) -> bool {
    page.node_type(node) == 1
        && page_tag(page, node) == "iframe"
        && page.namespace(node).is_some_and(|ns| ns.is_html())
}

pub(super) fn cdp_dom_describe_node(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let depth = opt_i64(params, "depth").unwrap_or(0);
    let node = resolve_target_node(engine, params)?;
    let state = engine.state.borrow();
    let serialized = serialize_node(&state.page, node, depth, None, false);
    let node = if is_html_iframe(&state.page, node) {
        serialized
    } else {
        add_frame_id(serialized)
    };
    Ok(json_obj(vec![("node", node)]))
}

pub(super) fn cdp_dom_resolve_node(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let node = resolve_target_node(engine, params)?;
    let mut host = WaveWindHost::new(Rc::clone(&engine.state));
    let _guard = StateGuard::enter(&engine.state);
    let value = engine
        .state
        .borrow_mut()
        .wrap_node(&mut engine.realm.vm, node);
    let object = format_remote_object(&mut engine.realm.vm, &mut host, value, false);
    Ok(json_obj(vec![("object", object)]))
}

pub(super) fn cdp_dom_get_content_quads(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let node = resolve_target_node(engine, params)?;
    let mut state = engine.state.borrow_mut();
    sync_page_scroll(&mut state);
    let page = &mut state.page;
    if hidden_by_closed_details(page, node) {
        return Ok(json_obj(vec![("quads", Json::Array(Vec::new()))]));
    }
    let rects = client_rects_for_node(page, node);
    let quads = rects.into_iter().map(rect_quad).collect::<Vec<_>>();
    Ok(json_obj(vec![("quads", Json::Array(quads))]))
}

fn dispatch_focus_event(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    node: NodeId,
    event_type: &str,
    bubbles: bool,
    related: Option<NodeId>,
) {
    super::input::ensure_inline_handlers_for_event(vm, host, node, event_type);
    let target_val = host.state.borrow_mut().wrap_node(vm, node);
    let event =
        crate::web_apis::create_event_obj(vm, host, "FocusEvent", event_type, bubbles, false);
    let related_val = match related {
        Some(other) => host.state.borrow_mut().wrap_node(vm, other),
        None => wind::value::Value::NULL,
    };
    let atom = vm.intern("relatedTarget");
    let _ = wind::vm::set_property(vm, host, event, atom, related_val, false);
    let _ =
        crate::dom_bindings::dispatch_event_on(vm, host, TargetKey::Node(node), target_val, event);
}

fn is_focusable_node(page: &WavePage, node: NodeId) -> bool {
    if page.node_type(node) != 1 {
        return false;
    }
    let visible = page.doc.with_computed_style(node, |cv| {
        let display = computed_value_for_cv(cv, "display");
        if display.trim().eq_ignore_ascii_case("none") {
            return false;
        }
        let visibility = computed_value_for_cv(cv, "visibility");
        let visibility = visibility.trim();
        !visibility.eq_ignore_ascii_case("hidden") && !visibility.eq_ignore_ascii_case("collapse")
    });
    if !visible.unwrap_or(true) {
        return false;
    }
    let tag = local_name_string(page, node);
    let disabled = page.has_attribute(node, &LocalName::from("disabled"));
    let natural = match tag.as_str() {
        "input" => {
            let hidden = page
                .get_attribute(node, &LocalName::from("type"))
                .is_some_and(|(_, value)| value.trim().eq_ignore_ascii_case("hidden"));
            !hidden && !disabled
        }
        "textarea" | "select" | "button" => !disabled,
        "a" | "area" => page.has_attribute(node, &LocalName::from("href")),
        "iframe" => true,
        _ => false,
    };
    if natural {
        return true;
    }
    if let Some((_, value)) = page.get_attribute(node, &LocalName::from("contenteditable"))
        && !value.eq_ignore_ascii_case("false")
    {
        return true;
    }
    page.get_attribute(node, &LocalName::from("tabindex"))
        .and_then(|(_, value)| value.trim().parse::<i32>().ok())
        .is_some()
}

pub(super) fn cdp_dom_focus(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let node = resolve_target_node(engine, params)?;
    let mut host = WaveWindHost::new(Rc::clone(&engine.state));
    let _guard = StateGuard::enter(&engine.state);
    let (prev, focusable) = {
        let state = engine.state.borrow();
        let page = &state.page;
        (
            page.doc.get_focussed_node_id(),
            is_focusable_node(page, node),
        )
    };
    if !focusable || prev == Some(node) {
        return Ok(json_obj(Vec::new()));
    }
    let vm = &mut engine.realm.vm;
    if let Some(old) = prev {
        engine.state.borrow_mut().page.doc.clear_focus();
        dispatch_focus_event(vm, &mut host, old, "blur", false, Some(node));
        dispatch_focus_event(vm, &mut host, old, "focusout", true, Some(node));
        if engine
            .state
            .borrow()
            .page
            .doc
            .get_focussed_node_id()
            .is_some()
        {
            return Ok(json_obj(Vec::new()));
        }
    }
    let changed = engine.state.borrow_mut().page.doc.set_focus_to(node);
    if changed {
        dispatch_focus_event(vm, &mut host, node, "focus", false, prev);
        dispatch_focus_event(vm, &mut host, node, "focusin", true, prev);
    }
    crate::observers::flush_layout_observers(vm, &mut host);
    let _ = crate::web_apis::drain_timers_and_microtasks(vm, &mut host, 256, false, 0.0);
    Ok(json_obj(Vec::new()))
}

fn sync_page_scroll(state: &mut WaveWindState) {
    let x = state.scroll_x as f32;
    let y = state.scroll_y as f32;
    state.page.layout.set_page_scroll(x, y);
}

fn scroll_limits(page: &mut WavePage, viewport_w: f64, viewport_h: f64) -> (f64, f64) {
    let element = page.document_element();
    let metrics = element.and_then(|element| page.scroll_metrics(element));
    match metrics {
        Some(metrics) => (
            (f64::from(metrics.scroll_width) - viewport_w).max(0.0),
            (f64::from(metrics.scroll_height) - viewport_h).max(0.0),
        ),
        None => (0.0, 0.0),
    }
}

fn scroll_axis(current: f64, start: f64, size: f64, viewport: f64, max: f64) -> f64 {
    let target = if start >= current && start + size <= current + viewport {
        current
    } else if start < current {
        start
    } else {
        start + size - viewport
    };
    target.clamp(0.0, max.max(0.0))
}

fn node_scrollable_axis(page: &mut WavePage, node: NodeId, prop: &str) -> bool {
    page.doc
        .with_computed_style(node, |cv| {
            let value = computed_value_for_cv(cv, prop);
            matches!(value.trim(), "auto" | "scroll" | "overlay")
        })
        .unwrap_or(false)
}

fn set_node_layout_scroll(page: &mut WavePage, node: NodeId, x: f64, y: f64) -> bool {
    page.ensure_layout();
    let Some(frag) = page
        .layout
        .fragments()
        .fragments_for_node(node)
        .first()
        .copied()
    else {
        return false;
    };
    page.layout.scroll_mut().set(
        frag,
        PhysicalPoint {
            x: x as f32,
            y: y as f32,
        },
    );
    true
}

fn cdp_scroll_ancestor(
    page: &mut WavePage,
    target: NodeId,
    ancestor: NodeId,
) -> Option<(f64, f64)> {
    let x_ok = node_scrollable_axis(page, ancestor, "overflow-x");
    let y_ok = node_scrollable_axis(page, ancestor, "overflow-y");
    if !x_ok && !y_ok {
        return None;
    }
    let metrics = page.scroll_metrics(ancestor)?;
    let container = client_rect_for_node(page, ancestor);
    let rect = client_rect_for_node(page, target);
    let cur_x = f64::from(metrics.scroll_left);
    let cur_y = f64::from(metrics.scroll_top);
    let client_w = f64::from(metrics.client_width);
    let client_h = f64::from(metrics.client_height);
    let max_x = (f64::from(metrics.scroll_width) - client_w).max(0.0);
    let max_y = (f64::from(metrics.scroll_height) - client_h).max(0.0);
    let el_x = f64::from(rect.x) - f64::from(container.x) + cur_x;
    let el_y = f64::from(rect.y) - f64::from(container.y) + cur_y;
    let new_x = if x_ok {
        scroll_axis(cur_x, el_x, f64::from(rect.width), client_w, max_x)
    } else {
        cur_x
    };
    let new_y = if y_ok {
        scroll_axis(cur_y, el_y, f64::from(rect.height), client_h, max_y)
    } else {
        cur_y
    };
    if (new_x - cur_x).abs() <= 0.01 && (new_y - cur_y).abs() <= 0.01 {
        return None;
    }
    set_node_layout_scroll(page, ancestor, new_x, new_y);
    Some((new_x, new_y))
}

fn dispatch_doc_scroll(vm: &mut Vm, host: &mut WaveWindHost) {
    let doc_root = host.state.borrow().page.document_root();
    let target = host.state.borrow_mut().wrap_node(vm, doc_root);
    let event = crate::web_apis::create_event_obj(vm, host, "Event", "scroll", true, false);
    let _ =
        crate::dom_bindings::dispatch_event_on(vm, host, TargetKey::Node(doc_root), target, event);
}

fn dispatch_node_scroll(vm: &mut Vm, host: &mut WaveWindHost, node: NodeId, x: f64, y: f64) {
    let target = host.state.borrow_mut().wrap_node(vm, node);
    let left = vm.private_atom("__ks_scroll_left");
    let left_value = wind::value::Value::from_number(x);
    if let Some(id) = target.as_object() {
        let _ = wind::vm::define_hidden_slot(vm, id, left, left_value);
    }
    let top = vm.private_atom("__ks_scroll_top");
    let top_value = wind::value::Value::from_number(y);
    if let Some(id) = target.as_object() {
        let _ = wind::vm::define_hidden_slot(vm, id, top, top_value);
    }
    let event = crate::web_apis::create_event_obj(vm, host, "Event", "scroll", false, false);
    let _ = crate::dom_bindings::dispatch_event_on(vm, host, TargetKey::Node(node), target, event);
}

pub(super) fn cdp_dom_scroll_into_view_if_needed(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let node = resolve_target_node(engine, params)?;
    let (changed, viewport_changed) = {
        let mut state = engine.state.borrow_mut();
        sync_page_scroll(&mut state);
        state.page.ensure_layout();
        let mut changed: Vec<(NodeId, f64, f64)> = Vec::new();
        let html = state.page.document_element();
        let mut ancestor = state.page.parent_node(node);
        while let Some(cur) = ancestor {
            if Some(cur) == html {
                break;
            }
            if let Some((x, y)) = cdp_scroll_ancestor(&mut state.page, node, cur) {
                changed.push((cur, x, y));
            }
            ancestor = state.page.parent_node(cur);
        }
        let rect = client_rect_for_node(&mut state.page, node);
        let viewport = state.page.doc.viewport();
        let viewport_w = f64::from(viewport.width);
        let viewport_h = f64::from(viewport.height);
        let (max_x, max_y) = scroll_limits(&mut state.page, viewport_w, viewport_h);
        let doc_x = f64::from(rect.x) + state.scroll_x;
        let doc_y = f64::from(rect.y) + state.scroll_y;
        let target_x = scroll_axis(
            state.scroll_x,
            doc_x,
            f64::from(rect.width),
            viewport_w,
            max_x,
        );
        let target_y = scroll_axis(
            state.scroll_y,
            doc_y,
            f64::from(rect.height),
            viewport_h,
            max_y,
        );
        let viewport_changed =
            (target_x - state.scroll_x).abs() > 0.01 || (target_y - state.scroll_y).abs() > 0.01;
        if viewport_changed {
            state.scroll_x = target_x;
            state.scroll_y = target_y;
            state
                .page
                .layout
                .set_page_scroll(target_x as f32, target_y as f32);
            state.page.mark_mutated();
        }
        (changed, viewport_changed)
    };
    let scrolled = viewport_changed || !changed.is_empty();
    if scrolled {
        let mut host = WaveWindHost::new(Rc::clone(&engine.state));
        let _guard = StateGuard::enter(&engine.state);
        let vm = &mut engine.realm.vm;
        if viewport_changed {
            dispatch_doc_scroll(vm, &mut host);
        }
        for (node_id, x, y) in changed {
            dispatch_node_scroll(vm, &mut host, node_id, x, y);
        }
    }
    Ok(json_obj(vec![("scrolled", Json::Bool(scrolled))]))
}

fn computed_value_for_cv(cv: &style::properties::ComputedValues, prop: &str) -> String {
    let Ok(id) = PropertyId::parse_enabled_for_all_content(prop) else {
        return String::new();
    };
    if let Some(longhand) = id.longhand_id() {
        return cv.computed_value_to_string(PropertyDeclarationId::Longhand(longhand));
    }
    match &id {
        PropertyId::Custom(name) => {
            cv.computed_value_to_string(PropertyDeclarationId::Custom(name))
        }
        _ => String::new(),
    }
}

fn computed_style_entry(cv: &style::properties::ComputedValues, prop: &str) -> Option<Json> {
    let value = computed_value_for_cv(cv, prop);
    if value.is_empty() {
        return None;
    }
    Some(json_obj(vec![
        ("name", Json::String(prop.to_owned())),
        ("value", Json::String(value)),
    ]))
}

pub(super) fn cdp_css_get_computed_style_for_node(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    let node = require_node(page, params)?;
    page.doc.resolve_styles();
    let entries = page
        .doc
        .with_computed_style(node, |cv| {
            COMPUTED_STYLE_PROPS
                .iter()
                .filter_map(|&prop| computed_style_entry(cv, prop))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Ok(json_obj(vec![("computedStyle", Json::Array(entries))]))
}

fn split_important(raw: &str) -> (String, bool) {
    let suffix_len = "!important".len();
    if raw.len() >= suffix_len
        && let Some((head, tail)) = raw.split_at_checked(raw.len() - suffix_len)
        && tail.eq_ignore_ascii_case("!important")
    {
        return (head.trim().to_owned(), true);
    }
    (raw.to_owned(), false)
}

fn parse_inline_declarations(css_text: &str) -> Vec<Json> {
    let mut properties = Vec::new();
    for decl in css_text.split(';') {
        let trimmed = decl.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((raw_name, raw_value)) = trimmed.split_once(':') else {
            continue;
        };
        let name = raw_name.trim().to_ascii_lowercase();
        if name.is_empty() {
            continue;
        }
        let (value, important) = split_important(raw_value.trim());
        properties.push(json_obj(vec![
            ("name", Json::String(name)),
            ("value", Json::String(value)),
            ("important", Json::Bool(important)),
            ("text", Json::String(trimmed.to_owned())),
        ]));
    }
    properties
}

pub(super) fn cdp_css_get_inline_styles_for_node(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let node = resolve_target_node(engine, params)?;
    let css_text = {
        let state = engine.state.borrow();
        state
            .page
            .get_attribute(node, &LocalName::from("style"))
            .map(|(_, value)| value.to_owned())
            .unwrap_or_default()
    };
    let properties = parse_inline_declarations(&css_text);
    let inline_style = json_obj(vec![
        ("cssText", Json::String(css_text)),
        ("cssProperties", Json::Array(properties)),
    ]);
    Ok(json_obj(vec![("inlineStyle", inline_style)]))
}

pub(super) fn cdp_node_ancestors(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let ids = node_id_list(params, "nodeIds");
    let state = engine.state.borrow();
    let page = &state.page;
    let mut seen = rustc_hash::FxHashSet::default();
    let mut ancestor_ids = Vec::new();
    for node in ids {
        let mut chain = Vec::new();
        let mut current = node;
        while let Some(parent) = page.parent_node(current) {
            if !seen.insert(parent) {
                break;
            }
            chain.push(parent);
            current = parent;
        }
        for id in chain.into_iter().rev() {
            ancestor_ids.push(Json::Number(f64::from(id.raw())));
        }
    }
    Ok(json_obj(vec![("ancestorIds", Json::Array(ancestor_ids))]))
}

fn child_list_json(page: &WavePage, node: NodeId, depth: i64) -> Option<Json> {
    page.doc.links(node)?;
    let nodes = if depth == 0 {
        Vec::new()
    } else {
        let child_depth = if depth < 0 { -1 } else { depth - 1 };
        page.child_nodes(node)
            .into_iter()
            .map(|child| serialize_node(page, child, child_depth, None, false))
            .collect()
    };
    Some(json_obj(vec![
        ("parentId", Json::Number(f64::from(node.raw()))),
        ("nodes", Json::Array(nodes)),
    ]))
}

pub(super) fn cdp_child_node_lists(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let ids = node_id_list(params, "nodeIds");
    let depth = opt_i64(params, "depth").unwrap_or(-1);
    let state = engine.state.borrow();
    let page = &state.page;
    let lists = ids
        .into_iter()
        .filter_map(|node| child_list_json(page, node, depth))
        .collect();
    Ok(json_obj(vec![("lists", Json::Array(lists))]))
}
