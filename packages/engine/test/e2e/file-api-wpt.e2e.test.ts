// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// File API conformance: Blob/File construction, slice clamping, text() BOM, FileReader, XHR
// blob: URLs, and DedicatedWorker File API globals.

import { expect, test } from "./harness";

const PAGE = "https://ks.invalid/__fixtures/policy-doc.html";

test("Blob and File constructors, USVString surrogates, slice clamping, and text() BOM", async ({
  page,
}) => {
  await page.goto(PAGE, { waitUntil: "load" });
  const actual = await page.evaluate(async () => {
    const customIterable = {
      0: "PA",
      1: "SS",
      length: 2,
      [Symbol.iterator]: Array.prototype[Symbol.iterator],
    };
    const popArr: Array<{ toString(): string }> = [
      {
        toString() {
          popArr.pop();
          return "PASS";
        },
      },
      {
        toString() {
          throw new Error("should not be visited");
        },
      },
    ];
    const optionOrder: string[] = [];
    const blobWithOrder = new Blob(["ok"], {
      get type() {
        optionOrder.push("type");
        return "TEXT/PLAIN";
      },
      get endings() {
        optionOrder.push("endings");
        return "transparent";
      },
    });
    const fileOrder: string[] = [];
    const fileWithOrder = new File(["ok"], "a\uD800b", {
      get type() {
        fileOrder.push("type");
        return "TEXT/HTML";
      },
      get lastModified() {
        fileOrder.push("lastModified");
        return 1234.9;
      },
      get endings() {
        fileOrder.push("endings");
        return "transparent";
      },
    });

    const ab1 = new ArrayBuffer(4);
    structuredClone(ab1, { transfer: [ab1] });
    const ab2 = new ArrayBuffer(8);
    const view2 = new Uint8Array(ab2, 2, 4);
    structuredClone(ab2, { transfer: [ab2] });

    const sliceSource = new Blob(["abcd"]);
    const bomSingle = new Blob([new Uint8Array([0xef, 0xbb, 0xbf, 0x68, 0x69])]);
    const bomDouble = new Blob([
      new Uint8Array([0xef, 0xbb, 0xbf, 0xef, 0xbb, 0xbf, 0x68, 0x69]),
    ]);
    const surrogateBlob = new Blob(["abc\uDC00def\uD800ghi", "\u1F79"]);
    const makeBlob = (parts: object): Blob => Reflect.construct(Blob, [parts]);
    const nullSlice: Blob = Reflect.apply(sliceSource.slice, sliceSource, [0, 0, null]);

    return {
      customText: await makeBlob(customIterable).text(),
      stringObjText: await makeBlob(new String("abc")).text(),
      typedIterableText: await makeBlob(new Uint8Array([1, 2, 3])).text(),
      popText: await makeBlob(popArr).text(),
      optionOrder,
      blobType: blobWithOrder.type,
      fileOrder,
      fileName: fileWithOrder.name,
      fileLastModified: fileWithOrder.lastModified,
      fileType: fileWithOrder.type,
      detachedBlobSize: new Blob([ab1, view2]).size,
      detachedFileSize: new File([ab1, view2], "empty.bin").size,
      sliceEven0: await sliceSource.slice(0.5, 2.5).text(),
      sliceEven1: await sliceSource.slice(1.5, 3.5).text(),
      sliceNullType: nullSlice.type,
      bomSingle: await bomSingle.text(),
      bomDouble: await bomDouble.text(),
      surrogateText: await surrogateBlob.text(),
    };
  });

  expect(actual).toEqual({
    customText: "PASS",
    stringObjText: "abc",
    typedIterableText: "123",
    popText: "PASS",
    optionOrder: ["endings", "type"],
    blobType: "text/plain",
    fileOrder: ["endings", "lastModified", "type"],
    fileName: "a\uFFFDb",
    fileLastModified: 1234,
    fileType: "text/html",
    detachedBlobSize: 0,
    detachedFileSize: 0,
    sliceEven0: "ab",
    sliceEven1: "cd",
    sliceNullType: "null",
    bomSingle: "hi",
    bomDouble: "\uFEFFhi",
    surrogateText: "abc\uFFFDdef\uFFFDghi\u1F79",
  });
}, 60_000);

