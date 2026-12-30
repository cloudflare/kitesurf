// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Text track classes, media track lists, HTMLTrackElement hooks and related reflection.

use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;

const TEXT_TRACKS_JS: &str = r##"(function(g, ks) {
"use strict";
if (ks.textTracks) return true;
var slotGet = ks.slotGet, slotSet = ks.slotSet, slotHas = ks.slotHas, slotDelete = ks.slotDelete;
var applyFn = g.Reflect.apply;
var O = g.Object, defineProperty = O.defineProperty, create = O.create;
var defProp = function(o, k, v) {
  defineProperty(o, k, { value: v, writable: true, enumerable: true, configurable: true });
};
var defMethod = function(o, k, fn) {
  defineProperty(o, k, { value: fn, writable: true, enumerable: false, configurable: true });
};
var defGet = function(o, k, fn) {
  defineProperty(o, k, { get: fn, enumerable: true, configurable: true });
};
var defGetSet = function(o, k, getFn, setFn) {
  defineProperty(o, k, { get: getFn, set: setFn, enumerable: true, configurable: true });
};
var hidden = function(o, k, v) { slotSet(o, k, v); };
var copyList = function(list) { var out = []; for (var i = 0; i < list.length; i++) out[i] = list[i]; return out; };
var setGlobal = function(name, value) {
  if (g[name] !== undefined) return;
  try {
    defineProperty(g, name, { value: value, writable: true, enumerable: false, configurable: true });
  } catch (e) {
    g[name] = value;
  }
};
var makeWeak = function(name) {
  return {
    get: function(o) { return slotGet(o, name); },
    set: function(o, v) { slotSet(o, name, v); },
    has: function(o) { return slotHas(o, name); },
    "delete": function(o) { return slotDelete(o, name); }
  };
};
var domError = function(name, msg) {
  if (typeof g.DOMException === "function") return new g.DOMException(msg, name);
  var err = new g.Error(msg);
  err.name = name;
  return err;
};
var ETProto = (g.EventTarget && g.EventTarget.prototype) || O.prototype;
var ETAdd = ETProto.addEventListener;
var ETRemove = ETProto.removeEventListener;
var ETDispatch = ETProto.dispatchEvent;
var EventProto = (g.Event && g.Event.prototype) || O.prototype;
var symIter = g.Symbol && g.Symbol.iterator;
var symToStringTag = g.Symbol && g.Symbol.toStringTag;
var asciiLower = function(s) {
  var out = "";
  for (var i = 0; i < s.length; i++) {
    var c = s.charCodeAt(i);
    if (c >= 65 && c <= 90) out += String.fromCharCode(c + 32);
    else out += s.charAt(i);
  }
  return out;
};
var isTrackKind = function(value) {
  return value === "subtitles" || value === "captions" || value === "descriptions"
    || value === "chapters" || value === "metadata";
};
var isArrayIndex = function(prop) {
  if (!prop) return false;
  if (prop === "0") return true;
  var first = prop.charCodeAt(0);
  if (first < 49 || first > 57) return false;
  for (var i = 1; i < prop.length; i++) {
    var c = prop.charCodeAt(i);
    if (c < 48 || c > 57) return false;
  }
  return true;
};
var trimStr = function(s) {
  var a = 0, b = s.length;
  while (a < b) {
    var c = s.charCodeAt(a);
    if (c === 32 || c === 9 || c === 10 || c === 11 || c === 12 || c === 13) a++;
    else break;
  }
  while (b > a) {
    var d = s.charCodeAt(b - 1);
    if (d === 32 || d === 9 || d === 10 || d === 11 || d === 12 || d === 13) b--;
    else break;
  }
  return s.slice(a, b);
};
var toFiniteDouble = function(value, label) {
  var n = Number(value);
  if (n !== n || n === Infinity || n === -Infinity) {
    throw new g.TypeError(label + " must be a finite number.");
  }
  return n;
};
var toUnrestrictedDouble = function(value, label) {
  var n = Number(value);
  if (n !== n || n === -Infinity) {
    throw new g.TypeError(label + " must not be NaN or negative Infinity.");
  }
  return n;
};
var makeIndexedProxy = function(target, items) {
  return new g.Proxy(target, {
    get: function(t, prop) {
      if (typeof prop === "string" && isArrayIndex(prop)) {
        var list = items(t);
        var index = Number(prop);
        return index < list.length ? list[index] : undefined;
      }
      return t[prop];
    },
    set: function(t, prop, value) {
      if (typeof prop === "string" && isArrayIndex(prop)) return false;
      t[prop] = value;
      return true;
    }
  });
};
var makeIllegalCtor = function(name, proto) {
  var ctor = function() {
    throw new g.TypeError("Illegal constructor");
  };
  ctor.prototype = proto;
  defineProperty(proto, "constructor", { value: ctor, writable: true, configurable: true });
  try {
    defineProperty(ctor, "name", { value: name, configurable: true });
  } catch (e) {}
  setGlobal(name, ctor);
  return ctor;
};
var defineEventHandler = function(proto, name, eventType) {
  var handlers = makeWeak("__ks_tt_handler_" + eventType);
  defineProperty(proto, name, {
    enumerable: true,
    configurable: true,
    get: function() {
      var h = handlers.get(this);
      return h === undefined ? null : h;
    },
    set: function(value) {
      var previous = handlers.get(this);
      var next = typeof value === "function" ? value : null;
      if (previous) this.removeEventListener(eventType, previous, false);
      if (next) {
        handlers.set(this, next);
        this.addEventListener(eventType, next, false);
      } else {
        handlers["delete"](this);
      }
    }
  });
};

