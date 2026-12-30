// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! WebMCP `ModelContext`, `Tool`, `ToolActivatedEvent` and `ToolCancelEvent` bindings.
//! Implemented as an in-realm script so WebIDL dictionaries, promises and events match the page.

use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;

use crate::state::{WaveWindState, install_method, with_state_mut};

use super::helpers::{arg_string, global_object_id};

const MODEL_CONTEXT_JS: &str = r##"(function(g) {
"use strict";
if (g.__ks_model_context_installed) return;
try { Object.defineProperty(g, "__ks_model_context_installed", { value: true, writable: false, enumerable: false, configurable: false }); }
catch (e) { g.__ks_model_context_installed = true; }
var O = g.Object, defineProperty = O.defineProperty, getOwnPropertyDescriptor = O.getOwnPropertyDescriptor;
var hasOwn = function(o, k) { return O.prototype.hasOwnProperty.call(o, k); };
var contexts = new WeakMap();
var docContexts = new WeakMap();
var toolSlots = new WeakMap();
var handlers = new WeakMap();
var activeForms = new WeakMap();
var activeToolExecutions = new g.Map();
var mainContext = null;
var declarativeWatchActive = false;
var declarativeWatchRevision = 0;
var NAME_OK = /^[A-Za-z0-9_.\-]+$/;
var MAX_NAME = 128;
var MAX_HOPS = 10000;

function finiteNumber(value) {
  var n = Number(value);
  return n === n && n !== Infinity && n !== -Infinity;
}
function domError(name, message) { return new g.DOMException(message, name); }
function typeError(message) { return new g.TypeError(message); }
function isObjectLike(v) { return v !== null && typeof v === "object"; }
function isObjectOrFunction(v) { return v !== null && (typeof v === "object" || typeof v === "function"); }
function toDomString(v, what) {
  if (typeof v === "symbol") throw typeError(what + " cannot be a Symbol");
  return String(v);
}
function toUSVString(s) {
  var out = "", i = 0, n = s.length;
  while (i < n) {
    var c = s.charCodeAt(i);
    if (c >= 0xD800 && c <= 0xDBFF) {
      var next = i + 1 < n ? s.charCodeAt(i + 1) : 0;
      if (next >= 0xDC00 && next <= 0xDFFF) {
        out += s.charAt(i) + s.charAt(i + 1);
        i += 2;
        continue;
      }
      out += "\uFFFD";
    } else if (c >= 0xDC00 && c <= 0xDFFF) {
      out += "\uFFFD";
    } else {
      out += s.charAt(i);
    }
    i += 1;
  }
  return out;
}
function setFunctionMeta(fn, name, length) {
  try { defineProperty(fn, "length", { value: length, writable: false, enumerable: false, configurable: true }); } catch (e) {}
  try { defineProperty(fn, "name", { value: name, writable: false, enumerable: false, configurable: true }); } catch (e) {}
  return fn;
}
function defineMethod(proto, name, fn, length) {
  setFunctionMeta(fn, name, length);
  defineProperty(proto, name, { value: fn, writable: true, enumerable: true, configurable: true });
}
function defineGetter(proto, name, fn) {
  setFunctionMeta(fn, "get " + name, 0);
  defineProperty(proto, name, { get: fn, enumerable: true, configurable: true });
}
function defineAccessor(proto, name, getFn, setFn) {
  setFunctionMeta(getFn, "get " + name, 0);
  setFunctionMeta(setFn, "set " + name, 1);
  defineProperty(proto, name, { get: getFn, set: setFn, enumerable: true, configurable: true });
}
function setupInterface(ctor, proto, name, length, parentProto) {
  if (parentProto) { try { O.setPrototypeOf(proto, parentProto); } catch (e) {} }
  defineProperty(proto, "constructor", { value: ctor, writable: true, enumerable: false, configurable: true });
  try { ctor.prototype = proto; } catch (e) {}
  try { defineProperty(ctor, "prototype", { value: proto, writable: false, enumerable: false, configurable: false }); } catch (e) {}
  setFunctionMeta(ctor, name, length);
  defineProperty(g, name, { value: ctor, writable: true, enumerable: false, configurable: true });
  try {
    var sym = g.Symbol && g.Symbol.toStringTag;
    if (sym) defineProperty(proto, sym, { value: name, writable: false, enumerable: false, configurable: true });
  } catch (e) {}
}
function microtask(fn) { g.Promise.resolve().then(fn); }
function queueTask(fn) { g.setTimeout(fn, 0); }

