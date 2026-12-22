// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// node web-run.mjs <engine dist> <origin>
// Loads a public page twice: from the network to record it, and then from the recording with a
// CPU profile. Prints one line of JSON with the CPU samples of each function.

import { startEngine } from "../engine-server/server.mjs";
import { connect } from "./cdp.mjs";
import { startProfile } from "./page-profile.mjs";
import { Recording } from "./recording.mjs";

const [dist, origin] = process.argv.slice(2);
const LOAD_MS = 40_000;
const QUIET_MS = 1_500;
const POLL_MS = 100;
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

const recording = new Recording();
const { miniflare, url } = await startEngine({
  dist,
  port: 0,
  inspectorPort: 0,
  outboundService: (request) => recording.answer(request),
  handleStructuredLogs({ level, message }) {
    if (process.env.DEBUG_ENGINE) console.error(level, message.slice(0, 600));
  },
});

/** Loads the page and waits until its scripts and requests have settled.
 * @returns {Promise<{settled: boolean, ms: number}>} */
async function load(client) {
  const start = performance.now();
  const navigation = client.call("Page.navigate", { url: origin });
  const failed = navigation.then(({ errorText }) => {
    if (errorText) throw new Error(errorText);
  });
  await Promise.race([failed, sleep(LOAD_MS)]);
  while (performance.now() - start < LOAD_MS) {
    await sleep(POLL_MS);
    if (recording.quietMs > QUIET_MS) return { settled: true, ms: performance.now() - start };
  }
  return { settled: false, ms: performance.now() - start };
}

const FACTS = `({
  title: document.title.slice(0, 80),
  elements: document.getElementsByTagName("*").length,
  scripts: document.scripts.length,
  text: (document.body?.innerText ?? "").length,
})`;

try {
  const client = await connect(`ws://127.0.0.1:${url.port}/devtools/page/web`);
  await client.call("Page.enable");
  await client.call("Runtime.enable");
  const live = await load(client);
  const errors = client.events.filter(({ method }) => method === "Runtime.exceptionThrown").length;
  recording.replaying = true;
  // The isolate of the page does not exist before the navigation, so the profile has to join it.
  const stop = await startProfile(await miniflare.getInspectorURL(), connect, { follow: true });
  const replay = await load(client);
  const profile = await stop();
  const facts = await client.call("Runtime.evaluate", { expression: FACTS, returnByValue: true });
  const { requests, bytes, misses } = recording;
  const page = { ...facts.result?.value, errors, requests, bytes, misses, live, replay };
  console.log(JSON.stringify({ origin, page, profile }));
  client.close();
} finally {
  await miniflare.dispose();
}
process.exit(0);