var TextTrackCueProto = create(ETProto);
var TextTrackCueCtor = makeIllegalCtor("TextTrackCue", TextTrackCueProto);
var VTTCueProto = create(TextTrackCueProto);

var initCueFields = function(cue, start, end) {
  hidden(cue, "__ks_isCue", true);
  hidden(cue, "__ks_track", null);
  hidden(cue, "__ks_id", "");
  hidden(cue, "__ks_startTime", start);
  hidden(cue, "__ks_endTime", end);
  hidden(cue, "__ks_pauseOnExit", false);
};
function VTTCue(startTime, endTime, text) {
  if (!(this instanceof VTTCue)) {
    throw new g.TypeError("Failed to construct 'VTTCue': Please use the 'new' operator.");
  }
  if (arguments.length < 3) {
    throw new g.TypeError("Failed to construct 'VTTCue': 3 arguments required.");
  }
  initCueFields(
    this,
    toFiniteDouble(startTime, "startTime"),
    toUnrestrictedDouble(endTime, "endTime")
  );
  hidden(this, "__ks_text", String(text));
  hidden(this, "__ks_vertical", "");
  hidden(this, "__ks_snapToLines", true);
  hidden(this, "__ks_line", "auto");
  hidden(this, "__ks_lineAlign", "start");
  hidden(this, "__ks_position", "auto");
  hidden(this, "__ks_positionAlign", "auto");
  hidden(this, "__ks_size", 100);
  hidden(this, "__ks_align", "center");
}
VTTCue.prototype = VTTCueProto;
defineProperty(VTTCueProto, "constructor", { value: VTTCue, writable: true, configurable: true });
try {
  defineProperty(VTTCue, "name", { value: "VTTCue", configurable: true });
} catch (e) {}
setGlobal("VTTCue", VTTCue);
if (symToStringTag) {
  defineProperty(VTTCueProto, symToStringTag, {
    value: "VTTCue", writable: false, enumerable: false, configurable: true
  });
}

defGet(TextTrackCueProto, "track", function() {
  var t = slotGet(this, "__ks_track");
  return t === undefined ? null : t;
});
defGetSet(TextTrackCueProto, "id",
  function() { var v = slotGet(this, "__ks_id"); return v === undefined ? "" : v; },
  function(value) { slotSet(this, "__ks_id", String(value)); }
);
defGetSet(TextTrackCueProto, "startTime",
  function() { return slotGet(this, "__ks_startTime"); },
  function(value) {
    var n = toFiniteDouble(value, "startTime");
    slotSet(this, "__ks_startTime", n);
    var track = slotGet(this, "__ks_track");
    if (track) slotSet(track, "__ks_sorted", null);
  }
);
defGetSet(TextTrackCueProto, "endTime",
  function() { return slotGet(this, "__ks_endTime"); },
  function(value) {
    var n = toUnrestrictedDouble(value, "endTime");
    slotSet(this, "__ks_endTime", n);
    var track = slotGet(this, "__ks_track");
    if (track) slotSet(track, "__ks_sorted", null);
  }
);
defGetSet(TextTrackCueProto, "pauseOnExit",
  function() { return !!slotGet(this, "__ks_pauseOnExit"); },
  function(value) { slotSet(this, "__ks_pauseOnExit", !!value); }
);

