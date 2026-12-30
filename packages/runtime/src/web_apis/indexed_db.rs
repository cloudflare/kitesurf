// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! In-memory IndexedDB bindings backed by GC-traced JS state on the global object.

use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;

pub(super) fn install_indexed_db(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, global: Value) {
    let Ok(setup) = vm.eval_source(IDB_JS, host) else {
        return;
    };
    if wind::vm::is_callable(vm, setup) {
        let _ = vm.call_value(setup, global, &[global], host);
    }
}

const IDB_JS: &str = r##"(function(g){
"use strict";

var dbMap = g.__ks_idb_dbs;
if (!dbMap) {
  dbMap = Object.create(null);
  try {
    Object.defineProperty(g, "__ks_idb_dbs", { value: dbMap, configurable: true, writable: true });
  } catch (e) { g.__ks_idb_dbs = dbMap; }
}
if (g.__ks_idb_ready && g.indexedDB && g.IDBFactory) return;

var EventTargetProto = (g.EventTarget && g.EventTarget.prototype) || g.Object.prototype;
var PromiseCtor = g.Promise;
var defineProperty = g.Object.defineProperty;
var objectCreate = g.Object.create;
var isArray = g.Array.isArray;

function domException(name, message) {
  if (typeof g.DOMException === "function") return new g.DOMException(message, name);
  var err = new g.Error(message);
  err.name = name;
  return err;
}

function enqueue(fn) {
  PromiseCtor.resolve().then(fn);
}

function reportError(err) {
  if (typeof g.reportError === "function") {
    try { g.reportError(err); } catch (e) {}
    return;
  }
  if (g.console && typeof g.console.error === "function") {
    try { g.console.error(err); } catch (e2) {}
  }
}

function isDateValue(v) { return typeof g.Date === "function" && v instanceof g.Date; }
function isArrayBufferValue(v) {
  return typeof g.ArrayBuffer === "function" && v instanceof g.ArrayBuffer;
}
function isViewValue(v) {
  return typeof g.ArrayBuffer === "function" && typeof g.ArrayBuffer.isView === "function" &&
    g.ArrayBuffer.isView(v);
}
function isBinaryValue(v) { return isArrayBufferValue(v) || isViewValue(v); }
function isArrayValue(v) { return isArray(v); }

function getPath(value, path) {
  if (path === null || path === undefined || path === "") return undefined;
  var parts = String(path).split(".");
  var cur = value;
  for (var i = 0; i < parts.length; i++) {
    if (cur === null || cur === undefined || typeof cur !== "object") return undefined;
    cur = cur[parts[i]];
  }
  return cur;
}

function setPath(value, path, keyVal) {
  var parts = String(path).split(".");
  var cur = value;
  for (var i = 0; i < parts.length - 1; i++) {
    var next = cur[parts[i]];
    if (next === null || next === undefined || typeof next !== "object") {
      next = {};
      cur[parts[i]] = next;
    }
    cur = next;
  }
  cur[parts[parts.length - 1]] = keyVal;
}

function isValidKey(k, depth) {
  if (depth > 32) return false;
  if (typeof k === "number") return k === k;
  if (typeof k === "string") return true;
  if (isDateValue(k)) return k.getTime() === k.getTime();
  if (isBinaryValue(k)) return true;
  if (isArrayValue(k)) {
    for (var i = 0; i < k.length; i++) {
      if (k[i] === undefined) return false;
      if (!isValidKey(k[i], depth + 1)) return false;
    }
    return true;
  }
  return false;
}

function validateKey(k) {
  if (!isValidKey(k, 0)) throw domException("DataError", "The provided key is not a valid key.");
  return k;
}

function binaryBytes(v) {
  if (isArrayBufferValue(v)) return new g.Uint8Array(v);
  return new g.Uint8Array(v.buffer, v.byteOffset || 0, v.byteLength);
}

function keyRank(k) {
  if (typeof k === "number") return 1;
  if (isDateValue(k)) return 2;
  if (typeof k === "string") return 3;
  if (isBinaryValue(k)) return 4;
  if (isArrayValue(k)) return 5;
  return 0;
}

function compareKeys(a, b) {
  var ra = keyRank(a), rb = keyRank(b);
  if (ra !== rb) return ra < rb ? -1 : 1;
  if (ra === 1) return a < b ? -1 : (a > b ? 1 : 0);
  if (ra === 2) {
    var ta = a.getTime(), tb = b.getTime();
    return ta < tb ? -1 : (ta > tb ? 1 : 0);
  }
  if (ra === 3) return a < b ? -1 : (a > b ? 1 : 0);
  if (ra === 4) {
    var ba = binaryBytes(a), bb = binaryBytes(b);
    var n = ba.length < bb.length ? ba.length : bb.length;
    for (var i = 0; i < n; i++) {
      if (ba[i] !== bb[i]) return ba[i] < bb[i] ? -1 : 1;
    }
    return ba.length < bb.length ? -1 : (ba.length > bb.length ? 1 : 0);
  }
  var la = a.length, lb = b.length;
  var m = la < lb ? la : lb;
  for (var j = 0; j < m; j++) {
    var c = compareKeys(a[j], b[j]);
    if (c !== 0) return c;
  }
  return la < lb ? -1 : (la > lb ? 1 : 0);
}

function cloneBinary(v) {
  if (isArrayBufferValue(v)) {
    var src = new g.Uint8Array(v);
    var out = new g.ArrayBuffer(src.length);
    new g.Uint8Array(out).set(src);
    return out;
  }
  try { return new v.constructor(v); } catch (e) { return v; }
}

function cloneKey(k) {
  if (isArrayValue(k)) {
    var arr = [];
    for (var i = 0; i < k.length; i++) arr.push(cloneKey(k[i]));
    return arr;
  }
  if (isDateValue(k)) return new g.Date(k.getTime());
  if (isBinaryValue(k)) return cloneBinary(k);
  return k;
}

function cloneValue(v, seen) {
  if (v === null || typeof v !== "object") return v;
  if (isDateValue(v)) return new g.Date(v.getTime());
  if (isBinaryValue(v)) return cloneBinary(v);
  if (typeof g.Blob === "function" && v instanceof g.Blob) return v;
  if (typeof g.RegExp === "function" && v instanceof g.RegExp) {
    return new g.RegExp(v.source, v.flags || "");
  }
  if (!seen) seen = typeof g.WeakMap === "function" ? new g.WeakMap() : null;
  if (seen) {
    var found = seen.get(v);
    if (found !== undefined) return found;
  }
  if (isArrayValue(v)) {
    var arr = [];
    if (seen) seen.set(v, arr);
    for (var i = 0; i < v.length; i++) arr.push(cloneValue(v[i], seen));
    return arr;
  }
  if (typeof g.Map === "function" && v instanceof g.Map) {
    var map = new g.Map();
    if (seen) seen.set(v, map);
    v.forEach(function(val, key) { map.set(cloneValue(key, seen), cloneValue(val, seen)); });
    return map;
  }
  if (typeof g.Set === "function" && v instanceof g.Set) {
    var set = new g.Set();
    if (seen) seen.set(v, set);
    v.forEach(function(val) { set.add(cloneValue(val, seen)); });
    return set;
  }
  var proto = g.Object.getPrototypeOf(v);
  if (proto !== null && proto !== g.Object.prototype) return v;
  var out2 = proto === null ? objectCreate(null) : {};
  if (seen) seen.set(v, out2);
  var keys = g.Object.keys(v);
  for (var k = 0; k < keys.length; k++) out2[keys[k]] = cloneValue(v[keys[k]], seen);
  return out2;
}
function isKeyRange(v) {
  return v !== null && typeof v === "object" && v instanceof IDBKeyRange;
}

