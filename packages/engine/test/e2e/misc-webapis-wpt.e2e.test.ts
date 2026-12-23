// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Hermetic e2e coverage for worker Blob/File MIME serialization, UserActivation,
// CloseWatcher, HTMLDialogElement closedBy/Escape integration, and focused OOPIF routing.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

interface UserActivationLike {
  readonly hasBeenActive: boolean;
  readonly isActive: boolean;
}

interface CloseWatcherLike extends EventTarget {
  oncancel: ((event: Event) => void) | null;
  onclose: ((event: Event) => void) | null;
  requestClose(): void;
  close(): void;
  destroy(): void;
}

type CloseWatcherCtor = new (options?: { signal?: AbortSignal }) => CloseWatcherLike;
type NavWithActivation = Navigator & { userActivation: UserActivationLike };
type DialogWithClosedBy = HTMLDialogElement & {
  closedBy: string;
  requestClose(returnValue?: string): void;
};

test("dedicated worker retains Request/Response blob MIME serialization", async ({ page }) => {
  await setContent(page, "<p>worker mime</p>");
  const report = await page.evaluate(async () => {
    const source = `
      self.onmessage = async function () {
        const headers = { "content-type": "TEXT/HTML;CHARSET=GBK" };
        const reqBlob = await new Request("https://example.test/", {
          method: "POST",
          headers,
          body: "hello",
        }).blob();
        const resBlob = await new Response("hello", { headers }).blob();
        postMessage({
          reqBlobType: reqBlob.type,
          resBlobType: resBlob.type,
          blobNormalized: new Blob([], { type: "TEXT/PLAIN;CHARSET=UTF-8" }).type,
          blobNonAscii: new Blob([], { type: "text/\\u00e5" }).type,
          fileNormalized: new File([], "a.txt", { type: "TEXT/HTML;CHARSET=GBK" }).type,
        });
      };
    `;
    const url = URL.createObjectURL(new Blob([source], { type: "text/javascript" }));
    const worker = new Worker(url);
    const result = await new Promise<unknown>((resolve) => {
      worker.onmessage = (e) => resolve(e.data);
      worker.postMessage("go");
    });
    worker.terminate();
    return result;
  });

  expect(report).toEqual({
    reqBlobType: "text/html;charset=GBK",
    resBlobType: "text/html;charset=GBK",
    blobNormalized: "text/plain;charset=utf-8",
    blobNonAscii: "",
    fileNormalized: "text/html;charset=gbk",
  });
}, 60_000);

test("UserActivation reflects trusted mouse and non-Escape key input", async ({
  page,
  cdpSession,
}) => {
  await setContent(page, '<button id="btn" style="width:100px;height:40px">Click</button>');

  const initial = await page.evaluate(() => {
    const uaCtor = Reflect.get(globalThis, "UserActivation") as new () => object;
    const nav = navigator as NavWithActivation;
    let ctorError = "";
    try {
      Reflect.construct(uaCtor, []);
    } catch (err) {
      ctorError = (err as Error).name;
    }
    return {
      ctorError,
      isInstance: nav.userActivation instanceof uaCtor,
      hasOwn: Object.prototype.hasOwnProperty.call(navigator, "userActivation"),
      hasProtoGetter:
        typeof Object.getOwnPropertyDescriptor(Navigator.prototype, "userActivation")?.get ===
        "function",
      hasBeenActive: nav.userActivation.hasBeenActive,
      isActive: nav.userActivation.isActive,
    };
  });

  expect(initial).toEqual({
    ctorError: "TypeError",
    isInstance: true,
    hasOwn: false,
    hasProtoGetter: true,
    hasBeenActive: false,
    isActive: false,
  });

  await cdpSession.send("Input.dispatchKeyEvent", {
    type: "keyDown",
    key: "Escape",
    code: "Escape",
  });
  await cdpSession.send("Input.dispatchKeyEvent", {
    type: "keyUp",
    key: "Escape",
    code: "Escape",
  });

  const afterEscape = await page.evaluate(() => {
    const nav = navigator as NavWithActivation;
    return {
      hasBeenActive: nav.userActivation.hasBeenActive,
      isActive: nav.userActivation.isActive,
    };
  });
  expect(afterEscape).toEqual({ hasBeenActive: false, isActive: false });

  await cdpSession.send("Input.dispatchKeyEvent", {
    type: "keyDown",
    key: "a",
    code: "KeyA",
    text: "a",
  });
  await cdpSession.send("Input.dispatchKeyEvent", {
    type: "keyUp",
    key: "a",
    code: "KeyA",
  });

  const afterKey = await page.evaluate(() => {
    const nav = navigator as NavWithActivation;
    return {
      hasBeenActive: nav.userActivation.hasBeenActive,
      isActive: nav.userActivation.isActive,
    };
  });
  expect(afterKey).toEqual({ hasBeenActive: true, isActive: true });
}, 60_000);

