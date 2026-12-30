// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Replay one shard of recorded pages in one browser. A page that fails is part of the result.

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { parseArgs } from "node:util";
import { startEngine } from "../../packages/engine-server/server.mjs";
import { captureAll } from "./capture.mjs";
import { startChrome } from "./lib/chrome.mjs";

const CHROME_PORT = 9222;

const { values, positionals: files } = parseArgs({
  allowPositionals: true,
  options: {
    browser: { type: "string" },
    out: { type: "string" },
    runs: { type: "string", default: "1" },
    chrome: { type: "string" },
    "chrome-library": { type: "string" },
    fonts: { type: "string" },
    dist: { type: "string" },
  },
});
const out = path.resolve(values.out);
const runs = Number(values.runs);

async function readChromeVersion() {
  try {
    const response = await fetch(`http://127.0.0.1:${CHROME_PORT}/json/version`, {
      signal: AbortSignal.timeout(2000),
    });
    if (!response.ok) return "";
    const data = await response.json();
    const browser = typeof data.Browser === "string" ? data.Browser : "";
    const match = /Chrome\/([\d.]+)/.exec(browser);
    return match ? match[1] : browser;
  } catch {
    return "";
  }
}

async function captureInChrome() {
  const workDir = fs.mkdtempSync(path.join(os.tmpdir(), "chrome-"));
  const chrome = await startChrome({
    binary: path.resolve(values.chrome),
    libDir: path.dirname(path.resolve(values["chrome-library"])),
    fontDir: path.resolve(values.fonts),
    workDir,
    port: CHROME_PORT,
  });
  try {
    const version = await readChromeVersion();
    if (version) {
      fs.mkdirSync(out, { recursive: true });
      fs.writeFileSync(path.join(out, "chrome-version.txt"), `${version}\n`);
    }
    return await captureAll({ endpoint: chrome.endpoint, files, out, runs });
  } finally {
    await chrome.stop();
  }
}

// A page gets its own engine, so one that breaks it cannot change the next page's result.
async function captureInKitesurf() {
  const results = [];
  for (const file of files) {
    const { miniflare, url } = await startEngine({
      dist: path.resolve(values.dist),
      port: 0,
      vars: { KITESURF_ENV: "local", KITESURF_FONT_PROFILE: "macos" },
    });
    const endpoint = `ws://127.0.0.1:${url.port}/devtools/browser`;
    try {
      results.push(...(await captureAll({ endpoint, files: [file], out, runs })));
    } finally {
      await miniflare.dispose();
    }
  }
  return results;
}

const capture = values.browser === "chrome" ? captureInChrome : captureInKitesurf;
const started = Date.now();
const results = await capture();
for (const { id, run, ok, error, ms, misses } of results)
  console.log(`${id} run ${run}: ${ok ? "ok" : error} ${ms} ms, ${misses.length} misses`);
const failed = results.filter((result) => !result.ok).length;
console.log(`${results.length} captures, ${failed} failed, ${Date.now() - started} ms`);
process.exit(0);
