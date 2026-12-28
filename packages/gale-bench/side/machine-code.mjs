// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Reads the machine code that TurboFan made, from what V8 prints about it. A line of code has its
// `address`, `offset`, `text`, and V8's `note`, and where V8 knows it the `position` in the source,
// the `reason` for which it leaves the code, and the `node` of V8's graph that it comes from.

import fs from "node:fs";

import { align } from "./align.mjs";

const CODE_LINE = /^0x([0-9a-f]+)\s+([0-9a-f]+)\s+[0-9a-f]+\s+(.*)$/;
const NOTES = [";;", " (external value", " (root ("];
const AFTER_CODE = /^(?:Source|Safepoints|Inlined|Deopt|RelocInfo|Handler)/m;
// How far behind its label an exit's entry in the table of relocations stands.
const REASON_OFFSET = 4;

function readLine(line) {
  const match = CODE_LINE.exec(line);
  if (!match) return null;
  const [, address, offset, rest] = match;
  const code = rest.replace(/^REX\.W /, "");
  const cut = Math.min(...NOTES.map((note) => code.indexOf(note)).filter((at) => at > 0));
  return {
    address: parseInt(address, 16),
    offset: parseInt(offset, 16),
    text: code.slice(0, cut).trim(),
    note: Number.isFinite(cut) ? code.slice(cut).replace(/^;; /, "").trim() : "",
    count: 0,
  };
}

// What stands behind the last instruction only fills up the space.
function readLines(text) {
  const lines = text.split("\n").map(readLine).filter(Boolean);
  while (lines.length && /^(nop|int3)/.test(lines.at(-1).text)) lines.pop();
  return lines;
}

/** Position and reason of each table entry in V8's own text, by offset. */
function readTable(text, pattern) {
  return [...text.matchAll(pattern)].map(([, at, value]) => [parseInt(at, 16), value]);
}

/** Every function that TurboFan compiled, from `--print-opt-code`. @returns {any[]} */
export function readPrintedCode(file) {
  return fs
    .readFileSync(file, "latin1")
    .split("--- Optimized code ---")
    .slice(1)
    .map((text) => text.split("--- End code ---")[0])
    .filter((text) => /^compiler = turbofan$/m.test(text))
    .map(readPrintedFunction);
}

function readPrintedFunction(text) {
  const part = (title, end) => {
    const from = text.indexOf(`\n${title}`);
    return from < 0 ? "" : text.slice(from, end ? text.indexOf(end, from + 1) : undefined);
  };
  const lines = readLines(part("Instructions ", "\nSource positions:"));
  const start = lines.length ? lines[0].address - lines[0].offset : 0;
  const positions = readTable(part("Source positions:", "\n\n"), /^\s+([0-9a-f]+)\s+(\d+).*$/gm);
  const reasons = new Map(
    readTable(part("RelocInfo"), /^0x([0-9a-f]+)\s+deopt reason\s+\((.*)\)$/gm).map(
      ([address, reason]) => [address - start - REASON_OFFSET, reason],
    ),
  );
  let next = 0;
  for (const line of lines) {
    while (next < positions.length && positions[next][0] <= line.offset) next++;
    if (next) line.position = Number(positions[next - 1][1]);
    const target = /^j\w+ .*<\+0x([0-9a-f]+)>/.exec(line.text)?.[1];
    line.reason = target && reasons.get(parseInt(target, 16));
  }
  return {
    name: /^name = (.*)$/m.exec(text)?.[1] ?? "",
    position: Number(/^source_position = (\d+)$/m.exec(text)?.[1] ?? 0),
    start,
    lines,
  };
}

// `gap` marks what only moves values into place for the instruction behind it.

/**
 * One function from the parts of `--trace-turbo` that `linux/graphs.mjs` keeps.
 * @returns {{name: string, start: number, lines: any[], nodes: Map<number, any>}}
 */
export function readDescribedCode(file) {
  const { function: name, phases } = JSON.parse(fs.readFileSync(file, "utf8"));
  const printed = phases.find(({ type }) => type === "disassembly").data;
  const lines = readLines(printed.split(AFTER_CODE)[0]);
  const nodes = readNodes(phases);
  const owners = align(phases, nodes);
  const offsets = phases.find(({ type }) => type === "instructions").instructionOffsetToPCOffset;
  const starts = Object.entries(offsets)
    .map(([number, { gap, arch }]) => ({ number: Number(number), gap, arch }))
    .sort((a, b) => a.gap - b.gap || a.number - b.number);
  let next = 0;
  for (const line of lines) {
    while (next < starts.length && starts[next].gap <= line.offset) next++;
    if (!next) continue;
    const { number, arch } = starts[next - 1];
    line.gap = line.offset < arch;
    line.node = owners.get(number);
    line.position = line.node?.sourcePosition?.scriptOffset;
  }
  return { name, start: lines[0].address - lines[0].offset, lines, nodes };
}

function readNodes(phases) {
  const graph = phases.findLast(({ type }) => type === "turboshaft_graph");
  const nodes = new Map(graph.data.nodes.map((node) => [node.id, { ...node, inputs: [] }]));
  for (const { source, target } of graph.data.edges) nodes.get(target)?.inputs.push(source);
  for (const { key, value } of phases.findLast(({ name }) => name === "Properties")?.data ?? []) {
    if (nodes.has(key)) nodes.get(key).properties = value;
  }
  return nodes;
}
