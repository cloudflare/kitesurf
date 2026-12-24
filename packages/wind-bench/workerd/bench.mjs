// bench.mjs <reps> <kernels> <engines> [profile]: interleaves engines on one machine,
// running Wind Wasm builds in workerd bench (or Node via @node) and native rivals natively.
import { spawnSync } from "node:child_process";
import {
  chmodSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  writeFileSync,
} from "node:fs";
import { cpus, tmpdir } from "node:os";
import { basename, join, resolve } from "node:path";
import { gunzipSync } from "node:zlib";
import { wrapRivalScript } from "./rival-wrap.mjs";
import { parseV8ProfLog, runWorkerdBench } from "./workerd-run.mjs";

const [reps, kernels, engines, profile] = process.argv.slice(2);
const here = import.meta.dirname;
const runfiles =
  process.env.JS_BINARY__RUNFILES ?? process.env.RUNFILES_DIR ?? process.env.TEST_SRCDIR;
const zoo = runfiles
  ? readdirSync(runfiles)
      .filter((n) => n.includes("zoo"))
      .map((n) => join(runfiles, n))
      .find((d) => existsSync(join(d, "kernels")))
  : process.env.ZOO_REPO;
const tmp = mkdtempSync(join(process.env.TEST_TMPDIR ?? tmpdir(), "zoo-"));
const native = {
  hermes: "hermes-v1/hermes-v1",
  v8jitless: "v8/v8_jitless",
  quickjs: "quickjs/quickjs",
  escargot: "escargot/escargot",
  boa: "boa/boa",
  jsc: "jsc/jsc",
};
const pkgs = { wind: resolve(here, "pkg") };
for (const name of readdirSync(join(zoo, "engines")))
  if (name.startsWith("wind-")) pkgs[name] = join(zoo, "engines", name);

let workerdBin = null;
let workerdBanner = "";
const workerdSrc = join(zoo, "engines/workerd/workerd");
if (existsSync(workerdSrc)) {
  workerdBin = join(tmp, "workerd");
  copyFileSync(workerdSrc, workerdBin);
  chmodSync(workerdBin, 0o755);
  const pkgVer = existsSync(join(zoo, "engines/workerd/version"))
    ? readFileSync(join(zoo, "engines/workerd/version"), "utf8").trim()
    : "unknown";
  const sha = existsSync(join(zoo, "engines/workerd/sha256"))
    ? readFileSync(join(zoo, "engines/workerd/sha256"), "utf8").trim().slice(0, 12)
    : "unknown";
  const verOut = spawnSync(workerdBin, ["--version"], { encoding: "utf8" });
  const verInfo = (verOut.stdout ?? "").trim().replace(/\s+/g, " ");
  workerdBanner = ` workerd ${pkgVer} (${verInfo}, sha256 ${sha})`;
}

// With "@mem" a rival opens each text of a bundle when it needs it, as Wind gets it from Node. If it
// held the unpacked bundle from the start, that would count as its memory: up to 154 MiB in QuickJS.
let texts = 0;
function keep(text, mem) {
  if (!mem) return text;
  const file = join(tmp, "text" + texts++);
  writeFileSync(file, text);
  return file;
}

// QuickJS has no option that prints its peak. A timer runs after the script and its promise jobs, and
// the script finds the same globals as without this file.
const PEAK = `(function () {
  const { std, os, print } = globalThis;
  for (const key of ["std", "os", "bjson"]) delete globalThis[key];
  os.setTimeout(() => {
    const status = std.open("/proc/self/status", "r").readAsString();
    print("rss=" + (/VmHWM:\\s*(\\d+)/.exec(status)[1] / 1024).toFixed(1) + "MiB");
  }, 0);
})();`;

