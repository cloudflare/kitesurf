// qjsrun.js: runs one JetStream workload in an unmodified QuickJS, with the same steps as jsrun.mjs.
// bench.mjs puts the path of the unpacked bundle where DATA stands.
(function () {
  const { std, os } = globalThis;
  delete globalThis.std;
  delete globalThis.os;
  const { name, mem, scripts, texts, bytes } = JSON.parse(std.loadFile("DATA"));
  const open = mem ? std.loadFile : (text) => text;
  // A workload replaces the clock with __now, which would then call itself.
  const now = globalThis.performance.now.bind(globalThis.performance);
  const say = globalThis.print;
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
    const status = mem ? std.open("/proc/self/status", "r").readAsString() : "";
    const peak = /VmHWM:\s*(\d+)/.exec(status);
    say("load=" + loaded.toFixed(0) + "ms" + (peak ? " rss=" + (peak[1] / 1024).toFixed(1) + "MiB" : ""));
  }
  function step() {
    try {
      if (next < scripts.length) {
        if (next === scripts.length - 1) loaded = now() - start;
        std.evalScript(open(scripts[next++].text));
        return os.setTimeout(step, 0);
      }
      std.evalScript("__tick()");
      if (result.timers > 0) return os.setTimeout(step, 0);
      finish();
    } catch (error) {
      say("ERROR " + String(error) + " " + String(error.stack).slice(0, 700));
      std.exit(1);
    }
  }
  step();
})();
