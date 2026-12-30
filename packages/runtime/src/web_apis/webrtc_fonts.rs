// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `FontFace`/`document.fonts`, WebRTC, MediaStream and P0 event stub bindings.

use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;

const WEBRTC_FONTS_JS: &str = r##"(function(g, ks) {
"use strict";
if (ks.webrtcFonts) return true;
var slotGet = ks.slotGet, slotSet = ks.slotSet;
var O = g.Object, defineProperty = O.defineProperty, create = O.create;
var P = g.Promise, applyFn = g.Reflect.apply, promiseResolve = P.resolve;
var resolve = function(v) { return applyFn(promiseResolve, P, [v]); };
var defProp = function(o, k, v) { defineProperty(o, k, { value: v, writable: true, enumerable: true, configurable: true }); };
var defGet = function(o, k, fn) { defineProperty(o, k, { get: fn, enumerable: true, configurable: true }); };
var defMethod = function(o, k, fn) { defineProperty(o, k, { value: fn, writable: true, enumerable: false, configurable: true }); };
var hidden = function(o, k, v) { slotSet(o, k, v); };
var copyList = function(list) { var out = []; for (var i = 0; i < list.length; i++) out[i] = list[i]; return out; };
var ETProto = (g.EventTarget && g.EventTarget.prototype) || O.prototype, hasET = ETProto !== O.prototype;
var EventProto = (g.Event && g.Event.prototype) || O.prototype, symIter = g.Symbol && g.Symbol.iterator;
var domError = function(name, msg) {
  if (typeof g.DOMException === "function") return new g.DOMException(msg, name);
  var e = new g.Error(msg); e.name = name; return e;
};
var setGlobal = function(name, value) {
  if (g[name] !== undefined) return;
  try { defineProperty(g, name, { value: value, writable: true, enumerable: false, configurable: true }); } catch (e) { g[name] = value; }
};
var setAlias = function(name, value) {
  try { defineProperty(g, name, { value: value, writable: true, enumerable: false, configurable: true }); } catch (e) { g[name] = value; }
};
var makeETProto = function() {
  var proto = create(ETProto);
  if (typeof proto.addEventListener !== "function") {
    defMethod(proto, "addEventListener", function() {}); defMethod(proto, "removeEventListener", function() {});
    defMethod(proto, "dispatchEvent", function() { return false; });
  }
  return proto;
};
var makeClass = function(name, ctor, proto) {
  ctor.prototype = proto;
  defineProperty(proto, "constructor", { value: ctor, writable: true, configurable: true });
  if (name) { try { defineProperty(ctor, "name", { value: name, configurable: true }); } catch (e) {} }
  setGlobal(name, ctor);
  return proto;
};
var makeEvent = function(type, init) {
  var opts = init || {}, text = type === undefined ? "" : String(type);
  try { if (typeof g.Event === "function") return new g.Event(text, opts); } catch (e) {}
  return { type: text, bubbles: !!opts.bubbles, cancelable: !!opts.cancelable, composed: !!opts.composed, defaultPrevented: false };
};
var fire = function(target, type, init) {
  var ev = makeEvent(type, init);
  if (hasET && target && typeof target.dispatchEvent === "function") {
    try { target.dispatchEvent(ev); return ev; } catch (e) {}
  }
  var h = target["on" + type];
  if (typeof h === "function") { try { applyFn(h, target, [ev]); } catch (e2) {} }
  return ev;
};
var makeIter = function(list) {
  var index = 0;
  var it = { next: function() { return index >= list.length ? { value: undefined, done: true } : { value: list[index++], done: false }; } };
  if (symIter) defMethod(it, symIter, function() { return it; });
  return it;
};
var setProps = function(target, pairs) {
  for (var i = 0; i < pairs.length; i += 2) defProp(target, pairs[i], pairs[i + 1]);
};
var copyProps = function(target, source, pairs) {
  for (var i = 0; i < pairs.length; i += 2) {
    var v = source[pairs[i]];
    defProp(target, pairs[i], v === undefined ? pairs[i + 1] : v);
  }
};
var installConstants = function(ctor, proto, entries) {
  for (var i = 0; i < entries.length; i += 2) { defProp(ctor, entries[i], entries[i + 1]); defProp(proto, entries[i], entries[i + 1]); }
};
var installSetProto = function(proto) {
  defMethod(proto, "add", function(value) { var items = slotGet(this, "__ks_items"); for (var i = 0; i < items.length; i++) if (items[i] === value) return this; items[items.length] = value; return this; });
  defMethod(proto, "delete", function(value) { var items = slotGet(this, "__ks_items"); for (var i = 0; i < items.length; i++) if (items[i] === value) { for (var j = i + 1; j < items.length; j++) items[j - 1] = items[j]; items.length = items.length - 1; return true; } return false; });
  defMethod(proto, "clear", function() { slotGet(this, "__ks_items").length = 0; });
  defMethod(proto, "has", function(value) { var items = slotGet(this, "__ks_items"); for (var i = 0; i < items.length; i++) if (items[i] === value) return true; return false; });
  defMethod(proto, "forEach", function(cb, thisArg) { if (typeof cb !== "function") throw new g.TypeError("callback is not a function"); var items = copyList(slotGet(this, "__ks_items")); for (var i = 0; i < items.length; i++) applyFn(cb, thisArg, [items[i], items[i], this]); });
  var valuesFn = function() { return makeIter(copyList(slotGet(this, "__ks_items"))); };
  defMethod(proto, "values", valuesFn); defMethod(proto, "keys", valuesFn);
  defMethod(proto, "entries", function() { var items = slotGet(this, "__ks_items"), pairs = []; for (var i = 0; i < items.length; i++) pairs[i] = [items[i], items[i]]; return makeIter(pairs); });
  if (symIter) defMethod(proto, symIter, valuesFn);
  defGet(proto, "size", function() { return slotGet(this, "__ks_items").length; });
};