// The bundles are compressed, and only jsrun.mjs can read them, so QuickJS gets one unpacked.
// Unpacking into tmp keeps the repo immutable while letting @mem stream each text on demand.
function quickjsBundle(script, mem) {
  const { name, scripts, resources } = JSON.parse(gunzipSync(readFileSync(script)));
  const as = (encoding) =>
    Object.fromEntries(
      Object.entries(resources).map(([path, data]) => [
        path,
        keep(Buffer.from(data, "base64").toString(encoding), mem),
      ]),
    );
  const data = join(tmp, basename(script) + ".json");
  const main = join(tmp, basename(script) + ".main.js");
  writeFileSync(
    data,
    JSON.stringify({
      name,
      mem,
      scripts: scripts.map(({ text }) => ({ text: keep(text, mem) })),
      texts: as("utf8"),
      bytes: as("latin1"),
    }),
  );
  writeFileSync(
    main,
    readFileSync(join(here, "qjsrun.js"), "utf8").replace('"DATA"', JSON.stringify(data)),
  );
  const local = join(tmp, "quickjs");
  if (!existsSync(local)) copyFileSync(join(zoo, "engines", native.quickjs), local);
  chmodSync(local, 0o755);
  return [local, ["--std", main]];
}

function jscBundle(script, mem) {
  const { name, scripts, resources } = JSON.parse(gunzipSync(readFileSync(script)));
  const as = (encoding) =>
    Object.fromEntries(
      Object.entries(resources).map(([path, data]) => [
        path,
        keep(Buffer.from(data, "base64").toString(encoding), mem),
      ]),
    );
  const data = join(tmp, basename(script) + ".jsc.json");
  const main = join(tmp, basename(script) + ".jsc.js");
  writeFileSync(
    data,
    JSON.stringify({
      name,
      mem,
      scripts: scripts.map(({ text }) => ({ text: keep(text, mem) })),
      texts: as("utf8"),
      bytes: as("latin1"),
    }),
  );
  writeFileSync(
    main,
    readFileSync(join(here, "jscrun.js"), "utf8").replace('"DATA"', JSON.stringify(data)),
  );
  return main;
}

// It brings a glibc of its own, newer than the one in zoo/lib. Without the JIT, both JavaScript and
// regular expressions are interpreted, and the interpreter stays the one in assembly (LLInt).
function jsc(script, mem) {
  const lib = join(tmp, "jsc-lib");
  const local = join(tmp, "jsc");
  if (!existsSync(lib)) {
    mkdirSync(lib);
    for (const name of readdirSync(join(zoo, "engines/jsc/lib")))
      copyFileSync(join(zoo, "engines/jsc/lib", name), join(lib, name));
    copyFileSync(join(zoo, "engines", native.jsc), local);
    for (const file of [local, join(lib, "ld-linux-x86-64.so.2")]) chmodSync(file, 0o755);
  }
  return [
    join(lib, "ld-linux-x86-64.so.2"),
    ["--library-path", lib, local, "--useJIT=0", ...(mem ? ["--footprint"] : []), script],
  ];
}

function parseEngineSpec(name) {
  const [engine, ...modes] = name.split("@");
  const mem = modes.includes("mem");
  const warm = modes.includes("warm");
  const useNode = modes.includes("node");
  const trap = modes.includes("trap");
  const v8Flags = [
    ...new Set([
      ...modes
        .filter((mode) => !["warm", "mem", "trap", "node"].includes(mode))
        .map((mode) => "--" + mode),
      ...(pkgs[engine] && !trap ? ["--wasm-enforce-bounds-checks"] : []),
    ]),
  ];
  return { engine, modes, mem, warm, useNode, trap, v8Flags };
}

