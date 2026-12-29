// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Sample Tranco hosts, drop those Cloudflare family DNS blocks, and pick a home
// or same-site deep page for each host as rank/kind/url rows.

import { execFile } from "node:child_process";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { parseArgs, promisify } from "node:util";

const run = promisify(execFile);
const TRANCO_URL = "https://tranco-list.eu/top-1m.csv.zip";
const DOH_URL = "https://family.cloudflare-dns.com/dns-query";
const SEED = 0x5eed1e55;
const FETCH_MS = 10000;
const CONCURRENCY = 16;
const STRATA = [
  { lo: 1, hi: 1000, share: 0.3 },
  { lo: 1001, hi: 20000, share: 0.4 },
  { lo: 20001, hi: 200000, share: 0.3 },
];
const SECOND_LEVEL = new Set(
  "ac.uk co.id co.il co.in co.jp co.kr co.nz co.uk co.za com.ar com.au com.br com.cn com.hk com.mx com.sg com.tr com.tw com.ua com.vn gov.uk net.au org.au org.uk".split(
    " ",
  ),
);

function mulberry32(seed) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function shuffle(list, rand) {
  for (let i = list.length - 1; i > 0; i--) {
    const j = Math.floor(rand() * (i + 1));
    [list[i], list[j]] = [list[j], list[i]];
  }
  return list;
}

function registrable(host) {
  const labels = host.toLowerCase().split(".");
  const take = SECOND_LEVEL.has(labels.slice(-2).join(".")) ? 3 : 2;
  return labels.slice(-take).join(".");
}

async function mapPool(items, limit, fn) {
  const out = new Array(items.length);
  let idx = 0;
  const worker = async () => {
    while (idx < items.length) {
      const i = idx++;
      out[i] = await fn(items[i], i);
    }
  };
  await Promise.all(Array.from({ length: Math.min(limit, items.length) }, worker));
  return out;
}

async function loadTranco() {
  const res = await fetch(TRANCO_URL, { signal: AbortSignal.timeout(120000) });
  if (!res.ok) throw new Error(`tranco download failed: ${res.status}`);
  const dir = await mkdtemp(join(tmpdir(), "tranco-"));
  try {
    const zip = join(dir, "top-1m.csv.zip");
    await writeFile(zip, Buffer.from(await res.arrayBuffer()));
    const { stdout } = await run("unzip", ["-p", zip], { maxBuffer: 256 * 1024 * 1024 });
    const byRank = new Map();
    for (const line of stdout.split("\n")) {
      const comma = line.indexOf(",");
      const rank = Number(line.slice(0, comma));
      const host = line.slice(comma + 1).trim();
      if (comma > 0 && Number.isInteger(rank) && rank <= 200000 && host) byRank.set(rank, host);
    }
    return byRank;
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
}

async function isPublic(host) {
  const url = `${DOH_URL}?name=${encodeURIComponent(host)}&type=A`;
  try {
    const res = await fetch(url, {
      headers: { accept: "application/dns-json" },
      signal: AbortSignal.timeout(FETCH_MS),
    });
    if (!res.ok) return false;
    const data = await res.json();
    const answers = (data.Answer ?? []).filter((a) => a.type === 1);
    return answers.length > 0 && !answers.some((a) => a.data === "0.0.0.0");
  } catch {
    return false;
  }
}

async function collect(candidates, quota, seen) {
  const out = [];
  let idx = 0;
  const worker = async () => {
    while (out.length < quota && idx < candidates.length) {
      const cand = candidates[idx++];
      const key = registrable(cand.host);
      if (seen.has(key) || !(await isPublic(cand.host))) continue;
      if (out.length >= quota || seen.has(key)) continue;
      seen.add(key);
      out.push(cand);
    }
  };
  await Promise.all(Array.from({ length: Math.min(CONCURRENCY, candidates.length) }, worker));
  return out;
}

async function pickDeep(host, rank) {
  const home = `https://${host}/`;
  try {
    const res = await fetch(home, { redirect: "follow", signal: AbortSignal.timeout(FETCH_MS) });
    if (!res.ok) return { kind: "home", url: home };
    const html = await res.text();
    const base = res.url || home;
    const site = registrable(new URL(base).hostname);
    const links = new Set();
    const re = /<a\b[^>]*?\bhref\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))/gi;
    for (let m = re.exec(html); m; m = re.exec(html)) {
      let u = null;
      try {
        u = new URL(m[1] ?? m[2] ?? m[3] ?? "", base);
      } catch {
        continue;
      }
      if (!/^https?:$/.test(u.protocol) || registrable(u.hostname) !== site) continue;
      if (u.pathname.split("/").filter(Boolean).length < 2) continue;
      u.hash = "";
      links.add(u.href);
    }
    const choices = [...links];
    if (choices.length === 0) return { kind: "home", url: home };
    const rand = mulberry32(SEED ^ rank);
    return { kind: "deep", url: choices[Math.floor(rand() * choices.length)] };
  } catch {
    return { kind: "home", url: home };
  }
}

async function main() {
  const str = { type: "string" };
  const { values } = parseArgs({ options: { count: str, out: str } });
  const count = Number(values.count);
  if (!Number.isInteger(count) || count < 1 || !values.out) {
    throw new Error("usage: node pick-urls.mjs --count N --out urls.tsv");
  }
  const rand = mulberry32(SEED);
  const byRank = await loadTranco();
  const seen = new Set();
  const picked = [];
  let remaining = count;
  for (let s = 0; s < STRATA.length; s++) {
    const { lo, hi, share } = STRATA[s];
    const quota = s === STRATA.length - 1 ? remaining : Math.round(count * share);
    remaining -= quota;
    const candidates = [];
    for (const [rank, host] of byRank)
      if (rank >= lo && rank <= hi) candidates.push({ rank, host });
    shuffle(candidates, rand);
    picked.push(...(await collect(candidates, quota, seen)));
  }
  shuffle(picked, rand);
  const half = Math.ceil(picked.length / 2);
  const pages = await mapPool(picked, CONCURRENCY, async (item, i) => {
    const home = { kind: "home", url: `https://${item.host}/` };
    const page = i < half ? home : await pickDeep(item.host, item.rank);
    return { rank: item.rank, kind: page.kind, url: page.url };
  });
  await writeFile(values.out, `${pages.map((p) => `${p.rank}\t${p.kind}\t${p.url}`).join("\n")}\n`);
  console.log(`wrote ${pages.length} urls to ${values.out}`);
}

await main();
