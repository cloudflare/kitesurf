// Replays recorded regular expression operations in Wind (a Wasm file) or in V8.
// node replay.mjs WORKLOAD ENGINE|v8 MODE   MODE: total | patterns | sample
import fs from "node:fs";
import { Worker, isMainThread, parentPort, workerData } from "node:worker_threads";
import { fileURLToPath } from "node:url";
const dir = fileURLToPath(new URL(".", import.meta.url));

export const KINDS = { lit: 0, new: 1, li: 2, exec: 3, test: 4, match: 5, search: 6, split: 7, replace: 8, replaceF: 9, matchS: 10, searchS: 11 };
/** Ops as one flat list, with the slots of dead objects used again. `byPattern` makes one list per pattern. */
export function plan(name, byPattern = false, only = null) {
  const { ops, strings } = JSON.parse(fs.readFileSync(`${dir}ops-${name}.json`, "utf8"));
  const lastUse = new Map(); ops.forEach((o, i) => { if (!o[0].endsWith("S")) lastUse.set(o[1], i); });
  const literals = new Map(), patterns = [], ofObject = new Map(), slots = new Map(), free = [], callbacks = [];
  let count = 0; const lists = [];
  const listOf = (p) => (lists[byPattern ? p : 0] ??= []);
  ops.forEach((o, i) => {
    const [kind, id] = o;
    if (kind === "matchS" || kind === "searchS") return;
    if (kind === "lit" || kind === "new") {
      const key = `${strings[o[2]]}\0${o[3]}`;
      let p = literals.get(key);
      if (p === undefined) { p = patterns.length; literals.set(key, p); patterns.push({ source: strings[o[2]], flags: o[3], ops: 0, objects: 0 }); }
      patterns[p].objects++;
      ofObject.set(id, p);
      const slot = slots.get(id) ?? free.pop() ?? count++; slots.set(id, slot);
      if (!only || only.has(p)) listOf(p).push(kind === "lit" ? 0 : 1, slot, p);
    } else {
      const p = ofObject.get(id), slot = slots.get(id); if (kind !== "li") patterns[p].ops++;
      if (!only || only.has(p)) {
        const code = KINDS[kind], list = listOf(p);
        if (kind === "li") list.push(2, slot, o[2]);
        else if (kind === "replace") list.push(code, slot, o[2], o[3]);
        else if (kind === "replaceF") { callbacks.push(o[3]); list.push(code, slot, o[2], callbacks.length - 1); }
        else if (kind === "split") list.push(code, slot, o[2], o[3] ?? -1);
        else list.push(code, slot, o[2]);
      }
    }
    if (lastUse.get(id) === i) free.push(slots.get(id));
  });
  return { patterns, strings, callbacks, lists };
}
export const DRIVER = `
var R = [], SINK = 0;
function RUN(O) {
  var S = STR, i = 0, n = O.length, r = R, h = 0;
  while (i < n) {
    var k = O[i], a = O[i + 1], b = O[i + 2]; i += 3;
    switch (k) {
      case 0: r[a] = LITS[b](); break;
      case 1: r[a] = new RegExp(SRC[b], FLG[b]); break;
      case 2: r[a].lastIndex = b; break;
      case 3: if (r[a].exec(S[b]) !== null) h++; break;
      case 4: if (r[a].test(S[b])) h++; break;
      case 5: if (S[b].match(r[a]) !== null) h++; break;
      case 6: if (S[b].search(r[a]) >= 0) h++; break;
      case 7: h += S[b].split(r[a], O[i] < 0 ? undefined : O[i]).length; i++; break;
      case 8: h += S[b].replace(r[a], S[O[i]]).length; i++; break;
      case 9: (function (f, j) { h += S[b].replace(r[a], function () { return S[f[j++]]; }).length; })(CB[O[i]], 0); i++; break;
    }
  }
  return "" + h;
}
function NULLRUN(O) {
  var S = STR, i = 0, n = O.length, r = R, h = 0;
  while (i < n) {
    var k = O[i], a = O[i + 1], b = O[i + 2]; i += 3;
    switch (k) {
      case 0: r[a] = LITS[b]; break;
      case 1: r[a] = SRC[b]; break;
      case 2: r[a].lastIndex = b; break;
      case 3: if (r[a] !== S[b]) h++; break;
      case 4: if (r[a] !== S[b]) h++; break;
      case 5: if (r[a] !== S[b]) h++; break;
      case 6: if (r[a] !== S[b]) h++; break;
      case 7: if (r[a] !== S[b]) h++; i++; break;
      case 8: if (r[a] !== S[b]) h++; i++; break;
      case 9: if (r[a] !== S[b]) h++; i++; break;
    }
  }
  return "" + h;
}`;
const J = JSON.stringify;
export function setup({ patterns, strings, callbacks, lists }) {
  return [
    `var STR = JSON.parse(${J(J(strings))}), CB = JSON.parse(${J(J(callbacks))}), LISTS = JSON.parse(${J(J(lists.map((l) => l ?? [])))});
var SRC = JSON.parse(${J(J(patterns.map((p) => p.source)))}), FLG = JSON.parse(${J(J(patterns.map((p) => p.flags)))});`,
    `var LITS = [${patterns.map((p) => `function(){return /${p.source}/${p.flags}}`).join(",\n")}];`,
    DRIVER,
  ];
}
export class Wind {
  constructor(module, imports = {}) {
    this.x = new WebAssembly.Instance(module, imports).exports;
    if (this.x.js_new()) throw new Error(this.text()); if (process.env.TABLES) this.x.re_tables?.(1);
  }
  text() { return new TextDecoder().decode(new Uint8Array(this.x.memory.buffer, this.x.out_ptr(), this.x.out_len())); }
  with(text, use) {
    const b = new TextEncoder().encode(text), p = this.x.alloc(b.length);
    new Uint8Array(this.x.memory.buffer, p, b.length).set(b);
    try { return use(p, b.length); } finally { this.x.dealloc(p, b.length); }
  }
  /** What regress made of a pattern, or null if it is not valid. */
  describe(source, flags) { return this.with(source, (p, n) => this.x.re_new(p, n, flags)) < 0 ? null : this.text(); }
  eval(source) {
    const b = new TextEncoder().encode(source), p = this.x.alloc(b.length);
    new Uint8Array(this.x.memory.buffer, p, b.length).set(b);
    const failed = this.x.js_eval(p, b.length); this.x.dealloc(p, b.length);
    if (failed) throw new Error(this.text().slice(0, 500));
    return this.text();
  }
}
const med = (a) => [...a].sort((x, y) => x - y)[a.length >> 1];
if (!isMainThread) {
  const scripts = workerData;
  for (const s of scripts.setup) (0, eval)(s);
  const out = [];
  for (const s of scripts.run) { const t = performance.now(); const v = (0, eval)(s); out.push([performance.now() - t, v]); }
  parentPort.postMessage(out);
} else if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const [name, engine, mode = "total"] = process.argv.slice(2);
  const byPattern = mode === "patterns";
  const work = plan(name, byPattern), scripts = setup(work);
  const run = byPattern ? work.lists.map((_, i) => `RUN(LISTS[${i}])`) : ["NULLRUN(LISTS[0])", "RUN(LISTS[0])"];
  const module = engine === "v8" ? null : new WebAssembly.Module(fs.readFileSync(engine));
  let native = null;
  if (process.env.NATIVE) {
    const { build, link } = await import("./link.mjs");
    const start = performance.now(), { bytes, made, sizes } = build(new Wind(module), work.patterns.filter((p) => p.ops), console.log), code = new WebAssembly.Module(bytes);
    native = (w) => link(w, code, made);
    if (process.env.NATIVE === "2") console.log(`${made.length} of ${work.patterns.filter((p) => p.ops).length} used patterns, ${bytes.length} bytes, largest ${Math.max(...sizes)}, compiled in ${(performance.now() - start).toFixed(0)} ms`);
  }
  let linkMs = 0;
  const page = async () => {
    if (!module) return new Promise((ok, no) => { const w = new Worker(fileURLToPath(import.meta.url), { workerData: { setup: scripts, run }, resourceLimits: { stackSizeMb: 32, maxOldGenerationSizeMb: 4096 } }); w.on("message", ok); w.on("error", no); });
    const w = new Wind(module), t0 = performance.now(); native?.(w); linkMs = performance.now() - t0; for (const s of scripts) w.eval(s);
    return run.map((s) => { const t = performance.now(); const v = w.eval(s); return [performance.now() - t, v]; });
  };
  const pages = []; for (let i = 0; i < Number(process.env.PAGES ?? 7); i++) pages.push(await page());
  const late = pages.slice(2);
  if (byPattern) fs.writeFileSync(`${dir}patterns-${name}-${process.env.TAG ?? engine.replace(/.*\//, "")}.json`, J(work.patterns.map((p, i) => ({ ...p, ms: med(late.map((x) => x[i][0])), hits: late[0][i][1] }))));
  else console.log(J({ name, engine: engine.replace(/.*\//, ""), first: +pages[0][1][0].toFixed(1), null: +med(late.map((x) => x[0][0])).toFixed(1), ms: +med(late.map((x) => x[1][0])).toFixed(1), hits: pages[0][1][1], ...(native && { link: +linkMs.toFixed(2) }) }));
}
