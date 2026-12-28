// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Loads one page on the engine, with its scripts in Wind or in V8. The same code runs in Node and
// in workerd. There is no layout and no paint, and no request leaves `fetcher`.

import { Engine, PageError } from "./engine.mjs";

const encoder = new TextEncoder();
const decoder = new TextDecoder();
const NativeURL = URL;
const clock = performance.now.bind(performance);
const later = setTimeout;
const randomBytes = crypto.getRandomValues.bind(crypto);

const WIND_GLOBALS = `globalThis.__host = __dom.dom_host; globalThis.__hook = __dom.dom_hook;
globalThis.__perf = __dom.dom_perf; globalThis.__tick = __dom.dom_tick;
globalThis.__parseURL = __dom.dom_url; globalThis.__byId = __dom.dom_get_element_by_id;`;
const USER_AGENT =
  "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 " +
  "(KHTML, like Gecko) Chrome/146.0.0.0 Safari/537.36";
// Long promise chains need several rounds.
const MICROTASK_ROUNDS = 24;
const TURN_MS = 4;
const TICK_MS = 0.01;
const FIRST_DAY = Date.UTC(2026, 0, 1);

function randomFrom(seed) {
  let state = seed;
  return () => {
    state = (Math.imul(state ^ (state >>> 15), 2246822519) + 0x9e3779b9) | 0;
    return ((state ^ (state >>> 13)) >>> 0) / 2 ** 32;
  };
}

// `options`: `kind` ("wind" or "v8"), `module`, `env` ({ base, dom, page } sources), `url`,
// `fetcher(url, init)` resolving to { status, headers, text }, `run(name, source)` for V8, and
// `build`, `learn`, `code`, `stress` for Wind. `until` is an expression: once it is true, nothing
// more runs.

// With `virtual`, every look at the clock takes the same time, waiting takes none, and random
// numbers come from a seed. A page that divides its work by the clock then does the same in every
// engine.
export class Page {
  constructor(options) {
    this.options = options;
    this.url = options.url ?? "http://page/";
    this.cookies = new Map();
    this.stores = { local: new Map(), session: new Map() };
    this.log = [];
    this.errors = [];
    /** Texts of the page's own scripts. */
    this.scripts = new Set();
    this.marks = {};
    // Work that arrived from outside, and the number of requests still under way.
    this.jobs = [];
    this.waiting = 0;
    this.wake = null;
    this.answer = null;
    this.at = "start";
    this.time = 0;
    this.clock = options.virtual ? () => (this.time += TICK_MS) : clock;
    this.random = options.virtual ? randomFrom(1) : null;
    this.reached = false;
    /** Milliseconds spent waiting for timers and answers. */
    this.idle = 0;
    // V8 runs microtasks only while this driver waits. On a virtual clock, Wind waits as well, so
    // that answers arrive at the same moments.
    this.waits = options.kind === "v8" || options.virtual;
    this.start = this.clock();
    this.engine = new Engine(options.module, this.imports(), options.build);
  }

  /** @returns {Record<string, Function>} */
  imports() {
    return {
      ...(this.random && { random: this.random, now: () => FIRST_DAY + this.clock() }),
      perf: () => this.clock() - this.start,
      host_call: (at, length) => {
        const { memory } = this.engine.x;
        const text = decoder.decode(new Uint8Array(memory.buffer, at, length));
        const split = text.indexOf("\0");
        const answer = this.host(text.slice(0, split), text.slice(split + 1));
        if (answer === null) return 0;
        const bytes = encoder.encode(answer);
        const to = this.engine.x.host_reply(bytes.length);
        new Uint8Array(memory.buffer, to, bytes.length).set(bytes);
        return 1;
      },
    };
  }

  /** @returns {void} */
  mark(name) {
    this.marks[name] = (this.random ? this.time : clock()) - this.start;
  }

  // ---- what the page asks its embedder ----
  /** @returns {string | null} */
  host(operation, argument) {
    const [kind, action] = operation.split(".");
    if (action) return this.storage(this.stores[kind], action, argument);
    switch (operation) {
      case "answer":
        this.answer = argument;
        return null;
      case "console":
        this.log.push(argument.slice(0, 2000));
        return null;
      case "error":
        this.errors.push(`${this.at}: ${argument.slice(0, 2000)}`);
        return null;
      case "url":
        return new NativeURL(this.url)[argument];
      case "url=":
        this.url = argument;
        return null;
      case "referrer":
        return "";
      case "viewport":
        return "1280 800";
      case "ua":
        return USER_AGENT;
      case "cookie":
        return [...this.cookies].map(([name, value]) => `${name}=${value}`).join("; ");
      case "cookie=":
        this.setCookie(argument);
        return null;
      case "random":
        return this.randomBytes(Number(argument)).join(" ");
      case "fetch":
        this.request(JSON.parse(argument));
        return null;
      case "script":
      case "style":
      case "inline":
        this.added(operation, argument);
        return null;
      default:
        // Timers, observers, navigation: nothing to answer.
        return null;
    }
  }