var enumSetter = function(field, allowed, label) {
  return function(value) {
    var next = String(value);
    var ok = false;
    for (var i = 0; i < allowed.length; i++) {
      if (allowed[i] === next) { ok = true; break; }
    }
    if (!ok) throw new g.TypeError(label + " is not a valid value.");
    slotSet(this, field, next);
  };
};
defGetSet(VTTCueProto, "text",
  function() { var v = slotGet(this, "__ks_text"); return v === undefined ? "" : v; },
  function(value) { slotSet(this, "__ks_text", String(value)); }
);
defGetSet(VTTCueProto, "vertical",
  function() { return slotGet(this, "__ks_vertical"); },
  enumSetter("__ks_vertical", ["", "rl", "lr"], "vertical")
);
defGetSet(VTTCueProto, "snapToLines",
  function() { return !!slotGet(this, "__ks_snapToLines"); },
  function(value) { slotSet(this, "__ks_snapToLines", !!value); }
);
defGetSet(VTTCueProto, "line",
  function() { return slotGet(this, "__ks_line"); },
  function(value) {
    if (value === "auto") { slotSet(this, "__ks_line", "auto"); return; }
    slotSet(this, "__ks_line", toFiniteDouble(value, "line"));
  }
);
defGetSet(VTTCueProto, "lineAlign",
  function() { return slotGet(this, "__ks_lineAlign"); },
  enumSetter("__ks_lineAlign", ["start", "center", "end"], "lineAlign")
);
defGetSet(VTTCueProto, "position",
  function() { return slotGet(this, "__ks_position"); },
  function(value) {
    if (value === "auto") { slotSet(this, "__ks_position", "auto"); return; }
    var n = toFiniteDouble(value, "position");
    if (n < 0 || n > 100) {
      throw domError("IndexSizeError", "position must be between 0 and 100.");
    }
    slotSet(this, "__ks_position", n);
  }
);
defGetSet(VTTCueProto, "positionAlign",
  function() { return slotGet(this, "__ks_positionAlign"); },
  enumSetter("__ks_positionAlign", ["line-left", "center", "line-right", "auto"], "positionAlign")
);
defGetSet(VTTCueProto, "size",
  function() { return slotGet(this, "__ks_size"); },
  function(value) {
    var n = toFiniteDouble(value, "size");
    if (n < 0 || n > 100) {
      throw domError("IndexSizeError", "size must be between 0 and 100.");
    }
    slotSet(this, "__ks_size", n);
  }
);
defGetSet(VTTCueProto, "align",
  function() { return slotGet(this, "__ks_align"); },
  enumSetter("__ks_align", ["start", "center", "end", "left", "right"], "align")
);
defGetSet(VTTCueProto, "region",
  function() { return null; },
  function(_value) {}
);
defMethod(VTTCueProto, "getCueAsHTML", function() {
  try {
    var doc = g.document;
    if (doc && typeof doc.createDocumentFragment === "function"
        && typeof doc.createTextNode === "function") {
      var frag = doc.createDocumentFragment();
      frag.appendChild(doc.createTextNode(this.text));
      return frag;
    }
  } catch (e) {}
  return null;
});

var TextTrackCueListProto = create(O.prototype);
makeIllegalCtor("TextTrackCueList", TextTrackCueListProto);
defGet(TextTrackCueListProto, "length", function() {
  return slotGet(this, "__ks_getCues")().length;
});
defMethod(TextTrackCueListProto, "getCueById", function(id) {
  if (id === null || id === undefined) return null;
  var key = String(id);
  if (key === "") return null;
  var cues = slotGet(this, "__ks_getCues")();
  for (var i = 0; i < cues.length; i++) {
    if (cues[i].id === key) return cues[i];
  }
  return null;
});
if (symIter) {
  defMethod(TextTrackCueListProto, symIter, function() {
    var cues = copyList(slotGet(this, "__ks_getCues")());
    return cues[symIter]();
  });
}
var makeCueList = function(getCuesFn) {
  var target = create(TextTrackCueListProto);
  hidden(target, "__ks_getCues", getCuesFn);
  var proxy = makeIndexedProxy(target, function(t) { return slotGet(t, "__ks_getCues")(); });
  hidden(target, "__ks_self", proxy);
  return proxy;
};

