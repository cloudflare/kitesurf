// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import assert from "node:assert/strict";
import test from "node:test";
import { addRunU32BranchHints } from "./wasm-branch-hints.mjs";
import { writeRealmImage } from "./realm-image.mjs";

const HEADER = Buffer.from([0, 0x61, 0x73, 0x6d, 1, 0, 0, 0]);
const RUN_U32 = "<wind[deadbeef]::vm::Vm>::run_u32";

function u32(value) {
  const out = [];
  let rest = value;
  do {
    const next = Math.floor(rest / 128);
    out.push((rest % 128) | (next > 0 ? 0x80 : 0));
    rest = next;
  } while (rest > 0);
  return Buffer.from(out);
}

function str(value) {
  const bytes = Buffer.from(value);
  return Buffer.concat([u32(bytes.length), bytes]);
}

function section(id, body) {
  const bytes = Buffer.isBuffer(body) ? body : Buffer.from(body);
  return Buffer.concat([Buffer.from([id]), u32(bytes.length), bytes]);
}

function bodyOf(code) {
  const bytes = [0x00];
  for (const byte of code) bytes.push(byte);
  bytes.push(0x0b);
  return Buffer.from(bytes);
}

function codeSection(bodies) {
  const parts = [u32(bodies.length)];
  for (const body of bodies) parts.push(u32(body.length), body);
  return section(10, Buffer.concat(parts));
}

function typeSection(types) {
  const parts = [u32(types.length)];
  for (const type of types) parts.push(Buffer.from(type));
  return section(1, Buffer.concat(parts));
}

function functionSection(indices) {
  const parts = [u32(indices.length)];
  for (const index of indices) parts.push(u32(index));
  return section(3, Buffer.concat(parts));
}

function importSection() {
  return section(2, Buffer.concat([u32(1), str("env"), str("imp"), Buffer.from([0x00]), u32(0)]));
}

function nameSection(entries) {
  const payload = [u32(entries.length)];
  for (const [index, name] of entries) payload.push(u32(index), str(name));
  const subsectionBody = Buffer.concat(payload);
  const subsection = Buffer.concat([Buffer.from([1]), u32(subsectionBody.length), subsectionBody]);
  return section(0, Buffer.concat([str("name"), subsection]));
}

function simpleModule({ bodies, names, includeName = true, memory = false }) {
  const parts = [
    HEADER,
    typeSection([[0x60, 0x00, 0x00]]),
    importSection(),
    functionSection(bodies.map(() => 0)),
  ];
  if (memory) parts.push(section(5, Buffer.from([1, 0, 1])));
  parts.push(codeSection(bodies));
  if (includeName) parts.push(nameSection(names));
  return Buffer.concat(parts);
}

function readU32(bytes, start) {
  let value = 0;
  let shift = 0;
  let at = start;
  for (;;) {
    const byte = bytes[at++];
    value += (byte & 0x7f) * 2 ** shift;
    if (byte < 0x80) return [value, at];
    shift += 7;
  }
}

function sectionsOf(wasm) {
  const sections = [];
  let at = 8;
  while (at < wasm.length) {
    const id = wasm[at++];
    const [size, next] = readU32(wasm, at);
    at = next;
    sections.push({ id, body: wasm.subarray(at, at + size) });
    at += size;
  }
  return sections;
}

function sectionName(body) {
  const [length, at] = readU32(body, 0);
  return Buffer.from(body.subarray(at, at + length)).toString("utf8");
}

function parseHintSection(body) {
  let [nameLength, at] = readU32(body, 0);
  const name = Buffer.from(body.subarray(at, at + nameLength)).toString("utf8");
  at += nameLength;
  let [funcCount, next] = readU32(body, at);
  assert.equal(funcCount, 1);
  at = next;
  let funcIndex;
  [funcIndex, at] = readU32(body, at);
  let hintCount;
  [hintCount, at] = readU32(body, at);
  const hints = [];
  for (let i = 0; i < hintCount; i += 1) {
    let off;
    [off, at] = readU32(body, at);
    assert.equal(body[at], 0x01);
    at += 1;
    hints.push([off, body[at]]);
    at += 1;
  }
  return { name, funcIndex, hintCount, hints };
}

