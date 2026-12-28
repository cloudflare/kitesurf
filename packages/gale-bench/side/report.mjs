// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The results of `compare` as text for people and as numbers for programs.

import path from "node:path";

import { readableName } from "./names.mjs";
import { ORIGINS } from "./origins.mjs";

/** A function is shown when it does this share of the work of `run()` on one of the sides. */
const SHOWN_SHARE = 0.02;
const MAX_SHOWN = 8;
const MAX_HELPERS = 6;
const LABEL_WIDTH = 48;
const COLUMN_WIDTH = 12;

const EFFECTS = {
  loads: "load",
  stores: "store",
  branches: "branch",
  calls: "call",
  "uses of the stack": "stack",
};

const number = (value) => (value >= 1000 ? String(Math.round(value)) : value.toFixed(1));
const column = (value) => String(value).padStart(COLUMN_WIDTH);
const row = (label, values) => label.padEnd(LABEL_WIDTH) + values.map(column).join("");
const oneLine = (text) => text.replace(/\s+/g, " ");
const byLargest = (table) => Object.entries(table).sort((a, b) => Math.abs(b[1]) - Math.abs(a[1]));

/** The sides of one function: V8 first, then each build. A side can be missing. */
function sidesOf(result, gale) {
  const pairs = result.builds.map((build) =>
    build.pairs?.find((pair) => pair.gale.from === gale.from),
  );
  return {
    pairs,
    sides: [pairs.find(Boolean).v8, ...pairs.map((pair) => pair?.gale)],
    names: ["V8", ...result.builds.map(({ build }) => build.replace(/\.wasm$/, ""))],
  };
}

function rowsBySize(sides, field, label = (key) => key) {
  const keys = new Set(sides.flatMap((side) => Object.keys(side?.[field] ?? {})));
  const values = (key) => sides.map((side) => side?.[field][key] ?? 0);
  return [...keys]
    .sort((a, b) => Math.max(...values(b)) - Math.max(...values(a)))
    .map((key) => row(`  ${label(key)}`.slice(0, LABEL_WIDTH), values(key).map(number)));
}

function describeOrigins({ gale, v8, origins, causes }, name) {
  const total = gale.total - v8.total;
  const lines = [`why ${name} needs ${number(total)} more:`];
  for (const [origin, count] of Object.entries(origins)) {
    if (Math.abs(count) < 0.05) continue;
    const share = `${((count / total) * 100).toFixed(0)}%`;
    lines.push(`${row(`  ${origin}  ${ORIGINS[origin]}`, [number(count)])} ${share.padStart(5)}`);
    for (const [cause, part] of byLargest(causes[origin])) {
      if (Math.abs(part) >= 0.05) lines.push(row(`       ${cause}`, [number(part)]));
    }
  }
  return lines;
}

function describeCode(side, name, source) {
  const calls = Math.max(1, side.calls);
  const lines = [`\n${name}: ${side.name}, times for each call`];
  side.lines.forEach((line, i) => {
    if (!line.count) return;
    const { purpose, again } = side.purposes[i];
    const inWasm = side.wasm !== undefined;
    const place = inWasm
      ? `@${line.position}`
      : `«${oneLine(source.slice(line.position, line.position + 22))}»`;
    lines.push(
      [
        (line.count / calls).toFixed(2).padStart(9),
        line.offset.toString(16).padStart(5),
        line.text.slice(0, 46).padEnd(46),
        `${purpose}${again ? ", again" : ""}`.padEnd(46),
        line.position === undefined ? "" : place,
        line.reason ? `leaves: ${line.reason}` : (line.note ?? "").slice(0, 50),
      ].join(" "),
    );
  });
  return lines;
}

function describeFunction(result, gale, withCode) {
  const { pairs, sides, names } = sidesOf(result, gale);
  const calls = sides.map((side, i) => `${names[i]} ${side ? side.calls : "-"}`).join(", ");
  const inside = sides[0] ? "" : "; in V8 it is part of its caller";
  const value = (get) => sides.map((side) => (side ? number(get(side)) : "-"));
  const lines = [
    `\n--- ${gale.name}, calls: ${calls}${inside}`,
    row(
      "for each call",
      names.map((name) => name.slice(0, COLUMN_WIDTH - 1)),
    ),
    row(
      "instructions",
      value((side) => side.own),
    ),
    row(
      "  in what it calls",
      value((side) => side.outside),
    ),
    ...Object.entries(EFFECTS).map(([label, effect]) =>
      row(
        label,
        value((side) => side.effects[effect]),
      ),
    ),
    "by purpose:",
    ...rowsBySize(sides, "by"),
  ];
  const helpers = rowsBySize(sides, "helpers", readableName).slice(0, MAX_HELPERS);
  if (helpers.length) lines.push("in what it calls:", ...helpers);
  pairs.forEach((pair, i) => {
    if (pair?.origins) lines.push(...describeOrigins(pair, names[i + 1]));
  });
  if (withCode) {
    sides.forEach((side, i) => {
      if (side) lines.push(...describeCode(side, names[i], result.source));
    });
  }
  return lines;
}

