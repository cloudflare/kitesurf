// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `navigator` capability and storage bindings: permissions, clipboard, geolocation,
//! notifications, storage, locks, wake lock, caches, speech and `cookieStore`.

use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;

const BROWSER_CAPS_JS: &str = r##"(function(g, ks) {
"use strict";
if (ks.browserCaps) return;
var slotGet = ks.slotGet, slotSet = ks.slotSet, slotHas = ks.slotHas;
var O = g.Object, defineProperty = O.defineProperty, create = O.create;
var P = g.Promise, applyFn = g.Reflect.apply;
var promiseResolve = P.resolve, promiseReject = P.reject, promiseAll = P.all, promiseThen = P.prototype.then;
var resolve = function(v) { return applyFn(promiseResolve, P, [v]); }, reject = function(e) { return applyFn(promiseReject, P, [e]); };
function thenAll(list, onF) { return applyFn(promiseThen, applyFn(promiseAll, P, [list]), [onF]); }
var typeError = function(msg) { return new g.TypeError(msg); };
var domError = function(name, msg) {
  if (typeof g.DOMException === "function") return new g.DOMException(msg, name);
  var e = new g.Error(msg); e.name = name; return e; };
var defProp = function(o, k, v) { defineProperty(o, k, { value: v, writable: true, enumerable: true, configurable: true }); };
var defGet = function(o, k, fn) { defineProperty(o, k, { get: fn, enumerable: true, configurable: true }); };
var defMethod = function(o, k, fn) { defineProperty(o, k, { value: fn, writable: true, enumerable: false, configurable: true }); };
var ETProto = (g.EventTarget && g.EventTarget.prototype) || O.prototype;
var setGlobal = function(name, value) {
  if (g[name] === undefined) defineProperty(g, name, { value: value, writable: true, enumerable: false, configurable: true }); };
var makeClass = function(name, ctor) {
  var proto = create(ETProto); ctor.prototype = proto;
  defineProperty(proto, "constructor", { value: ctor, writable: true, configurable: true });
  setGlobal(name, ctor); return proto;
};
var makeEvent = function(type, init) {
  try { if (typeof g.Event === "function") return new g.Event(type, init || {}); } catch (e) {}
  return { type: type, bubbles: false, cancelable: false, defaultPrevented: false }; };
var fire = function(target, type, init) {
  var ev = makeEvent(type, init);
  try { if (target && typeof target.dispatchEvent === "function") target.dispatchEvent(ev); } catch (e) {}
  var h = target["on" + type];
  if (typeof h === "function") { try { applyFn(h, target, [ev]); } catch (e2) {} }
  return ev; };
var nav = g.navigator;
var setNav = function(name, value) { if (nav && nav[name] === undefined) defProp(nav, name, value); };
var clipText = "", clipItems = [];
function Clipboard() {}
var ClipboardProto = makeClass("Clipboard", Clipboard);
defMethod(ClipboardProto, "writeText", function(text) { clipText = String(text); return resolve(undefined); });
defMethod(ClipboardProto, "readText", function() { return resolve(clipText); });
function ClipboardItem(items) {
  if (items === null || typeof items !== "object") throw typeError("Failed to construct 'ClipboardItem': items is required.");
  var map = {}; for (var k in items) map[k] = items[k];
  slotSet(this, "__ks_items", map); defProp(this, "presentationStyle", "unspecified");
  defineProperty(this, "types", { value: O.keys(map), enumerable: true, configurable: true }); }
var ClipboardItemProto = makeClass("ClipboardItem", ClipboardItem);
defMethod(ClipboardItemProto, "getType", function(type) {
  var map = this && slotGet(this, "__ks_items"), key = String(type);
  if (!map || !(key in map)) return reject(domError("NotFoundError", "The type is not found."));
  return resolve(map[key]); });