// Builds the native or Node (@node) command tuple for engines not routed to workerd bench.
// QuickJS and JSC receive fixed-iteration wrappers so they match Wind's exact work count.
function command(name, script) {
  const { engine, mem, warm, v8Flags } = parseEngineSpec(name);
  const warmArg = warm ? ["warm"] : [];
  if (basename(script).startsWith("js_")) {
    const jsrun = join(here, "jsrun.mjs");
    if (engine === "v8jitless") return [process.execPath, ["--jitless", jsrun, "v8", script]];
    const flags = profile ? ["--cpu-prof", "--cpu-prof-interval=250", "--cpu-prof-dir=" + tmp] : [];
    flags.push(...v8Flags);
    if (pkgs[engine])
      return [
        process.execPath,
        ["--experimental-wasm-exnref", ...flags, jsrun, pkgs[engine], script, ...warmArg],
      ];
  }
  if (engine === "quickjs" && basename(script).startsWith("js_")) return quickjsBundle(script, mem);
  if (engine === "jsc") {
    const target = basename(script).startsWith("js_")
      ? jscBundle(script, mem)
      : wrapRivalScript(script, tmp, "jsc");
    return jsc(target, mem);
  }
  if (pkgs[engine]) {
    const flags = ["--experimental-wasm-exnref", ...v8Flags];
    if (profile) flags.push("--cpu-prof", "--cpu-prof-interval=250", "--cpu-prof-dir=" + tmp);
    return [process.execPath, [...flags, join(here, "run.mjs"), pkgs[engine], script, ...warmArg]];
  }
  const local = join(tmp, engine);
  if (!existsSync(local)) {
    copyFileSync(join(zoo, "engines", native[engine]), local);
    chmodSync(local, 0o755);
  }
  const target = engine === "quickjs" ? wrapRivalScript(script, tmp, "qjs") : script;
  if (engine === "quickjs" && mem) {
    writeFileSync(join(tmp, "peak.js"), PEAK);
    return [local, ["--std", "-I", join(tmp, "peak.js"), target]];
  }
  // These two link Debian's ICU, which the executor lacks; the binaries stay as published.
  // Their bundled libraries live in zoo/lib and are loaded via Debian's dynamic linker.
  if (engine !== "hermes" && engine !== "escargot") return [local, [target]];
  const lib = join(tmp, "lib");
  if (!existsSync(lib)) {
    mkdirSync(lib);
    for (const file of readdirSync(join(zoo, "lib"))) {
      copyFileSync(join(zoo, "lib", file), join(lib, file));
      chmodSync(join(lib, file), 0o755);
    }
  }
  return [join(lib, "ld-linux-x86-64.so.2"), ["--library-path", lib, local, target]];
}

console.log(
  "CPU " +
    cpus()[0].model +
    " x" +
    cpus().length +
    " node " +
    process.version +
    " v8 " +
    process.versions.v8 +
    workerdBanner,
);
const order = engines.split(",");
if (Number(process.env.TEST_RUN_NUMBER ?? 1) % 2 === 0) order.reverse();
console.log("ORDER " + order.join(" "));

const workerdProfiles = [];
let profSeq = 0;