test("CloseWatcher supports lifecycle, AbortSignal, grouping, and activation gating", async ({
  page,
  cdpSession,
}) => {
  await setContent(page, '<button id="bless">Bless</button>');

  const programmatic = await page.evaluate(() => {
    const CloseWatcherCtor = Reflect.get(globalThis, "CloseWatcher") as CloseWatcherCtor;
    const events: string[] = [];
    const w1 = new CloseWatcherCtor();
    w1.oncancel = (e) => {
      events.push(`w1:cancel:${e.cancelable}`);
      e.preventDefault();
    };
    w1.onclose = () => events.push("w1:close");
    w1.requestClose();
    w1.close();

    const ac = new AbortController();
    const w2 = new CloseWatcherCtor({ signal: ac.signal });
    w2.onclose = () => events.push("w2:close");
    ac.abort();
    w2.close();

    const w3 = new CloseWatcherCtor({ signal: AbortSignal.abort() });
    w3.oncancel = () => events.push("w3:cancel");
    w3.onclose = () => events.push("w3:close");
    w3.requestClose();

    const w4 = new CloseWatcherCtor();
    w4.onclose = () => events.push("w4:close");
    w4.destroy();
    w4.close();

    return {
      isEventTarget: w1 instanceof EventTarget,
      events,
    };
  });

  expect(programmatic).toEqual({
    isEventTarget: true,
    events: ["w1:cancel:true", "w1:close"],
  });

  await page.evaluate(() => {
    const CloseWatcherCtor = Reflect.get(globalThis, "CloseWatcher") as CloseWatcherCtor;
    const log: string[] = [];
    (globalThis as { __cwLog?: string[] }).__cwLog = log;
    const w = new CloseWatcherCtor();
    w.addEventListener("cancel", (e) => {
      log.push(`unblessed:cancel:${e.cancelable}`);
      e.preventDefault();
    });
    w.addEventListener("close", () => log.push("unblessed:close"));
  });

  await cdpSession.send("Input.dispatchKeyEvent", {
    type: "keyDown",
    key: "Escape",
    code: "Escape",
  });
  await cdpSession.send("Input.dispatchKeyEvent", {
    type: "keyUp",
    key: "Escape",
    code: "Escape",
  });

  expect(await page.evaluate(() => (globalThis as { __cwLog?: string[] }).__cwLog)).toEqual([
    "unblessed:cancel:false",
    "unblessed:close",
  ]);

  await page.evaluate(() => {
    const CloseWatcherCtor = Reflect.get(globalThis, "CloseWatcher") as CloseWatcherCtor;
    const log: string[] = [];
    (globalThis as { __cwLog?: string[] }).__cwLog = log;
    const w = new CloseWatcherCtor();
    w.addEventListener("cancel", (e) => {
      log.push(`blessed:cancel:${e.cancelable}`);
      e.preventDefault();
    });
    w.addEventListener("close", () => log.push("blessed:close"));
  });

  await cdpSession.send("Input.dispatchKeyEvent", {
    type: "keyDown",
    key: "a",
    code: "KeyA",
  });
  await cdpSession.send("Input.dispatchKeyEvent", {
    type: "keyUp",
    key: "a",
    code: "KeyA",
  });

  await cdpSession.send("Input.dispatchKeyEvent", {
    type: "keyDown",
    key: "Escape",
    code: "Escape",
  });
  await cdpSession.send("Input.dispatchKeyEvent", {
    type: "keyUp",
    key: "Escape",
    code: "Escape",
  });

  expect(await page.evaluate(() => (globalThis as { __cwLog?: string[] }).__cwLog)).toEqual([
    "blessed:cancel:true",
  ]);

  await cdpSession.send("Input.dispatchKeyEvent", {
    type: "keyDown",
    key: "Escape",
    code: "Escape",
  });
  await cdpSession.send("Input.dispatchKeyEvent", {
    type: "keyUp",
    key: "Escape",
    code: "Escape",
  });

  expect(await page.evaluate(() => (globalThis as { __cwLog?: string[] }).__cwLog)).toEqual([
    "blessed:cancel:true",
    "blessed:cancel:false",
    "blessed:close",
  ]);
}, 60_000);

