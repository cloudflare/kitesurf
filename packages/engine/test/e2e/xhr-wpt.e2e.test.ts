// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const WORKER_HOST_URL = "http://127.0.0.1:8787/__fixtures/worker-host.html";

test("worker XHR fires handlers once and survives until done", async ({ page }) => {
  await page.goto(WORKER_HOST_URL, { waitUntil: "domcontentloaded" });
  const got = await page.evaluate(async () => {
    const source = `
      var base = location.origin;
      var hasCtors =
        typeof XMLHttpRequest === "function" &&
        typeof XMLHttpRequestEventTarget === "function" &&
        typeof XMLHttpRequestUpload === "function";
      var xhr = new XMLHttpRequest();
      xhr.responseType = "document";
      var ignoredDocument = xhr.responseType === "";
      var loadCalls = 0;
      xhr.onload = function () {
        loadCalls += 1;
        var invalidInDoneThrew = false;
        try {
          xhr.responseType = "nosuchtype";
          xhr.responseType = "document";
        } catch (_e) {
          invalidInDoneThrew = true;
        }
        var slow = new XMLHttpRequest();
        var timeoutCalls = 0;
        slow.timeout = 50;
        slow.ontimeout = function () {
          timeoutCalls += 1;
          postMessage({
            hasCtors: hasCtors,
            ignoredDocument: ignoredDocument,
            loadCalls: loadCalls,
            status: xhr.status,
            text: xhr.responseText.trim(),
            invalidInDoneThrew: invalidInDoneThrew,
            timeoutCalls: timeoutCalls,
          });
        };
        slow.open("GET", base + "/__fixtures/slow-document.html?ms=1500");
        slow.send();
      };
      xhr.open("GET", base + "/__fixtures/xhr-data.txt");
      xhr.send();
    `;
    const url = URL.createObjectURL(new Blob([source], { type: "text/javascript" }));
    const worker = new Worker(url);
    const result = await new Promise<unknown>((resolve, reject) => {
      worker.onmessage = (event) => resolve(event.data);
      worker.onerror = (event) => reject(new Error(event.message || "worker error"));
    });
    worker.terminate();
    return result;
  });
  expect(got).toEqual({
    hasCtors: true,
    ignoredDocument: true,
    loadCalls: 1,
    status: 200,
    text: "kitesurf-xhr-ok",
    invalidInDoneThrew: false,
    timeoutCalls: 1,
  });
});

test("worker FormData.set and append normalize Blob and File", async ({ page }) => {
  await page.goto(WORKER_HOST_URL, { waitUntil: "domcontentloaded" });
  const got = await page.evaluate(async () => {
    const source = `
      var fd = new FormData();
      var b1 = new Blob([], { type: "text/plain" });
      fd.set("b1", b1);
      var outB1 = fd.get("b1");

      fd.set("b2", new Blob(), "custom name");
      var outB2 = fd.get("b2");

      var origFile = new File([], "keep-name", { lastModified: 456 });
      fd.set("f1", origFile);
      var outF1 = fd.get("f1");

      var renamedSrc = new File([], "old-name", { lastModified: 123, type: "application/pdf" });
      fd.set("f2", renamedSrc, "new-name");
      var outF2 = fd.get("f2");

      var fd2 = new FormData();
      fd2.append("a1", new Blob());
      var outA1 = fd2.get("a1");

      postMessage({
        b1Name: outB1.name,
        b1Type: outB1.type,
        b1Stable: outB1 === fd.getAll("b1")[0],
        b2Name: outB2.name,
        f1Same: outF1 === origFile,
        f2Name: outF2.name,
        f2Type: outF2.type,
        f2LastModified: outF2.lastModified,
        f2NewObj: outF2 !== renamedSrc,
        a1Name: outA1.name,
      });
    `;
    const url = URL.createObjectURL(new Blob([source], { type: "text/javascript" }));
    const worker = new Worker(url);
    const result = await new Promise<unknown>((resolve, reject) => {
      worker.onmessage = (event) => resolve(event.data);
      worker.onerror = (event) => reject(new Error(event.message || "worker error"));
    });
    worker.terminate();
    return result;
  });
  expect(got).toEqual({
    b1Name: "blob",
    b1Type: "text/plain",
    b1Stable: true,
    b2Name: "custom name",
    f1Same: true,
    f2Name: "new-name",
    f2Type: "application/pdf",
    f2LastModified: 123,
    f2NewObj: true,
    a1Name: "blob",
  });
});

