// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The first script of the page replaces every built-in it can reach with a recorder that logs
// name and stack and then calls the original, then runs a fixed workload. Chrome's recording is
// the expected call set; a runtime may not add calls.
(function () {
  "use strict";

  var G = globalThis;
  var apply = Reflect.apply;
  var construct = Reflect.construct;
  var create = Object.create;
  var defineProperty = Object.defineProperty;
  var gopd = Object.getOwnPropertyDescriptor;
  var getPrototypeOf = Object.getPrototypeOf;
  var ownKeys = Reflect.ownKeys;
  var ProxyCtor = Proxy;
  var ErrorCtor = Error;
  var StringCtor = String;
  var setHas = Set.prototype.has;
  var setAdd = Set.prototype.add;
  var push = Array.prototype.push;
  var slice = Array.prototype.slice;
  var stringify = JSON.stringify;
  var ObjectProto = Object.prototype;

  var counts = create(null);
  var samples = create(null);
  var MAX_SAMPLES = 40;
  var MAX_STACK = 700;
  var taking = false;

  var record = function (name) {
    if (taking) return;
    counts[name] = (counts[name] || 0) + 1;
    var list = samples[name];
    if (list === undefined) {
      list = [];
      samples[name] = list;
    }
    if (list.length < MAX_SAMPLES) {
      var stack = "no-stack";
      try {
        stack = StringCtor(new ErrorCtor().stack || "");
        if (stack.length > MAX_STACK) stack = apply(slice, stack, [0, MAX_STACK]);
      } catch (e) {}
      apply(push, list, [stack]);
    }
  };

  var seen = new Set();
  var firstSight = function (obj) {
    if (apply(setHas, seen, [obj])) return false;
    apply(setAdd, seen, [obj]);
    return true;
  };
  firstSight(G);

  var wrapFn = function (name, target) {
    var handler = {
      apply: function (t, thisArg, args) {
        record(name);
        return apply(t, thisArg, args);
      },
      construct: function (t, args, newTarget) {
        record(name);
        return construct(t, args, newTarget);
      },
    };
    return new ProxyCtor(target, handler);
  };

  var keyName = function (key) {
    if (typeof key === "symbol") return "[" + StringCtor(key) + "]";
    return StringCtor(key);
  };

  var skipKey = function (key) {
    if (typeof key === "symbol") return false;
    return (
      key === "prototype" ||
      key === "constructor" ||
      key === "length" ||
      key === "name" ||
      key === "arguments" ||
      key === "caller" ||
      key === "stack"
    );
  };

  var processObject = function (label, obj) {
    if (obj === null || obj === undefined) return;
    if (typeof obj !== "object" && typeof obj !== "function") return;
    if (!firstSight(obj)) return;
    var keys;
    try {
      keys = ownKeys(obj);
    } catch (e) {
      return;
    }
    for (var i = 0; i < keys.length; i++) {
      var key = keys[i];
      if (skipKey(key)) continue;
      var desc;
      try {
        desc = gopd(obj, key);
      } catch (e) {
        continue;
      }
      if (!desc) continue;
      var name = label + "." + keyName(key);
      try {
        if (typeof desc.value === "function") {
          defineProperty(obj, key, {
            value: wrapFn(name, desc.value),
            writable: desc.writable,
            enumerable: desc.enumerable,
            configurable: desc.configurable,
          });
        } else if (typeof desc.get === "function" || typeof desc.set === "function") {
          var next = { enumerable: desc.enumerable, configurable: desc.configurable };
          if (typeof desc.get === "function") next.get = wrapFn(name + "(get)", desc.get);
          if (typeof desc.set === "function") next.set = wrapFn(name + "(set)", desc.set);
          defineProperty(obj, key, next);
        }
      } catch (e) {}
    }
  };

  var processProtoChain = function (label, proto) {
    var current = proto;
    var depth = 0;
    while (current && depth < 10) {
      if (current === ObjectProto) {
        processObject("Object.prototype", current);
        break;
      }
      var owner = "";
      try {
        var ctor = gopd(current, "constructor");
        if (ctor && typeof ctor.value === "function" && typeof ctor.value.name === "string") {
          owner = ctor.value.name;
        }
      } catch (e) {}
      processObject(owner ? owner + ".prototype" : label + ".prototype^" + depth, current);
      try {
        current = getPrototypeOf(current);
      } catch (e) {
        break;
      }
      depth++;
    }
  };

  var processConstructor = function (name, fn) {
    if (typeof fn !== "function") return;
    processObject(name, fn);
    var proto;
    try {
      proto = fn.prototype;
    } catch (e) {
      return;
    }
    if (proto && (typeof proto === "object" || typeof proto === "function")) {
      processProtoChain(name, proto);
    }
  };

  // Build iterator instances before any built-in is replaced.
  var iteratorProtos = [];
  var addIterator = function (make) {
    try {
      var it = make();
      if (it && typeof it.next === "function") {
        var proto = getPrototypeOf(it);
        if (proto) apply(push, iteratorProtos, [proto]);
      }
    } catch (e) {}
  };
  addIterator(function () {
    return [][Symbol.iterator]();
  });
  addIterator(function () {
    return ""[Symbol.iterator]();
  });
  addIterator(function () {
    return new Map().entries();
  });
  addIterator(function () {
    return new Set().values();
  });
  addIterator(function () {
    return (function* () {})();
  });
  addIterator(function () {
    return new Uint8Array(1).values();
  });
  addIterator(function () {
    return new URLSearchParams("a=1").entries();
  });
  if (typeof Headers === "function") {
    addIterator(function () {
      return new Headers().entries();
    });
  }
  if (typeof FormData === "function") {
    addIterator(function () {
      return new FormData().entries();
    });
  }
  if (typeof document !== "undefined") {
    addIterator(function () {
      return document.querySelectorAll("body")[Symbol.iterator]();
    });
  }

  var globalNames = ownKeys(G);
  for (var gi = 0; gi < globalNames.length; gi++) {
    var gkey = globalNames[gi];
    if (typeof gkey === "symbol") continue;
    if (gkey === "eval") continue;
    var gdesc;
    try {
      gdesc = gopd(G, gkey);
    } catch (e) {
      continue;
    }
    if (!gdesc) continue;
    if (typeof gdesc.value === "function") {
      var original = gdesc.value;
      var wrapped = wrapFn("window." + gkey, original);
      try {
        defineProperty(G, gkey, {
          value: wrapped,
          writable: gdesc.writable,
          enumerable: gdesc.enumerable,
          configurable: gdesc.configurable,
        });
      } catch (e) {
        continue;
      }
      processConstructor(gkey, original);
    } else if (gdesc.value && typeof gdesc.value === "object") {
      processObject(gkey, gdesc.value);
    } else if (typeof gdesc.get === "function" || typeof gdesc.set === "function") {
      try {
        var accessor = { enumerable: gdesc.enumerable, configurable: gdesc.configurable };
        if (typeof gdesc.get === "function") {
          accessor.get = wrapFn("window." + gkey + "(get)", gdesc.get);
        }
        if (typeof gdesc.set === "function") {
          accessor.set = wrapFn("window." + gkey + "(set)", gdesc.set);
        }
        defineProperty(G, gkey, accessor);
      } catch (e) {}
    }
  }

  if (typeof document !== "undefined") {
    processProtoChain("Document", getPrototypeOf(document));
  }
  if (typeof navigator !== "undefined") {
    processProtoChain("Navigator", getPrototypeOf(navigator));
  }
  processProtoChain("Window", getPrototypeOf(G));
  for (var ii = 0; ii < iteratorProtos.length; ii++) {
    processProtoChain("Iterator", iteratorProtos[ii]);
  }

  var hostileNames = ["then", "get", "value", "done", "toJSON"];
  for (var hi = 0; hi < hostileNames.length; hi++) {
    (function (prop) {
      var existing = gopd(ObjectProto, prop);
      if (existing && (typeof existing.get === "function" || typeof existing.set === "function")) {
        return;
      }
      try {
        defineProperty(ObjectProto, prop, {
          get: function () {
            record("Object.prototype." + prop + "(get)");
            return undefined;
          },
          set: function () {
            record("Object.prototype." + prop + "(set)");
          },
          enumerable: false,
          configurable: true,
        });
      } catch (e) {}
    })(hostileNames[hi]);
  }

  G.__hostileTake = function () {
    taking = true;
    return stringify({ counts: counts, samples: samples });
  };

  var runWorkload = function () {
    var pending = 0;
    var finish = function () {
      pending--;
      if (pending === 0) {
        G.__hostileDone = true;
        console.log("HOSTILE_DONE");
      }
    };
    var begin = function () {
      pending++;
      return finish;
    };

    var fetchDone = begin();
    fetch("/__fixtures/module-registry-config.json").then(
      function (r) {
        return r.text();
      },
    ).then(
      function (t) {
        G.__fetchText = t.length;
        fetchDone();
      },
      function () {
        fetchDone();
      },
    );

    var xhrDone = begin();
    var xhr = new XMLHttpRequest();
    xhr.open("GET", "/__fixtures/module-registry-config.json");
    xhr.onload = function () {
      G.__xhrStatus = xhr.status;
      xhrDone();
    };
    xhr.onerror = function () {
      xhrDone();
    };
    xhr.send();

    var scriptDone = begin();
    var dyn = document.createElement("script");
    dyn.src = "/__fixtures/hostile-builtins-support.js?dynamic=1";
    dyn.onload = function () {
      scriptDone();
    };
    dyn.onerror = function () {
      scriptDone();
    };
    document.head.appendChild(dyn);

    var imgDone = begin();
    var im = new Image();
    im.onload = function () {
      G.__imgWidth = im.naturalWidth;
      imgDone();
    };
    im.onerror = function () {
      imgDone();
    };
    im.src = "/__fixtures/tiny.png?dynamic=1";

    var loadDone = begin();
    if (document.readyState === "complete") loadDone();
    else {
      window.addEventListener(
        "load",
        function () {
          loadDone();
        },
        { once: true },
      );
    }

    var streamDone = begin();
    (function () {
      var encoder = new TextEncoder();
      var decoder = new TextDecoder();
      var rs = new ReadableStream({
        start: function (c) {
          c.enqueue(encoder.encode("stream"));
          c.close();
        },
      });
      var reader = rs.getReader();
      var text = "";
      var pump = function () {
        reader.read().then(
          function (step) {
            if (step.done) {
              G.__streamText = text;
              streamDone();
              return;
            }
            text += decoder.decode(step.value);
            pump();
          },
          function () {
            streamDone();
          },
        );
      };
      pump();
    })();

    var timerDone = begin();
    var ticks = 0;
    var iv = setInterval(function () {
      ticks++;
      if (ticks >= 2) {
        clearInterval(iv);
        timerDone();
      }
    }, 10);

    var timeoutDone = begin();
    setTimeout(function () {
      timeoutDone();
    }, 30);

    var rafDone = begin();
    requestAnimationFrame(function () {
      rafDone();
    });

    var microDone = begin();
    queueMicrotask(function () {
      microDone();
    });

    var promiseDone = begin();
    (async function () {
      var a = await Promise.resolve(1);
      var b = await Promise.all([Promise.resolve(2), 3]);
      G.__promiseSum = a + b[0] + b[1];
      promiseDone();
    })();

    var frameDone = begin();
    var frame = document.createElement("iframe");
    frame.id = "frame";
    var frameTimer = setTimeout(function () {
      frameDone();
    }, 4000);
    frame.onload = function () {
      clearTimeout(frameTimer);
      try {
        G.__frameTitle = frame.contentDocument.title;
        frame.contentWindow.postMessage("to-frame", "*");
      } catch (e) {
        G.__frameTitle = "error";
      }
      frameDone();
    };
    frame.src = "/__fixtures/hostile-builtins-frame.html";
    document.body.appendChild(frame);

    var messageDone = begin();
    var onMessage = function (ev) {
      if (ev.data && ev.data.hostile === "self") {
        window.removeEventListener("message", onMessage);
        messageDone();
      }
    };
    window.addEventListener("message", onMessage);
    window.postMessage({ hostile: "self" }, "*");

    var channelDone = begin();
    var channel = new MessageChannel();
    channel.port1.onmessage = function (ev) {
      G.__channelData = ev.data;
      channel.port1.close();
      channel.port2.close();
      channelDone();
    };
    channel.port2.postMessage("channel");

    var eventDone = begin();
    var target = new EventTarget();
    var hits = 0;
    var onPing = function () {
      hits++;
    };
    target.addEventListener("ping", onPing);
    target.dispatchEvent(new CustomEvent("ping", { detail: 1 }));
    target.removeEventListener("ping", onPing);
    target.dispatchEvent(new CustomEvent("ping"));
    var out = document.getElementById("out");
    out.addEventListener("custom", onPing);
    out.dispatchEvent(new Event("custom"));
    out.removeEventListener("custom", onPing);
    G.__eventHits = hits;
    eventDone();

    var ceSeen = null;
    class HostileElement extends HTMLElement {
      connectedCallback() {
        ceSeen = this.tagName;
      }
    }
    customElements.define("hostile-element", HostileElement);
    var ce = document.createElement("hostile-element");
    ce.textContent = "ce";
    document.body.appendChild(ce);
    G.__customElement = ceSeen;

    var styleEl = document.createElement("style");
    styleEl.textContent = "#out { letter-spacing: 1px; }";
    document.head.appendChild(styleEl);

    var form = document.getElementById("form");
    var field = form.elements.namedItem("field");
    field.value = "typed";
    var submitted = false;
    form.addEventListener("submit", function (e) {
      e.preventDefault();
      submitted = true;
    });
    document.getElementById("submit").click();
    G.__formValue = field.value;
    G.__submitted = submitted;

    var list = document.createElement("ul");
    for (var i = 0; i < 3; i++) {
      var li = document.createElement("li");
      li.textContent = "item" + StringCtor(i);
      li.setAttribute("data-i", StringCtor(i));
      list.appendChild(li);
    }
    document.body.appendChild(list);
    var first = document.querySelector("li[data-i='0']");
    first.classList.add("seen");
    first.style.color = "red";
    G.__domText = first.textContent;
    G.__supportCount = G.__supportLoaded;

    document.getElementById("btn").addEventListener("click", function () {
      var c = document.getElementById("clicks");
      c.textContent = StringCtor(Number(c.textContent) + 1);
    });
  };

  document.addEventListener("DOMContentLoaded", runWorkload);
})();
