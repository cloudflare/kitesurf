// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// `graphs.mjs MODULES.json` runs in Linux. It compiles modules in which only the interesting
// functions are left, and keeps the parts of V8's descriptions that `machine-code.mjs` reads.
// MODULES is a list of `{wasm, folder}`.

import fs from "node:fs";
import v8 from "node:v8";

// One function's full description can have hundreds of megabytes, so it stays in memory.
const DESCRIPTIONS = "/dev/shm/graphs";
const PHASE = '{"name":"';
const LAST_GRAPH = `${PHASE}V8.TFTurboshaftSpecialRPOScheduling","type":"turboshaft_graph"`;
const LATER_PHASES = ["code generation", "disassembly"];

/** The phase that begins at `from`. It ends where the next one begins. */
function phaseAt(bytes, from) {
  const next = bytes.indexOf(PHASE, from + PHASE.length);
  if (next < 0) {
    // Behind the last phase stands the end of the list and what else V8 says about the function.
    const listEnd = bytes.lastIndexOf("]", bytes.length - 1);
    return bytes.subarray(from, bytes.lastIndexOf("}", listEnd - 1) + 1);
  }
  let end = next;
  while (/[\s,]/.test(String.fromCharCode(bytes[end - 1]))) end--;
  return bytes.subarray(from, end);
}

function shorten(bytes) {
  const head = bytes.subarray(0, bytes.indexOf('"phases"')).toString("latin1");
  const name = /"function"\s*:\s*"([^"]*)"/.exec(head)?.[1] ?? "";
  const graph = bytes.lastIndexOf(LAST_GRAPH);
  const starts = [
    graph,
    bytes.indexOf(`${PHASE}Properties"`, graph),
    bytes.indexOf(`${PHASE}after instruction selection"`),
    ...LATER_PHASES.map((phase) => bytes.lastIndexOf(`${PHASE}${phase}"`)),
  ];
  const phases = starts.filter((at) => at >= 0).map((at) => phaseAt(bytes, at));
  return Buffer.concat([
    Buffer.from(`{"function":${JSON.stringify(name)},"phases":[`),
    ...phases.flatMap((phase, i) => (i ? [Buffer.from(","), phase] : [phase])),
    Buffer.from("]}"),
  ]);
}

fs.mkdirSync(DESCRIPTIONS, { recursive: true });
process.chdir(DESCRIPTIONS);
for (const { wasm, folder } of JSON.parse(fs.readFileSync(process.argv[2], "utf8"))) {
  fs.mkdirSync(folder, { recursive: true });
  v8.setFlagsFromString("--trace-turbo");
  new WebAssembly.Module(fs.readFileSync(wasm));
  v8.setFlagsFromString("--no-trace-turbo");
  for (const name of fs.readdirSync(DESCRIPTIONS)) {
    const bytes = fs.readFileSync(name);
    fs.unlinkSync(name);
    if (name.startsWith("turbo-js-")) fs.writeFileSync(`${folder}/${name}`, shorten(bytes));
  }
}
process.exit(0);
