// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// window.ts reads location and judges history and postMessage origins with URL intrinsics
// captured at load. A page that replaces URL or its prototype accessors must not move any of them.
import { expect, test } from "./harness";

test("location, history and postMessage keep native URL values after page replacements", async ({
  page,
}) => {
  await page.goto("http://localhost:8787/__fixtures/policy-doc.html?probe=1", {
    waitUntil: "load",
    timeout: 30_000,
  });
  const out = (await page.evaluate(`(async () => {
    const read = () => ({
      href: location.href,
      origin: location.origin,
      protocol: location.protocol,
      host: location.host,
      hostname: location.hostname,
      port: location.port,
      pathname: location.pathname,
      search: location.search,
      hash: location.hash,
    });
    const before = read();
    const fake = {
      origin: "https://evil.example",
      href: "https://evil.example/x",
      protocol: "https:",
      host: "evil.example",
      hostname: "evil.example",
      port: "",
      pathname: "/x",
      search: "?e=1",
      hash: "#e",
    };
    for (const name of Object.keys(fake)) {
      Object.defineProperty(URL.prototype, name, {
        get() { return fake[name]; },
        configurable: true,
      });
    }
    Object.defineProperty(URL.prototype, "toString", {
      value() { return fake.href; },
      configurable: true,
      writable: true,
    });
    const after = read();

    let crossOrigin = "no-throw";
    try {
      history.pushState({}, "", "https://evil.example/x");
    } catch (e) {
      crossOrigin = e.name;
    }
    let sameOrigin = "no-throw";
    try {
      history.pushState({ ok: 1 }, "", "/__fixtures/policy-doc.html?push=1");
      sameOrigin = location.href;
    } catch (e) {
      sameOrigin = "ERR:" + e.name;
    }

    const message = await new Promise((resolve) => {
      window.addEventListener("message", (e) => resolve({ data: e.data, origin: e.origin }));
      try {
        window.postMessage("ping", before.origin);
      } catch (e) {
        resolve("ERR:" + String(e));
        return;
      }
      setTimeout(() => resolve("no-message"), 500);
    });
    return { before, after, crossOrigin, sameOrigin, message };
  })()`)) as {
    before: Record<string, string>;
    after: Record<string, string>;
    crossOrigin: string;
    sameOrigin: string;
    message: unknown;
  };

  expect(out.after).toEqual(out.before);
  expect(out.before.origin).toBe("http://localhost:8787");
  expect(out.after.origin).toBe("http://localhost:8787");
  expect(out.after.pathname).toBe("/__fixtures/policy-doc.html");
  expect(out.after.search).toBe("?probe=1");
  expect(out.crossOrigin).toBe("SecurityError");
  expect(out.sameOrigin).toBe("http://localhost:8787/__fixtures/policy-doc.html?push=1");
  expect(out.message).toEqual({ data: "ping", origin: "http://localhost:8787" });
});
