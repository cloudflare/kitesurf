// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { cpuMs } from "./cpu.mjs";

const LOAD_MS = 40_000;
const REPLAY_MS = 12_000;
const QUIET_MS = 1_500;
// A recording answers at once, so a pause between two requests is short.
const REPLAY_QUIET_MS = 400;
// Timers and animations of a finished page may use this share of a CPU.
const IDLE_SHARE = 0.2;
const POLL_MS = 20;
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

/** Waits until no request runs and the engine is idle. A page that runs a long script makes no
 * requests, so requests alone do not show that it has finished.
 * @returns {Promise<{settled: boolean, end: number, cpu: number}>} the start of the quiet time,
 * and the CPU time of the engine at that moment */
async function settle(recording, pids, deadline) {
  const quiet = recording.replaying ? REPLAY_QUIET_MS : QUIET_MS;
  const samples = [];
  while (performance.now() < deadline) {
    const now = performance.now();
    samples.push({ now, cpu: cpuMs(pids) });
    while (samples.length > 1 && samples[1].now <= now - quiet) samples.shift();
    const [oldest] = samples;
    const span = now - oldest.now;
    const used = samples.at(-1).cpu - oldest.cpu;
    if (span >= quiet && recording.quietMs >= quiet && used <= span * IDLE_SHARE) {
      return { settled: true, end: oldest.now, cpu: oldest.cpu };
    }
    await sleep(POLL_MS);
  }
  return { settled: false, end: performance.now(), cpu: cpuMs(pids) };
}

/** Loads a page and waits until it has finished. The times leave out the quiet time after it.
 * @param {string[]} [pids] the processes of the engine, when more than one engine runs
 * @returns {Promise<{settled: boolean, ms: number, cpu: number}>} */
export async function loadPage(client, origin, recording, pids) {
  const start = performance.now();
  const limit = recording.replaying && pids ? REPLAY_MS : LOAD_MS;
  const cpu = cpuMs(pids);
  const navigated = client.call("Page.navigate", { url: origin }).then(({ errorText }) => {
    if (errorText) throw new Error(errorText);
  });
  await Promise.race([navigated, sleep(limit)]);
  const done = await settle(recording, pids, start + limit);
  return { settled: done.settled, ms: done.end - start, cpu: done.cpu - cpu };
}

/** Ends the page, so that none of its work counts for the load after it.
 * @returns {Promise<void>} */
export async function closePage(client, recording, pids) {
  await client.call("Page.navigate", { url: "about:blank" });
  await settle(recording, pids, performance.now() + 2_000);
}

const FACTS = `({
  title: document.title.slice(0, 80),
  elements: document.getElementsByTagName("*").length,
  scripts: document.scripts.length,
  text: (document.body?.innerText ?? "").length,
})`;

/** @returns {Promise<{title: string, elements: number, scripts: number, text: number}>} */
export async function pageFacts(client) {
  const reply = await client.call("Runtime.evaluate", { expression: FACTS, returnByValue: true });
  return reply.result?.value;
}
