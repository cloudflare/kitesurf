// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Chrome values measured in local headless Chrome; each test states the Chrome result.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("WebAssembly compile obeys CSP wasm-unsafe-eval", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><meta http-equiv="Content-Security-Policy" content="script-src 'unsafe-inline'"><title>csp</title>`,
  );
  const blocked = await page.evaluate(async () => {
    const bytes = new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]);
    const out: string[] = [String(WebAssembly.validate(bytes))];
    const runs = [
      () => new WebAssembly.Module(bytes),
      () => WebAssembly.compile(bytes),
      () => WebAssembly.instantiate(bytes),
      () =>
        WebAssembly.compileStreaming(
          new Response(bytes, { headers: { "content-type": "application/wasm" } }),
        ),
    ];
    for (const run of runs) {
      try {
        await run();
        out.push("ok");
      } catch (e) {
        out.push((e as Error).name);
      }
    }
    return out;
  });
  // Chrome: validate=true; every compile path throws CompileError without wasm-unsafe-eval.
  expect(blocked).toEqual(["true", "CompileError", "CompileError", "CompileError", "CompileError"]);
  await setContent(
    page,
    `<!doctype html><meta http-equiv="Content-Security-Policy" content="script-src 'wasm-unsafe-eval'"><title>csp-ok</title>`,
  );
  const allowed = await page.evaluate(async () => {
    const bytes = new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]);
    const out: string[] = [];
    for (const run of [() => new WebAssembly.Module(bytes), () => WebAssembly.compile(bytes)]) {
      try {
        await run();
        out.push("ok");
      } catch (e) {
        out.push((e as Error).name);
      }
    }
    return out;
  });
  // Chrome: 'wasm-unsafe-eval' admits Module and compile.
  expect(allowed).toEqual(["ok", "ok"]);
});

test("compileStreaming validates the response, not a spoofed own url", async ({ page }) => {
  await page.goto("http://127.0.0.1:8787/__fixtures/wasm-boot.html", {
    waitUntil: "domcontentloaded",
    timeout: 30000,
  });
  const result = await page.evaluate(async () => {
    const bakedUrl = new URL("/__fixtures/add.wasm", location.href).href;
    const bytes = new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]);
    const out: string[] = [];
    const badMime = new Response(new Uint8Array([1, 2, 3]), {
      status: 200,
      headers: { "content-type": "text/plain" },
    });
    Object.defineProperty(badMime, "url", { value: bakedUrl });
    try {
      await WebAssembly.compileStreaming(badMime);
      out.push("ok");
    } catch (e) {
      out.push((e as Error).name);
    }
    const badStatus = new Response(bytes, {
      status: 404,
      headers: { "content-type": "application/wasm" },
    });
    Object.defineProperty(badStatus, "url", { value: bakedUrl });
    try {
      await WebAssembly.compileStreaming(badStatus);
      out.push("ok");
    } catch (e) {
      out.push((e as Error).name);
    }
    const used = new Response(bytes, {
      status: 200,
      headers: { "content-type": "application/wasm" },
    });
    await used.arrayBuffer();
    try {
      await WebAssembly.compileStreaming(used);
      out.push("ok");
    } catch (e) {
      out.push((e as Error).name);
    }
    const good = new Response(bytes, {
      status: 200,
      headers: { "content-type": "application/wasm" },
    });
    const mod = await WebAssembly.compileStreaming(good);
    out.push(String(mod instanceof WebAssembly.Module), String(good.bodyUsed));
    const fetched = await fetch("/__fixtures/add.wasm");
    const baked = await WebAssembly.compileStreaming(fetched);
    out.push(String(baked instanceof WebAssembly.Module), String(fetched.bodyUsed));
    return out;
  });
  // Chrome: TypeError for MIME, status and used body; a valid response compiles and is consumed.
  expect(result).toEqual(["TypeError", "TypeError", "TypeError", "true", "true", "true", "true"]);
});