var TextTrackProto = create(ETProto);
var TextTrackCtor = makeIllegalCtor("TextTrack", TextTrackProto);
defGet(TextTrackProto, "kind", function() { return trackKindOf(this); });
defGet(TextTrackProto, "label", function() { return trackLabelOf(this); });
defGet(TextTrackProto, "language", function() { return trackLanguageOf(this); });
defGet(TextTrackProto, "id", function() { return trackIdOf(this); });
defGet(TextTrackProto, "inBandMetadataTrackDispatchType", function() { return ""; });
defGetSet(TextTrackProto, "mode",
  function() { return slotGet(this, "__ks_mode"); },
  function(value) {
    var next = String(value);
    if (next !== "disabled" && next !== "hidden" && next !== "showing") return;
    var wasDisabled = slotGet(this, "__ks_mode") === "disabled";
    slotSet(this, "__ks_mode", next);
    slotSet(this, "__ks_modeExplicit", true);
    if (wasDisabled && next !== "disabled") startTrackLoadForTrack(this);
  }
);
defGet(TextTrackProto, "cues", function() {
  if (slotGet(this, "__ks_mode") === "disabled") return null;
  var list = slotGet(this, "__ks_cuesList");
  if (!list) {
    var track = this;
    list = makeCueList(function() { return sortedCues(track); });
    slotSet(this, "__ks_cuesList", list);
  }
  return list;
});
defGet(TextTrackProto, "activeCues", function() {
  if (slotGet(this, "__ks_mode") === "disabled") return null;
  var list = slotGet(this, "__ks_activeCuesList");
  if (!list) {
    var track = this;
    list = makeCueList(function() { return activeCuesFor(track); });
    slotSet(this, "__ks_activeCuesList", list);
  }
  return list;
});
defMethod(TextTrackProto, "addCue", function(cue) {
  if (!(cue instanceof TextTrackCueCtor) || slotGet(cue, "__ks_isCue") !== true) {
    throw new g.TypeError("Failed to execute 'addCue' on 'TextTrack': parameter 1 is not of type 'TextTrackCue'.");
  }
  var current = slotGet(cue, "__ks_track");
  if (current === this) return;
  if (current) removeCueFromTrack(current, cue);
  var cues = slotGet(this, "__ks_cues");
  cues[cues.length] = cue;
  slotSet(this, "__ks_sorted", null);
  slotSet(cue, "__ks_track", this);
});
defMethod(TextTrackProto, "removeCue", function(cue) {
  if (!(cue instanceof TextTrackCueCtor) || slotGet(cue, "__ks_isCue") !== true) {
    throw new g.TypeError("Failed to execute 'removeCue' on 'TextTrack': parameter 1 is not of type 'TextTrackCue'.");
  }
  var cues = slotGet(this, "__ks_cues");
  var index = -1;
  for (var i = 0; i < cues.length; i++) {
    if (cues[i] === cue) { index = i; break; }
  }
  if (index < 0) {
    throw domError("NotFoundError", "The cue is not in this text track.");
  }
  for (var j = index + 1; j < cues.length; j++) cues[j - 1] = cues[j];
  cues.length = cues.length - 1;
  slotSet(this, "__ks_sorted", null);
  slotSet(cue, "__ks_track", null);
});

var TextTrackListProto = create(ETProto);
makeIllegalCtor("TextTrackList", TextTrackListProto);
var listSelf = function(that) {
  var self = slotGet(that, "__ks_self");
  return self ? self : that;
};
defMethod(TextTrackListProto, "addEventListener", function(type, callback, options) {
  if (typeof ETAdd === "function") {
    return applyFn(ETAdd, listSelf(this), [type, callback, options]);
  }
});
defMethod(TextTrackListProto, "removeEventListener", function(type, callback, options) {
  if (typeof ETRemove === "function") {
    return applyFn(ETRemove, listSelf(this), [type, callback, options]);
  }
});
defMethod(TextTrackListProto, "dispatchEvent", function(event) {
  if (typeof ETDispatch === "function") {
    return applyFn(ETDispatch, listSelf(this), [event]);
  }
  return true;
});
defGet(TextTrackListProto, "length", function() {
  return trackListItems(this).length;
});
defMethod(TextTrackListProto, "getTrackById", function(id) {
  if (id === null || id === undefined) return null;
  var key = String(id);
  var tracks = trackListItems(this);
  for (var i = 0; i < tracks.length; i++) {
    if (tracks[i].id === key) return tracks[i];
  }
  return null;
});
if (symIter) {
  defMethod(TextTrackListProto, symIter, function() {
    var tracks = copyList(trackListItems(this));
    return tracks[symIter]();
  });
}

