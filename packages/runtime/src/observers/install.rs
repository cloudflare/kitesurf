// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Installs the observer constructors and prototype methods on the Wind global object.

use wind::host::HostHooks;
use wind::vm::Vm;

use super::common::{
    alloc_ordinary, js_illegal_constructor, js_intersection_observer_ctor,
    js_mutation_observer_ctor, js_reporting_observer_ctor, js_resize_observer_ctor,
    js_undefined_getter,
};
use super::layout::{
    js_empty_take_records, js_intersection_delay_get, js_intersection_observer_disconnect,
    js_intersection_observer_flush, js_intersection_observer_observe,
    js_intersection_observer_take_records, js_intersection_observer_unobserve,
    js_intersection_root_get, js_intersection_root_margin_get, js_intersection_scroll_margin_get,
    js_intersection_thresholds_get, js_intersection_track_visibility_get, js_noop_disconnect,
    js_noop_observe, js_resize_observer_disconnect, js_resize_observer_observe,
    js_resize_observer_unobserve, js_svg_bounding_rect,
};
use super::mutation::{
    js_mutation_observer_disconnect, js_mutation_observer_observe,
    js_mutation_observer_take_records,
};
use crate::state::{install_accessor, install_ctor, install_method, with_state_mut};

pub fn install(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    crate::register_late_install(install_intersection_frame_hook);
    let object_proto = vm.intrinsics.object_proto;
    let mutation_proto = alloc_ordinary(vm, object_proto);
    let resize_proto = alloc_ordinary(vm, object_proto);
    let intersection_proto = alloc_ordinary(vm, object_proto);
    let intersection_entry_proto = alloc_ordinary(vm, object_proto);
    let reporting_proto = alloc_ordinary(vm, object_proto);

    with_state_mut(|s| {
        s.protos.mutation_observer = Some(mutation_proto);
        s.protos.resize_observer = Some(resize_proto);
        s.protos.intersection_observer = Some(intersection_proto);
        s.protos.intersection_observer_entry = Some(intersection_entry_proto);
    });

    // MutationObserver.prototype
    install_method(
        vm,
        host,
        mutation_proto,
        "observe",
        js_mutation_observer_observe,
    );
    install_method(
        vm,
        host,
        mutation_proto,
        "disconnect",
        js_mutation_observer_disconnect,
    );
    install_method(
        vm,
        host,
        mutation_proto,
        "takeRecords",
        js_mutation_observer_take_records,
    );
    install_ctor(
        vm,
        host,
        "MutationObserver",
        mutation_proto,
        js_mutation_observer_ctor,
    );

    // ResizeObserver.prototype
    install_method(
        vm,
        host,
        resize_proto,
        "observe",
        js_resize_observer_observe,
    );
    install_method(
        vm,
        host,
        resize_proto,
        "unobserve",
        js_resize_observer_unobserve,
    );
    install_method(
        vm,
        host,
        resize_proto,
        "disconnect",
        js_resize_observer_disconnect,
    );
    install_ctor(
        vm,
        host,
        "ResizeObserver",
        resize_proto,
        js_resize_observer_ctor,
    );

    // IntersectionObserver.prototype
    install_accessor(
        vm,
        host,
        intersection_proto,
        "root",
        Some(js_intersection_root_get),
        None,
    );
    install_accessor(
        vm,
        host,
        intersection_proto,
        "rootMargin",
        Some(js_intersection_root_margin_get),
        None,
    );
    install_accessor(
        vm,
        host,
        intersection_proto,
        "scrollMargin",
        Some(js_intersection_scroll_margin_get),
        None,
    );
    install_accessor(
        vm,
        host,
        intersection_proto,
        "thresholds",
        Some(js_intersection_thresholds_get),
        None,
    );
    install_accessor(
        vm,
        host,
        intersection_proto,
        "delay",
        Some(js_intersection_delay_get),
        None,
    );
    install_accessor(
        vm,
        host,
        intersection_proto,
        "trackVisibility",
        Some(js_intersection_track_visibility_get),
        None,
    );
    install_method(
        vm,
        host,
        intersection_proto,
        "observe",
        js_intersection_observer_observe,
    );
    install_method(
        vm,
        host,
        intersection_proto,
        "unobserve",
        js_intersection_observer_unobserve,
    );
    install_method(
        vm,
        host,
        intersection_proto,
        "disconnect",
        js_intersection_observer_disconnect,
    );
    install_method(
        vm,
        host,
        intersection_proto,
        "takeRecords",
        js_intersection_observer_take_records,
    );
    let intersection_ctor = install_ctor(
        vm,
        host,
        "IntersectionObserver",
        intersection_proto,
        js_intersection_observer_ctor,
    );
    let flush_atom = vm.intern("flushIntersectionObservers");
    let flush_fn = vm.register_native(flush_atom, js_intersection_observer_flush);
    crate::state::hooks_set(vm, host, "flushIntersectionObservers", flush_fn);
    let rect_atom = vm.intern("boundingRect");
    let rect_fn = vm.register_native(rect_atom, js_svg_bounding_rect);
    crate::state::hooks_set(vm, host, "boundingRect", rect_fn);
    let _ = intersection_ctor;

    // IntersectionObserverEntry.prototype: `intersectionRatio` and `isIntersecting` are
    // feature-detected by Next.js's bundled intersection-observer polyfill.
    for name in [
        "boundingClientRect",
        "intersectionRect",
        "rootBounds",
        "intersectionRatio",
        "isIntersecting",
        "isVisible",
        "target",
        "time",
    ] {
        install_accessor(
            vm,
            host,
            intersection_entry_proto,
            name,
            Some(js_undefined_getter),
            None,
        );
    }
    install_ctor(
        vm,
        host,
        "IntersectionObserverEntry",
        intersection_entry_proto,
        js_illegal_constructor,
    );

    // PerformanceObserver: JS implementation with buffered entries and entry lists.
    let hooks = crate::state::hooks_object(vm);
    if let Ok(func) = vm.eval_source(PERFORMANCE_OBSERVER_JS, host) {
        let global = vm
            .global_object
            .map(wind::value::Value::from_object)
            .unwrap_or(wind::value::Value::UNDEFINED);
        let _ = vm.call_value(
            func,
            wind::value::Value::UNDEFINED,
            &[global, hooks],
            host,
        );
    }

    // ReportingObserver.prototype
    install_method(vm, host, reporting_proto, "observe", js_noop_observe);
    install_method(vm, host, reporting_proto, "disconnect", js_noop_disconnect);
    install_method(
        vm,
        host,
        reporting_proto,
        "takeRecords",
        js_empty_take_records,
    );
    install_ctor(
        vm,
        host,
        "ReportingObserver",
        reporting_proto,
        js_reporting_observer_ctor,
    );
}