function hintSections(wasm) {
  return sectionsOf(wasm).filter(
    (sectionEntry) =>
      sectionEntry.id === 0 && sectionName(sectionEntry.body) === "metadata.code.branch_hint",
  );
}

function assertHintBeforeCode(wasm) {
  const sections = sectionsOf(wasm);
  const hintAt = sections.findIndex(
    (sectionEntry) =>
      sectionEntry.id === 0 && sectionName(sectionEntry.body) === "metadata.code.branch_hint",
  );
  const codeAt = sections.findIndex((sectionEntry) => sectionEntry.id === 10);
  assert.ok(hintAt >= 0, "missing branch hint section");
  assert.equal(hintAt + 1, codeAt, "branch hint section is not immediately before Code");
  return parseHintSection(sections[hintAt].body);
}

function makeColdIfModule() {
  const code = [];
  const at = {};
  code.push(0x03, 0x40);
  code.push(0x02, 0x40);
  code.push(0x41, 0x00);
  code.push(0x0e, 0x01, 0x00, 0x01);
  code.push(0x0b);
  code.push(0x02, 0x40);
  code.push(0x41, 0x01);
  at.brIfUnreachable = code.length;
  code.push(0x0d, 0x00);
  code.push(0x00);
  code.push(0x0b);
  code.push(0x41, 0x01);
  at.ifCold = code.length;
  code.push(0x04, 0x40);
  code.push(0x10, 0x01);
  code.push(0x0f);
  code.push(0x0b);
  code.push(0x02, 0x40);
  code.push(0x41, 0x01);
  at.brIfReturn = code.length;
  code.push(0x0d, 0x00);
  code.push(0x0c, 0x01);
  code.push(0x0b);
  code.push(0x0f);
  code.push(0x0b);
  const runBody = bodyOf(code);
  const wasm = simpleModule({
    bodies: [bodyOf([]), runBody],
    names: [
      [1, "cold_slow"],
      [2, RUN_U32],
    ],
  });
  return { wasm, runBody, at };
}

test("cold call and return/unreachable branches get exact hints", () => {
  const { wasm, runBody, at } = makeColdIfModule();
  const result = addRunU32BranchHints(wasm);
  assert.equal(result.funcIndex, 2);
  assert.equal(result.hintCount, 3);
  assert.equal(result.addedBytes, result.wasm.length - wasm.length);
  const hint = assertHintBeforeCode(result.wasm);
  assert.equal(hint.funcIndex, 2);
  assert.equal(hint.hintCount, 3);
  assert.deepEqual(hint.hints, [
    [1 + at.brIfUnreachable, 1],
    [1 + at.ifCold, 0],
    [1 + at.brIfReturn, 0],
  ]);
  assert.equal(runBody[hint.hints[0][0]], 0x0d);
  assert.equal(runBody[hint.hints[1][0]], 0x04);
  assert.equal(runBody[hint.hints[2][0]], 0x0d);
  assert.equal(WebAssembly.validate(result.wasm), true);
});

