// Launches workerd bench for one Wind Wasm workload, captures /proc/<pid>/status VmHWM,
// converts workerd bench JSON samples into zoo RESULT text, and parses V8 --prof logs.
import { spawn } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { basename, join } from "node:path";
import { formatOctaneScore, geomMean, OCTANE_ITERS } from "./workload-config.mjs";

const here = import.meta.dirname;

export function classifyKernel(scriptPath, kernel) {
  if (basename(scriptPath).startsWith("js_")) return "jetstream";
  const text = readFileSync(scriptPath, "utf8");
  if (!text.trim()) return "raw";
  if (text.includes("BenchmarkSuite.RunSuites(")) return "octane";
  if (text.includes("for (var name of ") && text.includes("cases[")) return "builtins";
  if (kernel === "async") return "async";
  if (kernel === "micro" || kernel === "n_pagedata" || /var f = cases\.\w+/.test(text)) return "n_single";
  return "raw";
}

function readVmHwmKiB(pid) {
  try {
    const status = readFileSync(`/proc/${pid}/status`, "utf8");
    const m = /VmHWM:\s*(\d+)\s*kB/.exec(status);
    return m ? Number(m[1]) : 0;
  } catch {
    return 0;
  }
}

function formatMemTail(meta, hwmKiB) {
  const parts = ["mem=" + meta.memMiB.toFixed(1) + "MiB"];
  if (meta.gc !== undefined) parts.push("gc=" + meta.gc);
  if (meta.lifetimePeakLiveBytes !== undefined) parts.push("lifetimePeakLiveBytes=" + meta.lifetimePeakLiveBytes);
  if (meta.slabPageBytes !== undefined) parts.push("slabPageBytes=" + meta.slabPageBytes);
  if (hwmKiB > 0) parts.push("hwm=" + (hwmKiB / 1024).toFixed(1) + "MiB");
  return parts.join(" ");
}

function formatBenchResults(benchJson, meta, stdoutLines, hwmKiB) {
  const group = benchJson.groups?.[0];
  if (!group) return ["ERROR no benchmark group in workerd bench JSON"];
  const failed = group.cases.find((c) => c.status !== "ok");
  if (failed) return ["ERROR " + failed.name + ": " + (failed.error ?? failed.status)];
  const byName = Object.fromEntries(group.cases.map((c) => [c.name, c]));
  const out = [];
  const tail = formatMemTail(meta, hwmKiB);

  if (meta.kind === "jetstream") {
    const loadMs = byName.load.wallNs.samples[0] / 1e6;
    const iterNames = meta.isWsl
      ? ["buildStdlib", "run"]
      : Array.from({ length: meta.iterCount }, (_, i) => "iter_" + i);
    const iterMs = iterNames.map((n) => byName[n].wallNs.samples[0] / 1e6);
    const total = loadMs + iterMs.reduce((a, b) => a + b, 0);
    out.push(meta.name.replace(/[^A-Za-z0-9]/g, "_") + ": " + total.toFixed(1));
    out.push("load=" + loadMs.toFixed(0) + "ms " + tail);
    return out;
  }

  if (meta.kind === "octane") {
    const { suite } = meta;
    if (suite.name === "Splay") {
      const setupSamples = byName.Splay_setup.wallNs.samples;
      const runSamples = byName.Splay.wallNs.samples;
      const usec = runSamples.reduce((a, b) => a + b, 0) / 1000 / runSamples.length;
      out.push("Splay: " + formatOctaneScore(100 * (suite.ref[0] / usec)));
      const allMs = [...setupSamples, ...runSamples].map((ns) => ns / 1e6);
      const rms = Math.round(Math.sqrt(allMs.reduce((a, t) => a + t * t, 0) / allMs.length) * 10000);
      out.push("SplayLatency: " + formatOctaneScore(100 * (suite.ref[1] / rms)));
    } else if (suite.name === "Mandreel") {
      const runSamples = byName.Mandreel.wallNs.samples;
      const usec = runSamples.reduce((a, b) => a + b, 0) / 1000 / runSamples.length;
      out.push("Mandreel: " + formatOctaneScore(100 * (suite.ref[0] / usec)));
      if (meta.mandreelRms > 0) out.push("MandreelLatency: " + formatOctaneScore(100 * (suite.ref[1] / meta.mandreelRms)) + " (not comparable with rivals)");
    } else {
      const usecs = suite.bms.map((bm) => {
        const samples = byName[bm.name].wallNs.samples;
        const iters = OCTANE_ITERS[bm.name] ?? bm.minIter ?? 32;
        return samples.reduce((a, b) => a + b, 0) / 1000 / (samples.length * iters);
      });
      out.push(suite.name + ": " + formatOctaneScore(100 * (suite.ref[0] / geomMean(usecs))));
    }
    out.push(tail);
    return out;
  }

  if (meta.kind === "builtins" || meta.kind === "async") {
    for (const op of meta.ops) {
      if (meta.opErrors?.[op]) {
        out.push(op + ": failed " + meta.opErrors[op]);
        continue;
      }
      const bestNs = Math.min(...byName[op].wallNs.samples);
      out.push(op + ": " + (bestNs / meta.opN[op]).toFixed(0));
    }
    out.push(tail);
    return out;
  }

  if (meta.kind === "n_single") {
    const bestMs = Math.min(...byName[meta.op].wallNs.samples) / 1e6;
    out.push(meta.op + ": " + bestMs.toFixed(2));
    out.push(tail);
    return out;
  }

  if (meta.kind === "micro") {
    for (const name of meta.cases) {
      const bestMs = Math.min(...byName[name].wallNs.samples) / 1e6;
      out.push(name + ": " + bestMs.toFixed(3) + " ms");
    }
    out.push(tail);
    return out;
  }

  for (const line of stdoutLines) out.push(line);
  out.push(tail);
  return out;
}