test("FileReader encoding detection, multiple reads, and empty-blob events", async ({ page }) => {
  await page.goto(PAGE, { waitUntil: "load" });
  const actual = await page.evaluate(async () => {
    const readText = (blob: Blob, encoding?: string) =>
      new Promise<string>((resolve, reject) => {
        const reader = new FileReader();
        reader.onload = () => resolve(String(reader.result));
        reader.onerror = () => reject(reader.error);
        if (encoding === undefined) reader.readAsText(blob);
        else reader.readAsText(blob, encoding);
      });

    const utf8Bom = new Blob([
      new Uint8Array([0xef, 0xbb, 0xbf, 0x68, 0x65, 0x6c, 0x6c, 0xc3, 0xb6]),
    ]);
    const utf16BeBom = new Blob([new Uint8Array([0xfe, 0xff, 0x00, 0x68, 0x00, 0x69])]);
    const utf16LeBom = new Blob([new Uint8Array([0xff, 0xfe, 0x68, 0x00, 0x69, 0x00])]);
    const charsetTypeBlob = new Blob([new Uint8Array([0x00, 0x6f, 0x00, 0x6b])], {
      type: "text/plain;charset=UTF-16BE",
    });

    const emptyEvents: string[] = [];
    await new Promise<void>((resolve) => {
      const reader = new FileReader();
      for (const type of ["loadstart", "progress", "load", "loadend"]) {
        reader.addEventListener(type, () => {
          emptyEvents.push(type);
          if (type === "loadend") resolve();
        });
      }
      reader.readAsText(new Blob([]));
    });

    let concurrentError = "";
    const busyReader = new FileReader();
    busyReader.readAsText(new Blob(["first"]));
    try {
      busyReader.readAsText(new Blob(["second"]));
    } catch (error) {
      concurrentError = (error as Error).name;
    }
    busyReader.abort();

    const abortRestartEvents: string[] = [];
    const abortRestartResult = await new Promise<string>((resolve) => {
      const reader = new FileReader();
      reader.addEventListener("abort", () => {
        abortRestartEvents.push("abort");
        reader.readAsText(new Blob(["restarted"]));
      });
      reader.addEventListener("loadend", () => {
        abortRestartEvents.push("loadend");
        resolve(String(reader.result));
      });
      reader.readAsText(new Blob(["initial"]));
      reader.abort();
    });

    const loadRestartEvents: string[] = [];
    const loadRestartResult = await new Promise<string>((resolve) => {
      const reader = new FileReader();
      let first = true;
      reader.addEventListener("load", () => {
        loadRestartEvents.push("load:" + String(reader.result));
        if (first) {
          first = false;
          reader.readAsText(new Blob(["second"]));
        }
      });
      reader.addEventListener("loadend", () => {
        loadRestartEvents.push("loadend");
        resolve(String(reader.result));
      });
      reader.readAsText(new Blob(["first"]));
    });

    const doneReader = new FileReader();
    await new Promise<void>((resolve) => {
      doneReader.onloadend = () => resolve();
      doneReader.readAsText(new Blob(["done"]));
    });
    const beforeAbortInDone = doneReader.result;
    doneReader.abort();
    const afterAbortInDone = doneReader.result;

    return {
      utf8Bom: await readText(utf8Bom),
      utf16BeBom: await readText(utf16BeBom, "utf-8"),
      utf16LeBom: await readText(utf16LeBom, "utf-8"),
      charsetType: await readText(charsetTypeBlob),
      explicitUtf16: await readText(new Blob(["TEST"]), "UTF-16"),
      emptyEvents,
      concurrentError,
      abortRestartEvents,
      abortRestartResult,
      loadRestartEvents,
      loadRestartResult,
      beforeAbortInDone,
      afterAbortInDone,
    };
  });

  expect(actual).toEqual({
    utf8Bom: "hellö",
    utf16BeBom: "hi",
    utf16LeBom: "hi",
    charsetType: "ok",
    explicitUtf16: "\u4554\u5453",
    emptyEvents: ["loadstart", "load", "loadend"],
    concurrentError: "InvalidStateError",
    abortRestartEvents: ["abort", "loadend"],
    abortRestartResult: "restarted",
    loadRestartEvents: ["load:first", "load:second", "loadend"],
    loadRestartResult: "second",
    beforeAbortInDone: "done",
    afterAbortInDone: null,
  });
}, 60_000);

