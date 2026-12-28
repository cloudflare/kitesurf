// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Finds the node of TurboFan's last graph that each machine instruction comes from. V8 no longer
// writes that down, but it goes through each block in order. So the nodes and the instructions of a
// block are two lists in the same order, and what fits together best is found as for two texts.

const NEVER = -Infinity;
const SURE = 10;
const LIKELY = 7;
const POSSIBLE = 1;
// An instruction that no node fits costs a little, so that nodes do take instructions.
const UNEXPLAINED = -1;

// These nodes have no code of their own.
const SILENT = /^(FrameState|FrameConstant|DidntThrow|Projection|MakeTuple|Tuple|Retain)$/;

const ARITHMETIC = {
  Add: /^(Add|Lea|Inc)/,
  Sub: /^(Sub|Lea|Add|Dec|Neg)/,
  Mul: /^(Imul|Mul|Lea|Shl)/,
  BitwiseAnd: /^(And|Movzx|Movl|Test|Bextr|Andn)/,
  BitwiseOr: /^(Or|Lea|Rol|Ror|Add)/,
  BitwiseXor: /^(Xor|Not)/,
};
const DIVISION = /^(Idiv|Udiv|Div)/;
const MOVES = /^(Mov|SSE|AVX)/;
const CONDITIONAL = / (trap|branch|deoptimize) /;

const when = (condition, score) => (condition ? score : NEVER);
const byName =
  (pattern, score) =>
  (node, { op }) =>
    when(pattern.test(op), score);
const byFlag =
  (pattern, score) =>
  (node, { flags }) =>
    when(pattern.test(flags), score);

function fitsCall(node, { op }) {
  if (/^Call(?!er)|^PrepareCall/.test(op)) return SURE;
  return when(/^(Push|Poke)/.test(op), POSSIBLE);
}

const fitsNothing = (node, { op, outputs }) => when(op === "Nop" && outputs === 1, 4);

function fitsLoad({ properties }, { op, flags, memory, outputs, constants, constantIndex }) {
  if (!memory) return NEVER;
  // A comparison can load one of its operands itself.
  if (!outputs) return when(!/ (branch|set|trap|deoptimize) /.test(flags), POSSIBLE);
  if (!MOVES.test(op)) return POSSIBLE;
  const offset = Number(/offset: (-?\w+)/.exec(properties)?.[1] ?? 0);
  return constants.has(String(offset)) || (offset === 0 && !constantIndex) ? 9 : 2;
}

function fitsStore(node, { op, memory, outputs }) {
  const plain = memory && !outputs && /^(Mov|SSE|AVX|StoreWith)/.test(op);
  return when(plain || /StoreWithWriteBarrier|AtomicStore/.test(op), 9);
}

