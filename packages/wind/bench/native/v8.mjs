// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { readFileSync } from "node:fs";
import vm from "node:vm";

if (!process.execArgv.includes("--jitless")) {
  process.stderr.write("v8.mjs must be started with --jitless\n");
  process.exit(1);
}

const args = process.argv.slice(2);
if (args.length === 1 && args[0] === "--version") {
  process.stdout.write(process.versions.v8 + "\n");
  process.exit(0);
}
if (args.length > 0) {
  process.stderr.write(`unexpected arguments: ${args.join(" ")}\n`);
  process.exit(1);
}

// DONT_CONTEXTIFY avoids proxy overhead on globals, and afterEvaluate drains promises
// inside vm.runInContext so hrtime matches native.rs without replacing native Math.random.
const origin = process.hrtime.bigint();
let prints = [];
const context = vm.createContext(vm.constants.DONT_CONTEXTIFY, {
  microtaskMode: "afterEvaluate",
});
context.__print = (value) => {
  prints.push(typeof value === "string" ? value : "");
};
context.__now = () => Number(process.hrtime.bigint() - origin) / 1e6;
context.__readText = (path) => readFileSync(typeof path === "string" ? path : "", "utf8");
context.__readBytes = (path) =>
  readFileSync(typeof path === "string" ? path : "").toString("latin1");

function formatError(caught) {
  if (caught && typeof caught === "object" && typeof caught.stack === "string") {
    return caught.stack;
  }
  return String(caught);
}

function evaluate(source, url) {
  prints = [];
  let error = null;
  const start = process.hrtime.bigint();
  try {
    vm.runInContext(source, context, { filename: url });
  } catch (caught) {
    error = formatError(caught);
  }
  const ns = process.hrtime.bigint() - start;
  return { ns, error };
}

function writeAnswer(ns, error) {
  const chunks = [];
  for (const line of prints) {
    const body = Buffer.from(line, "utf8");
    chunks.push(Buffer.from(`P ${body.length}\n`, "utf8"), body, Buffer.from("\n"));
  }
  if (error === null) {
    chunks.push(Buffer.from(`D ${ns}\n`, "utf8"));
  } else {
    const body = Buffer.from(error, "utf8");
    chunks.push(Buffer.from(`E ${ns} ${body.length}\n`, "utf8"), body, Buffer.from("\n"));
  }
  process.stdout.write(Buffer.concat(chunks));
}

let buf = Buffer.alloc(0);

function failProtocol(message) {
  process.stderr.write(message + "\n");
  process.exit(1);
}

function drain() {
  for (;;) {
    const nl = buf.indexOf(0x0a);
    if (nl < 0) return;
    let headerEnd = nl;
    if (headerEnd > 0 && buf[headerEnd - 1] === 0x0d) headerEnd -= 1;
    const line = buf.subarray(0, headerEnd).toString("utf8");
    const space = line.indexOf(" ");
    if (space < 0) failProtocol(`bad header: ${line}`);
    const lenText = line.slice(0, space);
    if (!/^\d+$/.test(lenText)) failProtocol(`bad length: ${lenText}`);
    const len = Number(lenText);
    const bodyStart = nl + 1;
    const bodyEnd = bodyStart + len;
    if (buf.length < bodyEnd) return;
    const url = line.slice(space + 1);
    const source = buf.subarray(bodyStart, bodyEnd).toString("utf8");
    buf = bodyEnd === buf.length ? Buffer.alloc(0) : Buffer.from(buf.subarray(bodyEnd));
    const { ns, error } = evaluate(source, url);
    writeAnswer(ns, error);
  }
}

process.stdin.on("data", (chunk) => {
  buf = buf.length ? Buffer.concat([buf, chunk]) : chunk;
  drain();
});

process.stdin.on("end", () => {
  if (buf.length > 0) failProtocol("truncated request on stdin");
});