async function measure(label, rep, name, kernel, script) {
  const spec = parseEngineSpec(name);
  if (pkgs[spec.engine] && !spec.useNode) {
    if (!workerdBin) {
      console.log(
        [
          label,
          rep,
          name,
          kernel,
          "ERROR workerd binary missing in zoo/engines/workerd/workerd",
        ].join("\t"),
      );
      return;
    }
    const profLabel = `${name.replace(/[^A-Za-z0-9@._-]/g, "_")}-${kernel}-${++profSeq}.v8.log`;
    const profileLog = profile && label === "RESULT" ? join(tmp, profLabel) : null;
    if (profileLog) workerdProfiles.push({ logPath: profileLog, label: profLabel });
    const res = await runWorkerdBench({
      workerdBin,
      pkgDir: pkgs[spec.engine],
      scriptPath: script,
      kernel,
      warm: spec.warm,
      mem: spec.mem,
      v8Flags: spec.v8Flags,
      profileLog,
      tmpDir: tmp,
    });
    for (const line of res.counts)
      console.log(line.replace("\t", "\t" + name + "\t" + kernel + "\t"));
    const text = res.lines.join(" ; ");
    console.log([label, rep, name, kernel, text.slice(0, 2500)].join("\t"));
    return;
  }

  let [bin, args] = command(name, script);
  // The peak that jsc prints starts at the size of the process that started it, which is Node's. Only
  // a process that the shell starts anew begins with a small one.
  if (name === "jsc@mem") [bin, args] = ["/bin/sh", ["-c", '"$0" "$@"; exit $?', bin, ...args]];
  const { NODE_OPTIONS, ...env } = process.env;
  const out = spawnSync(bin, args, { encoding: "utf8", timeout: 300000, env, maxBuffer: 1 << 26 });
  // The peak that jsc prints can be smaller than the current size, because the two come from different
  // counters of Linux. The larger one is then closer to the truth.
  const footprint = /Memory Footprint:\s*Current Footprint: (\d+)\s*Peak Footprint: (\d+)/;
  const rss = (_, now, peak) => "rss=" + (Math.max(now, peak) / 1048576).toFixed(1) + "MiB";
  const all = ((out.stdout ?? "") + (out.stderr ?? "") + (out.error ?? "")).replace(footprint, rss);
  // A statistics build of Wind prints its counts before each result, and zoo/opstats.py reads them.
  // They would not fit into the line below, which other scripts search for results.
  const lines = all.trim().split("\n");
  const counts = lines.filter((line) => /^(OPS|PAIRS|TRIPLES|EXITS|NAMES|REGS)\t/.test(line));
  for (const line of counts) console.log(line.replace("\t", "\t" + name + "\t" + kernel + "\t"));
  const text = lines.filter((line) => !counts.includes(line)).join(" ; ");
  console.log([label, rep, name, kernel, text.slice(0, 2500)].join("\t"));
}

// What a process or an instance takes without a program. memgap.py subtracts it, and pairs.py skips
// these lines because they do not start with RESULT.
if (order.some((engine) => engine.endsWith("@mem"))) {
  const empty = join(tmp, "empty.js");
  writeFileSync(empty, "");
  for (const engine of order) await measure("EMPTY", 0, engine, "empty", empty);
}
for (let rep = 1; rep <= Number(reps); rep++) {
  for (const kernel of kernels.split(",")) {
    for (const engine of order)
      await measure("RESULT", rep, engine, kernel, join(zoo, "kernels", kernel + ".js"));
  }
}

if (profile) {
  for (const { logPath, label } of workerdProfiles) {
    for (const line of parseV8ProfLog(logPath, label)) console.log(line);
  }
  for (const file of readdirSync(tmp).filter((n) => n.endsWith(".cpuprofile"))) {
    const data = JSON.parse(readFileSync(join(tmp, file), "utf8"));
    const names = new Map(data.nodes.map((n) => [n.id, n.callFrame.functionName || "(anonymous)"]));
    const self = new Map();
    data.samples.forEach((id, i) =>
      self.set(names.get(id), (self.get(names.get(id)) ?? 0) + data.timeDeltas[i]),
    );
    const total = [...self.values()].reduce((a, b) => a + b, 0);
    const parent = new Map(data.nodes.flatMap((n) => (n.children ?? []).map((c) => [c, n.id])));
    const chains = new Map();
    data.samples.forEach((id, i) => {
      const path = [];
      for (let at = id; at !== undefined && path.length < 6; at = parent.get(at))
        path.push(
          names
            .get(at)
            .replace(/\[[0-9a-f]{12,}\]/g, "")
            .slice(0, 70),
        );
      const key = path.join(" < ");
      chains.set(key, (chains.get(key) ?? 0) + data.timeDeltas[i]);
    });
    console.log("PROFILE\t" + file + "\t" + (total / 1000).toFixed(0) + "ms");
    for (const [path, us] of [...chains].sort((a, b) => b[1] - a[1]).slice(0, 40))
      console.log("CHAIN\t" + ((100 * us) / total).toFixed(2) + "\t" + path);
    for (const [name, us] of [...self].sort((a, b) => b[1] - a[1]).slice(0, 300))
      console.log("SELF\t" + ((100 * us) / total).toFixed(2) + "\t" + name.slice(0, 170));
  }
}
