// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

const LOAD_MS = 40_000;
const QUIET_MS = 1_500;
// A recording answers at once, so a pause between two requests is short.
const REPLAY_QUIET_MS = 400;
const POLL_MS = 20;
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

/** Loads a page and waits until its requests have settled. `ms` leaves out the quiet time.
 * @returns {Promise<{settled: boolean, ms: number}>} */
export async function loadPage(client, origin, recording) {
  const start = performance.now();
  const enough = recording.replaying ? REPLAY_QUIET_MS : QUIET_MS;
  const navigated = client.call("Page.navigate", { url: origin }).then(({ errorText }) => {
    if (errorText) throw new Error(errorText);
  });
  await Promise.race([navigated, sleep(LOAD_MS)]);
  while (performance.now() - start < LOAD_MS) {
    await sleep(POLL_MS);
    const { quietMs } = recording;
    if (quietMs > enough) return { settled: true, ms: performance.now() - quietMs - start };
  }
  return { settled: false, ms: performance.now() - start };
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