  /** @returns {number[]} */
  randomBytes(count) {
    if (this.random) return Array.from({ length: count }, () => Math.floor(this.random() * 256));
    return [...randomBytes(new Uint8Array(count))];
  }

  /** @returns {string | null} */
  storage(store, action, argument) {
    if (action === "get") return store.get(argument) ?? null;
    if (action === "keys") return JSON.stringify([...store.keys()]);
    if (action === "remove") store.delete(argument);
    else if (action === "clear") store.clear();
    else {
      const split = argument.indexOf("\n");
      store.set(argument.slice(0, split), argument.slice(split + 1));
    }
    return null;
  }

  /** @returns {void} */
  setCookie(text) {
    const [pair, ...attributes] = text.split(";");
    const split = pair.indexOf("=");
    const name = pair.slice(0, split).trim();
    const gone = /max-age=(0|-)|expires=Thu, 01 Jan 1970/i;
    if (attributes.some((attribute) => gone.test(attribute))) this.cookies.delete(name);
    else this.cookies.set(name, pair.slice(split + 1).trim());
  }

  /** @returns {void} */
  arrive(promise, job) {
    this.waiting++;
    const done = (work) => {
      this.waiting--;
      this.jobs.push(work);
      this.poke();
    };
    promise.then(
      (answer) => done(() => job(answer)),
      () => done(() => job(null)),
    );
  }

  /** @returns {void} */
  request({ id, url, method, headers, body }) {
    if (!id) return;
    const init = { method, headers, body: body ?? undefined };
    this.arrive(this.options.fetcher(url, init), (answer) => {
      const head = answer
        ? { id, status: answer.status, headers: answer.headers, url }
        : { id, error: true };
      this.hook("respond", `${JSON.stringify(head)}\n${answer?.text ?? ""}`);
    });
  }

  // A script or stylesheet that a script added to the document.
  /** @returns {void} */
  added(kind, argument) {
    const split = argument.indexOf("\n");
    const id = argument.slice(0, split);
    const rest = argument.slice(split + 1);
    const run = (name, text) => {
      this.at = name;
      this.hook("running", id);
      this.script(name, text);
      this.hook("loaded", `${id}\nload`);
    };
    if (kind === "inline") {
      this.jobs.push(() => run("added inline script", rest));
      return;
    }
    this.arrive(this.options.fetcher(rest, {}), (answer) => {
      if (answer?.status !== 200) this.hook("loaded", `${id}\nerror`);
      else if (kind === "script") run(rest, answer.text);
      else this.hook("loaded", `${id}\nload\n${answer.text}`);
    });
  }

  /** @returns {void} */
  poke() {
    const { wake } = this;
    this.wake = null;
    wake?.();
  }

  // ---- running code ----
  /** @returns {void} */
  open(html) {
    const { kind, env, run, learn, code, stress, files } = this.options;
    this.engine.page(html);
    this.mark("parsed");
    if (kind === "v8") {
      this.hooks = {};
      Object.assign(globalThis, {
        __wasm: this.engine.x,
        __host: (operation, argument) => this.host(operation, argument),
        __hook: (name, hook) => (this.hooks[name] = hook),
        __perf: () => this.clock() - this.start,
        __tick: () => this.clock() - this.start,
      });
      if (this.random) this.replaceClock();
      run("base.js", env.base);
      run("dom.js", env.dom);
      run("page.js", env.page);
    } else {
      this.engine.realm({ learn, code, stress, files });
      this.mark("linked");
      for (const source of [WIND_GLOBALS, env.base, env.dom, env.page]) {
        this.engine.eval(source);
      }
    }
    this.mark("environment");
  }

  // V8 has a clock and random numbers of its own.
  /** @returns {void} */
  replaceClock() {
    const now = () => Math.floor(FIRST_DAY + this.clock());
    const NativeDate = Date;
    globalThis.Date = class Date extends NativeDate {
      constructor(...given) {
        super(...(given.length ? given : [now()]));
      }
      static now = now;
    };
    Math.random = this.random;
  }