function fitsArithmetic({ title, properties }, { op, flags }) {
  const checked = title === "OverflowCheckedBinop";
  if (!checked && CONDITIONAL.test(flags)) return NEVER;
  const kind = /\[(?:Signed)?(\w+)/.exec(properties)?.[1];
  const division = /Div|Mod/.test(properties) && DIVISION.test(op);
  if (!ARITHMETIC[kind]?.test(op) && !division) return NEVER;
  return LIKELY + (checked && / overflow/.test(flags) ? 2 : 0);
}

const fitsConversion = (node, { op, memory }) =>
  when(
    /^(Movl|Movsx|Movzx|Sar|Shl|Shr|SSE|AVX|Bitcast|Movq)/.test(op) &&
      !(memory && op.startsWith("Movq")),
    5,
  );
const fitsFloat = (node, { op }) =>
  when(/^(SSE|AVX|Float|Movq|Bitcast)/.test(op) && !op.includes("Cmp"), LIKELY);
const fitsRenaming = byName(/^(Movq|Movl|Nop|Bitcast)/, POSSIBLE);

const FITS = {
  TrapIf: byFlag(/ trap /, SURE),
  Branch: byFlag(/ branch /, SURE),
  DeoptimizeIf: byFlag(/ deoptimize /, SURE),
  Select: byFlag(/select/, SURE),
  Comparison: byFlag(/ set /, 8),
  Goto: byName(/^Jmp$/, SURE),
  Switch: byName(/Switch|BinarySearch/, SURE),
  Return: byName(/^Ret$/, SURE),
  TailCall: byName(/TailCall/, SURE),
  StackPointerGreaterThan: byName(/StackPointerGreaterThan|StackCheckOffset/, 8),
  Shift: byName(/^(Shl|Shr|Sar|Rol|Ror|Lea|Movl|Movsx|Movzx)/, 6),
  WordUnary: byName(/^(Movsx|Movzx|Lzcnt|Tzcnt|Popcnt|Bsr)/, 6),
  DebugBreak: byName(/DebugBreak|Unreachable/, 8),
  Unreachable: byName(/DebugBreak|Unreachable/, 8),
  LoadRootRegister: byName(/^Nop$/, POSSIBLE),
  Call: fitsCall,
  Constant: fitsNothing,
  Parameter: fitsNothing,
  Phi: fitsNothing,
  Load: fitsLoad,
  Store: fitsStore,
  WordBinop: fitsArithmetic,
  OverflowCheckedBinop: fitsArithmetic,
  Change: fitsConversion,
  TryChange: fitsConversion,
  FloatBinop: fitsFloat,
  FloatUnary: fitsFloat,
  Float64InsertWord32: fitsFloat,
  TaggedBitcast: fitsRenaming,
  BitcastWord32PairToFloat64: fitsRenaming,
};
const fitsOther = (node, { op, flags }) => when(!CONDITIONAL.test(flags) && op !== "Jmp", 0);

function describe({ id, opcode, flags, inputs, outputs }) {
  const constants = inputs.map(({ text }) => text).filter((text) => text.startsWith("#"));
  return {
    id,
    op: opcode.replace(/^(X64|Arch)/, ""),
    flags: `${flags} `,
    memory: /: *(M|Root)/.test(flags),
    constantIndex: /: M\w*I/.test(flags),
    outputs: outputs.length,
    constants: new Set(constants.map((text) => text.slice(1))),
  };
}

const FROM_NODE = 1;
const FROM_INSTRUCTION = 2;
const FROM_BOTH = 3;

/** Pairs of nodes and instructions in order, with the highest sum of `FITS`. */
function alignBlock(nodes, block) {
  const width = block.length + 1;
  const scores = new Float64Array((nodes.length + 1) * width);
  const ways = new Uint8Array(scores.length);
  for (let i = 1; i < width; i++) {
    scores[i] = i * UNEXPLAINED;
    ways[i] = FROM_INSTRUCTION;
  }
  nodes.forEach((node, n) => {
    const fits = FITS[node.title] ?? fitsOther;
    for (let i = 0; i < width; i++) {
      const cell = (n + 1) * width + i;
      const both = i ? scores[cell - width - 1] + fits(node, block[i - 1]) : NEVER;
      const instruction = i ? scores[cell - 1] + UNEXPLAINED : NEVER;
      scores[cell] = Math.max(scores[cell - width], both, instruction);
      if (scores[cell] === scores[cell - width]) ways[cell] = FROM_NODE;
      else ways[cell] = scores[cell] === both ? FROM_BOTH : FROM_INSTRUCTION;
    }
  });
  const pairs = new Map();
  for (let n = nodes.length, i = block.length; n || i;) {
    const way = ways[n * width + i];
    if (way === FROM_BOTH) pairs.set(block[i - 1].id, nodes[n - 1]);
    if (way !== FROM_INSTRUCTION) n--;
    if (way !== FROM_NODE) i--;
  }
  return pairs;
}

/** The node for each number of an instruction. @returns {Map<number, any>} */
export function align(phases, nodes) {
  const owners = new Map();
  const byBlock = Map.groupBy(
    [...nodes.values()].filter(({ title }) => !SILENT.test(title)),
    (node) => node.block_id,
  );
  const selected = phases.find(({ name }) => name === "after instruction selection");
  for (const { id, instructions } of selected.blocks) {
    if (!byBlock.has(id)) continue;
    const pairs = alignBlock(byBlock.get(id), instructions.map(describe));
    // What fits nowhere prepares the next instruction that does.
    let next;
    for (const instruction of instructions.toReversed()) {
      next = pairs.get(instruction.id) ?? next;
      if (next) owners.set(instruction.id, next);
    }
  }
  return owners;
}