fn install_intersection_frame_hook(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let hooks = crate::state::hooks_object(vm);
    let global = vm
        .global_object
        .map(wind::value::Value::from_object)
        .unwrap_or(wind::value::Value::UNDEFINED);
    if let Ok(func) = vm.eval_source(INTERSECTION_FRAME_HOOK_JS, host) {
        let _ = vm.call_value(
            func,
            wind::value::Value::UNDEFINED,
            &[global, hooks],
            host,
        );
    }
}

const INTERSECTION_FRAME_HOOK_JS: &str = r#"(function(g, ks){
"use strict";
var flushing = false;
function flush() {
  if (typeof ks.flushIntersectionObservers !== "function") return;
  if (!ks.hasIntersectionObservers) return;
  if (flushing) return;
  flushing = true;
  try {
    ks.hasIntersectionObservers = !!ks.flushIntersectionObservers();
  } catch (e) {}
  finally { flushing = false; }
}
var nativeRaf = g.requestAnimationFrame;
if (typeof nativeRaf === "function") {
  g.requestAnimationFrame = function requestAnimationFrame(callback) {
    return nativeRaf.call(g, function(ts) {
      flush();
      if (typeof callback === "function") return callback.call(g, ts);
      if (typeof callback === "string") {
        var temp = g.setTimeout;
        if (typeof temp === "function") return temp.call(g, callback, 0);
      }
      return undefined;
    });
  };
}
function wrapTimer(name) {
  var native = g[name];
  if (typeof native !== "function") return;
  var wrapped = function(callback, delay) {
    var args = Array.prototype.slice.call(arguments);
    if (typeof callback === "function") {
      args[0] = function() {
        flush();
        return callback.apply(this, arguments);
      };
    }
    return native.apply(g, args);
  };
  try {
    Object.defineProperty(wrapped, "name", { value: name });
    Object.defineProperty(wrapped, "length", { value: Number(native.length) || 0 });
  } catch (e) {}
  g[name] = wrapped;
}
wrapTimer("setTimeout");
wrapTimer("setInterval");
var elementCtor = g.Element;
if (elementCtor && elementCtor.prototype && typeof ks.boundingRect === "function") {
  var nativeRect = elementCtor.prototype.getBoundingClientRect;
  if (typeof nativeRect === "function") {
    elementCtor.prototype.getBoundingClientRect = function getBoundingClientRect() {
      if (this && this.namespaceURI === "http://www.w3.org/2000/svg") {
        return ks.boundingRect(this);
      }
      return nativeRect.call(this);
    };
  }
}
})"#;