// FontFace and FontFaceSet (document.fonts)
var normalizeFontFamily = function(raw) {
  var text = String(raw === undefined || raw === null ? "" : raw).trim();
  if (text.length >= 2 && ((text.charAt(0) === '"' && text.charAt(text.length - 1) === '"') || (text.charAt(0) === "'" && text.charAt(text.length - 1) === "'"))) return text.slice(1, -1);
  return text;
};
var descriptor = function(desc, name, fallback) {
  var value = desc ? desc[name] : undefined;
  return value === undefined || value === null ? fallback : String(value);
};
function FontFace(family, source, descriptors) {
  var desc = descriptors && typeof descriptors === "object" ? descriptors : {};
  setProps(this, [
    "family", normalizeFontFamily(family), "status", "unloaded",
    "style", descriptor(desc, "style", "normal"), "weight", descriptor(desc, "weight", "400"),
    "stretch", descriptor(desc, "stretch", "normal"), "unicodeRange", descriptor(desc, "unicodeRange", "U+0-10FFFF"),
    "variant", descriptor(desc, "variant", "normal"), "featureSettings", descriptor(desc, "featureSettings", "normal"),
    "display", descriptor(desc, "display", "auto")
  ]);
  hidden(this, "__ks_source", source);
}
var FontFaceProto = create(O.prototype);
makeClass("FontFace", FontFace, FontFaceProto);
defMethod(FontFaceProto, "load", function() { this.status = "loaded"; slotSet(this, "__ks_source", null); return resolve(this); });
defGet(FontFaceProto, "loaded", function() { return this.load(); });

var initFontFaceSet = function(set) {
  hidden(set, "__ks_items", []);
  setProps(set, ["status", "loaded", "onloading", null, "onloadingdone", null, "onloadingerror", null]);
  return set;
};
function FontFaceSet() { return initFontFaceSet(this); }
var FontFaceSetProto = makeETProto();
makeClass("FontFaceSet", FontFaceSet, FontFaceSetProto);
installSetProto(FontFaceSetProto);
defMethod(FontFaceSetProto, "load", function() { return resolve([]); });
defMethod(FontFaceSetProto, "check", function() { return true; });
defGet(FontFaceSetProto, "ready", function() { return resolve(this); });
var pageFonts = initFontFaceSet(create(FontFaceSetProto));
try { if (g.Document && g.Document.prototype) defineProperty(g.Document.prototype, "fonts", { get: function() { return pageFonts; }, enumerable: true, configurable: true }); } catch (e) {}
try {
  var doc = g.document;
  if (doc) {
    try { hidden(doc, "__ks_fonts", pageFonts); } catch (e2) {}
    try { defineProperty(doc, "fonts", { value: pageFonts, enumerable: true, configurable: true }); } catch (e3) {}
  }
} catch (e4) {}

