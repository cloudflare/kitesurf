// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Live linear-memory hot-swap: a live realm keeps its JS heap and DOM, and runs Gale code.
// `node packages/gale-bench/cases/hotswap.mjs` exits with an error on any V8 difference or miss.

import fs from "node:fs";
import vm from "node:vm";

import {
  ALL_FUNCTIONS,
  ALL_LAZY,
  buildOf,
  DEFAULT_BITS,
  Engine,
  NEVER_LAZY,
  RANDOM_FALLBACKS,
} from "../lib/engine.mjs";
import { enginePath } from "../lib/files.mjs";

const bytes = fs.readFileSync(enginePath());
const module = new WebAssembly.Module(bytes);
const build = buildOf(bytes);
const BITS = DEFAULT_BITS | ALL_FUNCTIONS;
const STRESS_BITS = BITS | RANDOM_FALLBACKS;

const problems = [];
const swaps = [];

function check(ok, message) {
  if (ok) return;
  problems.push(message);
  console.error(`FAIL: ${message}`);
}

function v8Run(context, sources) {
  if (!context) context = vm.createContext({}, { microtaskMode: "afterEvaluate" });
  return sources.map((source) => String(vm.runInContext(source, context)));
}

function startEngine({ learn = false, lazy = ALL_LAZY } = {}) {
  const engine = new Engine(module, {}, build);
  engine.page();
  engine.realm({ learn, lazy });
  return engine;
}

function swapLive(engine, bits, stress, label) {
  const swapped = engine.hotSwap(bits, stress);
  swaps.push({
    label,
    copiedBytes: swapped.copiedBytes,
    totalBytes: swapped.totalBytes,
    swapMs: swapped.swapMs,
  });
  check(swapped.engine !== engine, `${label}: hotSwap kept the old engine`);
  check(swapped.engine.refused === null, `${label}: refused: ${swapped.engine.refused}`);
  check(swapped.code.entries > 0, `${label}: compiled no entry points`);
  check(swapped.code.module instanceof WebAssembly.Module, `${label}: no code module`);
  check(
    swapped.copiedBytes > 0 && swapped.copiedBytes <= swapped.totalBytes,
    `${label}: copied ${swapped.copiedBytes} of ${swapped.totalBytes} bytes`,
  );
  return swapped;
}

let enteredTotal = 0;

function enteredOf(engine) {
  const match = /entered (\d+)/.exec(engine.stats());
  const entered = match ? Number(match[1]) : 0;
  enteredTotal = Math.max(enteredTotal, entered);
  return entered;
}

function scenario1(lazy, label, want) {
  const engine = startEngine({ lazy });
  engine.x.gale_learn();
  const setup = engine.eval(S1_SETUP);
  check(setup === want[0], `${label} setup differs:\n  got  ${setup}\n  want ${want[0]}`);
  const swapped = swapLive(engine, BITS, 0, label);
  const post = swapped.engine.eval(S1_POST);
  check(post === want[1], `${label} post differs:\n  got  ${post}\n  want ${want[1]}`);
  const entered = enteredOf(swapped.engine);
  check(entered > 0, `${label}: no compiled code ran (${swapped.engine.stats()})`);
}

function scenario2(want) {
  const engine = startEngine();
  engine.eval(DOM_BOOT);
  engine.x.gale_learn();
  const setup = engine.eval(S2_SETUP);
  check(setup === want[0], `scene 2 setup differs:\n  got  ${setup}\n  want ${want[0]}`);
  const swapped = swapLive(engine, BITS, 0, "scene 2 DOM");
  const post = swapped.engine.eval(S2_POST);
  check(post === want[1], `scene 2 post differs:\n  got  ${post}\n  want ${want[1]}`);
  const entered = enteredOf(swapped.engine);
  check(entered > 0, `scene 2: no compiled code ran (${swapped.engine.stats()})`);
}