export async function runWorkerdBench({ workerdBin, pkgDir, scriptPath, kernel, warm, mem, v8Flags, profileLog, tmpDir }) {
  const runDir = join(tmpDir, "wd-" + Math.random().toString(36).slice(2, 10));
  mkdirSync(runDir, { recursive: true });
  try {
    const kind = classifyKernel(scriptPath, kernel);
    copyFileSync(join(here, "wbench.js"), join(runDir, "wbench.js"));
    copyFileSync(join(here, "workload-config.mjs"), join(runDir, "workload-config.mjs"));
    copyFileSync(join(pkgDir, "wind_zoo.js"), join(runDir, "wind_zoo.js"));
    copyFileSync(join(pkgDir, "wind_zoo_bg.wasm"), join(runDir, "wind_zoo_bg.wasm"));
    if (warm) {
      const glue = readFileSync(join(pkgDir, "wind_zoo.js"), "utf8");
      const release = "\nexport function __zoo_release__() { wasm = wasmInstance = wasmModule = undefined; cachedDataViewMemory0 = cachedInt32ArrayMemory0 = cachedUint8ArrayMemory0 = null; }\n";
      writeFileSync(join(runDir, "wind_zoo_warm.js"), glue + release);
    } else {
      writeFileSync(join(runDir, "wind_zoo_warm.js"), "export function __zoo_release__() {}\n");
    }
    copyFileSync(scriptPath, join(runDir, "payload"));
    writeFileSync(join(runDir, "meta.json"), JSON.stringify({ kind, kernel, warm, mem }));

    const allFlags = [...v8Flags];
    if (profileLog) {
      allFlags.push("--prof", "--prof-sampling-interval=250", "--logfile=" + profileLog, "--no-logfile-per-isolate");
    }
    const payloadType = kind === "jetstream" ? "data" : "text";
    const flagsList = allFlags.map((f) => JSON.stringify(f)).join(", ");
    const capnp = [
      'using Workerd = import "/workerd/workerd.capnp";',
      "const config :Workerd.Config = (",
      '  services = [ (name = "main", worker = .worker) ],',
      ...(allFlags.length ? [`  v8Flags = [${flagsList}],`] : []),
      ");",
      "const worker :Workerd.Worker = (",
      "  modules = [",
      '    (name = "wbench.js", esModule = embed "wbench.js"),',
      '    (name = "workload-config.mjs", esModule = embed "workload-config.mjs"),',
      '    (name = "wind_zoo.js", esModule = embed "wind_zoo.js"),',
      '    (name = "wind_zoo_warm.js", esModule = embed "wind_zoo_warm.js"),',
      '    (name = "wind_zoo_bg.wasm", wasm = embed "wind_zoo_bg.wasm"),',
      '    (name = "meta.json", text = embed "meta.json"),',
      `    (name = "payload", ${payloadType} = embed "payload"),`,
      "  ],",
      '  compatibilityDate = "2026-12-17",',
      "  limits = (memoryMb = 0),",
      ");",
      "",
    ].join("\n");
    const capnpPath = join(runDir, "bench.capnp");
    const outJson = join(runDir, "bench.json");
    writeFileSync(capnpPath, capnp);

    const { stdout, stderr, code, hwmKiB, timedOut } = await new Promise((resolve) => {
      const child = spawn(workerdBin, ["bench", "--no-startup", "--format", "json", "--output", outJson, capnpPath], {
        stdio: ["ignore", "pipe", "pipe"],
      });
      let out = "";
      let err = "";
      let peakKiB = 0;
      let killed = false;
      const sampleHwm = () => {
        const v = readVmHwmKiB(child.pid);
        if (v > peakKiB) peakKiB = v;
      };
      const poll = setInterval(sampleHwm, 25);
      const timer = setTimeout(() => {
        killed = true;
        child.kill("SIGTERM");
        setTimeout(() => child.kill("SIGKILL"), 5000).unref();
      }, 300000);
      child.stdout.on("data", (chunk) => {
        const text = chunk.toString("utf8");
        out += text;
        if (text.includes("__ZOO_META__")) sampleHwm();
      });
      child.stderr.on("data", (chunk) => {
        err += chunk.toString("utf8");
      });
      child.on("close", (exitCode) => {
        clearInterval(poll);
        clearTimeout(timer);
        resolve({ stdout: out, stderr: err, code: exitCode ?? 1, hwmKiB: peakKiB, timedOut: killed });
      });
      child.on("error", (e) => {
        clearInterval(poll);
        clearTimeout(timer);
        resolve({ stdout: out, stderr: err + "\n" + String(e), code: 1, hwmKiB: peakKiB, timedOut: false });
      });
    });

    if (timedOut) return { lines: ["ERROR workerd bench timed out after 300s"], counts: [], ok: false };

    const rawLines = stdout.split("\n").map((l) => l.trimEnd()).filter(Boolean);
    const counts = [];
    const plainLines = [];
    let zooMeta = null;
    for (const line of rawLines) {
      if (line.startsWith("__ZOO_META__")) zooMeta = JSON.parse(line.slice(12));
      else if (/^(OPS|PAIRS|TRIPLES|EXITS|NAMES|REGS)\t/.test(line)) counts.push(line);
      else plainLines.push(line);
    }

    if (!existsSync(outJson)) {
      const errLines = stderr.split("\n").filter((l) => l && !l.includes("per-isolate bootstrap compile cache"));
      return { lines: ["ERROR workerd exit " + code + " " + errLines.join(" ; ").slice(0, 1200)], counts, ok: false };
    }
    const benchJson = JSON.parse(readFileSync(outJson, "utf8"));
    if (!zooMeta) {
      const failed = benchJson.groups?.[0]?.cases?.find((c) => c.status !== "ok");
      const detail = failed ? `${failed.name}: ${failed.error ?? failed.status}` : stderr.slice(0, 800);
      return { lines: ["ERROR " + detail.replaceAll("\n", " ")], counts, ok: false };
    }
    const lines = formatBenchResults(benchJson, zooMeta, plainLines, hwmKiB);
    return { lines, counts, ok: code === 0 && !lines[0]?.startsWith("ERROR") };
  } finally {
    rmSync(runDir, { recursive: true, force: true });
  }
}

