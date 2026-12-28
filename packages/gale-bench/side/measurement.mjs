// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// What one process under QEMU left behind for the scripts that it ran: V8's code for the scripts,
// or TurboFan's code for what Gale made of them.

import fs from "node:fs";

import { attribute, workByRegion } from "./attribute.mjs";
import { readDescribedCode, readPrintedCode } from "./machine-code.mjs";
import { purposesOfGale, purposesOfV8 } from "./purposes.mjs";
import { instructionsOf, readRegions, readTraces } from "./trace.mjs";
import { purposesOfWasm } from "./wasm-purposes.mjs";
import { keepFunctions, readModule } from "./wasm.mjs";

/** The functions with this share of the work are looked at, but not more than MAX_HOT. */
const HOT_SHARE = 0.96;
const MAX_HOT = 24;
/** Work in V8's code from before its best compiler, above which the report says so. */
const MAX_UNFINISHED = 0.1;
/** Work of a function outside of the code that V8 described, above which it is left out. */
const MAX_UNDESCRIBED = 0.01;

const CHEAPEST = 0;
const MIDDLE = 1;

const numberIn = (name) => Number(/#(\d+)/.exec(name)?.[1]);

/** The base of both. Scripts are known by their `key`. */
class Measurement {
  constructor(jobs) {
    this.answers = new Map();
    for (const answer of JSON.parse(fs.readFileSync(`${jobs}.answers`, "utf8"))) {
      this.answers.set(answer.key, answer);
    }
    this.traces = readTraces(`${jobs}.blocks`);
    this.regions = readRegions(`${jobs}.log`);
  }

  /** The answer of a script, or an exception with what went wrong in it. @returns {any} */
  answer({ key }) {
    const answer = this.answers.get(key);
    if (!answer || answer.error) throw new Error(answer?.error ?? "no answer");
    return answer;
  }

  // The work of `run()` differs between calls, because the collector runs in some of them. For V8
  // the cheapest one counts, and for Gale, where collections belong to the work, the middle one.

  /** The traced call with this rank, from the cheapest. @returns {any} */
  trace(script, rank) {
    const traces = this.answer(script).traced.map((number) => this.traces[number]);
    return traces.sort((a, b) => instructionsOf(a) - instructionsOf(b))[rank];
  }

  /** @returns {any} */
  summarize(script, trace, functions, isPage) {
    return {
      answer: this.answer(script),
      instructions: instructionsOf(trace),
      regions: workByRegion(trace, this.regions),
      ...attribute(trace, functions, this.regions, isPage),
    };
  }
}

export class V8Measurement extends Measurement {
  constructor(jobs) {
    super(jobs);
    this.printed = readPrintedCode(`${jobs}.out`);
  }

  /** @returns {any} */
  analyze(script) {
    const trace = this.trace(script, CHEAPEST);
    const own = ({ name }) => name.includes(` ${script.key}:`);
    const starts = new Set(
      this.regions.all
        .filter((region) => region.kind === "turbofan" && own(region))
        .map(({ from }) => from),
    );
    // V8 can compile a function several times. The last one at an address is what ran.
    const byStart = new Map(this.printed.map((code) => [code.start, code]));
    const functions = [...byStart.values()]
      .filter(
        ({ start, lines }) =>
          starts.has(start) && lines.some(({ address }) => trace.counts.has(address)),
      )
      .map((code) => ({
        ...code,
        name: code.name || script.nameAt(code.position),
        classify: () => purposesOfV8(code.lines),
      }));
    const isPage = (region) =>
      ["sparkplug", "maglev", "turbofan"].includes(region.kind) && own(region);
    const notes = this.#unfinished(trace, isPage);
    return { ...this.summarize(script, trace, functions, isPage), notes };
  }

  /** Functions that were called too seldom for TurboFan, if they do much of the work. */
  #unfinished({ blocks }, isPage) {
    const work = new Map();
    let all = 0;
    for (const { times, addresses } of blocks) {
      const region = this.regions.at(addresses[0]);
      if (!region || !isPage(region)) continue;
      const count = times * addresses.length;
      all += count;
      if (region.kind === "turbofan") continue;
      const name = region.name.split(" ")[0] || "a function without a name";
      work.set(name, (work.get(name) ?? 0) + count);
    }
    const share = [...work.values()].reduce((a, b) => a + b, 0) / (all || 1);
    if (share < MAX_UNFINISHED) return [];
    const names = [...work].sort((a, b) => b[1] - a[1]).slice(0, 5);
    const list = names.map(([name]) => name).join(", ");
    return [`${(share * 100).toFixed(0)}% of V8's work is not in its final code: ${list}`];
  }
}