var TrackEventProto = create(EventProto);
function TrackEvent(type, init) {
  if (!(this instanceof TrackEvent)) {
    throw new g.TypeError("Failed to construct 'TrackEvent': Please use the 'new' operator.");
  }
  var opts = (init && typeof init === "object") ? init : {};
  var typeText = type === undefined ? "" : String(type);
  var ev;
  if (typeof g.Event === "function") {
    try {
      ev = new g.Event(typeText, opts);
    } catch (e) {
      ev = null;
    }
  }
  if (!ev) {
    ev = create(EventProto);
    defProp(ev, "type", typeText);
    defProp(ev, "bubbles", !!opts.bubbles);
    defProp(ev, "cancelable", !!opts.cancelable);
    defProp(ev, "composed", !!opts.composed);
    defProp(ev, "defaultPrevented", false);
  }
  if (O.setPrototypeOf) {
    try { O.setPrototypeOf(ev, TrackEventProto); } catch (e2) {}
  }
  var candidate = opts.track;
  hidden(ev, "__ks_track", candidate instanceof TextTrackCtor ? candidate : null);
  return ev;
}
TrackEvent.prototype = TrackEventProto;
defineProperty(TrackEventProto, "constructor", { value: TrackEvent, writable: true, configurable: true });
try {
  defineProperty(TrackEvent, "name", { value: "TrackEvent", configurable: true });
} catch (e) {}
setGlobal("TrackEvent", TrackEvent);
defGet(TrackEventProto, "track", function() {
  var t = slotGet(this, "__ks_track");
  return t === undefined ? null : t;
});

defineEventHandler(TextTrackCueProto, "onenter", "enter");
defineEventHandler(TextTrackCueProto, "onexit", "exit");
defineEventHandler(TextTrackProto, "oncuechange", "cuechange");
defineEventHandler(TextTrackListProto, "onchange", "change");
defineEventHandler(TextTrackListProto, "onaddtrack", "addtrack");
defineEventHandler(TextTrackListProto, "onremovetrack", "removetrack");

var textTrackCache = makeWeak("__ks_tt_cache");
var textTrackLists = makeWeak("__ks_tt_lists");
var playedMedia = makeWeak("__ks_tt_played");
var defaultSelected = makeWeak("__ks_tt_default");
var trackStates = makeWeak("__ks_tt_state");