function makeRange(lower, upper, lowerOpen, upperOpen) {
  if (lower !== undefined) validateKey(lower);
  if (upper !== undefined) validateKey(upper);
  if (lower !== undefined && upper !== undefined) {
    var c = compareKeys(lower, upper);
    if (c > 0 || (c === 0 && (lowerOpen || upperOpen))) {
      throw domException("DataError", "The lower bound is greater than the upper bound.");
    }
  }
  var range = objectCreate(IDBKeyRange.prototype);
  range.lower = lower === undefined ? undefined : cloneKey(lower);
  range.upper = upper === undefined ? undefined : cloneKey(upper);
  range.lowerOpen = !!lowerOpen;
  range.upperOpen = !!upperOpen;
  return range;
}

function keyInRange(range, key) {
  if (!range) return true;
  if (!isKeyRange(range)) return compareKeys(range, key) === 0;
  if (range.lower !== undefined) {
    var c = compareKeys(key, range.lower);
    if (c < 0 || (c === 0 && range.lowerOpen)) return false;
  }
  if (range.upper !== undefined) {
    var c2 = compareKeys(key, range.upper);
    if (c2 > 0 || (c2 === 0 && range.upperOpen)) return false;
  }
  return true;
}

function normalizeQuery(query, required) {
  if (query === undefined || query === null) {
    if (required) throw domException("DataError", "The provided key is not a valid key.");
    return null;
  }
  if (isKeyRange(query)) return query;
  validateKey(query);
  return query;
}

function normalizeCount(count) {
  if (count === undefined) return -1;
  var n = Number(count);
  if (n !== n || n <= 0) return 0;
  if (n > 4294967295) return 4294967295;
  return Math.floor(n);
}

function normalizeDirection(direction) {
  if (direction === undefined || direction === null) return "next";
  var d = String(direction);
  if (d !== "next" && d !== "nextunique" && d !== "prev" && d !== "prevunique") {
    throw new g.TypeError("The direction argument is not a valid cursor direction.");
  }
  return d;
}

function nameList(names) {
  var list = [];
  for (var i = 0; i < names.length; i++) list.push(String(names[i]));
  list.sort();
  var contains = function(name) { return list.indexOf(String(name)) !== -1; };
  var item = function(index) {
    var n = Number(index);
    if (n !== n || n < 0 || n >= list.length) return null;
    return list[Math.floor(n)];
  };
  try {
    defineProperty(list, "contains", { value: contains, writable: true, configurable: true, enumerable: false });
    defineProperty(list, "item", { value: item, writable: true, configurable: true, enumerable: false });
  } catch (e) {
    list.contains = contains;
    list.item = item;
  }
  return list;
}

function addGetter(proto, name, fn) {
  defineProperty(proto, name, { get: fn, enumerable: true, configurable: true });
}

function requireActive(tx) {
  if (!tx._active) throw domException("TransactionInactiveError", "The transaction is not active.");
}

function requireWritable(tx) {
  requireActive(tx);
  if (tx.mode === "readonly") throw domException("ReadOnlyError", "The transaction is read-only.");
}

function dispatch(target, type, props, cancelable) {
  var ev;
  try {
    ev = new g.Event(type, { cancelable: !!cancelable });
  } catch (e) {
    ev = { type: type, bubbles: false, cancelable: !!cancelable, defaultPrevented: false };
  }
  if (props) {
    for (var k in props) ev[k] = props[k];
  }
  if (target && typeof target.dispatchEvent === "function") target.dispatchEvent(ev);
  return ev;
}

function initHandlers(obj, names) {
  for (var i = 0; i < names.length; i++) obj[names[i]] = null;
}

function recordSearch(records, key) {
  var lo = 0, hi = records.length - 1, found = -1;
  while (lo <= hi) {
    var mid = Math.floor((lo + hi) / 2);
    var c = compareKeys(records[mid].key, key);
    if (c === 0) { found = mid; break; }
    if (c < 0) lo = mid + 1; else hi = mid - 1;
  }
  return found >= 0 ? found : -(lo) - 1;
}

function putRecord(store, key, value) {
  var idx = recordSearch(store.records, key);
  if (idx >= 0) {
    store.records[idx] = { key: key, value: value };
  } else {
    store.records.splice(-idx - 1, 0, { key: key, value: value });
  }
}

function normalizeKeyPath(keyPath) {
  if (keyPath === undefined || keyPath === null || keyPath === "") return null;
  if (isArrayValue(keyPath)) {
    if (keyPath.length === 0) return null;
    var out = [];
    for (var i = 0; i < keyPath.length; i++) out.push(String(keyPath[i]));
    return out;
  }
  return String(keyPath);
}

function extractKey(value, keyPath) {
  if (keyPath === null) return undefined;
  if (typeof keyPath === "string") return getPath(value, keyPath);
  var out = [];
  for (var i = 0; i < keyPath.length; i++) {
    var part = getPath(value, keyPath[i]);
    if (part === undefined) return undefined;
    out.push(part);
  }
  return out;
}

function createStoreRecord(name, options) {
  var opts = (options === undefined || options === null) ? {} : options;
  var keyPath = normalizeKeyPath(opts.keyPath);
  var autoIncrement = !!opts.autoIncrement;
  if (autoIncrement && keyPath !== null && typeof keyPath !== "string") {
    throw domException("InvalidAccessError", "The keyPath argument is invalid for autoIncrement.");
  }
  return {
    name: name,
    keyPath: keyPath,
    autoIncrement: autoIncrement,
    nextKey: 1,
    records: [],
    indexes: Object.create(null)
  };
}

function generateKey(store) {
  var key = store.nextKey;
  while (recordSearch(store.records, key) >= 0) key = key + 1;
  store.nextKey = Math.floor(key) + 1;
  return key;
}

