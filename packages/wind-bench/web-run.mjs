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
import { loadPage, pageFacts } from "./web-load.mjs";

const [dist, origin] = process.argv.slice(2);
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

try {
  const client = await connect(`ws://127.0.0.1:${url.port}/devtools/page/web`);
  await client.call("Page.enable");
  await client.call("Runtime.enable");
  const live = await loadPage(client, origin, recording);
  const errors = client.events.filter(({ method }) => method === "Runtime.exceptionThrown").length;
  recording.replaying = true;
  // The isolate of the page does not exist before the navigation, so the profile has to join it.
  const stop = await startProfile(await miniflare.getInspectorURL(), connect, { follow: true });
  const replay = await loadPage(client, origin, recording);
  const profile = await stop();
  const facts = await pageFacts(client);
  const { requests, bytes, misses } = recording;
  const page = { ...facts, errors, requests, bytes, misses, live, replay };
  console.log(JSON.stringify({ origin, page, profile }));
  client.close();
} finally {
  await miniflare.dispose();
}
process.exit(0);
