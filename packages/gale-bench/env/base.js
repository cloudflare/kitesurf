// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Events, tasks and URLs of a page, in plain JS. The same file runs in Wind and in V8.
// `__host(op, text)` asks the embedder.
(function (g) {
  "use strict";
  var host = g.__host,
    hook = g.__hook,
    noop = function () {};
  function def(name, value) {
    Object.defineProperty(g, name, {
      value: value,
      writable: true,
      configurable: true,
      enumerable: false,
    });
  }
  g.__def = def;
  function text(args) {
    return Array.prototype.map
      .call(args, function (a) {
        return a && a.stack
          ? (a.message && a.stack.indexOf(a.message) < 0 ? a.name + ": " + a.message + "\n" : "") +
              a.stack
          : typeof a === "object"
            ? Object.prototype.toString.call(a)
            : String(a);
      })
      .join(" ");
  }
  var con = {};
  ["log", "info", "debug", "warn", "error", "trace"].forEach(function (k) {
    con[k] = function () {
      host("console", k + " " + text(arguments));
    };
  });
  [
    "group",
    "groupCollapsed",
    "groupEnd",
    "time",
    "timeEnd",
    "timeLog",
    "table",
    "dir",
    "count",
    "assert",
    "clear",
  ].forEach(function (k) {
    con[k] = noop;
  });
  def("console", con);
  function report(e) {
    host("error", text([e]));
    if (g.document) {
      var ev = new Event("error");
      ev.error = e;
      ev.message = String(e && e.message);
      try {
        ET.dispatchEvent.call(g, ev);
      } catch {}
    }
  }
  def("reportError", report);

  // ---- tasks ----
  var ready = [],
    head = 0,
    timers = [],
    idle = [],
    ids = 0,
    live = new Map(),
    perf = g.__tick;
  function task(fn) {
    ready.push(fn);
  }
  function timer(fn, ms, args, every) {
    ms = +ms || 0;
    if (ms < 0) ms = 0;
    var t = { id: ++ids, due: perf() + ms, fn: fn, args: args, every: every ? Math.max(ms, 4) : 0 };
    live.set(t.id, t);
    place(t);
    return t.id;
  }
  function place(t) {
    var i = timers.length;
    while (i > 0 && timers[i - 1].due > t.due) i--;
    timers.splice(i, 0, t);
  }
  function cancel(id) {
    var t = live.get(id);
    if (!t) return;
    live.delete(id);
    var i = timers.indexOf(t);
    if (i >= 0) timers.splice(i, 1);
  }
  def("setTimeout", function (fn, ms) {
    return timer(fn, ms, Array.prototype.slice.call(arguments, 2), false);
  });
  def("setInterval", function (fn, ms) {
    return timer(fn, ms, Array.prototype.slice.call(arguments, 2), true);
  });
  def("clearTimeout", cancel);
  def("clearInterval", cancel);
  def("requestAnimationFrame", function (fn) {
    return timer(
      function () {
        fn(perf());
      },
      16,
      [],
      false,
    );
  });
  def("cancelAnimationFrame", cancel);
  def("requestIdleCallback", function (fn) {
    var id = ++ids;
    idle.push({ id: id, fn: fn });
    return id;
  });
  def("cancelIdleCallback", function (id) {
    idle = idle.filter(function (i) {
      return i.id !== id;
    });
  });
  def("setImmediate", undefined);
  if (!g.queueMicrotask)
    def("queueMicrotask", function (fn) {
      Promise.resolve().then(fn).catch(report);
    });
  function call(fn, args) {
    try {
      if (typeof fn === "function") fn.apply(g, args || []);
    } catch (e) {
      report(e);
    }
  }
  // Runs one task. Answers how long until the next one: 0 now, -1 never.
  hook("task", function () {
    if (head < ready.length) {
      var fn = ready[head];
      ready[head++] = undefined;
      if (head > 256) {
        ready = ready.slice(head);
        head = 0;
      }
      call(fn);
    } else if (timers.length && timers[0].due <= perf()) {
      var t = timers.shift();
      if (t.every) {
        t.due = perf() + t.every;
        place(t);
      } else live.delete(t.id);
      call(t.fn, t.args);
    } else if (idle.length) {
      var i = idle.shift();
      call(i.fn, [
        {
          didTimeout: false,
          timeRemaining: function () {
            return 40;
          },
        },
      ]);
    }
    return head < ready.length || idle.length
      ? 0
      : timers.length
        ? Math.max(0, timers[0].due - perf())
        : -1;
  });
  def("__task", task);

  // ---- URLs ----
  if (g.__parseURL) {
    var parse = g.__parseURL,
      PARTS = [
        "href",
        "protocol",
        "username",
        "password",
        "host",
        "hostname",
        "port",
        "pathname",
        "search",
        "hash",
        "origin",
      ];
    var URLSearchParams = class URLSearchParams {
      constructor(init) {
        var list = (this.__l = []);
        if (init == null) return;
        if (typeof init === "object") {
          if (typeof init[Symbol.iterator] === "function")
            for (var p of init) list.push([String(p[0]), String(p[1])]);
          else for (var k of Object.keys(init)) list.push([k, String(init[k])]);
          return;
        }
        init = String(init);
        if (init[0] === "?") init = init.slice(1);
        for (var part of init.split("&")) {
          if (!part) continue;
          var at = part.indexOf("=");
          list.push(at < 0 ? [dec(part), ""] : [dec(part.slice(0, at)), dec(part.slice(at + 1))]);
        }
      }
      __changed() {
        if (this.__u) this.__u.__set("search", this.toString());
      }
      get(n) {
        for (var p of this.__l) if (p[0] === String(n)) return p[1];
        return null;
      }
      getAll(n) {
        return this.__l
          .filter(function (p) {
            return p[0] === String(n);
          })
          .map(function (p) {
            return p[1];
          });
      }
      has(n) {
        return this.get(n) !== null;
      }
      append(n, v) {
        this.__l.push([String(n), String(v)]);
        this.__changed();
      }
      delete(n) {
        this.__l = this.__l.filter(function (p) {
          return p[0] !== String(n);
        });
        this.__changed();
      }
      set(n, v) {
        n = String(n);
        var seen = false;
        this.__l = this.__l.filter(function (p) {
          if (p[0] !== n) return true;
          if (seen) return false;
          seen = true;
          p[1] = String(v);
          return true;
        });
        if (!seen) this.__l.push([n, String(v)]);
        this.__changed();
      }
      sort() {
        this.__l.sort(function (a, b) {
          return a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0;
        });
        this.__changed();
      }
      forEach(f, self) {
        for (var p of this.__l.slice()) f.call(self, p[1], p[0], this);
      }
      keys() {
        return this.__l
          .map(function (p) {
            return p[0];
          })
          [Symbol.iterator]();
      }
      values() {
        return this.__l
          .map(function (p) {
            return p[1];
          })
          [Symbol.iterator]();
      }
      entries() {
        return this.__l
          .map(function (p) {
            return [p[0], p[1]];
          })
          [Symbol.iterator]();
      }
      [Symbol.iterator]() {
        return this.entries();
      }
      get size() {
        return this.__l.length;
      }
      toString() {
        return this.__l
          .map(function (p) {
            return enc(p[0]) + "=" + enc(p[1]);
          })
          .join("&");
      }
    };
    var dec = function (s) {
      s = s.replace(/\+/g, " ");
      try {
        return decodeURIComponent(s);
      } catch {
        return s;
      }
    };
    var enc = function (s) {
      return encodeURIComponent(s)
        .replace(/%20/g, "+")
        .replace(/[!'()~]/g, function (c) {
          return "%" + c.charCodeAt(0).toString(16).toUpperCase();
        });
    };
    var URL = class URL {
      constructor(t, base) {
        var r = parse(String(t), base === undefined ? undefined : String(base));
        if (r === null) throw new TypeError("Failed to construct 'URL': Invalid URL");
        this.__p = r.split("\n");
        this.__q = null;
      }
      __set(part, value) {
        this.__p = parse(this.__p[0], undefined, part, String(value)).split("\n");
      }
      get searchParams() {
        if (!this.__q) {
          this.__q = new URLSearchParams(this.__p[8]);
          this.__q.__u = this;
        }
        return this.__q;
      }
      toString() {
        return this.__p[0];
      }
      toJSON() {
        return this.__p[0];
      }
      static canParse(t, base) {
        return parse(String(t), base === undefined ? undefined : String(base)) !== null;
      }
      static parse(t, base) {
        try {
          return new URL(t, base);
        } catch {
          return null;
        }
      }
      static createObjectURL() {
        return "blob:null/" + ++ids;
      }
      static revokeObjectURL() {}
    };
    PARTS.forEach(function (name, i) {
      Object.defineProperty(URL.prototype, name, {
        configurable: true,
        enumerable: true,
        get: function () {
          return this.__p[i];
        },
        set:
          name === "origin"
            ? undefined
            : function (v) {
                this.__set(name, v);
                if (this.__q && (name === "search" || name === "href"))
                  this.__q.__l = new URLSearchParams(this.__p[8]).__l;
              },
      });
    });
    def("URL", URL);
    def("URLSearchParams", URLSearchParams);
  }

  // ---- events ----
  class EventTarget {
    addEventListener(type, fn, opt) {
      if (!fn) return;
      var capture = opt === true || !!(opt && opt.capture),
        all = this.__ls;
      if (opt && opt.signal) {
        if (opt.signal.aborted) return;
        var self = this;
        opt.signal.addEventListener("abort", function () {
          self.removeEventListener(type, fn, opt);
        });
      }
      if (!all)
        Object.defineProperty(this, "__ls", { value: (all = new Map()), configurable: true });
      var list = all.get(type);
      if (!list) all.set(type, (list = []));
      for (var i = 0; i < list.length; i++)
        if (list[i].fn === fn && list[i].capture === capture) return;
      list.push({ fn: fn, capture: capture, once: !!(opt && opt.once) });
    }
    removeEventListener(type, fn, opt) {
      var capture = opt === true || !!(opt && opt.capture),
        list = this.__ls && this.__ls.get(type);
      if (!list) return;
      for (var i = 0; i < list.length; i++)
        if (list[i].fn === fn && list[i].capture === capture) {
          this.__ls.set(
            type,
            list.filter(function (_, j) {
              return j !== i;
            }),
          );
          return;
        }
    }
    dispatchEvent(ev) {
      var path = [],
        n = this;
      while (n) {
        path.push(n);
        n = n === g ? null : n.parentNode || (n.nodeType === 9 && ev.type !== "load" ? g : null);
      }
      ev.target = ev.srcElement = this;
      ev.__path = path;
      var before = g.event;
      g.event = ev;
      for (var i = path.length - 1; i >= 0 && !ev.__stop; i--) {
        ev.eventPhase = i ? 1 : 2;
        run(path[i], ev, true);
      }
      for (var j = 0; j < (ev.bubbles ? path.length : 1) && !ev.__stop; j++) {
        ev.eventPhase = j ? 3 : 2;
        run(path[j], ev, false);
      }
      ev.currentTarget = null;
      ev.eventPhase = 0;
      g.event = before;
      return !ev.defaultPrevented;
    }
  }
  var ET = EventTarget.prototype;
  function run(node, ev, capture) {
    var handler = !capture && node["on" + ev.type];
    ev.currentTarget = node;
    if (typeof handler === "function")
      try {
        if (handler.call(node, ev) === false) ev.preventDefault();
      } catch (e) {
        fail(e);
      }
    var list = node.__ls && node.__ls.get(ev.type);
    if (!list) return;
    for (var i = 0; i < list.length && !ev.__now; i++)
      if (list[i].capture === capture) {
        var l = list[i];
        if (l.once) node.removeEventListener(ev.type, l.fn, l.capture);
        try {
          if (typeof l.fn === "function") l.fn.call(node, ev);
          else l.fn.handleEvent(ev);
        } catch (e) {
          fail(e);
        }
      }
  }
  function fail(e) {
    host("error", text([e]));
  }
  def("EventTarget", EventTarget);
  class Event {
    constructor(type, init) {
      init = init || {};
      this.type = String(type);
      this.target = null;
      this.srcElement = null;
      this.currentTarget = null;
      this.eventPhase = 0;
      this.isTrusted = false;
      this.bubbles = !!init.bubbles;
      this.cancelable = !!init.cancelable;
      this.composed = !!init.composed;
      this.defaultPrevented = false;
      this.__stop = false;
      this.__now = false;
      this.__path = [];
    }
    get timeStamp() {
      return g.__perf();
    }
    get cancelBubble() {
      return this.__stop;
    }
    set cancelBubble(v) {
      if (v) this.__stop = true;
    }
    get returnValue() {
      return !this.defaultPrevented;
    }
    set returnValue(v) {
      if (!v) this.preventDefault();
    }
    preventDefault() {
      if (this.cancelable) this.defaultPrevented = true;
    }
    stopPropagation() {
      this.__stop = true;
    }
    stopImmediatePropagation() {
      this.__stop = this.__now = true;
    }
    composedPath() {
      return this.__path.slice();
    }
    initEvent(type, bubbles, cancelable) {
      this.type = type;
      this.bubbles = !!bubbles;
      this.cancelable = !!cancelable;
    }
  }
  Event.NONE = 0;
  Event.CAPTURING_PHASE = 1;
  Event.AT_TARGET = 2;
  Event.BUBBLING_PHASE = 3;
  // Each kind of event with the fields its init dictionary sets.
  function kind(name, Base, fields) {
    var C = class extends Base {
      constructor(type, init) {
        super(type, init);
        init = init || {};
        for (var k in fields) this[k] = k in init ? init[k] : fields[k];
      }
    };
    Object.defineProperty(C, "name", { value: name, configurable: true });
    def(name, C);
    return C;
  }
  def("Event", Event);
  var keys = { ctrlKey: false, shiftKey: false, altKey: false, metaKey: false },
    mouse = Object.assign(
      {
        screenX: 0,
        screenY: 0,
        clientX: 0,
        clientY: 0,
        pageX: 0,
        pageY: 0,
        x: 0,
        y: 0,
        offsetX: 0,
        offsetY: 0,
        movementX: 0,
        movementY: 0,
        button: 0,
        buttons: 0,
        relatedTarget: null,
      },
      keys,
    );
  var UI = kind("UIEvent", Event, { view: null, detail: 0 }),
    Mouse = kind("MouseEvent", UI, mouse);
  Mouse.prototype.getModifierState = function () {
    return false;
  };
  kind(
    "KeyboardEvent",
    UI,
    Object.assign(
      {
        key: "",
        code: "",
        keyCode: 0,
        which: 0,
        charCode: 0,
        location: 0,
        repeat: false,
        isComposing: false,
      },
      keys,
    ),
  ).prototype.getModifierState = function () {
    return false;
  };
  kind("FocusEvent", UI, { relatedTarget: null });
  kind("InputEvent", UI, { data: null, inputType: "", isComposing: false });
  kind("CompositionEvent", UI, { data: "" });
  kind("TextEvent", UI, { data: "" });
  kind("PointerEvent", Mouse, {
    pointerId: 0,
    width: 1,
    height: 1,
    pressure: 0,
    pointerType: "",
    isPrimary: false,
  });
  kind("WheelEvent", Mouse, { deltaX: 0, deltaY: 0, deltaZ: 0, deltaMode: 0 });
  kind("DragEvent", Mouse, { dataTransfer: null });
  kind("TouchEvent", UI, { touches: [], targetTouches: [], changedTouches: [] });
  kind("AnimationEvent", Event, { animationName: "", elapsedTime: 0 });
  kind("TransitionEvent", Event, { propertyName: "", elapsedTime: 0 });
  kind("CustomEvent", Event, { detail: null });
  kind("ErrorEvent", Event, { message: "", error: null });
  kind("ProgressEvent", Event, { loaded: 0, total: 0, lengthComputable: false });
  kind("PopStateEvent", Event, { state: null });
  kind("HashChangeEvent", Event, { oldURL: "", newURL: "" });
  kind("MessageEvent", Event, { data: null, origin: "", source: null, ports: [] });
  kind("StorageEvent", Event, { key: null, newValue: null, oldValue: null });
  kind("PageTransitionEvent", Event, { persisted: false });
  kind("PromiseRejectionEvent", Event, { promise: null, reason: undefined });
  kind("ClipboardEvent", Event, { clipboardData: null });
  kind("BeforeUnloadEvent", Event, {});
  kind("MediaQueryListEvent", Event, { matches: false, media: "" });
  kind("SubmitEvent", Event, { submitter: null });

  // The class of each element.
  g.__tags = {
    a: "HTMLAnchorElement",
    area: "HTMLAreaElement",
    audio: "HTMLAudioElement",
    base: "HTMLBaseElement",
    body: "HTMLBodyElement",
    br: "HTMLBRElement",
    button: "HTMLButtonElement",
    canvas: "HTMLCanvasElement",
    data: "HTMLDataElement",
    details: "HTMLDetailsElement",
    dialog: "HTMLDialogElement",
    div: "HTMLDivElement",
    dl: "HTMLDListElement",
    embed: "HTMLEmbedElement",
    fieldset: "HTMLFieldSetElement",
    form: "HTMLFormElement",
    h1: "HTMLHeadingElement",
    h2: "HTMLHeadingElement",
    h3: "HTMLHeadingElement",
    h4: "HTMLHeadingElement",
    h5: "HTMLHeadingElement",
    h6: "HTMLHeadingElement",
    head: "HTMLHeadElement",
    hr: "HTMLHRElement",
    html: "HTMLHtmlElement",
    iframe: "HTMLIFrameElement",
    img: "HTMLImageElement",
    input: "HTMLInputElement",
    label: "HTMLLabelElement",
    legend: "HTMLLegendElement",
    li: "HTMLLIElement",
    link: "HTMLLinkElement",
    map: "HTMLMapElement",
    meta: "HTMLMetaElement",
    object: "HTMLObjectElement",
    ol: "HTMLOListElement",
    optgroup: "HTMLOptGroupElement",
    option: "HTMLOptionElement",
    p: "HTMLParagraphElement",
    picture: "HTMLPictureElement",
    pre: "HTMLPreElement",
    progress: "HTMLProgressElement",
    q: "HTMLQuoteElement",
    blockquote: "HTMLQuoteElement",
    script: "HTMLScriptElement",
    select: "HTMLSelectElement",
    slot: "HTMLSlotElement",
    source: "HTMLSourceElement",
    span: "HTMLSpanElement",
    style: "HTMLStyleElement",
    table: "HTMLTableElement",
    tbody: "HTMLTableSectionElement",
    thead: "HTMLTableSectionElement",
    tfoot: "HTMLTableSectionElement",
    td: "HTMLTableCellElement",
    th: "HTMLTableCellElement",
    tr: "HTMLTableRowElement",
    template: "HTMLTemplateElement",
    textarea: "HTMLTextAreaElement",
    time: "HTMLTimeElement",
    title: "HTMLTitleElement",
    ul: "HTMLUListElement",
    video: "HTMLVideoElement",
  };

  // ---- message channels ----
  class MessagePort extends EventTarget {
    constructor() {
      super();
      this.onmessage = null;
      this.__peer = null;
    }
    postMessage(data) {
      var to = this.__peer;
      if (to)
        task(function () {
          to.dispatchEvent(new g.MessageEvent("message", { data: data }));
        });
    }
    start() {}
    close() {
      this.__peer = null;
    }
  }
  def("MessagePort", MessagePort);
  def(
    "MessageChannel",
    class MessageChannel {
      constructor() {
        this.port1 = new MessagePort();
        this.port2 = new MessagePort();
        this.port1.__peer = this.port2;
        this.port2.__peer = this.port1;
      }
    },
  );
  def(
    "BroadcastChannel",
    class BroadcastChannel extends EventTarget {
      constructor(name) {
        super();
        this.name = name;
      }
      postMessage() {}
      close() {}
    },
  );

  // ---- cancelling ----
  class DOMException extends Error {
    constructor(m, n) {
      super(m);
      Object.defineProperty(this, "name", { value: n || "Error", configurable: true });
    }
  }
  if (!g.DOMException) def("DOMException", DOMException);
  class AbortSignal extends EventTarget {
    constructor() {
      super();
      this.aborted = false;
      this.reason = undefined;
      this.onabort = null;
    }
    throwIfAborted() {
      if (this.aborted) throw this.reason;
    }
    __abort(why) {
      if (this.aborted) return;
      this.aborted = true;
      this.reason =
        why === undefined
          ? new g.DOMException("signal is aborted without reason", "AbortError")
          : why;
      this.dispatchEvent(new Event("abort"));
    }
    static abort(why) {
      var s = new AbortSignal();
      s.__abort(why);
      return s;
    }
    static timeout(ms) {
      var s = new AbortSignal();
      g.setTimeout(function () {
        s.__abort(new g.DOMException("signal timed out", "TimeoutError"));
      }, ms);
      return s;
    }
  }
  def("AbortSignal", AbortSignal);
  def(
    "AbortController",
    class AbortController {
      constructor() {
        this.signal = new AbortSignal();
      }
      abort(why) {
        this.signal.__abort(why);
      }
    },
  );
})(globalThis);
