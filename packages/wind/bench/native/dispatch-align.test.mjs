// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { resolve } from "node:path";
import { test } from "node:test";

const [binaryArg, nmArg, objdumpArg] = process.argv.slice(2);
const binary = resolve(binaryArg);
const nmBin = resolve(nmArg);
const objdumpBin = resolve(objdumpArg);

function findRunU32Symbol(nmOutput) {
  const matches = [];
  for (const line of nmOutput.split("\n")) {
    const parts = line.trim().split(/\s+/);
    if (parts.length === 4 && /(?:Vm7run_u32|run_u32)$/.test(parts[3])) {
      matches.push({
        addr: BigInt("0x" + parts[0]),
        size: BigInt("0x" + parts[1]),
        name: parts[3],
      });
    }
  }
  assert.equal(matches.length, 1, `expected one run_u32 symbol, got ${matches.length}`);
  return matches[0];
}

function parseDisassembly(disasm) {
  const instructions = [];
  for (const line of disasm.split("\n")) {
    const match = line.match(/^\s*([0-9a-f]+):\s+(.+?)\s*$/i);
    if (match !== null) {
      instructions.push({ addr: BigInt("0x" + match[1]), text: match[2] });
    }
  }
  return instructions;
}

function analyzeDispatchBlock(instructions, fnAddr) {
  const indexByAddr = new Map();
  for (let index = 0; index < instructions.length; index++) {
    indexByAddr.set(instructions[index].addr, index);
  }
  const counts = new Map();
  for (const instruction of instructions) {
    const match = instruction.text.match(/^jmpq?\s+(?:0x)?([0-9a-f]+)(?:\s|$)/i);
    if (match !== null) {
      const target = BigInt("0x" + match[1]);
      counts.set(target, (counts.get(target) ?? 0) + 1);
    }
  }
  let topTarget = null;
  let topCount = 0;
  for (const [target, count] of counts) {
    if (count > topCount || (count === topCount && target < topTarget)) {
      topTarget = target;
      topCount = count;
    }
  }
  assert.ok(topCount >= 20, `expected at least 20 jumps to the dispatch block, got ${topCount}`);
  assert.ok(
    topTarget !== null && indexByAddr.has(topTarget),
    "the most frequent jump target is not in the disassembly",
  );
  const startIndex = indexByAddr.get(topTarget);
  let endIndex = -1;
  for (let offset = 0; offset < 16 && startIndex + offset < instructions.length; offset++) {
    if (/^jmpq?\s+\*/i.test(instructions[startIndex + offset].text)) {
      endIndex = startIndex + offset;
      break;
    }
  }
  assert.ok(endIndex >= 0, "no indirect jump within 16 instructions of the dispatch block");
  assert.ok(endIndex + 1 < instructions.length, "the dispatch block ends the function");
  const end = instructions[endIndex + 1].addr;
  const bytes = Number(end - topTarget);
  const offset = Number(topTarget - fnAddr);
  const mod64 = Number(topTarget % 64n);
  const lines = Number((end - 1n) / 64n - topTarget / 64n + 1n);
  return { target: topTarget, end, offset, mod64, bytes, count: topCount, lines };
}

function syntheticInstructions(target, end, directText, indirectText) {
  const instructions = [];
  for (let index = 0; index < 40; index++) {
    instructions.push({ addr: 0x1000n + BigInt(index * 2), text: directText });
  }
  instructions.push({ addr: target, text: "nop" });
  instructions.push({ addr: end - 5n, text: indirectText });
  instructions.push({ addr: end, text: "nop" });
  return instructions;
}

test("findRunU32Symbol locates run_u32 and ignores run_u32_slow", () => {
  const nmOutput = [
    "00000000002d94c0 000000000000b2a4 t _RNvMNtNtCsjPcP1fNo5e_4wind2vm8dispatchNtB4_2Vm7run_u32",
    "00000000002e4770 0000000000000123 t _RNvMNtNtCsjPcP1fNo5e_4wind2vm8dispatchNtB4_2Vm13run_u32_slow",
  ].join("\n");
  assert.deepEqual(findRunU32Symbol(nmOutput), {
    addr: 0x2d94c0n,
    size: 0xb2a4n,
    name: "_RNvMNtNtCsjPcP1fNo5e_4wind2vm8dispatchNtB4_2Vm7run_u32",
  });
});

test("parseDisassembly extracts addresses and instruction text", () => {
  const disasm = ["  2c12e0:  nop", "  2c1300:\tjmpq *%rax", ""].join("\n");
  assert.deepEqual(parseDisassembly(disasm), [
    { addr: 0x2c12e0n, text: "nop" },
    { addr: 0x2c1300n, text: "jmpq *%rax" },
  ]);
});

test("analyzeDispatchBlock detects straddling blocks", () => {
  const base = syntheticInstructions(0x2c12e0n, 0x2c1306n, "jmp 0x2c12e0", "jmpq *%rax");
  const baseResult = analyzeDispatchBlock(base, 0x2c1000n);
  assert.equal(baseResult.mod64, 32);
  assert.equal(baseResult.bytes, 38);
  assert.equal(baseResult.lines, 2);
  const shifted = syntheticInstructions(0x2c0979n, 0x2c099fn, "jmp 2c0979", "jmp *%rax");
  const shiftedResult = analyzeDispatchBlock(shifted, 0x2c0900n);
  assert.equal(shiftedResult.mod64, 57);
  assert.equal(shiftedResult.bytes, 38);
  assert.equal(shiftedResult.lines, 2);
});

test("analyzeDispatchBlock accepts single-line blocks", () => {
  const aligned = syntheticInstructions(0x2d9600n, 0x2d9626n, "jmp 0x2d9600", "jmpq *%rax");
  const alignedResult = analyzeDispatchBlock(aligned, 0x2d9400n);
  assert.equal(alignedResult.mod64, 0);
  assert.equal(alignedResult.bytes, 38);
  assert.equal(alignedResult.lines, 1);
  const tail = syntheticInstructions(0x2d8cc9n, 0x2d8cefn, "jmp 0x2d8cc9", "jmpq *%rax");
  const tailResult = analyzeDispatchBlock(tail, 0x2d8900n);
  assert.equal(tailResult.mod64, 9);
  assert.equal(tailResult.bytes, 38);
  assert.equal(tailResult.lines, 1);
});

test("wind_bench_native places run_u32 dispatch block inside one 64-byte cache line", () => {
  const nmOutput = execFileSync(nmBin, ["-S", binary], {
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
  });
  const sym = findRunU32Symbol(nmOutput);
  const disasm = execFileSync(
    objdumpBin,
    [
      "-d",
      "--no-show-raw-insn",
      `--start-address=0x${sym.addr.toString(16)}`,
      `--stop-address=0x${(sym.addr + sym.size).toString(16)}`,
      binary,
    ],
    { encoding: "utf8", maxBuffer: 64 * 1024 * 1024 },
  );
  const result = analyzeDispatchBlock(parseDisassembly(disasm), sym.addr);
  assert.equal(
    result.lines,
    1,
    `run_u32 at 0x${sym.addr.toString(16)}, dispatch block at +0x${result.offset.toString(16)} (${result.mod64} mod 64), ${result.bytes} bytes from ${result.count} jumps spans ${result.lines} cache lines`,
  );
  assert.ok(result.bytes > 0);
  assert.ok(result.count >= 20);
});
