// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Wave 7 Core DOM fixes: elementsFromPoint slot fallback hits, isConnected through
// a host iframe, textContent replace-all mutations, and createCDATASection in HTML.
// https://dom.spec.whatwg.org/#dom-node-textcontent
// https://dom.spec.whatwg.org/#dom-document-createcdatasection

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("elementsFromPoint keeps a slot that is the hit target for its fallback text", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><style>
       body { margin: 0 }
       #host { position: absolute; left: 0; top: 0; width: 100px; height: 40px }
       #light { display: block; width: 100px; height: 40px }
     </style><div id="host"></div>`,
  );

  const result = await page.evaluate(() => {
    const host = document.getElementById("host")!;
    const root = host.attachShadow({ mode: "open" });
    root.innerHTML = '<div id="wrap"><slot id="slot">fallback</slot></div>';
    const label = (element: Element): string => element.id || element.tagName.toLowerCase();

    const fallback = {
      slotDisplay: getComputedStyle(root.getElementById("slot")!).display,
      shadowList: root.elementsFromPoint(5, 5).map(label),
      documentList: document.elementsFromPoint(5, 5).map(label),
    };

    // Negative control: a slot that receives a light child is display:contents at
    // hops > 0, so CSSOM View still omits it from the shadow root's list.
    root.innerHTML = '<slot id="slot"></slot>';
    host.innerHTML = '<span id="light">x</span>';
    const slotted = {
      shadowList: root.elementsFromPoint(5, 5).map(label),
      documentList: document.elementsFromPoint(5, 5).map(label),
    };

    return { fallback, slotted };
  });

  expect(result).toEqual({
    fallback: {
      slotDisplay: "contents",
      shadowList: ["slot", "wrap", "host", "body", "html"],
      documentList: ["host", "body", "html"],
    },
    slotted: {
      shadowList: ["light", "host", "body", "html"],
      documentList: ["light", "host", "body", "html"],
    },
  });
});

test("isConnected follows a host iframe", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const result = await page.evaluate(async () => {
    const loadFrame = (frame: HTMLIFrameElement): Promise<void> =>
      new Promise((resolve) => {
        frame.addEventListener("load", () => resolve(), { once: true });
        frame.src = "data:text/html,<body></body>";
        document.body.appendChild(frame);
      });

    const frame = document.createElement("iframe");
    await loadFrame(frame);
    const frameDocument = frame.contentDocument!;

    const detached = frameDocument.createElement("div");
    const parsedChild = frameDocument.createElement("div");
    frameDocument.body.appendChild(parsedChild);
    // A live wrapper adopted into the parsed frame document walks to its document
    // through the parsed parent, not through the page's wasm parent chain.
    const adoptedChild = document.createElement("div");
    frameDocument.body.appendChild(adoptedChild);

    const before = {
      detached: detached.isConnected,
      parsedChild: parsedChild.isConnected,
      adoptedChild: adoptedChild.isConnected,
      frameDocument: frameDocument.isConnected,
    };

    frame.remove();
    const after = {
      parsedChild: parsedChild.isConnected,
      adoptedChild: adoptedChild.isConnected,
      frameDocument: frameDocument.isConnected,
    };

    // Negative control: a created document is still a document, so its nodes stay
    // connected even without a browsing context.
    const created = document.implementation.createHTMLDocument("t");
    const createdChild = created.createElement("div");
    created.body.appendChild(createdChild);

    return {
      before,
      after,
      created: { document: created.isConnected, child: createdChild.isConnected },
    };
  });

  expect(result).toEqual({
    before: {
      detached: false,
      parsedChild: true,
      adoptedChild: true,
      frameDocument: true,
    },
    after: {
      parsedChild: false,
      adoptedChild: false,
      frameDocument: false,
    },
    created: { document: true, child: true },
  });
});

test("textContent replace-all records childList mutations for live and parsed elements", async ({
  page,
}) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const result = await page.evaluate(async () => {
    const flushMutations = async (): Promise<void> => {
      await new Promise<void>((resolve) => setTimeout(resolve, 0));
    };
    interface NodeSummary {
      type: number;
      data: string | null;
    }
    const summarize = (records: MutationRecord[]) =>
      records.map((record) => ({
        removed: Array.from(record.removedNodes).map((node) => ({
          type: node.nodeType,
          data: Reflect.get(node, "data") ?? null,
        })) as NodeSummary[],
        added: Array.from(record.addedNodes).map((node) => ({
          type: node.nodeType,
          data: Reflect.get(node, "data") ?? null,
        })) as NodeSummary[],
      }));

    // Live element: the first set adds one Text node.
    const live = document.createElement("div");
    const liveRecords: MutationRecord[] = [];
    const liveObserver = new MutationObserver((records) => liveRecords.push(...records));
    liveObserver.observe(live, { childList: true });
    live.textContent = "foo";
    await flushMutations();
    liveObserver.disconnect();

    // Parsed XML element: setting the same value still replaces the CDATA child
    // with a Text node and emits one childList record.
    const xml = new DOMParser().parseFromString("<root></root>", "text/xml");
    const parsed = xml.createElement("somelement");
    parsed.appendChild(xml.createCDATASection("foo"));
    const parsedRecords: MutationRecord[] = [];
    const parsedObserver = new MutationObserver((records) => parsedRecords.push(...records));
    parsedObserver.observe(parsed, { childList: true });
    parsed.textContent = "foo";
    await flushMutations();
    parsedObserver.disconnect();

    // Negative control: replacing an already-empty child list emits no record.
    const empty = xml.createElement("empty");
    let emptyRecords = 0;
    const emptyObserver = new MutationObserver((records) => {
      emptyRecords += records.length;
    });
    emptyObserver.observe(empty, { childList: true });
    empty.textContent = "";
    await flushMutations();
    emptyObserver.disconnect();

    return {
      live: summarize(liveRecords),
      parsed: summarize(parsedRecords),
      parsedText: parsed.textContent,
      emptyRecords,
    };
  });

  expect(result).toEqual({
    live: [{ removed: [], added: [{ type: 3, data: "foo" }] }],
    parsed: [
      {
        removed: [{ type: 4, data: "foo" }],
        added: [{ type: 3, data: "foo" }],
      },
    ],
    parsedText: "foo",
    emptyRecords: 0,
  });
});

test("createCDATASection throws NotSupportedError in an HTML document", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const result = await page.evaluate(() => {
    const errorName = (fn: () => unknown): string | null => {
      try {
        fn();
        return null;
      } catch (error) {
        return (error as Error).name;
      }
    };
    const xml = new DOMParser().parseFromString("<root/>", "text/xml");
    return {
      live: errorName(() => document.createCDATASection("x")),
      // Negative control: an XML document still creates a CDATA section.
      xmlNodeType: xml.createCDATASection("x").nodeType,
    };
  });

  expect(result).toEqual({
    live: "NotSupportedError",
    xmlNodeType: 4,
  });
});