function scenario3(want) {
  const engine = startEngine();
  engine.x.gale_learn();
  const setup = engine.eval(S3_SETUP);
  check(setup === want[0], `scene 3 setup differs:\n  got  ${setup}\n  want ${want[0]}`);
  const swapped = swapLive(engine, BITS, 0, "scene 3 eval/new Function");
  const live = swapped.engine;
  const beforeNew = enteredOf(live);
  const madeOut = live.eval("made(2500)");
  const afterNew = enteredOf(live);
  check(madeOut === want[1], `scene 3 made differs:\n  got  ${madeOut}\n  want ${want[1]}`);
  check(afterNew > beforeNew, "scene 3: new Function did not run compiled");
  const beforeEval = enteredOf(live);
  const evalOut = live.eval("viaEval(2500)");
  const afterEval = enteredOf(live);
  check(evalOut === want[2], `scene 3 eval differs:\n  got  ${evalOut}\n  want ${want[2]}`);
  check(afterEval > beforeEval, "scene 3: eval function did not run compiled");
  const post = live.eval(S3_POST);
  check(post === want[3], `scene 3 post differs:\n  got  ${post}\n  want ${want[3]}`);
  check(enteredOf(live) > beforeNew, "scene 3: compiled code did not run after swap");
}

function scenario4(want) {
  const engine0 = startEngine();
  engine0.x.gale_learn();
  const setup = engine0.eval(S4_SETUP);
  check(setup === want[0], `scene 4 setup differs:\n  got  ${setup}\n  want ${want[0]}`);
  const hot1 = swapLive(engine0, BITS, 0, "scene 4 hot1");
  const live1 = hot1.engine;
  const post1 = live1.eval(S4_POST1);
  check(post1 === want[1], `scene 4 post1 differs:\n  got  ${post1}\n  want ${want[1]}`);
  check(enteredOf(live1) > 0, "scene 4: hot1 compiled code did not run");
  live1.x.gale_learn();
  const learn = live1.eval(S4_LEARN);
  check(learn === want[2], `scene 4 learn differs:\n  got  ${learn}\n  want ${want[2]}`);
  const hot2 = swapLive(live1, BITS, 0, "scene 4 hot2");
  const live2 = hot2.engine;
  const beforeFresh = enteredOf(live2);
  const freshOut = live2.eval("fresh(250)");
  const afterFresh = enteredOf(live2);
  check(freshOut === want[3], `scene 4 fresh differs:\n  got  ${freshOut}\n  want ${want[3]}`);
  check(afterFresh > beforeFresh, "scene 4: new function did not run compiled after hot2");
  const post2 = live2.eval(S4_POST2);
  check(post2 === want[4], `scene 4 post2 differs:\n  got  ${post2}\n  want ${want[4]}`);
  check(enteredOf(live2) > afterFresh, "scene 4: old functions did not run compiled after hot2");
}

function scenario5(want) {
  for (const stress of [1, 2]) {
    const engine = startEngine();
    engine.x.gale_learn();
    const setup = engine.eval(S1_SETUP);
    check(setup === want[0], `scene 5 seed ${stress} setup: ${setup}`);
    const swapped = swapLive(engine, STRESS_BITS, stress, `scene 5 seed ${stress}`);
    const post = swapped.engine.eval(S1_POST);
    check(
      post === want[1],
      `scene 5 seed ${stress} post differs:\n  got  ${post}\n  want ${want[1]}`,
    );
    const entered = enteredOf(swapped.engine);
    check(entered > 0, `scene 5 seed ${stress}: no compiled code ran`);
  }
}

function measureHot(engine) {
  const timed = (n) => {
    const start = performance.now();
    const value = engine.eval(`hot(${n})`);
    return { value, ms: performance.now() - start };
  };
  timed(10);
  const times = [];
  let value = "";
  for (let i = 0; i < 5; i++) {
    const run = timed(20000);
    value = run.value;
    times.push(run.ms);
  }
  times.sort((a, b) => a - b);
  return { value, ms: times[2] };
}

function benchmark(want) {
  const wind = startEngine();
  const windSetup = wind.eval(BENCH_SETUP);
  check(windSetup === want[0], `benchmark wind setup: ${windSetup}`);
  const windRun = measureHot(wind);
  const engine = startEngine();
  engine.x.gale_learn();
  const setup = engine.eval(BENCH_SETUP);
  check(setup === want[0], `benchmark live setup: ${setup}`);
  const swapped = swapLive(engine, BITS, 0, "benchmark");
  const galeRun = measureHot(swapped.engine);
  check(windRun.value === want[1], `benchmark wind: ${windRun.value} != ${want[1]}`);
  check(galeRun.value === want[1], `benchmark Gale: ${galeRun.value} != ${want[1]}`);
  return { windMs: windRun.ms, galeMs: galeRun.ms };
}