function connectedTo(node, root) {
  var cur = node, hops = 0;
  while (cur && hops++ < MAX_HOPS) {
    if (cur === root) return true;
    var parent = null;
    try { parent = cur.parentNode; } catch (e) { parent = null; }
    if (parent) { cur = parent; continue; }
    try { cur = cur.host || null; } catch (e) { cur = null; }
  }
  return false;
}
function isFullyActive(doc) {
  if (!isObjectLike(doc)) return false;
  var main = null;
  try { main = g.document; } catch (e) { main = null; }
  if (!main) return false;
  if (doc === main) return true;
  var frames = [];
  try { frames = main.querySelectorAll("iframe"); } catch (e) { return false; }
  for (var i = 0; i < frames.length; i++) {
    var frame = frames[i];
    if (!connectedTo(frame, main)) continue;
    var cd = null;
    try { cd = frame.contentDocument; } catch (e) { cd = null; }
    if (cd === doc) return true;
  }
  return false;
}
function documentOrigin() {
  var out = "";
  try { if (typeof g.origin === "string" && g.origin !== "null") out = g.origin; } catch (e) {}
  if (!out) {
    try { if (g.location && g.location.href) out = new g.URL(g.location.href).origin; } catch (e) {}
  }
  return out && out !== "null" ? String(out) : "";
}
function hasUnpairedSurrogate(value) {
  var s = String(value), i = 0, n = s.length;
  while (i < n) {
    var c = s.charCodeAt(i);
    if (c >= 0xD800 && c <= 0xDBFF) {
      var next = i + 1 < n ? s.charCodeAt(i + 1) : 0;
      if (next < 0xDC00 || next > 0xDFFF) return true;
      i += 2;
      continue;
    }
    if (c >= 0xDC00 && c <= 0xDFFF) return true;
    i += 1;
  }
  return false;
}
function authorityLooksValid(raw) {
  var s = String(raw);
  if (s.indexOf("\uFFFD") >= 0) return false;
  var m = /^[a-zA-Z][a-zA-Z0-9+.\-]*:\/\/([^\/?#]*)/.exec(s);
  if (!m) return true;
  var authority = m[1];
  var at = authority.lastIndexOf("@");
  if (at >= 0) authority = authority.slice(at + 1);
  if (!authority) return false;
  var host = authority, port = null;
  if (authority.charAt(0) === "[") {
    var end = authority.indexOf("]");
    if (end < 0) return false;
    host = authority.slice(0, end + 1);
    var rest = authority.slice(end + 1);
    if (rest) {
      if (rest.charAt(0) !== ":") return false;
      port = rest.slice(1);
    }
  } else {
    var colon = authority.lastIndexOf(":");
    if (colon >= 0) {
      host = authority.slice(0, colon);
      port = authority.slice(colon + 1);
    }
  }
  if (!host) return false;
  if (port !== null && !/^[0-9]*$/.test(port)) return false;
  return true;
}
function isTrustworthyOrigin(input) {
  if (hasUnpairedSurrogate(input)) return false;
  if (!authorityLooksValid(input)) return false;
  var u;
  try { u = new g.URL(input); } catch (e) { return false; }
  if (u.origin === "null") return false;
  var scheme = String(u.protocol).toLowerCase();
  if (scheme === "https:" || scheme === "wss:") return true;
  if (scheme === "http:" || scheme === "ws:") {
    var host = String(u.hostname).toLowerCase();
    if (host === "localhost" || host === "127.0.0.1" || host === "[::1]" || host === "::1") return true;
    return host.length > 10 && host.slice(host.length - 10) === ".localhost";
  }
  return false;
}
function extractAbortReason(signal) {
  var r = signal && signal.reason;
  if (r !== undefined && r !== null) return r;
  return domError("AbortError", "aborted");
}
function optionsDictionary(options, op) {
  if (options === undefined || options === null) return {};
  if (!isObjectOrFunction(options)) throw typeError(op + ": options is not an object");
  return options;
}
function signalMember(options, op) {
  var signal = options.signal;
  if (signal === undefined) return undefined;
  if (!isObjectLike(signal) || typeof signal.addEventListener !== "function") {
    throw typeError(op + ": options.signal is not an AbortSignal");
  }
  return signal;
}
function originSequence(value, what) {
  if (value === undefined) return undefined;
  if (!g.Array.isArray(value)) throw typeError(what + " must be a sequence");
  var out = [];
  for (var i = 0; i < value.length; i++) out.push(toUSVString(toDomString(value[i], what)));
  return out;
}

function convertAnnotations(value) {
  if (value === undefined) return null;
  if (value !== null && !isObjectOrFunction(value)) throw typeError("registerTool: tool.annotations is not an object");
  var a = isObjectOrFunction(value) ? value : {};
  return {
    consequentialHint: Boolean(a.consequentialHint),
    debugging: Boolean(a.debugging),
    readOnlyHint: Boolean(a.readOnlyHint),
    untrustedContentHint: Boolean(a.untrustedContentHint)
  };
}
function convertSchema(value, what) {
  if (value === undefined) return undefined;
  if (!isObjectOrFunction(value)) throw typeError("registerTool: " + what + " is not an object");
  return value;
}
function convertTool(tool) {
  if (tool !== undefined && tool !== null && !isObjectOrFunction(tool)) {
    throw typeError("registerTool: tool is not an object");
  }
  var t = isObjectOrFunction(tool) ? tool : {};
  var annotations = convertAnnotations(t.annotations);
  var description = t.description;
  if (description === undefined) throw typeError("registerTool: tool.description is required");
  var descriptionString = toDomString(description, "registerTool: tool.description");
  var execute = t.execute;
  if (typeof execute !== "function") throw typeError("registerTool: tool.execute must be a function");
  var inputSchema = convertSchema(t.inputSchema, "tool.inputSchema");
  var name = t.name;
  if (name === undefined) throw typeError("registerTool: tool.name is required");
  var nameString = toDomString(name, "registerTool: tool.name");
  var outputSchema = convertSchema(t.outputSchema, "tool.outputSchema");
  var title = t.title;
  return {
    name: nameString,
    title: title === undefined ? null : toUSVString(toDomString(title, "registerTool: tool.title")),
    description: descriptionString,
    inputSchema: inputSchema,
    outputSchema: outputSchema,
    execute: execute,
    annotations: annotations
  };
}
function serializeSchema(schema, what) {
  if (schema === undefined) return "";
  var json;
  try { json = g.JSON.stringify(schema); } catch (e) { throw typeError("registerTool: " + what + " is not JSON-serializable"); }
  if (json === undefined) throw typeError("registerTool: " + what + " is not JSON-serializable");
  return json;
}
function validateTool(tool, registry) {
  var name = tool.name;
  if (registry[name] !== undefined) {
    throw domError("InvalidStateError", "registerTool: a tool named \"" + name + "\" is already registered");
  }
  if (name === "" || name.length > MAX_NAME || !NAME_OK.test(name)) {
    throw domError("InvalidStateError", "registerTool: invalid tool name \"" + name + "\"");
  }
  if (tool.description === "") {
    throw domError("InvalidStateError", "registerTool: the description must be non-empty");
  }
  return {
    id: {},
    name: name,
    title: tool.title === null ? "" : tool.title,
    description: tool.description,
    inputSchema: serializeSchema(tool.inputSchema, "inputSchema"),
    outputSchema: serializeSchema(tool.outputSchema, "outputSchema"),
    execute: tool.execute,
    annotations: tool.annotations,
    origin: documentOrigin()
  };
}
function parseSchema(json) {
  if (json === "") return null;
  try { return g.JSON.parse(json); } catch (e) { return null; }
}
function copyAnnotations(a) {
  if (a === null) return null;
  return {
    readOnlyHint: a.readOnlyHint,
    untrustedContentHint: a.untrustedContentHint,
    consequentialHint: a.consequentialHint,
    debugging: a.debugging
  };
}
function mintTool(slots) {
  var tool = O.create(Tool.prototype);
  toolSlots.set(tool, slots);
  return tool;
}
function requireToolSlots(value) {
  if (!isObjectLike(value)) throw typeError("Illegal invocation");
  var slots = toolSlots.get(value);
  if (!slots) throw typeError("Illegal invocation");
  return slots;
}
function contextState(value) {
  if (!isObjectLike(value)) throw typeError("Illegal invocation");
  var st = contexts.get(value);
  if (!st) throw typeError("Illegal invocation");
  return st;
}

function eventHandler(ctx, type) {
  var map = handlers.get(ctx);
  if (!map || map[type] === undefined) return null;
  return map[type];
}
function setEventHandler(ctx, type, value) {
  var map = handlers.get(ctx);
  if (!map) { map = {}; handlers.set(ctx, map); }
  var handler = typeof value === "function" ? value : null;
  var key = "listener:" + type;
  if (map[key] && typeof ctx.removeEventListener === "function") {
    try { ctx.removeEventListener(type, map[key]); } catch (e) {}
  }
  map[key] = null;
  map[type] = handler;
  if (handler && typeof ctx.addEventListener === "function") {
    var wrapper = function(ev) {
      var current = map[type];
      if (typeof current === "function") return current.call(ctx, ev);
      return null;
    };
    map[key] = wrapper;
    try { ctx.addEventListener(type, wrapper); } catch (e) {}
  }
}
function dispatchAt(ctx, ev) {
  try { ctx.dispatchEvent(ev); } catch (e) {}
}
function dispatchToolChange(ctx) {
  var ev;
  try { ev = new g.Event("toolchange", {}); } catch (e) { return; }
  try { ev.__ks_isTrusted = true; } catch (e) {}
  dispatchAt(ctx, ev);
}
function notifyChanged(ctx) {
  var st = contexts.get(ctx);
  if (!st || st.changeQueued) return;
  st.changeQueued = true;
  microtask(function() {
    st.changeQueued = false;
    if (!contexts.has(ctx)) return;
    dispatchToolChange(ctx);
  });
}
function makeToolEventCtor(interfaceName) {
  var proto = O.create(g.Event.prototype);
  function Ctor(type, init) {
    if (!(this instanceof Ctor)) {
      throw typeError("Failed to construct '" + interfaceName + "': Please use the 'new' operator.");
    }
    if (arguments.length < 1) {
      throw typeError("Failed to construct '" + interfaceName + "': 1 argument required, but only 0 present.");
    }
    var event = new g.Event(type, init || {});
    O.setPrototypeOf(event, proto);
    var toolName = "";
    if (init && isObjectLike(init) && init.toolName !== undefined) toolName = toDomString(init.toolName, interfaceName + ".toolName");
    defineProperty(event, "toolName", { value: toolName, writable: false, enumerable: true, configurable: true });
    return event;
  }
  setupInterface(Ctor, proto, interfaceName, 1, null);
  try { if (g.Event) O.setPrototypeOf(Ctor, g.Event); } catch (e) {}
  defineGetter(proto, "toolName", function() {
    if (!(this instanceof Ctor)) throw typeError("Illegal invocation");
    return hasOwn(this, "toolName") ? String(this.toolName) : "";
  });
  return Ctor;
}

var ToolActivatedEvent = makeToolEventCtor("ToolActivatedEvent");
var ToolCancelEvent = makeToolEventCtor("ToolCancelEvent");

function dispatchToolEvent(ctx, type, toolName) {
  var Ctor = type === "toolactivated" ? ToolActivatedEvent : ToolCancelEvent;
  var ev;
  try { ev = new Ctor(type, { toolName: toolName }); } catch (e) { return; }
  try { ev.__ks_isTrusted = true; } catch (e) {}
  dispatchAt(ctx, ev);
}

function serializeToolResult(value) {
  if (value === undefined) return "";
  if (typeof value === "string") return value;
  try {
    var json = g.JSON.stringify(value);
    return json === undefined ? null : json;
  } catch (e) {
    return null;
  }
}
function runExecution(targetCtx, toolName, exec, args, signal) {
  return new g.Promise(function(resolve, reject) {
    var settled = false;
    var callbackSettled = false;
    var execController;
    try { execController = new g.AbortController(); }
    catch (e) { reject(domError("OperationError", "executeTool: AbortController is unavailable")); return; }
    var onAbort = null;
    var detach = function() {
      if (onAbort && signal && typeof signal.removeEventListener === "function") {
        try { signal.removeEventListener("abort", onAbort); } catch (e) {}
      }
      onAbort = null;
    };
    var settleInTask = function(settle) {
      queueTask(function() {
        if (settled) return;
        settled = true;
        detach();
        settle();
      });
    };
    if (signal && typeof signal.addEventListener === "function") {
      onAbort = function() {
        if (settled) return;
        settled = true;
        detach();
        reject(extractAbortReason(signal));
        if (callbackSettled) return;
        queueTask(function() {
          if (callbackSettled) return;
          try { execController.abort(); } catch (e) {}
          dispatchToolEvent(targetCtx, "toolcancel", toolName);
        });
      };
      try { signal.addEventListener("abort", onAbort); } catch (e) {}
    }
    microtask(function() {
      var pending;
      try { pending = exec(args, { signal: execController.signal }); }
      catch (err) { pending = g.Promise.reject(err); }
      dispatchToolEvent(targetCtx, "toolactivated", toolName);
      g.Promise.resolve(pending).then(
        function(value) {
          callbackSettled = true;
          if (settled) return;
          var result = serializeToolResult(value);
          if (result === null) {
            settleInTask(function() { reject(domError("OperationError", "executeTool: the tool result is not JSON-serializable")); });
          } else {
            settleInTask(function() { resolve(result); });
          }
        },
        function(err) {
          callbackSettled = true;
          if (settled) return;
          if (err && isObjectLike(err) && err.__ks_declarativeCancel) {
            settled = true;
            detach();
            reject(err);
            try { execController.abort(); } catch (e) {}
            queueTask(function() { dispatchToolEvent(targetCtx, "toolcancel", toolName); });
            return;
          }
          settleInTask(function() { reject(domError("OperationError", "executeTool: the tool's execute callback rejected")); });
        }
      );
    });
  });
}

function getAttr(form, name) {
  try {
    if (typeof form.getAttribute === "function") return form.getAttribute(name);
  } catch (e) {}
  try {
    var attr = form[name];
    return attr === undefined || attr === null ? null : String(attr);
  } catch (e) { return null; }
}
function formMarkup(form) {
  try { return String(form.outerHTML || ""); } catch (e) { return ""; }
}
function controlList(form) {
  var out = [];
  try {
    var els = form.elements;
    if (els) {
      for (var i = 0; i < els.length; i++) out.push(els[i]);
      if (out.length > 0 || (els.length === 0 && form.querySelectorAll)) {
        if (out.length > 0) return out;
      }
    }
  } catch (e) {}
  try {
    var list = form.querySelectorAll("input,textarea,select,button");
    for (var j = 0; j < list.length; j++) out.push(list[j]);
  } catch (e) {}
  return out;
}
function declarativeSchema(form) {
  var properties = {};
  var required = [];
  var controls = controlList(form);
  for (var i = 0; i < controls.length; i++) {
    var control = controls[i];
    if (!control) continue;
    var name = "";
    try { name = control.name === undefined || control.name === null ? "" : String(control.name); } catch (e) { name = ""; }
    if (!name) { name = getAttr(control, "name") || ""; }
    if (!name) continue;
    if (control.disabled === true) continue;
    var tag = String(control.localName || "").toLowerCase();
    var type = String(control.type || "").toLowerCase();
    if (tag === "button" || type === "submit" || type === "reset" || type === "button" || type === "image" || type === "hidden") continue;
    if (type === "file") continue;
    var property = { type: "string" };
    if (type === "checkbox") {
      property = { type: "boolean" };
    } else if (type === "number" || type === "range") {
      property = { type: "number" };
      if (control.min !== "" && finiteNumber(control.min)) property.minimum = Number(control.min);
      if (control.max !== "" && finiteNumber(control.max)) property.maximum = Number(control.max);
    } else if (type === "radio") {
      var current = properties[name];
      var values = current && g.Array.isArray(current["enum"]) ? current["enum"].slice() : [];
      var value = String(control.value === undefined || control.value === null ? "on" : control.value);
      if (values.indexOf(value) < 0) values.push(value);
      property = { type: "string", "enum": values };
    } else if (tag === "select") {
      var options = [];
      var list = [];
      try { list = control.options || []; } catch (e) { list = []; }
      for (var j = 0; j < list.length; j++) {
        if (list[j] && list[j].disabled !== true) options.push(String(list[j].value === undefined ? "" : list[j].value));
      }
      var item = { type: "string" };
      if (options.length > 0) item["enum"] = options;
      property = control.multiple === true ? { type: "array", items: item } : item;
    } else if (type === "email") {
      property.format = "email";
    }
    var description = getAttr(control, "toolparamdescription");
    if (description) property.description = description;
    properties[name] = property;
    if (control.required === true && required.indexOf(name) < 0) required.push(name);
  }
  var schema = { type: "object", properties: properties };
  if (required.length > 0) schema.required = required;
  return schema;
}
function rejectedMarkup(st, form) {
  for (var i = 0; i < st.rejected.length; i++) {
    if (st.rejected[i].form === form) return st.rejected[i];
  }
  return null;
}
function setRejected(st, form, markup) {
  var item = rejectedMarkup(st, form);
  if (item) { item.markup = markup; return; }
  st.rejected.push({ form: form, markup: markup });
}
function clearRejected(st, form) {
  for (var i = 0; i < st.rejected.length; i++) {
    if (st.rejected[i].form === form) { st.rejected.splice(i, 1); return; }
  }
}
function scanDeclarative(ctx, st) {
  var found = O.create(null);
  var forms = [];
  try {
    var list = st.doc.querySelectorAll("form[toolname][tooldescription]");
    for (var i = 0; i < list.length; i++) forms.push(list[i]);
  } catch (e) { return found; }
  var candidates = [];
  for (var j = 0; j < forms.length; j++) {
    var form = forms[j];
    var name = getAttr(form, "toolname") || "";
    var description = getAttr(form, "tooldescription") || "";
    if (!name || !description || name.length > MAX_NAME || !NAME_OK.test(name)) continue;
    candidates.push({ form: form, name: name, description: description });
  }
  var ordered = [];
  for (var h = 0; h < candidates.length; h++) {
    var holder = candidates[h];
    var prevEntry = st.entries[holder.name];
    if (prevEntry && prevEntry.form === holder.form) ordered.push(holder);
  }
  for (var o = 0; o < candidates.length; o++) {
    var other = candidates[o];
    var prevOther = st.entries[other.name];
    if (!(prevOther && prevOther.form === other.form)) ordered.push(other);
  }
  for (var k = 0; k < ordered.length; k++) {
    var c = ordered[k];
    if (st.tools[c.name] !== undefined || found[c.name] !== undefined) {
      setRejected(st, c.form, formMarkup(c.form));
      continue;
    }
    var rejected = rejectedMarkup(st, c.form);
    if (rejected) {
      if (rejected.markup === formMarkup(c.form)) continue;
      clearRejected(st, c.form);
    }
    var autosubmit = false;
    try { autosubmit = typeof c.form.hasAttribute === "function" ? c.form.hasAttribute("toolautosubmit") : getAttr(c.form, "toolautosubmit") !== null; } catch (e) { autosubmit = false; }
    var title = getAttr(c.form, "tooltitle") || "";
    var schema = declarativeSchema(c.form);
    var descriptor = { name: c.name, description: c.description, inputSchema: schema };
    if (autosubmit) descriptor.annotations = { autosubmit: true };
    var nodeId = 0;
    try { if (typeof g.__ks_modelContextNodeId === "function") nodeId = g.__ks_modelContextNodeId(c.form); } catch (e) { nodeId = 0; }
    if (typeof nodeId === "number" && nodeId > 0) descriptor.backendNodeId = nodeId;
    var before = st.entries[c.name];
    var id = before && before.form === c.form ? before.id : {};
    var sig = "";
    try { sig = g.JSON.stringify([descriptor, title, autosubmit]); } catch (e) { sig = c.name + "|" + title + "|" + c.description; }
    found[c.name] = {
      id: id, form: c.form, name: c.name, title: title, description: c.description,
      autosubmit: autosubmit, schema: schema, descriptor: descriptor, sig: sig
    };
  }
  return found;
}

function pendingFor(st, form, create) {
  for (var i = 0; i < st.pending.length; i++) {
    if (st.pending[i].form === form) return st.pending[i];
  }
  if (!create) return null;
  var entry = { form: form, cancels: [] };
  st.pending.push(entry);
  return entry;
}
function removePendingIfEmpty(st, entry) {
  if (entry.cancels.length !== 0) return;
  for (var i = 0; i < st.pending.length; i++) {
    if (st.pending[i] === entry) { st.pending.splice(i, 1); return; }
  }
}
function cancelPendingForForm(st, form) {
  var entry = pendingFor(st, form, false);
  if (!entry) return;
  var list = entry.cancels.slice();
  for (var i = 0; i < list.length; i++) {
    try { list[i](); } catch (e) {}
  }
}
function refreshDeclarative(ctx, st, notify) {
  var prev = st.entries;
  var next = scanDeclarative(ctx, st);
  st.entries = next;
  for (var name in prev) {
    var before = prev[name];
    var after = next[name];
    if (!after || after.form !== before.form) cancelPendingForForm(st, before.form);
  }
  if (!notify) return next;
  var removed = [];
  var added = [];
  for (var pname in prev) {
    if (next[pname] === undefined) removed.push(pname);
  }
  for (var nname in next) {
    var n = next[nname];
    var p = prev[nname];
    if (!p || p.sig !== n.sig) {
      if (p) removed.push(nname);
      added.push(n.descriptor);
    }
  }
  if (removed.length === 0 && added.length === 0) return next;
  if (declarativeWatchActive && st.isMain) {
    if (removed.length > 0) sendDelta({ event: "kitesurf.modelContextToolsRemoved", params: { names: removed } });
    if (added.length > 0) sendDelta({ event: "kitesurf.modelContextToolsAdded", params: { tools: added } });
  }
  if (st.isMain && mainContext) notifyChanged(mainContext);
  return next;
}
function sendDelta(message) {
  if (typeof g.__ks_modelContextEmit !== "function") return;
  try { g.__ks_modelContextEmit(g.JSON.stringify(message)); } catch (e) {}
}
function toCdpTool(def) {
  var out = { name: def.name, description: def.description };
  if (def.inputSchema !== "") {
    try { out.inputSchema = g.JSON.parse(def.inputSchema); } catch (e) {}
  }
  if (def.annotations !== null) {
    out.annotations = {
      readOnly: def.annotations.readOnlyHint,
      untrustedContent: def.annotations.untrustedContentHint,
      consequential: def.annotations.consequentialHint,
      debugging: def.annotations.debugging
    };
  }
  return out;
}
function ensureMainContext() {
  var doc = null;
  try { doc = g.document; } catch (e) { doc = null; }
  if (!isObjectLike(doc)) return null;
  if (mainContext) {
    var current = contexts.get(mainContext);
    if (current && current.doc === doc) return mainContext;
    mainContext = null;
    declarativeWatchActive = false;
    declarativeWatchRevision = 0;
    activeToolExecutions.clear();
  }
  var existing = docContexts.get(doc);
  if (existing) { mainContext = existing; return existing; }
  return makeModelContext(doc);
}
function listModelContextTools(watchRevision) {
  var ctx = ensureMainContext();
  var out = [];
  var st = ctx ? contexts.get(ctx) : null;
  if (st) {
    for (var i = 0; i < st.order.length; i++) {
      var def = st.tools[st.order[i]];
      if (def) out.push(toCdpTool(def));
    }
  }
  var revision = typeof watchRevision === "number" ? watchRevision : 0;
  if (revision >= declarativeWatchRevision) {
    declarativeWatchRevision = revision;
    declarativeWatchActive = true;
    if (ctx && st) refreshDeclarative(ctx, st, false);
  }
  if (st) {
    for (var name in st.entries) out.push(st.entries[name].descriptor);
  }
  return out;
}
function stopModelContextToolWatch(watchRevision) {
  var revision = typeof watchRevision === "number" ? watchRevision : 0;
  if (revision < declarativeWatchRevision) return;
  declarativeWatchRevision = revision;
  declarativeWatchActive = false;
}
function jsonSafe(value) {
  try {
    var json = g.JSON.stringify(value);
    return json === undefined ? null : g.JSON.parse(json);
  } catch (e) { return null; }
}
function normalizeResult(out) {
  if (out === undefined || out === null) return { content: [], isError: false };
  if (typeof out === "string") return { content: [{ type: "text", text: out }], isError: false };
  if (g.Array.isArray(out.content)) {
    return { content: jsonSafe(out.content) || [], isError: out.isError === true };
  }
  var safe = jsonSafe(out);
  return { content: [{ type: "text", text: safe === null ? String(out) : g.JSON.stringify(safe) }], isError: false };
}
function declarativeResult(out) {
  if (out === undefined) return { content: [], isError: false, rawOutput: true };
  var serialized = g.JSON.stringify(out);
  if (serialized === undefined) throw typeError("WebMCP tool result is not JSON-serializable");
  return { content: [], isError: false, rawOutput: true, output: g.JSON.parse(serialized) };
}
function createExecutionController() {
  var C = g.AbortController;
  if (typeof C !== "function") throw new g.Error("WebMCP tool execution requires AbortController");
  return new C();
}
function callModelContextTool(name, input, invocationId) {
  var key = typeof name === "string" ? name : String(name === undefined || name === null ? "" : name);
  var ctx = ensureMainContext();
  var st = ctx ? contexts.get(ctx) : null;
  var def = st ? st.tools[key] : undefined;
  var execute = def ? def.execute : undefined;
  var returnsDeclarativeOutput = false;
  if (!execute && st) {
    refreshDeclarative(ctx, st, false);
    var declarative = st.entries[key];
    if (declarative) {
      execute = makeDeclarativeExec(ctx, st, declarative);
      returnsDeclarativeOutput = true;
    }
  }
  if (!execute) {
    return g.Promise.resolve({ content: [], isError: true, error: "no such tool: " + key, notFound: true });
  }
  var id = typeof invocationId === "string" ? invocationId : "";
  var controller;
  try { controller = createExecutionController(); }
  catch (err) { return g.Promise.reject(err); }
  if (id !== "") activeToolExecutions.set(id, { controller: controller, name: key });
  var args = isObjectLike(input) ? input : {};
  var pending;
  try { pending = execute(args, { signal: controller.signal }); }
  catch (err) { pending = g.Promise.reject(err); }
  if (mainContext) dispatchToolEvent(mainContext, "toolactivated", key);
  return g.Promise.resolve(pending).then(function(result) {
    return returnsDeclarativeOutput ? declarativeResult(result) : normalizeResult(result);
  }).catch(function(err) {
    if (isObjectLike(err) && err.__ks_declarativeCancel) {
      var context = mainContext;
      if (context) queueTask(function() { dispatchToolEvent(context, "toolcancel", key); });
      return { content: [], isError: true, error: "tool canceled", canceled: true };
    }
    var message = err instanceof g.Error ? err.message : String(err);
    return { content: [{ type: "text", text: message }], isError: true, error: message, threw: true };
  }).then(function(out) {
    var entry = activeToolExecutions.get(id);
    if (entry && entry.controller === controller) activeToolExecutions.delete(id);
    return out;
  });
}
function cancelModelContextTool(invocationId) {
  var id = typeof invocationId === "string" ? invocationId : "";
  if (id === "") return false;
  var execution = activeToolExecutions.get(id);
  if (!execution) return false;
  activeToolExecutions.delete(id);
  execution.controller.abort();
  if (mainContext) dispatchToolEvent(mainContext, "toolcancel", execution.name);
  return true;
}
function startObserver(ctx, st) {
  var MO = g.MutationObserver;
  if (!MO) return;
  try {
    var observer = new MO(function() {
      if (!isFullyActive(st.doc)) return;
      refreshDeclarative(ctx, st, true);
    });
    observer.observe(st.doc, { childList: true, subtree: true, attributes: true });
    st.observer = observer;
  } catch (e) {}
}

function makeModelContext(doc) {
  var ctx = O.create(ModelContext.prototype);
  var isMain = false;
  try { isMain = doc === g.document; } catch (e) { isMain = false; }
  var st = {
    doc: doc,
    isMain: isMain,
    tools: O.create(null),
    order: [],
    entries: O.create(null),
    rejected: [],
    pending: [],
    changeQueued: false,
    observer: null
  };
  contexts.set(ctx, st);
  docContexts.set(doc, ctx);
  if (isMain) {
    if (mainContext && mainContext !== ctx) {
      declarativeWatchActive = false;
      declarativeWatchRevision = 0;
      activeToolExecutions.clear();
    }
    mainContext = ctx;
  }
  startObserver(ctx, st);
  return ctx;
}

function fillControlValue(control, value) {
  var tag = String(control.localName || "").toLowerCase();
  var type = String(control.type || "").toLowerCase();
  if (type === "file") return false;
  var changed = false;
  try {
    if (type === "checkbox") {
      var wantChecked = value === true;
      if (control.checked !== wantChecked) { control.checked = wantChecked; changed = true; }
    } else if (type === "radio") {
      var radioValue = String(control.value === undefined || control.value === null ? "on" : control.value);
      var wantRadio = radioValue === String(value);
      if (control.checked !== wantRadio) { control.checked = wantRadio; changed = true; }
    } else if (tag === "select" && control.multiple === true && g.Array.isArray(value)) {
      var options = control.options;
      if (!options) return false;
      var wanted = [];
      for (var i = 0; i < value.length; i++) wanted.push(String(value[i]));
      for (var j = 0; j < options.length; j++) {
        var opt = options[j];
        var selected = wanted.indexOf(String(opt.value)) >= 0;
        if (opt.selected !== selected) { opt.selected = selected; changed = true; }
      }
    } else {
      var want = value === null || value === undefined ? "" : String(value);
      var current = control.value === null || control.value === undefined ? "" : String(control.value);
      if (current !== want) { control.value = want; changed = true; }
    }
  } catch (e) {
    return false;
  }
  if (!changed) return false;
  try { control.dispatchEvent(new g.Event("input", { bubbles: true, cancelable: false })); } catch (e) {}
  try { control.dispatchEvent(new g.Event("change", { bubbles: true, cancelable: false })); } catch (e) {}
  return true;
}
function fillDeclarativeControls(form, args) {
  var controls = controlList(form);
  for (var i = 0; i < controls.length; i++) {
    var control = controls[i];
    if (!control) continue;
    var field = control.name === undefined || control.name === null ? "" : String(control.name);
    if (!field) field = getAttr(control, "name") || "";
    if (!field || !hasOwn(args, field) || control.disabled === true) continue;
    fillControlValue(control, args[field]);
  }
}
function findSubmitter(form) {
  var controls = controlList(form);
  for (var i = 0; i < controls.length; i++) {
    var control = controls[i];
    if (!control || control.disabled === true) continue;
    var tag = String(control.localName || "").toLowerCase();
    var type = String(control.type || "").toLowerCase();
    if ((tag === "button" && type === "submit") || (tag === "input" && (type === "submit" || type === "image"))) return control;
  }
  return null;
}
function dispatchToolSubmit(form) {
  var submitter = findSubmitter(form);
  var ev;
  try {
    if (typeof g.SubmitEvent === "function") {
      ev = new g.SubmitEvent("submit", { bubbles: true, cancelable: true, submitter: submitter || null });
    } else {
      ev = new g.Event("submit", { bubbles: true, cancelable: true });
    }
  } catch (e) {
    ev = new g.Event("submit", { bubbles: true, cancelable: true });
  }
  try { defineProperty(ev, "__ks_agentInvoked", { value: true, writable: true, enumerable: false, configurable: true }); } catch (e) {}
  try { defineProperty(ev, "agentInvoked", { value: true, writable: false, enumerable: true, configurable: true }); } catch (e) {}
  if (submitter) {
    try { defineProperty(ev, "submitter", { value: submitter, writable: true, enumerable: true, configurable: true }); } catch (e) {}
  }
  var notCanceled = true;
  try { notCanceled = form.dispatchEvent(ev); } catch (e) { notCanceled = true; }
  if (notCanceled) {
    try { if (typeof form.submit === "function") form.submit(); } catch (e) {}
  }
  if (ev && ev.__ks_responded) return ev.__ks_responded;
  return "";
}
function makeDeclarativeExec(ctx, st, entry) {
  return function(input, options) {
    var args = isObjectLike(input) ? input : {};
    fillDeclarativeControls(entry.form, args);
    if (entry.autosubmit) {
      var submitted = dispatchToolSubmit(entry.form);
      var autoSignal = options && options.signal;
      if (!autoSignal || typeof autoSignal.addEventListener !== "function") return g.Promise.resolve(submitted);
      return new g.Promise(function(resolve, reject) {
        var settled = false;
        var onAbort = null;
        var cleanup = function() {
          if (onAbort && typeof autoSignal.removeEventListener === "function") {
            try { autoSignal.removeEventListener("abort", onAbort); } catch (e) {}
          }
        };
        onAbort = function() {
          if (settled) return;
          settled = true;
          cleanup();
          reject(extractAbortReason(autoSignal));
        };
        if (autoSignal.aborted === true) { onAbort(); return; }
        try { autoSignal.addEventListener("abort", onAbort); } catch (e) {}
        g.Promise.resolve(submitted).then(
          function(value) { if (settled) return; settled = true; cleanup(); resolve(value); },
          function(err) { if (settled) return; settled = true; cleanup(); reject(err); }
        );
      });
    }
    return new g.Promise(function(resolve, reject) {
      var form = entry.form;
      activeForms.set(form, true);
      var signal = options && options.signal;
      var onAbort = null;
      var onSubmit = null;
      var pending = pendingFor(st, form, true);
      var cleanup = function() {
        activeForms["delete"](form);
        if (onSubmit) { try { form.removeEventListener("submit", onSubmit); } catch (e) {} }
        if (onAbort && signal && typeof signal.removeEventListener === "function") {
          try { signal.removeEventListener("abort", onAbort); } catch (e) {}
        }
        var idx = pending.cancels.indexOf(cancel);
        if (idx >= 0) pending.cancels.splice(idx, 1);
        removePendingIfEmpty(st, pending);
      };
      var cancel = function() {
        cleanup();
        var err = domError("AbortError", "the declarative tool was unregistered");
        err.__ks_declarativeCancel = true;
        reject(err);
      };
      pending.cancels.push(cancel);
      onSubmit = function(ev) {
        cleanup();
        var responded = ev && ev.__ks_responded;
        if (responded) g.Promise.resolve(responded).then(resolve, reject);
        else resolve("");
      };
      try {
        if (typeof form.addEventListener === "function") form.addEventListener("submit", onSubmit);
        else onSubmit = null;
      } catch (e) { onSubmit = null; }
      if (signal && typeof signal.addEventListener === "function") {
        onAbort = function() {
          cleanup();
          reject(extractAbortReason(signal));
        };
        try { signal.addEventListener("abort", onAbort); } catch (e) {}
      }
    });
  };
}

function resolveExec(targetCtx, targetSt, slots) {
  if (!slots.declarative) {
    var def = targetSt.tools[slots.name];
    if (def && def.id === slots.id) return def.execute;
    return null;
  }
  refreshDeclarative(targetCtx, targetSt, false);
  var entry = targetSt.entries[slots.name];
  if (entry && entry.id === slots.id) return makeDeclarativeExec(targetCtx, targetSt, entry);
  return null;
}

function ModelContext() { throw typeError("Illegal constructor"); }
var ModelContextProto = O.create(g.EventTarget.prototype);

function registerTool(tool, options) {
  var ctx = this;
  var st;
  try { st = contextState(ctx); } catch (err) { return g.Promise.reject(err); }
  var converted, opts, exposedTo, signal;
  try {
    converted = convertTool(tool);
    opts = optionsDictionary(options, "registerTool");
    exposedTo = originSequence(opts.exposedTo, "registerTool: exposedTo");
    signal = signalMember(opts, "registerTool");
  } catch (err) {
    return g.Promise.reject(err);
  }
  if (!isFullyActive(st.doc)) {
    return g.Promise.reject(domError("InvalidStateError", "registerTool: the document is not fully active"));
  }
  var def;
  try { def = validateTool(converted, st.tools); }
  catch (err) { return g.Promise.reject(err); }
  if (!isFullyActive(st.doc)) {
    return g.Promise.reject(domError("InvalidStateError", "registerTool: the document is not fully active"));
  }
  if (signal && signal.aborted === true) return g.Promise.reject(extractAbortReason(signal));
  if (exposedTo) {
    for (var i = 0; i < exposedTo.length; i++) {
      if (!isTrustworthyOrigin(exposedTo[i])) {
        return g.Promise.reject(domError("SecurityError", "registerTool: exposedTo origin \"" + exposedTo[i] + "\" is not a potentially-trustworthy origin"));
      }
    }
  }
  st.tools[def.name] = def;
  st.order.push(def.name);
  if (st.isMain) sendDelta({ event: "kitesurf.modelContextToolsAdded", params: { tools: [toCdpTool(def)] } });
  return new g.Promise(function(resolve, reject) {
    if (signal && typeof signal.addEventListener === "function") {
      try {
        signal.addEventListener("abort", function() {
          if (st.tools[def.name] === def) {
            delete st.tools[def.name];
            var idx = st.order.indexOf(def.name);
            if (idx >= 0) st.order.splice(idx, 1);
            if (st.isMain) sendDelta({ event: "kitesurf.modelContextToolsRemoved", params: { names: [def.name] } });
            notifyChanged(ctx);
          }
          reject(extractAbortReason(signal));
        });
      } catch (e) {}
    }
    notifyChanged(ctx);
    microtask(function() { resolve(undefined); });
  });
}
function getTools(options) {
  var ctx = this;
  var st;
  try { st = contextState(ctx); } catch (err) { return g.Promise.reject(err); }
  var fromOrigins;
  try {
    fromOrigins = originSequence(optionsDictionary(options, "getTools").fromOrigins, "getTools: fromOrigins");
  } catch (err) {
    return g.Promise.reject(err);
  }
  if (!isFullyActive(st.doc)) {
    return g.Promise.reject(domError("InvalidStateError", "getTools: the document is not fully active"));
  }
  if (fromOrigins) {
    for (var i = 0; i < fromOrigins.length; i++) {
      if (!isTrustworthyOrigin(fromOrigins[i])) {
        return g.Promise.reject(domError("SecurityError", "getTools: fromOrigins entry \"" + fromOrigins[i] + "\" is not a potentially-trustworthy origin"));
      }
    }
  }
  refreshDeclarative(ctx, st, st.isMain);
  var out = [];
  for (var i = 0; i < st.order.length; i++) {
    var def = st.tools[st.order[i]];
    if (!def) continue;
    out.push(mintTool({
      id: def.id, context: ctx, declarative: false,
      name: def.name, title: def.title, description: def.description,
      inputSchema: parseSchema(def.inputSchema), outputSchema: parseSchema(def.outputSchema),
      origin: def.origin, annotations: copyAnnotations(def.annotations)
    }));
  }
  for (var dname in st.entries) {
    var entry = st.entries[dname];
    out.push(mintTool({
      id: entry.id, context: ctx, declarative: true, form: entry.form,
      name: entry.name, title: entry.title, description: entry.description,
      inputSchema: entry.schema, outputSchema: null,
      origin: documentOrigin(), annotations: null
    }));
  }
  out.sort(function(a, b) {
    var an = toolSlots.get(a).name, bn = toolSlots.get(b).name;
    return an < bn ? -1 : an > bn ? 1 : 0;
  });
  return g.Promise.resolve(out);
}
function executeTool(tool, inputObject, options) {
  var ctx = this;
  var st;
  try { st = contextState(ctx); } catch (err) { return g.Promise.reject(err); }
  var slots = isObjectLike(tool) ? toolSlots.get(tool) : undefined;
  if (!slots) return g.Promise.reject(typeError("executeTool: tool is not a Tool"));
  if (inputObject !== undefined && !isObjectOrFunction(inputObject)) {
    return g.Promise.reject(typeError("executeTool: inputObject is not an object"));
  }
  var signal;
  try { signal = signalMember(optionsDictionary(options, "executeTool"), "executeTool"); }
  catch (err) { return g.Promise.reject(err); }
  if (!isFullyActive(st.doc)) {
    return g.Promise.reject(domError("InvalidStateError", "executeTool: the document is not fully active"));
  }
  var targetCtx = slots.context;
  var targetSt = isObjectLike(targetCtx) ? contexts.get(targetCtx) : undefined;
  if (!targetSt) return g.Promise.reject(typeError("executeTool: tool has no context"));
  var origin = slots.origin || "";
  var originOk = false;
  try { originOk = new g.URL(origin).origin !== "null"; } catch (e) { originOk = false; }
  if (!originOk) {
    return g.Promise.reject(domError("NotSupportedError", "executeTool: tool origin \"" + origin + "\" is not a supported origin"));
  }
  var inputArguments;
  try { inputArguments = g.JSON.stringify(inputObject === undefined ? {} : inputObject); }
  catch (err) { return g.Promise.reject(typeError("executeTool: inputObject is not JSON-serializable")); }
  if (inputArguments === undefined) {
    return g.Promise.reject(typeError("executeTool: inputObject is not JSON-serializable"));
  }
  if (!isFullyActive(targetSt.doc)) {
    return g.Promise.reject(domError("InvalidStateError", "executeTool: the tool's document is not fully active"));
  }
  if (signal && signal.aborted === true) return g.Promise.reject(extractAbortReason(signal));
  var exec = resolveExec(targetCtx, targetSt, slots);
  if (!exec) {
    return g.Promise.reject(domError("NotFoundError", "executeTool: tool \"" + slots.name + "\" is not registered"));
  }
  var args = g.JSON.parse(inputArguments);
  if (!isObjectLike(args)) return g.Promise.reject(domError("DataError", "executeTool: the input is not an object"));
  return runExecution(targetCtx, slots.name, exec, args, signal);
}

setupInterface(ModelContext, ModelContextProto, "ModelContext", 0, null);
try { if (g.EventTarget) O.setPrototypeOf(ModelContext, g.EventTarget); } catch (e) {}
defineMethod(ModelContextProto, "registerTool", registerTool, 1);
defineMethod(ModelContextProto, "getTools", getTools, 0);
defineMethod(ModelContextProto, "executeTool", executeTool, 1);
defineAccessor(ModelContextProto, "ontoolchange",
  function() { contextState(this); return eventHandler(this, "toolchange"); },
  function(v) { contextState(this); setEventHandler(this, "toolchange", v); });
defineAccessor(ModelContextProto, "ontoolactivated",
  function() { contextState(this); return eventHandler(this, "toolactivated"); },
  function(v) { contextState(this); setEventHandler(this, "toolactivated", v); });
defineAccessor(ModelContextProto, "ontoolcancel",
  function() { contextState(this); return eventHandler(this, "toolcancel"); },
  function(v) { contextState(this); setEventHandler(this, "toolcancel", v); });

function Tool() { throw typeError("Illegal constructor"); }
var ToolProto = O.create(O.prototype);
setupInterface(Tool, ToolProto, "Tool", 0, null);
defineGetter(ToolProto, "name", function() { return requireToolSlots(this).name; });
defineGetter(ToolProto, "title", function() { return requireToolSlots(this).title; });
defineGetter(ToolProto, "description", function() { return requireToolSlots(this).description; });
defineGetter(ToolProto, "inputSchema", function() { return requireToolSlots(this).inputSchema; });
defineGetter(ToolProto, "outputSchema", function() { return requireToolSlots(this).outputSchema; });
defineGetter(ToolProto, "source", function() {
  var slots = requireToolSlots(this);
  if (!isFullyActive(slots.context ? contextState(slots.context).doc : null)) return null;
  try { if (slots.doc && slots.doc.defaultView) return slots.doc.defaultView; } catch (e) {}
  return g.window || g;
});
defineGetter(ToolProto, "origin", function() { return requireToolSlots(this).origin; });
defineGetter(ToolProto, "annotations", function() { return requireToolSlots(this).annotations; });

var docProto = g.Document && g.Document.prototype;
if (docProto) {
  defineGetter(docProto, "modelContext", function() {
    if (!isObjectLike(this) || this.nodeType !== 9 || typeof this.createElement !== "function") {
      throw typeError("Illegal invocation");
    }
    var existing = docContexts.get(this);
    if (existing) return existing;
    return makeModelContext(this);
  });
}

if (g.SubmitEvent && g.SubmitEvent.prototype) {
  try {
    if (typeof g.SubmitEvent.prototype.respondWith !== "function") {
      defineProperty(g.SubmitEvent.prototype, "respondWith", {
        value: function respondWith(value) { this.__ks_responded = g.Promise.resolve(value); },
        writable: true, enumerable: false, configurable: true
      });
    }
  } catch (e) {}
}
if (g.Element && g.Element.prototype && typeof g.Element.prototype.matches === "function") {
  var origMatches = g.Element.prototype.matches;
  var matchesDesc = null;
  try { matchesDesc = getOwnPropertyDescriptor(g.Element.prototype, "matches"); } catch (e) {}
  var patchedMatches = function matches(selector) {
    if (typeof selector === "string") {
      var text = selector.trim();
      if (text === ":tool-form-active") return activeForms.get(this) === true;
      if (text === ":tool-submit-active") {
        var type = "";
        try { type = String(this.type || "").toLowerCase(); } catch (e) {}
        if (type !== "submit") return false;
        var form = null;
        try { form = this.form; } catch (e) { form = null; }
        return !!form && activeForms.get(form) === true;
      }
    }
    return origMatches.call(this, selector);
  };
  setFunctionMeta(patchedMatches, "matches", 1);
  try {
    defineProperty(g.Element.prototype, "matches", {
      value: patchedMatches,
      writable: matchesDesc ? matchesDesc.writable !== false : true,
      enumerable: matchesDesc ? !!matchesDesc.enumerable : false,
      configurable: matchesDesc ? matchesDesc.configurable !== false : true
    });
  } catch (e) {}
}
function webmcpGetToolsReply(watchRevision) {
  try { return { tools: listModelContextTools(watchRevision) }; }
  catch (err) { return { tools: [], error: err instanceof g.Error ? err.message : String(err) }; }
}
g.__ks_webmcpGetTools = function(watchRevision) {
  return g.JSON.stringify(webmcpGetToolsReply(watchRevision));
};
g.__ks_webmcpStopWatchingTools = function(watchRevision) {
  stopModelContextToolWatch(watchRevision);
  return "{}";
};
g.__ks_webmcpCancelTool = function(invocationId) {
  return g.JSON.stringify({ aborted: cancelModelContextTool(invocationId) });
};
g.__ks_webmcpCallTool = function(name, argsJson, invocationId) {
  var args = null;
  try { args = g.JSON.parse(argsJson); } catch (e) { args = null; }
  return callModelContextTool(name, args, invocationId).then(function(result) {
    return g.JSON.stringify(result);
  }, function(err) {
    return g.JSON.stringify({ content: [], isError: true, error: err instanceof g.Error ? err.message : String(err), threw: true });
  });
};
})(globalThis);
"##;

