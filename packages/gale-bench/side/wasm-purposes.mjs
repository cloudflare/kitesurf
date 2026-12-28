// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// What each instruction of Gale's Wasm is for. It is read from the Wasm alone, so it works for any
// build: the addresses say what is loaded (`cells + number * 16` is an object, its first word the
// shape), and what a branch compares says what it checks. For that, the code is run on descriptions
// of values in place of values. The layout is that of `packages/wind/src/heap` and `vm/gale`.

import { coldBranches, isColdHelper } from "./cold-branches.mjs";
import { PURPOSE } from "./purposes.mjs";
import { instructions, MEMORY_INIT, OP, signature } from "./wasm.mjs";

// The engine's own variables lie at fixed addresses above this.
const FIRST_STATIC = 0xffff;
// Values from here on are not numbers: their upper bits say what they are.
const FIRST_TAG = 0xfff0000000000000n;
const TAG_SHIFT = 47n;
/** Compiled functions get the base of their registers, the depth of the stack, and arguments. */
const PARAMETERS = ["base", "depth", "parameter", "parameter", "parameter"];
const MAX_DEPTH = 12;
/** How many instructions a look for an array's elements has at most. */
const LOOKUP_LENGTH = 40;

// How an index is scaled says which of the engine's tables an address belongs to.
const TABLES = { cells: "shl 4", elements: "mul 24", frames: "mul 40", registers: "shl 3" };
const SCALE_DISTANCE = 5;

// Helpers that change nothing which compiled code remembers. Whether Gale knows that is another
// question.
const PURE_HELPER = new RegExp(
  "^h_(strlen|char_code|char|char_at|truthy|strict_eq|typeof|same_value|canon|has_own|get_elem" +
    "|toint32|alloc|array|concat|wrote\\w*|map_get|map_has|push_slot|keys|in)$",
);

const PURPOSE_OF_VALUE = {
  object: PURPOSE.address,
  outOfLine: PURPOSE.address,
  record: PURPOSE.elements,
  recordTag: PURPOSE.elements,
  data: PURPOSE.elements,
  length: PURPOSE.elements,
  array: PURPOSE.elements,
  frame: PURPOSE.registers,
  registers: PURPOSE.registers,
  property: PURPOSE.load,
  element: PURPOSE.load,
  shape: PURPOSE.shapeCheck,
  header: PURPOSE.shapeCheck,
  prototype: PURPOSE.methodGuard,
  place: PURPOSE.methodGuard,
};

/** What a load from an object gives, by its offset. The rest are properties. */
const OBJECT_WORDS = {
  0: "shape",
  4: "prototype",
  8: "array",
  12: "outOfLineAddress",
  24: "header",
  25: "header",
  26: "header",
  27: "header",
};
const RECORD_WORDS = { 0: "recordTag", 8: "data", 12: "length" };
const HEADER_OFFSETS = [24, 27];

const isTag = (value) => value?.kind === "constant" && value.value >= FIRST_TAG;
const scaleAt = (code, i) => {
  const { op } = code[i];
  const scaled = op === OP.I32_SHL || op === OP.I32_MUL;
  if (!scaled || code[i + 1]?.op !== OP.I32_ADD || code[i - 1].op !== OP.I32_CONST) return null;
  return `${op === OP.I32_SHL ? "shl" : "mul"} ${code[i - 1].value}`;
};

/** Where the engine keeps the starts of its tables, from how the code uses these addresses. */
function findTables(functions) {
  const uses = new Map(Object.values(TABLES).map((scale) => [scale, new Map()]));
  const use = (code, from, address) => {
    for (let i = from + 1; i <= from + SCALE_DISTANCE && i < code.length; i++) {
      const scale = scaleAt(code, i);
      if (!scale) continue;
      const counts = uses.get(scale);
      counts?.set(address, (counts.get(address) ?? 0) + 1);
      return;
    }
  };
  for (const code of functions) {
    const inLocals = new Map();
    code.forEach(({ op, offset, index }, i) => {
      if (op === OP.I32_LOAD && offset > FIRST_STATIC && code[i - 1]?.op === OP.I32_CONST) {
        const next = code[i + 1];
        if (next?.op === OP.LOCAL_SET || next?.op === OP.LOCAL_TEE)
          inLocals.set(next.index, offset);
        use(code, i, offset);
      }
      if (op === OP.LOCAL_GET && inLocals.has(index)) use(code, i, inLocals.get(index));
    });
  }
  const most = (counts) => [...counts].sort((a, b) => b[1] - a[1])[0]?.[0];
  return Object.fromEntries(
    Object.entries(TABLES).map(([table, scale]) => [table, most(uses.get(scale))]),
  );
}