function mockDocument() {
  class Node {
    constructor(type) {
      this.nodeType = type;
      this.childNodes = [];
      this.parentNode = null;
    }
    get firstChild() {
      return this.childNodes[0] ?? null;
    }
    get lastChild() {
      return this.childNodes[this.childNodes.length - 1] ?? null;
    }
    get nextSibling() {
      const siblings = this.parentNode?.childNodes;
      if (!siblings) return null;
      const i = siblings.indexOf(this);
      return i >= 0 && i + 1 < siblings.length ? siblings[i + 1] : null;
    }
    appendChild(child) {
      if (child.parentNode) child.parentNode.removeChild(child);
      child.parentNode = this;
      this.childNodes.push(child);
      return child;
    }
    removeChild(child) {
      const i = this.childNodes.indexOf(child);
      if (i < 0) throw new Error("NotFoundError");
      this.childNodes.splice(i, 1);
      child.parentNode = null;
      return child;
    }
    get textContent() {
      return this.childNodes.map((child) => child.textContent).join("");
    }
    set textContent(value) {
      for (const child of this.childNodes) child.parentNode = null;
      this.childNodes = [];
      if (value !== "" && value !== null && value !== undefined) {
        this.appendChild(new Text(String(value)));
      }
    }
  }
  class Text extends Node {
    constructor(data) {
      super(3);
      this.data = data;
    }
    get textContent() {
      return this.data;
    }
    set textContent(value) {
      this.data = String(value);
    }
  }
  class Element extends Node {
    constructor(name) {
      super(1);
      this.localName = String(name).toLowerCase();
      this.tagName = String(name).toUpperCase();
      this.attrs = new Map();
    }
    setAttribute(name, value) {
      this.attrs.set(String(name).toLowerCase(), String(value));
    }
    getAttribute(name) {
      const value = this.attrs.get(String(name).toLowerCase());
      return value === undefined ? null : value;
    }
    hasAttribute(name) {
      return this.attrs.has(String(name).toLowerCase());
    }
    removeAttribute(name) {
      this.attrs.delete(String(name).toLowerCase());
    }
  }
  class Document extends Node {
    constructor() {
      super(9);
      const html = new Element("html");
      const body = new Element("body");
      html.appendChild(body);
      this.appendChild(html);
      this.documentElement = html;
      this.body = body;
    }
    createElement(name) {
      return new Element(name);
    }
    createTextNode(data) {
      return new Text(String(data));
    }
    querySelector(selector) {
      const want = String(selector).toLowerCase();
      const walk = (node) => {
        if (node.nodeType === 1 && node.localName === want) return node;
        for (const child of node.childNodes) {
          const found = walk(child);
          if (found) return found;
        }
        return null;
      };
      return walk(this);
    }
    getElementById(id) {
      const want = String(id);
      const walk = (node) => {
        if (node.nodeType === 1 && node.getAttribute("id") === want) return node;
        for (const child of node.childNodes) {
          const found = walk(child);
          if (found) return found;
        }
        return null;
      };
      return walk(this);
    }
  }
  return new Document();
}

const S1_SETUP = `
  var makeCounter = function (tag) {
    var n = 0, history = [];
    return {
      bump: function (d) { n += d; history.push(tag + ":" + n); return n; },
      read: function () { return n + "/" + history.length; },
      history: history,
    };
  };
  var c1 = makeCounter("a"), c2 = makeCounter("b");
  var table = new Map();
  var seen = new Set();
  var list = [];
  function step(i) {
    var v = c1.bump(i % 5) + c2.bump((i % 3) - 1);
    table.set("k" + (i % 7), v);
    seen.add(v);
    list.push(v);
    if (list.length > 32) list.shift();
    return v;
  }
  function summary(x) {
    var t = 0;
    for (var i = 0; i < list.length; i++) t += list[i];
    return [x, c1.read(), c2.read(), table.get("k3"), seen.size, t, list.length].join("|");
  }
  for (var i = 0; i < 300; i++) step(i);
  summary(0);
`;

const S1_POST = `
  var out = [];
  for (var j = 300; j < 420; j++) step(j);
  out.push(summary(1));
  out.push(c1.bump(9), c2.bump(-2));
  out.push(summary(2));
  var keys = [];
  table.forEach(function (v, k) { keys.push(k + "=" + v); });
  out.push(keys.join(","));
  out.push(seen.size, list.length, list.join(","));
  out.push(c1.history.slice(-3).join(";"), c2.history.slice(-3).join(";"));
  out.push(JSON.stringify([Array.from(seen).length, c1.read(), c2.read()]));
  out.join("|");
`;