function indexKeysForValue(index, value) {
  var k = extractKey(value, index.keyPath);
  if (k === undefined) return [];
  if (index.multiEntry && isArrayValue(k)) {
    var list = [];
    for (var i = 0; i < k.length; i++) {
      try { validateKey(k[i]); list.push(cloneKey(k[i])); } catch (e) {}
    }
    return list;
  }
  try { validateKey(k); } catch (e2) { return []; }
  return [cloneKey(k)];
}

function applyDirection(entries, direction) {
  var reverse = direction === "prev" || direction === "prevunique";
  var unique = direction === "nextunique" || direction === "prevunique";
  if (reverse) entries.reverse();
  if (!unique) return entries;
  var out = [];
  for (var i = 0; i < entries.length; i++) {
    if (out.length > 0 && compareKeys(out[out.length - 1].key, entries[i].key) === 0) continue;
    out.push(entries[i]);
  }
  return out;
}

function collectStoreEntries(store, range, direction) {
  var entries = [];
  var recs = store.records;
  for (var i = 0; i < recs.length; i++) {
    if (!keyInRange(range, recs[i].key)) continue;
    entries.push({ key: recs[i].key, primaryKey: recs[i].key, value: recs[i].value });
  }
  return applyDirection(entries, direction);
}

function collectIndexEntries(store, index) {
  var entries = [];
  for (var i = 0; i < store.records.length; i++) {
    var rec = store.records[i];
    var keys = indexKeysForValue(index, rec.value);
    for (var j = 0; j < keys.length; j++) {
      entries.push({ key: keys[j], primaryKey: rec.key, value: rec.value, order: entries.length });
    }
  }
  entries.sort(function(a, b) {
    var c = compareKeys(a.key, b.key);
    if (c !== 0) return c;
    var cp = compareKeys(a.primaryKey, b.primaryKey);
    if (cp !== 0) return cp;
    return a.order - b.order;
  });
  if (!index.unique) return entries;
  var out = [];
  for (var n = 0; n < entries.length; n++) {
    if (out.length > 0 && compareKeys(out[out.length - 1].key, entries[n].key) === 0) continue;
    out.push(entries[n]);
  }
  return out;
}

function indexHasKey(index, value, key) {
  var existing = indexKeysForValue(index, value);
  for (var i = 0; i < existing.length; i++) {
    if (compareKeys(existing[i], key) === 0) return true;
  }
  return false;
}

function checkUniqueIndexes(store, key, value) {
  var names = [];
  for (var name in store.indexes) names.push(name);
  for (var n = 0; n < names.length; n++) {
    var idx = store.indexes[names[n]];
    if (!idx.unique) continue;
    var keys = indexKeysForValue(idx, value);
    for (var i = 0; i < keys.length; i++) {
      for (var r = 0; r < store.records.length; r++) {
        var rec = store.records[r];
        if (compareKeys(rec.key, key) === 0) continue;
        if (indexHasKey(idx, rec.value, keys[i])) return false;
      }
    }
  }
  return true;
}
function IDBFactory() { throw new g.TypeError("Illegal constructor"); }
function IDBRequest() { throw new g.TypeError("Illegal constructor"); }
function IDBOpenDBRequest() { throw new g.TypeError("Illegal constructor"); }
function IDBDatabase() { throw new g.TypeError("Illegal constructor"); }
function IDBTransaction() { throw new g.TypeError("Illegal constructor"); }
function IDBObjectStore() { throw new g.TypeError("Illegal constructor"); }
function IDBIndex() { throw new g.TypeError("Illegal constructor"); }
function IDBCursor() { throw new g.TypeError("Illegal constructor"); }
function IDBCursorWithValue() { throw new g.TypeError("Illegal constructor"); }
function IDBKeyRange() { throw new g.TypeError("Illegal constructor"); }
function IDBVersionChangeEvent(type, init) {
  var i = init || {};
  return makeVersionChangeEvent(String(type),
    i.oldVersion === undefined ? 0 : i.oldVersion,
    i.newVersion === undefined ? null : i.newVersion);
}

function setupProto(ctor, parentProto, tag) {
  ctor.prototype = objectCreate(parentProto);
  try {
    defineProperty(ctor.prototype, "constructor", { value: ctor, writable: true, configurable: true });
  } catch (e) {}
  if (tag && g.Symbol && g.Symbol.toStringTag) {
    try {
      defineProperty(ctor.prototype, g.Symbol.toStringTag, { value: tag, configurable: true });
    } catch (e2) {}
  }
}

setupProto(IDBFactory, g.Object.prototype, "IDBFactory");
setupProto(IDBRequest, EventTargetProto, "IDBRequest");
setupProto(IDBOpenDBRequest, IDBRequest.prototype, "IDBOpenDBRequest");
setupProto(IDBDatabase, EventTargetProto, "IDBDatabase");
setupProto(IDBTransaction, EventTargetProto, "IDBTransaction");
setupProto(IDBObjectStore, g.Object.prototype, "IDBObjectStore");
setupProto(IDBIndex, g.Object.prototype, "IDBIndex");
setupProto(IDBCursor, g.Object.prototype, "IDBCursor");
setupProto(IDBCursorWithValue, IDBCursor.prototype, "IDBCursorWithValue");
setupProto(IDBKeyRange, g.Object.prototype, "IDBKeyRange");
IDBVersionChangeEvent.prototype = objectCreate(g.Event.prototype);
try {
  defineProperty(IDBVersionChangeEvent.prototype, "constructor",
    { value: IDBVersionChangeEvent, writable: true, configurable: true });
} catch (e) {}

function makeVersionChangeEvent(type, oldVersion, newVersion) {
  var ev;
  try {
    ev = new g.Event(type);
  } catch (e) {
    ev = { type: type, bubbles: false, cancelable: false, defaultPrevented: false };
  }
  ev.oldVersion = oldVersion;
  ev.newVersion = newVersion;
  try {
    if (g.Object.setPrototypeOf) g.Object.setPrototypeOf(ev, IDBVersionChangeEvent.prototype);
  } catch (e2) {}
  return ev;
}

IDBKeyRange.only = function(value) {
  if (arguments.length < 1) throw new g.TypeError("Failed to execute 'only' on 'IDBKeyRange': 1 argument required, but only 0 present.");
  validateKey(value);
  return makeRange(value, value, false, false);
};
IDBKeyRange.lowerBound = function(lower, open) {
  if (arguments.length < 1) throw new g.TypeError("Failed to execute 'lowerBound' on 'IDBKeyRange': 1 argument required, but only 0 present.");
  return makeRange(lower, undefined, !!open, false);
};
IDBKeyRange.upperBound = function(upper, open) {
  if (arguments.length < 1) throw new g.TypeError("Failed to execute 'upperBound' on 'IDBKeyRange': 1 argument required, but only 0 present.");
  return makeRange(undefined, upper, false, !!open);
};
IDBKeyRange.bound = function(lower, upper, lowerOpen, upperOpen) {
  if (arguments.length < 2) throw new g.TypeError("Failed to execute 'bound' on 'IDBKeyRange': 2 arguments required.");
  return makeRange(lower, upper, !!lowerOpen, !!upperOpen);
};
IDBKeyRange.prototype.includes = function(key) {
  if (arguments.length < 1) throw new g.TypeError("Failed to execute 'includes' on 'IDBKeyRange': 1 argument required.");
  validateKey(key);
  return keyInRange(this, key);
};

