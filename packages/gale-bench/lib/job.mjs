// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// One measurement in a process of its own: `node lib/job.mjs JSON` writes its answer to the file
// `answer`. What later visits need is kept in dist/saved, as an embedder would keep it.

import fs from "node:fs";
import { deserialize, serialize } from "node:v8";

import { buildOf, compile, load, loadFiles, writeFiles } from "./engine.mjs";
import { enginePath, root } from "./files.mjs";
import { gzipSync } from "node:zlib";
import { goOffline } from "./offline.mjs";
import { engineModule, visit } from "./visit.mjs";

goOffline();
const options = JSON.parse(process.argv[2]);
const { workload } = options;
const engine = options.engine ?? enginePath();
const build = buildOf(fs.readFileSync(engine));
const module = engineModule(engine);
const saved = options.saved ?? `${root}dist/saved/`;
const fileOf = (name, kind) => `${saved}${name}.${kind}`;

/** Records are what the engine hands out after a visit, one per visit. */
const records = (names) =>
  names.map((name) => JSON.parse(fs.readFileSync(fileOf(name, "record"), "utf8")));

function code() {
  const info = JSON.parse(fs.readFileSync(fileOf(options.code, "json"), "utf8"));
  const wasm = fs.readFileSync(fileOf(options.code, "wasm"));
  const start = performance.now();
  const loaded = load({ ...info, wasm, link: fs.readFileSync(fileOf(options.code, "link")) });
  return { ...loaded, ms: performance.now() - start };
}

let filesMs = 0;
/** Reading the disk is not timed, but making modules of the files is. */
function filesOf(name) {
  if (!name) return undefined;
  const bytes = deserialize(fs.readFileSync(fileOf(name, "files")));
  const start = performance.now();
  const files = loadFiles(bytes);
  filesMs = performance.now() - start;
  return files;
}

const jobs = {
  /** Stores the functions of the page's scripts, from the record of a first visit. */
  async store() {
    const { from, as } = options;
    const start = performance.now();
    const files = writeFiles(module, records([from])[0].scripts);
    const ms = performance.now() - start;
    fs.writeFileSync(fileOf(as, "files"), serialize(files));
    const total = (list) => list.reduce((sum, value) => sum + value, 0);
    return {
      ms,
      files: files.length,
      scripts: records([from])[0].scripts.length,
      source: total(files.map((file) => Buffer.byteLength(file.source))),
      bytes: total(files.map((file) => file.bytes.length)),
      gzip: total(files.map((file) => gzipSync(file.bytes).length)),
    };
  },

  /** What a page asked for and did not get. */
  async missing() {
    const visits = [];
    for (const which of ["learn", "run"]) {
      visits.push(await visit({ workload, visit: which, kind: "v8", module }));
    }
    const { errors, times, checks } = visits[1];
    return { missing: visits.flatMap((result) => result.missing), errors, times, checks };
  },

  /** A first visit, with or without recording. `as` keeps the record under that name. */
  async first() {
    const { learn, as, until } = options;
    const result = await visit({
      workload,
      visit: options.visit,
      kind: "wind",
      module,
      build,
      learn,
      until,
      files: filesOf(options.stored),
    });
    if (as) {
      fs.mkdirSync(saved, { recursive: true });
      fs.writeFileSync(fileOf(as, "record"), JSON.stringify(result.record));
    }
    const { times, checks, errors, stats } = result;
    return { times, checks, errors, stats };
  },

  /** Compiles from the records of `from` and keeps the result as `as`. */
  async compile() {
    const { from, as, bits } = options;
    const before = process.memoryUsage().rss;
    const { wasm, link, log, ms, memory, ...info } = compile(
      module,
      build,
      records(from),
      bits,
      undefined,
      filesOf(options.stored),
    );
    const rss = process.memoryUsage().rss - before;
    fs.writeFileSync(fileOf(as, "wasm"), wasm);
    fs.writeFileSync(fileOf(as, "link"), link);
    fs.writeFileSync(fileOf(as, "json"), JSON.stringify(info));
    fs.writeFileSync(fileOf(as, "log"), log);
    return { ms, memory, rss, wasm: wasm.length, link: link.length, log: log.split("\n")[0] };
  },

  /** `pages` pages one after another. The first one is a fresh isolate's, the rest are warm. */
  async pages() {
    const { kind, pages = 1, sample, stress } = options;
    const ready = kind === "gale" ? code() : null;
    const files = filesOf(options.stored);
    const out = [];
    for (let i = 0; i < pages; i++) {
      const result = await visit({
        workload,
        visit: options.visit ?? "run",
        kind: kind === "v8" ? "v8" : "wind",
        module,
        build,
        code: ready,
        files,
        stress,
        sample,
        snapshot: options.snapshot,
        virtual: options.virtual,
        until: options.until,
        record: options.as && i === pages - 1,
      });
      // What compiled code guessed wrong, for the next build.
      if (result.record)
        fs.writeFileSync(fileOf(options.as, "record"), JSON.stringify(result.record));
      delete result.record;
      out.push(result);
    }
    return { moduleMs: (ready?.ms ?? 0) + filesMs, filesMs, pages: out };
  },
};

fs.writeFileSync(options.answer, JSON.stringify(await jobs[options.job]()));
process.exit(0);