test("non-cold dispatch calls are not deferred", () => {
  const code = [];
  const at = {};
  code.push(0x03, 0x40);
  code.push(0x02, 0x40);
  code.push(0x41, 0x00);
  code.push(0x0e, 0x01, 0x00, 0x00);
  code.push(0x0b);
  code.push(0x41, 0x01);
  at.ifExecExt = code.length;
  code.push(0x04, 0x40, 0x10, 0x01, 0x0b);
  code.push(0x41, 0x01);
  at.ifLoopRun = code.length;
  code.push(0x04, 0x40, 0x10, 0x02, 0x0b);
  code.push(0x41, 0x01);
  at.ifAppend = code.length;
  code.push(0x04, 0x40, 0x10, 0x03, 0x0b);
  code.push(0x41, 0x01);
  at.ifSetElemSlow = code.length;
  code.push(0x04, 0x40, 0x10, 0x04, 0x0b);
  code.push(0x41, 0x01);
  at.ifTypedSetView = code.length;
  code.push(0x04, 0x40, 0x10, 0x05, 0x0b);
  code.push(0x41, 0x01);
  at.ifRecordWrite = code.length;
  code.push(0x04, 0x40, 0x10, 0x06, 0x0b);
  code.push(0x41, 0x01);
  at.ifProtoInherited = code.length;
  code.push(0x04, 0x40, 0x10, 0x07, 0x0b);
  code.push(0x41, 0x01);
  at.ifCallKnown = code.length;
  code.push(0x04, 0x40, 0x10, 0x08, 0x0b);
  code.push(0x41, 0x01);
  at.ifCold = code.length;
  code.push(0x04, 0x40, 0x10, 0x09, 0x0b);
  code.push(0x0c, 0x00);
  code.push(0x0b);
  const runBody = bodyOf(code);
  const wasm = simpleModule({
    bodies: [
      bodyOf([]),
      bodyOf([]),
      bodyOf([]),
      bodyOf([]),
      bodyOf([]),
      bodyOf([]),
      bodyOf([]),
      bodyOf([]),
      bodyOf([]),
      runBody,
    ],
    names: [
      [1, "wind[deadbeef]::vm::ext::exec"],
      [2, "wind[deadbeef]::vm::ext::exec"],
      [3, "wind[deadbeef]::vm::fast_ops::append_array_element"],
      [4, "wind[deadbeef]::vm::packed::set_elem_slow"],
      [5, "wind[deadbeef]::vm::dispatch_cold::typed_set_view"],
      [
        6,
        "<wind[deadbeef]::heap::arena::Arena<wind[deadbeef]::heap::elements::ElementsKind>>::record_write_at",
      ],
      [7, "wind[deadbeef]::vm::ic::proto_cache::inherited"],
      [8, "wind[deadbeef]::vm::call::call_known_slot"],
      [9, "wind[deadbeef]::vm::dispatch_cold::backward_slow"],
      [10, RUN_U32],
    ],
  });
  const result = addRunU32BranchHints(wasm);
  assert.equal(result.funcIndex, 10);
  assert.equal(result.hintCount, 1);
  const hint = assertHintBeforeCode(result.wasm);
  assert.deepEqual(hint.hints, [[1 + at.ifCold, 0]]);
  for (const offset of [
    at.ifCold,
    at.ifExecExt,
    at.ifLoopRun,
    at.ifAppend,
    at.ifSetElemSlow,
    at.ifTypedSetView,
    at.ifRecordWrite,
    at.ifProtoInherited,
    at.ifCallKnown,
  ]) {
    assert.equal(runBody[1 + offset], 0x04);
  }
  assert.equal(WebAssembly.validate(result.wasm), true);
});

