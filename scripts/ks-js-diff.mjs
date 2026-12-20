// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { spawn } from "node:child_process";
import { availableParallelism } from "node:os";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

import { stopProcessGroup } from "./process-group.mjs";

const CATEGORY_NAMES = [
  "number",
  "math",
  "bigint",
  "string",
  "uri",
  "regexp",
  "array",
  "object",
  "date",
  "json",
  "collections",
  "typedarray",
  "proxy",
  "async",
  "syntax",
];
const DEFAULT_SEED = 0x5eed1234;
const CASE_TIMEOUT_MS = 10_000;
const MAX_CAPTURE_CHARS = 1 << 20;
const CONCURRENCY = Math.max(1, Math.min(6, availableParallelism() - 1));
const DETACHED = process.platform !== "win32";
const MARKER_PREFIX = "@@KS:DIFF@@";
const MARKER_SUFFIX = "@@END@@";
const USAGE = `usage: node scripts/ks-js-diff.mjs --self-test [options]
       node scripts/ks-js-diff.mjs --engine <bin> [--args <arg>]... [options]
Options: --category <name[,name]> --seed <n> --json --help
Categories: ${CATEGORY_NAMES.join(", ")}`;

class UsageError extends Error {}

function parseArgs(argv) {
  const options = {
    selfTest: false,
    engine: null,
    engineArgs: [],
    categories: [],
    seed: DEFAULT_SEED,
    json: false,
    help: false,
  };
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    const next = () => {
      if (i + 1 >= argv.length) throw new UsageError(`${arg} requires a value`);
      return argv[++i];
    };
    if (arg === "--self-test") options.selfTest = true;
    else if (arg === "--engine") options.engine = next();
    else if (arg === "--args") options.engineArgs.push(next());
    else if (arg === "--category") {
      for (const name of next().split(",")) {
        if (!CATEGORY_NAMES.includes(name)) throw new UsageError(`unknown category ${name}`);
        if (!options.categories.includes(name)) options.categories.push(name);
      }
    } else if (arg === "--seed") {
      const raw = next();
      const value = /^-?\d+$/.test(raw)
        ? Number(raw)
        : /^0x[0-9a-f]+$/i.test(raw)
          ? Number.parseInt(raw, 16)
          : Number.NaN;
      if (!Number.isSafeInteger(value)) throw new UsageError(`--seed wants an integer, got ${raw}`);
      options.seed = value >>> 0;
    } else if (arg === "--json") options.json = true;
    else if (arg === "--help" || arg === "-h") options.help = true;
    else throw new UsageError(`unknown option ${arg}`);
  }
  if (options.help) return options;
  if (options.selfTest && options.engine !== null)
    throw new UsageError("--self-test conflicts with --engine");
  if (!options.selfTest && options.engine === null)
    throw new UsageError("one of --self-test or --engine is required");
  if (options.selfTest && options.engineArgs.length > 0)
    throw new UsageError("--args conflicts with --self-test");
  if (options.engine === "") throw new UsageError("--engine wants a command");
  return options;
}

function createRng(seed) {
  let state = seed >>> 0;
  const nextU32 = () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = state;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return (t ^ (t >>> 14)) >>> 0;
  };
  return {
    nextU32,
    int: (n) => nextU32() % n,
    pick: (items) => items[nextU32() % items.length],
    bool: () => (nextU32() & 1) === 1,
  };
}

const DOUBLE_BUFFER = new ArrayBuffer(8);
const DOUBLE_VIEW = new DataView(DOUBLE_BUFFER);

function jsString(value) {
  let out = '"';
  for (let i = 0; i < value.length; i++) {
    const code = value.charCodeAt(i);
    if (code === 34) out += '\\"';
    else if (code === 92) out += "\\\\";
    else if (code === 10) out += "\\n";
    else if (code === 13) out += "\\r";
    else if (code === 9) out += "\\t";
    else if (code >= 0x20 && code <= 0x7e) out += value[i];
    else {
      const hex = code.toString(16);
      out += "\\u" + "0000".slice(hex.length) + hex;
    }
  }
  return out + '"';
}

function numberLiteral(value) {
  if (Number.isNaN(value)) return "NaN";
  if (value === Infinity) return "Infinity";
  if (value === -Infinity) return "-Infinity";
  if (Object.is(value, -0)) return "-0";
  return String(value);
}

function randomDoubleLiteral(rng) {
  const hi = rng.nextU32();
  const lo = rng.nextU32();
  DOUBLE_VIEW.setUint32(0, lo, true);
  DOUBLE_VIEW.setUint32(4, hi, true);
  const value = DOUBLE_VIEW.getFloat64(0, true);
  return numberLiteral(value);
}

function randomString(rng, maxLength = 12) {
  const pool = [
    0, 9, 10, 32, 33, 43, 48, 65, 122, 127, 128, 160, 233, 945, 26085, 0xffff, 0xd800, 0xdc00,
  ];
  const length = rng.int(maxLength + 1);
  let out = "";
  for (let i = 0; i < length; i++) {
    const code = rng.pick(pool);
    if (rng.bool() && rng.bool()) out += String.fromCharCode(0xd83d, 0xde00);
    else out += String.fromCharCode(code);
  }
  return out;
}

function randomBigInt(rng, maxBits = 96) {
  const words = Math.max(1, Math.ceil(maxBits / 32));
  let value = 0n;
  for (let i = 0; i < words; i++) value = (value << 32n) | BigInt(rng.nextU32());
  const bits = 1 + rng.int(maxBits);
  value &= (1n << BigInt(bits)) - 1n;
  return rng.bool() ? -value : value;
}

function bigintLiteral(value) {
  return `${value}n`;
}

function randomNumericString(rng) {
  const prefixes = ["", "-", "+", " ", "\t", "\n"];
  const bodies = [
    "0",
    "12",
    "0012",
    "0x1f",
    "0b101",
    "0o17",
    "1.5",
    ".5",
    "5.",
    "1e3",
    "1e-2",
    "Infinity",
    "NaN",
    "1_000",
    "abc",
    " 42 ",
  ];
  let text = rng.pick(prefixes) + rng.pick(bodies);
  if (rng.bool()) text += rng.pick(["", "x", "e+2", " "]);
  return text;
}

function entries(category, list) {
  return list.map(([name, source]) => ({
    name: name.startsWith(`${category}.`) ? name : `${category}.${name}`,
    source,
  }));
}

const RUNNER_PRELUDE = String.raw`
  var __ksHasOwn = Object.prototype.hasOwnProperty;
  var __ksToString = Object.prototype.toString;
  var __ksKeys = Object.keys;
  var __ksGetProto = Object.getPrototypeOf;
  var __ksArrayIsArray = Array.isArray;
  var __ksObjIs = Object.is;
  var __ksPush = Array.prototype.push;
  var __ksJoin = Array.prototype.join;
  var __ksIndexOf = Array.prototype.indexOf;
  var __ksCharCodeAt = String.prototype.charCodeAt;
  var __ksNumberValueOf = Number.prototype.valueOf;
  var __ksStrValueOf = String.prototype.valueOf;
  var __ksBoolValueOf = Boolean.prototype.valueOf;
  var __ksDateGetTime = Date.prototype.getTime;
  var __ksRegExpToString = RegExp.prototype.toString;
  var __ksMapForEach = typeof Map === "function" ? Map.prototype.forEach : null;
  var __ksSetForEach = typeof Set === "function" ? Set.prototype.forEach : null;
  var __ksString = String;
  var __ksErrorCtor = typeof Error === "function" ? Error : null;
  var __ksTypeError = typeof TypeError === "function" ? TypeError : null;
  var __ksRangeError = typeof RangeError === "function" ? RangeError : null;
  var __ksSyntaxError = typeof SyntaxError === "function" ? SyntaxError : null;
  var __ksReferenceError = typeof ReferenceError === "function" ? ReferenceError : null;
  var __ksURIError = typeof URIError === "function" ? URIError : null;
  var __ksLog = null;
  if (typeof console !== "undefined" && console && typeof console.log === "function") {
    var __ksConsole = console;
    var __ksConsoleLog = __ksConsole.log;
    __ksLog = function (line) {
      try { __ksConsoleLog.call(__ksConsole, line); }
      catch (__ksLogError) { try { __ksConsoleLog(line); } catch (__ksIgnore) {} }
    };
  }
  var __ksPrint = null;
  if (typeof print === "function") {
    var __ksPrintFn = print;
    __ksPrint = function (line) { try { __ksPrintFn(line); } catch (__ksIgnorePrint) {} };
  }
  function __ksHex4(code) {
    return HEX[(code >> 12) & 15] + HEX[(code >> 8) & 15] + HEX[(code >> 4) & 15] + HEX[code & 15];
  }
  function __ksEncodeString(value) {
    var out = "";
    for (var i = 0; i < value.length; i++) out += __ksHex4(__ksCharCodeAt.call(value, i));
    return "str:" + out;
  }
  function __ksErrorName(error) {
    try {
      if (error === null || (typeof error !== "object" && typeof error !== "function")) {
        return "thrown:" + typeof error;
      }
      if (__ksErrorCtor && error instanceof __ksErrorCtor) {
        if (__ksTypeError && error instanceof __ksTypeError) return "TypeError";
        if (__ksRangeError && error instanceof __ksRangeError) return "RangeError";
        if (__ksSyntaxError && error instanceof __ksSyntaxError) return "SyntaxError";
        if (__ksReferenceError && error instanceof __ksReferenceError) return "ReferenceError";
        if (__ksURIError && error instanceof __ksURIError) return "URIError";
        var name = error.name;
        if (typeof name === "string" && name.length > 0) return name;
        return "Error";
      }
      var ctor = error.constructor;
      if (typeof ctor === "function" && typeof ctor.name === "string" && ctor.name.length > 0) {
        return "object:" + ctor.name;
      }
      return "object";
    } catch (__ksInner) {
      return "error-name-failed";
    }
  }
  function __ksEncode(value, seen, depth) {
    var type = typeof value;
    if (type === "undefined") return "undefined";
    if (type === "boolean") return value ? "true" : "false";
    if (type === "number") {
      if (__ksObjIs(value, -0)) return "num:-0";
      if (value !== value) return "num:NaN";
      return "num:" + __ksString(value);
    }
    if (type === "string") return __ksEncodeString(value);
    if (type === "bigint") return "bigint:" + __ksString(value);
    if (type === "symbol") return "symbol:" + __ksEncodeString(__ksString(value));
    if (type === "function") return "function:" + __ksEncodeString(__ksString(value.name || ""));
    if (value === null) return "null";
    if (depth > 16) return "depth>";
    var seenIndex = __ksIndexOf.call(seen, value);
    if (seenIndex !== -1) return "ref:" + seenIndex;
    __ksPush.call(seen, value);
    if (__ksArrayIsArray(value)) {
      var parts = [];
      var length = value.length;
      for (var i = 0; i < length; i++) {
        if (__ksHasOwn.call(value, __ksString(i))) __ksPush.call(parts, __ksEncode(value[i], seen, depth + 1));
        else __ksPush.call(parts, "hole");
      }
      return "array(" + length + ")[" + __ksJoin.call(parts, ",") + "]";
    }
    var tag = __ksToString.call(value);
    if (tag === "[object Date]") {
      var time = __ksDateGetTime.call(value);
      return "date:" + (time !== time ? "NaN" : __ksString(time));
    }
    if (tag === "[object RegExp]") return "regexp:" + __ksEncodeString(__ksRegExpToString.call(value));
    if (tag === "[object Map]") {
      var mapEntries = [];
      if (__ksMapForEach) __ksMapForEach.call(value, function (v, k) {
        __ksPush.call(mapEntries, __ksEncode(k, seen, depth + 1) + "=>" + __ksEncode(v, seen, depth + 1));
      });
      return "map[" + __ksJoin.call(mapEntries, ",") + "]";
    }
    if (tag === "[object Set]") {
      var setItems = [];
      if (__ksSetForEach) __ksSetForEach.call(value, function (v) {
        __ksPush.call(setItems, __ksEncode(v, seen, depth + 1));
      });
      return "set[" + __ksJoin.call(setItems, ",") + "]";
    }
    if (tag === "[object ArrayBuffer]") return "arraybuffer:" + value.byteLength;
    if (tag === "[object DataView]") return "dataview:" + value.byteLength;
    if (/^\[object (?:Uint8|Int8|Uint8Clamped|Uint16|Int16|Uint32|Int32|Float32|Float64|BigInt64|BigUint64)Array\]$/.test(tag)) {
      var typed = [];
      for (var j = 0; j < value.length; j++) __ksPush.call(typed, __ksEncode(value[j], seen, depth + 1));
      return "typedarray:" + tag.slice(8, -1) + "[" + __ksJoin.call(typed, ",") + "]";
    }
    if (tag === "[object Number]") return "boxed-number:" + __ksEncode(__ksNumberValueOf.call(value), seen, depth + 1);
    if (tag === "[object String]") return "boxed-string:" + __ksEncode(__ksStrValueOf.call(value), seen, depth + 1);
    if (tag === "[object Boolean]") return "boxed-boolean:" + __ksEncode(__ksBoolValueOf.call(value), seen, depth + 1);
    if (tag === "[object Error]" || (__ksErrorCtor && value instanceof __ksErrorCtor)) return "error:" + __ksErrorName(value);
    var keys = __ksKeys(value);
    var props = [];
    for (var k = 0; k < keys.length; k++) {
      var key = keys[k];
      __ksPush.call(props, __ksEncodeString(key) + ":" + __ksEncode(value[key], seen, depth + 1));
    }
    var proto = __ksGetProto(value);
    return "object(" + (proto === null ? "null" : "proto") + "){" + __ksJoin.call(props, ",") + "}";
  }
  function __ksSafeEncode(value) {
    try { return __ksEncode(value, [], 0); }
    catch (__ksEncodeError) { return "!encode-error:" + __ksErrorName(__ksEncodeError); }
  }
`;

