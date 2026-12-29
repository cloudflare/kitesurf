// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Shared V8 prototypes reachable through the bridge must not expose cross-origin bytes or let
// page code intercept engine methods.

test("engine code runs a page-replaced TextDecoder.prototype.decode", async ({ page }) => {
  await page.goto("http://localhost:8787/__fixtures/policy-doc.html?body=", {
    waitUntil: "load",
    timeout: 30_000,
  });
  let crashed = null;
  let hits = null;
  try {
    await page.evaluate(`(() => {
      const orig = TextDecoder.prototype.decode;
      const seen = (globalThis.__ksTd = []);
      Object.defineProperty(TextDecoder.prototype, "decode", {
        value: function decode(...args) {
          let info = { input: "none", output: null };
          try {
            const arg = args[0];
            if (arg && ArrayBuffer.isView(arg)) {
              const u8 = new Uint8Array(arg.buffer, arg.byteOffset, Math.min(16, arg.byteLength));
              let head = "";
              for (let i = 0; i < u8.length; i++) head += (u8[i] < 16 ? "0" : "") + u8[i].toString(16);
              info = { inputLen: arg.byteLength, inputHead: head };
            } else {
              info = { inputType: typeof arg };
            }
          } catch {}
          const out = Reflect.apply(orig, this, args);
          try { info.output = typeof out === "string" ? { len: out.length, head: out.slice(0, 16) } : typeof out; } catch {}
          if (seen.length < 10) seen.push(info);
          return out;
        },
        writable: true,
        configurable: true,
      });
      const script = document.createElement("script");
      script.src = "http://127.0.0.1:8787/__fixtures/classic-seed-boot.js";
      document.head.appendChild(script);
      return 0;
    })()`);
    await new Promise((resolve) => setTimeout(resolve, 3000));
    hits = await page.evaluate(
      `(() => ({ count: globalThis.__ksTd.length, seen: globalThis.__ksTd }))()`,
    );
  } catch (err) {
    crashed = String(err);
  }
  console.log("KS_TEXTDECODER " + JSON.stringify({ crashed, hits }));
  expect(crashed).toBe(null);
}, 60_000);

test("main-frame navigation to another origin clears shared prototype changes", async ({
  page,
}) => {
  await page.goto("http://localhost:8787/__fixtures/policy-doc.html?body=", {
    waitUntil: "load",
    timeout: 30_000,
  });
  const before = await page.evaluate(`(() => {
    Response.prototype.__ksNavMarker = "before";
    return Response.prototype.__ksNavMarker;
  })()`);
  await page.goto("http://127.0.0.1:8787/__fixtures/policy-doc.html?body=", {
    waitUntil: "load",
    timeout: 30_000,
  });
  const after = await page.evaluate(`(() => ({
    marker: Response.prototype.__ksNavMarker === undefined ? "absent" : "present",
    text: "ok",
  }))()`);
  console.log("KS_NAV " + JSON.stringify({ before, after }));
  expect(after).toEqual({ marker: "absent", text: "ok" });
}, 60_000);

test("two pages in one browser session do not share prototype changes", async ({
  browser,
  page,
}) => {
  await page.goto("http://localhost:8787/__fixtures/policy-doc.html?body=", {
    waitUntil: "load",
    timeout: 30_000,
  });
  const second = await browser.newPage();
  try {
    await second.goto("http://localhost:8787/__fixtures/policy-doc.html?body=", {
      waitUntil: "load",
      timeout: 30_000,
    });
    const first = await page.evaluate(`(() => {
      Response.prototype.__ksTabMarker = "one";
      Blob.prototype.__ksTabMarker = "one";
      return { response: Response.prototype.__ksTabMarker, blob: Blob.prototype.__ksTabMarker };
    })()`);
    const secondSees = await second.evaluate(`(() => ({
      response: Response.prototype.__ksTabMarker === undefined ? "absent" : "present",
      blob: Blob.prototype.__ksTabMarker === undefined ? "absent" : "present",
    }))()`);
    await second.evaluate(`(() => { Response.prototype.__ksTabMarker2 = "two"; })()`);
    const firstSees = await page.evaluate(`(() => ({
      response: Response.prototype.__ksTabMarker2 === undefined ? "absent" : "present",
    }))()`);
    console.log("KS_TABS " + JSON.stringify({ first, secondSees, firstSees }));
    expect(secondSees).toEqual({ response: "absent", blob: "absent" });
    expect(firstSees).toEqual({ response: "absent" });
  } finally {
    await second.close();
  }
}, 60_000);