var itemText = function(it) {
  if (!it || typeof it.getType !== "function") return resolve("");
  try { return applyFn(promiseThen, resolve(it.getType("text/plain")), [function(b) {
    if (b && typeof b.text === "function") return applyFn(promiseThen, resolve(b.text()), [function(t) { return String(t); }]);
    return b === undefined ? "" : String(b); }]); } catch (e) { return resolve(""); } };
defMethod(ClipboardProto, "write", function(items) {
  if (!items || typeof items.length !== "number") return reject(typeError("The items argument is not a sequence."));
  var list = [], jobs = [];
  for (var i = 0; i < items.length; i++) {
    var it = items[i], types = (it && it.types) || [];
    list.push(it);
    jobs.push(types.indexOf("text/plain") !== -1 ? itemText(it) : resolve(""));
  }
  return thenAll(jobs, function(texts) {
    if (texts.length > 0 && texts[0] !== undefined) clipText = texts[0];
    clipItems = list;
    return undefined;
  });
});
defMethod(ClipboardProto, "read", function() {
  if (clipText === "" && clipItems.length === 0) return resolve([]);
  var value = typeof g.Blob === "function" ? new g.Blob([clipText], { type: "text/plain" }) : clipText;
  return resolve([new ClipboardItem({ "text/plain": value })]);
});
var clipboard = create(ClipboardProto);
if (nav) defProp(nav, "clipboard", clipboard);
function Permissions() {}
var PermissionsProto = makeClass("Permissions", Permissions);
function PermissionStatus() {}
var PermissionStatusProto = makeClass("PermissionStatus", PermissionStatus);
var deniedPermissions = { notifications: 1, geolocation: 1, camera: 1, microphone: 1 };
defMethod(PermissionsProto, "query", function(desc) {
  if (!desc || typeof desc !== "object" || typeof desc.name !== "string") {
    return reject(typeError("Failed to execute 'query' on 'Permissions': name is required."));
  }
  var status = create(PermissionStatusProto);
  defProp(status, "name", desc.name);
  defProp(status, "state", deniedPermissions[desc.name] ? "denied" : "prompt");
  defProp(status, "onchange", null);
  return resolve(status);
});
setNav("permissions", create(PermissionsProto));
function GeolocationPositionError() {}
var GPEProto = makeClass("GeolocationPositionError", GeolocationPositionError);
var gpeNames = ["PERMISSION_DENIED", "POSITION_UNAVAILABLE", "TIMEOUT"];
for (var gi = 0; gi < gpeNames.length; gi++) {
  defProp(GPEProto, gpeNames[gi], gi + 1); defProp(GeolocationPositionError, gpeNames[gi], gi + 1);
}
var makeGeoError = function() {
  var err = create(GPEProto); defProp(err, "code", 1); defProp(err, "message", "User denied Geolocation"); return err; };
function GeolocationCoordinates(lat, lon, acc) {
  defProp(this, "latitude", Number(lat) || 0); defProp(this, "longitude", Number(lon) || 0); defProp(this, "accuracy", Number(acc) || 0);
  defProp(this, "altitude", null); defProp(this, "altitudeAccuracy", null); defProp(this, "heading", null); defProp(this, "speed", null); }
makeClass("GeolocationCoordinates", GeolocationCoordinates);
function GeolocationPosition(coords, ts) {
  this.coords = coords || new GeolocationCoordinates(); this.timestamp = ts === undefined ? g.Date.now() : Number(ts);
}
makeClass("GeolocationPosition", GeolocationPosition);
function Geolocation() {}
var GeolocationProto = makeClass("Geolocation", Geolocation);
var geoDeny = function(error) { if (typeof error === "function") { try { error(makeGeoError()); } catch (e) {} } };
var nextWatch = 1;
defMethod(GeolocationProto, "getCurrentPosition", function(ok, error) { geoDeny(error); return undefined; });
defMethod(GeolocationProto, "watchPosition", function(ok, error) { geoDeny(error); return nextWatch++; });
defMethod(GeolocationProto, "clearWatch", function() { return undefined; });
setNav("geolocation", create(GeolocationProto));

