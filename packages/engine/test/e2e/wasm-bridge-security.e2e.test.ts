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
  const result = await page.evaluate(() => {
    const out: string[] = [];
    const bytes = new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]);
    out.push(String(WebAssembly.validate(bytes)));
    try {
      new WebAssembly.Module(bytes);
      out.push("ok");
    } catch (e) {
      out.push((e as Error).name);
    }
    return out;
  });
  // Chrome: validate=true, Module throws CompileError (no wasm-unsafe-eval or unsafe-eval).
  expect(result).toEqual(["true", "CompileError"]);
});

test("externref globals and tables keep object identity", async ({ page }) => {
  await setContent(page, "<title>externref</title>");
  const result = await page.evaluate(() => {
    const obj = { x: 1 };
    const arr = [1, 2];
    const g = new WebAssembly.Global({ value: "externref", mutable: true }, obj);
    const t = new WebAssembly.Table({ element: "externref", initial: 1 }, arr);
    return [g.value === obj, t.get(0) === arr];
  });
  // Chrome: both true.
  expect(result).toEqual([true, true]);
});

test("wasm memory growth detaches the old buffer and its views", async ({ page }) => {
  await setContent(page, "<title>grow</title>");
  const result = await page.evaluate(() => {
    const bytes = new Uint8Array([
      0, 97, 115, 109, 1, 0, 0, 0, 1, 5, 1, 96, 0, 1, 127, 3, 2, 1, 0, 5, 3, 1, 0, 1, 7, 14, 2, 3,
      109, 101, 109, 2, 0, 4, 103, 114, 111, 119, 0, 0, 10, 8, 1, 6, 0, 65, 1, 64, 0, 11,
    ]);
    const inst = new WebAssembly.Instance(new WebAssembly.Module(bytes), {});
    const mem = inst.exports.mem as WebAssembly.Memory;
    const oldView = new Uint8Array(mem.buffer);
    oldView[0] = 7;
    inst.exports.grow();
    return [oldView.byteLength, mem.buffer.byteLength, String(oldView[0])];
  });
  // Chrome: [0, 131072, "undefined"].
  expect(result).toEqual([0, 131072, "undefined"]);
});

test("page WebAssembly has no bridge globals and does not call page JSON", async ({ page }) => {
  await setContent(page, "<title>builtins</title>");
  const result = await page.evaluate(() => {
    const types = [
      typeof (globalThis as Record<string, unknown>).__ksWasmHostCall,
      typeof (globalThis as Record<string, unknown>).__ksWasmCallNum,
      typeof (globalThis as Record<string, unknown>).__ksWasmMemRead,
    ];
    let calls = 0;
    const orig = JSON.stringify;
    JSON.stringify = function (this: unknown, ...args: unknown[]) {
      calls += 1;
      return orig.apply(this, args as [unknown]);
    } as typeof JSON.stringify;
    WebAssembly.validate(new Uint8Array(8));
    JSON.stringify = orig;
    return [types.join(","), calls];
  });
  // Chrome: no __ksWasm* globals and WebAssembly never calls the page's JSON.stringify.
  expect(result).toEqual(["undefined,undefined,undefined", 0]);
});

test("compileStreaming validates the response, not a spoofed own url", async ({ page }) => {
  await page.goto("http://127.0.0.1:8787/__fixtures/wasm-boot.html", {
    waitUntil: "domcontentloaded",
    timeout: 30000,
  });
  const result = await page.evaluate(async () => {
    const bakedUrl = new URL("/__fixtures/add.wasm", location.href).href;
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
    const badStatus = new Response(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]), {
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
    return out;
  });
  // Chrome: TypeError for the MIME type, TypeError for the HTTP status.
  expect(result).toEqual(["TypeError", "TypeError"]);
});

test("identical baked bytes produce distinct Module objects", async ({ page }) => {
  await page.goto("http://127.0.0.1:8787/__fixtures/wasm-boot.html", {
    waitUntil: "domcontentloaded",
    timeout: 30000,
  });
  const result = await page.evaluate(async () => {
    const bytes = new Uint8Array(await (await fetch("/__fixtures/add.wasm")).arrayBuffer());
    const a = new WebAssembly.Module(bytes);
    const b = new WebAssembly.Module(bytes);
    return a === b;
  });
  // Chrome: two Module constructions are distinct objects.
  expect(result).toBe(false);
});
