// jscrun.js: qjsrun.js for the shell of JavaScriptCore, with the same steps and the same measured parts.
// bench.mjs puts the path of the unpacked bundle where DATA stands.
(function () {
  const { $: realm, print: say, quit, readFile, setTimeout: later } = globalThis;
  // Workloads look for some of these to recognize a shell, and would take another way than in QuickJS.
  // JavaScriptCore does not list its shell functions among the keys of the global object.
  for (const key of ["$", "$262", "atob", "btoa", "debug", "drainMicrotasks", "gc", "load", "loadString", "quit"]) delete globalThis[key];
  for (const key of ["read", "readFile", "readline", "runString", "structuredClone", "version"]) delete globalThis[key];
  const { name, mem, scripts, texts, bytes } = JSON.parse(readFile("DATA"));
  const open = mem ? readFile : (text) => text;
  // A workload replaces the clock with __now, which would then call itself,
  // so the function has to be taken before the first script runs.
  const now = globalThis.performance.now.bind(globalThis.performance);
  const result = {};
  globalThis.__print = (line) => void Object.assign(result, JSON.parse(line));
  globalThis.__now = now;
  globalThis.__readText = (path) => open(texts[path]);
  globalThis.__readBytes = (path) => open(bytes[path]);
  const start = now();
  let next = 0;
  let loaded = 0;
  function finish() {
    if (result.error || !result.times) throw new Error(result.error ?? "no result");
    const total = loaded + result.times.reduce((a, b) => a + b, 0);
    say(name.replace(/[^A-Za-z0-9]/g, "_") + ": " + total.toFixed(1));
    say("load=" + loaded.toFixed(0) + "ms");
  }
  function step() {
    try {
      if (next < scripts.length) {
        if (next === scripts.length - 1) loaded = now() - start;
        realm.evalScript(open(scripts[next++].text));
        return later(step, 0);
      }
      realm.evalScript("__tick()");
      if (result.timers > 0) return later(step, 0);
      finish();
    } catch (error) {
      say("ERROR " + String(error) + " " + String(error.stack).slice(0, 700));
      quit();
    }
  }
  step();
})();