var trackState = function(el) {
  var state = trackStates.get(el);
  if (!state) {
    state = { readyState: 0, generation: 0, source: null, inFlight: false, scheduled: false };
    trackStates.set(el, state);
  }
  return state;
};
var mediaAncestor = function(el) {
  var current = el.parentElement || el.parentNode;
  while (current) {
    var name = current.localName;
    if (name === "video" || name === "audio") return current;
    current = current.parentElement || current.parentNode;
  }
  return null;
};
var hasMediaParent = function(el) {
  var parent = el.parentElement || el.parentNode;
  if (!parent) return false;
  var name = parent.localName;
  return name === "video" || name === "audio";
};
var trackKindOf = function(track) {
  var el = slotGet(track, "__ks_el");
  if (el) {
    var raw = el.getAttribute("kind");
    if (raw === null) return "subtitles";
    var lower = asciiLower(String(raw));
    return isTrackKind(lower) ? lower : "metadata";
  }
  return slotGet(track, "__ks_kind");
};
var trackLabelOf = function(track) {
  var el = slotGet(track, "__ks_el");
  if (el) {
    var raw = el.getAttribute("label");
    return raw === null ? "" : raw;
  }
  return slotGet(track, "__ks_label");
};
var trackLanguageOf = function(track) {
  var el = slotGet(track, "__ks_el");
  if (el) {
    var raw = el.getAttribute("srclang");
    return raw === null ? "" : raw;
  }
  return slotGet(track, "__ks_language");
};
var trackIdOf = function(track) {
  var el = slotGet(track, "__ks_el");
  if (el) {
    var raw = el.getAttribute("id");
    return raw === null ? "" : raw;
  }
  return slotGet(track, "__ks_id");
};
var trackMedia = function(track) {
  var media = slotGet(track, "__ks_media");
  if (media) return media;
  var el = slotGet(track, "__ks_el");
  return el ? mediaAncestor(el) : null;
};
var createTrack = function(kind, label, language, id, mode, media, el) {
  var track = create(TextTrackProto);
  hidden(track, "__ks_kind", kind);
  hidden(track, "__ks_label", label);
  hidden(track, "__ks_language", language);
  hidden(track, "__ks_id", id);
  hidden(track, "__ks_el", el);
  hidden(track, "__ks_media", media);
  hidden(track, "__ks_mode", mode);
  hidden(track, "__ks_modeExplicit", false);
  hidden(track, "__ks_cues", []);
  hidden(track, "__ks_sorted", null);
  hidden(track, "__ks_cuesList", null);
  hidden(track, "__ks_activeCuesList", null);
  return track;
};
var makeTextTrack = function(el) {
  var cached = textTrackCache.get(el);
  if (cached) return cached;
  var track = createTrack("subtitles", "", "", "", "disabled", null, el);
  textTrackCache.set(el, track);
  return track;
};
var cueLess = function(a, b) {
  var left = a.cue, right = b.cue;
  var ls = slotGet(left, "__ks_startTime"), rs = slotGet(right, "__ks_startTime");
  if (ls !== rs) return ls < rs;
  var le = slotGet(left, "__ks_endTime"), re = slotGet(right, "__ks_endTime");
  if (le !== re) return le > re;
  return a.index < b.index;
};
var sortedCues = function(track) {
  var cached = slotGet(track, "__ks_sorted");
  if (cached) return cached;
  var cues = slotGet(track, "__ks_cues") || [];
  var entries = [];
  for (var i = 0; i < cues.length; i++) entries[entries.length] = { cue: cues[i], index: i };
  for (var x = 1; x < entries.length; x++) {
    var cur = entries[x];
    var y = x - 1;
    while (y >= 0 && cueLess(cur, entries[y])) {
      entries[y + 1] = entries[y];
      y--;
    }
    entries[y + 1] = cur;
  }
  var out = [];
  for (var k = 0; k < entries.length; k++) out[out.length] = entries[k].cue;
  slotSet(track, "__ks_sorted", out);
  return out;
};
var activeCuesFor = function(track) {
  var media = trackMedia(track);
  if (!media || !playedMedia.get(media)) return [];
  var time = Number(media.currentTime);
  if (time !== time || time === Infinity || time === -Infinity) time = 0;
  var cues = sortedCues(track);
  var out = [];
  for (var i = 0; i < cues.length; i++) {
    var cue = cues[i];
    if (slotGet(cue, "__ks_startTime") <= time && time < slotGet(cue, "__ks_endTime")) out[out.length] = cue;
  }
  return out;
};
var removeCueFromTrack = function(track, cue) {
  var cues = slotGet(track, "__ks_cues");
  var index = -1;
  for (var i = 0; i < cues.length; i++) {
    if (cues[i] === cue) { index = i; break; }
  }
  if (index >= 0) { for (var j = index + 1; j < cues.length; j++) cues[j - 1] = cues[j]; cues.length = cues.length - 1; }
  slotSet(track, "__ks_sorted", null);
  slotSet(cue, "__ks_track", null);
};
var replaceTrackCues = function(track, cues) {
  var old = slotGet(track, "__ks_cues") || [];
  for (var i = 0; i < old.length; i++) {
    if (old[i]) slotSet(old[i], "__ks_track", null);
  }
  slotSet(track, "__ks_cues", cues);
  slotSet(track, "__ks_sorted", null);
  for (var j = 0; j < cues.length; j++) slotSet(cues[j], "__ks_track", track);
};
var trackListItems = function(list) {
  var media = slotGet(list, "__ks_media");
  var out = [];
  if (media) {
    var kids = media.children;
    if (kids) {
      for (var i = 0; i < kids.length; i++) {
        var child = kids[i];
        if (child && child.localName === "track") out[out.length] = makeTextTrack(child);
      }
    }
  }
  var added = slotGet(list, "__ks_added") || [];
  for (var j = 0; j < added.length; j++) out[out.length] = added[j];
  return out;
};
var mediaTextTrackList = function(media) {
  var cached = textTrackLists.get(media);
  if (cached) return cached;
  var target = create(TextTrackListProto);
  hidden(target, "__ks_media", media);
  hidden(target, "__ks_added", []);
  var proxy = makeIndexedProxy(target, function(t) { return trackListItems(t); });
  hidden(target, "__ks_self", proxy);
  textTrackLists.set(media, proxy);
  return proxy;
};
var splitLines = function(text) {
  var lines = [];
  var current = "";
  for (var i = 0; i < text.length; i++) {
    var ch = text.charAt(i);
    if (ch === "\r") {
      if (text.charAt(i + 1) === "\n") i++;
      lines.push(current);
      current = "";
    } else if (ch === "\n") {
      lines.push(current);
      current = "";
    } else {
      current += ch;
    }
  }
  lines.push(current);
  return lines;
};
var parseVttTimestamp = function(raw) {
  var parts = raw.split(":");
  if (parts.length < 2 || parts.length > 3) return null;
  var hours = 0;
  var minutes = 0;
  var seconds;
  if (parts.length === 3) {
    hours = Number(parts[0]);
    minutes = Number(parts[1]);
    seconds = Number(parts[2]);
  } else {
    minutes = Number(parts[0]);
    seconds = Number(parts[1]);
  }
  if (hours !== hours || minutes !== minutes || seconds !== seconds) return null;
  if (hours === Infinity || minutes === Infinity || seconds === Infinity) return null;
  return hours * 3600 + minutes * 60 + seconds;
};
var parseVtt = function(text) {
  var lines = splitLines(text);
  if (lines.length && lines[0].charCodeAt(0) === 0xfeff) lines[0] = lines[0].slice(1);
  if (lines.length === 0 || lines[0].slice(0, 6) !== "WEBVTT") return null;
  var cues = [];
  var i = 1;
  while (i < lines.length) {
    while (i < lines.length && lines[i] === "") i++;
    if (i >= lines.length) break;
    var block = [];
    while (i < lines.length && lines[i] !== "") {
      block.push(lines[i]);
      i++;
    }
    var timingIndex = -1;
    for (var j = 0; j < block.length; j++) {
      if (block[j].indexOf("-->") >= 0) { timingIndex = j; break; }
    }
    if (timingIndex < 0) continue;
    var timing = block[timingIndex];
    var arrow = timing.indexOf("-->");
    var left = trimStr(timing.slice(0, arrow));
    var right = trimStr(timing.slice(arrow + 3));
    var space = right.indexOf(" ");
    var tab = right.indexOf("\t");
    if (tab >= 0 && (space < 0 || tab < space)) space = tab;
    if (space >= 0) right = right.slice(0, space);
    var start = parseVttTimestamp(left);
    var end = parseVttTimestamp(right);
    if (start === null || end === null) continue;
    var id = timingIndex > 0 ? block[0] : "";
    var payload = [];
    for (var p = timingIndex + 1; p < block.length; p++) payload.push(block[p]);
    cues.push({
      id: id,
      startTime: start,
      endTime: end,
      text: payload.join("\n")
    });
  }
  return cues;
};
var readTrackSource = function(src) {
  var s = String(src);
  if (s.slice(0, 5) !== "data:") return null;
  var comma = s.indexOf(",");
  if (comma < 5) return null;
  var meta = s.slice(5, comma);
  var body = s.slice(comma + 1);
  var lowerMeta = asciiLower(meta);
  if (lowerMeta.length >= 7 && lowerMeta.slice(lowerMeta.length - 7) === ";base64") {
    if (typeof g.atob === "function") {
      try { return g.atob(body); } catch (e) { return null; }
    }
    return null;
  }
  if (typeof g.decodeURIComponent === "function") {
    try { return g.decodeURIComponent(body); } catch (e) { return body; }
  }
  return body;
};
var dispatchTrackEvent = function(el, type) {
  try {
    if (typeof g.Event === "function" && typeof el.dispatchEvent === "function") {
      el.dispatchEvent(new g.Event(type));
    }
  } catch (e) {}
};
var finishTrackLoad = function(el, generation, text) {
  var state = trackState(el);
  if (state.generation !== generation) return;
  state.inFlight = false;
  if (!el.isConnected) return;
  var parsed = text === null ? null : parseVtt(text);
  if (parsed === null) {
    state.readyState = 3;
    dispatchTrackEvent(el, "error");
    return;
  }
  var track = makeTextTrack(el);
  var cues = [];
  for (var i = 0; i < parsed.length; i++) {
    var info = parsed[i];
    var cue = new VTTCue(info.startTime, info.endTime, info.text);
    cue.id = info.id;
    cues.push(cue);
  }
  replaceTrackCues(track, cues);
  state.readyState = 2;
  dispatchTrackEvent(el, "load");
};
var later = function(fn) {
  if (typeof g.queueMicrotask === "function") g.queueMicrotask(fn);
  else if (typeof g.setTimeout === "function") g.setTimeout(fn, 0);
  else fn();
};
var startTrackLoadForTrack = function(track) {
  var el = slotGet(track, "__ks_el");
  if (!el) return;
  if (slotGet(track, "__ks_mode") === "disabled") return;
  var src = el.getAttribute("src");
  if (src === null || src === "") return;
  var state = trackState(el);
  if (state.scheduled || state.inFlight) return;
  if (state.readyState === 2 && state.source === src) return;
  state.scheduled = true;
  later(function() {
    state.scheduled = false;
    if (!el.isConnected) return;
    if (!hasMediaParent(el)) return;
    var currentTrack = makeTextTrack(el);
    if (slotGet(currentTrack, "__ks_mode") === "disabled") return;
    var currentSrc = el.getAttribute("src");
    if (currentSrc === null || currentSrc === "") return;
    state.generation++;
    state.source = currentSrc;
    state.inFlight = true;
    state.readyState = 1;
    var generation = state.generation;
    finishTrackLoad(el, generation, readTrackSource(currentSrc));
  });
};
var applyDefaultMode = function(track) {
  if (slotGet(track, "__ks_modeExplicit") || slotGet(track, "__ks_mode") !== "disabled") return;
  var kind = trackKindOf(track);
  slotSet(track, "__ks_mode", (kind === "chapters" || kind === "metadata") ? "hidden" : "showing");
  startTrackLoadForTrack(track);
};
var applyDefaultTrackSelection = function(media) {
  if (!media || defaultSelected.get(media)) return;
  var kids = media.children;
  if (!kids) return;
  for (var i = 0; i < kids.length; i++) {
    var child = kids[i];
    if (!child) continue;
    if (String(child.localName) === "track" && child.hasAttribute
        && child.hasAttribute("default")) {
      applyDefaultMode(makeTextTrack(child));
      defaultSelected.set(media, true);
      return;
    }
  }
};

