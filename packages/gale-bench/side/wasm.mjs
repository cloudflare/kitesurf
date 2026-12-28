// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Reads Wasm modules: functions, imports, names and instructions. Changes them only as far as V8's
// code for the functions stays the same.

export const OP = {
  UNREACHABLE: 0x00,
  BLOCK: 0x02,
  LOOP: 0x03,
  IF: 0x04,
  ELSE: 0x05,
  END: 0x0b,
  BR: 0x0c,
  BR_IF: 0x0d,
  BR_TABLE: 0x0e,
  RETURN: 0x0f,
  CALL: 0x10,
  CALL_INDIRECT: 0x11,
  RETURN_CALL: 0x12,
  RETURN_CALL_INDIRECT: 0x13,
  DROP: 0x1a,
  SELECT: 0x1b,
  SELECT_TYPED: 0x1c,
  LOCAL_GET: 0x20,
  LOCAL_SET: 0x21,
  LOCAL_TEE: 0x22,
  TABLE_SET: 0x26,
  I32_LOAD: 0x28,
  I64_LOAD: 0x29,
  LAST_LOAD: 0x35,
  I32_STORE: 0x36,
  LAST_STORE: 0x3e,
  MEMORY_SIZE: 0x3f,
  MEMORY_GROW: 0x40,
  I32_CONST: 0x41,
  I64_CONST: 0x42,
  F32_CONST: 0x43,
  F64_CONST: 0x44,
  I64_EQ: 0x51,
  I64_NE: 0x52,
  I64_LT_U: 0x54,
  I64_GE_U: 0x5a,
  I32_ADD: 0x6a,
  I32_MUL: 0x6c,
  I32_SHL: 0x74,
  I64_SHR_U: 0x88,
  I32_WRAP: 0xa7,
  I64_EXTEND_S: 0xac,
  I64_EXTEND_U: 0xad,
  I64_EXTEND32_S: 0xc4,
  REF_NULL: 0xd0,
  REF_FUNC: 0xd2,
  BULK: 0xfc,
  SIMD: 0xfd,
};
const SECTION = { CUSTOM: 0, TYPE: 1, IMPORT: 2, FUNCTION: 3, CODE: 10 };
const IMPORT_KIND = { FUNCTION: 0, TABLE: 1, MEMORY: 2, GLOBAL: 3 };
const FUNCTION_NAMES = 1;
const VOID_BLOCK = 0x40;
const FIRST_VALUE_TYPE = 0x6f;

/** @returns {Buffer} */
export function leb(value) {
  const bytes = [];
  for (; value > 127; value = Math.floor(value / 128)) bytes.push((value & 127) | 128);
  return Buffer.from([...bytes, value]);
}

class Reader {
  constructor(bytes, at = 0) {
    this.bytes = bytes;
    this.at = at;
  }

  /** @returns {number} */
  byte() {
    return this.bytes[this.at++];
  }

  /** @returns {number} */
  unsigned() {
    let value = 0;
    for (let scale = 1; ; scale *= 128) {
      const byte = this.byte();
      value += (byte & 127) * scale;
      if (!(byte & 128)) return value;
    }
  }

  /** @returns {bigint} */
  signed() {
    let value = 0n;
    for (let shift = 0n; ;) {
      const byte = this.byte();
      value |= BigInt(byte & 127) << shift;
      shift += 7n;
      if (!(byte & 128)) return byte & 64 ? value - (1n << shift) : value;
    }
  }

  /** @returns {string} */
  text() {
    const length = this.unsigned();
    this.at += length;
    return this.bytes.toString("utf8", this.at - length, this.at);
  }

  /** @returns {any[]} */
  list(read) {
    return Array.from({ length: this.unsigned() }, read);
  }

  /** @returns {void} */
  limits() {
    const flags = this.unsigned();
    this.unsigned();
    if (flags & 1) this.unsigned();
  }
}

/**
 * Types are pairs of the numbers of parameters and results. Places are offsets in `bytes`.
 * @returns {any}
 */
export function readModule(bytes) {
  const module = { bytes, types: [], imports: [], declared: [], functions: [], sections: [] };
  module.names = new Map();
  const reader = new Reader(bytes, 8);
  while (reader.at < bytes.length) {
    const from = reader.at;
    const id = reader.byte();
    const length = reader.unsigned();
    const section = { id, from, end: reader.at + length };
    module.sections.push(section);
    readSection(module, section, reader);
    reader.at = section.end;
  }
  return module;
}

function readSection(module, section, reader) {
  if (section.id === SECTION.TYPE) module.types = reader.list(() => readType(reader));
  if (section.id === SECTION.IMPORT) {
    reader.list(() => {
      const field = readImport(reader);
      if (field) module.imports.push(field);
    });
  }
  if (section.id === SECTION.FUNCTION) module.declared = reader.list(() => reader.unsigned());
  if (section.id === SECTION.CODE) {
    module.functions = reader.list((_, i) => readBody(reader, module.imports.length + i));
  }
  if (section.id === SECTION.CUSTOM) {
    section.name = reader.text();
    if (section.name === "name") readNames(module, section, reader);
  }
}

function readType(reader) {
  reader.byte();
  const parameters = reader.unsigned();
  reader.at += parameters;
  const results = reader.unsigned();
  reader.at += results;
  return [parameters, results];
}

function readImport(reader) {
  reader.text();
  const name = reader.text();
  const kind = reader.byte();
  if (kind === IMPORT_KIND.FUNCTION) return { name, type: reader.unsigned() };
  if (kind === IMPORT_KIND.GLOBAL) reader.at += 2;
  else {
    if (kind === IMPORT_KIND.TABLE) reader.byte();
    reader.limits();
  }
  return null;
}