function snapshotStore(tx, name) {
  if (tx._snapshots[name]) return;
  var storeRec = tx.db._db.stores[name];
  if (!storeRec) return;
  tx._snapshots[name] = { records: storeRec.records.slice(), nextKey: storeRec.nextKey };
}

function restoreSnapshots(tx) {
  for (var name in tx._snapshots) {
    var snap = tx._snapshots[name];
    var storeRec = tx.db._db.stores[name];
    if (!storeRec) continue;
    storeRec.records = snap.records.slice();
    storeRec.nextKey = snap.nextKey;
  }
  if (tx._isVersionChange && tx._createdStores) {
    for (var i = 0; i < tx._createdStores.length; i++) delete tx.db._db.stores[tx._createdStores[i]];
  }
}

function makeTransaction(db, storeNames, mode, isVersionChange) {
  var tx = objectCreate(IDBTransaction.prototype);
  initHandlers(tx, ["oncomplete", "onerror", "onabort"]);
  tx.db = db;
  tx.mode = mode;
  tx.error = null;
  tx._active = true;
  tx._finished = false;
  tx._aborted = false;
  tx._pending = 0;
  tx._isVersionChange = !!isVersionChange;
  tx._storeNames = storeNames;
  tx._snapshots = Object.create(null);
  tx._createdStores = [];
  tx._storeHandles = Object.create(null);
  tx._onDone = [];
  if (storeNames) {
    for (var i = 0; i < storeNames.length; i++) snapshotStore(tx, storeNames[i]);
  }
  scheduleComplete(tx);
  return tx;
}

function runDone(tx) {
  var callbacks = tx._onDone;
  if (!callbacks || callbacks.length === 0) return;
  tx._onDone = [];
  for (var i = 0; i < callbacks.length; i++) {
    try { callbacks[i](); } catch (e) { reportError(e); }
  }
}

function finishTransaction(tx) {
  tx._active = false;
  tx._finished = true;
  dispatch(tx, "complete");
  runDone(tx);
}

function scheduleComplete(tx) {
  if (!tx._active || tx._pending > 0 || tx._completeScheduled) return;
  tx._completeScheduled = true;
  var finish = function() {
    tx._completeScheduled = false;
    if (!tx._active || tx._pending > 0) return;
    finishTransaction(tx);
  };
  if (typeof g.setTimeout === "function") {
    g.setTimeout(finish, 0);
  } else {
    enqueue(function() { enqueue(finish); });
  }
}

function abortTransaction(tx, error, fireError) {
  if (!tx._active) return;
  tx._active = false;
  tx._finished = true;
  tx._aborted = true;
  tx.error = error || null;
  restoreSnapshots(tx);
  enqueue(function() {
    if (fireError && tx.error) dispatch(tx, "error", null, true);
    dispatch(tx, "abort");
    runDone(tx);
  });
}

function makeRequest(source, isOpen) {
  var req = objectCreate(isOpen ? IDBOpenDBRequest.prototype : IDBRequest.prototype);
  if (isOpen) initHandlers(req, ["onsuccess", "onerror", "onblocked", "onupgradeneeded"]);
  else initHandlers(req, ["onsuccess", "onerror"]);
  req.result = undefined;
  req.error = null;
  req.readyState = "pending";
  req.source = source || null;
  req.transaction = null;
  return req;
}

function failRequest(tx, req, error) {
  req.error = error;
  req.readyState = "done";
  var ev = dispatch(req, "error", null, true);
  if (!ev.defaultPrevented) abortTransaction(tx, error, true);
}

function queueRequest(tx, req, source, fn) {
  requireActive(tx);
  if (source) req.source = source;
  req.transaction = tx;
  req.readyState = "pending";
  req.error = null;
  tx._pending++;
  var outcome, failed = false;
  try {
    outcome = fn();
  } catch (err) {
    failed = true;
    outcome = err;
  }
  enqueue(function() {
    if (!tx._active) { tx._pending--; return; }
    if (failed) {
      tx._pending--;
      failRequest(tx, req, outcome);
      if (tx._active) scheduleComplete(tx);
      return;
    }
    req.result = outcome;
    req.error = null;
    req.readyState = "done";
    dispatch(req, "success");
    tx._pending--;
    scheduleComplete(tx);
  });
  return req;
}

function makeConnection(rec) {
  var db = objectCreate(IDBDatabase.prototype);
  initHandlers(db, ["onversionchange", "onclose", "onblocked"]);
  db._db = rec;
  db._closed = false;
  db._upgrading = false;
  db._versionchangeTx = null;
  if (!rec._connections) rec._connections = [];
  rec._connections.push(db);
  return db;
}

function makeObjectStoreHandle(tx, storeRec) {
  var store = objectCreate(IDBObjectStore.prototype);
  store._tx = tx;
  store._store = storeRec;
  store._indexCache = Object.create(null);
  return store;
}

function makeIndexHandle(tx, storeHandle, meta) {
  var index = objectCreate(IDBIndex.prototype);
  index._tx = tx;
  index._storeHandle = storeHandle;
  index._store = storeHandle._store;
  index._meta = meta;
  return index;
}
addGetter(IDBObjectStore.prototype, "name", function() { return this._store.name; });
addGetter(IDBObjectStore.prototype, "keyPath", function() {
  var kp = this._store.keyPath;
  if (kp === null) return null;
  return isArrayValue(kp) ? kp.slice() : kp;
});
addGetter(IDBObjectStore.prototype, "autoIncrement", function() {
  return this._store.autoIncrement;
});
addGetter(IDBObjectStore.prototype, "indexNames", function() {
  var names = [];
  for (var k in this._store.indexes) names.push(k);
  return nameList(names);
});
addGetter(IDBObjectStore.prototype, "transaction", function() { return this._tx; });

addGetter(IDBIndex.prototype, "name", function() { return this._meta.name; });
addGetter(IDBIndex.prototype, "keyPath", function() {
  var kp = this._meta.keyPath;
  return isArrayValue(kp) ? kp.slice() : kp;
});
addGetter(IDBIndex.prototype, "unique", function() { return this._meta.unique; });
addGetter(IDBIndex.prototype, "multiEntry", function() { return this._meta.multiEntry; });
addGetter(IDBIndex.prototype, "objectStore", function() { return this._storeHandle; });