function findLoops(module, code) {
  const loops = [];
  const open = [];
  code.forEach(({ op, index, callee }, i) => {
    if (op === OP.BLOCK || op === OP.IF) open.push(null);
    else if (op === OP.LOOP)
      open.push({ from: i, at: code[i].at, writes: new Set(), calls: false });
    else if (op === OP.END && open.length) {
      const loop = open.pop();
      if (loop) loops.push({ ...loop, to: i });
    } else if (op === OP.LOCAL_SET || op === OP.LOCAL_TEE) {
      for (const loop of open) loop?.writes.add(index);
    } else if (op === OP.CALL && !isHarmless(module, callee)) {
      for (const loop of open) if (loop) loop.calls = true;
    }
  });
  return loops;
}

const isHarmless = (module, callee) =>
  isColdHelper(module, callee) || PURE_HELPER.test(module.imports[callee]?.name ?? "");

/** Whether one of these kinds went into a value. */
function comesFrom(value, kinds, depth = 0) {
  if (!value || depth === MAX_DEPTH) return false;
  if (kinds.includes(value.kind)) return true;
  return value.inputs.some((input) => comesFrom(input, kinds, depth + 1));
}

const QUESTIONS = [
  [["extended"], PURPOSE.overflowCheck],
  [["place"], PURPOSE.methodGuard],
  [["shape", "header", "prototype"], PURPOSE.shapeCheck],
  [["tag"], PURPOSE.typeCheck],
  [["length"], PURPOSE.indexCheck],
  [["recordTag", "array"], PURPOSE.elements],
];

/** What a condition asks, or undefined when it belongs to the program. */
function questionOf(condition) {
  const has = (...kinds) => comesFrom(condition, kinds);
  if (has("depth") && !has("property", "header", "shape")) return PURPOSE.poll;
  const known = QUESTIONS.find(([kinds]) => has(...kinds));
  if (known) return known[1];
  return has("static") && !has("property", "parameter") ? PURPOSE.poll : undefined;
}

const unwrap = (value) => {
  while (value?.kind === "wrapped") value = value.inputs[0];
  return value;
};

/** The value whose shape, tag or elements a condition looks at. */
function subjectOf(value, depth = 0) {
  if (!value || depth === MAX_DEPTH) return undefined;
  if (["shape", "header", "prototype", "array"].includes(value.kind)) return value.of;
  if (value.kind === "tag") return unwrap(value.inputs[0])?.id ?? value.inputs[1]?.id;
  for (const input of value.inputs) {
    const subject = subjectOf(input, depth + 1);
    if (subject) return subject;
  }
  return undefined;
}

// Instructions with two inputs and one result. Comparisons with zero have one.
const TWO_INPUTS = [
  [0x46, 0x4f],
  [0x51, 0x66],
  [0x6a, 0x78],
  [0x7c, 0x8a],
  [0x92, 0x98],
  [0xa0, 0xa6],
];
const PLAIN_KINDS = { [OP.I32_ADD]: "sum", [OP.I32_SHL]: "scaled", [OP.I32_MUL]: "scaled" };

/**
 * One function. A value has a `kind`, the `places` of the instructions that make it and that have
 * no purpose yet, its `inputs`, and an `id` that stays the same when it goes through a local.
 */