// Event constructors
var makeEventClass = function(name, build) {
  var ctor = function(type, init) {
    var ev = makeEvent(type, init);
    try { O.setPrototypeOf(ev, ctor.prototype); } catch (e) {}
    build(ev, init || {});
    return ev;
  };
  makeClass(name, ctor, create(EventProto));
  return ctor;
};
makeEventClass("CloseEvent", function(ev, o) {
  defProp(ev, "code", o.code === undefined ? 0 : Number(o.code) || 0);
  defProp(ev, "reason", o.reason === undefined ? "" : String(o.reason));
  defProp(ev, "wasClean", !!o.wasClean);
});
makeEventClass("ToggleEvent", function(ev, o) {
  defProp(ev, "oldState", o.oldState === undefined ? "" : String(o.oldState));
  defProp(ev, "newState", o.newState === undefined ? "" : String(o.newState));
});
makeEventClass("CommandEvent", function(ev, o) {
  defProp(ev, "source", o.source === undefined ? null : o.source);
  defProp(ev, "command", o.command === undefined ? "" : String(o.command));
});
makeEventClass("FormDataEvent", function(ev, o) {
  var fd = o.formData;
  if (!fd && typeof g.FormData === "function") { try { fd = new g.FormData(); } catch (e) {} }
  defProp(ev, "formData", fd === undefined ? null : fd);
});
makeEventClass("RTCErrorEvent", function(ev, o) { defProp(ev, "error", o.error === undefined ? null : o.error); });
makeEventClass("RTCPeerConnectionIceEvent", function(ev, o) {
  defProp(ev, "candidate", o.candidate === undefined ? null : o.candidate);
  defProp(ev, "url", o.url === undefined ? null : o.url);
});
makeEventClass("RTCDataChannelEvent", function(ev, o) { defProp(ev, "channel", o.channel === undefined ? null : o.channel); });
makeEventClass("RTCTrackEvent", function(ev, o) {
  defProp(ev, "receiver", o.receiver === undefined ? null : o.receiver);
  defProp(ev, "track", o.track === undefined ? null : o.track);
  defProp(ev, "streams", o.streams === undefined || o.streams === null ? [] : o.streams);
  defProp(ev, "transceiver", o.transceiver === undefined ? null : o.transceiver);
});

// WebRTC
function RTCSessionDescription(init) {
  var o = init || {};
  defProp(this, "type", o.type || "offer"); defProp(this, "sdp", o.sdp || "");
}
var RTCSessionDescriptionProto = makeClass("RTCSessionDescription", RTCSessionDescription, create(O.prototype));
defMethod(RTCSessionDescriptionProto, "toJSON", function() { return { type: this.type, sdp: this.sdp }; });

function RTCIceCandidate(init) {
  copyProps(this, init || {}, [
    "candidate", "", "sdpMid", null, "sdpMLineIndex", null, "foundation", "", "component", null,
    "priority", 0, "address", null, "protocol", null, "port", 0, "type", null, "tcpType", null,
    "relatedAddress", null, "relatedPort", 0, "usernameFragment", null
  ]);
}
var RTCIceCandidateProto = makeClass("RTCIceCandidate", RTCIceCandidate, create(O.prototype));
defMethod(RTCIceCandidateProto, "toJSON", function() {
  return { candidate: this.candidate, sdpMid: this.sdpMid, sdpMLineIndex: this.sdpMLineIndex, usernameFragment: this.usernameFragment };
});

function RTCDataChannel(label) {
  setProps(this, [
    "label", label === undefined ? "" : String(label), "readyState", "connecting", "bufferedAmount", 0,
    "binaryType", "blob", "protocol", "", "id", null, "maxPacketLifeTime", null, "maxRetransmits", null,
    "negotiated", false, "ordered", true, "onopen", null, "onclose", null, "onerror", null,
    "onmessage", null, "onbufferedamountlow", null
  ]);
  var self = this;
  if (typeof g.setTimeout === "function") {
    try {
      g.setTimeout(function() {
        if (self.readyState !== "connecting") return;
        self.readyState = "open"; fire(self, "open");
      }, 0);
    } catch (e) {}
  }
}
var RTCDataChannelProto = makeClass("RTCDataChannel", RTCDataChannel, makeETProto());
defMethod(RTCDataChannelProto, "send", function() {
  if (this.readyState !== "open") throw domError("InvalidStateError", "RTCDataChannel.send: channel is not open");
});
defMethod(RTCDataChannelProto, "close", function() { this.readyState = "closed"; fire(this, "close"); });

