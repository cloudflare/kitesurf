// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The whole loop for every workload, each part measured separately, as one set of tables:
// `node bench.mjs [NAME...]`. ROUNDS is how often each process is repeated (5), and the medians
// go into the tables. COUNTS are the numbers of functions to compile for real pages (100,200).

// Everything lands in dist/bench.json. Run nothing else at the same time.

import fs from "node:fs";
import zlib from "node:zlib";

import { compare } from "./lib/compare.mjs";
import { DEFAULT_BITS, top } from "./lib/engine.mjs";
import { root } from "./lib/files.mjs";
import { median, runJob, sum } from "./lib/run-job.mjs";
import { PARTS } from "./lib/split.mjs";
import { ms, mb, table } from "./lib/table.mjs";
import { available, workloads } from "./lib/workloads.mjs";

const ROUNDS = Number(process.env.ROUNDS ?? 5);
// The first page of a process also warms up V8's code for the engine. The last ones are steady.
const PAGES = 5;
const LATER = -3;
const ISOLATE_BYTES = 128e6;
const KINDS = ["v8", "wind", "gale"];
// How many of the hottest functions to compile, for real pages.
const COUNTS = (process.env.COUNTS ?? "100,200").split(",").filter(Boolean).map(Number);
const names = process.argv.slice(2);

const times = ({ times }) => sum(Object.values(times));
const rounds = (run) => Array.from({ length: ROUNDS }, (_, i) => run(i));

/** A first visit without and with recording. */
function first(workload) {
  const run = (learn) => times(runJob({ job: "first", workload, visit: "learn", learn }));
  // Alternating, so that a slow moment of the machine hits both.
  const pairs = rounds((i) => {
    if (i % 2) return [run(true), run(false)].reverse();
    return [run(false), run(true)];
  });
  return { plain: median(pairs.map((p) => p[0])), recording: median(pairs.map((p) => p[1])) };
}

/** Compiles the record of `name` and keeps the code as `as`. */
function build(name, as = name, bits = DEFAULT_BITS) {
  const runs = rounds(() => runJob({ job: "compile", from: [name], as, bits }));
  const read = (file) => fs.readFileSync(`${root}dist/saved/${file}`);
  const record = read(`${name}.record`).length;
  const { memory, wasm, link, log } = runs[0];
  return {
    ms: median(runs.map((run) => run.ms)),
    // The compiler's Wasm memory, with its input and its output next to it.
    peak: memory + wasm + link + record,
    raw: wasm + link,
    gzip: sum(["wasm", "link"].map((kind) => zlib.gzipSync(read(`${as}.${kind}`)).length)),
    record,
    log,
  };
}

/** Pages one after another in one process: the first one, and the steady ones after it. */
function summary(runs) {
  const later = runs.flatMap((run) => run.pages.slice(LATER));
  const steps = {};
  for (const step of Object.keys(later[0].times)) {
    steps[step] = {
      first: median(runs.map((run) => run.pages[0].times[step])),
      later: median(later.map((page) => page.times[step])),
    };
  }
  return {
    // Turning the saved bytes into a module happens once, on the first page.
    first: median(runs.map((run) => times(run.pages[0]) + (run.moduleMs ?? 0))),
    memory: median(later.map((page) => page.loadMemory)),
    later: median(later.map(times)),
    module: median(runs.map((run) => run.moduleMs ?? 0)),
    link: median(later.map((page) => page.linkMs ?? 0)),
    steps,
    refused: later.find((page) => page.refused)?.refused,
    stats: later[0].stats?.split("\n").slice(0, 60),
  };
}

/** What the engine does during a steady page, scaled to the time without sampling. */
function splitOf(options, total) {
  const pages = runJob({ ...options, sample: true }).pages.slice(LATER);
  const split = {};
  for (const part of Object.keys(PARTS)) {
    const amounts = pages.map((page) => Object.values(page.splits).map((s) => s.parts[part] ?? 0));
    split[part] = median(amounts.map(sum));
  }
  const scale = total / sum(Object.values(split));
  for (const part of Object.keys(split)) split[part] *= scale;
  return split;
}

/** Everything that is measured for one workload, by name. */
function contendersOf({ name, ready }, codes) {
  const list = {};
  const add = (id, options) => {
    list[id] = { job: "pages", workload: name, pages: PAGES, ...options };
    if (ready) list[`${id} usable`] = { ...list[id], until: "usable" };
  };
  for (const kind of KINDS) {
    add(kind, { kind, code: name });
    list[`${kind} hardware`] = { ...list[kind], hardware: true };
  }
  for (const code of codes) add(code, { kind: "gale", code });
  return list;
}

