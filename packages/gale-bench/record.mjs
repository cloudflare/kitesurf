// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Saves a page for the benchmark: `node record.mjs NAME URL [HOST...]` downloads the page, what it
// names, and what its scripts then ask for from the same site or from the given hosts.
// This program only downloads. The scripts run in other processes, without a network.

import crypto from "node:crypto";
import fs from "node:fs";

import { root } from "./lib/files.mjs";
import { runJob } from "./lib/run-job.mjs";

const MAX_ROUNDS = 8;
const TIMEOUT_MS = 20_000;
const HEADERS = {
  "user-agent":
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 " +
    "(KHTML, like Gecko) Chrome/146.0.0.0 Safari/537.36",
  accept: "*/*",
  "accept-language": "en-US,en",
};
// Counting visitors is not part of any workload.
const TRACKERS = /google-analytics|googletagmanager|doubleclick|facebook|hotjar|segment\.|sentry/;

const [name, address, ...hosts] = process.argv.slice(2);
const start = new URL(address);
const folder = `${root}rec/${name}/`;
const site = start.hostname.split(".").slice(-2).join(".");
fs.mkdirSync(`${folder}f`, { recursive: true });
const index = {};

const keyOf = (url) => (url.origin === start.origin ? url.pathname + url.search : url.href);
const wanted = (url) =>
  /^https?:$/.test(url.protocol) &&
  !TRACKERS.test(url.href) &&
  (url.hostname.endsWith(site) || hosts.some((host) => url.hostname.endsWith(host)));

async function save(link) {
  const url = new URL(link, start);
  url.hash = "";
  const key = keyOf(url);
  if (index[key] || !wanted(url)) return "";
  try {
    const answer = await fetch(url, { headers: HEADERS, signal: AbortSignal.timeout(TIMEOUT_MS) });
    const body = Buffer.from(await answer.arrayBuffer());
    const file = crypto.createHash("sha256").update(body).digest("hex").slice(0, 20);
    fs.writeFileSync(`${folder}f/${file}`, body);
    const type = answer.headers.get("content-type") ?? "";
    index[key] = { status: answer.status, type, bytes: body.length, file };
    return body.toString("utf8");
  } catch (error) {
    console.log("failed", url.href, error.message);
    index[key] = { status: 599, type: "", bytes: 0, file: "" };
    return "";
  }
}

const html = await save(start.href);
for (const [, link] of html.matchAll(/<script\b[^>]*?\bsrc=["']?([^"'\s>]+)/g)) {
  await save(link.replaceAll("&amp;", "&"));
}
for (const [tag] of html.matchAll(/<link\b[^>]*>/g)) {
  const link = /\bhref=["']?([^"'\s>]+)/.exec(tag)?.[1];
  if (link && /stylesheet/.test(tag)) await save(link.replaceAll("&amp;", "&"));
}
for (let round = 1; round <= MAX_ROUNDS; round++) {
  fs.writeFileSync(
    `${folder}index.json`,
    JSON.stringify({ url: start.href, files: index }, null, 1),
  );
  const { missing, errors, times, checks } = runJob({ job: "missing", workload: name });
  const before = Object.keys(index).length;
  for (const link of missing) await save(link);
  const added = Object.keys(index).length - before;
  console.log(`round ${round}: ${added} more files, ${errors.length} page errors`, times, checks);
  for (const error of errors.slice(0, 5)) console.log("  ", error.slice(0, 300));
  if (added === 0) break;
}
const files = Object.values(index);
const total = (list) => list.reduce((sum, file) => sum + file.bytes, 0);
const scripts = files.filter(({ type }) => /javascript/.test(type));
console.log(
  `${name}: ${files.length} files, ${total(files)} bytes, scripts ${total(scripts)} bytes`,
);