const STRICT_CALLEES = [
  ["extExec", "wind[deadbeef]::vm::ext::exec"],
  ["newClosureFastSlot", "wind[deadbeef]::vm::upvalue::create::new_closure_fast_slot"],
  ["newConstArrayFast", "wind[deadbeef]::vm::ext::fast::new_const_array_fast"],
  ["newArrayDirect", "wind[deadbeef]::vm::ext::fast::new_array_direct"],
  ["stepArrayIter", "wind[deadbeef]::vm::iter::builtin::fast::step_array_iter"],
  ["stepObjectIter", "wind[deadbeef]::vm::iter::resume::object::step_object_iter"],
  ["forInFast", "wind[deadbeef]::vm::iter::for_in::for_in_fast"],
  ["getElemByName", "wind[deadbeef]::vm::ic_cold::elements::get_elem_by_name"],
  ["setElemByName", "wind[deadbeef]::vm::ic_cold::elements::set_elem_by_name"],
  ["getElemSlow", "wind[deadbeef]::vm::packed::get_elem_slow"],
  ["setElemSlow", "wind[deadbeef]::vm::packed::set_elem_slow"],
  ["getAtRest", "wind[deadbeef]::vm::indexed_ops::get_at_rest"],
  ["setAtRest", "wind[deadbeef]::vm::indexed_ops::set_at_rest"],
  ["typedGetView", "wind[deadbeef]::vm::dispatch_cold::typed_get_view"],
  ["typedSetView", "wind[deadbeef]::vm::dispatch_cold::typed_set_view"],
  ["appendArrayElement", "wind[deadbeef]::vm::fast_ops::append_array_element"],
  ["setLoneElement", "wind[deadbeef]::vm::fast_ops::set_lone_element"],
  [
    "recordWriteAt",
    "<wind[deadbeef]::heap::arena::Arena<wind[deadbeef]::heap::elements::ElementsKind>>::record_write_at",
  ],
  ["protoInherited", "wind[deadbeef]::vm::ic::proto_cache::inherited"],
  ["callKnown", "wind[deadbeef]::vm::call::call_known"],
  ["callLeaf", "wind[deadbeef]::vm::call::call_leaf_slot"],
  ["callMap", "wind[deadbeef]::vm::call::call_map_slot"],
  ["pushApplyArgumentsFast", "wind[deadbeef]::vm::call::spread::push_apply_arguments_fast"],
  ["pushFnCallFast", "wind[deadbeef]::vm::call::enter::push_fn_call_fast_slot"],
  ["runLeafProto", "wind[deadbeef]::vm::call::leaf::run_leaf_proto"],
  ["runLeafCall", "wind[deadbeef]::vm::call::leaf::run_leaf_call"],
  ["returnValue", "wind[deadbeef]::vm::call_cold::return_value"],
  ["finishTrapUnusual", "wind[deadbeef]::vm::call::leave::finish_trap_unusual"],
  ["instanceOfFunction", "wind[deadbeef]::vm::instance_of::instance_of_function"],
];

function makeStrictModule(overrides = {}, { omitCallKey } = {}) {
  const entries = STRICT_CALLEES.map(([key, name]) => ({ key, name: overrides[key] ?? name }));
  const coldIndex = entries.length + 1;
  const runIndex = entries.length + 2;
  const bodies = entries.map(() => bodyOf([]));
  const names = entries.map((entry, i) => [i + 1, entry.name]);
  names.push([coldIndex, "wind[deadbeef]::vm::dispatch_cold::backward_slow"]);
  names.push([runIndex, RUN_U32]);
  const code = [];
  code.push(0x03, 0x40);
  code.push(0x02, 0x40);
  code.push(0x41, 0x00);
  code.push(0x0e, 0x01, 0x00, 0x00);
  code.push(0x0b);
  entries.forEach((entry, i) => {
    if (entry.key === omitCallKey) return;
    code.push(0x41, 0x01);
    code.push(0x04, 0x40, 0x10, i + 1, 0x0b);
  });
  code.push(0x41, 0x01);
  code.push(0x04, 0x40, 0x10, coldIndex, 0x0b);
  code.push(0x0c, 0x00);
  code.push(0x0b);
  bodies.push(bodyOf([]));
  bodies.push(bodyOf(code));
  return simpleModule({ bodies, names });
}

test("strict mode passes when every NON_COLD_CALL pattern is called directly by run_u32", () => {
  const withKnown = addRunU32BranchHints(makeStrictModule(), { strict: true });
  assert.equal(withKnown.hintCount, 1);
  assert.equal(WebAssembly.validate(withKnown.wasm), true);
  const withSlot = addRunU32BranchHints(
    makeStrictModule({ callKnown: "wind[deadbeef]::vm::call::call_known_slot" }),
    { strict: true },
  );
  assert.equal(withSlot.hintCount, 1);
  assert.equal(WebAssembly.validate(withSlot.wasm), true);
});

