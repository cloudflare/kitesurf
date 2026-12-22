// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// node web-compare.mjs <baseline dist> <candidate dist> <origin>
// Records a public page once and loads it from that recording in both engines in turns. Prints
// one line of JSON with the CPU time and the wall time of each load.

import { startEngine } from "../engine-server/server.mjs";
import { connect } from "./cdp.mjs";
import { workerdPids } from "./cpu.mjs";
import { Recording } from "./recording.mjs";
import { closePage, loadPage, pageFacts } from "./web-load.mjs";

const [baseline, candidate, origin] = process.argv.slice(2);
const MIN_PAIRS = 2;
const MAX_PAIRS = 5;
const WARM_UPS = 2;
const BUDGET_MS = 30_000;
const started = performance.now();

const recording = new Recording();
async function start(dist) {
  const others = workerdPids();
  const { miniflare, url } = await startEngine({
    dist,
    port: 0,
    outboundService: (request) => recording.answer(request),
    handleStructuredLogs() {},
  });
  const client = await connect(`ws://127.0.0.1:${url.port}/devtools/page/web`);
  await client.call("Page.enable");
  await client.call("Runtime.enable");
  const pids = workerdPids().filter((pid) => !others.includes(pid));
  return { miniflare, client, pids, cpu: [], wall: [], settled: [] };
}

// V8 optimizes the engine during its first loads, so both engines must have the same number of
// loads behind them. A third one makes the recording.
const recorder = await start(baseline);
const engines = [];
try {
  await loadPage(recorder.client, origin, recording, recorder.pids);
  recorder.client.close();
  await recorder.miniflare.dispose();
  recording.replaying = true;
  engines.push(await start(baseline), await start(candidate));
  for (let load = 0; load < WARM_UPS; load++) {
    for (const engine of engines) {
      await loadPage(engine.client, origin, recording, engine.pids);
      engine.page = await pageFacts(engine.client);
      await closePage(engine.client, recording, engine.pids);
    }
  }
  for (let pair = 0; pair < MAX_PAIRS; pair++) {
    if (pair >= MIN_PAIRS && performance.now() - started > BUDGET_MS) break;
    for (const engine of pair % 2 ? engines.toReversed() : engines) {
      const { ms, cpu, settled } = await loadPage(engine.client, origin, recording, engine.pids);
      engine.cpu.push(cpu);
      engine.wall.push(ms);
      engine.settled.push(settled);
      await closePage(engine.client, recording, engine.pids);
    }
  }
  const times = engines.map(({ cpu, wall, settled }) => ({ cpu, wall, settled }));
  const [page, after] = engines.map((engine) => engine.page);
  console.log(JSON.stringify({ origin, page, after, times }));
} finally {
  for (const { client, miniflare } of engines) {
    client.close();
    await miniflare.dispose();
  }
}
process.exit(0);
