// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// XMLHttpRequest, XMLHttpRequestEventTarget and XMLHttpRequestUpload are a real inheritance
// chain, and the IDL attributes are prototype accessors. Upload progress libraries install
// listeners on xhr.upload and read readyState/status from the prototype.

import { expect, test } from "./harness";
import { setContent } from "./set-content";

declare global {
  interface Window {
    __ksXhr?: {
      isXhr: boolean;
      isEventTarget: boolean;
      isUpload: boolean;
      xhrTag: string;
      uploadTag: string;
      uploadIsUpload: boolean;
      uploadIsEventTarget: boolean;
      parentIsEventTarget: boolean;
      accessors: string[];
      eventTargetHandlers: string[];
      readyStateHandler: boolean;
      openLength: number;
      sendLength: number;
      constructorLength: number;
      doneConstant: number;
      doneDescriptor: { writable: boolean; enumerable: boolean; configurable: boolean } | null;
    };
  }
}

const XHR_ACCESSORS = [
  "readyState",
  "status",
  "statusText",
  "responseURL",
  "timeout",
  "withCredentials",
  "upload",
  "responseType",
  "response",
  "responseText",
  "responseXML",
];
const XHR_EVENT_TARGET_HANDLERS = [
  "onloadstart",
  "onprogress",
  "onabort",
  "onerror",
  "onload",
  "ontimeout",
  "onloadend",
];

test("XMLHttpRequest has the IDL inheritance chain and prototype accessors", async ({ page }) => {
  await setContent(page, "<p>xhr</p>");
  const result = await page.evaluate(
    ({ accessors, handlers }) => {
      const xhr = new XMLHttpRequest();
      return {
        isXhr: xhr instanceof XMLHttpRequest,
        isEventTarget: xhr instanceof XMLHttpRequestEventTarget,
        isUpload: xhr instanceof XMLHttpRequestUpload,
        xhrTag: Object.prototype.toString.call(xhr),
        uploadTag: Object.prototype.toString.call(xhr.upload),
        uploadIsUpload: xhr.upload instanceof XMLHttpRequestUpload,
        uploadIsEventTarget: xhr.upload instanceof XMLHttpRequestEventTarget,
        parentIsEventTarget:
          Object.getPrototypeOf(XMLHttpRequestEventTarget.prototype) === EventTarget.prototype,
        accessors: accessors.filter((name) => {
          const descriptor = Object.getOwnPropertyDescriptor(XMLHttpRequest.prototype, name);
          return !!descriptor && (!!descriptor.get || !!descriptor.set);
        }),
        eventTargetHandlers: handlers.filter(
          (name) =>
            Object.getOwnPropertyDescriptor(XMLHttpRequestEventTarget.prototype, name) !==
            undefined,
        ),
        readyStateHandler:
          Object.getOwnPropertyDescriptor(XMLHttpRequest.prototype, "onreadystatechange") !==
          undefined,
        openLength: XMLHttpRequest.prototype.open.length,
        sendLength: XMLHttpRequest.prototype.send.length,
        constructorLength: XMLHttpRequest.length,
        doneConstant: XMLHttpRequest.DONE,
      };
    },
    { accessors: XHR_ACCESSORS, handlers: XHR_EVENT_TARGET_HANDLERS },
  );
  expect(result).toEqual({
    isXhr: true,
    isEventTarget: true,
    isUpload: false,
    xhrTag: "[object XMLHttpRequest]",
    uploadTag: "[object XMLHttpRequestUpload]",
    uploadIsUpload: true,
    uploadIsEventTarget: true,
    parentIsEventTarget: true,
    accessors: XHR_ACCESSORS,
    eventTargetHandlers: XHR_EVENT_TARGET_HANDLERS,
    readyStateHandler: true,
    openLength: 2,
    sendLength: 0,
    constructorLength: 0,
    doneConstant: 4,
  });
});

test("timeout and withCredentials setters follow the IDL", async ({ page }) => {
  await setContent(page, "<p>xhr</p>");
  const result = await page.evaluate(() => {
    const xhr = new XMLHttpRequest();
    xhr.timeout = -1;
    const wrappedTimeout = xhr.timeout;
    xhr.timeout = 250;
    const timeout = xhr.timeout;
    xhr.withCredentials = true;
    const credentials = xhr.withCredentials;
    xhr.open("GET", "http://example.com/");
    const readyState = xhr.readyState;
    xhr.send();
    let sendCredentialsError = "";
    try {
      xhr.withCredentials = false;
    } catch (error) {
      sendCredentialsError = (error as Error).name;
    }
    xhr.abort();
    return { wrappedTimeout, timeout, credentials, readyState, sendCredentialsError };
  });
  expect(result).toEqual({
    wrappedTimeout: 4294967295,
    timeout: 250,
    credentials: true,
    readyState: 1,
    sendCredentialsError: "InvalidStateError",
  });
});