const MODEL_CONTEXT_RELINK_JS: &str = r##"(function(g) {
"use strict";
try {
  if (g.Event) {
    if (g.ToolActivatedEvent) Object.setPrototypeOf(g.ToolActivatedEvent, g.Event);
    if (g.ToolCancelEvent) Object.setPrototypeOf(g.ToolCancelEvent, g.Event);
  }
} catch (e) {}
})(globalThis);
"##;

fn relink_model_context_events(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let _ = vm.eval_source(MODEL_CONTEXT_RELINK_JS, host);
}

fn model_context_node_id(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = args
        .first()
        .and_then(|value| WaveWindState::unwrap_node(vm, *value))
        .map_or(0, |node| node.raw());
    Ok(Value::from_u32(raw))
}

fn model_context_emit(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let json = arg_string(vm, host, args, 0)?;
    with_state_mut(|s| s.model_context_events.push(json));
    Ok(Value::UNDEFINED)
}

pub(super) fn install_model_context(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let global = global_object_id(vm);
    install_method(
        vm,
        host,
        global,
        "__ks_modelContextNodeId",
        model_context_node_id,
    );
    install_method(
        vm,
        host,
        global,
        "__ks_modelContextEmit",
        model_context_emit,
    );
    let _ = vm.eval_source(MODEL_CONTEXT_JS, host);
    crate::register_late_install(relink_model_context_events);
}
