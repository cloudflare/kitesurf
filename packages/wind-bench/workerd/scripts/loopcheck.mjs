// Inspects V8's TurboFan machine code for run_u32 and flags builds where V8
// spills the loop-carried pc phi onto the stack in the dispatch header.
import { spawnSync } from "node:child_process";
import { closeSync, existsSync, mkdirSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { join, resolve } from "node:path";

const engine = process.argv[2];
if (!engine) {
  console.error("usage: loopcheck.sh ENGINE");
  process.exit(2);
}

const root = join(homedir(), ".cache/kitesurf-wind");
const zoo = join(root, "zoo");
const pkg = existsSync(join(zoo, "repo/engines", engine, "wind_zoo_bg.wasm"))
  ? join(zoo, "repo/engines", engine)
  : resolve(engine);
const wasmPath = join(pkg, "wind_zoo_bg.wasm");
if (!existsSync(wasmPath)) {
  console.error("missing wasm: " + wasmPath);
  process.exit(2);
}

// Parses the Wasm binary for run_u32's function index and defined body size
// using the same section-10 body length convention as zoo/fsize.py.
function findRunU32(bytes) {
  let i = 8;
  let imports = 0;
  const sizes = [];
  let targetIndex = -1;
  const leb = () => {
    let r = 0;
    for (let s = 0; ; s += 7) {
      const b = bytes[i++];
      r += (b & 127) * 2 ** s;
      if (b < 128) return r;
    }
  };
  while (i < bytes.length) {
    const kind = bytes[i++];
    const len = leb();
    const end = i + len;
    if (kind === 2) {
      const count = leb();
      for (let k = 0; k < count; k++) {
        const mlen = leb(); i += mlen;
        const flen = leb(); i += flen;
        const desc = bytes[i++];
        if (desc === 0) {
          leb();
          imports++;
        } else if (desc === 1) {
          i++;
          const f = bytes[i++];
          leb();
          if (f & 1) leb();
        } else if (desc === 2) {
          const f = bytes[i++];
          leb();
          if (f & 1) leb();
        } else if (desc === 3) {
          i += 2;
        } else if (desc === 4) {
          i++;
          leb();
        }
      }
    } else if (kind === 10) {
      const count = leb();
      for (let k = 0; k < count; k++) {
        const sz = leb();
        sizes.push(sz);
        i += sz;
      }
    } else if (kind === 0) {
      const nlen = leb();
      const name = Buffer.from(bytes.subarray(i, i + nlen)).toString("utf8");
      i += nlen;
      if (name === "name") {
        while (i < end) {
          const sub = bytes[i++];
          const slen = leb();
          const send = i + slen;
          if (sub === 1) {
            const count = leb();
            for (let k = 0; k < count; k++) {
              const idx = leb();
              const flen = leb();
              const fname = Buffer.from(bytes.subarray(i, i + flen)).toString("utf8");
              i += flen;
              if (/vm::Vm>?::run_u32$/.test(fname)) targetIndex = idx;
            }
          }
          i = send;
        }
      }
    }
    i = end;
  }
  if (targetIndex < imports || targetIndex - imports >= sizes.length) {
    throw new Error("no function run_u32 in " + wasmPath);
  }
  return { index: targetIndex, wasmBytes: sizes[targetIndex - imports] };
}

function parseTurboFanBlock(text) {
  const blocks = text.split("--- WebAssembly code ---").slice(1);
  const tf = blocks.findLast((b) => /^compiler:\s*TurboFan\b/m.test(b));
  if (!tf) return null;
  const sizeMatch = /Instructions \(size = (\d+)\)/.exec(tf);
  if (!sizeMatch) return null;
  const codeBytes = Number(sizeMatch[1]);
  const from = tf.indexOf("Instructions (size");
  let to = tf.indexOf("Protected instructions:", from);
  if (to < 0) to = tf.indexOf("--- End code ---", from);
  const body = to > from ? tf.slice(from, to) : tf.slice(from);
  const code = [];
  const tables = new Map();
  for (const line of body.split("\n")) {
    const entry = /^0x[0-9a-f]+\s+([0-9a-f]+)\s+[0-9a-f]+\s+jump table entry\s+(\d+)/.exec(line);
    if (entry) {
      tables.set(parseInt(entry[1], 16), Number(entry[2]));
      continue;
    }
    const ins = /^0x[0-9a-f]+\s+([0-9a-f]+)\s+([0-9a-f]+)\s+(\S.*)$/.exec(line);
    if (ins) {
      code.push({ at: parseInt(ins[1], 16), size: ins[2].length / 2, text: ins[3].trim() });
    }
  }
  return { codeBytes, code, tables };
}

function analyze(parsed) {
  const { code, tables } = parsed;
  const jumps = [];
  const allTargets = new Set();
  for (let i = 0; i < code.length; i++) {
    const m = /^j[a-z]+\s+.*<\+(0x[0-9a-f]+)>/.exec(code[i].text);
    if (!m) continue;
    const target = parseInt(m[1], 16);
    allTargets.add(target);
    jumps.push({ idx: i, at: code[i].at, target });
  }

  // Pick the large indirect jump whose loop header receives the most backward
  // jumps so inner switches like ExtOp (78 entries, 0 backedges) are ignored.
  let best = null;
  for (let i = 0; i < code.length; i++) {
    const step = code[i];
    if (!/^jmp\s+\[/.test(step.text)) continue;
    const before = code.slice(Math.max(0, i - 14), i).reverse();
    const lea = before.find(({ text }) => /leaq r10,\[rip\+0x/.test(text));
    const lim = before.find(({ text }) => /^(REX\.W )?cmp[lq] \w+,0x/.test(text));
    if (!lea || !lim) continue;
    const first = lea.at + lea.size + parseInt(/rip\+(0x[0-9a-f]+)/.exec(lea.text)[1], 16);
    const count = parseInt(/,(0x[0-9a-f]+)/.exec(lim.text)[1], 16);
    let valid = 0;
    for (let k = 0; k < count && tables.has(first + 8 * k); k++) valid++;
    if (valid < 32) continue;

    const backTargets = new Map();
    for (const j of jumps) {
      if (j.at > step.at && j.target <= step.at && j.target >= step.at - 0x100) {
        backTargets.set(j.target, (backTargets.get(j.target) ?? 0) + 1);
      }
    }
    if (!backTargets.size) continue;
    const [headerAt, backCount] = [...backTargets.entries()].sort((a, b) => b[1] - a[1])[0];
    if (!best || backCount > best.backCount) {
      best = { jmpStep: step, headerAt, backCount };
    }
  }
  if (!best || best.backCount < 10) return null;

  const { jmpStep, headerAt } = best;
  const dispBlock = code.filter((s) => s.at >= headerAt && s.at <= jmpStep.at);
  if (!dispBlock.length) return null;

  const dispatchBytes = jmpStep.at + jmpStep.size - headerAt;
  const isStackLoad = (t) =>
    (!/^(?:REX\.W )?lea[lq] /.test(t) && /,\s*\[rbp-0x[0-9a-f]+\]/.test(t)) ||
    /^(?:REX\.W )?(?:cmp|test)[blwq]?\s+\[rbp-0x[0-9a-f]+\]/.test(t);
  const isStackStore = (t) =>
    !/^(?:REX\.W )?(?:cmp|test)[blwq]?\s/.test(t) && /\[rbp-0x[0-9a-f]+\],/.test(t);

  const stackLoads = dispBlock.filter((s) => isStackLoad(s.text));
  const stackStores = dispBlock.filter((s) => isStackStore(s.text));

  // Identify pc's spill slot from the dispatch reload (bad build) or from the
  // store of next_pc = [pc_reg+0x4] (good build).
  let pcSlot = null;
  if (stackLoads.length) {
    pcSlot = /\[rbp-0x[0-9a-f]+\]/.exec(stackLoads[0].text)?.[0] ?? null;
  }
  if (!pcSlot) {
    const leaNext = dispBlock.find((s) => /^leal\s+(\w+),\[\w+\+0x4\]/.test(s.text));
    const nextReg = leaNext ? /^leal\s+(\w+),/.exec(leaNext.text)[1] : null;
    if (nextReg) {
      const st = dispBlock.find((s) => isStackStore(s.text) && new RegExp("," + nextReg + "$").test(s.text));
      pcSlot = st ? /\[rbp-0x[0-9a-f]+\]/.exec(st.text)?.[0] ?? null : null;
    }
  }

  let pcBackedges = 0;
  if (pcSlot) {
    for (const j of jumps) {
      if (j.at <= jmpStep.at || j.target !== headerAt) continue;
      for (let k = j.idx - 1; k >= Math.max(0, j.idx - 16); k--) {
        const prev = code[k];
        if (/^(?:j[a-z]+|call|ret|int3|ud2|nop)\b/.test(prev.text)) break;
        if (isStackStore(prev.text) && prev.text.includes(pcSlot + ",")) {
          pcBackedges++;
          break;
        }
        if (allTargets.has(prev.at)) break;
      }
    }
  }

  return {
    codeBytes: parsed.codeBytes,
    dispatchBytes,
    loads: stackLoads.length,
    stores: stackStores.length,
    pcBackedges,
  };
}

let tmpDir;
let exitCode = 0;
try {
  const { index, wasmBytes } = findRunU32(readFileSync(wasmPath));
  const tmpBase = join(root, "loopcode");
  mkdirSync(tmpBase, { recursive: true });
  tmpDir = mkdtempSync(join(tmpBase, "loopcheck-"));
  const tiny = join(tmpDir, "tiny.js");
  const outPath = join(tmpDir, "asm.out");
  writeFileSync(tiny, "1+1;\n");
  const outFd = openSync(outPath, "w");
  const { NODE_OPTIONS, ...env } = process.env;
  const flags = [
    "--experimental-wasm-exnref",
    `--wasm-eager-tier-up-function=${index}`,
    `--print-wasm-code-function-index=${index}`,
  ];
  const res = spawnSync(process.execPath, [...flags, join(zoo, "harness/run.mjs"), pkg, tiny], {
    stdio: ["ignore", outFd, "ignore"],
    timeout: 30000,
    env,
  });
  closeSync(outFd);
  if (res.status !== 0) {
    console.error("node failed with status " + res.status);
    exitCode = 2;
  } else {
    const parsed = parseTurboFanBlock(readFileSync(outPath, "utf8"));
    const info = parsed && analyze(parsed);
    if (!info) {
      console.error("could not find dispatch block in " + engine);
      exitCode = 2;
    } else {
      console.log(
        [
          engine,
          `wasm=${wasmBytes}`,
          `code=${info.codeBytes}`,
          `dispatch=${info.dispatchBytes}`,
          `loads=${info.loads}`,
          `stores=${info.stores}`,
          `pc_backedges=${info.pcBackedges}`,
        ].join("\t"),
      );
      if (info.loads > 0) {
        console.error("WARNING: V8 keeps pc on the stack in this build, its speed is not comparable");
        exitCode = 1;
      }
    }
  }
} catch (err) {
  console.error(err instanceof Error ? err.message : String(err));
  exitCode = 2;
} finally {
  if (tmpDir) rmSync(tmpDir, { recursive: true, force: true });
}
process.exit(exitCode);