// Negative control: the refactor keeps the blob: path working, so the accessors read real state.
test("a blob: request still reports status and responseText", async ({ page }) => {
  await setContent(page, "<p>xhr</p>");
  const result = await page.evaluate(async () => {
    const url = URL.createObjectURL(new Blob(["hello"], { type: "text/plain" }));
    const xhr = new XMLHttpRequest();
    const states: number[] = [];
    xhr.onreadystatechange = () => states.push(xhr.readyState);
    const loaded = new Promise((resolve) => {
      xhr.onload = () => resolve("load");
      xhr.onerror = () => resolve("error");
    });
    xhr.open("GET", url);
    xhr.send();
    const outcome = await loaded;
    const out = {
      outcome,
      status: xhr.status,
      statusText: xhr.statusText,
      responseURL: xhr.responseURL,
      responseText: xhr.responseText,
      readyState: xhr.readyState,
      states,
    };
    URL.revokeObjectURL(url);
    return out;
  });
  expect(result).toMatchObject({
    outcome: "load",
    status: 200,
    statusText: "OK",
    responseText: "hello",
    readyState: 4,
  });
  expect(result.states).toContain(4);
});

test("a page script sees the same XMLHttpRequest chain", async ({ page }) => {
  await setContent(
    page,
    `<script>
      const xhr = new XMLHttpRequest();
      const done = Object.getOwnPropertyDescriptor(XMLHttpRequest, "DONE");
      window.__ksXhr = {
        isXhr: xhr instanceof XMLHttpRequest,
        isEventTarget: xhr instanceof XMLHttpRequestEventTarget,
        isUpload: xhr instanceof XMLHttpRequestUpload,
        xhrTag: Object.prototype.toString.call(xhr),
        uploadTag: Object.prototype.toString.call(xhr.upload),
        uploadIsUpload: xhr.upload instanceof XMLHttpRequestUpload,
        uploadIsEventTarget: xhr.upload instanceof XMLHttpRequestEventTarget,
        parentIsEventTarget:
          Object.getPrototypeOf(XMLHttpRequestEventTarget.prototype) === EventTarget.prototype,
        accessors: ["readyState", "status", "upload", "responseText"].filter((name) => {
          const descriptor = Object.getOwnPropertyDescriptor(XMLHttpRequest.prototype, name);
          return !!descriptor && !!descriptor.get;
        }),
        eventTargetHandlers: ["onload", "onerror", "onprogress"].filter(
          (name) =>
            Object.getOwnPropertyDescriptor(XMLHttpRequestEventTarget.prototype, name) !== undefined,
        ),
        readyStateHandler:
          Object.getOwnPropertyDescriptor(XMLHttpRequest.prototype, "onreadystatechange") !==
          undefined,
        openLength: XMLHttpRequest.prototype.open.length,
        sendLength: XMLHttpRequest.prototype.send.length,
        constructorLength: XMLHttpRequest.length,
        doneConstant: XMLHttpRequest.DONE,
        doneDescriptor: {
          writable: done.writable,
          enumerable: done.enumerable,
          configurable: done.configurable,
        },
      };
    </script>`,
    { waitUntil: "domcontentloaded" },
  );
  const result = await page.evaluate(() => window.__ksXhr);
  expect(result).toEqual({
    isXhr: true,
    isEventTarget: true,
    isUpload: false,
    xhrTag: "[object XMLHttpRequest]",
    uploadTag: "[object XMLHttpRequestUpload]",
    uploadIsUpload: true,
    uploadIsEventTarget: true,
    parentIsEventTarget: true,
    accessors: ["readyState", "status", "upload", "responseText"],
    eventTargetHandlers: ["onload", "onerror", "onprogress"],
    readyStateHandler: true,
    openLength: 2,
    sendLength: 0,
    constructorLength: 0,
    doneConstant: 4,
    doneDescriptor: { writable: false, enumerable: true, configurable: false },
  });
});
