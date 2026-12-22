// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, it } from "vitest";
import {
  ensureInterception,
  resolveParked,
  unregisterInterception,
} from "../src/cdp/fetch-interception.ts";
import {
  SandboxOutbound,
  type CallerOutboundProps,
  type SandboxOutboundEnv,
} from "../src/eval/outbound.ts";

const gateway = (
  props: Omit<CallerOutboundProps, "pageOrigin">,
  request: Request,
): Promise<Response> =>
  SandboxOutbound.handle(
    {} as SandboxOutboundEnv,
    {
      pageOrigin: "https://page.test",
      externalOutbound: {
        fetch: async () => {
          throw new Error("fulfilled interception must not reach egress");
        },
      },
      ...props,
    },
    request,
  );

let nextConnection = 0;

async function fulfilled(
  request: Request,
  responseHeaders: Array<{ name: string; value: string }>,
  body = "run()",
): Promise<Response> {
  const connection = `fulfill-${++nextConnection}`;
  const st = ensureInterception(connection);
  st.patterns = [{ pattern: "*" }];
  st.emit = (ev) => {
    resolveParked(st, ev.requestId, {
      kind: "fulfill",
      responseCode: 200,
      responseHeaders,
      body: btoa(body),
    });
  };
  try {
    return await gateway(
      { interceptConnectionId: connection },
      request,
    );
  } finally {
    unregisterInterception(connection);
  }
}

const scriptRequest = (url: string, headers: Record<string, string>) =>
  new Request(url, { headers: { "x-kitesurf-resource-type": "Script", ...headers } });

it("marks a fulfilled cross-origin CORS script clean and filters its headers", async () => {
  const response = await fulfilled(
    scriptRequest("https://other.test/run.js", {
      "x-kitesurf-script-cors": "cors",
      "x-kitesurf-credentials": "same-origin",
      "x-kitesurf-allow-cross-origin": "1",
    }),
    [
      { name: "content-type", value: "text/javascript" },
      { name: "access-control-allow-origin", value: "https://page.test" },
      { name: "set-cookie", value: "secret=1" },
      { name: "x-secret", value: "no" },
      { name: "x-content-type-options", value: "nosniff" },
    ],
  );
  expect(response.status).toBe(200);
  expect(response.headers.get("x-kitesurf-cors")).toBe("clean");
  expect(response.headers.get("x-kitesurf-nosniff")).toBe("nosniff");
  expect(response.headers.get("set-cookie")).toBeNull();
  expect(response.headers.get("x-secret")).toBeNull();
  expect(await response.text()).toBe("run()");
});

it("marks a fulfilled same-origin script clean", async () => {
  const response = await fulfilled(
    scriptRequest("https://page.test/run.js", { "x-kitesurf-script-cors": "cors" }),
    [{ name: "content-type", value: "text/javascript" }],
  );
  expect(response.status).toBe(200);
  expect(response.headers.get("x-kitesurf-cors")).toBe("clean");
  expect(await response.text()).toBe("run()");
});

it("keeps a fulfilled no-cors script opaque with x-kitesurf-mode: no-cors", async () => {
  const response = await fulfilled(
    scriptRequest("https://other.test/run.js", {
      "x-kitesurf-script-cors": "no-cors",
      "x-kitesurf-mode": "no-cors",
      "x-kitesurf-allow-cross-origin": "1",
    }),
    [{ name: "content-type", value: "text/javascript" }],
  );
  expect(response.status).toBe(200);
  expect(response.headers.get("x-kitesurf-cors")).toBeNull();
  expect(await response.text()).toBe("");
});

it("keeps a fulfilled cross-origin script without ACAO opaque without CORS", async () => {
  const response = await fulfilled(
    scriptRequest("https://other.test/run.js", {
      "x-kitesurf-script-cors": "no-cors",
      "x-kitesurf-allow-cross-origin": "1",
    }),
    [{ name: "content-type", value: "text/javascript" }],
  );
  expect(response.status).toBe(200);
  expect(response.headers.get("x-kitesurf-cors")).toBe("opaque");
  expect(await response.text()).toBe("run()");
});

it("blocks a fulfilled cross-origin CORS script without ACAO", async () => {
  const response = await fulfilled(
    scriptRequest("https://other.test/run.js", {
      "x-kitesurf-script-cors": "cors",
      "x-kitesurf-credentials": "same-origin",
      "x-kitesurf-allow-cross-origin": "1",
    }),
    [{ name: "content-type", value: "text/javascript" }],
  );
  expect(response.status).toBe(403);
  expect(response.headers.get("x-kitesurf-blocked")).toBe("cors");
});

it("removes client x-kitesurf headers from a fulfilled response before marking it", async () => {
  const response = await fulfilled(
    scriptRequest("https://other.test/run.js", {
      "x-kitesurf-script-cors": "no-cors",
      "x-kitesurf-allow-cross-origin": "1",
    }),
    [
      { name: "content-type", value: "text/javascript" },
      { name: "x-kitesurf-cors", value: "clean" },
      { name: "x-kitesurf-nosniff", value: "nosniff" },
      { name: "x-kitesurf-resource-key", value: "9223372036854775807" },
    ],
  );
  expect(response.status).toBe(200);
  expect(response.headers.get("x-kitesurf-cors")).toBe("opaque");
  expect(response.headers.get("x-kitesurf-nosniff")).toBeNull();
  expect(response.headers.get("x-kitesurf-resource-key")).toBeNull();
});