function buildScript(entry) {
  return `(function () {
  var HEX = "0123456789abcdef";
${RUNNER_PRELUDE}
  var __ksId = ${jsString(entry.name)};
  var __ksDone = false;
  var __ksLines = [];
  function __ksEmit(kind, payload) {
    if (__ksDone) return;
    __ksDone = true;
    var line = ${jsString(MARKER_PREFIX)} + __ksId + "@@" + kind + "@@" + payload + ${jsString(MARKER_SUFFIX)};
    __ksPush.call(__ksLines, line);
    if (__ksLog) __ksLog(line);
    if (__ksPrint) __ksPrint(line);
  }
  function __ksOutput() {
    return __ksJoin.call(__ksLines, "\\n");
  }
  var __ksValue;
  try {
    __ksValue = (
${entry.source}
    );
  } catch (__ksError) {
    __ksEmit("E", __ksErrorName(__ksError));
    return __ksOutput();
  }
  var __ksThen = null;
  try {
    if (__ksValue !== null && (typeof __ksValue === "object" || typeof __ksValue === "function")) {
      __ksThen = __ksValue.then;
    }
  } catch (__ksThenError) {
    __ksEmit("E", __ksErrorName(__ksThenError));
    return __ksOutput();
  }
  if (typeof __ksThen === "function") {
    try {
      __ksThen.call(__ksValue, function (resolved) {
        __ksEmit("OK", __ksSafeEncode(resolved));
      }, function (rejected) {
        __ksEmit("E", __ksErrorName(rejected));
      });
    } catch (__ksCallError) {
      __ksEmit("E", __ksErrorName(__ksCallError));
    }
    return __ksOutput();
  }
  __ksEmit("OK", __ksSafeEncode(__ksValue));
  return __ksOutput();
})()`;
}

const MARKER_PATTERN = /@@KS:DIFF@@([A-Za-z0-9_.-]+)@@(OK|E)@@([^\r\n@]*)@@END@@/g;
const ERROR_TYPE_PATTERN = /\b(TypeError|RangeError|SyntaxError|ReferenceError|URIError)\b/;

function parseOutcome(caseId, result) {
  let marker = null;
  for (const match of result.stdout.matchAll(MARKER_PATTERN)) marker = match;
  if (marker !== null) {
    if (marker[1] !== caseId) return `marker-id:${marker[1]}`;
    let value = `${marker[2]}:${marker[3]}`;
    if (result.timedOut) value += "|timeout";
    else if (result.exitCode !== 0 || result.signal !== null)
      value += `|exit:${result.exitCode ?? result.signal}`;
    return value;
  }
  if (result.timedOut) return "TIMEOUT";
  const combined = `${result.stdout}\n${result.stderr}`;
  const errorType = ERROR_TYPE_PATTERN.exec(combined);
  if (errorType !== null) return `E:${errorType[1]}`;
  if (result.exitCode !== 0) return `EXIT:${result.exitCode}`;
  if (result.signal !== null) return `EXIT:${result.signal}`;
  return "NOOUTPUT";
}

function executeCommand(command, timeoutMs) {
  return new Promise((resolvePromise, rejectPromise) => {
    let child;
    try {
      child = spawn(command[0], command.slice(1), {
        stdio: ["ignore", "pipe", "pipe"],
        detached: DETACHED,
        env: { ...process.env, TZ: "UTC" },
      });
    } catch (error) {
      rejectPromise(new Error(`cannot spawn ${command[0]}: ${error.message}`));
      return;
    }
    let stdout = "";
    let stderr = "";
    let timedOut = false;
    let settled = false;
    let timer = null;
    let killFallback = null;
    const finish = (result) => {
      if (settled) return;
      settled = true;
      if (timer !== null) clearTimeout(timer);
      if (killFallback !== null) clearTimeout(killFallback);
      resolvePromise(result);
    };
    child.stdout.on("data", (chunk) => {
      if (stdout.length >= MAX_CAPTURE_CHARS) return;
      const text = chunk.toString("utf8");
      stdout += text.slice(0, MAX_CAPTURE_CHARS - stdout.length);
    });
    child.stderr.on("data", (chunk) => {
      if (stderr.length >= MAX_CAPTURE_CHARS) return;
      const text = chunk.toString("utf8");
      stderr += text.slice(0, MAX_CAPTURE_CHARS - stderr.length);
    });
    timer = setTimeout(() => {
      timedOut = true;
      if (Number.isInteger(child.pid)) void stopProcessGroup(child.pid, 500).catch(() => {});
      killFallback = setTimeout(() => {
        finish({ stdout, stderr, exitCode: null, signal: null, timedOut: true });
      }, 2000);
    }, timeoutMs);
    child.on("error", (error) => {
      if (settled) return;
      settled = true;
      if (timer !== null) clearTimeout(timer);
      if (killFallback !== null) clearTimeout(killFallback);
      rejectPromise(new Error(`cannot run ${command[0]}: ${error.message}`));
    });
    child.on("close", (exitCode, signal) => {
      finish({ stdout, stderr, exitCode, signal, timedOut });
    });
  });
}

async function runCase(entry, groundCommand, candidateCommand) {
  const script = buildScript(entry);
  const [groundRun, candidateRun] = await Promise.all([
    executeCommand([...groundCommand, script], CASE_TIMEOUT_MS),
    executeCommand([...candidateCommand, script], CASE_TIMEOUT_MS),
  ]);
  return {
    expected: parseOutcome(entry.name, groundRun),
    actual: parseOutcome(entry.name, candidateRun),
  };
}

async function mapWithConcurrency(items, concurrency, worker) {
  const results = new Array(items.length);
  let next = 0;
  let firstError = null;
  const runWorker = async () => {
    while (firstError === null) {
      const index = next++;
      if (index >= items.length) return;
      try {
        results[index] = await worker(items[index], index);
      } catch (error) {
        firstError = error;
        throw error;
      }
    }
  };
  const workers = [];
  for (let i = 0; i < Math.min(concurrency, items.length); i++) workers.push(runWorker());
  const settled = await Promise.allSettled(workers);
  const rejected = settled.find((item) => item.status === "rejected");
  if (rejected !== undefined) throw rejected.reason;
  return results;
}