addGetter(IDBTransaction.prototype, "objectStoreNames", function() {
  var names = [];
  if (this._storeNames) {
    for (var i = 0; i < this._storeNames.length; i++) names.push(this._storeNames[i]);
  } else {
    for (var k in this.db._db.stores) names.push(k);
  }
  return nameList(names);
});

IDBTransaction.prototype.objectStore = function(name) {
  if (arguments.length < 1) throw new g.TypeError("Failed to execute 'objectStore' on 'IDBTransaction': 1 argument required, but only 0 present.");
  if (!this._active) throw domException("InvalidStateError", "The transaction has finished.");
  var key = String(name);
  var storeRec = this.db._db.stores[key] || null;
  if (!storeRec || (this._storeNames && this._storeNames.indexOf(key) === -1)) {
    throw domException("NotFoundError", "The specified object store was not found.");
  }
  snapshotStore(this, key);
  if (!this._storeHandles[key]) {
    this._storeHandles[key] = makeObjectStoreHandle(this, storeRec);
  }
  return this._storeHandles[key];
};

IDBTransaction.prototype.abort = function() {
  if (!this._active) throw domException("InvalidStateError", "The transaction has finished.");
  abortTransaction(this, domException("AbortError", "The transaction was aborted."), false);
};

IDBTransaction.prototype.commit = function() {
  if (!this._active) throw domException("InvalidStateError", "The transaction has finished.");
  scheduleComplete(this);
};

addGetter(IDBDatabase.prototype, "name", function() { return this._db.name; });
addGetter(IDBDatabase.prototype, "version", function() { return this._db.version; });
addGetter(IDBDatabase.prototype, "objectStoreNames", function() {
  var names = [];
  for (var k in this._db.stores) names.push(k);
  return nameList(names);
});

IDBDatabase.prototype.createObjectStore = function(name, options) {
  if (arguments.length < 1) throw new g.TypeError("Failed to execute 'createObjectStore' on 'IDBDatabase': 1 argument required, but only 0 present.");
  if (!this._upgrading) throw domException("InvalidStateError", "The database is not running a version change transaction.");
  var storeName = String(name);
  if (this._db.stores[storeName]) throw domException("ConstraintError", "An object store with the given name already exists.");
  var storeRec = createStoreRecord(storeName, options);
  this._db.stores[storeName] = storeRec;
  var tx = this._versionchangeTx;
  if (!tx) throw domException("InvalidStateError", "The database is not running a version change transaction.");
  tx._createdStores.push(storeName);
  return makeObjectStoreHandle(tx, storeRec);
};

IDBDatabase.prototype.deleteObjectStore = function(name) {
  if (arguments.length < 1) throw new g.TypeError("Failed to execute 'deleteObjectStore' on 'IDBDatabase': 1 argument required, but only 0 present.");
  if (!this._upgrading) throw domException("InvalidStateError", "The database is not running a version change transaction.");
  var storeName = String(name);
  if (!this._db.stores[storeName]) throw domException("NotFoundError", "The specified object store was not found.");
  delete this._db.stores[storeName];
};

IDBDatabase.prototype.transaction = function(storeNames, mode) {
  if (this._closed) throw domException("InvalidStateError", "The database connection is closing.");
  var names;
  if (typeof storeNames === "string") {
    names = [storeNames];
  } else if (storeNames && typeof storeNames.length === "number") {
    names = [];
    for (var i = 0; i < storeNames.length; i++) names.push(String(storeNames[i]));
  } else {
    throw new g.TypeError("The storeNames argument must be a string or an array of strings.");
  }
  if (names.length === 0) throw domException("InvalidAccessError", "The storeNames argument must not be empty.");
  var m = (mode === undefined || mode === null) ? "readonly" : String(mode);
  if (m !== "readonly" && m !== "readwrite") throw new g.TypeError("The mode argument is invalid.");
  for (var j = 0; j < names.length; j++) {
    if (!this._db.stores[names[j]]) throw domException("NotFoundError", "The specified object store was not found.");
  }
  return makeTransaction(this, names, m, false);
};

IDBDatabase.prototype.close = function() {
  if (this._closed) return;
  this._closed = true;
  var conns = this._db._connections;
  if (conns) {
    var idx = conns.indexOf(this);
    if (idx !== -1) conns.splice(idx, 1);
  }
  dispatch(this, "close");
};
function storeWrite(handle, value, keyArg, hasKey, isAdd) {
  var tx = handle._tx;
  var store = handle._store;
  requireWritable(tx);
  var cloned = cloneValue(value);
  var key;
  if (store.keyPath !== null) {
    if (hasKey) throw domException("DataError", "The object store uses in-line keys and the key parameter was provided.");
    key = extractKey(cloned, store.keyPath);
    if (key === undefined) {
      if (!store.autoIncrement) throw domException("DataError", "Evaluating the object store's key path did not yield a value.");
      key = generateKey(store);
      if (typeof store.keyPath === "string") {
        try { setPath(cloned, store.keyPath, key); }
        catch (e) { throw domException("DataError", "The key path could not be evaluated."); }
      }
    }
    validateKey(key);
    key = cloneKey(key);
  } else if (hasKey) {
    validateKey(keyArg);
    key = cloneKey(keyArg);
  } else if (store.autoIncrement) {
    key = generateKey(store);
  } else {
    throw domException("DataError", "The object store uses out-of-line keys and has no key generator and the key parameter was not provided.");
  }
  var req = makeRequest(handle, false);
  return queueRequest(tx, req, handle, function() {
    var idx = recordSearch(store.records, key);
    if (isAdd && idx >= 0) throw domException("ConstraintError", "A record with the same key already exists.");
    if (!checkUniqueIndexes(store, key, cloned)) throw domException("ConstraintError", "A unique index constraint was not satisfied.");
    putRecord(store, key, cloned);
    return cloneKey(key);
  });
}

IDBObjectStore.prototype.put = function(value, key) {
  if (arguments.length < 1) throw new g.TypeError("Failed to execute 'put' on 'IDBObjectStore': 1 argument required, but only 0 present.");
  return storeWrite(this, value, key, key !== undefined, false);
};

IDBObjectStore.prototype.add = function(value, key) {
  if (arguments.length < 1) throw new g.TypeError("Failed to execute 'add' on 'IDBObjectStore': 1 argument required, but only 0 present.");
  return storeWrite(this, value, key, key !== undefined, true);
};

IDBObjectStore.prototype.get = function(key) {
  if (arguments.length < 1) throw new g.TypeError("Failed to execute 'get' on 'IDBObjectStore': 1 argument required, but only 0 present.");
  var handle = this;
  requireActive(handle._tx);
  validateKey(key);
  var req = makeRequest(handle, false);
  return queueRequest(handle._tx, req, handle, function() {
    var idx = recordSearch(handle._store.records, key);
    if (idx < 0) return undefined;
    return cloneValue(handle._store.records[idx].value);
  });
};