function measure(workload) {
  const { name, kind: group, heldOut, ready } = workload;
  const result = { heldOut, first: first(name) };
  runJob({ job: "first", workload: name, visit: "learn", learn: true, as: name });
  result.build = build(name);
  const counts = group === "site" ? COUNTS : [];
  const codeOf = (count) => `${name}.top${count}`;
  const builds = counts.map((count) => build(name, codeOf(count), DEFAULT_BITS | top(count)));

  const contenders = contendersOf(workload, counts.map(codeOf));
  const runs = Object.fromEntries(Object.keys(contenders).map((id) => [id, []]));
  // All of them take turns, so that a slow moment of the machine hits none of them alone.
  rounds((round) => {
    const order = Object.entries(contenders);
    if (round % 2) order.reverse();
    for (const [id, options] of order) runs[id].push(runJob(options));
  });

  const pagesOf = (id) => {
    const pages = summary(runs[id]);
    if (ready) pages.ready = summary(runs[`${id} usable`]);
    return pages;
  };
  for (const kind of KINDS) {
    result[kind] = pagesOf(kind);
    result[kind].hardware = summary(runs[`${kind} hardware`]);
    if (kind === "v8") continue;
    result[kind].split = splitOf(contenders[kind], result[kind].later);
    if (!ready) continue;
    result[kind].ready.split = splitOf(contenders[`${kind} usable`], result[kind].ready.later);
  }
  if (group === "site") {
    result.counts = {};
    for (const [i, count] of counts.entries()) {
      result.counts[`top ${count}`] = { ...pagesOf(codeOf(count)), build: builds[i] };
    }
    result.counts.all = { ...result.gale, build: result.build };
  }
  return result;
}

const results = {};
const problems = [];
for (const workload of workloads) {
  const { name } = workload;
  if (names.length && !names.includes(name)) continue;
  if (!available(workload)) {
    console.log(`${name}: skipped, no recording (see record.mjs)`);
    continue;
  }
  console.error(`${name}...`);
  results[name] = measure(workload);
  problems.push(...compare(name));
  if (results[name].gale.refused) problems.push(`${name}: ${results[name].gale.refused}`);
  fs.writeFileSync(`${root}dist/bench.json`, JSON.stringify(results, null, 1));
}

const list = Object.entries(results).map(([name, result]) => {
  return [result.heldOut ? `${name} (held out)` : name, result];
});
console.log(`
Milliseconds for a page load plus the steps of the workload. In brackets: with bounds checks of
Wasm by the hardware, which production does not have.
`);
const both = (one, when) => `${ms(one[when])} (${ms(one.hardware[when])})`;
console.log(
  table(
    ["workload", "V8", "Wind", "Gale", "V8 first page", "Wind first page", "Gale first page"],
    list.map(([label, { v8, wind, gale }]) => [
      label,
      ...[v8, wind, gale].map((one) => both(one, "later")),
      ...[v8, wind, gale].map((one) => both(one, "first")),
    ]),
  ),
);
console.log("\nRecording and compiling.\n");
console.log(
  table(
    [
      "workload",
      "visit",
      "with recording",
      "record MB",
      "compile",
      "peak MB",
      "fits 128 MB",
      "code MB",
      "gzip MB",
    ],
    list.map(([label, { first: visit, build: made }]) => [
      label,
      ms(visit.plain),
      ms(visit.recording),
      mb(made.record),
      ms(made.ms),
      mb(made.peak),
      made.peak < ISOLATE_BYTES ? "yes" : "no",
      mb(made.raw),
      mb(made.gzip),
    ]),
  ),
);
const counted = list.filter(([, result]) => result.counts);
if (counted.length) {
  console.log(`
Real pages by the number of functions compiled, hottest first. "Usable" is when the page can be
used, for pages that say when that is.
`);
  const timesOf = ({ first: start, later, memory, ready }) => [
    ready ? ms(ready.first) : "",
    ready ? ms(ready.later) : "",
    ms(start),
    ms(later),
    mb(memory),
  ];
  const rows = counted.flatMap(([label, { v8, wind, counts }]) => [
    [`${label}: V8`, ...timesOf(v8), "", "", "", ""],
    [`${label}: Wind`, ...timesOf(wind), "", "", "", ""],
    ...Object.entries(counts).map(([count, result]) => {
      const { ms: time, peak, raw, gzip } = result.build;
      return [`${label}: ${count}`, ...timesOf(result), ms(time), mb(peak), mb(raw), mb(gzip)];
    }),
  ]);
  console.log(
    table(
      [
        "page",
        "usable, first page",
        "usable, later",
        "all, first page",
        "all, later",
        "Wasm MB after load",
        "compile",
        "peak MB",
        "code MB",
        "gzip MB",
      ],
      rows,
    ),
  );
}
console.log("\nWhere the time of a later page goes.\n");
const shown = Object.keys(PARTS).filter((part) => part !== "js");
console.log(
  table(
    ["workload", ...shown],
    list.flatMap(([label, result]) =>
      ["wind", "gale"].map((kind) => [
        `${label}: ${kind}`,
        ...shown.map((part) => ms(result[kind].split[part])),
      ]),
    ),
  ),
);
const usable = list.filter(([, result]) => result.gale.ready);
if (usable.length) {
  console.log("\nThe same until the page can be used.\n");
  console.log(
    table(
      ["workload", ...shown],
      usable.flatMap(([label, result]) =>
        ["wind", "gale"].map((kind) => [
          `${label}: ${kind}`,
          ...shown.map((part) => ms(result[kind].ready.split[part])),
        ]),
      ),
    ),
  );
}
console.log(`\n${shown.map((part) => `${part}: ${PARTS[part]}`).join("\n")}`);
for (const problem of problems) console.error(problem);
process.exit(problems.length ? 1 : 0);