export class GaleMeasurement extends Measurement {
  /** The numbers of the functions in which most of the work is done. @returns {Set<number>} */
  hotFunctions(script, code, wanted) {
    const work = new Map();
    const isOwn = new RegExp(`^js:${script.id}_`);
    for (const { times, addresses } of this.trace(script, MIDDLE).blocks) {
      const name = this.regions.at(addresses[0])?.name ?? "";
      if (!isOwn.test(name)) continue;
      const number = numberIn(name);
      work.set(number, (work.get(number) ?? 0) + times * addresses.length);
    }
    const all = [...work.values()].reduce((a, b) => a + b, 0);
    let seen = 0;
    const hot = new Set();
    for (const [number, count] of [...work].sort((a, b) => b[1] - a[1])) {
      const { name } = code.functions.find(({ index }) => index === number) ?? {};
      if ((hot.size >= MAX_HOT || seen >= all * HOT_SHARE) && name !== wanted) continue;
      hot.add(number);
      seen += count;
    }
    return hot;
  }

  /** The module that V8 describes. Its hot functions have the same code. @returns {Buffer} */
  describedModule(script, code, wanted) {
    code.hot = this.hotFunctions(script, code, wanted);
    return keepFunctions(readModule(code.wasm), code.hot);
  }

  /** `folder` holds V8's descriptions of the hot functions. @returns {any} */
  analyze(script, code, folder) {
    const trace = this.trace(script, MIDDLE);
    const wasm = purposesOfWasm(readModule(code.wasm), (name) => code.hot.has(numberIn(name)));
    const notes = [];
    const functions = [];
    for (const file of fs.existsSync(folder) ? fs.readdirSync(folder) : []) {
      const described = readDescribedCode(`${folder}/${file}`);
      const number = numberIn(described.name);
      const meta = code.functions.find(({ index }) => index === number);
      const region = this.regions.all.findLast(({ name }) => name.startsWith(`${described.name},`));
      if (!meta || !region || !code.hot.has(number)) continue;
      // V8 compiled the function twice: where it ran, and where it was described.
      for (const line of described.lines) line.address += region.from - described.start;
      const undescribed = shareUndescribed(trace, region, described.lines);
      if (undescribed > MAX_UNDESCRIBED) {
        const percent = (undescribed * 100).toFixed(0);
        notes.push(`${described.name}: ${percent}% of what ran is not the code that V8 described`);
        continue;
      }
      functions.push({
        ...meta,
        name: meta.name || script.nameAt(meta.from),
        start: region.from,
        lines: described.lines,
        wasm: wasm.get(number),
        classify: () => purposesOfGale(described, wasm.get(number)),
      });
    }
    const isPage = ({ kind, name }) => kind === "wasm" && /^(js|enter):/.test(name);
    return { ...this.summarize(script, trace, functions, isPage), notes };
  }
}

function shareUndescribed({ counts }, { from, size }, lines) {
  const known = new Set(lines.map(({ address }) => address));
  let all = 0;
  let missing = 0;
  for (const [address, count] of counts) {
    if (address < from || address >= from + size) continue;
    all += count;
    if (!known.has(address)) missing += count;
  }
  return all ? missing / all : 0;
}