class FunctionReader {
  constructor(module, tables, body, code) {
    this.module = module;
    this.tables = tables;
    this.code = code;
    this.cold = coldBranches(module, code);
    this.loops = findLoops(module, code);
    this.purposes = Array(code.length).fill(undefined);
    this.stack = [];
    this.checks = [];
    this.lookups = [];
    this.locals = PARAMETERS.map((kind) => ({ kind, places: [], inputs: [] }));
    code.forEach((instruction, i) => this.#step(instruction, i));
    this.#findRepeats();
  }

  /** @returns {any} */
  result() {
    const starts = this.code.map(({ at }) => at);
    return {
      code: this.code,
      purposes: this.purposes.map((purpose) => purpose ?? PURPOSE.work),
      again: this.again,
      steadyIn: this.steadyIn,
      indexOf(position) {
        let low = 0;
        let high = starts.length;
        while (low < high) {
          const middle = (low + high) >> 1;
          if (starts[middle] <= position) low = middle + 1;
          else high = middle;
        }
        return low - 1;
      },
    };
  }

  #push(kind, i, inputs = [], more = {}) {
    const places = [i, ...inputs.flatMap((input) => input.places)];
    this.stack.push({ kind, places, inputs, ...more });
  }

  #pop() {
    return this.stack.pop() ?? { kind: "unknown", places: [], inputs: [] };
  }

  /** The first purpose that an instruction gets counts. */
  #give(value, purpose) {
    for (const place of value.places) this.purposes[place] ??= purpose;
  }

  #giveAll(purpose, count = this.stack.length) {
    for (let k = 0; k < count && this.stack.length; k++) this.#give(this.#pop(), purpose);
  }

  #step(instruction, i) {
    const { op } = instruction;
    if (op === OP.LOCAL_GET) this.#readLocal(instruction, i);
    else if (op === OP.LOCAL_SET || op === OP.LOCAL_TEE) this.#writeLocal(instruction, i);
    else if (op >= OP.I32_CONST && op <= OP.F64_CONST) this.#readConstant(instruction, i);
    else if (op >= OP.I32_LOAD && op <= OP.LAST_LOAD) this.#load(instruction, i);
    else if (op >= OP.I32_STORE && op <= OP.LAST_STORE) this.#store(instruction, i);
    else if (op === OP.BR_IF || op === OP.IF) this.#branch(instruction, i);
    else if (op >= OP.CALL && op <= OP.RETURN_CALL_INDIRECT) this.#call(instruction, i);
    else if (this.#control(op, i)) return;
    else if (op === OP.SELECT) this.#push("result", i, [this.#pop(), this.#pop(), this.#pop()]);
    else if (op === OP.MEMORY_SIZE) this.#push("result", i);
    else if (TWO_INPUTS.some(([from, to]) => op >= from && op <= to)) this.#combine(op, i);
    else this.#convert(op, i);
  }

  #readLocal({ index }, i) {
    const value = this.locals[index] ?? { kind: "local", inputs: [] };
    this.stack.push({ ...value, places: [i], id: value.id ?? `local ${index}` });
  }

  #writeLocal({ op, index }, i) {
    const value = this.#pop();
    value.places.push(i);
    let purpose = PURPOSE_OF_VALUE[this.#meaning(value)];
    if (value.kind === "static") {
      const { cells, frames, registers } = this.tables;
      purpose = PURPOSE.global;
      if (value.address === cells) purpose = PURPOSE.address;
      if (value.address === frames || value.address === registers) purpose = PURPOSE.registers;
    }
    this.#give(value, purpose ?? questionOf(value) ?? PURPOSE.work);
    this.locals[index] = { ...value, places: [], id: `made at ${i}`, madeAt: i };
    if (op === OP.LOCAL_TEE) this.stack.push({ ...this.locals[index] });
  }

  #readConstant({ op, value }, i) {
    // Tags are recognized by the bits of their 64-bit constants.
    const bits = op === OP.I64_CONST ? BigInt.asUintN(64, value) : value;
    this.#push("constant", i, [], { value: bits });
  }

  /** Which of the engine's structures an address points to, or the kind of any other value. */
  #meaning(value) {
    if (value.kind !== "sum") return value.kind;
    const [a, b] = value.inputs;
    for (const [start, index] of [
      [a, b],
      [b, a],
    ]) {
      const table = Object.keys(TABLES).find((name) => this.tables[name] === start.address);
      if (start.kind === "static" && table && index.kind === "scaled") {
        const scale = Number(index.inputs[1].value);
        if (scale !== Number(TABLES[table].split(" ")[1])) continue;
        return { cells: "object", elements: "record", frames: "frame", registers: "registers" }[
          table
        ];
      }
      // Properties for which an object has no room lie among the cells as well.
      if (start.kind === "static" && table === "cells") return "outOfLine";
      if (start.kind === "data") return "elementAddress";
    }
    return value.kind;
  }

  #load({ op, offset }, i) {
    const address = this.#pop();
    if (address.kind === "constant" && Number(address.value) === 0 && offset > FIRST_STATIC) {
      const kind = op === OP.I64_LOAD ? "place" : "static";
      this.#push(kind, i, [address], { address: offset });
      return;
    }
    const kind =
      {
        object: OBJECT_WORDS[offset] ?? "property",
        outOfLine: "property",
        record: RECORD_WORDS[offset] ?? "recordTag",
        elementAddress: "element",
        registers: "register",
        frame: "frameWord",
      }[this.#meaning(address)] ?? "loaded";
    const of = this.#ownerOf(address);
    if (kind === "array") this.lookups.push({ i, of });
    this.#push(kind, i, [address], { of });
  }

  /** The number that an address was made from. */
  #ownerOf(address) {
    const index = address.inputs.find(({ kind }) => kind === "scaled");
    return unwrap(index?.inputs[0])?.id ?? address.id;
  }

  #store({ offset }, i) {
    const value = this.#pop();
    const address = this.#pop();
    const meaning = this.#meaning(address);
    const toStatic = Number(address.value) === 0 && offset > FIRST_STATIC;
    let purpose = PURPOSE.work;
    if (toStatic || meaning === "registers" || meaning === "frame") purpose = PURPOSE.registers;
    else if (["object", "outOfLine", "elementAddress", "record"].includes(meaning)) {
      purpose =
        HEADER_OFFSETS.includes(offset) && meaning !== "elementAddress"
          ? PURPOSE.barrier
          : PURPOSE.store;
    }
    this.purposes[i] = purpose;
    this.#give(address, meaning === "object" ? PURPOSE.address : purpose);
    this.#give(value, purpose === PURPOSE.store ? PURPOSE.work : purpose);
  }

  #branch({ at }, i) {
    const condition = this.#pop();
    const question = questionOf(condition);
    const isCheck = this.cold.has(at);
    const always = [PURPOSE.shapeCheck, PURPOSE.typeCheck, PURPOSE.methodGuard].includes(question);
    let purpose = question ?? PURPOSE.otherCheck;
    const own = always || question === PURPOSE.elements || question === PURPOSE.poll;
    if (!isCheck && !own) purpose = PURPOSE.work;
    condition.places.push(i);
    this.#give(condition, purpose);
    if (isCheck || always) {
      this.checks.push({ i, purpose, of: subjectOf(condition), places: condition.places });
    }
  }

  #call({ op, callee, type }, i) {
    const indirect = callee === undefined;
    const [parameters, results] = indirect
      ? this.module.types[type]
      : signature(this.module, callee);
    const own = !indirect && callee >= this.module.imports.length;
    this.purposes[i] = own ? PURPOSE.call : PURPOSE.helper;
    this.#giveAll(this.purposes[i], parameters + (indirect ? 1 : 0));
    const returns = op === OP.CALL || op === OP.CALL_INDIRECT;
    if (returns && results) this.stack.push({ kind: "result", places: [], inputs: [], id: `${i}` });
  }

  /** @returns {boolean} */
  #control(op, i) {
    if (op === OP.LOOP) {
      this.purposes[i] = PURPOSE.poll;
      const loop = this.loops.find(({ from }) => from === i);
      for (const index of loop?.writes ?? []) {
        const id = `round ${i} of ${index}`;
        this.locals[index] = { kind: "local", id, places: [], inputs: [], madeAt: i };
      }
    } else if ([OP.RETURN, OP.BR, OP.BR_TABLE, OP.UNREACHABLE].includes(op)) {
      this.purposes[i] = PURPOSE.work;
      this.#giveAll(PURPOSE.work);
    } else if (op === OP.BLOCK || op === OP.ELSE || op === OP.END) {
      this.purposes[i] = PURPOSE.work;
      if (op === OP.ELSE) this.stack.length = 0;
    } else if (op === OP.DROP) {
      this.purposes[i] = PURPOSE.work;
      this.#giveAll(PURPOSE.work, 1);
    } else if (op === OP.BULK && this.code[i].kind >= MEMORY_INIT) {
      this.purposes[i] = PURPOSE.work;
      this.#giveAll(PURPOSE.work, 3);
    } else return false;
    return true;
  }

  #combine(op, i) {
    const right = this.#pop();
    const left = this.#pop();
    let kind = PLAIN_KINDS[op] ?? "result";
    if (op === OP.I64_SHR_U && right.value === TAG_SHIFT) kind = "tag";
    if ((op === OP.I64_LT_U || op === OP.I64_GE_U) && isTag(right)) kind = "tag";
    if ((op === OP.I64_EQ || op === OP.I64_NE) && (isTag(left) || isTag(right))) kind = "tag";
    this.#push(kind, i, [left, right]);
  }

  #convert(op, i) {
    const input = this.#pop();
    const changesWidth = [OP.I32_WRAP, OP.I64_EXTEND_S, OP.I64_EXTEND_U].includes(op);
    let kind = "result";
    if (changesWidth) kind = input.kind === "tag" ? "tag" : "wrapped";
    // A sum is checked for overflow by extending its lower half again.
    const wrapped = op === OP.I64_EXTEND_S && input.kind === "wrapped";
    if (op === OP.I64_EXTEND32_S || wrapped) kind = "extended";
    this.#push(kind, i, [input], op === OP.I32_WRAP ? { id: input.id } : {});
  }

  /** The loop around `i`, if nothing in it can change what is known about the value. */
  #steadyLoop(i, id) {
    const around = this.loops.filter(({ from, to }) => from < i && i < to);
    const loop = around.sort((a, b) => b.from - a.from)[0];
    if (!loop || loop.calls || id === undefined) return undefined;
    const changed = /^(?:made at|round) (\d+)/.exec(id);
    return changed && Number(changed[1]) >= loop.from ? undefined : loop.at;
  }

  /** Finds checks and looks for elements that the function has done before for the same value. */
  #findRepeats() {
    this.again = Array(this.code.length).fill(false);
    this.steadyIn = Array(this.code.length).fill(undefined);
    const repeated = (seen, key, id, i, places) => {
      if (id !== undefined && seen.has(key)) for (const k of places) this.again[k] = true;
      else {
        const loop = this.#steadyLoop(i, id);
        for (const k of places) this.steadyIn[k] = loop;
      }
      seen.add(key);
    };
    const checked = new Set();
    for (const { i, purpose, of, places } of this.checks) {
      repeated(checked, `${purpose} ${of}`, of, i, places);
    }
    const arrays = new Set();
    this.lookups.forEach(({ i, of }, n) => {
      const end = Math.min(this.lookups[n + 1]?.i ?? this.code.length, i + LOOKUP_LENGTH);
      const places = [];
      for (let k = i - 1; k < end && this.purposes[k]; k++) {
        if (this.purposes[k] === PURPOSE.elements) places.push(k);
      }
      repeated(arrays, of, of, i, places);
    });
  }
}

// `purposes` has one entry for each instruction, `again` says whether it repeats what the function
// did before, and `steadyIn` in which loop it finds the same in each round.

/** The purposes for each function whose name is wanted. @returns {Map<number, any>} */
export function purposesOfWasm(module, isWanted) {
  const code = new Map(module.functions.map((body) => [body, instructions(module, body)]));
  const tables = findTables([...code.values()]);
  const wanted = module.functions.filter(({ index }) => isWanted(module.names.get(index) ?? ""));
  return new Map(
    wanted.map((body) => [
      body.index,
      new FunctionReader(module, tables, body, code.get(body)).result(),
    ]),
  );
}
