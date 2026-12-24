// jsrun.mjs <pkg | v8> <bundle> [warm]: one JetStream workload in a fresh process, or after a first run in
// another instance. Prints the milliseconds of its iterations, three at most, and the time to load its scripts.
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { setImmediate } from "node:timers/promises";
import { pathToFileURL } from "node:url";
import vm from "node:vm";
import { gunzipSync } from "node:zlib";

const [engine, bundle, mode] = process.argv.slice(2);
const { name, scripts, resources } = JSON.parse(gunzipSync(readFileSync(bundle)));
const read = (path) => Buffer.from(resources[path], "base64");
let result = {};
const host = {
  print: (line) => void (result = { ...result, ...JSON.parse(line) }),
  read_text: (path) => read(path).toString(),
  read_bytes: read,
};

function v8() {
  const context = vm.createContext(vm.constants.DONT_CONTEXTIFY);
  context.__print = host.print;
  context.__now = () => performance.now();
  context.__readText = host.read_text;
  context.__readBytes = (path) => read(path).toString("latin1");
  return { eval: (source, filename) => void vm.runInContext(source, context, { filename }), memory: () => 0 };
}

// The glue keeps its instance in a variable, and Node never unloads an imported module. Only the end of a
// thread frees the first instance, and nothing that the thread printed or changed reaches the second.
async function load(path) {
  if (mode === "throwaway") {
    console.log = () => {};
    return (await import("node:worker_threads")).workerData;
  }
  if (mode !== "warm") return readFileSync(path);
  const module = new WebAssembly.Module(readFileSync(path));
  const { Worker } = await import("node:worker_threads");
  const argv = [...process.argv.slice(2, 4), "throwaway"];
  const worker = new Worker(new URL(import.meta.url), { argv, execArgv: [], workerData: module });
  await new Promise((done, fail) => {
    worker.on("error", fail);
    worker.on("exit", (code) => (code ? fail(new Error("first run: exit code " + code)) : setTimeout(done, 200)));
  });
  return module;
}

async function wind(directory) {
  globalThis.benchHost = host;
  const glue = await import(pathToFileURL(resolve(directory, "wind_zoo.js")).href);
  const { memory } = glue.initSync({ module: await load(resolve(directory, "wind_zoo_bg.wasm")) });
  const session = new glue.Session();
  // Builds from before these two functions report neither. The scripts that read these logs look for
  // "name: number" and for the first "mem=", so an extra value must be neither of them.
  const more = () => {
    const stats = JSON.parse(glue.ks_swap_alloc_stats?.() ?? "{}");
    const bytes = ["lifetimePeakLiveBytes", "slabPageBytes"].filter((key) => key in stats);
    const collections = session.collections ? " gc=" + session.collections() : "";
    return collections + bytes.map((key) => " " + key + "=" + stats[key]).join("");
  };
  return { eval: (source, url) => session.eval(source, url), memory: () => memory.buffer.byteLength / 1048576, more };
}

try {
  const target = engine === "v8" ? v8() : await wind(engine);
  const run = async (text, url) => {
    const error = target.eval(text, url);
    if (error) throw new Error(url + ": " + error);
    await setImmediate();
  };
  const start = performance.now();
  for (const { url, text } of scripts.slice(0, -1)) await run(text, url);
  const loaded = performance.now() - start;
  const { url, text } = scripts.at(-1);
  await run(text, url);
  do await run("__tick()", "timers.js");
  while (result.timers > 0);
  if (result.error || !result.times) throw new Error(result.error ?? "no result");
  const total = loaded + result.times.reduce((a, b) => a + b, 0);
  console.log(name.replace(/[^A-Za-z0-9]/g, "_") + ": " + total.toFixed(1));
  console.log("load=" + loaded.toFixed(0) + "ms mem=" + target.memory().toFixed(1) + "MiB" + (target.more?.() ?? ""));
} catch (error) {
  if (mode === "throwaway") throw error;
  console.log("ERROR " + String(error.stack ?? error).slice(0, 900));
  process.exitCode = 1;
}