const DOM_BOOT = `
  (function () {
    var D = __dom;
    function method(C, name, fn) {
      Object.defineProperty(C.prototype, name, {
        configurable: true, enumerable: true, writable: true, value: fn,
      });
    }
    function getter(C, name, get, set) {
      Object.defineProperty(C.prototype, name, {
        configurable: true, enumerable: true, get: get, set: set,
      });
    }
    class Node {}
    getter(Node, "nodeType", D.dom_node_type);
    getter(Node, "nodeName", D.dom_node_name);
    getter(Node, "textContent", D.dom_get_text_content, D.dom_set_text_content);
    getter(Node, "parentNode", D.dom_parent);
    getter(Node, "firstChild", D.dom_first);
    getter(Node, "lastChild", D.dom_last);
    getter(Node, "nextSibling", D.dom_next);
    getter(Node, "previousSibling", D.dom_prev);
    method(Node, "appendChild", D.dom_append);
    method(Node, "insertBefore", D.dom_insert_before);
    method(Node, "removeChild", D.dom_remove_child);
    class Text extends Node {}
    class Element extends Node {}
    getter(Element, "localName", D.dom_local_name);
    getter(Element, "tagName", D.dom_node_name);
    method(Element, "setAttribute", D.dom_set_attribute);
    method(Element, "getAttribute", D.dom_get_attribute);
    method(Element, "hasAttribute", D.dom_has_attribute);
    method(Element, "removeAttribute", D.dom_remove_attribute);
    class Document extends Node {}
    method(Document, "createElement", D.dom_create_element);
    method(Document, "createTextNode", D.dom_create_text);
    method(Document, "getElementById", D.dom_get_element_by_id);
    method(Document, "querySelector", D.dom_query_selector);
    D.dom_set_proto("#element", Element.prototype);
    D.dom_set_proto("#text", Text.prototype);
    D.dom_set_proto("#document", Document.prototype);
    globalThis.document = D.dom_document();
  })();
`;

const S2_SETUP = `
  var body = document.querySelector("body");
  var root = document.createElement("section");
  root.setAttribute("id", "live-root");
  root.setAttribute("data-count", "0");
  body.appendChild(root);
  var label = document.createElement("span");
  label.setAttribute("id", "lbl");
  label.setAttribute("class", "tag");
  label.textContent = "items:";
  root.appendChild(label);
  var nodes = [];
  function addItem(i) {
    var el = document.createElement("p");
    el.setAttribute("id", "n" + i);
    el.setAttribute("data-i", String(i));
    el.textContent = "item " + i;
    root.appendChild(el);
    nodes.push(el);
    if (nodes.length > 8) root.removeChild(nodes.shift());
    root.setAttribute("data-count", String(i + 1));
    return el;
  }
  function describe(el) {
    return el.tagName + ":" + (el.getAttribute("data-i") || "") + ":" + el.textContent;
  }
  function treeOut() {
    var out = [];
    for (var c = root.firstChild; c; c = c.nextSibling) out.push(describe(c));
    return out.join(";");
  }
  for (var i = 0; i < 40; i++) addItem(i);
  treeOut();
`;

const S2_POST = `
  var held = nodes[0];
  held.setAttribute("data-held", "1");
  held.textContent = "held:" + held.textContent;
  var found = document.getElementById(held.getAttribute("id"));
  var labelAgain = document.getElementById("lbl");
  label.setAttribute("data-live", "yes");
  label.textContent = label.textContent + " done";
  var before = [
    nodes.length, found === held, labelAgain === label, held.textContent,
    root.getAttribute("data-count"),
  ].join(",");
  var tail = [];
  for (var i = 40; i < 60; i++) tail.push(addItem(i));
  var rootAgain = document.getElementById("live-root");
  var after = [
    rootAgain === root, nodes.length, treeOut(), label.textContent,
    label.getAttribute("data-live"), root.getAttribute("data-count"),
  ].join(",");
  before + "|" + tail.slice(-2).map(describe).join(";") + "|" + after;
`;

const S3_SETUP = `
  var made = new Function(
    "n", "let s = 0; for (let i = 0; i < n; i++) s += (i * 3) ^ (i >> 1); return s;"
  );
  var viaEval = eval(
    "(function (n) { let t = 0; for (let i = 0; i < n; i++) t = (t + (i ^ 7)) | 0; return t; })"
  );
  function callBoth(n) { return made(n) + ":" + viaEval(n); }
  for (var k = 0; k < 40; k++) callBoth(k);
  callBoth(120);
`;