function readBody(reader, index) {
  const length = reader.unsigned();
  const from = reader.at;
  reader.list(() => {
    reader.unsigned();
    reader.byte();
  });
  const code = reader.at;
  reader.at = from + length;
  return { index, from, code, end: from + length };
}

function readNames(module, section, reader) {
  while (reader.at < section.end) {
    const kind = reader.byte();
    const end = reader.unsigned() + reader.at;
    if (kind === FUNCTION_NAMES) {
      reader.list(() => module.names.set(reader.unsigned(), reader.text()));
    }
    reader.at = end;
  }
}

/** Numbers of parameters and results of a function. @returns {[number, number]} */
export function signature(module, index) {
  const own = index - module.imports.length;
  return module.types[own < 0 ? module.imports[index].type : module.declared[own]] ?? [0, 0];
}

/**
 * The instructions of a function. `at` counts from the start of its body, as V8 does it.
 * @returns {any[]}
 */
export function instructions({ bytes }, body) {
  const reader = new Reader(bytes, body.code);
  const code = [];
  while (reader.at < body.end) {
    const instruction = { at: reader.at - body.from, op: reader.byte() };
    readOperands(reader, instruction);
    code.push(instruction);
  }
  return code;
}

function readOperands(reader, instruction) {
  const { op } = instruction;
  if (op === OP.BLOCK || op === OP.LOOP || op === OP.IF) {
    const next = reader.bytes[reader.at];
    if (next === VOID_BLOCK || (next >= FIRST_VALUE_TYPE && next < 128)) reader.byte();
    else reader.unsigned();
  } else if (op === OP.BR || op === OP.BR_IF) instruction.label = reader.unsigned();
  else if (op === OP.BR_TABLE) {
    reader.list(() => reader.unsigned());
    reader.unsigned();
  } else if (op === OP.CALL || op === OP.RETURN_CALL) instruction.callee = reader.unsigned();
  else if (op === OP.CALL_INDIRECT || op === OP.RETURN_CALL_INDIRECT) {
    instruction.type = reader.unsigned();
    reader.unsigned();
  } else if (op >= OP.LOCAL_GET && op <= OP.TABLE_SET) instruction.index = reader.unsigned();
  else if (op >= OP.I32_LOAD && op <= OP.LAST_STORE) {
    reader.unsigned();
    instruction.offset = reader.unsigned();
  } else if (op === OP.I32_CONST || op === OP.I64_CONST) instruction.value = reader.signed();
  else if (op === OP.F64_CONST) {
    instruction.value = reader.bytes.readDoubleLE(reader.at);
    reader.at += 8;
  } else if (op === OP.F32_CONST) reader.at += 4;
  else if (op === OP.SELECT_TYPED) reader.list(() => reader.byte());
  else if (op === OP.MEMORY_SIZE || op === OP.MEMORY_GROW || op === OP.REF_NULL) reader.byte();
  else if (op === OP.REF_FUNC) reader.unsigned();
  else if (op === OP.BULK) readBulk(reader, instruction);
  else if (op === OP.SIMD) readSimd(reader);
}

/** The first of these after the saturating conversions, which have no operands. */
export const MEMORY_INIT = 8;
const MEMORY_COPY = 10;
const TABLE_INIT = 12;
const TABLE_COPY = 14;

function readBulk(reader, instruction) {
  instruction.kind = reader.unsigned();
  if (instruction.kind < MEMORY_INIT) return;
  reader.unsigned();
  if ([MEMORY_INIT, MEMORY_COPY, TABLE_INIT, TABLE_COPY].includes(instruction.kind)) {
    reader.unsigned();
  }
}

function readSimd(reader) {
  const kind = reader.unsigned();
  const memory = kind < 12 || (kind >= 84 && kind <= 93);
  if (memory) {
    reader.unsigned();
    reader.unsigned();
  }
  if (kind === 12 || kind === 13) reader.at += 16;
  if ((kind >= 21 && kind <= 34) || (kind >= 84 && kind <= 91)) reader.byte();
}

const section = (id, body) => Buffer.concat([Buffer.from([id]), leb(body.length), body]);
const text = (value) => {
  const bytes = Buffer.from(value);
  return Buffer.concat([leb(bytes.length), bytes]);
};

// V8 calls its files after the names. `mark` goes into a section that nobody reads: V8 would take
// the code of an equal module that it has compiled before.

/** The module with other names. @returns {Buffer} */
export function rename(module, names, mark) {
  const entries = [...names].flatMap(([index, name]) => [leb(index), text(name)]);
  const list = Buffer.concat([leb(names.size), ...entries]);
  return Buffer.concat([
    module.bytes.subarray(0, 8),
    ...module.sections
      .filter(({ name }) => name !== "name")
      .map(({ from, end }) => module.bytes.subarray(from, end)),
    section(SECTION.CUSTOM, Buffer.concat([text("name"), section(FUNCTION_NAMES, list)])),
    section(SECTION.CUSTOM, text(mark)),
  ]);
}

// The other functions only trap. All calls and numbers stay as they are, so V8 makes the same code
// for the rest.

/** The module with only these functions. @returns {Buffer} */
export function keepFunctions(module, keep) {
  const { bytes } = module;
  const code = module.sections.find(({ id }) => id === SECTION.CODE);
  const trap = Buffer.from([3, 0, OP.UNREACHABLE, OP.END]);
  const bodies = module.functions.map(({ index, from, end }) =>
    keep.has(index) ? Buffer.concat([leb(end - from), bytes.subarray(from, end)]) : trap,
  );
  return Buffer.concat([
    bytes.subarray(0, code.from),
    section(SECTION.CODE, Buffer.concat([leb(bodies.length), ...bodies])),
    bytes.subarray(code.end),
  ]);
}