test("strict mode fails when a NON_COLD_CALL pattern is renamed or not called by run_u32", () => {
  const renamed = makeStrictModule({
    callKnown: "wind[deadbeef]::vm::call::call_known_other",
  });
  assert.throws(
    () => addRunU32BranchHints(renamed, { strict: true }),
    /unmatched NON_COLD_CALL.*call_known/i,
  );
  assert.equal(addRunU32BranchHints(renamed).hintCount, 2);
  const halfRenamed = makeStrictModule({
    setElemSlow: "wind[deadbeef]::vm::packed::set_elem_other",
  });
  assert.throws(
    () => addRunU32BranchHints(halfRenamed, { strict: true }),
    /vm::packed::set_elem_slow\$/,
  );
  const omitted = makeStrictModule({}, { omitCallKey: "returnValue" });
  assert.throws(
    () => addRunU32BranchHints(omitted, { strict: true }),
    /vm::call_cold::return_value\$/,
  );
});

test("hints only run_u32 when run_u32_slow is also present", () => {
  const code = [];
  code.push(0x03, 0x40);
  code.push(0x02, 0x40);
  code.push(0x41, 0x00);
  code.push(0x0e, 0x01, 0x00, 0x00);
  code.push(0x0b);
  code.push(0x41, 0x01);
  code.push(0x04, 0x40, 0x10, 0x01, 0x0b);
  code.push(0x0c, 0x00);
  code.push(0x0b);
  const runBody = bodyOf(code);
  const wasm = simpleModule({
    bodies: [bodyOf([]), runBody, runBody],
    names: [
      [1, "cold_slow"],
      [2, RUN_U32],
      [3, "<wind[deadbeef]::vm::Vm>::run_u32_slow"],
    ],
  });
  const result = addRunU32BranchHints(wasm);
  assert.equal(result.funcIndex, 2);
  assert.equal(result.hintCount, 1);
  const hint = assertHintBeforeCode(result.wasm);
  assert.equal(hint.funcIndex, 2);
  assert.equal(hint.hintCount, 1);
  assert.equal(hintSections(result.wasm).length, 1);
  assert.equal(WebAssembly.validate(result.wasm), true);
});

test("branch hints are deterministic and idempotent", () => {
  const { wasm } = makeColdIfModule();
  const first = addRunU32BranchHints(wasm);
  const second = addRunU32BranchHints(wasm);
  assert.ok(first.wasm.equals(second.wasm));
  const again = addRunU32BranchHints(first.wasm);
  assert.ok(first.wasm.equals(again.wasm));
  assert.equal(again.addedBytes, 0);
  assert.equal(hintSections(again.wasm).length, 1);
});

test("refuses modules without a usable run_u32", () => {
  const missingName = simpleModule({
    bodies: [bodyOf([])],
    names: [[1, RUN_U32]],
    includeName: false,
  });
  assert.throws(() => addRunU32BranchHints(missingName), /run_u32|name section/i);

  const noRunU32 = simpleModule({ bodies: [bodyOf([])], names: [[1, "cold_slow"]] });
  assert.throws(() => addRunU32BranchHints(noRunU32), /run_u32/i);

  const duplicate = simpleModule({
    bodies: [bodyOf([]), bodyOf([])],
    names: [
      [1, RUN_U32],
      [2, RUN_U32],
    ],
  });
  assert.throws(() => addRunU32BranchHints(duplicate), /expected 1|multiple/i);

  const noLoopTable = simpleModule({
    bodies: [bodyOf([0x03, 0x40, 0x0b])],
    names: [[1, RUN_U32]],
  });
  assert.throws(() => addRunU32BranchHints(noLoopTable), /br_table|loop/i);
});