// prettier-ignore
const CORPUS_BUILDERS = {
  number(rng) {
    const list = [
      ["add-edge", "[0.1 + 0.2, 1 / 3, 2 ** 53 + 1, 2 ** 53 - 1, 0.1 * 3, 1e308 * 10]"],
      ["neg-zero", "(() => { const z = -0; return [z, Object.is(z, -0), 1 / z, z === 0, String(z), z.toFixed(1), (-0).toPrecision(1)]; })()"],
      ["nan", '[NaN, Object.is(NaN, NaN), Number.isNaN(NaN), Number.isNaN("x"), NaN === NaN, [NaN].includes(NaN), [NaN].indexOf(NaN)]'],
      ["infinities", "[Infinity, -Infinity, 1 / 0, -1 / 0, 0 / 0, Number.isFinite(Infinity), Number.MAX_VALUE * 2, -Number.MAX_VALUE * 2]"],
      ["constants", "[Number.MAX_VALUE, Number.MIN_VALUE, Number.EPSILON, Number.MAX_SAFE_INTEGER, Number.MIN_SAFE_INTEGER]"],
      ["int-conversions", '[Number(""), Number(" 0x10 "), Number("0b101"), Number("0o17"), Number("Infinity"), Number("-Infinity"), Number("1_000"), Number("  \\n12\\t "), Number([]), Number([7]), Number([1, 2]), Number(null), Number(undefined), Number(true), Number(false), Number({})]'],
      ["parse", '[parseInt("0x10"), parseInt("08"), parseInt("  -0x1f"), parseInt("123abc"), parseInt("10", 2), parseInt("z", 36), parseInt("", 10), parseFloat(".5e2"), parseFloat("Infinityx"), parseFloat("-0"), parseFloat("1e400"), parseFloat("  +0x10")]'],
      ["bits", "[(-1) >>> 0, 1 << 31, 1 << 32, ~0, 5 & 3, 5 | 2, 5 ^ 1, -1 >> 1, -1 >>> 1, 0x7fffffff | 0, (0xffffffff + 1) | 0, (-0) | 0]"],
      ["toString-radix", "[(255).toString(16), (-255).toString(2), (0.5).toString(2), (1e21).toString(), (-0).toString(), (123.456).toString(36), NaN.toString(16), Infinity.toString(2)]"],
      ["toString-bad-radix", "(10).toString(37)"],
      ["toFixed", "[(1.005).toFixed(2), (0).toFixed(0), (-0).toFixed(2), (1e21).toFixed(2), (123.456).toFixed(1), (1e-7).toFixed(6), (0.5).toFixed(0), (1.5).toFixed(0), (2.5).toFixed(0), (-1.5).toFixed(0)]"],
      ["toFixed-range", "(1).toFixed(101)"],
      ["toPrecision", "[(123.456).toPrecision(5), (0.000123).toPrecision(2), (-0).toPrecision(3), (1e21).toPrecision(4), (1.25).toPrecision(2), (1.35).toPrecision(2)]"],
      ["toExponential", "[(123456).toExponential(2), (-0).toExponential(1), (0).toExponential(), (1.5).toExponential(0), (2.5).toExponential(0)]"],
      ["safe-int", '[Number.isSafeInteger(2 ** 53 - 1), Number.isSafeInteger(2 ** 53), Number.isInteger(1.0), Number.isInteger(-0), Number.isInteger(5e-324), Number.isSafeInteger("5"), Number.isFinite("5")]'],
      ["literals", "[0b1010, 0o777, 0xFF, 1_000_000, .5, 5., 1e-7, 0x1fffffffffffff, 0o400000000000000]"],
      ["neg-zero-ops", "[Object.is(0 * -1, -0), Object.is(-0 + 0, 0), Object.is(-0 + -0, -0), Object.is(Math.round(-0.5), -0), String(-0), (-0).toFixed(0)]"],
      ["bigint-mix-error", "1n + 1"],
      ["toNumber-error", 'Number(Symbol("x"))'],
    ];
    for (let i = 0; i < 8; i++) {
      const a = randomDoubleLiteral(rng);
      const b = randomDoubleLiteral(rng);
      const c = randomDoubleLiteral(rng);
      list.push([
        `rand-arith-${i}`,
        `(() => { const a = ${a}, b = ${b}, c = ${c}; return [a + b, a - b, a * b, a / b, a % b, a + b * c, -a, +b]; })()`,
      ]);
    }
    for (let i = 0; i < 4; i++) {
      const parts = [];
      for (let j = 0; j < 3; j++) {
        const text = randomNumericString(rng);
        parts.push(`Number(${jsString(text)}), parseFloat(${jsString(text)}), parseInt(${jsString(text)}, 10)`);
      }
      list.push([`rand-parse-${i}`, `[${parts.join(", ")}]`]);
    }
    return entries("number", list);
  },

  math(rng) {
    const list = [
      ["round-edge", "[Math.round(-0.5), Math.round(-0.6), Math.round(0.5), Math.round(1.5), Math.round(2.5), Math.round(-1.5), Math.round(NaN), Math.round(-0), Math.round(0.49999999999999994)]"],
      ["floor-ceil-trunc", "(() => { const vals = [-0.1, 0.1, -1.5, 1.5, NaN, Infinity, -Infinity, -0]; return vals.map(v => [Math.floor(v), Math.ceil(v), Math.trunc(v)]); })()"],
      ["abs-sign", "[Math.abs(-0), Math.abs(-Infinity), Math.abs(NaN), Math.sign(-0), Math.sign(0), Math.sign(-3), Math.sign(NaN), Math.sign(-Infinity)]"],
      ["min-max", '[Math.min(), Math.max(), Math.min(-0, 0), Math.max(-0, 0), Math.min(0, -0), Math.max(0, -0), Math.min(NaN, 1), Math.max(1, NaN), Math.min("2", 3), Math.max(null, -1)]'],
      ["imul", "[Math.imul(0xffffffff, 5), Math.imul(2, 3), Math.imul(-1, 8), Math.imul(0x7fffffff, 0x7fffffff), Math.imul(1e20, 1e20), Math.imul(NaN, 2)]"],
      ["clz32", "[Math.clz32(0), Math.clz32(1), Math.clz32(-1), Math.clz32(0x80000000), Math.clz32(4294967296), Math.clz32(NaN), Math.clz32(0.5)]"],
      ["fround", "[Math.fround(1.1), Math.fround(-0), Object.is(Math.fround(-0), -0), Math.fround(1e40), Math.fround(1e-46), Math.fround(NaN)]"],
      ["sqrt", "[Math.sqrt(2), Math.sqrt(4), Math.sqrt(-0), Object.is(Math.sqrt(-0), -0), Math.sqrt(-1), Math.sqrt(Infinity), Math.sqrt(NaN), Math.sqrt(1e-323)]"],
      ["pow-edges", "[Math.pow(2, 10), Math.pow(-0, -3), Math.pow(1, Infinity), Math.pow(NaN, 0), Math.pow(-1, Infinity), Math.pow(0, -1), Math.pow(-0, 1), Math.pow(2, 53)]"],
      ["exp-log-edges", "[Math.exp(0), Math.exp(-Infinity), Math.log(1), Math.log(0), Math.log(-0), Math.log(-1), Math.expm1(0), Object.is(Math.expm1(-0), -0), Math.log1p(0), Object.is(Math.log1p(-0), -0)]"],
      ["trig-edges", "[Math.sin(0), Object.is(Math.sin(-0), -0), Math.cos(0), Math.tan(0), Math.sin(NaN), Math.cos(Infinity), Math.atan2(0, 0), Math.atan2(-0, 0), Math.atan2(1, 0), Math.atan2(-Infinity, Infinity), Math.atan2(NaN, 1)]"],
      ["hypot-edges", "[Math.hypot(), Math.hypot(3, 4), Math.hypot(5, 12), Math.hypot(NaN, Infinity), Math.hypot(-0, -0), Object.is(Math.hypot(-0, -0), -0)]"],
      ["big-rounding", "[Math.floor(2 ** 53), Math.ceil(-(2 ** 53)), Math.trunc(1e300), Math.floor(-1e-300), Math.round(4503599627370497.5)]"],
      ["random-shape", '(() => { let ok = typeof Math.random() === "number"; for (let i = 0; i < 20; i++) { const r = Math.random(); if (!(r >= 0 && r < 1)) ok = false; } return ok; })()'],
      ["bigint-error", "Math.floor(1n)"],
    ];
    for (let i = 0; i < 6; i++) {
      const a = randomDoubleLiteral(rng);
      const b = randomDoubleLiteral(rng);
      list.push([
        `rand-exact-${i}`,
        `(() => { const a = ${a}, b = ${b}; return [Math.floor(a), Math.ceil(a), Math.trunc(a), Math.abs(a), Math.sign(a), Math.fround(a), Math.min(a, b), Math.max(a, b), Math.imul(a | 0, b | 0), Math.sqrt(Math.abs(a))]; })()`,
      ]);
    }
    return entries("math", list);
  },

  bigint(rng) {
    const list = [
      ["basic-ops", "[123n + 456n, 10n ** 30n, 2n ** 200n, -7n / 2n, -7n % 2n, 7n / -2n, 7n % -2n, 1n << 100n, -1n >> 1n, -1n >> 100n]"],
      ["bitwise", "[0xffn & 0x0fn, 0xf0n | 0x0fn, 0xffn ^ 0x0fn, ~0n, ~(-1n), 1n << 0n, 1n >> 128n]"],
      ["compare", "[1n === 1n, 1n == 1, 1n < 2, 2n > 1n, 1n <= 1, [3n, 1n, 2n].sort((a, b) => a < b ? -1 : a > b ? 1 : 0), [10n, 2n, 1n].sort()]"],
      ["toString-radix", "[255n.toString(16), (-255n).toString(2), 12345678901234567890n.toString(36), 0n.toString(), (-0n).toString()]"],
      ["as-int-n", "[BigInt.asIntN(8, 255n), BigInt.asIntN(8, 128n), BigInt.asIntN(0, 5n), BigInt.asUintN(8, -1n), BigInt.asUintN(64, 2n ** 64n + 3n), BigInt.asIntN(3, -9n)]"],
      ["conversions", '[BigInt(0), BigInt(-0), BigInt("0x10"), BigInt(" 42 "), BigInt(true), BigInt(false), Number(1n), BigInt(Number.MAX_SAFE_INTEGER)]'],
      ["literals", "[0x1fn, 0b1010n, 0o17n, 1_000_000n, (2n ** 64n).toString()]"],
      ["number-mix", "1n + 1"],
      ["json-error", "JSON.stringify(1n)"],
      ["divide-zero", "1n / 0n"],
      ["mod-zero", "1n % 0n"],
      ["shift-negative", "1n << -1n"],
      ["bad-conversion-fraction", "BigInt(1.5)"],
      ["bad-conversion-string", 'BigInt("1n")'],
      ["toString-bad-radix", "1n.toString(1)"],
      ["factorial", "(() => { let acc = 1n; for (let i = 2n; i <= 50n; i++) acc *= i; return acc; })()"],
      ["fibonacci", "(() => { let a = 0n, b = 1n; for (let i = 0; i < 100; i++) { const t = a + b; a = b; b = t; } return [a, b]; })()"],
    ];
    for (let i = 0; i < 5; i++) {
      const a = randomBigInt(rng, 128);
      const b = randomBigInt(rng, 128) || 1n;
      const shift = BigInt(rng.int(80));
      list.push([
        `rand-ops-${i}`,
        `(() => { const a = ${bigintLiteral(a)}, b = ${bigintLiteral(b)}, s = ${bigintLiteral(shift)}; return [a + b, a - b, a * b, a / b, a % b, a & b, a | b, a ^ b, a << s, a >> s, BigInt.asIntN(64, a), BigInt.asUintN(64, b)]; })()`,
      ]);
    }
    return entries("bigint", list);
  },

  string(rng) {
    const list = [
      ["utf16-basics", '(() => { const s = "a\\uD83D\\uDE00b\\uD800c"; return [s.length, s.charCodeAt(0), s.charCodeAt(3), s.charCodeAt(4), s.codePointAt(1), s.codePointAt(4), [...s].map(x => x.length)]; })()'],
      ["from-code-points", '[String.fromCharCode(0xD800, 0xDC00), String.fromCodePoint(0x1F600), String.fromCharCode(65, 66, 67), String.fromCodePoint(0x10FFFF), String.fromCharCode()]'],
      ["lone-surrogates-json", 'JSON.stringify("\\uD800x\\uDFFF")'],
      ["slice-methods", '(() => { const s = "abcdef"; return [s.slice(1, 4), s.slice(-2), s.slice(4, 1), s.substring(4, 1), s.substr(-3, 2), s.at(-1), s.at(6)]; })()'],
      ["index-methods", '(() => { const s = "ababa"; return [s.indexOf("ba"), s.lastIndexOf("ba"), s.indexOf("ba", 2), s.includes("bab"), s.startsWith("aba"), s.endsWith("ba"), s.search(/b/), s.match(/ba/g)]; })()'],
      ["case-pad-trim", '["  \\t\\n\\u00a0x\\u2003 ".trim(), "a".padStart(5, "xy"), "abc".padEnd(2, "z"), "abc".repeat(3), "AbC".toLowerCase(), "AbC".toUpperCase(), "ß".toUpperCase(), "İ".toLowerCase()]'],
      ["repeat-error", '"a".repeat(-1)'],
      ["repeat-infinity-error", '"a".repeat(Infinity)'],
      ["split", '["a,b,,c".split(","), "abc".split(""), "abc".split("", 2), "a1b2c".split(/\\d/), "".split(","), "a,b,c".split(",", 0), "x".split(/(?:)/)]'],
      ["replace", '["abcabc".replace("b", "$&$&"), "abc".replace(/b/, "$`-$\\x27-$$"), "a1b22".replace(/(\\d+)/g, (m, d, off) => d * 2 + ":" + off), "aaa".replaceAll("a", "b")]'],
      ["match-all", '(() => { const out = []; for (const m of "a1b22".matchAll(/(\\d)(\\d)?/g)) out.push([m[0], m[1], m[2], m.index]); return out; })()'],
      ["tagged-template", '(() => { function tag(strings, ...vals) { return [strings.raw.slice(), strings.slice(), vals]; } return tag`a\\n${1}b\\t${2}`; })()'],
      ["normalize-wellformed", '["é".normalize("NFD").length, "e\\u0301".normalize("NFC"), "\\uD800".normalize("NFC"), "\\uD800".isWellFormed(), "a\\uD800b".toWellFormed()]'],
      ["from-code-point-error", "String.fromCodePoint(-1)"],
      ["from-code-point-range", "String.fromCodePoint(0x110000)"],
      ["normalize-type-error", "String.prototype.normalize.call(123)"],
      ["concat-errors", "null.concat(1)"],
      ["char-at-code", '(() => { const s = "\\uFFFD\\u{1F600}"; return [s.charAt(0), s.charCodeAt(0), s.codePointAt(0), s.at(-1), s.length]; })()'],
    ];
    for (let i = 0; i < 6; i++) {
      const a = randomString(rng, 10);
      const b = randomString(rng, 6);
      const start = rng.int(8);
      const end = rng.int(12);
      list.push([
        `rand-ops-${i}`,
        `(() => { const s = ${jsString(a)}, t = ${jsString(b)}; return [s.length, s.charCodeAt(${rng.int(10)}), s.slice(${start}, ${end}), s.substring(${start}, ${end}), s.indexOf(t), s.includes(t), s.toUpperCase(), s.toLowerCase(), s.concat(t), (s + t).split(${jsString(rng.pick(["", "a", "\\u00e9", " "]))}), s.replace(${jsString(rng.pick(["a", "\\u0000", "\\u00e9"]))}, t), s.trim()]; })()`,
      ]);
    }
    return entries("string", list);
  },

  uri(rng) {
    const list = [
      ["encode-uri", 'encodeURI("https://example.com/a b?x=1&y=é#frag")'],
      ["encode-component", 'encodeURIComponent("https://example.com/a b?x=1&y=é#frag")'],
      ["unreserved", 'encodeURIComponent("ABCabc012-_.!~*\\x27()")'],
      ["decode-reserved", '[decodeURI("%2F%3F%23%20%26%3D"), decodeURIComponent("%2F%3F%23%20%26%3D")]'],
      ["roundtrip-unicode", '(() => { const s = "héllo 日本語 😀"; const e = encodeURIComponent(s); return [e, decodeURIComponent(e), encodeURI(s), decodeURI(encodeURI(s))]; })()'],
      ["encode-surrogate-error", 'encodeURIComponent("\\uD800")'],
      ["encode-uri-surrogate-error", 'encodeURI("a\\uDC00b")'],
      ["decode-percent-error", 'decodeURIComponent("%")'],
      ["decode-short-error", 'decodeURIComponent("%2")'],
      ["decode-bad-hex-error", 'decodeURIComponent("%G0")'],
      ["decode-overlong-error", 'decodeURIComponent("%C0%AF")'],
      ["decode-surrogate-error", 'decodeURIComponent("%ED%A0%80")'],
      ["decode-truncated-error", 'decodeURIComponent("%E0%A4%A")'],
      ["decode-too-large-error", 'decodeURIComponent("%F4%90%80%80")'],
      ["decode-uri-malformed", 'decodeURI("%E0%A4%A")'],
      ["control-chars", 'encodeURIComponent("\\u0000\\u001f\\u007f")'],
      ["lowercase-hex", 'decodeURIComponent("%e2%82%ac%2f")'],
      ["plus-space", '[decodeURIComponent("a+b"), encodeURIComponent("a+b"), decodeURI("a+b")]'],
    ];
    for (let i = 0; i < 5; i++) {
      const text = randomString(rng, 10);
      const mode = rng.pick(["encodeURI", "encodeURIComponent"]);
      const bad = rng.pick(["%", "%2", "%ZZ", "%C0%80", "%ED%A0%80", "%F4%90%80%80", "%E0%A4"]);
      list.push([
        `rand-${i}`,
        `(() => { const s = ${jsString(text)}; let enc = null; try { enc = ${mode}(s); } catch (e) { return ["err:" + e.name, ${jsString(bad)}]; } return [enc, decodeURIComponent(enc), ${mode === "encodeURI" ? "decodeURI(enc)" : "decodeURIComponent(enc)"}, (() => { try { return decodeURIComponent(${jsString(bad)}); } catch (e) { return "err:" + e.name; } })()]; })()`,
      ]);
    }
    return entries("uri", list);
  },

  regexp(rng) {
    const list = [
      ["exec-fields", '(() => { const m = /(a)(?<x>b)/d.exec("zab"); return [m[0], m[1], m[2], m.index, m.input, m.groups.x, m.indices.map(pair => pair && pair.slice())]; })()'],
      ["global-last-index", '(() => { const re = /a/g; const a = re.exec("baaa"); const b = re.exec("baaa"); const c = re.exec("baaa"); return [a && a.index, re.lastIndex, b && b.index, c && c.index, re.exec("baaa")]; })()'],
      ["sticky", '(() => { const re = /a/y; re.lastIndex = 1; const first = re.exec("ba"); const second = re.exec("ba"); return [first && first[0], re.lastIndex, second]; })()'],
      ["dotall-multiline", '[/a.b/s.test("a\\nb"), /^b/m.test("a\\nb"), /^b/.test("a\\nb"), /a.b/.test("a\\nb")]'],
      ["ignore-case-unicode", '[/é/i.test("É"), /ß/i.test("SS"), /k/i.test("\\u212A"), /\\u{1F600}/u.test("😀")]'],
      ["unicode-astral", '(() => { const s = "a😀b"; return [s.match(/./gu), s.match(/./g), /^.{3}$/.test(s), /^.{4}$/u.test(s), /[\\u{1F600}]/u.test(s)]; })()'],
      ["named-backref", '(() => { const m = /(?<word>\\w+)-\\k<word>/.exec("x foo-foo y"); return [m && m[0], m && m.groups.word, "foo-foo".replace(/(?<w>\\w+)-\\k<w>/, "$<w>!")]; })()'],
      ["lookaround", '["foobar".match(/(?<=foo)bar/)[0], "foobar".match(/foo(?=bar)/)[0], /foo(?!bar)/.exec("foobaz")[0], /(?<!foo)bar/.test("bazbar")]'],
      ["replace-patterns", '["abc".replace(/(b)/, "[$1|$&|$`|$\\x27]"), "abcabc".replace(/b/g, "X"), "a1b2".replace(/(\\d)/g, (m, d, off, str) => d + ":" + off + ":" + str.length)]'],
      ["replace-all-error", '"aaa".replaceAll(/a/, "b")'],
      ["split-captures", '["a1b2c".split(/(\\d)/), "a1b".split(/(\\d)/, 2), "abc".split(/b*/)]'],
      ["match-global", '(() => { const m = "a1b22".match(/(\\d)(\\d)?/g); return [m, "abc".match(/z/), "a1b2".search(/\\d/), "a1b2".search(/z/)]; })()'],
      ["to-string-flags", '[String(/ab/gi), new RegExp("a/b", "g").source, new RegExp("a", "ms").flags, /\\//.source]'],
      ["constructor", '[new RegExp("\\\\d+").test("a12"), new RegExp("a", "i").test("A"), new RegExp("a").global]'],
      ["invalid-pattern", 'new RegExp("[")'],
      ["invalid-flags", 'new RegExp("a", "gg")'],
      ["match-all-error", '"abc".matchAll(/a/)'],
      ["lone-surrogate-u", '(() => { const s = "\\uD800"; return [/./u.exec(s)[0].charCodeAt(0), /^.$/u.test(s), /[\\uD800]/u.test(s)]; })()'],
      ["exec-empty-match", '(() => { const re = /(?:)/g; const out = []; let m; let guard = 0; while ((m = re.exec("ab")) !== null && guard++ < 5) { out.push(m.index); re.lastIndex++; } return out; })()'],
    ];
    for (let i = 0; i < 5; i++) {
      const atoms = ["a", "b", "ab", "[a-c]", "[^ab]", "\\\\d", "\\\\w", ".", "(?:ab|a)", "(a)", "a*", "b+", "c?", "^", "$", "\\\\b"];
      const count = 2 + rng.int(3);
      let pattern = "";
      for (let j = 0; j < count; j++) pattern += rng.pick(atoms);
      const flags = rng.pick(["", "g", "i", "gi", "m", "s"]);
      try {
        new RegExp(pattern, flags);
      } catch {
        pattern = "a";
      }
      let input = "";
      const inputLength = rng.int(10);
      for (let j = 0; j < inputLength; j++) input += rng.pick(["a", "b", "c", "1", " ", "\\n"]);
      list.push([
        `rand-${i}`,
        `(() => { const re = new RegExp(${jsString(pattern)}, ${jsString(flags)}); const input = ${jsString(input)}; const first = re.exec(input); re.lastIndex = 0; const test = re.test(input); return [first ? [first[0], first.index, first[1] === undefined ? null : first[1]] : null, test, input.match(re)]; })()`,
      ]);
    }
    return entries("regexp", list);
  },

  array(rng) {
    const list = [
      ["sparse", "(() => { const a = [1, , 3]; a[10] = 11; delete a[0]; return [a.length, 0 in a, 1 in a, 2 in a, a, Object.keys(a), [...a], a.map(x => x * 2), a.filter(() => true)]; })()"],
      ["length-error", "new Array(-1)"],
      ["length-range-error", "new Array(2 ** 32)"],
      ["length-set-range-error", "(() => { const a = []; a.length = -1; return a; })()"],
      ["holes-iteration", "(() => { const a = [1, , 3]; const visited = []; a.forEach((v, i) => visited.push([i, v])); return [visited, a.reduce((acc, v) => acc + v, 0), a.some(x => x === undefined), a.every(x => x !== undefined), Object.entries(a)]; })()"],
      ["from-of", '[Array.from("abc"), Array.from({ length: 3 }, (_, i) => i * 2), Array.from(new Set([1, 2, 2])), Array.of(1, 2, 3), Array.isArray([]), Array.isArray({ length: 0 })]'],
      ["sort-default", '(() => { const a = [3, 1, 20, 10, 2].sort(); const b = ["b", "a", "B", "10", "2"].sort(); const c = [ , 2, 1, undefined].sort(); return [a, b, c.length, Object.keys(c)]; })()'],
      ["sort-stability", '(() => { const a = [{ k: 1, v: "a" }, { k: 1, v: "b" }, { k: 0, v: "c" }, { k: 1, v: "d" }]; a.sort((x, y) => x.k - y.k); return a.map(o => o.v); })()'],
      ["splice", "(() => { const a = [1, 2, 3, 4, 5]; const r = a.splice(-2, 1, 9, 10); return [a, r]; })()"],
      ["splice-omit", "(() => { const a = [1, 2, 3]; const r = a.splice(1); return [a, r]; })()"],
      ["copyWithin-fill", "(() => { const a = [1, 2, 3, 4, 5]; a.copyWithin(0, 3); const b = new Array(5).fill(7, 1, 4); return [a, b]; })()"],
      ["flat-flatMap", "[ [1, [2, , [3]]].flat(Infinity), [1, , 3].flat(), [1, 2].flatMap(x => [x, x * 2]), [1, [2]].flat(0) ]"],
      ["includes-indexOf", "[ [1, , 3].includes(undefined), [1, , 3].indexOf(undefined), [NaN, -0, 0].includes(NaN), [NaN].indexOf(NaN), [1, 2].indexOf(2, -1), [1, 2].includes(1, -2) ]"],
      ["reduce-edges", "[].reduce((a, b) => a + b)"],
      ["reduce-right", "(() => { const r = [[\"a\", \"b\"], [\"c\", \"d\"]].reduceRight((acc, v) => acc.concat(v), []); return r; })()"],
      ["push-pop-shift-unshift", "(() => { const a = [1, 2]; const p = a.push(3, 4); const pop = a.pop(); const sh = a.shift(); const un = a.unshift(0, 9); return [a, p, pop, sh, un]; })()"],
      ["join-toString", '[ [1, , null, undefined, false].join("-"), String([1, , 2]), [].join(), [[1, 2], [3]].toString() ]'],
      ["cyclic-join", "(() => { const a = [1]; a.push(a); return String(a); })()"],
      ["entries-keys-values", "(() => { const a = [\"x\", , \"y\"]; return [[...a.entries()], [...a.keys()], [...a.values()]]; })()"],
      ["reverse", "(() => { const a = [1, , 3, 4]; a.reverse(); return [a, Object.keys(a)]; })()"],
      ["concat-spreadable", "(() => { const o = { length: 2, 0: \"a\", 1: \"b\", [Symbol.isConcatSpreadable]: true }; return [[1].concat(o, 3), [1].concat({ length: 1, 0: \"z\" })]; })()"],
      ["at-find", '[ [1, 2, 3].at(-1), [1, 2, 3].at(3), [1, 2, 3].find(x => x > 1), [1, 2, 3].findIndex(x => x < 1), [1, 2, 3].findLast(x => x < 3) ]'],
    ];
    for (let i = 0; i < 5; i++) {
      const length = 3 + rng.int(6);
      const values = [];
      for (let j = 0; j < length; j++) values.push(rng.int(200) - 50);
      const start = rng.int(length + 1);
      const del = rng.int(3);
      const items = [rng.int(100), rng.int(100)].slice(0, rng.int(3));
      const needle = rng.pick(values);
      list.push([
        `rand-ops-${i}`,
        `(() => { const a = [${values.join(", ")}]; const b = a.slice(); const removed = b.splice(${start}, ${del}${items.length > 0 ? `, ${items.join(", ")}` : ""}); return [a, removed, b, a.join("|"), a.slice().sort((x, y) => x - y), a.includes(${needle}), a.indexOf(${needle}), a.map(x => x * 2), a.filter(x => x % 2 === 0)]; })()`,
      ]);
    }
    return entries("array", list);
  },

  object(rng) {
    const list = [
      ["keys-order", '(() => { const o = {}; o[2] = "a"; o.z = "b"; o[1] = "c"; o.a = "d"; o[0] = "e"; o["01"] = "f"; o["-1"] = "g"; o.b = "h"; return [Object.keys(o), Object.values(o), Object.entries(o), o]; })()'],
      ["getown", '(() => { const proto = { inherited: 1 }; const o = Object.create(proto); Object.defineProperty(o, "hidden", { value: 2, enumerable: false }); o.visible = 3; const d = Object.getOwnPropertyDescriptor(o, "hidden"); return [Object.keys(o), Object.getOwnPropertyNames(o), Object.getOwnPropertySymbols(o).length, d.value, d.writable, d.enumerable, d.configurable, Object.getOwnPropertyDescriptor(o, "visible") !== undefined]; })()'],
      ["define-property", '(() => { const o = {}; let backing = 1; Object.defineProperty(o, "x", { get() { return backing * 2; }, set(v) { backing = v; }, enumerable: true, configurable: true }); o.x = 5; return [o.x, Object.keys(o), Object.getOwnPropertyDescriptor(o, "x").get instanceof Function]; })()'],
      ["define-non-configurable", '(() => { const o = {}; Object.defineProperty(o, "x", { value: 1, configurable: false, writable: false }); Object.defineProperty(o, "x", { value: 2 }); return o.x; })()'],
      ["assign-spread", '(() => { const sym = Symbol("s"); const src = { a: 1, [sym]: 2 }; Object.defineProperty(src, "hidden", { value: 3, enumerable: false }); const target = Object.assign({}, null, undefined, "xy", src); const spread = { ...src, b: 4 }; return [Object.keys(target), target.x, target.y, Object.getOwnPropertySymbols(target).length, Object.keys(spread), spread.b]; })()'],
      ["create-proto", '(() => { const base = { a: 1 }; const o = Object.create(base, { b: { value: 2, enumerable: true } }); const chain = []; for (const k in o) chain.push(k); return [o.a, o.b, Object.keys(o), chain, Object.getPrototypeOf(o) === base, Object.getPrototypeOf(Object.create(null)) === null]; })()'],
      ["prototype-mutation", '(() => { const key = "__ks_polluted__"; Object.defineProperty(Object.prototype, key, { value: 42, enumerable: true, configurable: true }); const o = { a: 1 }; try { const inherited = []; for (const k in o) inherited.push(k); return [o[key], key in o, Object.prototype.hasOwnProperty.call(o, key), Object.keys(o), inherited]; } finally { delete Object.prototype[key]; } })()'],
      ["array-prototype-mutation", '(() => { const old = Array.prototype.map; const seen = []; Array.prototype.map = function (fn) { seen.push("patched"); return old.call(this, fn); }; try { return [[1, 2].map(x => x + 1), seen.length]; } finally { Array.prototype.map = old; } })()'],
      ["proto-literal", '(() => { const a = { __proto__: null, x: 1 }; const b = { ["__proto__"]: null }; const parsed = JSON.parse(\'{"__proto__": {"p": 1}}\'); return [Object.getPrototypeOf(a) === null, Object.keys(a), Object.keys(b), Object.prototype.hasOwnProperty.call(parsed, "__proto__"), parsed.__proto__]; })()'],
      ["accessors-this", '(() => { const proto = { get x() { return this._x + 1; }, set x(v) { this._x = v; } }; const o = Object.create(proto); o.x = 4; return [o.x, o._x, Object.keys(o)]; })()'],
      ["freeze-seal", '(() => { const a = Object.freeze({ x: 1 }); const b = Object.seal({ y: 2 }); a.x = 9; b.y = 3; b.z = 4; delete b.y; return [a.x, Object.isFrozen(a), Object.isSealed(a), b.y, b.z, Object.isExtensible(a), Object.isExtensible(b)]; })()'],
      ["freeze-strict-error", '(() => { "use strict"; const a = Object.freeze({ x: 1 }); a.x = 9; return a.x; })()'],
      ["symbols", '(() => { const s1 = Symbol("a"); const s2 = Symbol.for("key"); const o = { [s1]: 1 }; return [String(s1), s1.description, Symbol.keyFor(s2), Symbol.for("key") === s2, Object.getOwnPropertySymbols(o)[0] === s1, Object.keys(o)]; })()'],
      ["from-entries", '[Object.fromEntries([["a", 1], ["b", 2]]), Object.fromEntries(new Map([["x", 9]]))]'],
      ["getown-proto", "[Object.getPrototypeOf(1) === Number.prototype, Object.getPrototypeOf({}) === Object.prototype, Object.getPrototypeOf(Object.prototype)]"],
      ["setprototype", '(() => { const o = { a: 1 }; Object.setPrototypeOf(o, { b: 2 }); return [o.a, o.b, Object.keys(o), Object.getPrototypeOf(o).b]; })()'],
      ["define-property-type-error", "Object.defineProperty(1, 'x', { value: 1 })"],
      ["entries-getters", '(() => { const log = []; const o = { get a() { log.push("get-a"); return 1; }, b: 2 }; const entries = Object.entries(o); return [entries, log]; })()'],
    ];
    const keyPool = ["a", "b", "c", "0", "2", "10", "01", "-1", "z"];
    for (let i = 0; i < 5; i++) {
      const count = 2 + rng.int(5);
      const lines = [];
      for (let j = 0; j < count; j++) {
        const key = rng.pick(keyPool);
        lines.push(`o[${jsString(key)}] = ${rng.int(100)};`);
      }
      list.push([
        `rand-${i}`,
        `(() => { const o = {}; ${lines.join(" ")} return [o, Object.keys(o), Object.entries(o)]; })()`,
      ]);
    }
    return entries("object", list);
  },

  date(rng) {
    const list = [
      ["epoch", "(() => { const d = new Date(0); return [d.getTime(), d.toISOString(), d.getUTCFullYear(), d.getUTCMonth(), d.getUTCDate(), d.getUTCDay(), d.getUTCHours(), d.getUTCMinutes(), d.getUTCSeconds(), d.getUTCMilliseconds()]; })()"],
      ["utc-components", "[Date.UTC(2020, 1, 29, 12, 34, 56, 789), Date.UTC(99, 0, 1), Date.UTC(2000, 0, 1), Date.UTC()]"],
      ["constructor-components", "new Date(2021, 0, 31, 23, 59, 59, 999).toISOString()"],
      ["strings", '["2020-01-01T00:00:00.000Z", "2020-01-01T00:00:00Z", "2020-01-01", "2020-01-01T12:00:00+05:30", "2020-13-01", "not a date", "2020-02-29T00:00:00.000Z"].map(s => { const t = Date.parse(s); return Number.isNaN(t) ? "NaN" : t; })'],
      ["invalid", "(() => { const d = new Date(NaN); return [d.getTime(), Number.isNaN(d.getTime()), String(d), d.valueOf()]; })()"],
      ["invalid-toISOString", "new Date(NaN).toISOString()"],
      ["iso-range", "[new Date(8.64e15).toISOString(), new Date(-8.64e15).toISOString(), new Date(8.64e15 + 1).getTime(), new Date(-8.64e15 - 1).getTime()]"],
      ["setters", "(() => { const d = new Date(0); const t = d.setUTCFullYear(2020, 13, -1); d.setUTCHours(25, 70, -1, 2000); return [t, d.getTime(), d.toISOString()]; })()"],
      ["rollover", "(() => { const d = new Date(Date.UTC(2020, 0, 31, 25, 70, -1, 2000)); const e = new Date(Date.UTC(2020, -1, 0)); return [d.toISOString(), e.toISOString()]; })()"],
      ["leap", "(() => { const a = new Date(Date.UTC(1900, 1, 29)); const b = new Date(Date.UTC(2000, 1, 29)); const c = new Date(Date.UTC(2021, 1, 29)); return [a.getUTCMonth(), a.getUTCDate(), b.getUTCMonth(), b.getUTCDate(), c.getUTCMonth(), c.getUTCDate()]; })()"],
      ["misc", "(() => { const d = new Date(Date.UTC(2022, 5, 15, 10, 20, 30, 400)); return [d.toJSON(), d.valueOf(), d.getTime(), d.getTimezoneOffset(), typeof Date.now(), d.toUTCString()]; })()"],
      ["neg-zero", "[new Date(-0).getTime(), new Date(0).getTime(), Object.is(new Date(-0).getTime(), -0)]"],
      ["date-called", "(() => { try { return typeof Date(); } catch (e) { return e.name; } })()"],
    ];
    for (let i = 0; i < 5; i++) {
      const year = 1940 + rng.int(131);
      const month = rng.int(15) - 2;
      const day = rng.int(40) - 5;
      const hour = rng.int(48) - 12;
      const minute = rng.int(120) - 30;
      const second = rng.int(120) - 30;
      const ms = rng.int(2000) - 500;
      list.push([
        `rand-utc-${i}`,
        `(() => { const t = Date.UTC(${year}, ${month}, ${day}, ${hour}, ${minute}, ${second}, ${ms}); const d = new Date(t); return [t, d.getUTCFullYear(), d.getUTCMonth(), d.getUTCDate(), d.getUTCDay(), d.getUTCHours(), d.getUTCMinutes(), d.getUTCSeconds(), d.getUTCMilliseconds(), Number.isNaN(t) ? "NaN" : d.toISOString()]; })()`,
      ]);
    }
    for (let i = 0; i < 2; i++) {
      let ms = (BigInt(rng.nextU32()) << 32n) | BigInt(rng.nextU32());
      ms = (ms % 17_280_000_000_000_001n) - 8_640_000_000_000_000n;
      list.push([
        `rand-ms-${i}`,
        `(() => { const t = ${ms.toString()}; const d = new Date(t); return [t, d.getTime(), d.toISOString(), d.getUTCFullYear(), d.getUTCMonth(), d.getUTCDate()]; })()`,
      ]);
    }
    return entries("date", list);
  },

  json(rng) {
    const list = [
      ["stringify-primitives", '[JSON.stringify(undefined), JSON.stringify(null), JSON.stringify(true), JSON.stringify(0), JSON.stringify(-0), JSON.stringify(NaN), JSON.stringify(Infinity), JSON.stringify("a\\uD800\\uDFFF\\u0000\\n")]'],
      ["stringify-lone-surrogates", 'JSON.stringify("\\uD800x\\uDFFF\\u2028\\u2029")'],
      ["stringify-values", '(() => { const sym = Symbol("s"); const o = { a: 1, u: undefined, f() {}, s: sym, [sym]: 2, get g() { return 3; } }; Object.defineProperty(o, "hidden", { value: 4, enumerable: false }); const proto = { inherited: 5 }; Object.setPrototypeOf(o, proto); return [JSON.stringify(o), JSON.stringify([1, undefined, function () {}, sym]), JSON.stringify({ x: new Number(2), y: new String("s"), z: new Boolean(false) }), JSON.stringify(o, ["a", "g", "hidden"])]; })()'],
      ["stringify-toJSON", '[JSON.stringify({ d: new Date(0), x: { toJSON(key) { return key === "x" ? 42 : 0; } } }), JSON.stringify("x", (key, value) => key === "" ? value : value + "!")]'],
      ["stringify-replacer", '(() => { const log = []; const result = JSON.stringify({ a: 1, b: { c: 2, d: 3 }, e: [4, 5] }, function (key, value) { log.push(key + ":" + typeof value); return key === "c" ? undefined : value; }); return [result, log]; })()'],
      ["stringify-space", '(() => { const v = { a: [1, 2], b: { c: true } }; return [JSON.stringify(v, null, 0), JSON.stringify(v, null, 2), JSON.stringify(v, null, 20), JSON.stringify(v, null, "\\t"), JSON.stringify(v, null, "abcdefghijklmnop")]; })()'],
      ["stringify-circular", "(() => { const o = { a: 1 }; o.self = o; return JSON.stringify(o); })()"],
      ["stringify-circular-array", "(() => { const a = [1]; a.push(a); return JSON.stringify(a); })()"],
      ["stringify-bigint", "JSON.stringify({ x: 1n })"],
      ["stringify-shared", '(() => { const x = { a: 1 }; return JSON.stringify([x, x]); })()'],
      ["parse-basic", '(() => { const values = [JSON.parse("1"), JSON.parse("-0"), JSON.parse("1e400"), JSON.parse("\\"a\\\\uD800b\\""), JSON.parse("[1, null, true]"), JSON.parse(" { \\"a\\" : 2 } ")]; return [values, values[3].length, values[3].charCodeAt(1)]; })()'],
      ["parse-reviver", '(() => { const log = []; const out = JSON.parse(\'{"a":1,"b":{"c":2},"z":3}\', function (key, value) { log.push(key + ":" + this === undefined); return key === "b" ? undefined : value; }); return [out, log]; })()'],
      ["parse-invalid", '(() => { const bad = ["{", "[1,]", "{\\"a\\":}", "\'x\'", "01", "NaN", "", "{a:1}", "[1 2]", "+1"]; return bad.map(s => { try { const v = JSON.parse(s); return "ok:" + typeof v; } catch (e) { return "err:" + e.name; } }); })()'],
      ["parse-throw", 'JSON.parse("{")'],
      ["parse-duplicate-keys", '(() => { const o = JSON.parse(\'{"a":1,"a":2,"__proto__":{"p":1}}\'); return [o.a, Object.prototype.hasOwnProperty.call(o, "__proto__"), o.__proto__.p]; })()'],
      ["roundtrip", '(() => { const value = { a: [1, -0, 1.5, 1e21], b: "é😀\\uD800", c: null, d: true }; const text = JSON.stringify(value); return [text, JSON.parse(text)]; })()'],
      ["parse-scalars", '[JSON.parse("true"), JSON.parse("false"), JSON.parse("null"), JSON.parse("\\"\\""), JSON.parse("0.5"), JSON.parse("-1e-7")]'],
      ["stringify-indent-empty", '[JSON.stringify({}, null, 2), JSON.stringify([], null, 2), JSON.stringify({ a: [] }, null, 2)]'],
    ];
    function randomJson(rngValue, depth) {
      const kinds = depth > 0 ? ["num", "str", "bool", "null", "arr", "obj"] : ["num", "str", "bool", "null"];
      const kind = rngValue.pick(kinds);
      if (kind === "num") return rngValue.pick([0, -0, 1, -1, 1.5, 1e21, 1e-7, rngValue.int(1000) - 500]);
      if (kind === "str") return randomString(rngValue, 6);
      if (kind === "bool") return rngValue.bool();
      if (kind === "null") return null;
      if (kind === "arr") {
        const out = [];
        const count = rngValue.int(4);
        for (let i = 0; i < count; i++) out.push(randomJson(rngValue, depth - 1));
        return out;
      }
      const out = {};
      const count = 1 + rngValue.int(3);
      for (let i = 0; i < count; i++) out[rngValue.pick(["a", "b", "c", "d", "e"])] = randomJson(rngValue, depth - 1);
      return out;
    }
    for (let i = 0; i < 5; i++) {
      const text = JSON.stringify(randomJson(rng, 3));
      const space = rng.pick([0, 2, "  ", "\\t"]);
      list.push([
        `rand-${i}`,
        `(() => { const parsed = JSON.parse(${jsString(text)}); return [JSON.stringify(parsed), JSON.stringify(parsed, null, ${jsString(space)})]; })()`,
      ]);
    }
    return entries("json", list);
  },

  collections(rng) {
    const list = [
      ["map-basic", '(() => { const m = new Map(); const k = {}; m.set("a", 1).set(k, 2).set(NaN, 3).set(-0, 4); const seen = []; m.forEach((v, key, map) => seen.push([typeof key === "object" ? "obj" : key, v, map === m])); return [m.size, m.get("a"), m.get(k), m.get(NaN), m.get(0), m.has(-0), m.delete("a"), m.has("a"), [...m.entries()], seen]; })()'],
      ["map-order", '(() => { const m = new Map([["a", 1], ["b", 2], ["c", 3]]); m.delete("b"); m.set("b", 9); const before = [...m]; m.set("a", 8); m.clear(); return [before, [...m], m.size]; })()'],
      ["map-constructor", '(() => { const pair = new Map([["a", 1], ["a", 2]]); const copy = new Map(pair); const fromObj = new Map(Object.entries({ x: 1, y: 2 })); return [[...pair], [...copy], [...fromObj]]; })()'],
      ["map-bad-iterable", "new Map([1])"],
      ["map-iterator", '(() => { const m = new Map([["x", 1]]); const it = m[Symbol.iterator](); return [it.next(), it.next()]; })()'],
      ["set-basic", '(() => { const s = new Set([1, 2, 2, NaN, NaN, -0, 0]); const seen = []; s.forEach((v, v2, set) => seen.push([Object.is(v, -0), v2 === v, set === s, v])); return [s.size, s.has(NaN), s.has(0), s.delete(2), [...s], seen]; })()'],
      ["set-constructor", '(() => { const a = new Set("banana"); const b = new Set(new Set([1, 2])); const c = new Set(); return [[...a], [...b], [...c], c.size]; })()'],
      ["set-bad-iterable", "new Set(1)"],
      ["set-ops", '(() => { const a = new Set([1, 2, 3]); const b = new Set([2, 3, 4]); return [[...a.union(b)], [...a.intersection(b)], [...a.difference(b)], [...a.symmetricDifference(b)], a.isSubsetOf(new Set([1, 2, 3, 4])), a.isSupersetOf(new Set([1, 2])), a.isDisjointFrom(new Set([5]))]; })()'],
      ["weakmap-basic", '(() => { const k1 = {}; const k2 = function () {}; const wm = new WeakMap(); wm.set(k1, 1).set(k2, 2); return [wm.get(k1), wm.get(k2), wm.has(k1), wm.delete(k1), wm.has(k1), wm.get(k1), wm.has({}), wm.get(1)]; })()'],
      ["weakmap-primitive-error", "new WeakMap().set(1, 2)"],
      ["weakset-basic", '(() => { const a = {}; const b = []; const ws = new WeakSet(); ws.add(a).add(b); return [ws.has(a), ws.has(b), ws.delete(a), ws.has(a), ws.has({})]; })()'],
      ["weakset-primitive-error", "new WeakSet().add('x')"],
      ["custom-iterable", '(() => { const iterable = { [Symbol.iterator]() { let i = 0; return { next() { return i < 3 ? { value: i++, done: false } : { value: undefined, done: true }; } }; } }; const m = new Map(Array.from(iterable, v => ["k" + v, v])); return [[...m], [...new Set(iterable)]]; })()'],
      ["map-key-identity", '(() => { const a = {}; const b = {}; const m = new Map([[a, 1], [b, 2]]); return [m.get(a), m.get(b), m.get({}), m.size]; })()'],
      ["map-object-return", "new Map([[1, 'a'], [2, 'b']])"],
      ["set-object-return", "new Set([1, 'a', true])"],
    ];
    const keyPool = ["0", "-0", "NaN", "1", "2", '"a"', '"b"', "true", "null", "k"];
    for (let i = 0; i < 5; i++) {
      const ops = [];
      const count = 4 + rng.int(5);
      for (let j = 0; j < count; j++) {
        const key = rng.pick(keyPool);
        const value = rng.int(50);
        const op = rng.int(8);
        if (op === 0) ops.push(`m.set(${key}, ${value});`);
        else if (op === 1) ops.push(`m.delete(${key});`);
        else if (op === 2) ops.push(`s.add(${key});`);
        else if (op === 3) ops.push(`s.delete(${key});`);
        else if (op === 4) ops.push(`log.push(["mhas", ${key}, m.has(${key})]);`);
        else if (op === 5) ops.push(`log.push(["shas", ${key}, s.has(${key})]);`);
        else if (op === 6) ops.push(`log.push(["sizes", m.size, s.size]);`);
        else ops.push(`log.push(["keys", [...m.keys()].length, [...s.values()].length]);`);
      }
      list.push([
        `rand-${i}`,
        `(() => { const k = { id: 1 }; const m = new Map(); const s = new Set(); const log = []; ${ops.join(" ")} return [log, [...m], [...s], m.size, s.size]; })()`,
      ]);
    }
    return entries("collections", list);
  },

  typedarray(rng) {
    const list = [
      ["int-wrapping", "(() => { const values = [-1, 0, 1, 127, 128, 255, 256, 257, 3.9, NaN, Infinity, -0]; return [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array, Uint32Array].map(C => Array.from(new C(values))); })()"],
      ["float-precision", "(() => { const f32 = new Float32Array([1.1, -0, NaN, Infinity, 1e40, 1e-46]); const f64 = new Float64Array([0.1 + 0.2, -0, NaN, -Infinity, 1e308]); return [Array.from(f32), Object.is(f32[1], -0), Array.from(f64), Object.is(f64[1], -0)]; })()"],
      ["bigint-types", "(() => { const a = new BigInt64Array([1n, -1n, 2n ** 63n - 1n, 2n ** 64n + 5n]); const b = new BigUint64Array([-1n, 0n, 2n ** 64n + 3n]); return [Array.from(a), Array.from(b)]; })()"],
      ["buffer-offset", "(() => { const buf = new ArrayBuffer(16); const a = new Uint8Array(buf, 4, 6); a[0] = 7; a[5] = 9; const b = new Uint8Array(buf, 4, 2); const c = a.subarray(1, 4); return [a.byteOffset, a.length, a.byteLength, b.length, Array.from(b), Array.from(c), c.buffer === buf, a.buffer === buf]; })()"],
      ["slice-set", "(() => { const a = new Int16Array([1, 2, 3, 4]); const b = a.slice(1, 3); const view = new Uint8Array(6); view.set([10, 20], 2); view.set(new Uint8Array([1, 2]), 4); return [Array.from(b), b.buffer !== a.buffer, Array.from(view)]; })()"],
      ["fill-copyWithin", "(() => { const a = new Int8Array(6); a.fill(5, 1, 4); a.copyWithin(0, 3); return Array.from(a); })()"],
      ["sort", "(() => { const a = new Float64Array([3, -1, NaN, -0, 0, 2.5, 10]); const b = new Int16Array([-5, 3, 1, 9]); b.sort((x, y) => y - x); return [Array.from(a.sort()), Array.from(b)]; })()"],
      ["methods", "(() => { const a = new Uint8Array([1, 2, 3, 4]); return [a.at(-1), a.includes(2), a.indexOf(3), a.find(x => x > 2), a.reduce((s, x) => s + x, 0), Array.from(a.map(x => x * 2)), Array.from(a.filter(x => x % 2 === 0)), a.join('-')]; })()"],
      ["includes-nan-zero", "(() => { const a = new Float64Array([NaN, -0, 0]); const b = new Uint8Array([1, 2, 1]); return [a.includes(NaN), a.indexOf(NaN), a.includes(-0), a.indexOf(0), b.lastIndexOf(1), b.includes(2, -2)]; })()"],
      ["data-view", "(() => { const buf = new ArrayBuffer(16); const dv = new DataView(buf); dv.setUint16(0, 0x1234); dv.setUint16(2, 0x1234, true); dv.setInt32(4, -123456); dv.setFloat32(8, 1.5); dv.setFloat64(8, 0.1); return [dv.getUint16(0), dv.getUint16(2), dv.getUint16(2, true), dv.getInt32(4), dv.getFloat32(8), dv.getFloat64(8), buf.byteLength]; })()"],
      ["data-view-bigint", "(() => { const buf = new ArrayBuffer(8); const dv = new DataView(buf); dv.setBigInt64(0, -2n); const a = dv.getBigInt64(0); dv.setBigUint64(0, 2n ** 64n - 1n, true); return [String(a), String(dv.getBigUint64(0)), String(dv.getBigInt64(0, true))]; })()"],
      ["errors-length", "new Int8Array(-1)"],
      ["errors-offset", "new Uint8Array(new ArrayBuffer(4), 5)"],
      ["errors-dataview", "new DataView(new ArrayBuffer(4), 2, 4)"],
      ["buffer-shared", "(() => { const a = new Uint16Array(4); a[0] = 0x1234; const bytes = new Uint8Array(a.buffer); return [bytes.length, bytes[0], bytes[1], a.BYTES_PER_ELEMENT, a.byteLength]; })()"],
      ["from-arraylike", "(() => { const a = Uint8Array.from({ length: 3 }, (_, i) => i * 3); const b = Float32Array.of(1.5, 2.5); const c = new Uint8Array('abc'); return [Array.from(a), Array.from(b), Array.from(c.codePointAt ? Uint8Array.from(c) : c)]; })()"],
      ["array-return", "new Uint8Array([0, 1, 127, 128, 255])"],
    ];
    const types = ["Int8Array", "Uint8Array", "Uint8ClampedArray", "Int16Array", "Uint16Array", "Int32Array", "Uint32Array", "Float32Array", "Float64Array"];
    for (let i = 0; i < 5; i++) {
      const type = rng.pick(types);
      const count = 3 + rng.int(5);
      const values = [];
      for (let j = 0; j < count; j++) {
        values.push(rng.pick([-300, -128.5, -1.5, 0, 1, 127, 128, 255, 256, 65535, 2 ** 31, 2 ** 32, 1e-40, 0.1]));
      }
      const start = rng.int(count);
      list.push([
        `rand-${i}`,
        `(() => { const a = new ${type}([${values.map(numberLiteral).join(", ")}]); const mapped = a.map(x => x + 1); return [Array.from(a), Array.from(mapped), a.byteLength, a.length, Array.from(a.slice(${start})), a.join("|")]; })()`,
      ]);
    }
    return entries("typedarray", list);
  },

  proxy(rng) {
    const list = [
      ["get-set", '(() => { const log = []; const target = { x: 1 }; const p = new Proxy(target, { get(t, k, r) { log.push(["get", String(k), r === p]); return Reflect.get(t, k, r); }, set(t, k, v, r) { log.push(["set", String(k), v]); return Reflect.set(t, k, v, r); } }); const a = p.x; p.y = 2; return [a, p.y, target.y, target.x, log]; })()'],
      ["has-delete", '(() => { const log = []; const p = new Proxy({ x: 1, y: 2 }, { has(t, k) { log.push(["has", String(k)]); return k in t; }, deleteProperty(t, k) { log.push(["delete", String(k)]); return delete t[k]; } }); return ["x" in p, "z" in p, delete p.x, p.x, log]; })()'],
      ["ownkeys-keys", '(() => { const log = []; const p = new Proxy({ a: 1, b: 2 }, { ownKeys(t) { log.push("ownKeys"); return ["a", "b"]; }, getOwnPropertyDescriptor(t, k) { log.push("gopd:" + String(k)); return Object.getOwnPropertyDescriptor(t, k); } }); const keys = Object.keys(p); return [keys, log]; })()'],
      ["descriptor-define", '(() => { const log = []; const target = {}; const p = new Proxy(target, { getOwnPropertyDescriptor(t, k) { log.push("get:" + String(k)); return Reflect.getOwnPropertyDescriptor(t, k); }, defineProperty(t, k, d) { log.push("define:" + String(k)); return Reflect.defineProperty(t, k, d); } }); Object.defineProperty(p, "a", { value: 1, enumerable: true }); return [Object.getOwnPropertyDescriptor(p, "a").value, target.a, log]; })()'],
      ["proto-extensible", '(() => { const log = []; const proto = { z: 3 }; const p = new Proxy({}, { getPrototypeOf(t) { log.push("gpo"); return Object.getPrototypeOf(t); }, setPrototypeOf(t, v) { log.push("spo"); return Reflect.setPrototypeOf(t, v); }, isExtensible(t) { log.push("isExt"); return Reflect.isExtensible(t); }, preventExtensions(t) { log.push("prevExt"); return Reflect.preventExtensions(t); } }); Object.setPrototypeOf(p, proto); const ext = Object.isExtensible(p); Object.preventExtensions(p); return [Object.getPrototypeOf(p) === proto, ext, Object.isExtensible(p), log]; })()'],
      ["apply-construct", '(() => { const log = []; const fn = new Proxy(function (a, b) { return a + b; }, { apply(t, thisArg, args) { log.push(["apply", args.length]); return Reflect.apply(t, thisArg, args); }, construct(t, args, newTarget) { log.push(["construct", args.length, newTarget === p]); return { sum: args[0] + args[1] }; } }); const p = fn; const sum = fn(1, 2); const obj = new fn(3, 4); return [sum, obj.sum, log]; })()'],
      ["revocable", '(() => { const { proxy, revoke } = Proxy.revocable({ x: 1 }, {}); const before = proxy.x; revoke(); try { return [before, proxy.x]; } catch (e) { return [before, e.name, proxy.x]; } })()'],
      ["revoked-error", '(() => { const { proxy, revoke } = Proxy.revocable({}, {}); revoke(); return proxy.x; })()'],
      ["invariant-get", '(() => { const target = {}; Object.defineProperty(target, "x", { value: 1, writable: false, configurable: false }); return new Proxy(target, { get() { return 2; } }).x; })()'],
      ["invariant-ownkeys", '(() => { const target = {}; Object.defineProperty(target, "x", { value: 1, enumerable: true, configurable: false }); return Object.keys(new Proxy(target, { ownKeys() { return []; } })); })()'],
      ["invariant-extensible", "(() => { const target = Object.preventExtensions({ a: 1 }); return new Proxy(target, { getOwnPropertyDescriptor() { return { value: 2, configurable: true, enumerable: true, writable: true }; } }).a; })()"],
      ["invariant-set", '(() => { "use strict"; const target = {}; Object.defineProperty(target, "x", { value: 1, writable: false, configurable: false }); const p = new Proxy(target, { set() { return true; } }); p.x = 2; return p.x; })()'],
      ["reflect-defaults", '(() => { const o = { a: 1 }; return [Reflect.get(o, "a"), Reflect.has(o, "a"), Reflect.set(o, "b", 2), o.b, Reflect.deleteProperty(o, "a"), "a" in o, Reflect.ownKeys(o), Reflect.isExtensible(o), Reflect.getPrototypeOf(o) === Object.prototype]; })()'],
      ["array-target", '(() => { const log = []; const arr = [1, 2]; const p = new Proxy(arr, { set(t, k, v, r) { log.push(String(k)); return Reflect.set(t, k, v, r); } }); p.push(3); return [Array.isArray(p), p.length, [...p], log, Array.isArray(new Proxy({}, {}))]; })()'],
      ["prototype-chain", '(() => { const log = []; const proto = new Proxy({ z: 7 }, { get(t, k, r) { log.push("get:" + String(k) + ":" + (r === o)); return Reflect.get(t, k, r); } }); const o = Object.create(proto); o.a = 1; return [o.z, log]; })()'],
      ["trap-order", '(() => { const log = []; const p = new Proxy({ a: 1, b: 2 }, { get(t, k, r) { log.push("get:" + String(k)); return Reflect.get(t, k, r); }, has(t, k) { log.push("has:" + String(k)); return Reflect.has(t, k); }, ownKeys(t) { log.push("ownKeys"); return Reflect.ownKeys(t); }, getOwnPropertyDescriptor(t, k) { log.push("gopd:" + String(k)); return Reflect.getOwnPropertyDescriptor(t, k); } }); const values = [p.a, "b" in p, Object.keys(p), { ...p }]; return [values, log]; })()'],
      ["constructor-error", "new Proxy(1, {})"],
    ];
    const handler = 'const target = { x: 1, y: 2 }; const log = []; const handler = { get(t, k, r) { log.push(["get", String(k)]); return Reflect.get(t, k, r); }, set(t, k, v, r) { log.push(["set", String(k), v]); return Reflect.set(t, k, v, r); }, has(t, k) { log.push(["has", String(k)]); return Reflect.has(t, k); }, deleteProperty(t, k) { log.push(["delete", String(k)]); return Reflect.deleteProperty(t, k); }, ownKeys(t) { log.push(["ownKeys"]); return Reflect.ownKeys(t); }, getOwnPropertyDescriptor(t, k) { log.push(["gopd", String(k)]); return Reflect.getOwnPropertyDescriptor(t, k); }, defineProperty(t, k, d) { log.push(["define", String(k)]); return Reflect.defineProperty(t, k, d); }, getPrototypeOf(t) { log.push(["gpo"]); return Reflect.getPrototypeOf(t); } };';
    for (let i = 0; i < 3; i++) {
      const ops = [];
      const count = 4 + rng.int(4);
      for (let j = 0; j < count; j++) {
        const op = rng.int(7);
        const value = rng.int(50);
        if (op === 0) ops.push("log.push([p.x, p.y]);");
        else if (op === 1) ops.push(`p.x = ${value};`);
        else if (op === 2) ops.push('log.push(["has", "x" in p, "q" in p]);');
        else if (op === 3) ops.push('log.push(["delete", delete p.y, p.y]);');
        else if (op === 4) ops.push("log.push(Object.keys(p));");
        else if (op === 5) ops.push(`log.push(Object.defineProperty(p, "x", { value: ${value}, writable: true, enumerable: true, configurable: true }).x);`);
        else ops.push("log.push(Object.getPrototypeOf(p) === target);");
      }
      list.push([
        `rand-${i}`,
        `(() => { ${handler} const p = new Proxy(target, handler); ${ops.join(" ")} return [log, target]; })()`,
      ]);
    }
    return entries("proxy", list);
  },

  async(rng) {
    const list = [
      ["sync-then", "Promise.resolve(1).then(v => v + 1)"],
      ["order", '(() => { const log = []; log.push("s1"); Promise.resolve().then(() => log.push("m1")).then(() => log.push("m2")); log.push("s2"); return Promise.resolve().then(() => log); })()'],
      ["chain", "Promise.resolve(1).then(v => v * 2).then(v => Promise.resolve(v + 3)).then(v => v)"],
      ["catch-finally", '(() => { const log = []; return Promise.reject(new RangeError("x")).catch(e => { log.push(e.name); return 7; }).finally(() => log.push("f")).then(v => [v, log]); })()'],
      ["executor-throw", 'new Promise(() => { throw new RangeError("boom"); })'],
      ["executor-order", '(() => { const log = []; const p = new Promise((resolve) => { log.push("executor"); resolve(1); resolve(2); }); log.push("after"); return p.then(v => [v, log]); })()'],
      ["async-await", '(async () => { const a = await Promise.resolve(2); try { await Promise.reject(new TypeError("x")); } catch (e) { return [a, e.name]; } })()'],
      ["all", "Promise.all([Promise.resolve(1), 2, Promise.resolve(3)]).then(values => values)"],
      ["all-reject", "Promise.all([Promise.resolve(1), Promise.reject(new RangeError('x'))]).catch(e => e.name)"],
      ["all-settled", "Promise.allSettled([Promise.resolve(1), Promise.reject(new TypeError('x'))]).then(results => results.map(r => r.status + ':' + (r.status === 'fulfilled' ? r.value : r.reason.name)))"],
      ["race", "Promise.race([Promise.resolve('fast'), Promise.resolve('slow')])"],
      ["any", "Promise.any([Promise.reject(new RangeError('a')), Promise.resolve('ok')])"],
      ["any-reject", "Promise.any([]).catch(e => [e.name, e.errors.length])"],
      ["thenable-assimilate", '(async () => { const thenable = { then(resolve) { resolve(42); } }; return [await Promise.resolve(thenable), await thenable]; })()'],
      ["thenable-once", '(async () => { const thenable = { then(resolve, reject) { resolve("first"); reject(new Error("second")); resolve("third"); } }; return await Promise.resolve(thenable); })()'],
      ["then-getter-throws", 'Promise.resolve({ get then() { throw new TypeError("getter"); } })'],
      ["finally-value", "Promise.resolve(5).finally(() => 99).then(v => v)"],
      ["finally-throws", "Promise.resolve(5).finally(() => { throw new RangeError('f'); }).catch(e => e.name)"],
      ["microtask-nested", '(() => { const log = []; const p = Promise.resolve(); for (let i = 0; i < 4; i++) p.then(() => log.push("a" + i)); p.then(() => { log.push("b0"); return Promise.resolve().then(() => log.push("b1")); }); return p.then(() => log); })()'],
      ["constructor-reject", "Promise.reject(new URIError('u')).catch(e => e.name)"],
    ];
    for (let i = 0; i < 4; i++) {
      const start = rng.int(20) - 10;
      const steps = [];
      const count = 2 + rng.int(3);
      for (let j = 0; j < count; j++) {
        const kind = rng.int(4);
        const n = rng.int(7) - 3;
        if (kind === 0) steps.push(`p = p.then(v => v + ${n});`);
        else if (kind === 1) steps.push(`p = p.then(v => v * ${n});`);
        else if (kind === 2) steps.push(`p = p.then(v => Promise.resolve(v - ${n}));`);
        else steps.push(`p = p.then(v => { log.push("s${j}:" + v); return v ^ ${n}; });`);
      }
      list.push([
        `rand-${i}`,
        `(() => { const log = []; let p = Promise.resolve(${start}); ${steps.join(" ")} return p.then(v => { log.push(v); return log; }); })()`,
      ]);
    }
    return entries("async", list);
  },

  syntax(rng) {
    const list = [
      ["arrow-defaults", "((a, b = 2, ...rest) => [a, b, rest])(1, undefined, 3, 4)"],
      ["destructuring", "(() => { const { a, b: { c = 3 } = {}, ...rest } = { a: 1, b: { c: 2 }, d: 4, e: 5 }; return [a, c, rest]; })()"],
      ["destructuring-array", "(() => { const [a, , b = 9, ...rest] = [1, 2, undefined, 4, 5]; return [a, b, rest]; })()"],
      ["spread", "(() => { const a = [1, 3, 2]; const o = { a: 1, ...{ b: 2, a: 3 } }; return [Math.max(...a), o, [...'abc'], { ...o, c: 4 }]; })()"],
      ["optional-nullish", '[null?.a, ({ a: { b: 2 } })?.a?.b, 0 ?? "x", "" ?? "y", undefined ?? "z", null ?? undefined]'],
      ["class-inheritance", '(() => { class Base { constructor(x) { this.x = x; } static s = 1; get val() { return this.x; } } class Derived extends Base { #priv = 2; static { this.s += 1; } constructor() { super(5); } total() { return super.val + this.#priv; } } const d = new Derived(); return [d.total(), Base.s, Derived.s, typeof Derived]; })()'],
      ["numeric-separators", "[1_000, 0xFF_FF, 1n << 4n, 0b1010_0101, 0o7_7]"],
      ["computed-methods", '(() => { const key = "v"; const o = { [key]: 3, get [key + "2"]() { return this[key] * 2; }, *gen() { yield 1; yield 2; } }; return [o.v, o.v2, [...o.gen()]]; })()'],
      ["for-loops", '(() => { const fns = []; for (let i = 0; i < 3; i++) fns.push(() => i); const out = []; outer: for (let i = 0; i < 3; i++) { for (let j = 0; j < 3; j++) { if (j === 2) continue; if (i === 2) break outer; out.push([i, j]); } } return [fns.map(f => f()), out]; })()'],
      ["switch-asi", "(() => {\n  function f() {\n    return\n    5;\n  }\n  let out = [];\n  switch (2) { case 1: out.push(1); case 2: out.push(2); case 3: out.push(3); break; default: out.push(4); }\n  return [f(), out];\n})()"],
      ["try-completion", '(() => { const log = []; try { log.push("try"); throw 5; } catch (e) { log.push("catch:" + e); return log; } finally { log.push("finally"); } })()'],
      ["exponent-assoc", "[2 ** 3 ** 2, (-2) ** 2, 2 ** -1]"],
      ["regexp-literal", '["ABC".replace(/[a-z]+/gi, m => m.toLowerCase()), /a\\/b/.test("a/b"), "\\u{1F600}".length, `x${1 + 2}y`.length]'],
      ["hoisting", "(() => { var a = 1; return [f(), a, typeof g, h]; function f() { return a; } var h = 3; function g() {} })()"],
      ["tdz-caught", '(() => { try { return x; } catch (e) { return e.name; } let x = 1; })()'],
      ["unbound-reference", "(() => missingIdentifier917)()"],
      ["strict-mode", '(() => { "use strict"; const thisValue = (function () { return this; })(); try { undeclaredStrict = 1; return [String(thisValue), "no"]; } catch (e) { return [String(thisValue), e.name]; } })()'],
      ["getter-setter", "(() => { let v = 1; const o = { get x() { return v; }, set x(n) { v = n * 2; } }; o.x = 4; return [o.x, v]; })()"],
      ["label-finally", "(() => { const log = []; try { outer: for (const x of [1, 2, 3]) { try { if (x === 2) break outer; log.push(x); } finally { log.push(\"f\" + x); } } } finally { log.push(\"done\"); } return log; })()"],
      ["invalid-token", "(() => { return 1 + * 2; })()"],
      ["invalid-unterminated", '(() => "unterminated)'],
      ["invalid-let-duplicate", "(() => { let a = 1; let a = 2; return a; })()"],
      ["invalid-regex", "/(/"],
      ["invalid-const", "(() => { const a; return a; })()"],
      ["invalid-strict-with", '(() => { "use strict"; with ({}) { return 1; } })()'],
      ["invalid-bigint", "(() => 1.5n)()"],
      ["invalid-class-super", "(() => class A { constructor() { super(); } })()"],
      ["invalid-arrow-params", "((a, a) => a)(1, 2)"],
      ["invalid-escape", '(() => "\\u{110000}")()'],
      ["invalid-template", "(() => `unterminated)()"],
      ["invalid-break", "(() => { break; })()"],
      ["invalid-optional-assign", "(() => { let a = {}; a?.b = 1; return a; })()"],
    ];
    for (let i = 0; i < 3; i++) {
      const d = rng.int(10);
      const e = rng.int(10);
      const items = [rng.int(50), rng.int(50), rng.int(50)];
      const hasY = rng.bool();
      const z = rng.int(50);
      list.push([
        `rand-destructure-${i}`,
        `(() => { const [a, , b = ${d}, ...rest] = [${items.join(", ")}]; const { x, y: { z: zz = ${e} } = {} } = { x: ${rng.int(50)}${hasY ? `, y: { z: ${z} }` : ""} }; return [a, b, rest, x, zz]; })()`,
      ]);
    }
    return entries("syntax", list);
  },
};