IDBObjectStore.prototype.getKey = function(key) {
  if (arguments.length < 1) throw new g.TypeError("Failed to execute 'getKey' on 'IDBObjectStore': 1 argument required, but only 0 present.");
  var handle = this;
  requireActive(handle._tx);
  validateKey(key);
  var req = makeRequest(handle, false);
  return queueRequest(handle._tx, req, handle, function() {
    var idx = recordSearch(handle._store.records, key);
    if (idx < 0) return undefined;
    return cloneKey(handle._store.records[idx].key);
  });
};

IDBObjectStore.prototype.getAll = function(query, count) {
  var handle = this;
  requireActive(handle._tx);
  var range = normalizeQuery(query, false);
  var limit = normalizeCount(count);
  var req = makeRequest(handle, false);
  return queueRequest(handle._tx, req, handle, function() {
    var out = [];
    if (limit === 0) return out;
    var recs = handle._store.records;
    for (var i = 0; i < recs.length; i++) {
      if (!keyInRange(range, recs[i].key)) continue;
      out.push(cloneValue(recs[i].value));
      if (limit !== -1 && out.length >= limit) break;
    }
    return out;
  });
};

IDBObjectStore.prototype.getAllKeys = function(query, count) {
  var handle = this;
  requireActive(handle._tx);
  var range = normalizeQuery(query, false);
  var limit = normalizeCount(count);
  var req = makeRequest(handle, false);
  return queueRequest(handle._tx, req, handle, function() {
    var out = [];
    if (limit === 0) return out;
    var recs = handle._store.records;
    for (var i = 0; i < recs.length; i++) {
      if (!keyInRange(range, recs[i].key)) continue;
      out.push(cloneKey(recs[i].key));
      if (limit !== -1 && out.length >= limit) break;
    }
    return out;
  });
};

IDBObjectStore.prototype["delete"] = function(key) {
  if (arguments.length < 1) throw new g.TypeError("Failed to execute 'delete' on 'IDBObjectStore': 1 argument required, but only 0 present.");
  var handle = this;
  requireWritable(handle._tx);
  var range = normalizeQuery(key, true);
  var req = makeRequest(handle, false);
  return queueRequest(handle._tx, req, handle, function() {
    var store = handle._store;
    var kept = [];
    for (var i = 0; i < store.records.length; i++) {
      if (!keyInRange(range, store.records[i].key)) kept.push(store.records[i]);
    }
    store.records = kept;
    return undefined;
  });
};

IDBObjectStore.prototype.clear = function() {
  var handle = this;
  requireWritable(handle._tx);
  var req = makeRequest(handle, false);
  return queueRequest(handle._tx, req, handle, function() {
    handle._store.records = [];
    return undefined;
  });
};

IDBObjectStore.prototype.count = function(query) {
  var handle = this;
  requireActive(handle._tx);
  var range = normalizeQuery(query, false);
  var req = makeRequest(handle, false);
  return queueRequest(handle._tx, req, handle, function() {
    var n = 0, recs = handle._store.records;
    for (var i = 0; i < recs.length; i++) {
      if (keyInRange(range, recs[i].key)) n++;
    }
    return n;
  });
};

function storeOpenCursor(handle, query, direction, keyOnly) {
  requireActive(handle._tx);
  var range = normalizeQuery(query, false);
  var dir = normalizeDirection(direction);
  var req = makeRequest(handle, false);
  return queueRequest(handle._tx, req, handle, function() {
    var items = collectStoreEntries(handle._store, range, dir);
    return buildCursor(req, handle, handle, items, dir, keyOnly, handle._tx);
  });
}

IDBObjectStore.prototype.openCursor = function(query, direction) {
  return storeOpenCursor(this, query, direction, false);
};
IDBObjectStore.prototype.openKeyCursor = function(query, direction) {
  return storeOpenCursor(this, query, direction, true);
};

IDBObjectStore.prototype.createIndex = function(name, keyPath, options) {
  if (arguments.length < 2) throw new g.TypeError("Failed to execute 'createIndex' on 'IDBObjectStore': 2 arguments required.");
  var tx = this._tx;
  if (!tx._active || !tx._isVersionChange) throw domException("InvalidStateError", "The transaction is not a version change transaction.");
  var indexName = String(name);
  if (this._store.indexes[indexName]) throw domException("ConstraintError", "An index with the given name already exists.");
  var kp = normalizeKeyPath(keyPath);
  if (kp === null) throw domException("SyntaxError", "The keyPath argument is not a valid key path.");
  var opts = (options === undefined || options === null) ? {} : options;
  var meta = { name: indexName, keyPath: kp, unique: !!opts.unique, multiEntry: !!opts.multiEntry };
  this._store.indexes[indexName] = meta;
  return makeIndexHandle(tx, this, meta);
};

IDBObjectStore.prototype.deleteIndex = function(name) {
  if (arguments.length < 1) throw new g.TypeError("Failed to execute 'deleteIndex' on 'IDBObjectStore': 1 argument required.");
  var tx = this._tx;
  if (!tx._active || !tx._isVersionChange) throw domException("InvalidStateError", "The transaction is not a version change transaction.");
  var indexName = String(name);
  if (!this._store.indexes[indexName]) throw domException("NotFoundError", "The specified index was not found.");
  delete this._store.indexes[indexName];
};

IDBObjectStore.prototype.index = function(name) {
  if (arguments.length < 1) throw new g.TypeError("Failed to execute 'index' on 'IDBObjectStore': 1 argument required.");
  var indexName = String(name);
  var meta = this._store.indexes[indexName];
  if (!meta) throw domException("NotFoundError", "The specified index was not found.");
  if (!this._indexCache[indexName]) {
    this._indexCache[indexName] = makeIndexHandle(this._tx, this, meta);
  }
  return this._indexCache[indexName];
};
addGetter(IDBCursor.prototype, "key", function() { return this._key; });
addGetter(IDBCursor.prototype, "primaryKey", function() { return this._primaryKey; });
addGetter(IDBCursor.prototype, "source", function() { return this._source; });
addGetter(IDBCursor.prototype, "direction", function() { return this._direction; });
addGetter(IDBCursor.prototype, "request", function() { return this._request; });
addGetter(IDBCursorWithValue.prototype, "value", function() {
  return this._keyOnly ? undefined : cloneValue(this._value);
});

function buildCursor(req, source, storeHandle, items, dir, keyOnly, tx) {
  if (items.length === 0) return null;
  var cursor = objectCreate(keyOnly ? IDBCursor.prototype : IDBCursorWithValue.prototype);
  cursor._request = req;
  cursor._source = source;
  cursor._storeHandle = storeHandle;
  cursor._items = items;
  cursor._pos = 0;
  cursor._direction = dir;
  cursor._keyOnly = keyOnly;
  cursor._tx = tx;
  cursor._gotValue = true;
  cursor._key = cloneKey(items[0].key);
  cursor._primaryKey = cloneKey(items[0].primaryKey);
  cursor._value = items[0].value;
  return cursor;
}

