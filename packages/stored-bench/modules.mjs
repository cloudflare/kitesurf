// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Compares loading and linking a graph of stored modules with compiling it:
// node --disable-wasm-trap-handler modules.mjs <bench.wasm> <page.json>...
// A page is a list of `{ url, text }` with all its scripts. Its modules do not run, because most
// need a document. With `ENTRY=<url>`, that module and what it imports run too.

import fs from "node:fs";
import { basename } from "node:path";
import { gzipSync } from "node:zlib";
import { carrier, encoder, Engine, link, mb, ms, repeat, timed } from "./engine.mjs";

const [wasm, ...pages] = process.argv.slice(2);
const module = new WebAssembly.Module(fs.readFileSync(wasm));
const ENTRY = process.env.ENTRY;

const resolve = (specifier, base) =>
  /^[./]/.test(specifier) ? new URL(specifier, base).href : specifier;

/** The URLs that a module imports, or null for something else. */
function imports(engine, url, text) {
  const at = engine.put(url);
  engine.x.add_module(...engine.put(text), ...at, 0, 0);
  if (engine.x.requests(...at) < 0) return null;
  const list = engine.text().split("\n").filter(Boolean);
  return list.map((specifier) => resolve(specifier, url));
}

/** Finds the modules whose imports are all there, and adds an entry that imports them. */
function read(path) {
  const texts = new Map(JSON.parse(fs.readFileSync(path, "utf8")).map((s) => [s.url, s.text]));
  const engine = new Engine(module);
  const found = new Map();
  // A source that is no classic script is a module, and so is everything it imports.
  const queue = [...texts].filter(([, text]) => engine.x.write_file(...engine.put(text), 0, 0) < 0);
  for (const [url] of queue) {
    if (found.has(url) || !texts.has(url)) continue;
    const list = imports(engine, url, texts.get(url));
    if (!list) continue;
    found.set(url, list);
    queue.push(...list.map((url) => [url]));
  }
  const all = found.size;
  let before;
  do {
    before = found.size;
    for (const [url, list] of found) if (!list.every((url) => found.has(url))) found.delete(url);
  } while (found.size < before);
  const entry = ENTRY ?? "https://bench.test/entry.js";
  const modules = [...found.keys()].map((url) => ({ url, text: encoder.encode(texts.get(url)) }));
  if (!ENTRY) {
    const text = modules.map(({ url }) => `import ${JSON.stringify(url)};`).join("\n");
    modules.push({ url: entry, text: encoder.encode(text) });
  }
  for (const part of modules) {
    engine.ok(engine.x.write_file(...engine.put(part.text), 0, 1), part.url);
    part.file = engine.out();
    part.carrier = carrier(part.file);
  }
  return { modules, entry, dropped: all - found.size };
}

function visit({ modules, entry }, stored, callAll) {
  const engine = new Engine(module);
  const before = engine.x.memory.buffer.byteLength;
  const times = {};
  for (const { url, text, file, carrier } of modules) {
    const at = engine.put(url);
    const take = stored ? timed(times, "link", () => link(engine, carrier)) : 0;
    engine.x.add_module(...engine.put(text), ...at, take, stored ? file.length : 0);
    const requests = () => engine.x.requests(...at);
    engine.ok(timed(times, "imports", requests), "imports");
  }
  const at = engine.put(entry);
  const graph = () => engine.x.import(...at, ENTRY ? 1 : 0);
  engine.ok(timed(times, "graph", graph), "graph");
  const all = () => engine.x.all_functions();
  if (callAll) engine.ok(timed(times, "functions", all), "functions");
  const grew = engine.x.memory.buffer.byteLength - before;
  return { times, grew, digests: () => engine.digests(1) };
}

for (const path of pages) {
  const page = read(path);
  console.log(`\n${basename(path, ".json")}: ${page.modules.length} modules`);
  if (page.dropped) console.log(`  left out ${page.dropped} with imports that are not there`);
  for (const key of ["text", "file"]) {
    const parts = page.modules.map((part) => part[key]);
    const sum = (list) => list.reduce((total, bytes) => total + bytes.length, 0);
    const zip = parts.map((bytes) => gzipSync(bytes, { level: 9 }));
    console.log(`  size ${key} ${mb(sum(parts))} MB, gzip ${mb(sum(zip))} MB`);
  }
  // Code that ran has different caches.
  if (!ENTRY) {
    const [left, right] = [false, true].map((stored) => visit(page, stored, true).digests());
    const equal = left.join() === right.join() ? "yes" : "NO";
    console.log(`  loaded functions equal compiled ones: ${equal}, ${left.length} chunks`);
  }
  const arms = {
    "Wind today": [false, false],
    "stored, no function called": [true, false],
    "stored, all functions called": [true, true],
  };
  for (const [name, arm] of Object.entries(arms)) {
    const { times, first, grew } = repeat(() => visit(page, ...arm));
    console.log(`  ${name}, ms: ${ms(times)}  first run ${first.toFixed(2)}`);
    console.log(`    memory grew ${mb(grew)} MB`);
  }
}