function describeRun({ v8 }, build) {
  const { instructions, answer, notes } = build;
  const times = (instructions / v8.instructions).toFixed(2);
  const collections = answer.collections ? `, ${answer.collections} collections` : "";
  return [
    `run(): V8 ${number(v8.instructions)} instructions, ${build.build} ${number(instructions)}, ` +
      `${times} times; ${answer.stats[0]}${collections}`,
    ...wrongGuesses(answer)
      .slice(0, 5)
      .map((line) => `  a guess was wrong: ${line}`),
    ...notes.map((note) => `  left out: ${note}`),
  ];
}

const wrongGuesses = ({ stats }) =>
  stats.filter((line) => /^failed \d/.test(line)).map((line) => line.replace("failed ", ""));

// `wanted` is the only function to show, `code` adds the machine code, and `all` shows every
// function that was looked at.

/** @returns {string} */
export function describe(result, { wanted, code = false, all = false } = {}) {
  const { file, errors, v8, builds } = result;
  const version = v8 ? `, V8 ${v8.answer.version}` : "";
  const lines = [`\n=== ${path.basename(file)}${version}`, ...errors.map((e) => `!!! ${e}`)];
  const good = builds.filter(({ error }) => !error);
  if (!v8 || !good.length) return lines.join("\n");
  lines.push(...v8.notes.map((note) => `!!! ${note}`));
  for (const build of good) lines.push(...describeRun(result, build));
  const [main] = good;
  const isLarge = (side, { instructions }) =>
    side && side.total * side.calls > instructions * SHOWN_SHARE;
  const isShown = (pair) => {
    if (wanted) return pair.gale.name === wanted;
    return all || isLarge(pair.gale, main) || isLarge(pair.v8, v8);
  };
  const shown = main.pairs.filter(isShown).slice(0, wanted || all ? undefined : MAX_SHOWN);
  for (const { gale } of shown) lines.push(...describeFunction(result, gale, code));
  if (wanted && !shown.length) lines.push(`no compiled function of Gale has the name ${wanted}`);
  const missing = main.onlyV8.filter((side) => isLarge(side, v8));
  if (missing.length && !wanted) {
    const each = missing.map(
      ({ name, calls, total }) => `${name} (${calls} calls, ${number(total)} each)`,
    );
    lines.push(
      `\nV8 does much in these, and Gale has no code for them or does little there: ${each.join(", ")}`,
    );
  }
  return lines.join("\n");
}

const PER_CALL = ["calls", "own", "outside", "effects", "by", "again", "checks", "helpers"];
const numbersOf = (side) => side && Object.fromEntries(PER_CALL.map((key) => [key, side[key]]));

/** The same without the code. The README explains the fields. @returns {any} */
export function numbers({ file, errors, v8, builds }) {
  return {
    file,
    errors,
    v8: v8 && {
      version: v8.answer.version,
      instructions: v8.instructions,
      regions: v8.regions.slice(0, 120),
      notes: v8.notes,
    },
    builds: builds.map((build) =>
      build.error
        ? { build: build.build, error: build.error }
        : {
            build: build.build,
            instructions: build.instructions,
            times: v8 && build.instructions / v8.instructions,
            compilesRun: build.compileRun,
            stats: build.answer.stats[0],
            wrongGuesses: wrongGuesses(build.answer),
            collections: build.answer.collections,
            regions: build.regions.slice(0, 120).map(([name, work]) => [readableName(name), work]),
            notes: build.notes,
            others: build.others.slice(0, 10),
            functions: build.pairs.map(({ gale, v8: match, origins, causes }) => ({
              name: gale.name,
              from: gale.from,
              gale: numbersOf(gale),
              v8: numbersOf(match),
              origins,
              causes,
            })),
            onlyV8: build.onlyV8.map(({ name, calls, total }) => ({ name, calls, total })),
          },
    ),
  };
}
