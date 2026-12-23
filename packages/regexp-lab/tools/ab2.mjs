// Whole pages on two engines in turns, and the part of regular expressions in each from samples.
import { runJob } from "./lib/run-job.mjs";
const med = (a) => [...a].sort((x, y) => x - y)[a.length >> 1], sum = (o) => Object.values(o).reduce((a, b) => a + b, 0);
const [a, b, ...names] = process.argv.slice(2), engines = { before: a, after: b }, ROUNDS = +(process.env.ROUNDS ?? 3);
for (const w of names) {
  const times = { before: [], after: [] }, part = {}, checks = {};
  const v8 = JSON.stringify(runJob({ job: "pages", workload: w, kind: "v8", pages: 1, virtual: true, snapshot: true, engine: a }).pages[0].checks);
  for (const [k, engine] of Object.entries(engines)) checks[k] = JSON.stringify(runJob({ job: "pages", workload: w, kind: "wind", pages: 1, virtual: true, snapshot: true, engine }).pages[0].checks) === v8;
  for (let i = 0; i < ROUNDS; i++) for (const [k, engine] of i % 2 ? Object.entries(engines).reverse() : Object.entries(engines)) times[k].push(...runJob({ job: "pages", workload: w, kind: "wind", pages: 6, engine }).pages.slice(-4).map((p) => sum(p.times)));
  for (const [k, engine] of Object.entries(engines)) { const pages = runJob({ job: "pages", workload: w, kind: "wind", pages: 6, engine, sample: true }).pages.slice(-4); part[k] = Object.fromEntries(["regexp", "builtins", "gc"].map((name) => [name, med(pages.map((p) => sum(Object.values(p.splits).map((v) => v.parts[name] ?? 0))))])); }
  console.log(`${w}: page ${med(times.before).toFixed(0)} -> ${med(times.after).toFixed(0)} (fastest ${Math.min(...times.before).toFixed(0)} -> ${Math.min(...times.after).toFixed(0)}), ${["regexp", "builtins", "gc"].map((n) => `${n} ${part.before[n].toFixed(1)} -> ${part.after[n].toFixed(1)}`).join(", ")}, same document as V8: ${checks.before}, ${checks.after}`);
}