function parseCsvLine(line) {
  const fields = [];
  let cur = "";
  let inQuotes = false;
  for (let i = 0; i < line.length; i++) {
    const ch = line[i];
    if (inQuotes) {
      if (ch === '"' && line[i + 1] === '"') {
        cur += '"';
        i++;
      } else if (ch === '"') inQuotes = false;
      else cur += ch;
    } else if (ch === '"') inQuotes = true;
    else if (ch === ",") {
      fields.push(cur);
      cur = "";
    } else cur += ch;
  }
  fields.push(cur);
  return fields;
}

export function parseV8ProfLog(logPath, label) {
  if (!existsSync(logPath)) return [];
  const entries = [];
  const libs = [];
  const ticks = [];
  let lastTs = 0;
  let startTs = 0;

  for (const line of readFileSync(logPath, "latin1").split("\n")) {
    if (line.startsWith("shared-library,")) {
      const p = parseCsvLine(line);
      libs.push({ start: Number(p[2]), end: Number(p[3]), name: basename(p[1]) });
    } else if (line.startsWith("code-creation,")) {
      const p = parseCsvLine(line);
      const start = Number(p[4]);
      const size = Number(p[5]);
      const name = p[6] || "(anonymous)";
      const ts = Number(p[3]);
      if (name.includes("__zoo_profile_start__") && (startTs === 0 || ts < startTs)) startTs = ts;
      if (size > 0) entries.push({ start, end: start + size, name, ts });
    } else if (line.startsWith("code-move,")) {
      const p = parseCsvLine(line);
      const from = Number(p[1]);
      const to = Number(p[2]);
      for (let i = entries.length - 1; i >= 0; i--) {
        if (entries[i].start === from) {
          const sz = entries[i].end - entries[i].start;
          entries.push({ start: to, end: to + sz, name: entries[i].name, ts: lastTs });
          break;
        }
      }
    } else if (line.startsWith("tick,")) {
      const p = line.split(",");
      const pc = Number(p[1]);
      const ts = Number(p[2]);
      const dt = Math.min(lastTs ? ts - lastTs : 250, 1000);
      lastTs = ts;
      const stack = [];
      for (let i = 6; i < p.length; i++) {
        const v = Number(p[i]);
        if (v > 0) stack.push(v);
      }
      ticks.push({ pc, ts, dt, stack });
    }
  }

  // Keep the latest code entry for each address range by searching newest-first
  // on the address-sorted table, falling back to shared library address ranges.
  entries.sort((a, b) => a.start - b.start || a.ts - b.ts);
  const resolveAddr = (addr) => {
    let lo = 0;
    let hi = entries.length - 1;
    let best = -1;
    while (lo <= hi) {
      const mid = (lo + hi) >> 1;
      if (entries[mid].start <= addr) {
        best = mid;
        lo = mid + 1;
      } else hi = mid - 1;
    }
    for (let i = best; i >= 0 && addr - entries[i].start < 16 * 1024 * 1024; i--) {
      if (addr >= entries[i].start && addr < entries[i].end) return entries[i].name;
    }
    for (const lib of libs) {
      if (addr >= lib.start && addr < lib.end) return lib.name;
    }
    return "(unknown)";
  };

  // Exclude workerd bench overhead calibration and @warm warmup ticks by keeping ticks with
  // wind_zoo.js on the stack when any such ticks exist, and drop everything before the timed start marker.
  const resolved = ticks.map((t) => {
    const frames = [resolveAddr(t.pc), ...t.stack.map(resolveAddr)];
    return { ts: t.ts, dt: t.dt, frames };
  });
  const afterStart = startTs > 0 ? resolved.filter((t) => t.ts >= startTs) : resolved;
  const measured = afterStart.filter((t) => t.frames.some((f) => f.includes("wind_zoo.js")) && !t.frames.some((f) => f.includes("wind_zoo_warm.js")));
  const chosen = measured.length > 0 ? measured : afterStart;

  const self = new Map();
  const chains = new Map();
  let total = 0;
  for (const { dt, frames } of chosen) {
    total += dt;
    const top = frames[0] || "(anonymous)";
    self.set(top, (self.get(top) ?? 0) + dt);
    const key = frames.slice(0, 6).map((n) => n.replace(/\[[0-9a-f]{12,}\]/g, "").slice(0, 70)).join(" < ");
    chains.set(key, (chains.get(key) ?? 0) + dt);
  }
  if (total === 0) return [];

  const out = ["PROFILE\t" + label + "\t" + (total / 1000).toFixed(0) + "ms"];
  for (const [path, us] of [...chains].sort((a, b) => b[1] - a[1]).slice(0, 40)) {
    out.push("CHAIN\t" + ((100 * us) / total).toFixed(2) + "\t" + path);
  }
  for (const [name, us] of [...self].sort((a, b) => b[1] - a[1]).slice(0, 300)) {
    out.push("SELF\t" + ((100 * us) / total).toFixed(2) + "\t" + name.slice(0, 170));
  }
  return out;
}
