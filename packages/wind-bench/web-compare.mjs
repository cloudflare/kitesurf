// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// node web-compare.mjs <baseline dist> <candidate dist> <origin>
// Records a public page once and loads it from that recording in both engines in turns. Prints
// one line of JSON with the CPU time and the wall time of each load.

import { startEngine } from "../engine-server/server.mjs";
import { connect } from "./cdp.mjs";
import { cpuMs } from "./cpu.mjs";
import { Recording } from "./recording.mjs";
import { loadPage, pageFacts } from "./web-load.mjs";

const [baseline, candidate, origin] = process.argv.slice(2);
const MIN_PAIRS = 2;
const MAX_PAIRS = 5;
const BUDGET_MS = Number(process.env.WEB_BUDGET_MS ?? 35_000);
const started = performance.now();

const recording = new Recording();
async function start(dist) {
  const { miniflare, url } = await startEngine({
    dist,
    port: 0,
    outboundService: (request) => recording.answer(request),
    handleStructuredLogs() {},
  });
  const client = await connect(`ws://127.0.0.1:${url.port}/devtools/page/web`);
  await client.call("Page.enable");
  await client.call("Runtime.enable");
  return { miniflare, client, cpu: [], wall: [] };
}

const engines = await Promise.all([start(baseline), start(candidate)]);
try {
  await loadPage(engines[0].client, origin, recording);
  recording.replaying = true;
  // The first load of each engine compiles its code, so it does not count.
  for (const { client } of engines) await loadPage(client, origin, recording);
  for (let pair = 0; pair < MAX_PAIRS; pair++) {
    if (pair >= MIN_PAIRS && performance.now() - started > BUDGET_MS) break;
    for (const engine of pair % 2 ? engines.toReversed() : engines) {
      const before = cpuMs();
      const { ms } = await loadPage(engine.client, origin, recording);
      engine.cpu.push(cpuMs() - before);
      engine.wall.push(ms);
    }
  }
  const pages = await Promise.all(engines.map(({ client }) => pageFacts(client)));
  const [before, after] = engines.map(({ cpu, wall }) => ({ cpu, wall }));
  console.log(JSON.stringify({ origin, page: pages[0], after: pages[1], times: [before, after] }));
} finally {
  for (const { client, miniflare } of engines) {
    client.close();
    await miniflare.dispose();
  }
}
process.exit(0);
