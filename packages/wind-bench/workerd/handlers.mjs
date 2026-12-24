// handlers.mjs ENGINE KERNEL...: where the time inside run_u32 goes, by opcode. In a test the two are names in the
// zoo; elsewhere they are paths. OPCODES lists the names of all opcodes in the order of their numbers.
// V8 logs the address of every sample (--prof) and prints the machine code of one function with its jump tables
// (--print-wasm-code-function-index). Together they say which handler each sample was in.
import { spawnSync } from "node:child_process";
import { closeSync, existsSync, mkdtempSync, openSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { cpus, tmpdir } from "node:os";
import { basename, join, resolve } from "node:path";

const [engine, ...kernels] = process.argv.slice(2);
const here = import.meta.dirname;
const runfiles = process.env.JS_BINARY__RUNFILES ?? process.env.RUNFILES_DIR ?? process.env.TEST_SRCDIR;
const zoo = runfiles && readdirSync(runfiles).map((name) => join(runfiles, name)).find((path) => path.includes("zoo") && existsSync(join(path, "kernels")));
const INTERVAL = 250;
const OPCODES = (process.env.OPCODES ?? "").split(",");

function loopIndex(file) {
  const [section] = WebAssembly.Module.customSections(new WebAssembly.Module(readFileSync(file)), "name");
  const bytes = new Uint8Array(section);
  let at = 0;
  const number = () => {
    let value = 0;
    for (let shift = 0; ; shift += 7) {
      const byte = bytes[at++];
      value += (byte & 127) * 2 ** shift;
      if (byte < 128) return value;
    }
  };
  while (at < bytes.length) {
    const [kind, size] = [bytes[at++], number()];
    const end = at + size;
    for (let left = kind === 1 ? number() : 0; left > 0; left--) {
      const [index, length] = [number(), number()];
      at += length;
      if (/vm::Vm>?::run_u32$/.test(Buffer.from(bytes.subarray(at - length, at)).toString())) return index;
    }
    at = end;
  }
  throw new Error("no function run_u32 in " + file);
}

// Splits the printed code into instructions, jump tables and basic blocks.
function readCode(text) {
  const code = [];
  const tables = new Map();
  let base;
  const from = text.indexOf("Instructions (size");
  for (const line of text.slice(from, text.indexOf("Protected instructions:", from)).split("\n")) {
    const entry = /^0x[0-9a-f]+\s+([0-9a-f]+)\s+[0-9a-f]+\s+jump table entry\s+(\d+)/.exec(line);
    const found = /^(0x[0-9a-f]+)\s+([0-9a-f]+)\s+([0-9a-f]+)\s+(\S.*)$/.exec(line);
    if (entry) tables.set(parseInt(entry[1], 16), Number(entry[2]));
    else if (found) {
      base ??= Number(found[1]) - parseInt(found[2], 16);
      code.push({ at: parseInt(found[2], 16), size: found[3].length / 2, text: found[4].trim() });
    }
  }
  return { code, tables, base };
}

function jumps({ code, tables }) {
  const target = (text) => Number(/<\+(0x[0-9a-f]+)>/.exec(text)?.[1] ?? NaN);
  code.forEach((step, i) => {
    const [name] = step.text.split(" ");
    step.next = [];
    if (/^jmp/.test(name) && step.text.includes("[")) {
      // leaq r10,[rip+table]; jmp [r10+index*8], with the number of entries in the comparison before.
      const before = code.slice(Math.max(0, i - 12), i).reverse();
      const lea = before.find(({ text }) => /leaq r10,\[rip\+0x/.test(text));
      const limit = before.find(({ text }) => /^(REX\.W )?cmp[lq] \w+,0x/.test(text));
      const first = lea && lea.at + lea.size + Number(/rip\+(0x[0-9a-f]+)/.exec(lea.text)[1]);
      step.table = [];
      const count = limit ? Number(/,(0x[0-9a-f]+)/.exec(limit.text)[1]) : 0;
      for (let k = 0; k < count && tables.has(first + 8 * k); k++) step.table.push(tables.get(first + 8 * k));
      step.next = step.table;
    } else if (/^jmp/.test(name)) step.next = [target(step.text)];
    else if (/^(ret|int3|ud2|retl|int3l)/.test(name)) step.next = [];
    else {
      if (code[i + 1]) step.next.push(code[i + 1].at);
      if (/^j[a-z]+$/.test(name)) step.next.push(target(step.text));
    }
  });
}

// An instruction belongs to every opcode from whose first instruction it can be reached without a new dispatch.
function owners(parsed) {
  jumps(parsed);
  const { code } = parsed;
  const byAddress = new Map(code.map((step) => [step.at, step]));
  const dispatches = code.filter(({ table }) => table?.length === OPCODES.length);
  if (!dispatches.length) throw new Error("no jump table with " + OPCODES.length + " entries; pass OPCODES");
  const names = new Map();
  dispatches[0].table.forEach((at, number) => names.set(at, [...(names.get(at) ?? []), OPCODES[number]]));
  for (const [start, opcodes] of names) {
    const seen = new Set();
    const open = [start];
    while (open.length) {
      const at = open.pop();
      const step = byAddress.get(at);
      if (!step || seen.has(at)) continue;
      seen.add(at);
      (step.owners ??= []).push(opcodes.join("/"));
      if (!dispatches.includes(step)) open.push(...step.next);
    }
  }
  for (const step of code) {
    const count = step.owners?.length ?? 0;
    step.owner = count === 1 ? step.owners[0] : count > 8 ? "(dispatch)" : count ? "shared:" + step.owners.join("+") : "(entry)";
    step.first = names.has(step.at);
  }
  return byAddress;
}

const { NODE_OPTIONS, ...env } = process.env;
const pkg = zoo ? join(zoo, "engines", engine) : resolve(engine);
const runners = existsSync(join(here, "run.mjs")) ? here : join(here, "harness");
const index = loopIndex(join(pkg, "wind_zoo_bg.wasm"));
console.log("CPU " + cpus()[0].model + " x" + cpus().length + " node " + process.version);
for (const given of kernels) {
  const kernel = zoo ? join(zoo, "kernels", given + ".js") : resolve(given);
  const tmp = mkdtempSync(join(process.env.TEST_TMPDIR ?? tmpdir(), "handlers-"));
  const out = openSync(join(tmp, "out"), "w");
  const flags = ["--experimental-wasm-exnref", "--no-liftoff", "--no-wasm-lazy-compilation", "--prof"];
  flags.push("--prof-sampling-interval=" + INTERVAL, "--logfile=" + join(tmp, "log"), "--no-logfile-per-isolate");
  flags.push("--print-wasm-code-function-index=" + index);
  const runner = join(runners, basename(kernel).startsWith("js_") ? "jsrun.mjs" : "run.mjs");
  spawnSync(process.execPath, [...flags, runner, pkg, kernel], { stdio: ["ignore", out, "ignore"], timeout: 300000, env });
  closeSync(out);
  const text = readFileSync(join(tmp, "out"), "utf8");
  const name = basename(kernel, ".js");
  const result = text.slice(text.lastIndexOf("--- End code ---") + 16).trim().replaceAll("\n", " ; ");
  console.log(["RESULT", basename(engine), name, result.slice(0, 600)].join("\t"));
  const parsed = readCode(text);
  const byAddress = owners(parsed);
  // A sample can hit the address after a call that has not returned, never the middle of an instruction.
  const size = parsed.code.at(-1).at + 16;
  const ranges = [];
  const [handlers, hot] = [new Map(), new Map()];
  let [last, all, wind, inside, samples] = [0, 0, 0, 0, 0];
  for (const line of readFileSync(join(tmp, "log"), "latin1").split("\n")) {
    if (line.startsWith("code-creation,") && line.includes("::")) {
      const part = line.split(",");
      ranges.push([Number(part[4]), Number(part[4]) + Number(part[5])]);
    }
    if (!line.startsWith("tick,")) continue;
    const [, address, time] = line.split(",", 3).map(Number);
    const us = Math.min(last ? time - last : INTERVAL, 4 * INTERVAL);
    last = time;
    all += us;
    if (ranges.some(([from, to]) => address >= from && address < to)) wind += us;
    const at = address - parsed.base;
    if (at < 0 || at >= size) continue;
    inside += us;
    samples++;
    const step = byAddress.get(at);
    const owner = step?.owner ?? "(unknown)";
    const row = handlers.get(owner) ?? [0, 0];
    row[0] += us;
    if (step?.first) row[1] += us;
    handlers.set(owner, row);
    hot.set(at, (hot.get(at) ?? 0) + us);
  }
  const field = ([key, [us, first]]) => `${us} ${first} ${key}`;
  const head = [basename(engine), name, all, wind, inside, samples];
  console.log(["HANDLERS", ...head, ...[...handlers].sort((a, b) => b[1][0] - a[1][0]).map(field)].join("\t"));
  const rows = [...hot].sort((a, b) => b[1] - a[1]).slice(0, 40);
  const show = ([at, us]) => `${us} ${at.toString(16)} ${byAddress.get(at)?.owner} ${byAddress.get(at)?.text.replaceAll(/\s+/g, " ")}`;
  console.log(["HOT", ...head, ...rows.map(show)].join("\t"));
  rmSync(tmp, { recursive: true, force: true });
}