test("XMLHttpRequest snapshots blob: URLs at open() and strips fragments", async ({ page }) => {
  await page.goto(PAGE, { waitUntil: "load" });
  const actual = await page.evaluate(async () => {
    const runXhr = (
      method: string,
      url: string,
      betweenOpenAndSend?: () => void,
    ): Promise<{ status: number; text: string; contentType: string | null; responseURL: string }> =>
      new Promise((resolve) => {
        const xhr = new XMLHttpRequest();
        xhr.open(method, url);
        betweenOpenAndSend?.();
        xhr.onloadend = () =>
          resolve({
            status: xhr.status,
            text: xhr.responseText,
            contentType: xhr.getResponseHeader("Content-Type"),
            responseURL: xhr.responseURL,
          });
        xhr.send();
      });

    const blob = new Blob(["blob payload"], { type: "image/png" });
    const url = URL.createObjectURL(blob);
    const fragmentResult = await runXhr("GET", url + "#frag");
    URL.revokeObjectURL(url + "#frag");
    const afterFragmentRevoke = await runXhr("GET", url);
    const postResult = await runXhr("POST", url);
    const queryResult = await runXhr("GET", url + "?x=1");
    const revokedAfterOpen = await runXhr("GET", url, () => URL.revokeObjectURL(url));
    const revokedBeforeOpen = await runXhr("GET", url);

    return {
      fragmentStatus: fragmentResult.status,
      fragmentText: fragmentResult.text,
      fragmentType: fragmentResult.contentType,
      fragmentUrlMatches: fragmentResult.responseURL === url,
      afterFragmentRevokeStatus: afterFragmentRevoke.status,
      postStatus: postResult.status,
      queryStatus: queryResult.status,
      revokedAfterOpenStatus: revokedAfterOpen.status,
      revokedAfterOpenText: revokedAfterOpen.text,
      revokedBeforeOpenStatus: revokedBeforeOpen.status,
    };
  });

  expect(actual).toEqual({
    fragmentStatus: 200,
    fragmentText: "blob payload",
    fragmentType: "image/png",
    fragmentUrlMatches: true,
    afterFragmentRevokeStatus: 200,
    postStatus: 0,
    queryStatus: 0,
    revokedAfterOpenStatus: 200,
    revokedAfterOpenText: "blob payload",
    revokedBeforeOpenStatus: 0,
  });
}, 60_000);

test("DedicatedWorker exposes FileReader, Blob/File shims, and blob: URLs", async ({ page }) => {
  await page.goto(PAGE, { waitUntil: "load" });
  const actual = await page.evaluate(async () => {
    const source = `
      self.onmessage = async function () {
        const bomBlob = new Blob([new Uint8Array([0xef, 0xbb, 0xbf, 0x77, 0x6f, 0x72, 0x6b])]);
        const url = URL.createObjectURL(bomBlob);
        const fetched = await (await fetch(url)).text();
        URL.revokeObjectURL(url);

        const emptyEvents = [];
        await new Promise((resolve) => {
          const reader = new FileReader();
          for (const type of ["loadstart", "progress", "load", "loadend"]) {
            reader.addEventListener(type, () => {
              emptyEvents.push(type);
              if (type === "loadend") resolve();
            });
          }
          reader.readAsText(new Blob([]));
        });

        const readResult = await new Promise((resolve) => {
          const reader = new FileReader();
          reader.onload = () => resolve(reader.result);
          reader.readAsText(new Blob([new Uint8Array([0xfe, 0xff, 0x00, 0x6f, 0x00, 0x6b])]));
        });

        postMessage({
          origin: self.origin,
          urlStartsWithOrigin: url.startsWith("blob:" + self.origin + "/"),
          bomText: await bomBlob.text(),
          fetched,
          emptyEvents,
          readResult,
          surrogate: await new Blob(["x\\uD800y"]).text(),
        });
      };
    `;
    const workerUrl = URL.createObjectURL(new Blob([source], { type: "text/javascript" }));
    const worker = new Worker(workerUrl);
    const result = await new Promise<unknown>((resolve) => {
      worker.onmessage = (e) => resolve(e.data);
      worker.postMessage("go");
    });
    worker.terminate();
    URL.revokeObjectURL(workerUrl);
    return result;
  });

  expect(actual).toEqual({
    origin: "https://ks.invalid",
    urlStartsWithOrigin: true,
    bomText: "work",
    fetched: "work",
    emptyEvents: ["loadstart", "load", "loadend"],
    readResult: "ok",
    surrogate: "x\uFFFDy",
  });
}, 60_000);