var mediaProto = g.HTMLMediaElement && g.HTMLMediaElement.prototype;
if (mediaProto) {
  defGet(mediaProto, "textTracks", function() {
    return mediaTextTrackList(this);
  });
  defMethod(mediaProto, "addTextTrack", function(kind, label, language) {
    if (typeof kind !== "string" || !isTrackKind(kind)) {
      throw new g.TypeError("Failed to execute 'addTextTrack' on 'HTMLMediaElement': invalid kind.");
    }
    var media = this;
    var labelStr = label === undefined ? "" : String(label);
    var languageStr = language === undefined ? "" : String(language);
    var track = createTrack(kind, labelStr, languageStr, "", "hidden", media, null);
    var list = mediaTextTrackList(media);
    var added = slotGet(list, "__ks_added");
    added[added.length] = track;
    try {
      list.dispatchEvent(new TrackEvent("addtrack", { track: track }));
    } catch (e) {}
    return track;
  });
  if (typeof mediaProto.play === "function") {
    var origPlay = mediaProto.play;
    defMethod(mediaProto, "play", function() {
      playedMedia.set(this, true);
      applyDefaultTrackSelection(this);
      return applyFn(origPlay, this, []);
    });
  }
}

var trackElProto = g.HTMLTrackElement && g.HTMLTrackElement.prototype;
if (trackElProto) {
  defGet(trackElProto, "track", function() {
    return makeTextTrack(this);
  });
  defGet(trackElProto, "readyState", function() {
    return trackState(this).readyState;
  });
}

var defineStringReflect = function(proto, name, attr) {
  defineProperty(proto, name, {
    enumerable: true,
    configurable: true,
    get: function() {
      var v = this.getAttribute(attr);
      return v === null ? "" : v;
    },
    set: function(value) {
      this.setAttribute(attr, String(value));
    }
  });
};
var framesetProto = g.HTMLFrameSetElement && g.HTMLFrameSetElement.prototype;
if (framesetProto) {
  defineStringReflect(framesetProto, "cols", "cols");
  defineStringReflect(framesetProto, "rows", "rows");
}

ks.textTracks = true;
return true;
})"##;

/// Installs `TextTrack`, cue classes, media track lists and `HTMLTrackElement` hooks.
pub(super) fn install_text_tracks(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, global: Value) {
    let Ok(setup) = vm.eval_source(TEXT_TRACKS_JS, host) else {
        return;
    };
    let hooks = crate::state::hooks_object(vm);
    let _ = vm.call_value(setup, global, &[global, hooks], host);
}