function Notification(title, options) {
  if (!(this instanceof Notification)) throw typeError("Use the 'new' operator.");
  var opts = options || {};
  defProp(this, "title", String(title));
  defProp(this, "body", opts.body === undefined ? "" : String(opts.body));
  defProp(this, "icon", opts.icon === undefined ? "" : String(opts.icon));
  defProp(this, "badge", opts.badge === undefined ? "" : String(opts.badge));
  defProp(this, "tag", opts.tag === undefined ? "" : String(opts.tag));
  defProp(this, "data", opts.data === undefined ? null : opts.data);
  defProp(this, "dir", "auto"); defProp(this, "lang", ""); defProp(this, "silent", false); defProp(this, "requireInteraction", false);
  defProp(this, "onclick", null); defProp(this, "onclose", null); defProp(this, "onerror", null); defProp(this, "onshow", null); }
var NotificationProto = makeClass("Notification", Notification);
defMethod(NotificationProto, "close", function() { return undefined; });
defGet(Notification, "permission", function() { return "denied"; });
defMethod(Notification, "requestPermission", function(cb) {
  if (typeof cb === "function") { try { cb("denied"); } catch (e) {} }
  return resolve("denied"); });
function NetworkInformation() {}
var connection = create(makeClass("NetworkInformation", NetworkInformation));
defProp(connection, "effectiveType", "4g"); defProp(connection, "downlink", 10);
defProp(connection, "rtt", 50); defProp(connection, "saveData", false);
defProp(connection, "type", "wifi"); defProp(connection, "downlinkMax", Infinity);
defProp(connection, "onchange", null);
setNav("connection", connection);
function StorageManager() {}
var StorageProto = makeClass("StorageManager", StorageManager);
defMethod(StorageProto, "estimate", function() { return resolve({ usage: 0, quota: 1073741824 }); });
defMethod(StorageProto, "persisted", function() { return resolve(false); });
defMethod(StorageProto, "persist", function() { return resolve(false); });
setNav("storage", create(StorageProto));
function Lock() {}
var LockProto = makeClass("Lock", Lock);
var makeLock = function(name, mode) {
  var lock = create(LockProto); defProp(lock, "name", name); defProp(lock, "mode", mode); return lock; };
var lockQueues = {}, lockHeld = {};
var canGrant = function(name, mode) {
  var held = lockHeld[name];
  if (!held || held.length === 0) return true;
  if (mode === "exclusive") return false;
  for (var i = 0; i < held.length; i++) if (held[i].mode !== "shared") return false;
  return true; };
var finishLock = function(name, req, failed, value) {
  var held = lockHeld[name] || [], idx = held.indexOf(req);
  if (idx >= 0) held.splice(idx, 1);
  if (failed) req.reject(value); else req.resolve(value);
  grantLocks(name); };