function RTCError(init, message) {
  var o = init || {};
  var err = new g.Error(message === undefined ? "RTCError" : String(message));
  try { O.setPrototypeOf(err, RTCError.prototype); } catch (e) {}
  err.name = "RTCError";
  copyProps(err, o, ["errorDetail", "", "sdpLineNumber", null, "httpRequestStatusCode", null, "sctpCauseCode", null, "receivedAlert", null, "sentAlert", null]);
  return err;
}
makeClass("RTCError", RTCError, create((g.Error && g.Error.prototype) || O.prototype));

function RTCPeerConnection(configuration) {
  this._config = configuration || {};
  setProps(this, [
    "_localDescription", null, "_remoteDescription", null, "signalingState", "stable",
    "iceConnectionState", "new", "connectionState", "new", "iceGatheringState", "new",
    "localDescription", null, "remoteDescription", null, "currentLocalDescription", null,
    "currentRemoteDescription", null, "pendingLocalDescription", null, "pendingRemoteDescription", null,
    "canTrickleIceCandidates", null, "sctp", null, "onconnectionstatechange", null, "ondatachannel", null,
    "onicecandidate", null, "onicecandidateerror", null, "oniceconnectionstatechange", null,
    "onicegatheringstatechange", null, "onnegotiationneeded", null, "onsignalingstatechange", null, "ontrack", null
  ]);
}
var RTCProto = makeClass("RTCPeerConnection", RTCPeerConnection, makeETProto());
defMethod(RTCProto, "createOffer", function() { return resolve({ type: "offer", sdp: "" }); });
defMethod(RTCProto, "createAnswer", function() { return resolve({ type: "answer", sdp: "" }); });
defMethod(RTCProto, "setLocalDescription", function(desc) {
  var value = desc || { type: "answer", sdp: "" };
  this._localDescription = value; this.localDescription = value; this.currentLocalDescription = value;
  this.signalingState = "stable"; fire(this, "signalingstatechange"); return resolve(undefined);
});
defMethod(RTCProto, "setRemoteDescription", function(desc) {
  this._remoteDescription = desc || { type: "answer", sdp: "" };
  this.remoteDescription = this._remoteDescription; this.currentRemoteDescription = this._remoteDescription;
  this.signalingState = desc && desc.type === "offer" ? "have-remote-offer" : "stable";
  fire(this, "signalingstatechange"); return resolve(undefined);
});
defMethod(RTCProto, "addIceCandidate", function() { return resolve(undefined); });
defMethod(RTCProto, "createDataChannel", function(label) { return new RTCDataChannel(label); });
defMethod(RTCProto, "addTrack", function(track) {
  return {
    track: track || null,
    replaceTrack: function() { return resolve(undefined); },
    getStats: function() { var m = null; try { if (typeof g.Map === "function") m = new g.Map(); } catch (e) {} return resolve(m || {}); },
    getParameters: function() { return { encodings: [] }; },
    setParameters: function() { return resolve(undefined); }
  };
});
defMethod(RTCProto, "removeTrack", function() {});
defMethod(RTCProto, "getSenders", function() { return []; });
defMethod(RTCProto, "getReceivers", function() { return []; });
defMethod(RTCProto, "getTransceivers", function() { return []; });
defMethod(RTCProto, "getStats", function() {
  var m = null; try { if (typeof g.Map === "function") m = new g.Map(); } catch (e) {}
  return resolve(m || {});
});
defMethod(RTCProto, "close", function() {
  this.connectionState = "closed"; this.iceConnectionState = "closed"; this.signalingState = "closed";
  fire(this, "connectionstatechange"); fire(this, "iceconnectionstatechange"); fire(this, "signalingstatechange");
});
setAlias("webkitRTCPeerConnection", RTCPeerConnection);
setAlias("mozRTCPeerConnection", RTCPeerConnection);

