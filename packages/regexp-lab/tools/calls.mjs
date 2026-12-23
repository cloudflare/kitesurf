// Nanoseconds per call of short regular expression calls. node calls.mjs ENGINE|v8 [CASE...]; STEPS=1 splits each call by samples.
import fs from "node:fs"; import inspector from "node:inspector"; import vm from "node:vm";
import { Wind } from "./replay.mjs";
const [engine, ...only] = process.argv.slice(2);
// Every text is its own string, as from a split or a lookup, and there are many of them.
const PRE = `var T = [], F = [], N = [], D = []; (function () { var w = "angula module direct inject filter $scope factor servic ".split(" "); for (var i = 0; i < 64; i++) { T.push((w[i & 7] + "abcdef").slice(0, 6)); N.push(["color", "marginTop", "WebkitBoxFlex", "background-color"][i & 3] + ""); D.push("--x" + i); F.push("function " + ["String", "Boolean", "Object", "Number"][i & 3] + "() { [native code] }"); } })(); var SINK, KEEP, RT = /^\\W+/, RE = /\\W+$/, RF = /^\\s*function (\\w+)/, RG = /[A-Z]/g, RD = /^--/, FN = [String, Boolean, Object, Number], UP = function (m) { return m; };`;
const cases = {
  "loop only": "SINK = s", "s.charCodeAt(0)": "SINK = s.charCodeAt(0)", "s.replace('q', '')": "SINK = s.replace('q', '')",
  "/^\\W+/ (create only)": "SINK = /^\\W+/",
  "kept.test(s) miss, first character": "SINK = RT.test(s)", "kept.test(s) miss, whole text": "SINK = RE.test(s)",
  "kept.exec(s) miss": "SINK = RT.exec(s)",
  "s.replace(kept, '') miss": "SINK = s.replace(RT, '')",
  "s.replace(/^\\W+/, '') miss": "SINK = s.replace(/^\\W+/, '')", "s.replace(/\\W+$/, '') miss": "SINK = s.replace(/\\W+$/, '')",
  "/^\\W+/.test(s) miss": "SINK = /^\\W+/.test(s)",
  "f.match(kept) hit": ["SINK = s.match(RF)", "F"], "f.match(/^\\s*function (\\w+)/) hit": ["SINK = s.match(/^\\s*function (\\w+)/)", "F"], "kept.test(f) hit": ["SINK = RF.test(s)", "F"],
  "fn.toString()": ["SINK = s.toString()", "FN"], "fn.toString().match(/^\\s*function (\\w+)/) hit": ["SINK = s.toString().match(/^\\s*function (\\w+)/)", "FN"],
  "n.replace(/[A-Z]/g, '-$&') half hit": ["SINK = s.replace(/[A-Z]/g, '-$&')", "N"], "n.replace(/[A-Z]/g, fn) half hit": ["SINK = s.replace(/[A-Z]/g, UP)", "N"], "s.replace(/[A-Z]/g, '') miss": "SINK = s.replace(/[A-Z]/g, '')",
};
const script = (body) => { const [code, list] = [body].flat(); return `(function (T, n) { var m = T.length - 1, rt = RT, re = RE, rf = RF, up = UP, sink; for (var i = 0; i < n; i++) { var s = T[i & m]; ${code.replace("SINK", "sink").replace("RT", "rt").replace("RE.", "re.").replace("RF", "rf").replace("UP", "up")}; } SINK = sink; return ""; })` + `(${list ?? "T"}, `; };
const STEPS = [
  ["free and collect", /collect_garbage|2gc|free_owned|sweep|visit_strong|reclaim|drop_glue.*Realm/],
  ["search", /7regress|exec_view|exec_units/],
  ["create the RegExp", /new_regexp|alloc_regexp|regexp_shape|parse_regexp_flags/],
  ["find the compiled pattern", /compile_object|find_or_compile|hash_of|same_units|compile_variants|by_handle/],
  ["remember RegExp.$1", /record_match|legacy/],
  ["build the result", /build_match_array|make_array_owned|match_shape|slice_value|match_strings|6expand|call_replacer|replacer_args|6Output|TextBuilder|build_from_raw/],
  ["look at the text", /4view|resolve_flat|6stored|exec_heap_fuel|exec_all_fuel|flatten/],
  ["checks and lastIndex", /is_plain|last_index|protocol|regexp_data|replaces_as|regexp_id|exec_raw|exec_all|store_last/],
  ["builtin: arguments, roots, dispatch", /builtins/],
  ["call from the script", /./],
];
const inV8 = engine === "v8";
const wind = inV8 ? null : new Wind(new WebAssembly.Module(fs.readFileSync(engine)));
const run = inV8 ? (s) => (0, eval)(s) : (s) => wind.eval(s);
run(PRE);
const med = (a) => [...a].sort((x, y) => x - y)[a.length >> 1];
let session; if (process.env.STEPS) { session = new inspector.Session(); session.connect(); }
const post = (m, p) => { let a; session.post(m, p, (e, r) => { if (e) throw new Error(e.message); a = r; }); return a; };
if (session) { post("Profiler.enable"); post("Profiler.setSamplingInterval", { interval: 50 }); }
let base = 0;
for (const [name, body] of Object.entries(cases)) {
  if (only.length && name !== "loop only" && !only.some((o) => name.includes(o))) continue;
  const n = 100000, src = `${script(body)}${n})`, compiled = inV8 ? new vm.Script(src) : null, once = () => { const t = performance.now(); inV8 ? compiled.runInThisContext() : wind.eval(src); return ((performance.now() - t) * 1e6) / n; };
  for (let i = 0; i < 8; i++) once();
  const ns = med(Array.from({ length: 11 }, once)); if (name === "loop only") base = ns;
  let line = `${(ns - (name === "loop only" ? 0 : base)).toFixed(0).padStart(5)} ns  ${name}`;
  if (session && name !== "loop only") {
    post("Profiler.start"); for (let i = 0; i < 12; i++) once(); const { profile } = post("Profiler.stop");
    const nodes = new Map(profile.nodes.map((x) => [x.id, x])), parents = new Map(); for (const x of profile.nodes) for (const c of x.children ?? []) parents.set(c, x.id);
    const parts = {}, fns = {}; let all = 0;
    profile.samples.forEach((id, k) => {
      const ms = profile.timeDeltas[k + 1] ?? 0; let step = null; const self = nodes.get(id).callFrame.functionName; if (/idle|program|garbage collector/.test(self)) return;
      for (let at = id; at && !step; at = parents.get(at)) { const f = nodes.get(at).callFrame.functionName; if (/run_u32|run_words/.test(f)) break; step = STEPS.slice(0, 9).find(([, p]) => p.test(f))?.[0]; }
      step ??= "call from the script"; parts[step] = (parts[step] ?? 0) + ms; all += ms; const key = `${step} | ${self}`; fns[key] = (fns[key] ?? 0) + ms;
    });
    const per = (v) => (v / all) * ns; parts["call from the script"] = ((per(parts["call from the script"] ?? 0) - base) / ns) * all;
    line += "\n" + STEPS.filter(([s]) => parts[s]).map(([s]) => `        ${per(parts[s]).toFixed(0).padStart(4)}  ${s}`).join("\n");
    if (process.env.FNS) line += "\n" + Object.entries(fns).sort((a, b) => b[1] - a[1]).slice(0, +process.env.FNS).map(([k, v]) => `              ${per(v).toFixed(0).padStart(4)} ${k.replace(/Cs\w{12,14}_/g, "").slice(0, 130)}`).join("\n");
  }
  console.log(line);
}