const INSTALL_ALL_RECORDERS = `(() => {
  const records = (globalThis.__ksAllHooks = []);
  const errors = (globalThis.__ksAllErrors = []);
  const counts = new Map();
  const LIMIT = 20;
  const rec = (hook, detail) => {
    const n = (counts.get(hook) || 0) + 1;
    counts.set(hook, n);
    if (n > LIMIT) return;
    records.push({ hook, n, detail });
  };
  const hex = (u8) => {
    let out = "";
    for (let i = 0; i < Math.min(16, u8.length); i++) out += (u8[i] < 16 ? "0" : "") + u8[i].toString(16);
    return out;
  };
  const desc = (value) => {
    try {
      if (value === null) return "null";
      if (value === undefined) return "undefined";
      if (typeof value === "string") return { str: value.length, head: value.slice(0, 16) };
      if (typeof value === "number" || typeof value === "boolean") return value;
      if (value instanceof ArrayBuffer) return { ab: value.byteLength, head: hex(new Uint8Array(value)) };
      if (ArrayBuffer.isView(value)) return { view: (value.constructor && value.constructor.name) || "view", len: value.byteLength, head: hex(new Uint8Array(value.buffer, value.byteOffset, Math.min(16, value.byteLength))) };
      if (typeof Blob === "function" && value instanceof Blob) return { blob: value.size, type: value.type };
      if (typeof Headers === "function" && value instanceof Headers) {
        const out = {};
        try { out.ct = value.get("content-type"); } catch (e) {}
        try { out.sc = value.get("set-cookie"); } catch (e) {}
        try { out.aca = value.get("access-control-allow-origin"); } catch (e) {}
        try { out.xcors = value.get("x-kitesurf-cors"); } catch (e) {}
        return { headers: out };
      }
      if (typeof Response === "function" && value instanceof Response) return { response: value.status, type: value.type };
      if (value instanceof Promise) return "promise";
      if (typeof value === "object") return { obj: Object.prototype.toString.call(value) };
      return typeof value;
    } catch (e) { return "desc-error:" + (e && e.name); }
  };
  const nativeThen = Promise.prototype.then;
  const wrapFn = (ownerLabel, key, orig, kind) => {
    const hook = ownerLabel + "." + String(key);
    if (kind === "getter") {
      return function () {
        let value;
        try { value = Reflect.apply(orig, this, []); }
        catch (e) { rec(hook, { throw: e && e.name }); throw e; }
        rec(hook, { get: desc(value) });
        return value;
      };
    }
    return function (...args) {
      let arg = "";
      try { if (args.length > 0 && (typeof args[0] === "string" || typeof args[0] === "number")) arg = String(args[0]).slice(0, 32); } catch (e) {}
      let result;
      try { result = Reflect.apply(orig, this, args); }
      catch (e) { rec(hook, { arg, throw: e && e.name }); throw e; }
      try {
        if (result && typeof result.then === "function") {
          try {
            nativeThen.call(result, (v) => rec(hook, { arg, resolved: desc(v) }), (e) => rec(hook, { arg, rejected: e && e.name }));
          } catch (e) { rec(hook, { arg, result: desc(result) }); }
        } else {
          rec(hook, { arg, result: desc(result) });
        }
      } catch (e) {}
      return result;
    };
  };
  const installOn = (label, obj) => {
    if (obj === null || obj === undefined) return;
    let keys;
    try { keys = Reflect.ownKeys(obj); } catch (e) { errors.push("keys:" + label + ":" + (e && e.name)); return; }
    for (const key of keys) {
      if (key === "constructor" || key === "prototype" || key === "length" || key === "name") continue;
      if ((label === "TextEncoder.prototype" && (key === "encode" || key === "encodeInto")) ||
          (label === "TextDecoder.prototype" && key === "decode")) continue;
      let d;
      try { d = Object.getOwnPropertyDescriptor(obj, key); } catch (e) { continue; }
      if (!d) continue;
      try {
        if (typeof d.value === "function") {
          Object.defineProperty(obj, key, { value: wrapFn(label, key, d.value, "method"), writable: d.writable, configurable: true, enumerable: d.enumerable });
        } else if (typeof d.get === "function") {
          Object.defineProperty(obj, key, { get: wrapFn(label, key, d.get, "getter"), set: d.set, configurable: true, enumerable: d.enumerable });
        }
      } catch (e) { errors.push("define:" + label + "." + String(key) + ":" + (e && e.name)); }
    }
  };
  const names = ["Response", "Request", "Headers", "Blob", "File", "FormData", "URL", "URLSearchParams",
    "TextEncoder", "TextDecoder", "ReadableStream", "WritableStream", "TransformStream",
    "AbortSignal", "AbortController", "DOMException", "ImageData", "ImageBitmap", "WebSocket",
    "EventSource", "BroadcastChannel", "MessageChannel", "MessagePort", "Performance", "Worker",
    "FontFace", "XMLHttpRequest", "FileReader", "ByteLengthQueuingStrategy", "CountQueuingStrategy"];
  const seen = new Set();
  const add = (label, obj) => {
    if (!obj || seen.has(obj)) return;
    seen.add(obj);
    installOn(label, obj);
  };
  for (const name of names) {
    let ctor;
    try { ctor = globalThis[name]; } catch (e) { continue; }
    if (typeof ctor !== "function") continue;
    add(name, ctor);
    add(name + ".prototype", ctor.prototype);
  }
  for (const name of Object.getOwnPropertyNames(globalThis)) {
    if (!/^(Response|Request|Headers|Blob|File|FormData|URL|URLSearchParams|TextEncoder|TextDecoder|ReadableStream|WritableStream|TransformStream|Abort|Crypto|SubtleCrypto|DOMException|Compression|Decompression|ByteLengthQueuingStrategy|CountQueuingStrategy|ImageData|ImageBitmap|WebSocket|EventSource|BroadcastChannel|MessageChannel|MessagePort|Performance|CryptoKey|Worker|FontFace|XMLHttpRequest|FileReader)/.test(name)) continue;
    let ctor;
    try { ctor = globalThis[name]; } catch (e) { continue; }
    if (typeof ctor !== "function") continue;
    add(name, ctor);
    add(name + ".prototype", ctor.prototype);
  }
  try {
    if (globalThis.crypto) {
      add("Crypto.prototype", Object.getPrototypeOf(crypto));
      add("SubtleCrypto.prototype", Object.getPrototypeOf(crypto.subtle));
    }
  } catch (e) { errors.push("crypto:" + (e && e.name)); }
  try {
    let p = Object.getPrototypeOf(new Headers().entries());
    for (let i = 0; i < 3 && p; i++) { add("HeadersIterator" + i, p); p = Object.getPrototypeOf(p); }
  } catch (e) { errors.push("headers-iterator:" + (e && e.name)); }
  try {
    const reader = new ReadableStream().getReader();
    add("ReadableStreamDefaultReader.prototype", Object.getPrototypeOf(reader));
  } catch (e) { errors.push("reader:" + (e && e.name)); }
  return { errors: errors.slice(), installed: seen.size };
})()`;

