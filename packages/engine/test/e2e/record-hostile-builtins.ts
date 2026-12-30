// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Records the hostile page and the own-property probe in local Chrome into the e2e fixtures.
// Usage: node packages/engine/test/e2e/record-hostile-builtins.ts

import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import puppeteer from "puppeteer-core";

import { driveHostilePage, readOwnProperties } from "./hostile-builtins-driver.ts";

const CHROME =
  process.env.CHROME_PATH ?? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const ASSETS = resolve(import.meta.dirname, "../fixtures-worker/assets");
const FIXTURES = resolve(import.meta.dirname, "fixtures");

const TYPES: Record<string, string> = {
  html: "text/html; charset=utf-8",
  js: "text/javascript; charset=utf-8",
  css: "text/css; charset=utf-8",
  json: "application/json",
  png: "image/png",
  svg: "image/svg+xml",
};

const server = createServer((req, res) => {
  const path = new URL(req.url ?? "/", "http://127.0.0.1").pathname;
  if (!path.startsWith("/__fixtures/")) {
    res.writeHead(404).end("not found");
    return;
  }
  const name = path.slice("/__fixtures/".length);
  const type = TYPES[name.slice(name.lastIndexOf(".") + 1)];
  if (type === undefined || name.includes("..")) {
    res.writeHead(404).end("not found");
    return;
  }
  try {
    const body = readFileSync(join(ASSETS, name));
    res.writeHead(200, { "content-type": type }).end(body);
  } catch {
    res.writeHead(404).end("not found");
  }
});

await new Promise<void>((resolveListen) => {
  server.listen(0, "127.0.0.1", resolveListen);
});
const address = server.address();
if (address === null || typeof address === "string") throw new Error("no server address");
const origin = `http://127.0.0.1:${address.port}`;
const userDataDir = mkdtempSync(join(tmpdir(), "ks-hostile-chrome-"));

const browser = await puppeteer.launch({
  executablePath: CHROME,
  headless: true,
  userDataDir,
  args: ["--no-first-run", "--disable-gpu"],
});
try {
  const page = await browser.newPage();
  const recording = await driveHostilePage(page, `${origin}/__fixtures/hostile-builtins.html`);
  const own = await readOwnProperties(page, `${origin}/__fixtures/own-properties.html`);
  const version = await browser.version();
  const samples: Record<string, string[]> = {};
  for (const [name, list] of Object.entries(recording.samples)) {
    samples[name] = list.map((stack) => stack.split(origin).join("http://127.0.0.1:PORT"));
  }
  writeFileSync(
    join(FIXTURES, "hostile-builtins-chrome.json"),
    `${JSON.stringify({ chrome: version, counts: recording.counts, samples }, null, 2)}\n`,
  );
  writeFileSync(
    join(FIXTURES, "hostile-own-properties-chrome.json"),
    `${JSON.stringify({ chrome: version, ...own }, null, 2)}\n`,
  );
  console.log(
    `recorded ${Object.keys(recording.counts).length} call names from ${version}; ` +
      `window=${own.window.length} document=${own.document.length} navigator=${own.navigator.length}`,
  );
} finally {
  await browser.close();
  server.close();
  rmSync(userDataDir, { recursive: true, force: true });
}
