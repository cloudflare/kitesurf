// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// `node side.mjs FILE.js... [FUNCTION]` shows the same JavaScript as machine code of V8 and of
// Gale, with counts and causes. FILE.js defines `run()`, and a folder stands for all of its files.

import fs from "node:fs";
import path from "node:path";
import { parseArgs } from "node:util";

import { enginePath } from "../lib/files.mjs";
import { compare } from "./compare.mjs";
import { describe, numbers } from "./report.mjs";
import { MissingError, removeFolder, stopContainers } from "./setup.mjs";

const USAGE = `node side.mjs FILE.js|FOLDER... [FUNCTION] [options]
  --build FILE.wasm   an engine, several times for several; by default dist/gale.wasm,
                      made by: bazel run //packages/gale-bench:stage_engine
  --code              the machine code of both sides as well
  --all               every function that was looked at, not only the most expensive ones
  --json              numbers instead of text
  --out FILE          the numbers into a file as well, after each batch
  --batch N           how many files go through at a time, by default 8
  --v8 VERSION        another V8 from the list in setup.mjs, such as 14.6
  --keep              keeps the files of the run`;

const { values: options, positionals } = parseArgs({
  allowPositionals: true,
  options: {
    build: { type: "string", multiple: true },
    code: { type: "boolean" },
    all: { type: "boolean" },
    json: { type: "boolean" },
    out: { type: "string" },
    batch: { type: "string", default: "8" },
    v8: { type: "string" },
    keep: { type: "boolean" },
  },
});

function scriptsIn(name) {
  if (!fs.statSync(name).isDirectory()) return [name];
  const scripts = fs.readdirSync(name).filter((entry) => entry.endsWith(".js"));
  return scripts.sort().map((entry) => path.join(name, entry));
}

const files = positionals.filter((name) => fs.existsSync(name)).flatMap(scriptsIn);
const [wanted, ...unknown] = positionals.filter((name) => !fs.existsSync(name));
if (!files.length || unknown.length) {
  console.error(unknown.length ? `no such files: ${[wanted, ...unknown].join(", ")}` : USAGE);
  process.exit(2);
}

let folder;
process.on("exit", () => {
  stopContainers();
  if (folder && !options.keep) removeFolder(folder);
});
for (const signal of ["SIGINT", "SIGTERM"]) process.on(signal, () => process.exit(1));

// What is missing on this machine is said in one line. Other errors keep their stack.
process.on("uncaughtException", (error) => {
  console.error(error instanceof MissingError ? error.message : error);
  process.exit(1);
});

const builds = options.build ?? [enginePath()];
const size = Number(options.batch);
const all = [];
let failed = false;
for (let from = 0; from < files.length; from += size) {
  const batch = await compare(files.slice(from, from + size), { builds, v8: options.v8, wanted });
  folder = batch.folder;
  for (const result of batch.results) {
    failed ||= result.errors.length > 0;
    all.push(numbers(result));
    if (!options.json) console.log(describe(result, { ...options, wanted }));
  }
  if (options.out) fs.writeFileSync(options.out, JSON.stringify(all, null, 1));
  if (options.keep) console.error(`kept ${folder}`);
  else removeFolder(folder);
  if (files.length > size)
    console.error(`${Math.min(files.length, from + size)} of ${files.length}`);
}
if (options.json) console.log(JSON.stringify(all, null, 1));
process.exit(failed ? 1 : 0);