var startLock = function(name, req) {
  var result;
  try { result = req.cb(makeLock(req.name, req.mode)); } catch (e) { finishLock(name, req, true, e); return; }
  applyFn(promiseThen, resolve(result), [function(v) { finishLock(name, req, false, v); }, function(e) { finishLock(name, req, true, e); }]);
};
var grantLocks = function(name) {
  var q = lockQueues[name];
  if (!q || q.length === 0) return;
  var held = lockHeld[name] || (lockHeld[name] = []);
  while (q.length > 0 && canGrant(name, q[0].mode)) { var req = q.shift(); held.push(req); startLock(name, req); }
};
function LockManager() {}
var LockManagerProto = makeClass("LockManager", LockManager);
defMethod(LockManagerProto, "request", function(name, options, callback) {
  if (typeof options === "function") { callback = options; options = undefined; }
  if (typeof callback !== "function") return reject(typeError("Failed to execute 'request': callback is not a function."));
  var lockName = String(name), opts = options || {}, mode = opts.mode === "shared" ? "shared" : "exclusive";
  return new P(function(res, rej) {
    if (opts.ifAvailable && !canGrant(lockName, mode)) {
      applyFn(promiseThen, resolve(null), [function() { try { res(callback(null)); } catch (e) { rej(e); } }]); return;
    }
    var req = { name: lockName, mode: mode, cb: callback, resolve: res, reject: rej };
    (lockQueues[lockName] || (lockQueues[lockName] = [])).push(req); grantLocks(lockName);
  });
});
defMethod(LockManagerProto, "query", function() {
  var held = [], pending = [], clientId = "00000000-0000-0000-0000-000000000000";
  for (var n in lockHeld) for (var i = 0; i < lockHeld[n].length; i++) held.push({ name: n, mode: lockHeld[n][i].mode, clientId: clientId });
  for (var m in lockQueues) for (var j = 0; j < lockQueues[m].length; j++) pending.push({ name: m, mode: lockQueues[m][j].mode, clientId: clientId });
  return resolve({ held: held, pending: pending }); });
setNav("locks", create(LockManagerProto));
function WakeLockSentinel() {}
var SentinelProto = makeClass("WakeLockSentinel", WakeLockSentinel);
defMethod(SentinelProto, "release", function() {
  if (this.released) return resolve(undefined);
  this.released = true; fire(this, "release"); return resolve(undefined); });
function WakeLock() {}
var WakeLockProto = makeClass("WakeLock", WakeLock);
defMethod(WakeLockProto, "request", function(type) {
  if (String(type) !== "screen") return reject(domError("NotSupportedError", "The wake lock type is not supported."));
  var sentinel = create(SentinelProto);
  defProp(sentinel, "type", "screen"); defProp(sentinel, "released", false); defProp(sentinel, "onrelease", null);
  return resolve(sentinel);
});
setNav("wakeLock", create(WakeLockProto));
function ServiceWorkerContainer() {}
var SWProto = makeClass("ServiceWorkerContainer", ServiceWorkerContainer);
var pendingReady = new P(function() {});
defMethod(SWProto, "register", function() { return reject(domError("SecurityError", "Service workers are not supported in this context.")); });
defMethod(SWProto, "getRegistration", function() { return resolve(undefined); });
defMethod(SWProto, "getRegistrations", function() { return resolve([]); });
defMethod(SWProto, "startMessages", function() { return undefined; });
defGet(SWProto, "ready", function() { return pendingReady; });
var serviceWorker = create(SWProto);
defProp(serviceWorker, "controller", null); defProp(serviceWorker, "oncontrollerchange", null);
defProp(serviceWorker, "onmessage", null); defProp(serviceWorker, "onmessageerror", null);
setNav("serviceWorker", serviceWorker);
function MediaDevices() {}
var MediaDevicesProto = makeClass("MediaDevices", MediaDevices);
defMethod(MediaDevicesProto, "enumerateDevices", function() { return resolve([]); });
defMethod(MediaDevicesProto, "getSupportedConstraints", function() { return {}; });
var denyMedia = function() { return reject(domError("NotAllowedError", "The request is not allowed in the current context.")); };
defMethod(MediaDevicesProto, "getUserMedia", denyMedia);
defMethod(MediaDevicesProto, "getDisplayMedia", denyMedia);
var mediaDevices = create(MediaDevicesProto);
defProp(mediaDevices, "ondevicechange", null);
setNav("mediaDevices", mediaDevices);
function NavigatorUAData() {}
var UADataProto = makeClass("NavigatorUAData", NavigatorUAData);
var uaBrands = [{ brand: "Chromium", version: "145" }, { brand: "Google Chrome", version: "145" }, { brand: "Not_A Brand", version: "24" }];
var uaData = create(UADataProto);
defProp(uaData, "brands", uaBrands); defProp(uaData, "mobile", false); defProp(uaData, "platform", "Linux");
defMethod(UADataProto, "getHighEntropyValues", function(hints) {
  var out = { brands: uaBrands, mobile: false, platform: "Linux" };
  var extras = { architecture: "x86", bitness: "64", model: "", platformVersion: "10.0.0", uaFullVersion: "145.0.0.0", fullVersionList: uaBrands, wow64: false };
  for (var i = 0; hints && i < hints.length; i++) { var key = String(hints[i]); if (key in extras) out[key] = extras[key]; }
  return resolve(out); });
