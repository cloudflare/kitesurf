// node split.mjs WORKLOAD ENGINE: samples the replay and splits its time.
import fs from "node:fs";
import inspector from "node:inspector";
import { plan, setup, Wind } from "./replay.mjs";
const [name, engine, top] = process.argv.slice(2);
let only = null;
if (process.env.ONLY) { only = new Set(plan(name).patterns.flatMap((p, i) => (process.env.ONLY.split("  ").includes(p.source) ? [i] : []))); }
const work = plan(name, false, only), scripts = setup(work), module = new WebAssembly.Module(fs.readFileSync(engine));
const session = new inspector.Session(); session.connect();
const post = (m, p) => { let a; session.post(m, p, (e, r) => { if (e) throw new Error(e.message); a = r; }); return a; };
post("Profiler.enable"); post("Profiler.setSamplingInterval", { interval: 100 });
const COMPILE = /compile_variants|CompiledRegExp7compile|compile_regexp|decode_pattern|7regress(5parse|9optimizer|4emit|5hints|14startpredicate|2ir)|from_unicode|scan_pattern|validate_regexp|compile_object|find_or_compile/;
const MATCH = /^re:|native|has_match|7regress|exec_view|exec_units|OwnRegex/, SEARCH = /find_later|find_bytes|Starts4find|budgeted_match/;
let native = () => {};
if (process.env.NATIVE) { const { build, link } = await import("./link.mjs"); const { bytes, made } = build(new Wind(module), work.patterns.filter((p) => p.ops)), code = new WebAssembly.Module(bytes); native = (w) => link(w, code, made); }
const parts = {}, functions = {}; let wall = 0;
const PAGES = Number(process.env.PAGES ?? 12), SKIP = 3;
for (let i = 0; i < PAGES; i++) {
  const w = new Wind(module); native(w); for (const s of scripts) w.eval(s);
  if (i < SKIP) { w.eval("NULLRUN(LISTS[0])"); w.eval("RUN(LISTS[0])"); continue; }
  post("Profiler.start"); const t = performance.now(); w.eval("RUN(LISTS[0])"); wall += performance.now() - t;
  const { profile } = post("Profiler.stop");
  const nodes = new Map(profile.nodes.map((n) => [n.id, n])), parents = new Map();
  for (const n of profile.nodes) for (const c of n.children ?? []) parents.set(c, n.id);
  profile.samples.forEach((id, k) => {
    const ms = (profile.timeDeltas[k + 1] ?? 0) / 1000, self = nodes.get(id).callFrame.functionName;
    let part = null, compile = false, match = false, builtin = false, any = false;
    for (let at = id; at; at = parents.get(at)) { const f = nodes.get(at).callFrame.functionName; if (SEARCH.test(f)) match = true; else if (COMPILE.test(f) && !match) compile = true; else if (MATCH.test(f)) match = true; else if (/run_words|run_u32/.test(f)) { any = true; break; } else if (/builtins|regexp|string/i.test(f)) builtin = true; }
    if (/garbage|\(program\)|\(idle\)/.test(self)) part = "v8";
    else if (compile) part = /compile_object|find_or_compile/.test(self) ? "lookup" : "compile"; else if (match) part = "match"; else if (builtin) part = "around"; else part = "interpreter";
    parts[part] = (parts[part] ?? 0) + ms; const key = part + " " + self; functions[key] = (functions[key] ?? 0) + ms;
  });
}
const n = PAGES - SKIP; for (const k in parts) parts[k] = +(parts[k] / n).toFixed(1);
console.log(name, engine.replace(/.*\//, ""), "wall", (wall / n).toFixed(1), JSON.stringify(parts));
if (top) for (const [k, v] of Object.entries(functions).sort((a, b) => b[1] - a[1]).slice(0, +top)) console.log("  ", (v / n).toFixed(2), k.slice(0, 200));
