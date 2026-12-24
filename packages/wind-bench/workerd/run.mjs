// node run.mjs <pkg-dir> <script> [warm]: one script in a fresh Wasm instance. "warm" runs it in another one
// before, since a production session finds code that V8 optimized for earlier sessions.
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

const [pkg, script, mode] = process.argv.slice(2);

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
    worker.on("exit", (code) =>
      code ? fail(new Error("first run: exit code " + code)) : setTimeout(done, 200),
    );
  });
  return module;
}

const wind = await import(pathToFileURL(resolve(pkg, "wind_zoo.js")).href);
let module;
try {
  module = await load(resolve(pkg, "wind_zoo_bg.wasm"));
} catch (failure) {
  console.log("ERROR " + failure.message);
  process.exit(1);
}
const { memory } = wind.initSync({ module });
let error;
try {
  error = wind.run(readFileSync(script, "utf8"));
} catch (trap) {
  error = "MEMORY " + (memory.buffer.byteLength >> 20) + " MiB " + trap.stack;
}
if (error) {
  if (mode === "throwaway") throw new Error(error);
  console.log("ERROR " + error);
  process.exitCode = 1;
}
console.log("mem=" + (memory.buffer.byteLength / 1048576).toFixed(1) + "MiB");