function cursorStateCheck(cursor) {
  var tx = cursor._tx;
  if (!tx._active) throw domException("TransactionInactiveError", "The transaction is not active.");
  if (!cursor._gotValue) throw domException("InvalidStateError", "The cursor is being iterated or has iterated past its end.");
}

function cursorJump(cursor, nextPos) {
  var req = cursor._request;
  var tx = cursor._tx;
  cursor._gotValue = false;
  req.readyState = "pending";
  tx._pending++;
  enqueue(function() {
    if (!tx._active) { tx._pending--; return; }
    var items = cursor._items;
    if (nextPos >= items.length) {
      cursor._key = undefined;
      cursor._primaryKey = undefined;
      cursor._value = undefined;
      req.result = null;
    } else {
      cursor._pos = nextPos;
      cursor._gotValue = true;
      cursor._key = cloneKey(items[nextPos].key);
      cursor._primaryKey = cloneKey(items[nextPos].primaryKey);
      cursor._value = items[nextPos].value;
      req.result = cursor;
    }
    req.readyState = "done";
    dispatch(req, "success");
    tx._pending--;
    scheduleComplete(tx);
  });
}

IDBCursor.prototype["continue"] = function(key) {
  cursorStateCheck(this);
  if (key === undefined) { cursorJump(this, this._pos + 1); return undefined; }
  validateKey(key);
  var dir = (this._direction === "prev" || this._direction === "prevunique") ? -1 : 1;
  var i = this._pos + 1;
  var items = this._items;
  while (i < items.length) {
    var c = compareKeys(items[i].key, key);
    if (dir > 0 ? c >= 0 : c <= 0) break;
    i++;
  }
  cursorJump(this, i);
  return undefined;
};

IDBCursor.prototype.advance = function(count) {
  cursorStateCheck(this);
  var n = Number(count);
  if (n !== n || n <= 0) throw new g.TypeError("The count argument must be greater than 0.");
  cursorJump(this, this._pos + Math.floor(n));
};

IDBCursor.prototype.continuePrimaryKey = function(key, primaryKey) {
  if (arguments.length < 2) throw new g.TypeError("Failed to execute 'continuePrimaryKey' on 'IDBCursor': 2 arguments required.");
  cursorStateCheck(this);
  validateKey(key);
  validateKey(primaryKey);
  if (this._direction !== "next" && this._direction !== "prev") {
    throw domException("InvalidAccessError", "The cursor direction is not valid for continuePrimaryKey.");
  }
  var dir = this._direction === "prev" ? -1 : 1;
  var i = this._pos + 1;
  var items = this._items;
  while (i < items.length) {
    var c = compareKeys(items[i].key, key);
    if (dir > 0) {
      if (c > 0 || (c === 0 && compareKeys(items[i].primaryKey, primaryKey) > 0)) break;
    } else if (c < 0 || (c === 0 && compareKeys(items[i].primaryKey, primaryKey) < 0)) break;
    i++;
  }
  cursorJump(this, i);
};

IDBCursor.prototype["delete"] = function() {
  cursorStateCheck(this);
  var storeHandle = this._storeHandle;
  var primaryKey = this._primaryKey;
  var tx = this._tx;
  requireWritable(tx);
  var req = makeRequest(storeHandle, false);
  return queueRequest(tx, req, storeHandle, function() {
    var store = storeHandle._store;
    var idx = recordSearch(store.records, primaryKey);
    if (idx >= 0) store.records.splice(idx, 1);
    return undefined;
  });
};

IDBCursor.prototype.update = function(value) {
  if (arguments.length < 1) throw new g.TypeError("Failed to execute 'update' on 'IDBCursor': 1 argument required, but only 0 present.");
  cursorStateCheck(this);
  var storeHandle = this._storeHandle;
  var primaryKey = this._primaryKey;
  var tx = this._tx;
  requireWritable(tx);
  var store = storeHandle._store;
  var cloned = cloneValue(value);
  var key;
  if (store.keyPath !== null) {
    key = extractKey(cloned, store.keyPath);
    if (key === undefined) throw domException("DataError", "Evaluating the object store's key path did not yield a value.");
    validateKey(key);
    if (compareKeys(key, primaryKey) !== 0) throw domException("DataError", "The key of the new value does not match the cursor's primary key.");
    key = cloneKey(key);
  } else {
    key = cloneKey(primaryKey);
  }
  var req = makeRequest(storeHandle, false);
  return queueRequest(tx, req, storeHandle, function() {
    var idx = recordSearch(store.records, key);
    if (idx < 0) throw domException("DataError", "The record was deleted.");
    store.records[idx] = { key: key, value: cloned };
    return cloneKey(key);
  });
};

function indexEntriesFor(handle, range, dir) {
  var entries = collectIndexEntries(handle._store, handle._meta);
  entries = applyDirection(entries, dir || "next");
  var out = [];
  for (var i = 0; i < entries.length; i++) {
    if (keyInRange(range, entries[i].key)) out.push(entries[i]);
  }
  return out;
}

IDBIndex.prototype.get = function(key) {
  if (arguments.length < 1) throw new g.TypeError("Failed to execute 'get' on 'IDBIndex': 1 argument required, but only 0 present.");
  var handle = this;
  requireActive(handle._tx);
  var range = normalizeQuery(key, true);
  var req = makeRequest(handle, false);
  return queueRequest(handle._tx, req, handle, function() {
    var entries = indexEntriesFor(handle, range, "next");
    return entries.length === 0 ? undefined : cloneValue(entries[0].value);
  });
};

IDBIndex.prototype.getKey = function(key) {
  if (arguments.length < 1) throw new g.TypeError("Failed to execute 'getKey' on 'IDBIndex': 1 argument required, but only 0 present.");
  var handle = this;
  requireActive(handle._tx);
  var range = normalizeQuery(key, true);
  var req = makeRequest(handle, false);
  return queueRequest(handle._tx, req, handle, function() {
    var entries = indexEntriesFor(handle, range, "next");
    return entries.length === 0 ? undefined : cloneKey(entries[0].primaryKey);
  });
};

IDBIndex.prototype.getAll = function(query, count) {
  var handle = this;
  requireActive(handle._tx);
  var range = normalizeQuery(query, false);
  var limit = normalizeCount(count);
  var req = makeRequest(handle, false);
  return queueRequest(handle._tx, req, handle, function() {
    var out = [];
    if (limit === 0) return out;
    var entries = indexEntriesFor(handle, range, "next");
    for (var i = 0; i < entries.length; i++) {
      out.push(cloneValue(entries[i].value));
      if (limit !== -1 && out.length >= limit) break;
    }
    return out;
  });
};