defMethod(UADataProto, "toJSON", function() { return { brands: uaBrands, mobile: false, platform: "Linux" }; });
setNav("userAgentData", uaData);
function MediaCapabilities() {}
var MediaCapsProto = makeClass("MediaCapabilities", MediaCapabilities);
var unsupported = function() { return resolve({ supported: false, smooth: false, powerEfficient: false }); };
defMethod(MediaCapsProto, "decodingInfo", unsupported);
defMethod(MediaCapsProto, "encodingInfo", unsupported);
setNav("mediaCapabilities", create(MediaCapsProto));
setNav("userActivation", { hasBeenActive: false, isActive: false });
setNav("pdfViewerEnabled", true);
var emptyList = function() {
  var list = [];
  defMethod(list, "item", function() { return null; }); defMethod(list, "namedItem", function() { return null; });
  return list; };
var plugins = emptyList();
defMethod(plugins, "refresh", function() { return undefined; });
setNav("plugins", plugins);
setNav("mimeTypes", emptyList());
setNav("vibrate", function() { return false; });
setNav("canShare", function() { return false; });
setNav("share", function() { return reject(domError("NotAllowedError", "The operation is not allowed in the current context.")); });
setNav("getBattery", function() {
  var battery = create(ETProto);
  defProp(battery, "charging", true); defProp(battery, "chargingTime", 0);
  defProp(battery, "dischargingTime", Infinity); defProp(battery, "level", 1);
  defProp(battery, "onchargingchange", null); defProp(battery, "onchargingtimechange", null);
  defProp(battery, "ondischargingtimechange", null); defProp(battery, "onlevelchange", null);
  return resolve(battery); });
function CredentialsContainer() {}
var CredentialsProto = makeClass("CredentialsContainer", CredentialsContainer);
defMethod(CredentialsProto, "get", function() { return resolve(null); });
defMethod(CredentialsProto, "create", function() { return resolve(null); });
defMethod(CredentialsProto, "store", function() { return resolve(undefined); });
defMethod(CredentialsProto, "preventSilentAccess", function() { return resolve(undefined); });
setNav("credentials", create(CredentialsProto));

function SpeechSynthesisUtterance(text) {
  defProp(this, "text", text === undefined ? "" : String(text));
  defProp(this, "lang", "en-US"); defProp(this, "voice", null);
  defProp(this, "volume", 1); defProp(this, "rate", 1); defProp(this, "pitch", 1);
  defProp(this, "onstart", null); defProp(this, "onend", null); defProp(this, "onerror", null);
  defProp(this, "onpause", null); defProp(this, "onresume", null);
  defProp(this, "onmark", null); defProp(this, "onboundary", null);
}
makeClass("SpeechSynthesisUtterance", SpeechSynthesisUtterance);
function SpeechSynthesis() {}
var SpeechProto = makeClass("SpeechSynthesis", SpeechSynthesis);
defMethod(SpeechProto, "getVoices", function() { return []; });
defMethod(SpeechProto, "speak", function() { return undefined; });
defMethod(SpeechProto, "cancel", function() { return undefined; });
defMethod(SpeechProto, "pause", function() { return undefined; });
defMethod(SpeechProto, "resume", function() { return undefined; });
var synthesis = create(SpeechProto);
defProp(synthesis, "speaking", false); defProp(synthesis, "pending", false);
defProp(synthesis, "paused", false); defProp(synthesis, "onvoiceschanged", null);
setGlobal("speechSynthesis", synthesis);

