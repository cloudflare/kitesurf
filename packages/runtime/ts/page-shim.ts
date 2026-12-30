// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { FORM_SUBMIT_BINDING } from "./constants.ts";

// In-page bootstrap injected into Wind before user scripts run.
export const PAGE_SHIM_SCRIPT = `(function () {
  try {
    var ksPendingCrypto = globalThis.__ks_crypto_pending;
    if (ksPendingCrypto && typeof ksPendingCrypto.clear === "function") {
      ksPendingCrypto.clear();
    }
  } catch (e) {}
  try {
    if (typeof URL !== "undefined" && typeof URL.createObjectURL === "function") {
      globalThis.__ksBlobText = globalThis.__ksBlobText || {};
      globalThis.__ksBlobRevoked = globalThis.__ksBlobRevoked || {};
      if (!URL.createObjectURL.__ksHook) {
        var origCreate = URL.createObjectURL;
        var hookedCreate = function (blob) {
          var url = origCreate.call(URL, blob);
          try {
            if (blob && typeof blob.text === "function") {
              blob.text().then(function (text) {
                if (!globalThis.__ksBlobRevoked[url]) {
                  globalThis.__ksBlobText[url] = String(text);
                }
              }, function () {});
            } else if (typeof blob === "string") {
              globalThis.__ksBlobText[url] = blob;
            }
          } catch (e) {}
          return url;
        };
        hookedCreate.__ksHook = true;
        try { URL.createObjectURL = hookedCreate; } catch (e) {}
      }
      if (typeof URL.revokeObjectURL === "function" && !URL.revokeObjectURL.__ksHook) {
        var origRevoke = URL.revokeObjectURL;
        var hookedRevoke = function (url) {
          var key = String(url);
          try {
            globalThis.__ksBlobRevoked[key] = true;
            delete globalThis.__ksBlobText[key];
          } catch (e) {}
          try { return origRevoke.call(URL, url); } catch (e) {}
          return undefined;
        };
        hookedRevoke.__ksHook = true;
        try { URL.revokeObjectURL = hookedRevoke; } catch (e) {}
      }
    }
  } catch (e) {}
  try {
    if (typeof HTMLFormElement !== "undefined" && HTMLFormElement.prototype &&
        !HTMLFormElement.prototype.__ksSubmitHook) {
      HTMLFormElement.prototype.__ksSubmitHook = true;
      var encodePart = function (text) {
        return encodeURIComponent(String(text)).replace(/%20/g, "+");
      };
      var collectEntries = function (form) {
        var out = [];
        var nodes = form.querySelectorAll("input, textarea, select");
        for (var i = 0; i < nodes.length; i++) {
          var el = nodes[i];
          if (el.disabled) continue;
          var name = el.getAttribute("name");
          if (!name) continue;
          var tag = String(el.tagName || "").toLowerCase();
          var value = null;
          if (tag === "input") {
            var type = String(el.getAttribute("type") || "text").toLowerCase();
            if (type === "submit" || type === "button" || type === "reset" ||
                type === "image" || type === "file") continue;
            if ((type === "checkbox" || type === "radio") && !el.checked) continue;
            value = el.value == null ? "" : String(el.value);
          } else if (tag === "textarea") {
            value = el.value == null ? "" : String(el.value);
          } else if (tag === "select") {
            var opts = el.options || [];
            var chosen = null;
            for (var j = 0; j < opts.length; j++) {
              if (opts[j].selected) { chosen = opts[j]; break; }
            }
            if (!chosen && opts.length > 0 && !el.multiple) chosen = opts[0];
            if (!chosen) continue;
            value = chosen.value != null ? String(chosen.value) : String(chosen.text || "");
          }
          if (value !== null) out.push([name, value]);
        }
        return out;
      };
      var origFormSubmit = HTMLFormElement.prototype.submit;
      var submitForm = function (form) {
        var targetName = String(form.getAttribute("target") || "").trim();
        if (targetName && targetName.charAt(0) !== "_" && typeof origFormSubmit === "function") {
          var frame = null;
          try { frame = document.getElementById(targetName); } catch (e) {}
          if (!frame || String(frame.tagName || "").toLowerCase() !== "iframe") {
            try {
              var frames = document.getElementsByTagName("iframe");
              for (var fi = 0; fi < frames.length; fi++) {
                var candidate = frames[fi];
                if (String(candidate.name || "") === targetName ||
                    String(candidate.id || "") === targetName ||
                    String(candidate.getAttribute("name") || "") === targetName) {
                  frame = candidate;
                  break;
                }
              }
            } catch (e) {}
          }
          if (frame && String(frame.tagName || "").toLowerCase() === "iframe") {
            origFormSubmit.call(form);
            return;
          }
        }
        var method = String(form.getAttribute("method") || "get").toLowerCase();
        if (method === "dialog") return;
        var action = form.getAttribute("action");
        var base = (globalThis.location && globalThis.location.href) || "";
        var url = base;
        try {
          url = new URL(action == null || action === "" ? base : action, base).href;
        } catch (e) { return; }
        var entries = collectEntries(form);
        var pairs = [];
        for (var i = 0; i < entries.length; i++) {
          pairs.push(encodePart(entries[i][0]) + "=" + encodePart(entries[i][1]));
        }
        var encoded = pairs.join("&");
        var payload = { url: url, postData: null, postContentType: "" };
        if (method === "post") {
          payload.postData = encoded;
          payload.postContentType = "application/x-www-form-urlencoded";
        } else if (encoded) {
          var hash = url.indexOf("#");
          var noHash = hash >= 0 ? url.slice(0, hash) : url;
          payload.url = noHash + (noHash.indexOf("?") >= 0 ? "&" : "?") + encoded;
        }
        var hook = globalThis.${FORM_SUBMIT_BINDING};
        if (typeof hook === "function") hook(JSON.stringify(payload));
      };
      var submitMethod = function () {
        try { submitForm(this); } catch (e) {}
      };
      try { HTMLFormElement.prototype.submit = submitMethod; } catch (e) {}
    }
  } catch (e) {}
  try {
    var ksPrev = globalThis.__ksScriptDeferral;
    if (!ksPrev || typeof ksPrev !== "object") {
      ksPrev = { active: false, queue: [], wrapped: false };
      globalThis.__ksScriptDeferral = ksPrev;
    }
    ksPrev.active = true;
    ksPrev.queue.length = 0;
    var ksQueue = ksPrev.queue;
    var ksIsExternalScript = function (node) {
      try {
        return !!(node && node.nodeType === 1 &&
          String(node.tagName || "").toUpperCase() === "SCRIPT" &&
          node.getAttribute && String(node.getAttribute("src") || "").trim());
      } catch (e) { return false; }
    };
    var ksDeferScript = function (node, parent, ref) {
      if (!ksPrev.active || !ksIsExternalScript(node)) return false;
      for (var i = 0; i < ksQueue.length; i++) {
        if (ksQueue[i].node === node) return true;
      }
      ksQueue.push({ node: node, parent: parent || null, ref: ref || null });
      return true;
    };
    if (!ksPrev.wrapped) {
      ksPrev.wrapped = true;
      var ksWrapChild = function (proto, name) {
        if (!proto || typeof proto[name] !== "function") return;
        var orig = proto[name];
        proto[name] = function () {
          try {
            if (ksDeferScript(arguments[0], this, null)) return arguments[0];
          } catch (e) {}
          return orig.apply(this, arguments);
        };
      };
      var ksWrapBefore = function (proto, name) {
        if (!proto || typeof proto[name] !== "function") return;
        var orig = proto[name];
        proto[name] = function () {
          try {
            if (ksDeferScript(arguments[0], this, arguments[1])) return arguments[0];
          } catch (e) {}
          return orig.apply(this, arguments);
        };
      };
      var ksWrapList = function (proto, name, mode) {
        if (!proto || typeof proto[name] !== "function") return;
        var orig = proto[name];
        proto[name] = function () {
          var rest = [];
          var parent = mode === "self" ? this : (this && this.parentNode) || null;
          var ref = mode === "before" ? this : null;
          try {
            for (var i = 0; i < arguments.length; i++) {
              if (ksDeferScript(arguments[i], parent, ref)) continue;
              rest.push(arguments[i]);
            }
          } catch (e) { rest = Array.prototype.slice.call(arguments); }
          if (rest.length !== arguments.length) {
            if (rest.length > 0) return orig.apply(this, rest);
            return undefined;
          }
          return orig.apply(this, arguments);
        };
      };
      if (typeof Node !== "undefined" && Node.prototype) {
        ksWrapChild(Node.prototype, "appendChild");
        ksWrapBefore(Node.prototype, "insertBefore");
      }
      if (typeof Element !== "undefined" && Element.prototype) {
        ksWrapList(Element.prototype, "append", "self");
        ksWrapList(Element.prototype, "prepend", "self");
        ksWrapList(Element.prototype, "replaceChildren", "self");
        ksWrapList(Element.prototype, "before", "before");
        ksWrapList(Element.prototype, "after", "after");
        ksWrapList(Element.prototype, "replaceWith", "before");
      }
    }
    globalThis.__ksFlushDeferredScripts = function () {
      var items = ksQueue.splice(0, ksQueue.length);
      var count = 0;
      for (var i = 0; i < items.length; i++) {
        var item = items[i];
        var parent = item.parent;
        try {
          if (!parent || parent.isConnected === false) {
            parent = document.body || document.head || document.documentElement;
          }
          if (!parent) continue;
          if (item.ref && item.ref.parentNode === parent) {
            parent.insertBefore(item.node, item.ref);
          } else {
            parent.appendChild(item.node);
          }
          count += 1;
        } catch (e) {}
      }
      return count;
    };
    globalThis.__ksSetScriptDeferral = function (active) {
      ksPrev.active = active === true;
      return ksQueue.length;
    };
  } catch (e) {}
  try {
    if (typeof HTMLIFrameElement !== "undefined" && HTMLIFrameElement.prototype &&
        !HTMLIFrameElement.prototype.__ksContentWindowHook) {
      HTMLIFrameElement.prototype.__ksContentWindowHook = true;
      var ksLocationIndex = function (href, marker) {
        var i = href.indexOf(marker);
        return i >= 0 ? i : -1;
      };
      var ksHookIframeWindow = function (win) {
        if (!win || typeof win !== "object") return win;
        try {
          var loc = win.location;
          if (!loc || typeof loc !== "object") return win;
          var proto = Object.getPrototypeOf(loc);
          if (proto && !Object.prototype.hasOwnProperty.call(proto, "search")) {
            Object.defineProperty(proto, "search", {
              configurable: true,
              enumerable: true,
              get: function () {
                var href = "";
                try { href = String(this.href || ""); } catch (e) { href = ""; }
                var q = ksLocationIndex(href, "?");
                if (q < 0) return "";
                var hash = href.indexOf("#");
                return href.slice(q, hash < 0 ? href.length : hash);
              },
            });
            Object.defineProperty(proto, "hash", {
              configurable: true,
              enumerable: true,
              get: function () {
                var href = "";
                try { href = String(this.href || ""); } catch (e) { href = ""; }
                var hash = ksLocationIndex(href, "#");
                return hash < 0 ? "" : href.slice(hash);
              },
            });
            Object.defineProperty(proto, "pathname", {
              configurable: true,
              enumerable: true,
              get: function () {
                var href = "";
                try { href = String(this.href || ""); } catch (e) { href = ""; }
                var start = href.indexOf("://");
                start = start < 0 ? 0 : href.indexOf("/", start + 3);
                if (start < 0) return "/";
                var end = href.length;
                var q = href.indexOf("?", start);
                var h = href.indexOf("#", start);
                if (q >= 0 && q < end) end = q;
                if (h >= 0 && h < end) end = h;
                return href.slice(start, end) || "/";
              },
            });
          }
        } catch (e) {}
        return win;
      };
      var cwDesc = Object.getOwnPropertyDescriptor(HTMLIFrameElement.prototype, "contentWindow");
      if (cwDesc && typeof cwDesc.get === "function") {
        Object.defineProperty(HTMLIFrameElement.prototype, "contentWindow", {
          configurable: true,
          enumerable: cwDesc.enumerable !== false,
          get: function () {
            return ksHookIframeWindow(cwDesc.get.call(this));
          },
        });
      }
    }
  } catch (e) {}
  try {
    if (globalThis.__ksDeferLoadGate === true) {
      var ksGate = { active: true, loadListeners: [], onload: null, bodyOnload: null };
      globalThis.__ksDeferLoadGate = ksGate;
      var ksOrigAdd = globalThis.addEventListener;
      if (typeof ksOrigAdd === "function") {
        globalThis.addEventListener = function (type, fn, opts) {
          if (ksGate.active && String(type) === "load") {
            ksGate.loadListeners.push([fn, opts]);
            return;
          }
          return ksOrigAdd.apply(globalThis, arguments);
        };
      }
      var ksOnloadDesc = null;
      try {
        ksOnloadDesc = Object.getOwnPropertyDescriptor(globalThis, "onload");
        if (ksOnloadDesc) {
          Object.defineProperty(globalThis, "onload", {
            configurable: true,
            enumerable: ksOnloadDesc.enumerable !== false,
            get: function () { return ksGate.onload; },
            set: function (fn) { ksGate.onload = fn; },
          });
        }
      } catch (e) {}
      try {
        if (typeof HTMLBodyElement !== "undefined" && HTMLBodyElement.prototype) {
          var bdDesc = Object.getOwnPropertyDescriptor(HTMLBodyElement.prototype, "onload");
          if (bdDesc && (bdDesc.get || bdDesc.set)) {
            Object.defineProperty(HTMLBodyElement.prototype, "onload", {
              configurable: true,
              enumerable: bdDesc.enumerable !== false,
              get: function () { return ksGate.bodyOnloadProp || null; },
              set: function (fn) { ksGate.bodyOnloadProp = fn; },
            });
          }
        }
      } catch (e) {}
      try {
        var ksBody = document && document.body;
        if (ksBody && typeof ksBody.getAttribute === "function") {
          var ksAttr = ksBody.getAttribute("onload");
          if (ksAttr) {
            ksGate.bodyOnload = ksAttr;
            if (typeof ksBody.removeAttribute === "function") ksBody.removeAttribute("onload");
          }
        }
      } catch (e) {}
      globalThis.__ksDeferredLoadFlush = function () {
        if (!ksGate.active) return false;
        ksGate.active = false;
        globalThis.__ksDeferLoadGate = null;
        try {
          if (ksOrigAdd) globalThis.addEventListener = ksOrigAdd;
        } catch (e) {}
        try {
          if (ksOnloadDesc) Object.defineProperty(globalThis, "onload", ksOnloadDesc);
          if (ksGate.onload) globalThis.onload = ksGate.onload;
        } catch (e) {}
        for (var i = 0; i < ksGate.loadListeners.length; i++) {
          try {
            var pair = ksGate.loadListeners[i];
            if (ksOrigAdd) ksOrigAdd.call(globalThis, "load", pair[0], pair[1]);
          } catch (e) {}
        }
        var bodyFn = null;
        if (ksGate.bodyOnload) {
          try { bodyFn = new Function("event", ksGate.bodyOnload); } catch (e) {}
        }
        var ev = null;
        try { ev = new Event("load"); } catch (e) {}
        try {
          if (ev) globalThis.dispatchEvent(ev);
        } catch (e) {}
        if (typeof ksGate.bodyOnloadProp === "function") {
          try { ksGate.bodyOnloadProp.call(globalThis, ev); } catch (e) {}
        }
        if (typeof bodyFn === "function") {
          try { bodyFn.call(globalThis, ev); } catch (e) {}
        }
        return true;
      };
    }
  } catch (e) {}
})();`;
