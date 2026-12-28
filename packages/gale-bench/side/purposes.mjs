// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// What each machine instruction is for. Each gets exactly one of these purposes.

export const PURPOSE = {
  load: "loads of the program",
  store: "stores of the program",
  work: "calculation and branches",
  shapeCheck: "shape check",
  typeCheck: "type check",
  indexCheck: "index check",
  overflowCheck: "overflow check",
  otherCheck: "other check",
  methodGuard: "method guard",
  tag: "tag and untag",
  call: "call",
  frame: "start and end of a function",
  poll: "start and loop checks",
  stack: "values on the stack",
  constant: "constants",
  move: "moves between registers",
  // Only Gale's code has these.
  boundsCheck: "bounds check",
  memory: "start and size of memory",
  address: "address of an object from its number",
  elements: "finding an array's elements",
  global: "global variable",
  registers: "registers and frames for the interpreter",
  barrier: "write barrier",
  helper: "helper call",
};

const MEMORY_OPERAND = /\[[^\]]*\]/;
const STACK_OPERAND = /\[(rbp|rsp)[^\]]*\]/;
const COMPARISON = /^(cmp|test|v?ucomi|v?comi|bt)/;
const CONDITIONAL_JUMP = /^j(?!mp)/;

/**
 * What an instruction does by itself.
 * @returns {{load: boolean, store: boolean, branch: boolean, call: boolean, stack: boolean}}
 */
export function effectOf(text) {
  const name = text.split(" ", 1)[0];
  const operands = text.slice(name.length + 1);
  const effect = {
    load: false,
    store: false,
    branch: name.startsWith("j"),
    call: name.startsWith("call"),
    stack: /^(push|pop)/.test(name),
  };
  if (effect.stack || !MEMORY_OPERAND.test(operands) || /^(lea|nop)/.test(name)) return effect;
  if (STACK_OPERAND.test(operands)) return { ...effect, stack: true };
  const writes = MEMORY_OPERAND.test(operands.split(",")[0]);
  if (writes && !effect.branch && !effect.call && !COMPARISON.test(name)) {
    return { ...effect, store: true, load: !/^v?mov/.test(name) };
  }
  return { ...effect, load: true };
}

// ---- V8's code for JavaScript ----

const REASONS = [
  [/map/, PURPOSE.shapeCheck],
  [/overflow|lost precision|minus zero|division/, PURPOSE.overflowCheck],
  [/bounds/, PURPOSE.indexCheck],
  [
    /^(not a |Smi|not |.*(Smi|heap number|Number|String|Symbol|BigInt|Oddball|Receiver))/i,
    PURPOSE.typeCheck,
  ],
];
const purposeOfReason = (reason) =>
  REASONS.find(([pattern]) => pattern.test(reason))?.[1] ?? PURPOSE.otherCheck;

