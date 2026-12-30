// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `visualViewport`, the Navigation API, `ScreenOrientation` and Task Scheduling API.

use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;

pub(super) fn install_viewport_navigation(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    global: Value,
) {
    let Ok(setup) = vm.eval_source(VIEWPORT_NAVIGATION_JS, host) else {
        return;
    };
    let hooks = crate::state::hooks_object(vm);
    let _ = vm.call_value(setup, global, &[global, hooks], host);
}

const VIEWPORT_NAVIGATION_JS: &str = r##"(function(g, ks){
"use strict";
if (ks.viewportNavReady) return;
var slotGet = ks.slotGet, slotSet = ks.slotSet;
var defProp = g.Object.defineProperty, objectCreate = g.Object.create, PromiseCtor = g.Promise;
var objectKeys = g.Object.keys, applyFn = g.Reflect.apply;
var promiseThen = PromiseCtor.prototype.then, promiseResolve = PromiseCtor.resolve, promiseReject = PromiseCtor.reject;
var EventTargetProto = (g.EventTarget && g.EventTarget.prototype) || g.Object.prototype;
var EventProto = (g.Event && g.Event.prototype) || g.Object.prototype;
function installGlobal(n, v, e) { try { defProp(g, n, { value: v, writable: true, enumerable: !!e, configurable: true }); } catch (x) { try { g[n] = v; } catch (y) {} } }
function setField(o, n, v) { slotSet(o, n, v); }
function fillFields(o, fields) {
  var keys = objectKeys(fields);
  for (var i = 0; i < keys.length; i++) setField(o, keys[i], fields[keys[i]]);
  return o;
}
function setupProto(c, p, t) {
  c.prototype = objectCreate(p);
  try { defProp(c.prototype, "constructor", { value: c, writable: true, configurable: true }); } catch (x) {}
  if (t && g.Symbol && g.Symbol.toStringTag) try { defProp(c.prototype, g.Symbol.toStringTag, { value: t, configurable: true }); } catch (x) {}
}
function defineGetter(p, n, f) { defProp(p, n, { get: f, enumerable: true, configurable: true }); }
function defineMethod(p, n, f) {
  defProp(p, n, { value: f, writable: true, configurable: true });
  try { if (f.name !== n) defProp(f, "name", { value: n, configurable: true }); } catch (x) {}
}
function fieldGetter(p, n, f, d) { defineGetter(p, n, function() { var v = slotGet(this, f); return v === undefined ? d : v; }); }
function boolGetter(p, n, f) { defineGetter(p, n, function() { return !!slotGet(this, f); }); }
function defineHandler(p, prop, ev) {
  var hk = "__ks_handler_" + prop, wk = "__ks_listener_" + prop;
  defProp(p, prop, { enumerable: true, configurable: true,
    get: function() { var h = slotGet(this, hk); return h === undefined ? null : h; },
    set: function(v) {
      var old = slotGet(this, wk);
      if (old && typeof this.removeEventListener === "function") try { this.removeEventListener(ev, old); } catch (x) {}
      setField(this, wk, null);
      var h = typeof v === "function" ? v : null;
      setField(this, hk, h);
      if (!h || typeof this.addEventListener !== "function") return;
      var w = function(e) { return applyFn(h, this, [e]); };
      setField(this, wk, w);
      try { this.addEventListener(ev, w); } catch (x) { setField(this, wk, null); }
    } });
}
function domException(name, message) {
  if (typeof g.DOMException === "function") try { return new g.DOMException(message, name); } catch (x) {}
  var err = new g.Error(message);
  try { err.name = name; } catch (x) {}
  return err;
}
function makeEvent(type, bubbles, cancelable) {
  try { return new g.Event(String(type), { bubbles: !!bubbles, cancelable: !!cancelable }); } catch (x) {
    try { return new g.Event(String(type)); } catch (y) {}
    return { type: String(type), bubbles: !!bubbles, cancelable: !!cancelable };
  }
}
function deferred() { var d = { promise: null, resolve: null, reject: null }; d.promise = new PromiseCtor(function(res, rej) { d.resolve = res; d.reject = rej; }); return d; }
function cloneState(v) {
  if (v === undefined) return undefined;
  try { if (typeof g.structuredClone === "function") return g.structuredClone(v); } catch (x) {}
  try { var json = g.JSON.stringify(v); if (json === undefined) return v; return g.JSON.parse(json); } catch (x) { return v; }
}
function resolveUrl(input, base) { try { return new g.URL(String(input), base).href; } catch (x) { return null; } }
function currentHref() { try { return String(g.location.href); } catch (x) { return "about:blank"; } }
function noHash(u) { var s = String(u), i = s.indexOf("#"); return i < 0 ? s : s.slice(0, i); }
function isHashChange(a, b) { return a !== b && noHash(a) === noHash(b); }
function createAbortController() { try { if (typeof g.AbortController === "function") return new g.AbortController(); } catch (x) {} return null; }
function createAbortSignal() { var c = createAbortController(); return c && c.signal ? c.signal : { aborted: false, reason: undefined, addEventListener: function() {}, removeEventListener: function() {} }; }
function vnum(name, fallback) { var v = g[name]; if (v === undefined || v === null) return fallback; var n = Number(v); return n === n ? n : fallback; }
function snum(primary, fallback) { var v = g[primary]; if (v === undefined || v === null) v = g[fallback]; var n = Number(v); return n === n ? n : 0; }
function VisualViewport() { throw new g.TypeError("Illegal constructor"); }
setupProto(VisualViewport, EventTargetProto, "VisualViewport");
defineGetter(VisualViewport.prototype, "width", function() { return vnum("innerWidth", 0); });
defineGetter(VisualViewport.prototype, "height", function() { return vnum("innerHeight", 0); });
defineGetter(VisualViewport.prototype, "scale", function() { return 1; }); defineGetter(VisualViewport.prototype, "offsetLeft", function() { return 0; });
defineGetter(VisualViewport.prototype, "offsetTop", function() { return 0; });
defineGetter(VisualViewport.prototype, "pageLeft", function() { return snum("scrollX", "pageXOffset"); });
defineGetter(VisualViewport.prototype, "pageTop", function() { return snum("scrollY", "pageYOffset"); });
defineHandler(VisualViewport.prototype, "onresize", "resize"); defineHandler(VisualViewport.prototype, "onscroll", "scroll");
defineHandler(VisualViewport.prototype, "onscrollend", "scrollend");
var visualViewport = objectCreate(VisualViewport.prototype);
installGlobal("VisualViewport", VisualViewport, false); installGlobal("visualViewport", visualViewport, true);
function ScreenOrientation() { throw new g.TypeError("Illegal constructor"); }
setupProto(ScreenOrientation, EventTargetProto, "ScreenOrientation");
defineGetter(ScreenOrientation.prototype, "type", function() { var v = slotGet(this, "__ks_type"); return typeof v === "string" ? v : "landscape-primary"; });
defineGetter(ScreenOrientation.prototype, "angle", function() { var n = Number(slotGet(this, "__ks_angle")); return n === n ? n : 0; });
function lockScreenOrientation(orientation) { return applyFn(promiseResolve, PromiseCtor, [undefined]); }
function unlockScreenOrientation() { return undefined; }
defineMethod(ScreenOrientation.prototype, "lock", lockScreenOrientation); defineMethod(ScreenOrientation.prototype, "unlock", unlockScreenOrientation);
defineHandler(ScreenOrientation.prototype, "onchange", "change"); installGlobal("ScreenOrientation", ScreenOrientation, false);
(function upgradeOrientation() {
  var screenObj = g.screen;
  if (!screenObj || typeof screenObj !== "object") { screenObj = {}; installGlobal("screen", screenObj, true); }
  var orient = screenObj.orientation, existingType = "landscape-primary", existingAngle = 0;
  if (orient && typeof orient === "object") {
    try { if (orient.type !== undefined) existingType = String(orient.type); } catch (x) {}
    try { if (orient.angle !== undefined) existingAngle = Number(orient.angle) || 0; } catch (x) {}
  } else orient = objectCreate(ScreenOrientation.prototype);
  try { if (g.Object.setPrototypeOf) g.Object.setPrototypeOf(orient, ScreenOrientation.prototype); } catch (x) {}
  setField(orient, "__ks_type", existingType); setField(orient, "__ks_angle", existingAngle);
  try { delete orient.type; } catch (x) {} try { delete orient.angle; } catch (x) {}
  try { delete orient.lock; } catch (x) {} try { delete orient.unlock; } catch (x) {}
  try { defProp(screenObj, "orientation", { value: orient, writable: true, enumerable: true, configurable: true }); } catch (x) {}
})();
function isPriority(v) { return v === "user-blocking" || v === "user-visible" || v === "background"; }
function parsePriority(v, f) { if (v === undefined || v === null) return f; var t = String(v); if (!isPriority(t)) throw new g.TypeError("Invalid priority: " + t); return t; }
function scheduleTimer(cb, ms) { return typeof g.setTimeout === "function" ? g.setTimeout(cb, ms) : setTimeout(cb, ms); }
function Scheduler() { throw new g.TypeError("Illegal constructor"); }
setupProto(Scheduler, g.Object.prototype, "Scheduler");
function postTask(callback) {
  if (typeof callback !== "function") return applyFn(promiseReject, PromiseCtor, [new g.TypeError("Scheduler.postTask: callback is not a function")]);
  var options = arguments.length > 1 ? arguments[1] : undefined;
  if (!options || (typeof options !== "object" && typeof options !== "function")) options = {};
  var priority = options.priority, delay = options.delay, signal = options.signal;
  if (priority !== undefined && !isPriority(String(priority))) return applyFn(promiseReject, PromiseCtor, [new g.TypeError("Scheduler.postTask: invalid priority '" + String(priority) + "'")]);
  if (signal && signal.aborted) return applyFn(promiseReject, PromiseCtor, [signal.reason]);
  var ms = Math.max(0, Number(delay) || 0);
  return new PromiseCtor(function(resolve, reject) {
    var run = function() { try { resolve(callback()); } catch (err) { reject(err); } };
    if (!signal) { scheduleTimer(run, ms); return; }
    var onAbort = function() { reject(signal.reason); };
    if (typeof signal.addEventListener === "function") signal.addEventListener("abort", onAbort, { once: true });
    scheduleTimer(function() {
      if (typeof signal.removeEventListener === "function") signal.removeEventListener("abort", onAbort);
      if (!signal.aborted) run();
    }, ms);
  });
}
function schedulerYield() { return new PromiseCtor(function(resolve) { scheduleTimer(resolve, 0); }); }
defineMethod(Scheduler.prototype, "postTask", postTask); defineMethod(Scheduler.prototype, "yield", schedulerYield);
var scheduler = objectCreate(Scheduler.prototype); installGlobal("Scheduler", Scheduler, false); installGlobal("scheduler", scheduler, true);
function TaskSignal() { throw new g.TypeError("Illegal constructor"); }
var AbortSignalProto = (g.AbortSignal && g.AbortSignal.prototype) || EventTargetProto;
setupProto(TaskSignal, AbortSignalProto, "TaskSignal");
defineGetter(TaskSignal.prototype, "priority", function() { var v = slotGet(this, "__ks_priority"); return isPriority(v) ? v : "user-visible"; });
defineHandler(TaskSignal.prototype, "onprioritychange", "prioritychange"); installGlobal("TaskSignal", TaskSignal, false);
function TaskController() {
  if (!(this instanceof TaskController)) throw new g.TypeError("Failed to construct 'TaskController': Please use the 'new' operator.");
  var init = arguments.length > 0 ? arguments[0] : undefined;
  var opts = init === undefined || init === null ? {} : init, priority = parsePriority(opts.priority, "user-visible");
  var controller = new g.AbortController(), signal = controller.signal;
  try { if (g.Object.setPrototypeOf) g.Object.setPrototypeOf(signal, TaskSignal.prototype); } catch (x) {}
  setField(signal, "__ks_priority", priority); setField(this, "__ks_abortController", controller); setField(this, "__ks_signal", signal);
}
var AbortControllerProto = (g.AbortController && g.AbortController.prototype) || g.Object.prototype;
setupProto(TaskController, AbortControllerProto, "TaskController");
defineGetter(TaskController.prototype, "signal", function() { var s = slotGet(this, "__ks_signal"); return s === undefined ? null : s; });
function setTaskPriority(priority) {
  if (arguments.length < 1) throw new g.TypeError("Failed to execute 'setPriority' on 'TaskController': 1 argument required, but only 0 present.");
  var signal = this && slotGet(this, "__ks_signal"); if (!signal) throw new g.TypeError("Illegal invocation");
  var next = String(priority); if (!isPriority(next)) throw new g.TypeError("Invalid priority: " + next);
  var prev = isPriority(slotGet(signal, "__ks_priority")) ? slotGet(signal, "__ks_priority") : "user-visible";
  if (prev === next) return undefined;
  setField(signal, "__ks_priority", next);
  var event = makeEvent("prioritychange", false, false);
  try { defProp(event, "previousPriority", { value: prev, enumerable: true, configurable: true }); } catch (x) {}
  try { if (typeof signal.dispatchEvent === "function") signal.dispatchEvent(event); } catch (x) {}
}
defineMethod(TaskController.prototype, "setPriority", setTaskPriority); installGlobal("TaskController", TaskController, false);
function Navigation() { throw new g.TypeError("Illegal constructor"); }
function NavigationHistoryEntry() { throw new g.TypeError("Illegal constructor"); }
function NavigationActivation() { throw new g.TypeError("Illegal constructor"); }
function NavigationTransition() { throw new g.TypeError("Illegal constructor"); }
function NavigationDestination() { throw new g.TypeError("Illegal constructor"); }
function NavigateEvent(type, init) {
  if (!(this instanceof NavigateEvent)) throw new g.TypeError("Failed to construct 'NavigateEvent': Please use the 'new' operator.");
  return makeNavigateEvent(String(type), init || {});
}
function NavigationCurrentEntryChangeEvent(type, init) {
  if (!(this instanceof NavigationCurrentEntryChangeEvent)) throw new g.TypeError("Failed to construct 'NavigationCurrentEntryChangeEvent': Please use the 'new' operator.");
  return makeCurrentEntryChangeEvent(String(type), init || {});
}
setupProto(Navigation, EventTargetProto, "Navigation"); setupProto(NavigationHistoryEntry, EventTargetProto, "NavigationHistoryEntry");
setupProto(NavigationActivation, g.Object.prototype, "NavigationActivation"); setupProto(NavigationTransition, g.Object.prototype, "NavigationTransition");
setupProto(NavigationDestination, g.Object.prototype, "NavigationDestination"); setupProto(NavigateEvent, EventProto, "NavigateEvent");
setupProto(NavigationCurrentEntryChangeEvent, EventProto, "NavigationCurrentEntryChangeEvent");
var navState = null;
function nextKey(st) { st.keySeq = st.keySeq + 1; return "ks-key-" + st.keySeq; }
function createEntry(st, url, key, id, state, sameDoc) {
  return fillFields(objectCreate(NavigationHistoryEntry.prototype), { "__ks_url": url, "__ks_key": key, "__ks_id": id, "__ks_state": state, "__ks_sameDocument": sameDoc !== false, "__ks_index": -1, "__ks_nav": st });
}
function makeDestination(url, key, id, index, sameDoc, state) {
  return fillFields(objectCreate(NavigationDestination.prototype), { "__ks_url": url, "__ks_key": key,
    "__ks_id": id, "__ks_index": index, "__ks_sameDocument": sameDoc !== false, "__ks_state": state });
}
function destinationFromEntry(e) { return makeDestination(slotGet(e, "__ks_url"), slotGet(e, "__ks_key"), slotGet(e, "__ks_id"), slotGet(e, "__ks_index"), slotGet(e, "__ks_sameDocument"), slotGet(e, "__ks_state")); }
function makeActivation(from, entry, type) {
  return fillFields(objectCreate(NavigationActivation.prototype), { "__ks_from": from === undefined ? null : from,
    "__ks_entry": entry === undefined ? null : entry, "__ks_navigationType": type || "push" });
}
function makeTransition(type, from, to, committed, finished) {
  return fillFields(objectCreate(NavigationTransition.prototype), { "__ks_navigationType": type, "__ks_from": from === undefined ? null : from, "__ks_to": to, "__ks_committed": committed, "__ks_finished": finished });
}
function makeNavigateEvent(type, opts) {
  opts = opts || {};
  var ev = makeEvent(type, !!opts.bubbles, !!opts.cancelable);
  try { if (g.Object.setPrototypeOf) g.Object.setPrototypeOf(ev, NavigateEvent.prototype); } catch (x) {}
  var destination = opts.destination;
  if (!destination || typeof destination !== "object") {
    var cur = navState ? navState.entries[navState.index] : null;
    destination = cur ? destinationFromEntry(cur) : makeDestination(currentHref(), "", "", -1, true, undefined);
  }
  var signal = opts.signal && typeof opts.signal === "object" ? opts.signal : createAbortSignal();
  fillFields(ev, {
    "__ks_navigationType": opts.navigationType === undefined ? "push" : String(opts.navigationType),
    "__ks_destination": destination, "__ks_canIntercept": !!opts.canIntercept,
    "__ks_userInitiated": !!opts.userInitiated, "__ks_hashChange": !!opts.hashChange,
    "__ks_signal": signal, "__ks_formData": opts.formData === undefined ? null : opts.formData,
    "__ks_downloadRequest": opts.downloadRequest === undefined ? null : opts.downloadRequest,
    "__ks_info": opts.info, "__ks_hasUAVisualTransition": !!opts.hasUAVisualTransition,
    "__ks_sourceElement": opts.sourceElement === undefined ? null : opts.sourceElement,
    "__ks_intercepted": false });
  return ev;
}
function makeCurrentEntryChangeEvent(type, opts) {
  opts = opts || {};
  var ev = makeEvent(type, !!opts.bubbles, !!opts.cancelable);
  try { if (g.Object.setPrototypeOf) g.Object.setPrototypeOf(ev, NavigationCurrentEntryChangeEvent.prototype); } catch (x) {}
  return fillFields(ev, { "__ks_navigationType": opts.navigationType === undefined ? null : opts.navigationType, "__ks_from": opts.from === undefined ? null : opts.from });
}
function createNavState() {
  var st = { entries: [], index: 0, docId: "ks-id-1", keySeq: 0, transition: null, activation: null };
  var entry = createEntry(st, currentHref(), nextKey(st), st.docId, undefined, true);
  slotSet(entry, "__ks_index", 0);
  st.entries[st.entries.length] = entry;
  st.activation = makeActivation(null, entry, "push");
  return st;
}
function navStateOf(nav) { var st = nav ? slotGet(nav, "__ks_state") : undefined; if (!st) throw new g.TypeError("Illegal invocation"); return st; }
function fireEntryDispose(entry) { try { if (typeof entry.dispatchEvent === "function") entry.dispatchEvent(makeEvent("dispose", false, false)); } catch (x) {} }
function syncNavigation(nav) {
  var st = navStateOf(nav), href = currentHref(), cur = st.entries[st.index];
  if (cur && slotGet(cur, "__ks_url") === href) return st;
  for (var i = 0; i < st.entries.length; i++) if (slotGet(st.entries[i], "__ks_url") === href) { st.index = i; return st; }
  var length = 1;
  try { length = Number(g.history.length) || 1; } catch (x) {}
  if (length <= 1) {
    for (var j = 0; j < st.entries.length; j++) slotSet(st.entries[j], "__ks_index", -1);
    var fresh = createEntry(st, href, nextKey(st), st.docId, undefined, true);
    slotSet(fresh, "__ks_index", 0);
    st.entries = [fresh]; st.index = 0;
    st.activation = makeActivation(null, fresh, "push");
    st.transition = null;
  } else {
    if (st.index < st.entries.length - 1) {
      for (var k = st.index + 1; k < st.entries.length; k++) slotSet(st.entries[k], "__ks_index", -1);
      st.entries.length = st.index + 1;
    }
    var pushed = createEntry(st, href, nextKey(st), st.docId, undefined, true);
    st.entries[st.entries.length] = pushed; st.index = st.entries.length - 1; slotSet(pushed, "__ks_index", st.index);
  }
  return st;
}
function historyStateValue(v) { return v === undefined ? null : v; }
function applyPush(st, dest) {
  try { g.history.pushState(historyStateValue(slotGet(dest, "__ks_state")), "", slotGet(dest, "__ks_url")); } catch (x) {}
  if (st.index < st.entries.length - 1) {
    for (var i = st.index + 1; i < st.entries.length; i++) { slotSet(st.entries[i], "__ks_index", -1); fireEntryDispose(st.entries[i]); }
    st.entries.length = st.index + 1;
  }
  var entry = createEntry(st, slotGet(dest, "__ks_url"), slotGet(dest, "__ks_key"), slotGet(dest, "__ks_id"), slotGet(dest, "__ks_state"), slotGet(dest, "__ks_sameDocument"));
  st.entries[st.entries.length] = entry; st.index = st.entries.length - 1; slotSet(entry, "__ks_index", st.index);
  return entry;
}
function applyReplace(st, dest) {
  try { g.history.replaceState(historyStateValue(slotGet(dest, "__ks_state")), "", slotGet(dest, "__ks_url")); } catch (x) {}
  var old = st.entries[st.index] || null;
  var entry = createEntry(st, slotGet(dest, "__ks_url"), slotGet(dest, "__ks_key"), slotGet(dest, "__ks_id"), slotGet(dest, "__ks_state"), slotGet(dest, "__ks_sameDocument"));
  slotSet(entry, "__ks_index", st.index);
  if (old) { st.entries[st.index] = entry; slotSet(old, "__ks_index", -1); fireEntryDispose(old); } else { st.entries[st.entries.length] = entry; st.index = st.entries.length - 1; }
  return entry;
}
function applyReload(st, dest) {
  var entry = st.entries[st.index] || null;
  if (entry) {
    if (slotGet(dest, "__ks_state") !== undefined) { slotSet(entry, "__ks_state", slotGet(dest, "__ks_state")); try { g.history.replaceState(slotGet(dest, "__ks_state"), ""); } catch (x) {} }
    setField(entry, "__ks_url", slotGet(dest, "__ks_url"));
  }
  return entry;
}
function applyTraverse(st, dest) {
  var target = null;
  for (var i = 0; i < st.entries.length; i++) if (slotGet(st.entries[i], "__ks_key") === slotGet(dest, "__ks_key")) { target = st.entries[i]; break; }
  if (!target) return st.entries[st.index] || null;
  var delta = slotGet(target, "__ks_index") - st.index; st.index = slotGet(target, "__ks_index");
  if (delta !== 0) { try { g.history.go(delta); } catch (x) {} }
  if (currentHref() !== slotGet(target, "__ks_url")) { try { g.location.href = slotGet(target, "__ks_url"); } catch (x) {} }
  return target;
}
function dispatchNavigationError(nav, error) {
  var ev = makeEvent("navigateerror", false, false);
  try { defProp(ev, "error", { value: error, enumerable: true, configurable: true }); } catch (x) {}
  try { nav.dispatchEvent(ev); } catch (x) {}
}
function earlyErrorResult(reason) { var p = applyFn(promiseReject, PromiseCtor, [reason]); return { committed: p, finished: p }; }
function runNavigation(nav, config, apply) {
  var st = navStateOf(nav), fromEntry = st.entries[st.index] || null, destination = config.destination;
  var committedDeferred = deferred(), finishedDeferred = deferred();
  st.transition = makeTransition(config.navigationType, fromEntry, destination,
    applyFn(promiseThen, committedDeferred.promise, [function() { return undefined; }]),
    applyFn(promiseThen, finishedDeferred.promise, [function() { return undefined; }]));
  var controller = createAbortController();
  var event = makeNavigateEvent("navigate", { bubbles: false, cancelable: config.cancelable !== false,
    composed: false, navigationType: config.navigationType, destination: destination,
    canIntercept: true, userInitiated: false, hashChange: !!config.hashChange,
    signal: controller && controller.signal ? controller.signal : createAbortSignal(),
    formData: null, downloadRequest: null, info: config.info,
    hasUAVisualTransition: false, sourceElement: null });
  nav.dispatchEvent(event);
  if (event.defaultPrevented && !slotGet(event, "__ks_intercepted")) {
    var error = domException("AbortError", "Navigation was aborted.");
    if (controller && typeof controller.abort === "function") { try { controller.abort(error); } catch (x) {} }
    st.transition = null; dispatchNavigationError(nav, error);
    committedDeferred.reject(error); finishedDeferred.reject(error);
    return { committed: committedDeferred.promise, finished: finishedDeferred.promise };
  }
  var entry = apply(st, fromEntry, destination);
  st.activation = makeActivation(fromEntry, entry, config.navigationType);
  var changeType = config.changeType === undefined ? config.navigationType : config.changeType;
  nav.dispatchEvent(makeCurrentEntryChangeEvent("currententrychange",
    { bubbles: false, cancelable: false, navigationType: changeType, from: fromEntry }));
  committedDeferred.resolve(entry);
  nav.dispatchEvent(makeEvent("navigatesuccess", false, false));
  st.transition = null; finishedDeferred.resolve(entry);
  return { committed: committedDeferred.promise, finished: finishedDeferred.promise };
}
function entries() {
  var st = syncNavigation(this), src = st.entries, out = [];
  for (var i = 0; i < src.length; i++) out[i] = src[i];
  return out;
}
function navigate(url) {
  if (arguments.length < 1) throw new g.TypeError("Failed to execute 'navigate' on 'Navigation': 1 argument required, but only 0 present.");
  var nav = this, st = syncNavigation(nav);
  var options = arguments.length > 1 && arguments[1] !== undefined && arguments[1] !== null ? arguments[1] : {};
  var cur = st.entries[st.index] || null, base = cur ? slotGet(cur, "__ks_url") : currentHref();
  var targetUrl = resolveUrl(url, base);
  if (targetUrl === null) return earlyErrorResult(domException("SyntaxError", "Failed to parse URL."));
  var behavior = options.history;
  if (behavior === undefined || behavior === null) behavior = "auto";
  behavior = String(behavior);
  if (behavior !== "auto" && behavior !== "push" && behavior !== "replace") throw new g.TypeError("Failed to execute 'navigate' on 'Navigation': Invalid history behavior '" + behavior + "'.");
  var replace = behavior === "replace", key = nextKey(st);
  var destination = makeDestination(targetUrl, key, st.docId, replace ? st.index : st.index + 1, true, options.state);
  return runNavigation(nav, { navigationType: replace ? "replace" : "push", destination: destination,
    info: options.info, hashChange: isHashChange(base, targetUrl) }, replace ? applyReplace : applyPush);
}
function reload() {
  var nav = this, st = syncNavigation(nav), cur = st.entries[st.index] || null;
  if (!cur) return earlyErrorResult(domException("InvalidStateError", "No current entry."));
  var options = arguments.length > 0 && arguments[0] !== undefined && arguments[0] !== null ? arguments[0] : {};
  var stateValue = options.state !== undefined ? options.state : slotGet(cur, "__ks_state");
  var destination = makeDestination(slotGet(cur, "__ks_url"), slotGet(cur, "__ks_key"), slotGet(cur, "__ks_id"), st.index, true, stateValue);
  return runNavigation(nav, { navigationType: "reload", destination: destination, info: options.info, hashChange: false }, applyReload);
}
function traverseIndex(nav, st, targetIndex, options) {
  var target = st.entries[targetIndex], from = st.entries[st.index] || null;
  if (!target) return earlyErrorResult(domException("InvalidStateError", "No such entry."));
  return runNavigation(nav, { navigationType: "traverse", destination: destinationFromEntry(target),
    info: options && options.info, hashChange: isHashChange(from ? slotGet(from, "__ks_url") : currentHref(), slotGet(target, "__ks_url")) }, applyTraverse);
}
function back() {
  var nav = this, st = syncNavigation(nav);
  return st.index <= 0 ? earlyErrorResult(domException("InvalidStateError", "Cannot go back.")) : traverseIndex(nav, st, st.index - 1, arguments[0]);
}
function forward() {
  var nav = this, st = syncNavigation(nav);
  return st.index >= st.entries.length - 1 ? earlyErrorResult(domException("InvalidStateError", "Cannot go forward.")) : traverseIndex(nav, st, st.index + 1, arguments[0]);
}
function traverseTo(key) {
  if (arguments.length < 1) throw new g.TypeError("Failed to execute 'traverseTo' on 'Navigation': 1 argument required, but only 0 present.");
  var nav = this, st = syncNavigation(nav), text = String(key), targetIndex = -1;
  for (var i = 0; i < st.entries.length; i++) if (slotGet(st.entries[i], "__ks_key") === text) { targetIndex = i; break; }
  if (targetIndex < 0) return earlyErrorResult(domException("InvalidStateError", "No entry with key '" + text + "'."));
  if (targetIndex === st.index) { var p = applyFn(promiseResolve, PromiseCtor, [st.entries[st.index]]); return { committed: p, finished: p }; }
  return traverseIndex(nav, st, targetIndex, arguments[1]);
}
function updateCurrentEntry(options) {
  if (arguments.length < 1) throw new g.TypeError("Failed to execute 'updateCurrentEntry' on 'Navigation': 1 argument required, but only 0 present.");
  var nav = this, st = syncNavigation(nav), opts = options === undefined || options === null ? {} : options;
  if (opts.state === undefined) throw new g.TypeError("Failed to execute 'updateCurrentEntry' on 'Navigation': required member state is undefined.");
  var cur = st.entries[st.index] || null;
  if (!cur) return undefined;
  slotSet(cur, "__ks_state", opts.state);
  try { g.history.replaceState(opts.state, ""); } catch (x) {}
  nav.dispatchEvent(makeCurrentEntryChangeEvent("currententrychange", { bubbles: false, cancelable: false, navigationType: null, from: cur }));
}
defineGetter(Navigation.prototype, "currentEntry", function() { var st = syncNavigation(this); return st.entries[st.index] || null; });
defineGetter(Navigation.prototype, "transition", function() { return syncNavigation(this).transition; });
defineGetter(Navigation.prototype, "activation", function() { var a = syncNavigation(this).activation; return a === undefined ? null : a; });
defineGetter(Navigation.prototype, "canGoBack", function() { return syncNavigation(this).index > 0; });
defineGetter(Navigation.prototype, "canGoForward", function() { var st = syncNavigation(this); return st.index < st.entries.length - 1; });
defineMethod(Navigation.prototype, "entries", entries); defineMethod(Navigation.prototype, "updateCurrentEntry", updateCurrentEntry);
defineMethod(Navigation.prototype, "navigate", navigate); defineMethod(Navigation.prototype, "reload", reload);
defineMethod(Navigation.prototype, "traverseTo", traverseTo); defineMethod(Navigation.prototype, "back", back);
defineMethod(Navigation.prototype, "forward", forward);
defineHandler(Navigation.prototype, "onnavigate", "navigate"); defineHandler(Navigation.prototype, "onnavigatesuccess", "navigatesuccess");
defineHandler(Navigation.prototype, "onnavigateerror", "navigateerror"); defineHandler(Navigation.prototype, "oncurrententrychange", "currententrychange");
fieldGetter(NavigationHistoryEntry.prototype, "url", "__ks_url", null); fieldGetter(NavigationHistoryEntry.prototype, "key", "__ks_key", "");
fieldGetter(NavigationHistoryEntry.prototype, "id", "__ks_id", ""); fieldGetter(NavigationHistoryEntry.prototype, "index", "__ks_index", -1);
boolGetter(NavigationHistoryEntry.prototype, "sameDocument", "__ks_sameDocument");
function entryGetState() { return cloneState(slotGet(this, "__ks_state")); }
defineMethod(NavigationHistoryEntry.prototype, "getState", entryGetState); defineHandler(NavigationHistoryEntry.prototype, "ondispose", "dispose");
fieldGetter(NavigationDestination.prototype, "url", "__ks_url", ""); fieldGetter(NavigationDestination.prototype, "key", "__ks_key", "");
fieldGetter(NavigationDestination.prototype, "id", "__ks_id", ""); fieldGetter(NavigationDestination.prototype, "index", "__ks_index", -1);
boolGetter(NavigationDestination.prototype, "sameDocument", "__ks_sameDocument");
function destinationGetState() { return cloneState(slotGet(this, "__ks_state")); }
defineMethod(NavigationDestination.prototype, "getState", destinationGetState);
fieldGetter(NavigationActivation.prototype, "from", "__ks_from", null); fieldGetter(NavigationActivation.prototype, "entry", "__ks_entry", null);
fieldGetter(NavigationActivation.prototype, "navigationType", "__ks_navigationType", "");
fieldGetter(NavigationTransition.prototype, "navigationType", "__ks_navigationType", "");
fieldGetter(NavigationTransition.prototype, "from", "__ks_from", null); fieldGetter(NavigationTransition.prototype, "to", "__ks_to", null);
fieldGetter(NavigationTransition.prototype, "committed", "__ks_committed", undefined); fieldGetter(NavigationTransition.prototype, "finished", "__ks_finished", undefined);
fieldGetter(NavigateEvent.prototype, "navigationType", "__ks_navigationType", ""); fieldGetter(NavigateEvent.prototype, "destination", "__ks_destination", null);
boolGetter(NavigateEvent.prototype, "canIntercept", "__ks_canIntercept"); boolGetter(NavigateEvent.prototype, "userInitiated", "__ks_userInitiated");
boolGetter(NavigateEvent.prototype, "hashChange", "__ks_hashChange"); fieldGetter(NavigateEvent.prototype, "signal", "__ks_signal", undefined);
fieldGetter(NavigateEvent.prototype, "formData", "__ks_formData", null); fieldGetter(NavigateEvent.prototype, "downloadRequest", "__ks_downloadRequest", null);
fieldGetter(NavigateEvent.prototype, "info", "__ks_info", undefined); boolGetter(NavigateEvent.prototype, "hasUAVisualTransition", "__ks_hasUAVisualTransition");
fieldGetter(NavigateEvent.prototype, "sourceElement", "__ks_sourceElement", null);
function navigateEventIntercept() { if (this && typeof this === "object") setField(this, "__ks_intercepted", true); return undefined; }
function navigateEventScroll() { return undefined; }
defineMethod(NavigateEvent.prototype, "intercept", navigateEventIntercept); defineMethod(NavigateEvent.prototype, "scroll", navigateEventScroll);
fieldGetter(NavigationCurrentEntryChangeEvent.prototype, "navigationType", "__ks_navigationType", null);
fieldGetter(NavigationCurrentEntryChangeEvent.prototype, "from", "__ks_from", null);
navState = createNavState();
var navigation = objectCreate(Navigation.prototype);
setField(navigation, "__ks_state", navState);
installGlobal("Navigation", Navigation, false); installGlobal("NavigationHistoryEntry", NavigationHistoryEntry, false);
installGlobal("NavigationActivation", NavigationActivation, false); installGlobal("NavigationTransition", NavigationTransition, false);
installGlobal("NavigationDestination", NavigationDestination, false); installGlobal("NavigateEvent", NavigateEvent, false);
installGlobal("NavigationCurrentEntryChangeEvent", NavigationCurrentEntryChangeEvent, false);
installGlobal("navigation", navigation, true);
ks.viewportNavReady = true;
})"##;