const S3_POST = `
  var out = [];
  var ns = [1, 10, 100, 1000, 5000];
  for (var i = 0; i < ns.length; i++) out.push(callBoth(ns[i]));
  out.push(made(2500), viaEval(2500));
  out.join("|");
`;

const S4_SETUP = `
  var makeBox = function (start) {
    var total = start;
    return {
      add: function (n) { total += n; return total; },
      get: function () { return total; },
    };
  };
  var box = makeBox(10);
  function fold(list) {
    var s = 0;
    for (var i = 0; i < list.length; i++) s += box.add(list[i]);
    return s + box.get();
  }
  for (var i = 0; i < 120; i++) fold([i % 5, 1, i % 7]);
  fold([1, 2, 3]);
`;

const S4_POST1 = `
  var extraState = { tag: "first", values: [1, 2, 3] };
  function scaled(n) { return n * 2 + extraState.values.length; }
  var kept = [];
  for (var j = 0; j < 40; j++) kept.push(scaled(j) + fold([j % 3]));
  kept.push(box.add(5), box.get(), fold([4, 5]));
  kept.join(",");
`;

const S4_LEARN = `
  var fresh = new Function(
    "n", "var t = 0; for (var i = 0; i < n; i++) t += (i * 5) ^ (i >> 2); return t;"
  );
  var learnedOut = [];
  for (var k = 0; k < 30; k++) learnedOut.push(fresh(k) + fold([k % 4]) + scaled(k));
  learnedOut.push(box.add(7), box.get(), kept.length, extraState.tag);
  learnedOut.join(",");
`;

const S4_POST2 = `
  var final = [];
  for (var m = 0; m < 25; m++) final.push(fold([m % 3, m % 5]) + scaled(m) + fresh(m + 1));
  final.push(box.add(-3), box.get(), extraState.values.join("/"), kept.slice(-3).join(";"));
  final.push(extraState.tag, kept.length, learnedOut.length);
  final.join(",");
`;

const BENCH_SETUP = `
  function hot(n) {
    var s = 0;
    for (var i = 0; i < n; i++) s += (i * 3) ^ (i >> 1);
    return s;
  }
  hot(10);
`;

const want1 = v8Run(null, [S1_SETUP, S1_POST]);
scenario1(ALL_LAZY, "scene 1 all lazy", want1);
scenario1(NEVER_LAZY, "scene 1 never lazy", want1);

const mock = mockDocument();
const want2 = v8Run(
  vm.createContext({ document: mock }, { microtaskMode: "afterEvaluate" }),
  [S2_SETUP, S2_POST],
);
scenario2(want2);

const want3 = v8Run(null, [S3_SETUP, "made(2500)", "viaEval(2500)", S3_POST]);
scenario3(want3);

const want4 = v8Run(null, [S4_SETUP, S4_POST1, S4_LEARN, "fresh(250)", S4_POST2]);
scenario4(want4);

scenario5(want1);

const wantBench = v8Run(null, [BENCH_SETUP, "hot(20000)"]);
const speed = benchmark(wantBench);

const copiedMB = swaps.reduce((sum, s) => sum + s.copiedBytes, 0) / 1048576;
const totalMB = swaps.reduce((sum, s) => sum + s.totalBytes, 0) / 1048576;
const times = swaps.map((s) => s.swapMs).sort((a, b) => a - b);
const medianMs = times[Math.floor(times.length / 2)] ?? 0;
const speedup = speed.galeMs > 0 ? speed.windMs / speed.galeMs : Infinity;
console.log(
  `hot-swap summary: ${swaps.length} live swaps, copied ${copiedMB.toFixed(2)} of ` +
    `${totalMB.toFixed(2)} MiB, median swap ${medianMs.toFixed(2)} ms, ` +
    `entered ${enteredTotal}, speedup vs Wind ${speedup.toFixed(1)}x ` +
    `(${speed.windMs.toFixed(2)} -> ${speed.galeMs.toFixed(2)} ms)`,
);
if (problems.length > 0) {
  console.error(`${problems.length} problem${problems.length === 1 ? "" : "s"}`);
  process.exit(1);
}
console.log("ok: live hot-swap parity and state checks passed");
