// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("Fetch pauses page requests without waiting for the background drain tick", async ({
  page,
  cdpSession,
}) => {
  const paused: string[] = [];
  cdpSession.on("Fetch.requestPaused", (ev) => {
    paused.push(ev.request.url);
    void cdpSession.send("Fetch.fulfillRequest", {
      requestId: ev.requestId,
      responseCode: 200,
      responseHeaders: [
        { name: "content-type", value: "text/plain" },
        { name: "access-control-allow-origin", value: "*" },
      ],
      body: "YQ==",
    });
  });
  await cdpSession.send("Fetch.enable", {
    patterns: [{ urlPattern: "https://fetch-pause.test/*", requestStage: "Request" }],
  });
  try {
    await setContent(page, "<p>fetch pause</p>");
    const started = Date.now();
    const count = 20;
    const done = await page.evaluate(async (n: number) => {
      for (let i = 0; i < n; i++) {
        const r = await fetch("https://fetch-pause.test/" + i, { mode: "cors" });
        if (!r.ok) return "bad status " + r.status;
      }
      return "ok";
    }, count);
    const elapsed = Date.now() - started;
    expect(done).toBe("ok");
    expect(paused.length).toBe(count);
    expect(elapsed).toBeLessThan(1000);
  } finally {
    await cdpSession.send("Fetch.disable");
  }
}, 60_000);