  /** Runs a script of the page. What it throws is the page's problem. @returns {void} */
  script(name, source) {
    this.at = name;
    this.scripts.add(source);
    try {
      if (this.options.kind === "v8") {
        this.options.run(name, source);
      } else {
        this.engine.eval(source);
      }
    } catch (error) {
      if (this.options.kind !== "v8" && !(error instanceof PageError)) throw error;
      this.errors.push(`${name}: ${error?.stack ?? error}`);
    }
    this.inserted();
  }

  /** @returns {Promise<void>} */
  async microtasks() {
    if (this.waits) for (let i = 0; i < MICROTASK_ROUNDS; i++) await null;
  }

  /** Whether the page is at the point that `until` describes. @returns {boolean} */
  done() {
    const { until } = this.options;
    if (until && !this.reached) this.reached = this.call(until) === "true";
    return this.reached;
  }

  /** @returns {number} */
  hook(name, argument = "") {
    try {
      if (this.options.kind !== "v8") return this.engine.hook(name, argument);
      const result = this.hooks[name](argument);
      return typeof result === "number" ? result : 0;
    } catch (error) {
      if (this.options.kind !== "v8" && !(error instanceof PageError)) throw error;
      this.errors.push(`hook ${name}: ${error?.stack ?? error}`);
      return 0;
    }
  }

  /** @returns {string | null} */
  ask(name, argument) {
    this.answer = null;
    this.hook(name, argument);
    return this.answer;
  }

  /** @returns {void} */
  inserted() {
    if (this.engine.x.d_inserted()) this.hook("inserted");
  }

  /** Evaluates an expression in the page and returns it as text. @returns {string} */
  call(source) {
    if (this.options.kind === "v8") return String(this.options.run("call", source));
    return this.engine.eval(source);
  }

  // ---- loading ----
  /**
   * Runs the document's scripts in order up to `DOMContentLoaded`; the rest becomes jobs.
   * @returns {Promise<void>}
   */
  async load(html) {
    this.open(html);
    const get = (url) => this.options.fetcher(url, {}).catch(() => null);
    const list = JSON.parse(this.ask("scripts")).filter((script) => script.kind === 1);
    const styles = JSON.parse(this.ask("links")).map(get);
    for (const script of list) if (script.src) script.file = get(script.src);
    for (const [index, style] of styles.entries()) {
      const answer = await style;
      if (answer?.status === 200) this.hook("style", `${index}\n${answer.text}`);
    }
    this.mark("styles");
    const run = async ({ i, src, file }) => {
      if (this.done()) return;
      const answer = src ? await file : { status: 200, text: this.ask("source", String(i)) };
      if (answer?.status !== 200) return;
      this.hook("begin", String(i));
      this.script(src ?? `inline script ${i}`, answer.text);
      await this.microtasks();
      this.hook("end", String(i));
    };
    const isLoose = (script) => script.src && script.async;
    const isDeferred = (script) => script.src && script.defer && !script.async;
    for (const s of list) if (!isLoose(s) && !isDeferred(s)) await run(s);
    for (const s of list) if (isDeferred(s)) await run(s);
    this.hook("state", "interactive");
    this.mark("scripts");
    for (const s of list) if (isLoose(s)) this.jobs.push(() => run(s));
    this.jobs.push(() => this.hook("state", "complete"));
  }

  // Timers that are due within `horizon` ms run as well. `breathe` lets messages from outside in.

  /** Runs tasks until only later timers are left. @returns {Promise<void>} */
  async settle(horizon = 0, breathe = null) {
    const end = this.clock() + horizon;
    let quiet = false;
    let since = -Infinity;
    for (;;) {
      if (breathe && clock() - since > TURN_MS) {
        await breathe();
        since = clock();
      }
      if (this.done()) return;
      const job = this.jobs.shift();
      let wait = 0;
      if (job) await job();
      else {
        this.at = "task";
        wait = this.hook("task");
      }
      await this.microtasks();
      this.inserted();
      if (job || wait === 0 || this.jobs.length) {
        quiet = false;
      } else if (!quiet) {
        // Microtasks run after the hook has answered and may queue more, so ask twice.
        quiet = true;
        if (this.waits) await new Promise((resolve) => later(resolve, 0));
      } else if (this.waiting || (wait > 0 && this.clock() + wait <= end)) {
        const from = clock();
        await this.sleep(wait);
        this.idle += clock() - from;
        quiet = false;
      } else {
        return;
      }
    }
  }

  /** @returns {Promise<void> | null} */
  sleep(ms) {
    if (this.random && !this.waiting) {
      this.time += ms;
      return null;
    }
    return new Promise((resolve) => {
      this.wake = resolve;
      if (ms < 0 || this.random) return;
      later(
        () => {
          if (this.wake === resolve) this.poke();
        },
        Math.min(ms, 1000),
      );
    });
  }
}