const PERFORMANCE_OBSERVER_JS: &str = r#"(function(g, ks){
"use strict";
var observers = [];
function schedule(observer) {
  if (observer._scheduled) return;
  observer._scheduled = true;
  var queue = g.queueMicrotask;
  var run = function() {
    observer._scheduled = false;
    if (!observer._types || observer._types.length === 0) return;
    if (observer._records.length === 0) return;
    var entries = observer._records;
    observer._records = [];
    var list = new PerformanceObserverEntryList(entries);
    try {
      observer._callback.call(observer, list, observer);
    } catch (err) {
      try { if (typeof g.reportError === "function") g.reportError(err); } catch (e) {}
    }
  };
  if (typeof queue === "function") queue(run);
  else Promise.resolve().then(run);
}
function PerformanceObserver(callback) {
  if (!(this instanceof PerformanceObserver)) {
    throw new TypeError("Failed to construct 'PerformanceObserver': Please use the 'new' operator.");
  }
  if (typeof callback !== "function") {
    throw new TypeError("Failed to construct 'PerformanceObserver': parameter 1 is not of type 'Function'.");
  }
  this._callback = callback;
  this._types = [];
  this._records = [];
  this._scheduled = false;
  observers.push(this);
}
function PerformanceObserverEntryList(entries) {
  this._entries = entries;
}
PerformanceObserverEntryList.prototype.getEntries = function getEntries() {
  return this._entries.slice();
};
PerformanceObserverEntryList.prototype.getEntriesByType = function getEntriesByType(type) {
  var want = String(type);
  var out = [];
  for (var i = 0; i < this._entries.length; i++) {
    if (this._entries[i].entryType === want) out.push(this._entries[i]);
  }
  return out;
};
PerformanceObserverEntryList.prototype.getEntriesByName = function getEntriesByName(name, type) {
  var wantName = String(name);
  var hasType = type !== undefined;
  var wantType = hasType ? String(type) : "";
  var out = [];
  for (var i = 0; i < this._entries.length; i++) {
    var entry = this._entries[i];
    if (entry.name === wantName && (!hasType || entry.entryType === wantType)) out.push(entry);
  }
  return out;
};
PerformanceObserver.prototype.observe = function observe(options) {
  if (options === null || typeof options !== "object") {
    throw new TypeError("Failed to execute 'observe' on 'PerformanceObserver': The provided value is not of type 'PerformanceObserverInit'.");
  }
  var hasType = options.type !== undefined;
  var hasEntryTypes = options.entryTypes !== undefined;
  if (hasType && hasEntryTypes) {
    throw new TypeError("The 'type' and 'entryTypes' options cannot both be specified.");
  }
  if (!hasType && !hasEntryTypes) {
    throw new TypeError("A 'type' or 'entryTypes' option must be specified.");
  }
  var types = [];
  if (hasType) {
    types.push(String(options.type));
  } else {
    var raw = options.entryTypes;
    if (raw === null || typeof raw !== "object" || typeof raw.length !== "number") {
      throw new TypeError("The 'entryTypes' option must be a sequence of strings.");
    }
    if (raw.length === 0) {
      throw new TypeError("The 'entryTypes' option cannot be empty.");
    }
    for (var i = 0; i < raw.length; i++) {
      types.push(String(raw[i]));
    }
  }
  var buffered = !!options.buffered;
  if (buffered && !hasType) {
    throw new TypeError("The 'buffered' flag can only be used with the 'type' option.");
  }
  this._types = types;
  if (observers.indexOf(this) < 0) observers.push(this);
  if (buffered) {
    var perf = g.performance;
    if (perf && typeof perf.getEntriesByType === "function") {
      var existing = perf.getEntriesByType(types[0]);
      for (var j = 0; j < existing.length; j++) this._records.push(existing[j]);
      if (this._records.length > 0) schedule(this);
    }
  }
};
PerformanceObserver.prototype.disconnect = function disconnect() {
  this._types = [];
  this._records = [];
  var index = observers.indexOf(this);
  if (index >= 0) observers.splice(index, 1);
};
PerformanceObserver.prototype.takeRecords = function takeRecords() {
  var records = this._records;
  this._records = [];
  return records;
};
PerformanceObserver.supportedEntryTypes = ["mark", "measure", "navigation", "resource", "paint"];
g.PerformanceObserver = PerformanceObserver;
g.PerformanceObserverEntryList = PerformanceObserverEntryList;
ks.notifyPerformanceEntry = function(entry) {
  if (!entry) return;
  var type = String(entry.entryType);
  for (var i = observers.length - 1; i >= 0; i--) {
    var observer = observers[i];
    if (observer._types && observer._types.indexOf(type) >= 0) {
      observer._records.push(entry);
      schedule(observer);
    }
  }
};
})"#;
