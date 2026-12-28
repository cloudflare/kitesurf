// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Each instruction gets exactly one purpose, and the purposes of known code are the right ones.

import assert from "node:assert/strict";
import { test } from "node:test";

import { effectOf, PURPOSE, purposesOfGale, purposesOfV8 } from "../purposes.mjs";
import { instructions, OP, readModule } from "../wasm.mjs";
import { purposesOfWasm } from "../wasm-purposes.mjs";
import { compiled } from "./compiled.mjs";

const PURPOSES = new Set(Object.values(PURPOSE));

// A loop over an array, as V8 16.0 compiles it for x86-64.
const V8_CODE = [
  ["push rbp", PURPOSE.frame],
  ["movq rbp,rsp", PURPOSE.frame],
  ["cmpq rsp,[r13-0x60]", PURPOSE.poll, "(external value (StackGuard::address_of_jslimit()))"],
  ["jna 0x1000  <+0x13da>", PURPOSE.poll],
  ["movq rax,[rbp+0x18]", PURPOSE.stack],
  ["testb rax,0x1", PURPOSE.typeCheck],
  ["jz 0x1000  <+0x700>", PURPOSE.typeCheck, "", "Smi"],
  ["movq rcx,0x2225e32d181", PURPOSE.shapeCheck, "object: 0x02225e32d181 <Map[40]>"],
  ["cmpq [rax-0x1],rcx", PURPOSE.shapeCheck],
  ["jnz 0x1000  <+0x725>", PURPOSE.shapeCheck, "", "wrong map"],
  ["movq rcx,[rax+0x1f]", PURPOSE.load],
  ["sarq rcx,32", PURPOSE.tag],
  ["movl r8,rcx", PURPOSE.move],
  ["cmpl r8,r11", PURPOSE.indexCheck],
  ["jnc 0x1000  <+0x72d>", PURPOSE.indexCheck, "", "out of bounds"],
  ["addl rcx,r8", PURPOSE.overflowCheck],
  ["jo 0x1000  <+0x735>", PURPOSE.overflowCheck, "", "overflow"],
  ["shlq rcx,32", PURPOSE.tag],
  ["movq [rax+0x1f],rcx", PURPOSE.store],
  ["cmpb [r13-0x4f]", PURPOSE.poll, "(external value (StackGuard::address_of_interrupt_request))"],
  ["jnz 0x1000  <+0x62e>", PURPOSE.poll],
  ["cmpl r8,0x61", PURPOSE.work],
  ["jc 0x1000  <+0x55b>", PURPOSE.work],
  ["call 0x2000  (StringAdd)", PURPOSE.call],
  ["retl", PURPOSE.frame],
];

test("V8's code for JavaScript", () => {
  const lines = V8_CODE.map(([text, , note = "", reason]) => ({ text, note, reason }));
  const found = purposesOfV8(lines).map(({ purpose }) => purpose);
  // An addition in front of `jo` is part of the program, and only the jump is the check.
  const expected = V8_CODE.map(([text, purpose]) =>
    text.startsWith("addl") ? PURPOSE.work : purpose,
  );
  assert.deepEqual(found, expected);
});

test("what an instruction does by itself", () => {
  const effects = (text) =>
    Object.entries(effectOf(text)).flatMap(([name, on]) => (on ? name : []));
  assert.deepEqual(effects("movq rcx,[rax+0x1f]"), ["load"]);
  assert.deepEqual(effects("movq [rax+0x1f],rcx"), ["store"]);
  assert.deepEqual(effects("addl [rax+0x1f],0x1"), ["load", "store"]);
  assert.deepEqual(effects("cmpq [rax-0x1],rcx"), ["load"]);
  assert.deepEqual(effects("movq rax,[rbp+0x18]"), ["stack"]);
  assert.deepEqual(effects("leaq r10,[rip+0x77e]"), []);
  assert.deepEqual(effects("jmp [r10+r14*8]"), ["load", "branch"]);
});

test("Gale's Wasm", () => {
  const { wasm } = compiled();
  const module = readModule(wasm);
  const functions = purposesOfWasm(module, (name) => name.startsWith("js:"));
  assert.ok(functions.size >= 4, `only ${functions.size} functions`);
  const seen = new Set();
  for (const [index, { code, purposes, again, steadyIn }] of functions) {
    const body = module.functions.find((one) => one.index === index);
    assert.deepEqual(code, instructions(module, body));
    for (const list of [purposes, again, steadyIn]) assert.equal(list.length, code.length);
    purposes.forEach((purpose, i) => {
      assert.ok(PURPOSES.has(purpose), `${purpose} at ${code[i].at} of function ${index}`);
      seen.add(purpose);
    });
  }
  // The script reads fields, calls methods and goes through an array. If the engine's layout
  // changes and is no longer recognized, these are missing.
  for (const name of ["address", "shapeCheck", "load", "store", "elements", "registers", "poll"]) {
    assert.ok(seen.has(PURPOSE[name]), `nothing is for: ${PURPOSE[name]}`);
  }
});

test("instructions end where the function ends", () => {
  const module = readModule(compiled().wasm);
  for (const body of module.functions) {
    const code = instructions(module, body);
    assert.equal(code.at(-1).op, OP.END);
    assert.equal(code.at(-1).at + body.from + 1, body.end);
  }
});

test("TurboFan's code for Wasm: what V8 adds, and the rest from the Wasm", () => {
  const size = { id: 1, title: "Load", properties: "tagged base, Uint64, offset: 40", inputs: [] };
  const limit = { id: 2, title: "WordBinop", properties: "[Sub, Word64]", inputs: [1] };
  const trap = { id: 3, title: "TrapIf", inputs: [2] };
  const load = { id: 4, title: "Load", properties: "offset: 0", inputs: [] };
  const code = [
    ["movq rbp,rsp", undefined, PURPOSE.frame],
    ["movq rcx,[rsi+0x27]", size, PURPOSE.memory],
    ["leaq rdi,[rcx-0x3]", limit, PURPOSE.boundsCheck],
    ["cmpq rbx,rdi", trap, PURPOSE.boundsCheck],
    ["jnc 0x1000  <+0xb2>", trap, PURPOSE.boundsCheck],
    ["cmpl [rdi+rbx*1],0x0", load, PURPOSE.shapeCheck],
    ["movq rbx,[rbp-0x20]", load, PURPOSE.stack],
    ["movl rax,rbx", load, PURPOSE.shapeCheck],
  ];
  const lines = code.map(([text, node]) => ({ text, node, position: 7, count: 1 }));
  const wasm = { indexOf: () => 0, purposes: [PURPOSE.shapeCheck], again: [true], steadyIn: [] };
  const nodes = new Map([size, limit, trap, load].map((node) => [node.id, node]));
  const found = purposesOfGale({ lines, nodes }, wasm);
  assert.deepEqual(
    found.map(({ purpose }) => purpose),
    code.map(([, , purpose]) => purpose),
  );
});