// MediaStream and MediaStreamTrack
var trackSeq = 0, streamSeq = 0;
function MediaStreamTrack(kind) {
  setProps(this, [
    "kind", kind || "video", "id", "mst-" + (++trackSeq), "label", "", "enabled", true,
    "muted", true, "readyState", "ended", "contentHint", "", "onended", null, "onmute", null, "onunmute", null
  ]);
}
var TrackProto = makeClass("MediaStreamTrack", MediaStreamTrack, makeETProto());
defMethod(TrackProto, "stop", function() { this.readyState = "ended"; fire(this, "ended"); });
defMethod(TrackProto, "clone", function() { return new MediaStreamTrack(this.kind); });
defMethod(TrackProto, "getSettings", function() { return {}; });
defMethod(TrackProto, "getCapabilities", function() { return {}; });
defMethod(TrackProto, "getConstraints", function() { return {}; });
defMethod(TrackProto, "applyConstraints", function() { return resolve(undefined); });
var filterKind = function(tracks, kind) {
  var out = [];
  for (var i = 0; i < tracks.length; i++) if (tracks[i] && tracks[i].kind === kind) out[out.length] = tracks[i];
  return out;
};
function MediaStream(initOrTracks) {
  setProps(this, ["id", "ms-" + (++streamSeq), "active", true, "onaddtrack", null, "onremovetrack", null]);
  var tracks = [];
  if (Array.isArray(initOrTracks)) {
    for (var i = 0; i < initOrTracks.length; i++) if (initOrTracks[i]) tracks[tracks.length] = initOrTracks[i];
  } else if (initOrTracks && typeof initOrTracks.getTracks === "function") {
    var list = initOrTracks.getTracks();
    for (var j = 0; j < list.length; j++) {
      var t = list[j];
      if (!t) continue;
      try { tracks[tracks.length] = typeof t.clone === "function" ? t.clone() : t; } catch (e) { tracks[tracks.length] = t; }
    }
  }
  hidden(this, "__ks_tracks", tracks);
}
var StreamProto = makeClass("MediaStream", MediaStream, makeETProto());
defMethod(StreamProto, "getTracks", function() { return copyList(slotGet(this, "__ks_tracks")); });
defMethod(StreamProto, "getAudioTracks", function() { return filterKind(slotGet(this, "__ks_tracks"), "audio"); });
defMethod(StreamProto, "getVideoTracks", function() { return filterKind(slotGet(this, "__ks_tracks"), "video"); });
defMethod(StreamProto, "getTrackById", function(id) {
  var tracks = slotGet(this, "__ks_tracks"), want = String(id);
  for (var i = 0; i < tracks.length; i++) if (tracks[i] && tracks[i].id === want) return tracks[i];
  return null;
});
defMethod(StreamProto, "addTrack", function(track) {
  if (!track) return;
  var tracks = slotGet(this, "__ks_tracks");
  for (var i = 0; i < tracks.length; i++) if (tracks[i] === track) return;
  tracks[tracks.length] = track;
});
defMethod(StreamProto, "removeTrack", function(track) {
  var tracks = slotGet(this, "__ks_tracks"), out = [];
  for (var i = 0; i < tracks.length; i++) if (tracks[i] !== track) out[out.length] = tracks[i];
  slotSet(this, "__ks_tracks", out);
});
defMethod(StreamProto, "clone", function() {
  var tracks = slotGet(this, "__ks_tracks"), out = [];
  for (var i = 0; i < tracks.length; i++) {
    var t = tracks[i];
    try { out[out.length] = t && typeof t.clone === "function" ? t.clone() : t; } catch (e) { out[out.length] = t; }
  }
  return new MediaStream(out);
});
setAlias("webkitMediaStream", MediaStream);

// BarProp, SharedWorker, MediaError, TimeRanges
function BarProp() { defProp(this, "visible", true); }
makeClass("BarProp", BarProp, create(O.prototype));
function SharedWorker() {
  var port = null;
  try { if (typeof g.MessageChannel === "function") port = new g.MessageChannel().port1; } catch (e) {}
  if (!port) port = { onmessage: null, postMessage: function() {}, start: function() {}, close: function() {}, addEventListener: function() {}, removeEventListener: function() {} };
  setProps(this, ["port", port, "onerror", null]);
}
makeClass("SharedWorker", SharedWorker, makeETProto());
function MediaError() { setProps(this, ["code", 0, "message", ""]); }
var MediaErrorProto = makeClass("MediaError", MediaError, create(O.prototype));
installConstants(MediaError, MediaErrorProto, [
  "MEDIA_ERR_ABORTED", 1, "MEDIA_ERR_NETWORK", 2, "MEDIA_ERR_DECODE", 3, "MEDIA_ERR_SRC_NOT_SUPPORTED", 4
]);
function TimeRanges() { defProp(this, "length", 0); }
var TimeRangesProto = makeClass("TimeRanges", TimeRanges, create(O.prototype));
defMethod(TimeRangesProto, "start", function() { return 0; });
defMethod(TimeRangesProto, "end", function() { return 0; });