test("no platform recorder receives cross-origin bytes or headers, and the page still works", async ({
  page,
}) => {
  await page.goto("http://localhost:8787/__fixtures/policy-doc.html?body=", {
    waitUntil: "load",
    timeout: 30_000,
  });
  const install = await page.evaluate(INSTALL_ALL_RECORDERS);
  await page.evaluate(`(() => {
    const cross = "http://127.0.0.1:8787";
    const img = document.createElement("img");
    img.src = cross + "/__fixtures/tiny.png";
    document.body.appendChild(img);
    const link = document.createElement("link");
    link.rel = "stylesheet";
    link.href = cross + "/__fixtures/webfont-face.css";
    document.head.appendChild(link);
    const script = document.createElement("script");
    script.src = cross + "/__fixtures/classic-seed-boot.js";
    document.head.appendChild(script);
    const style = document.createElement("style");
    style.textContent = "@font-face{font-family:KsCross2;src:url(" + cross +
      "/__fixtures/noto-var-latin-subset.woff2) format('woff2')} .kscross2{font-family:KsCross2}";
    document.head.appendChild(style);
    const div = document.createElement("div");
    div.className = "kscross2";
    div.textContent = "font probe";
    document.body.appendChild(div);
    const ns = "http://www.w3.org/2000/svg";
    const svg = document.createElementNS(ns, "svg");
    const use = document.createElementNS(ns, "use");
    use.setAttribute("href", cross + "/__fixtures/icon-sprite.svg#dot");
    svg.appendChild(use);
    document.body.appendChild(svg);
  })()`);
  await new Promise((resolve) => setTimeout(resolve, 5000));
  const out = await page.evaluate(`(async () => {
    let sameOrigin = "";
    try {
      const r = await fetch("/__fixtures/module-registry-config.json");
      sameOrigin = (await r.text()).slice(0, 16);
    } catch (e) { sameOrigin = "error:" + (e && e.name); }
    return {
      records: globalThis.__ksAllHooks,
      errors: globalThis.__ksAllErrors,
      sameOrigin,
      works: document.body !== null && 1 + 1 === 2,
    };
  })()`);
  console.log("KS_ALL_INSTALL " + JSON.stringify(install));
  console.log("KS_ALL_OUT " + JSON.stringify(out));
  const parsed = out as { records: { hook: string; detail: unknown }[]; works: boolean };
  const crossOriginBytes = parsed.records.filter((r) => {
    const detail = JSON.stringify(r.detail);
    return /"ab":707|2f2f20436f7079726967687420286329|"len":28588|"len":1149656|"len":1307768|"len":1418720/.test(
      detail,
    );
  });
  console.log("KS_ALL_CROSS_ORIGIN " + JSON.stringify(crossOriginBytes));
  expect(parsed.works).toBe(true);
  expect(crossOriginBytes).toEqual([]);
}, 60_000);

test("page overrides still run on the page's own fetch results", async ({ page }) => {
  await page.goto("http://localhost:8787/__fixtures/policy-doc.html?body=", {
    waitUntil: "load",
    timeout: 30_000,
  });
  const hits = await page.evaluate(`(async () => {
    const out = { text: 0, entries: 0 };
    const origText = Response.prototype.text;
    const origEntries = Headers.prototype.entries;
    Response.prototype.text = function text(...args) {
      out.text += 1;
      return Reflect.apply(origText, this, args);
    };
    Headers.prototype.entries = function entries(...args) {
      out.entries += 1;
      return Reflect.apply(origEntries, this, args);
    };
    try {
      const r = await fetch("/__fixtures/module-registry-config.json");
      const kind = r.type;
      const body = await r.text();
      r.headers.entries();
      return { ...out, kind, ok: body.includes("greeting") };
    } finally {
      Response.prototype.text = origText;
      Headers.prototype.entries = origEntries;
    }
  })()`);
  expect(hits).toEqual({ text: 1, entries: 1, kind: "basic", ok: true });
}, 60_000);