function makeRealmModule() {
  const runCode = [];
  runCode.push(0x03, 0x40);
  runCode.push(0x02, 0x40);
  runCode.push(0x41, 0x00);
  runCode.push(0x0e, 0x01, 0x00, 0x00);
  runCode.push(0x0b);
  runCode.push(0x41, 0x01);
  runCode.push(0x04, 0x40, 0x10, 0x02, 0x0b);
  runCode.push(0x0c, 0x00);
  runCode.push(0x0b);
  const prepareBody = Buffer.from([0x00, 0x41, 0x01, 0x0b]);
  const runBody = bodyOf(runCode);
  const coldBody = bodyOf([]);
  const exports = [u32(3)];
  exports.push(str("memory"), Buffer.from([0x02, 0x00]));
  exports.push(str("table"), Buffer.from([0x01, 0x00]));
  exports.push(str("ks_prepare_realm"), Buffer.from([0x00, 0x00]));
  const data = [u32(1), Buffer.from([0x00]), Buffer.from([0x41, 0x80, 0x08, 0x0b]), u32(1)];
  data.push(Buffer.from([5]));
  return Buffer.concat([
    HEADER,
    typeSection([
      [0x60, 0x00, 0x00],
      [0x60, 0x00, 0x01, 0x7f],
    ]),
    functionSection([1, 0, 0]),
    section(4, Buffer.from([1, 0x70, 0x00, 0x01])),
    section(5, Buffer.from([1, 0x00, 0x01])),
    section(6, Buffer.from([1, 0x7f, 0x01, 0x41, 0x80, 0x08, 0x0b])),
    section(7, Buffer.concat(exports)),
    section(12, u32(1)),
    codeSection([prepareBody, runBody, coldBody]),
    section(11, Buffer.concat(data)),
    nameSection([
      [0, "ks_prepare_realm"],
      [1, RUN_U32],
      [2, "cold_slow"],
    ]),
  ]);
}

test("writeRealmImage preserves the branch hint section before Code", () => {
  const input = makeRealmModule();
  const hinted = addRunU32BranchHints(input);
  assert.equal(hinted.funcIndex, 1);
  assert.ok(hinted.hintCount > 0);
  const { image } = writeRealmImage(hinted.wasm);
  assert.equal(WebAssembly.validate(image), true);
  const hint = assertHintBeforeCode(image);
  assert.equal(hint.funcIndex, hinted.funcIndex);
  assert.equal(hint.hintCount, hinted.hintCount);
});

test("extended opcodes decode to the exact hint offset", () => {
  const code = [];
  const at = {};
  code.push(0x03, 0x40);
  code.push(0x02, 0x40);
  code.push(0x41, 0x00);
  code.push(0x0e, 0x01, 0x00, 0x00);
  code.push(0x0b);
  code.push(0xfd, 0x0c);
  for (let i = 0; i < 16; i += 1) code.push(0);
  code.push(0x1a);
  code.push(0x41, 0x00, 0xfd, 0x00, 0x04, 0x00, 0x1a);
  code.push(0x44);
  for (let i = 0; i < 8; i += 1) code.push(0);
  code.push(0xfc, 0x02, 0x1a);
  code.push(0x41, 0x00, 0x41, 0x00, 0x41, 0x00);
  code.push(0xfc, 0x0a, 0x00, 0x00);
  code.push(0x41, 0x01);
  at.ifCold = code.length;
  code.push(0x04, 0x40, 0x10, 0x01, 0x0b);
  code.push(0x0c, 0x00);
  code.push(0x0b);
  const runBody = bodyOf(code);
  const wasm = simpleModule({
    bodies: [bodyOf([]), runBody],
    names: [
      [1, "cold_slow"],
      [2, RUN_U32],
    ],
    memory: true,
  });
  const result = addRunU32BranchHints(wasm);
  assert.equal(result.funcIndex, 2);
  assert.equal(result.hintCount, 1);
  const hint = assertHintBeforeCode(result.wasm);
  assert.deepEqual(hint.hints, [[1 + at.ifCold, 0]]);
  assert.equal(runBody[1 + at.ifCold], 0x04);
  assert.equal(WebAssembly.validate(result.wasm), true);
});