// Highlight, HighlightRegistry and CSS.highlights
function Highlight() {
  var items = [];
  for (var i = 0; i < arguments.length; i++) items[items.length] = arguments[i];
  hidden(this, "__ks_items", items);
  setProps(this, ["priority", 0, "type", "highlight"]);
}
var HighlightProto = makeClass("Highlight", Highlight, create(O.prototype));
installSetProto(HighlightProto);
function HighlightRegistry() { hidden(this, "__ks_items", []); }
var RegistryProto = makeClass("HighlightRegistry", HighlightRegistry, create(O.prototype));
defMethod(RegistryProto, "set", function(name, value) {
  var key = String(name), items = slotGet(this, "__ks_items");
  for (var i = 0; i < items.length; i++) if (items[i][0] === key) { items[i][1] = value; return this; }
  items[items.length] = [key, value]; return this;
});
defMethod(RegistryProto, "get", function(name) {
  var key = String(name), items = slotGet(this, "__ks_items");
  for (var i = 0; i < items.length; i++) if (items[i][0] === key) return items[i][1];
  return undefined;
});
defMethod(RegistryProto, "delete", function(name) {
  var key = String(name), items = slotGet(this, "__ks_items");
  for (var i = 0; i < items.length; i++) if (items[i][0] === key) { for (var j = i + 1; j < items.length; j++) items[j - 1] = items[j]; items.length = items.length - 1; return true; }
  return false;
});
defMethod(RegistryProto, "clear", function() { slotGet(this, "__ks_items").length = 0; });
defMethod(RegistryProto, "has", function(name) {
  var key = String(name), items = slotGet(this, "__ks_items");
  for (var i = 0; i < items.length; i++) if (items[i][0] === key) return true;
  return false;
});
defMethod(RegistryProto, "forEach", function(cb, thisArg) {
  if (typeof cb !== "function") throw new g.TypeError("callback is not a function");
  var items = copyList(slotGet(this, "__ks_items"));
  for (var i = 0; i < items.length; i++) applyFn(cb, thisArg, [items[i][1], items[i][0], this]);
});
defMethod(RegistryProto, "keys", function() {
  var items = slotGet(this, "__ks_items"), out = [];
  for (var i = 0; i < items.length; i++) out[out.length] = items[i][0];
  return makeIter(out);
});
defMethod(RegistryProto, "values", function() {
  var items = slotGet(this, "__ks_items"), out = [];
  for (var i = 0; i < items.length; i++) out[out.length] = items[i][1];
  return makeIter(out);
});
var registryEntries = function() {
  var items = slotGet(this, "__ks_items"), out = [];
  for (var i = 0; i < items.length; i++) out[out.length] = [items[i][0], items[i][1]];
  return makeIter(out);
};
defMethod(RegistryProto, "entries", registryEntries);
if (symIter) defMethod(RegistryProto, symIter, registryEntries);
defGet(RegistryProto, "size", function() { return slotGet(this, "__ks_items").length; });

try {
  var css = g.CSS;
  if (css) {
    defProp(css, "highlights", new HighlightRegistry());
    if (typeof css.registerProperty !== "function") defMethod(css, "registerProperty", function() { return undefined; });
  }
} catch (e) {}
ks.webrtcFonts = true;
return true;
})"##;

/// Installs `FontFace`, `document.fonts`, WebRTC, MediaStream and P0 event constructors.
pub(super) fn install_webrtc_fonts(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, global: Value) {
    let Ok(setup) = vm.eval_source(WEBRTC_FONTS_JS, host) else {
        return;
    };
    let hooks = crate::state::hooks_object(vm);
    let _ = vm.call_value(setup, global, &[global, hooks], host);
}