// `r13` holds V8's roots, among them the limit of the stack and the request to stop. An object's
// map is at its address minus the tag 1.
const POLL = /^cmp[lq] rsp,\[r13|^cmpb \[r13/;
const COMPARES_MAP = /^cmp[lq] \[\w+-0x1\]/;
const LOADS_MAP = /^movq \w+,\[\w+-0x1\]$/;
const TESTS_TAG = /^testb \w+,0x1$/;
const TAGS = /^(sarq|shlq) \w+,32$/;
const FRAME = new RegExp(
  "^(push rbp|movq rbp,rsp|movq rsp,rbp|pop rbp|retl|ret 0x|subq rsp|addq rsp|push r(si|di|ax)$" +
    "|pop r10|leaq rsp,\\[rsp|push r10|movq rcx,\\[rbp-0x18\\]$)",
);
/** How far behind the load of an expected map its comparison can be. */
const MAP_DISTANCE = 12;

function comparisonWith(lines, i) {
  const register = /^movq (\w+),/.exec(lines[i].text)?.[1];
  if (!register) return -1;
  const compares = new RegExp(`^cmp[lq] .*\\b${register}\\b`);
  const distance = lines
    .slice(i + 1, i + MAP_DISTANCE)
    .findIndex(({ text }) => compares.test(text));
  return distance < 0 ? -1 : i + 1 + distance;
}

function purposeByForm({ text, gap }) {
  const effect = effectOf(text);
  if (effect.stack) return PURPOSE.stack;
  if (/^mov[lq] \w+,(0x|\[rip)/.test(text) || (gap && text.startsWith("xor"))) {
    return PURPOSE.constant;
  }
  if (gap || /^mov[lq] r\w+,r\w+$|^v?movap/.test(text)) return PURPOSE.move;
  if (effect.load && !/cmp|test/.test(text)) return PURPOSE.load;
  return effect.store ? PURPOSE.store : PURPOSE.work;
}

/** One purpose for each line of V8's code for JavaScript. @returns {{purpose: string}[]} */
export function purposesOfV8(lines) {
  const found = Array(lines.length).fill(null);
  // A check is a comparison and the jump behind it. The first rule that fits counts.
  const set = (i, purpose, withJump = false) => {
    if (i < 0 || i >= lines.length) return;
    found[i] ??= purpose;
    if (withJump && CONDITIONAL_JUMP.test(lines[i + 1]?.text)) found[i + 1] ??= purpose;
  };
  lines.forEach(({ text, note, reason }, i) => {
    if (reason) {
      set(i, purposeOfReason(reason));
      if (COMPARISON.test(lines[i - 1]?.text)) set(i - 1, purposeOfReason(reason));
    }
    if (note.includes("<Map")) {
      const comparison = comparisonWith(lines, i);
      if (comparison > 0) set(i, PURPOSE.shapeCheck);
      set(comparison, PURPOSE.shapeCheck, true);
    }
    if (COMPARES_MAP.test(text)) set(i, PURPOSE.shapeCheck, true);
    if (LOADS_MAP.test(text)) set(i, PURPOSE.shapeCheck);
    if (POLL.test(text)) set(i, PURPOSE.poll, true);
    if (TESTS_TAG.test(text)) set(i, PURPOSE.typeCheck, true);
    if (text.startsWith("jo ")) set(i, PURPOSE.overflowCheck);
    if (TAGS.test(text)) set(i, PURPOSE.tag);
    if (text.startsWith("call")) set(i, PURPOSE.call);
    if (FRAME.test(text)) set(i, PURPOSE.frame);
    // The number of arguments, which says how much of the stack to drop.
    if (/^cmpq rcx,/.test(text) && /^jg/.test(lines[i + 1]?.text)) set(i, PURPOSE.frame, true);
  });
  return lines.map((line, i) => ({ purpose: found[i] ?? purposeByForm(line) }));
}

// ---- TurboFan's code for Gale's Wasm ----

const WASM_FRAME =
  /^(push rbp|movq rbp,rsp|movq rsp,rbp|pop rbp|retl|subq rsp|addq rsp|push 0x|push rsi)/;
// The instance object holds the start and the size of memory at these places.
const LOADS_MEMORY = /^movq r\w+,\[r\w+\+0x(1f|27|2f)\]$/;
const MEMORY_SIZE = /tagged base.*Uint64.*offset: (40|48)/;
const LIMIT_FORM = /^(lea|sub|add)q \w+,(\[\w+-0x[0-9a-f]+\]|0x[0-9a-f]+)$/;

/** The nodes of V8's graph that hold the size of memory, from which each bounds check starts. */
function memorySizes(nodes) {
  const sizes = new Set();
  for (const { id, title, properties } of nodes.values()) {
    if (title === "Load" && MEMORY_SIZE.test(properties)) sizes.add(id);
  }
  for (const { id, title, inputs } of nodes.values()) {
    if (title === "Phi" && inputs.some((input) => sizes.has(input))) sizes.add(id);
  }
  return sizes;
}

/** Work that V8 adds to what the Wasm asks for, or null. */
function addedByV8({ text, node, gap }, sizes) {
  const title = node?.title;
  const properties = node?.properties ?? "";
  if (WASM_FRAME.test(text)) return PURPOSE.frame;
  if (LOADS_MEMORY.test(text) && title === "Load" && properties.includes("tagged base")) {
    return PURPOSE.memory;
  }
  if (title === "TrapIf") return PURPOSE.boundsCheck;
  const limit =
    (title === "WordBinop" || title === "Constant") &&
    LIMIT_FORM.test(text) &&
    /Sub|Add/.test(properties);
  if (limit && !gap && node.inputs.some((input) => sizes.has(input))) return PURPOSE.boundsCheck;
  if (effectOf(text).stack) return PURPOSE.stack;
  if (/^mov[lq] \w+,(0x|\[rip)/.test(text)) return PURPOSE.constant;
  if (gap) return /^v?mov/.test(text) ? PURPOSE.move : PURPOSE.constant;
  return null;
}

/**
 * One purpose for each line. `again` is the share of its work that finds out what is known already.
 * @returns {{purpose: string, again: number}[]}
 */
export function purposesOfGale({ lines, nodes }, wasm) {
  const sizes = memorySizes(nodes);
  const timesBefore = countBefore(lines);
  const found = lines.map((line) => {
    const place = line.position === undefined ? -1 : wasm.indexOf(line.position);
    let purpose = addedByV8(line, sizes) ?? wasm.purposes[place] ?? PURPOSE.work;
    if (purpose === PURPOSE.load && effectOf(line.text).store) purpose = PURPOSE.store;
    return { purpose, again: shareAgain(wasm, place, line, timesBefore) };
  });
  lines.forEach(({ text }, i) => {
    if (POLL.test(text)) {
      found[i].purpose = PURPOSE.poll;
      if (found[i + 1]) found[i + 1].purpose = PURPOSE.poll;
    }
    const jumps = found[i].purpose === PURPOSE.boundsCheck && text.startsWith("j");
    if (jumps && lines[i - 1]?.text.startsWith("cmpq")) {
      found[i - 1].purpose = PURPOSE.boundsCheck;
    }
  });
  return found;
}

// In a loop, the first round of what the loop does not change is needed, and the others are not.
function shareAgain(wasm, place, line, timesBefore) {
  if (wasm.again[place]) return 1;
  const loop = wasm.steadyIn[place];
  if (loop === undefined || !line.count) return 0;
  return Math.max(0, 1 - timesBefore(loop) / line.count);
}

/** How often the code in front of a place in the Wasm ran. */
function countBefore(lines) {
  const known = new Map();
  return (loop) => {
    if (known.has(loop)) return known.get(loop);
    const before = lines.filter(({ position, count }) => count && position < loop);
    const last = before.reduce((most, { position }) => Math.max(most, position), 0);
    const times = before.filter(({ position }) => position === last).map(({ count }) => count);
    known.set(loop, Math.max(0, ...times));
    return known.get(loop);
  };
}
