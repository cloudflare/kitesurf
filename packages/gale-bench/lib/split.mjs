// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Splits the time of one step by what the engine was doing, from samples of the running thread.
// The engine's Wasm keeps its function names, which carry the Rust module path.

import inspector from "node:inspector";

const SAMPLE_US = 100;

/** What each part of the split means. The order is the order of the report. */
export const PARTS = {
  parse: "parsing whole scripts",
  reparse: "parsing functions again at their first call",
  bytecode: "compiling bytecode",
  stored: "loading stored functions",
  interpreted: "interpreting, with its property lookups and calls",
  compiled: "compiled functions",
  helpers: "helpers that compiled functions call",
  builtins: "built-in functions of JavaScript",
  regexp: "regular expressions",
  gc: "garbage collection of the page",
  dom: "the DOM: HTML and CSS parsing, nodes, selectors, style marking",
  link: "linking compiled code to the page",
  other: "the rest of the engine: strings, allocation, start of the realm",
  js: "scripts in V8",
  v8: "V8 itself: compiling our Wasm or the page's scripts, its own collector",
  host: "the benchmark's own code",
};

// Rust paths in mangled names: each part after its length. The first match from the innermost
// frame outwards decides.
const RULES = [
  ["gc", /4wind2gc|collect_garbage|sweep|h_gc/],
  ["link", /gale_link|gale_resolve|gale_bind/],
  ["regexp", /6regexp|7regress/],
  ["parse", /4wind6parser/],
  ["stored", /4wind6stored/],
  ["bytecode", /4wind8compiler/],
  ["dom", /9wave_dom|5style|8html5ever|9cssparser|9selectors|wind_dom|3dom|dom_|\bd_\w+|\bpage$/],
  ["compiled", /^(js|enter):/],
  ["helpers", /^h_/],
  ["builtins", /4wind8builtins/],
  ["interpreted", /run_words|run_u32/],
  ["link", /^gale_/],
];

// Wind parses a script to find its functions, and most functions once more when they are called.
const FIRST_CALL = /10lazy_store\d+compile_lazy|exec_lazy_compile/;

const HOST = /^file:|^node:/;

function below(id, nodes, parents, pattern) {
  for (let at = id; at; at = parents.get(at)) {
    if (pattern.test(nodes.get(at).callFrame.functionName)) return true;
  }
  return false;
}

function partOf(id, nodes, parents) {
  let engine = false;
  for (let at = id; at; at = parents.get(at)) {
    const { functionName: name, url } = nodes.get(at).callFrame;
    if (name === "(garbage collector)" || name === "(program)") return "v8";
    // Very deep stacks are cut off, so a frame of the engine can have no caller.
    if (name === "(root)") return engine ? "other" : "host";
    if (url.startsWith("wasm:") || url === "") {
      engine ||= /^_R|^js_|^d_|^gale/.test(name);
      const rule = RULES.find(([, pattern]) => pattern.test(name));
      if (rule?.[0] === "parse" && below(at, nodes, parents, FIRST_CALL)) return "reparse";
      if (rule) return rule[0];
    } else if (HOST.test(url)) {
      return engine ? "other" : "host";
    } else {
      return "js";
    }
  }
  return "other";
}

export class Sampler {
  constructor() {
    this.session = new inspector.Session();
    this.session.connect();
    this.post("Profiler.enable");
    this.post("Profiler.setSamplingInterval", { interval: SAMPLE_US });
  }

  /** @returns {any} */
  post(method, params) {
    let answer;
    this.session.post(method, params, (error, result) => {
      if (error) throw new Error(`${method}: ${error.message}`);
      answer = result;
    });
    return answer;
  }

  /** @returns {void} */
  start() {
    this.post("Profiler.start");
  }

  /**
   * Milliseconds per part, and the functions that took most of their own time.
   * @returns {{parts: Record<string, number>, functions: [string, number][]}}
   */
  stop() {
    const { profile } = this.post("Profiler.stop");
    const nodes = new Map(profile.nodes.map((node) => [node.id, node]));
    const parents = new Map();
    for (const { id, children } of profile.nodes) {
      for (const child of children ?? []) parents.set(child, id);
    }
    const own = new Map();
    profile.samples.forEach((id, i) => {
      if (nodes.get(id).callFrame.functionName === "(idle)") return;
      own.set(id, (own.get(id) ?? 0) + (profile.timeDeltas[i + 1] ?? 0) / 1000);
    });
    const parts = {};
    const functions = {};
    for (const [id, ms] of own) {
      const part = partOf(id, nodes, parents);
      parts[part] = (parts[part] ?? 0) + ms;
      const key = `${part} ${nodes.get(id).callFrame.functionName}`;
      functions[key] = (functions[key] ?? 0) + ms;
    }
    const top = Object.entries(functions).sort((a, b) => b[1] - a[1]);
    return { parts, functions: top.slice(0, 60) };
  }
}
