// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Six representative TypeScript workloads for Phase 0 AOT feasibility benchmarking and
//! hostile/lying-type parity verification.

/// One self-contained TypeScript benchmark workload.
pub struct Workload {
    pub name: &'static str,
    pub category: &'static str,
    pub ts: &'static str,
}

/// Returns all six Phase 0 TypeScript workloads.
pub fn all() -> &'static [Workload] {
    WORKLOADS
}

/// Looks up a workload by name.
pub fn by_name(name: &str) -> Option<&'static Workload> {
    WORKLOADS.iter().find(|w| w.name == name)
}

const WORKLOADS: &[Workload] = &[
    Workload {
        name: "numeric_nbody",
        category: "numeric/f64+typedarray",
        ts: r#"
function stepBodies(
  x: Float64Array,
  y: Float64Array,
  vx: Float64Array,
  vy: Float64Array,
  mass: Float64Array,
  dt: number
): number {
  const n: number = x.length;
  for (let i: number = 0; i < n; i++) {
    let xi: number = x[i];
    let yi: number = y[i];
    let vxi: number = vx[i];
    let vyi: number = vy[i];
    for (let j: number = i + 1; j < n; j++) {
      const dx: number = xi - x[j];
      const dy: number = yi - y[j];
      const d2: number = dx * dx + dy * dy + 0.01;
      const dist: number = Math.sqrt(d2);
      const mag: number = dt / (d2 * dist);
      const mj: number = mass[j] * mag;
      const mi: number = mass[i] * mag;
      vxi = vxi - dx * mj;
      vyi = vyi - dy * mj;
      vx[j] = vx[j] + dx * mi;
      vy[j] = vy[j] + dy * mi;
    }
    vx[i] = vxi;
    vy[i] = vyi;
  }
  let energy: number = 0.0;
  for (let i: number = 0; i < n; i++) {
    x[i] = x[i] + dt * vx[i];
    y[i] = y[i] + dt * vy[i];
    energy = energy + 0.5 * mass[i] * (vx[i] * vx[i] + vy[i] * vy[i]);
  }
  return energy;
}

function runNbody(n: number, steps: number): number {
  const x = new Float64Array(n);
  const y = new Float64Array(n);
  const vx = new Float64Array(n);
  const vy = new Float64Array(n);
  const mass = new Float64Array(n);
  for (let i: number = 0; i < n; i++) {
    x[i] = (i + 1) * 0.7;
    y[i] = (i + 1) * -0.4;
    vx[i] = (i % 3) * 0.1;
    vy[i] = ((i + 1) % 3) * -0.1;
    mass[i] = 1.0 + (i % 5) * 0.25;
  }
  let total: number = 0.0;
  for (let s: number = 0; s < steps; s++) {
    total = total + stepBodies(x, y, vx, vy, mass, 0.01);
  }
  return Math.round(total * 10000);
}

runNbody(24, 180);
"#,
    },
    Workload {
        name: "int_sieve",
        category: "numeric/i32+typedarray",
        ts: r#"
function sieveCount(limit: number): number {
  const flags = new Int32Array(limit);
  let count: number = 0;
  for (let i: number = 2; i < limit; i++) {
    if (flags[i] === 0) {
      count = count + 1;
      let j: number = i + i;
      while (j < limit) {
        flags[j] = 1;
        j = j + i;
      }
    }
  }
  return count;
}

function runSieve(rounds: number, limit: number): number {
  let acc: number = 0;
  for (let r: number = 0; r < rounds; r++) {
    acc = (acc + sieveCount(limit)) | 0;
  }
  return acc;
}

runSieve(20, 8000);
"#,
    },
    Workload {
        name: "tokenizer",
        category: "parser/string-scan",
        ts: r#"
function isIdent(c: number): boolean {
  return (c >= 97 && c <= 122) || (c >= 65 && c <= 90) || c === 95;
}

function isDigit(c: number): boolean {
  return c >= 48 && c <= 57;
}

function scanTokens(src: string): number {
  const len: number = src.length;
  let i: number = 0;
  let hash: number = 216613626;
  let count: number = 0;
  while (i < len) {
    const c: number = src.charCodeAt(i);
    if (c === 32 || c === 9 || c === 10 || c === 13) {
      i = i + 1;
    } else if (isIdent(c)) {
      let h: number = c;
      i = i + 1;
      while (i < len && (isIdent(src.charCodeAt(i)) || isDigit(src.charCodeAt(i)))) {
        h = (Math.imul(h, 31) + src.charCodeAt(i)) | 0;
        i = i + 1;
      }
      hash = (hash ^ h) | 0;
      count = count + 1;
    } else if (isDigit(c)) {
      let num: number = 0;
      while (i < len && isDigit(src.charCodeAt(i))) {
        num = (Math.imul(num, 10) + (src.charCodeAt(i) - 48)) | 0;
        i = i + 1;
      }
      hash = (hash + num) | 0;
      count = count + 1;
    } else if (c === 34) {
      i = i + 1;
      let slen: number = 0;
      while (i < len && src.charCodeAt(i) !== 34) {
        slen = slen + 1;
        i = i + 1;
      }
      i = i + 1;
      hash = (hash + Math.imul(slen, 17)) | 0;
      count = count + 1;
    } else {
      hash = (Math.imul(hash, 33) + c) | 0;
      count = count + 1;
      i = i + 1;
    }
  }
  return (hash ^ count) | 0;
}

function runTokenizer(repeats: number): number {
  let chunk: string = '{"id":1042,"name":"kitesurf_aot","active":true,"score":9876,"tags":["wasm","ts","gale"]} ';
  let big: string = "";
  for (let k: number = 0; k < 40; k++) {
    big = big + chunk;
  }
  let acc: number = 0;
  for (let r: number = 0; r < repeats; r++) {
    acc = (acc ^ scanTokens(big)) | 0;
  }
  return acc;
}

runTokenizer(40);
"#,
    },
    Workload {
        name: "vdom_diff",
        category: "vdom/closed-shapes",
        ts: r#"
interface VNode {
  tag: number;
  key: number;
  text: number;
  flags: number;
}

function makeNode(tag: number, key: number, text: number, flags: number): VNode {
  return { tag: tag, key: key, text: text, flags: flags };
}

function diffPair(a: VNode, b: VNode): number {
  let patches: number = 0;
  if (a.tag !== b.tag) {
    patches = patches + 1;
  }
  if (a.key !== b.key) {
    patches = patches + 2;
  }
  if (a.text !== b.text) {
    patches = patches + 4;
  }
  if (a.flags !== b.flags) {
    patches = patches + 8;
  }
  return patches;
}

function diffLists(prev: VNode[], next: VNode[]): number {
  const n: number = prev.length;
  let score: number = 0;
  for (let i: number = 0; i < n; i++) {
    score = (score + diffPair(prev[i], next[i])) | 0;
  }
  return score;
}

function runVdom(size: number, rounds: number): number {
  const prev: VNode[] = [];
  const next: VNode[] = [];
  for (let i: number = 0; i < size; i++) {
    prev.push(makeNode(i & 7, i, (i * 13) | 0, i & 3));
    next.push(makeNode(i & 7, i, ((i * 13) + (i & 1)) | 0, (i + 1) & 3));
  }
  let total: number = 0;
  for (let r: number = 0; r < rounds; r++) {
    total = (total + diffLists(prev, next)) | 0;
  }
  return total;
}

runVdom(400, 120);
"#,
    },
    Workload {
        name: "stats_transform",
        category: "data-transform/multi-fn",
        ts: r#"
interface Item {
  id: number;
  score: number;
  weight: number;
  active: boolean;
}

function weightedValue(item: Item): number {
  if (!item.active) {
    return 0.0;
  }
  return item.score * item.weight;
}

function aggregateItems(items: Item[], threshold: number): number {
  const n: number = items.length;
  let sum: number = 0.0;
  let weightSum: number = 0.0;
  for (let i: number = 0; i < n; i++) {
    const it: Item = items[i];
    const wv: number = weightedValue(it);
    if (wv >= threshold) {
      sum = sum + wv;
      weightSum = weightSum + it.weight;
    }
  }
  return weightSum > 0.0 ? sum / weightSum : 0.0;
}

function runStats(size: number, rounds: number): number {
  const items: Item[] = [];
  for (let i: number = 0; i < size; i++) {
    items.push({
      id: i,
      score: (i % 97) * 1.25 + 0.5,
      weight: 1.0 + (i % 7) * 0.2,
      active: (i & 3) !== 0
    });
  }
  let acc: number = 0.0;
  for (let r: number = 0; r < rounds; r++) {
    acc = acc + aggregateItems(items, 15.0);
  }
  return Math.round(acc * 1000);
}

runStats(500, 80);
"#,
    },
    Workload {
        name: "hostile_casts",
        category: "mixed-tier1+tier2-deopt",
        ts: r#"
interface Pair {
  a: number;
  b: number;
}

function sumTyped(buf: Int32Array): number {
  const n: number = buf.length;
  let acc: number = 0;
  for (let i: number = 0; i < n; i++) {
    acc = (acc + buf[i]) | 0;
  }
  return acc;
}

export function unsafeCastAdd(x: unknown): number {
  return (x as number) + 1;
}

export function parseAndSum(raw: string): number {
  const obj = JSON.parse(raw) as Pair;
  return obj.a + obj.b;
}

export function uncheckedIndex(arr: number[], idx: number): number {
  return arr[idx];
}

function runHostile(): string {
  const buf = new Int32Array(2000);
  for (let i: number = 0; i < 2000; i++) {
    buf[i] = (i * 3) & 255;
  }
  let t1: number = 0;
  for (let r: number = 0; r < 60; r++) {
    t1 = (t1 + sumTyped(buf)) | 0;
  }
  const cInt = unsafeCastAdd(41);
  const cFloat = unsafeCastAdd(3.5);
  const cLie = unsafeCastAdd("hello");
  const jOk = parseAndSum('{"a":10,"b":20}');
  const jLie = parseAndSum('{"a":"oops","b":2}');
  const jMiss = parseAndSum('{"c":1}');
  const dense: number[] = [10, 20, 30];
  const iOk = uncheckedIndex(dense, 1);
  const iOob = uncheckedIndex(dense, 999);
  const sparse: number[] = [1, , 3];
  const iHole = uncheckedIndex(sparse, 1);
  return [t1, cInt, cFloat, cLie, jOk, jLie, jMiss, iOk, iOob, iHole].join("|");
}

runHostile();
"#,
    },
];
