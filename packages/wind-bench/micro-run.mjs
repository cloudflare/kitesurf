// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// node micro-run.mjs <case> profile <engine dist>
// node micro-run.mjs <case> compare <baseline dist> <candidate dist>
// Runs one microbenchmark. All content comes from this process, so nothing uses the network.
// Prints one line of JSON.

import { Response, startEngine } from "../engine-server/server.mjs";
import { connect } from "./cdp.mjs";
import { cpuMs, workerdPids } from "./cpu.mjs";
import { LOADS } from "./micro-loads.mjs";
import { OPS } from "./micro-ops.mjs";
import { css, html } from "./micro-site.mjs";
import { startProfile } from "./page-profile.mjs";

const [name, mode, ...dists] = process.argv.slice(2);
const ORIGIN = "https://micro.example";
const SAMPLE_MS = 60;
const PROFILE_MS = 8000;
const WARM_UP_MS = 4000;
const PAIRS = 30;
const MAX_REPEATS = 1e6;
const CASE_TIMEOUT_MS = 30_000;
const TYPES = {
  css: "text/css",
  html: "text/html; charset=utf-8",
  js: "text/javascript",
  json: "application/json",
  png: "image/png",
  svg: "image/svg+xml",
  woff2: "font/woff2",
};

/** A page that defines `microRun(count)`, in a script that it inserts, so that it runs in Wind. */
function opPage({ setup, op, bare }) {
  const body = bare ? "" : html.cards(60) + html.article(40);
  const code = `(() => { let sink = 0; const root = document.getElementById("root"); ${setup}
globalThis.microRun = async (count) => { for (let i = 0; i < count; i++) { ${op} } return String(sink).length; }; })();`;
  const page = `<!doctype html><title>micro</title><style>${css.base}</style><div id="root"></div>${body}
<script>const s = document.createElement("script"); s.textContent = ${JSON.stringify(code).replaceAll("</", "<\\/")}; document.head.append(s);</script>`;
  return { html: page, files: {} };
}

const page = LOADS[name] ?? (OPS[name] && opPage(OPS[name]));
if (!page) throw new Error("unknown microbenchmark: " + name);

function answer(request) {
  const { pathname } = new URL(request.url);
  if (pathname === "/") {
    return new Response(page.html, { headers: { "content-type": TYPES.html, ...page.headers } });
  }
  const file = page.files[pathname];
  if (file === undefined) return new Response(null, { status: 404 });
  const type = TYPES[pathname.split(".").pop()];
  return new Response(file, {
    headers: { "content-type": type, "access-control-allow-origin": "*" },
  });
}

async function start(dist) {
  const others = workerdPids();
  const { miniflare, url } = await startEngine({
    dist,
    port: 0,
    inspectorPort: mode === "profile" ? 0 : undefined,
    outboundService: async (request) => answer(request),
    handleStructuredLogs() {},
  });
  const client = await connect(`ws://127.0.0.1:${url.port}/devtools/page/micro`);
  await client.call("Page.enable");
  await client.call("Runtime.enable");
  const pids = workerdPids().filter((pid) => !others.includes(pid));
  return { miniflare, client, pids, wall: [], cpu: [] };
}

async function evaluate(client, expression) {
  const options = { expression, returnByValue: true, awaitPromise: true };
  const { result, exceptionDetails } = await client.call("Runtime.evaluate", options);
  if (!exceptionDetails) return result.value;
  throw new Error(exceptionDetails.exception?.description ?? exceptionDetails.text);
}

async function load({ client }) {
  client.events.length = 0;
  const { errorText } = await client.call("Page.navigate", { url: ORIGIN + "/" });
  if (errorText) throw new Error(errorText);
  const deadline = performance.now() + CASE_TIMEOUT_MS;
  while (!client.events.some(({ method }) => method === "Page.loadEventFired")) {
    if (performance.now() > deadline) throw new Error("the page did not load");
    await new Promise((done) => setTimeout(done, 1));
  }
}

/** Does the work `count` times. */
async function work(engine, count) {
  if (!LOADS[name]) return void (await evaluate(engine.client, `microRun(${count})`));
  for (let i = 0; i < count; i++) {
    await load(engine);
    await evaluate(engine.client, "document.body.offsetHeight + document.images.length");
    if (page.screenshot) await engine.client.call("Page.captureScreenshot", { format: "png" });
  }
}

async function timed(action) {
  const start = performance.now();
  await action();
  return performance.now() - start;
}

/** Warms the engine up, and finds how often the work fits into one sample. */
async function calibrate(engine) {
  const end = performance.now() + WARM_UP_MS;
  let count = 1;
  let ms = 0;
  while (performance.now() < end || ms === 0) {
    ms = await timed(() => work(engine, count));
    if (ms < SAMPLE_MS / 2 && count < MAX_REPEATS) count *= 2;
  }
  return Math.max(1, Math.round((count * SAMPLE_MS) / ms));
}

const engines = [];
try {
  for (const dist of dists) engines.push(await start(dist));
  if (!LOADS[name]) for (const engine of engines) await load(engine);
  const counts = [];
  for (const engine of engines) counts.push(await calibrate(engine));
  // Both engines do the same work.
  const count = Math.min(...counts);
  if (mode === "profile") {
    const [{ miniflare, client, pids }] = engines;
    const follow = name in LOADS;
    const stop = await startProfile(await miniflare.getInspectorURL(), connect, { follow });
    const end = performance.now() + PROFILE_MS;
    while (performance.now() < end) await work(engines[0], count);
    const profile = await stop();
    const errors = client.events.filter(({ method }) => method === "Runtime.exceptionThrown");
    const error = errors[0]?.params.exceptionDetails.exception?.description?.slice(0, 200);
    console.log(JSON.stringify({ name, count, error, processes: pids.length, profile }));
  } else {
    for (let pair = 0; pair < PAIRS; pair++) {
      for (const engine of pair % 2 ? engines.toReversed() : engines) {
        const before = cpuMs(engine.pids);
        engine.wall.push(await timed(() => work(engine, count)));
        engine.cpu.push(cpuMs(engine.pids) - before);
      }
    }
    console.log(
      JSON.stringify({ name, count, times: engines.map(({ wall, cpu }) => ({ wall, cpu })) }),
    );
  }
} finally {
  for (const { client, miniflare } of engines) {
    client.close();
    await miniflare.dispose();
  }
}
process.exit(0);