test("HTMLDialogElement closedBy reflects state and gates Escape close requests", async ({
  page,
  cdpSession,
}) => {
  await setContent(
    page,
    `<!doctype html><body>
      <dialog id="autoDialog"></dialog>
      <dialog id="noneDialog" closedby="none"></dialog>
      <dialog id="anyDialog" closedby="AnY"></dialog>
    </body>`,
  );

  const states = await page.evaluate(() => {
    const autoDialog = document.getElementById("autoDialog") as DialogWithClosedBy;
    const noneDialog = document.getElementById("noneDialog") as DialogWithClosedBy;
    const anyDialog = document.getElementById("anyDialog") as DialogWithClosedBy;
    const closedAuto = autoDialog.closedBy;
    autoDialog.show();
    const modelessAuto = autoDialog.closedBy;
    autoDialog.close();
    autoDialog.showModal();
    const modalAuto = autoDialog.closedBy;
    return {
      closedAuto,
      modelessAuto,
      modalAuto,
      noneState: noneDialog.closedBy,
      anyState: anyDialog.closedBy,
    };
  });

  expect(states).toEqual({
    closedAuto: "none",
    modelessAuto: "none",
    modalAuto: "closerequest",
    noneState: "none",
    anyState: "any",
  });

  await cdpSession.send("Input.dispatchKeyEvent", {
    type: "keyDown",
    key: "Escape",
    code: "Escape",
  });
  await cdpSession.send("Input.dispatchKeyEvent", {
    type: "keyUp",
    key: "Escape",
    code: "Escape",
  });

  expect(
    await page.evaluate(() => (document.getElementById("autoDialog") as HTMLDialogElement).open),
  ).toBe(false);

  await page.evaluate(() => {
    const noneDialog = document.getElementById("noneDialog") as HTMLDialogElement;
    noneDialog.showModal();
  });

  await cdpSession.send("Input.dispatchKeyEvent", {
    type: "keyDown",
    key: "Escape",
    code: "Escape",
  });
  await cdpSession.send("Input.dispatchKeyEvent", {
    type: "keyUp",
    key: "Escape",
    code: "Escape",
  });

  const noneCheck = await page.evaluate(() => {
    const noneDialog = document.getElementById("noneDialog") as DialogWithClosedBy;
    const stillOpenAfterEsc = noneDialog.open;
    noneDialog.requestClose("via-request");
    return {
      stillOpenAfterEsc,
      openAfterRequestClose: noneDialog.open,
      returnValue: noneDialog.returnValue,
    };
  });

  expect(noneCheck).toEqual({
    stillOpenAfterEsc: true,
    openAfterRequestClose: false,
    returnValue: "via-request",
  });
}, 60_000);

test("focused same-origin OOPIF gets Escape and shares activation for dialog close", async ({
  page,
  cdpSession,
}) => {
  const childContexts = new Map<string, number>();
  cdpSession.on("Runtime.executionContextCreated", (params) => {
    const ctx = params.context as { id: number; auxData?: { frameId?: string } };
    if (typeof ctx.auxData?.frameId === "string") {
      childContexts.set(ctx.auxData.frameId, ctx.id);
    }
  });
  await cdpSession.send("Page.enable");
  await cdpSession.send("Runtime.enable");

  await page.goto(
    "https://ks.invalid/__fixtures/sandbox-host.html?src=/__fixtures/sandbox-child.html",
    { waitUntil: "load", timeout: 30_000 },
  );

  let childContextId = 0;
  for (let i = 0; i < 120 && childContextId === 0; i++) {
    const tree = (await cdpSession.send("Page.getFrameTree")) as {
      frameTree: { childFrames?: Array<{ frame: { id: string } }> };
    };
    const childId = tree.frameTree.childFrames?.[0]?.frame.id ?? "";
    const ctxId = childId ? childContexts.get(childId) : undefined;
    if (typeof ctxId === "number") {
      childContextId = ctxId;
      break;
    }
    await new Promise((r) => setTimeout(r, 100));
  }
  expect(childContextId).toBeGreaterThan(0);

  const evalChild = async (expression: string): Promise<unknown> => {
    const reply = (await cdpSession.send("Runtime.evaluate", {
      expression,
      contextId: childContextId,
      returnByValue: true,
      awaitPromise: true,
    })) as { result: { value?: unknown } };
    return reply.result.value;
  };

  await evalChild(`(() => {
    const d = document.createElement("dialog");
    d.id = "oopif-dialog";
    document.body.appendChild(d);
    const cancels = [];
    d.addEventListener("cancel", (e) => {
      cancels.push(e.cancelable);
      e.preventDefault();
    });
    d.showModal();
    globalThis.__dialogState = () => ({
      open: d.open,
      cancels: cancels.slice(),
      active: navigator.userActivation.isActive,
    });
  })()`);

  // Click in parent to grant user activation, then focus iframe and press Escape twice.
  await cdpSession.send("Input.dispatchMouseEvent", {
    type: "mousePressed",
    x: 10,
    y: 10,
    button: "left",
    clickCount: 1,
  });
  await cdpSession.send("Input.dispatchMouseEvent", {
    type: "mouseReleased",
    x: 10,
    y: 10,
    button: "left",
    clickCount: 1,
  });

  await page.evaluate(() => {
    (document.getElementById("f") as HTMLIFrameElement).focus();
  });

  await cdpSession.send("Input.dispatchKeyEvent", {
    type: "keyDown",
    key: "Escape",
    code: "Escape",
  });
  await cdpSession.send("Input.dispatchKeyEvent", {
    type: "keyUp",
    key: "Escape",
    code: "Escape",
  });

  expect(await evalChild("globalThis.__dialogState()")).toEqual({
    open: true,
    cancels: [true],
    active: true,
  });

  await cdpSession.send("Input.dispatchKeyEvent", {
    type: "keyDown",
    key: "Escape",
    code: "Escape",
  });
  await cdpSession.send("Input.dispatchKeyEvent", {
    type: "keyUp",
    key: "Escape",
    code: "Escape",
  });

  expect(await evalChild("globalThis.__dialogState()")).toEqual({
    open: false,
    cancels: [true, false],
    active: true,
  });
}, 60_000);