function buildCorpus(seed) {
  const rng = createRng(seed);
  const corpus = {};
  for (const category of CATEGORY_NAMES) {
    const list = CORPUS_BUILDERS[category](rng);
    const seen = new Set();
    corpus[category] = list.map((entry) => {
      const name = entry.name.startsWith(`${category}.`) ? entry.name : `${category}.${entry.name}`;
      if (seen.has(name)) throw new Error(`duplicate case name ${name}`);
      seen.add(name);
      if (typeof entry.source !== "string" || entry.source.trim() === "")
        throw new Error(`case ${name} has no source`);
      let parses = true;
      try {
        new Function(`return (${entry.source});`);
      } catch {
        parses = false;
      }
      if (name.startsWith("syntax.invalid-")) {
        if (parses) throw new Error(`invalid syntax case ${name} parses`);
      } else if (!parses) {
        throw new Error(`case ${name} does not parse`);
      }
      return { category, name, source: entry.source };
    });
  }
  return corpus;
}

function renderHuman(report, candidateLabel) {
  const lines = [];
  const mode =
    report.mode === "self-test" ? "self-test (node vs node)" : `node vs ${candidateLabel}`;
  lines.push(`ks-js-diff ${mode} seed=${report.seed}`);
  for (const [category, item] of Object.entries(report.categories)) {
    const fail = item.failed > 0 ? `, ${item.failed} failed` : "";
    lines.push(`  ${category.padEnd(12)} ${item.passed}/${item.total} passed${fail}`);
  }
  lines.push(`total ${report.totals.passed}/${report.totals.cases} cases passed`);
  for (const [category, item] of Object.entries(report.categories)) {
    for (const mismatch of item.mismatches) {
      lines.push("");
      lines.push(`MISMATCH ${category} ${mismatch.name}`);
      lines.push(`  expected (node): ${mismatch.expected}`);
      lines.push(`  actual: ${mismatch.actual}`);
      lines.push("  reproducer:");
      for (const sourceLine of mismatch.source.split("\n")) lines.push(`    ${sourceLine}`);
    }
  }
  return `${lines.join("\n")}\n`;
}