var cacheMap = create(null), cacheOrder = [];
var cloneResponse = function(resp) {
  if (resp && typeof resp.clone === "function") { try { return resp.clone(); } catch (e) {} }
  return resp;
};
var plainResponse = function(body, url) {
  if (typeof g.Response === "function") { try { return new g.Response(body || "", { status: 200 }); } catch (e) {} }
  return { body: body, status: 200, ok: true, url: url || "", text: function() { return resolve(String(body || "")); } };
};
var resolveKey = function(request) {
  return request && typeof request === "object" && typeof request.url === "string" ? request.url : String(request);
};
function Cache() {}
var CacheProto = makeClass("Cache", Cache);
var cacheFind = function(cache, request, options) {
  var key = resolveKey(request), entries = slotGet(cache, "__ks_entries"), order = slotGet(cache, "__ks_order");
  if (entries[key] !== undefined) return entries[key];
  if (options && options.ignoreSearch) {
    var base = key.split("?")[0];
    for (var i = 0; i < order.length; i++) if (order[i].split("?")[0] === base) return entries[order[i]];
  }
  return undefined;
};
defMethod(CacheProto, "match", function(request, options) {
  var found = cacheFind(this, request, options);
  return resolve(found === undefined ? undefined : cloneResponse(found));
});
defMethod(CacheProto, "matchAll", function(request, options) {
  var out = [], entries = slotGet(this, "__ks_entries"), order = slotGet(this, "__ks_order");
  if (request === undefined) {
    for (var i = 0; i < order.length; i++) out.push(cloneResponse(entries[order[i]]));
    return resolve(out);
  }
  var key = resolveKey(request), base = key.split("?")[0], ignore = options && options.ignoreSearch;
  for (var j = 0; j < order.length; j++) {
    if (order[j] === key || (ignore && order[j].split("?")[0] === base)) out.push(cloneResponse(entries[order[j]]));
  }
  return resolve(out);
});
defMethod(CacheProto, "put", function(request, response) {
  var key = resolveKey(request), entries = slotGet(this, "__ks_entries"), order = slotGet(this, "__ks_order");
  if (entries[key] === undefined) order[order.length] = key;
  entries[key] = response;
  return resolve(undefined);
});
defMethod(CacheProto, "add", function(request) { return this.put(request, plainResponse("", resolveKey(request))); });
defMethod(CacheProto, "addAll", function(requests) {
  var self = this, jobs = [];
  for (var i = 0; requests && i < requests.length; i++) jobs.push(self.add(requests[i]));
  return thenAll(jobs, function() { return undefined; });
});
defMethod(CacheProto, "delete", function(request, options) {
  var key = resolveKey(request), entries = slotGet(this, "__ks_entries"), order = slotGet(this, "__ks_order");
  if (entries[key] === undefined && options && options.ignoreSearch) {
    var base = key.split("?")[0];
    for (var i = 0; i < order.length; i++) if (order[i].split("?")[0] === base) { key = order[i]; break; }
  }
  if (entries[key] === undefined) return resolve(false);
  delete entries[key];
  var idx = order.indexOf(key);
  if (idx >= 0) order.splice(idx, 1);
  return resolve(true);
});
defMethod(CacheProto, "keys", function() {
  var order = slotGet(this, "__ks_order"), out = [];
  for (var i = 0; i < order.length; i++) {
    if (typeof g.Request === "function") { try { out.push(new g.Request(order[i])); continue; } catch (e) {} }
    out.push({ url: order[i], method: "GET" });
  }
  return resolve(out);
});
function CacheStorage() {}
var CacheStorageProto = makeClass("CacheStorage", CacheStorage);
var newCache = function(name) {
  var cache = create(CacheProto);
  slotSet(cache, "__ks_name", name); slotSet(cache, "__ks_entries", create(null)); slotSet(cache, "__ks_order", []);
  return cache;
};
defMethod(CacheStorageProto, "open", function(name) {
  var key = String(name);
  if (cacheMap[key]) return resolve(cacheMap[key]);
  cacheMap[key] = newCache(key); cacheOrder.push(key);
  return resolve(cacheMap[key]);
});
defMethod(CacheStorageProto, "has", function(name) { return resolve(cacheMap[String(name)] !== undefined); });
defMethod(CacheStorageProto, "delete", function(name) {
  var key = String(name), idx = cacheOrder.indexOf(key);
  if (cacheMap[key] === undefined) return resolve(false);
  delete cacheMap[key];
  if (idx >= 0) cacheOrder.splice(idx, 1);
  return resolve(true);
});
defMethod(CacheStorageProto, "keys", function() { return resolve(cacheOrder.slice()); });
defMethod(CacheStorageProto, "match", function(request, options) {
  for (var i = 0; i < cacheOrder.length; i++) {
    var found = cacheFind(cacheMap[cacheOrder[i]], request, options);
    if (found !== undefined) return resolve(cloneResponse(found));
  }
  return resolve(undefined);
});
setGlobal("caches", create(CacheStorageProto));