test("XHR send reconciles non-UTF-8 Content-Type charset for UTF-8 bodies", async ({ page }) => {
  await page.goto(WORKER_HOST_URL, { waitUntil: "domcontentloaded" });
  const got = await page.evaluate(async () => {
    const sendWith = (contentType: string, body: XMLHttpRequestBodyInit) =>
      new Promise<{ contentType: string | undefined; body: string }>((resolve) => {
        const xhr = new XMLHttpRequest();
        xhr.open("POST", "/__fixtures/echo-request.json");
        xhr.setRequestHeader("Content-Type", contentType);
        xhr.onload = () => {
          const parsed = JSON.parse(xhr.responseText) as {
            headers: Record<string, string>;
            body: string;
          };
          resolve({ contentType: parsed.headers["content-type"], body: parsed.body });
        };
        xhr.send(body);
      });
    const uspRewritten = await sendWith(
      "text/plain;charset=windows-1252",
      new URLSearchParams("a=b"),
    );
    const uspUnmodified = await sendWith(
      "application/json; charset=UTF-8",
      new URLSearchParams("a=b"),
    );
    const textRewritten = await sendWith("text/plain;charset=iso-8859-1", "hello");
    return { uspRewritten, uspUnmodified, textRewritten };
  });
  expect(got).toEqual({
    uspRewritten: { contentType: "text/plain;charset=UTF-8", body: "a=b" },
    uspUnmodified: { contentType: "application/json; charset=UTF-8", body: "a=b" },
    textRewritten: { contentType: "text/plain;charset=UTF-8", body: "hello" },
  });
});

test("XHR overrideMimeType and responseType blob serialize final MIME types", async ({ page }) => {
  await setContent(page, "<!doctype html><title>xhr-mime</title>");
  const got = await page.evaluate(async () => {
    const loadBlobType = (override?: string) =>
      new Promise<{ type: string; invalidInDoneThrew: boolean }>((resolve) => {
        const url = URL.createObjectURL(new Blob(["abc"]));
        const xhr = new XMLHttpRequest();
        xhr.open("GET", url);
        xhr.responseType = "blob";
        if (override !== undefined) xhr.overrideMimeType(override);
        xhr.onload = () => {
          let invalidInDoneThrew = false;
          try {
            Reflect.set(xhr, "responseType", "nosuchtype");
          } catch {
            invalidInDoneThrew = true;
          }
          resolve({ type: (xhr.response as Blob).type, invalidInDoneThrew });
        };
        xhr.send();
      });
    return {
      fallback: await loadBlobType(),
      upperParam: await loadBlobType("text/plain; charset=GBK"),
      invalidOverride: await loadBlobType("not a mime"),
    };
  });
  expect(got).toEqual({
    fallback: { type: "text/xml", invalidInDoneThrew: false },
    upperParam: { type: "text/plain;charset=GBK", invalidInDoneThrew: false },
    invalidOverride: { type: "application/octet-stream", invalidInDoneThrew: false },
  });
});

test("XHR document decodes HTML meta charset with header precedence", async ({ page }) => {
  const prefix = Array.from(
    new TextEncoder().encode("<!doctype html><meta charset=windows-1252><x>"),
  );
  const suffix = Array.from(new TextEncoder().encode("</x>"));
  const rawBytes = [...prefix, 0xe6, 0xa9, 0x9f, ...suffix];
  await setContent(
    page,
    `<!doctype html><script>window.htmlBytes = new Uint8Array(${JSON.stringify(rawBytes)});` +
      "</script>",
  );
  const got = await page.evaluate(async () => {
    const bytes = Reflect.get(window, "htmlBytes") as Uint8Array<ArrayBuffer>;
    const load = (mime: string) =>
      new Promise<{ text: string | null | undefined; charset: string | undefined }>((resolve) => {
        const url = URL.createObjectURL(new Blob([bytes], { type: mime }));
        const xhr = new XMLHttpRequest();
        xhr.responseType = "document";
        xhr.open("GET", url);
        xhr.onload = () => {
          const doc = xhr.responseXML;
          resolve({
            text: doc?.querySelector("x")?.textContent,
            charset: doc?.characterSet,
          });
        };
        xhr.send();
      });
    return {
      fromMeta: await load("text/html"),
      headerUtf8: await load("text/html;charset=utf-8"),
      headerWin1252: await load("text/html;charset=windows-1252"),
    };
  });
  expect(got).toEqual({
    fromMeta: { text: "\u00e6\u00a9\u0178", charset: "windows-1252" },
    headerUtf8: { text: "\u6a5f", charset: "UTF-8" },
    headerWin1252: { text: "\u00e6\u00a9\u0178", charset: "windows-1252" },
  });
});

test("FormData(form) skips datalist and sets empty file type", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><form>
      <datalist>
        <input type="text" name="in-datalist-text" value="bad">
        <input type="checkbox" name="in-datalist-check" checked>
      </datalist>
      <input type="file" name="empty-file">
      <input type="text" name="kept" value="ok">
    </form>`,
  );
  const got = await page.evaluate(() => {
    const form = document.querySelector("form")!;
    const fd = new FormData(form);
    const file = fd.get("empty-file") as File | null;
    return {
      hasDatalistText: fd.has("in-datalist-text"),
      hasDatalistCheck: fd.has("in-datalist-check"),
      kept: fd.get("kept"),
      isFile: file instanceof File,
      fileName: file?.name,
      fileSize: file?.size,
      fileType: file?.type,
    };
  });
  expect(got).toEqual({
    hasDatalistText: false,
    hasDatalistCheck: false,
    kept: "ok",
    isFile: true,
    fileName: "",
    fileSize: 0,
    fileType: "application/octet-stream",
  });
});