async function main(argv) {
  let options;
  try {
    options = parseArgs(argv);
  } catch (error) {
    if (error instanceof UsageError) {
      console.error(`[ks-js-diff] ${error.message}\n${USAGE}`);
      return 2;
    }
    throw error;
  }
  if (options.help) {
    console.log(USAGE);
    return 0;
  }
  const categories = options.categories.length > 0 ? options.categories : CATEGORY_NAMES;
  const corpus = buildCorpus(options.seed);
  const groundCommand = [process.execPath, "--eval"];
  const candidateCommand = options.selfTest
    ? groundCommand
    : [options.engine, ...options.engineArgs];
  const entriesToRun = categories.flatMap((category) => corpus[category]);
  const runs = await mapWithConcurrency(entriesToRun, CONCURRENCY, (entry) =>
    runCase(entry, groundCommand, candidateCommand),
  );
  const categoryReports = {};
  let offset = 0;
  let total = 0;
  let passed = 0;
  for (const category of categories) {
    const cases = corpus[category];
    const mismatches = [];
    let categoryPassed = 0;
    for (let i = 0; i < cases.length; i++) {
      const entry = cases[i];
      const run = runs[offset + i];
      if (run.expected === run.actual) categoryPassed++;
      else {
        mismatches.push({
          name: entry.name,
          source: entry.source,
          expected: run.expected,
          actual: run.actual,
        });
      }
    }
    offset += cases.length;
    total += cases.length;
    passed += categoryPassed;
    categoryReports[category] = {
      total: cases.length,
      passed: categoryPassed,
      failed: mismatches.length,
      mismatches,
    };
  }
  const failed = total - passed;
  const candidateLabel = options.selfTest ? "node" : options.engine;
  const report = {
    ok: failed === 0,
    mode: options.selfTest ? "self-test" : "engine",
    seed: options.seed,
    node: process.version,
    groundTruth: { command: groundCommand[0], args: groundCommand.slice(1) },
    candidate: { command: candidateCommand[0], args: candidateCommand.slice(1) },
    totals: { categories: categories.length, cases: total, passed, failed },
    categories: categoryReports,
  };
  if (options.json) process.stdout.write(`${JSON.stringify(report, null, 2)}\n`);
  else process.stdout.write(renderHuman(report, candidateLabel));
  return report.ok ? 0 : 1;
}

if (import.meta.url === pathToFileURL(resolve(process.argv[1] ?? "")).href) {
  main(process.argv.slice(2)).then(
    (code) => {
      process.exitCode = code;
    },
    (error) => {
      console.error(`[ks-js-diff] ${error instanceof Error ? error.message : String(error)}`);
      process.exitCode = 2;
    },
  );
}