var attrNames = { path: 1, domain: 1, expires: 1, "max-age": 1, samesite: 1, secure: 1, httponly: 1, partitioned: 1, priority: 1 };
var parseCookies = function() {
  var raw = "";
  try { if (g.document) raw = g.document.cookie || ""; } catch (e) {}
  if (!raw) return [];
  var parts = raw.split(";"), recs = [], cur = null;
  for (var i = 0; i < parts.length; i++) {
    var seg = parts[i].trim();
    if (!seg) continue;
    var eq = seg.indexOf("="), key = (eq < 0 ? seg : seg.slice(0, eq)).trim(), lower = key.toLowerCase();
    var val = eq < 0 ? "" : seg.slice(eq + 1).trim();
    if (attrNames[lower]) {
      if (!cur) continue;
      if (lower === "path") cur.item.path = val;
      else if (lower === "domain") cur.item.domain = val;
      else if (lower === "secure") cur.item.secure = true;
      else if (lower === "partitioned") cur.item.partitioned = true;
      else if (lower === "samesite") cur.item.sameSite = val.toLowerCase();
      else if (lower === "expires") { var t = g.Date.parse(val); if (t === t) cur.exp = t; }
      else if (lower === "max-age") { var n = Number(val); if (n === n) cur.exp = n <= 0 ? 0 : g.Date.now() + n * 1000; }
      continue;
    }
    var value = val;
    try { value = decodeURIComponent(val); } catch (e) {}
    cur = { item: { name: key, value: value, domain: null, path: "/", expires: null, secure: false, sameSite: "lax", partitioned: false }, exp: null };
    recs.push(cur);
  }
  var byName = create(null);
  for (var j = 0; j < recs.length; j++) {
    var rec = recs[j];
    if (rec.exp !== null) {
      if (rec.exp === 0 || rec.exp < g.Date.now()) { delete byName[rec.item.name]; continue; }
      rec.item.expires = rec.exp;
    }
    byName[rec.item.name] = rec.item;
  }
  var out = [];
  for (var name in byName) out.push(byName[name]);
  return out;
};
function CookieChangeEvent(type, init) {
  var ev = makeEvent(type, { bubbles: false, cancelable: false });
  try { O.setPrototypeOf(ev, CookieChangeEvent.prototype); } catch (e) {}
  var opts = init || {};
  defProp(ev, "changed", opts.changed || []); defProp(ev, "deleted", opts.deleted || []);
  return ev;
}
var CookieChangeEventProto = create((g.Event && g.Event.prototype) || O.prototype);
CookieChangeEvent.prototype = CookieChangeEventProto;
defineProperty(CookieChangeEventProto, "constructor", { value: CookieChangeEvent, writable: true, configurable: true });
setGlobal("CookieChangeEvent", CookieChangeEvent);
function CookieStore() {}
var CookieStoreProto = makeClass("CookieStore", CookieStore);
var cookieStoreRef = create(CookieStoreProto);
defProp(cookieStoreRef, "onchange", null);
var fireCookieChange = function(init) {
  var ev = new CookieChangeEvent("change", init);
  try { cookieStoreRef.dispatchEvent(ev); } catch (e) {}
  var handler = cookieStoreRef.onchange;
  if (typeof handler === "function") { try { applyFn(handler, cookieStoreRef, [ev]); } catch (e2) {} }
};
var writeCookieString = function(str) {
  if (!g.document) return;
  try { g.document.cookie = str; } catch (e) {}
};
var cookieFilter = function(cookie, filter) {
  if (typeof filter === "string") return cookie.name === filter;
  if (filter && typeof filter === "object") {
    if (filter.name !== undefined && cookie.name !== String(filter.name)) return false;
    if (filter.url !== undefined && filter.name === undefined && filter.url === null) return false;
  }
  return true;
};
defMethod(CookieStoreProto, "get", function(arg) {
  var list = parseCookies();
  for (var i = 0; i < list.length; i++) if (arg === undefined || cookieFilter(list[i], arg)) return resolve(list[i]);
  return resolve(null);
});
defMethod(CookieStoreProto, "getAll", function(arg) {
  var list = parseCookies(), out = [];
  for (var i = 0; i < list.length; i++) if (arg === undefined || cookieFilter(list[i], arg)) out.push(list[i]);
  return resolve(out);
});
defMethod(CookieStoreProto, "set", function(a, b) {
  var opts = (a && typeof a === "object") ? a : { name: String(a), value: b === undefined ? "" : String(b) };
  var name = String(opts.name === undefined ? "" : opts.name), value = opts.value === undefined ? "" : String(opts.value);
  var str = name + "=" + value;
  if (opts.expires !== undefined && opts.expires !== null) {
    var when = opts.expires instanceof g.Date ? opts.expires : new g.Date(Number(opts.expires));
    str += "; expires=" + when.toUTCString();
  }
  if (opts.domain) str += "; domain=" + opts.domain;
  if (opts.path) str += "; path=" + opts.path;
  if (opts.secure) str += "; secure";
  if (opts.sameSite) str += "; samesite=" + opts.sameSite;
  if (opts.partitioned) str += "; partitioned";
  writeCookieString(str);
  var item = { name: name, value: value, domain: opts.domain || null, path: opts.path || "/",
    expires: opts.expires ? Number(opts.expires) || null : null, secure: !!opts.secure,
    sameSite: opts.sameSite || "lax", partitioned: !!opts.partitioned };
  fireCookieChange({ changed: [item], deleted: [] });
  return resolve(undefined);
});
defMethod(CookieStoreProto, "delete", function(arg) {
  var opts = (arg && typeof arg === "object") ? arg : { name: String(arg) };
  var name = String(opts.name === undefined ? "" : opts.name), list = parseCookies(), existing = null;
  for (var i = 0; i < list.length; i++) if (list[i].name === name) { existing = list[i]; break; }
  var path = opts.path || "/";
  writeCookieString(name + "=; expires=Thu, 01 Jan 1970 00:00:00 GMT; max-age=0; path=" + path);
  var item = existing || { name: name, value: "", domain: null, path: path, expires: null, secure: false, sameSite: "lax", partitioned: false };
  fireCookieChange({ changed: [], deleted: [item] });
  return resolve(undefined);
});
setGlobal("cookieStore", cookieStoreRef);

ks.browserCaps = true;
return true;
})"##;

pub(super) fn install_browser_caps(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, global: Value) {
    let Ok(setup) = vm.eval_source(BROWSER_CAPS_JS, host) else {
        return;
    };
    let hooks = crate::state::hooks_object(vm);
    let _ = vm.call_value(setup, global, &[global, hooks], host);
}