IDBIndex.prototype.getAllKeys = function(query, count) {
  var handle = this;
  requireActive(handle._tx);
  var range = normalizeQuery(query, false);
  var limit = normalizeCount(count);
  var req = makeRequest(handle, false);
  return queueRequest(handle._tx, req, handle, function() {
    var out = [];
    if (limit === 0) return out;
    var entries = indexEntriesFor(handle, range, "next");
    for (var i = 0; i < entries.length; i++) {
      out.push(cloneKey(entries[i].primaryKey));
      if (limit !== -1 && out.length >= limit) break;
    }
    return out;
  });
};

IDBIndex.prototype.count = function(query) {
  var handle = this;
  requireActive(handle._tx);
  var range = normalizeQuery(query, false);
  var req = makeRequest(handle, false);
  return queueRequest(handle._tx, req, handle, function() {
    return indexEntriesFor(handle, range, "next").length;
  });
};

function indexOpenCursor(handle, query, direction, keyOnly) {
  requireActive(handle._tx);
  var range = normalizeQuery(query, false);
  var dir = normalizeDirection(direction);
  var req = makeRequest(handle, false);
  return queueRequest(handle._tx, req, handle, function() {
    var entries = indexEntriesFor(handle, range, dir);
    return buildCursor(req, handle, handle._storeHandle, entries, dir, keyOnly, handle._tx);
  });
}

IDBIndex.prototype.openCursor = function(query, direction) {
  return indexOpenCursor(this, query, direction, false);
};
IDBIndex.prototype.openKeyCursor = function(query, direction) {
  return indexOpenCursor(this, query, direction, true);
};

function failOpenRequest(req, error) {
  req.error = error;
  req.readyState = "done";
  dispatch(req, "error", null, true);
}

function openDatabaseStep(req, dbName, requestedVersion, hasVersion) {
  var rec = dbMap[dbName] || null;
  var oldVersion = rec ? rec.version : 0;
  var newVersion = hasVersion ? requestedVersion : (rec ? rec.version : 1);
  if (newVersion < oldVersion) {
    failOpenRequest(req, domException("VersionError", "The requested version (" + newVersion + ") is less than the existing version (" + oldVersion + ")."));
    return;
  }
  if (newVersion === oldVersion && rec) {
    req.result = makeConnection(rec);
    req.readyState = "done";
    dispatch(req, "success");
    return;
  }
  if (!rec) {
    rec = { name: dbName, version: 0, stores: Object.create(null), _connections: [] };
    dbMap[dbName] = rec;
  }
  var db = makeConnection(rec);
  var vcTx = makeTransaction(db, null, "versionchange", true);
  db._versionchangeTx = vcTx;
  db._upgrading = true;
  rec.version = newVersion;
  req.result = db;
  req.transaction = vcTx;
  var upgradeError = null;
  try {
    var upEv = makeVersionChangeEvent("upgradeneeded", oldVersion, newVersion);
    req.dispatchEvent(upEv);
  } catch (err) {
    upgradeError = err;
  }
  db._upgrading = false;
  if (upgradeError) {
    abortTransaction(vcTx, upgradeError, true);
    req.transaction = null;
    if (oldVersion === 0) delete dbMap[dbName];
    else rec.version = oldVersion;
    failOpenRequest(req, upgradeError);
    return;
  }
  vcTx._onDone.push(function() {
    req.transaction = null;
    if (vcTx._aborted) {
      if (oldVersion === 0) delete dbMap[dbName];
      else rec.version = oldVersion;
      failOpenRequest(req, vcTx.error || domException("AbortError", "The version change transaction was aborted."));
      return;
    }
    req.readyState = "done";
    dispatch(req, "success");
  });
  if (!vcTx._active) {
    runDone(vcTx);
    return;
  }
  scheduleComplete(vcTx);
}

function deleteDatabase(name, req) {
  var dbName = String(name);
  enqueue(function() {
    var rec = dbMap[dbName] || null;
    var oldVersion = rec ? rec.version : 0;
    if (rec) {
      var conns = rec._connections ? rec._connections.slice() : [];
      for (var i = 0; i < conns.length; i++) {
        try { conns[i].dispatchEvent(makeVersionChangeEvent("versionchange", oldVersion, null)); } catch (e) {}
      }
      delete dbMap[dbName];
    }
    req.result = undefined;
    req.readyState = "done";
    dispatch(req, "success");
  });
}

IDBFactory.prototype.open = function(name, version) {
  if (arguments.length < 1) throw new g.TypeError("Failed to execute 'open' on 'IDBFactory': 1 argument required, but only 0 present.");
  var hasVersion = version !== undefined && version !== null;
  var v = 0;
  if (hasVersion) {
    v = Number(version);
    if (v !== v || v <= 0 || Math.floor(v) !== v || v > 9007199254740991) {
      throw new g.TypeError("The version provided is not a valid unsigned long long.");
    }
  }
  var req = makeRequest(null, true);
  var dbName = String(name);
  enqueue(function() { openDatabaseStep(req, dbName, v, hasVersion); });
  return req;
};

IDBFactory.prototype.deleteDatabase = function(name) {
  if (arguments.length < 1) throw new g.TypeError("Failed to execute 'deleteDatabase' on 'IDBFactory': 1 argument required, but only 0 present.");
  var req = makeRequest(null, true);
  deleteDatabase(name, req);
  return req;
};

IDBFactory.prototype.databases = function() {
  return PromiseCtor.resolve().then(function() {
    var list = [];
    for (var name in dbMap) list.push({ name: name, version: dbMap[name].version });
    return list;
  });
};

IDBFactory.prototype.cmp = function(a, b) {
  if (arguments.length < 2) throw new g.TypeError("Failed to execute 'cmp' on 'IDBFactory': 2 arguments required.");
  validateKey(a);
  validateKey(b);
  return compareKeys(a, b);
};

function installGlobal(name, value) {
  try {
    defineProperty(g, name, { value: value, writable: true, enumerable: true, configurable: true });
  } catch (e) {
    g[name] = value;
  }
}

var factory = objectCreate(IDBFactory.prototype);
installGlobal("indexedDB", factory);
installGlobal("IDBFactory", IDBFactory);
installGlobal("IDBRequest", IDBRequest);
installGlobal("IDBOpenDBRequest", IDBOpenDBRequest);
installGlobal("IDBDatabase", IDBDatabase);
installGlobal("IDBTransaction", IDBTransaction);
installGlobal("IDBObjectStore", IDBObjectStore);
installGlobal("IDBIndex", IDBIndex);
installGlobal("IDBCursor", IDBCursor);
installGlobal("IDBCursorWithValue", IDBCursorWithValue);
installGlobal("IDBKeyRange", IDBKeyRange);
installGlobal("IDBVersionChangeEvent", IDBVersionChangeEvent);
g.__ks_idb_ready = true;
})
"##;
