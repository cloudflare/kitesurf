import { runJob } from "./lib/run-job.mjs";
import fs from "node:fs";
for (const w of process.argv.slice(2)) {
  process.env.RECORD_RE = `${import.meta.dirname}/../ops-${w}.json`;
  const r = runJob({ job: "pages", workload: w, kind: "v8", pages: 1, virtual: true, snapshot: true });
  delete process.env.RECORD_RE;
  const c = runJob({ job: "pages", workload: w, kind: "v8", pages: 1, virtual: true, snapshot: true });
  const same = JSON.stringify(r.pages[0].checks) === JSON.stringify(c.pages[0].checks);
  const { ops, strings } = JSON.parse(fs.readFileSync(`${import.meta.dirname}/../ops-${w}.json`));
  const kinds = {}; for (const o of ops) kinds[o[0]] = (kinds[o[0]] ?? 0) + 1;
  console.log(w, "same page:", same, "errors", r.pages[0].errors.length, c.pages[0].errors.length, "ops", ops.length, "strings", strings.length, strings.reduce((a, s) => a + s.length, 0), JSON.stringify(kinds));
}
