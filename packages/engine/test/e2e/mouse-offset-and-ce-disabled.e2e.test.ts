// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// CSSOM View §8: offsetX/offsetY are relative to the padding edge of the target's first CSS
// layout box while the event is being dispatched, and equal pageX/pageY otherwise.
// https://drafts.csswg.org/cssom-view/#dom-mouseevent-offsetx

// HTML §4.13.3: CustomElementRegistry.define() snapshots disabledFeatures and options.extends.
// https://html.spec.whatwg.org/multipage/custom-elements.html#dom-customelementregistry-define
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("offsetX/offsetY use pageX/pageY until dispatch and the padding edge during it", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><style>
       body { margin: 0 }
       #block { position: absolute; left: 41px; top: 28px; width: 120px; height: 60px;
                border-left: 4px solid #000; border-top: 2px solid #000 }
     </style>
     <div id="block"></div>`,
  );

  const report = (await page.evaluate(() => {
    const block = document.getElementById("block")!;
    const rect = block.getBoundingClientRect();
    const undispatched = new MouseEvent("mousedown", { clientX: 51, clientY: 37 });

    const seen: Array<[number, number]> = [];
    block.addEventListener("mousedown", (event) => {
      seen.push([event.offsetX, event.offsetY]);
    });
    const dispatched = new MouseEvent("mousedown", { clientX: 51, clientY: 37 });
    block.dispatchEvent(dispatched);

    return {
      undispatched: [undispatched.offsetX, undispatched.offsetY],
      rect: [rect.left, rect.top],
      border: [block.clientLeft, block.clientTop],
      seen,
      afterDispatch: [dispatched.offsetX, dispatched.offsetY],
    };
  })) as {
    undispatched: [number, number];
    rect: [number, number];
    border: [number, number];
    seen: Array<[number, number]>;
    afterDispatch: [number, number];
  };

  expect(report.undispatched).toEqual([51, 37]);
  expect(report.rect).toEqual([41, 28]);
  expect(report.border).toEqual([4, 2]);
  expect(report.seen).toEqual([[6, 7]]);
  expect(report.afterDispatch).toEqual([51, 37]);
});

test("offsetX/offsetY retarget with the listener and walk out of an inline span", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><style>
       body { margin: 0 }
       #host { position: absolute; left: 20px; top: 10px; width: 200px; height: 100px }
     </style>
     <div id="host"></div>`,
  );

  const report = (await page.evaluate(() => {
    const host = document.getElementById("host")!;
    const root = host.attachShadow({ mode: "closed" });
    // Padding keeps the span's own box away from the container's padding edge, so a naive
    // span rect would answer (16, 12) instead of (21, 17).
    const container = document.createElement("div");
    container.setAttribute(
      "style",
      "position:absolute;left:10px;top:10px;width:80px;height:40px;padding:5px",
    );
    root.appendChild(container);
    const span = document.createElement("span");
    span.textContent = "x";
    container.appendChild(span);

    const inside: Array<{ target: boolean; offset: [number, number] }> = [];
    const outside: Array<{ target: boolean; offset: [number, number] }> = [];
    span.addEventListener("mousedown", (event) => {
      inside.push({ target: event.target === span, offset: [event.offsetX, event.offsetY] });
    });
    host.addEventListener("mousedown", (event) => {
      outside.push({ target: event.target === host, offset: [event.offsetX, event.offsetY] });
    });

    span.dispatchEvent(
      new MouseEvent("mousedown", { clientX: 51, clientY: 37, bubbles: true, composed: true }),
    );
    return { inside, outside };
  })) as {
    inside: Array<{ target: boolean; offset: [number, number] }>;
    outside: Array<{ target: boolean; offset: [number, number] }>;
  };

  expect(report.inside).toEqual([{ target: true, offset: [21, 17] }]);
  expect(report.outside).toEqual([{ target: true, offset: [31, 27] }]);
});

test("a slotted block target keeps its own padding edge at every listener", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><style>
       body { margin: 0 }
     </style>
     <div id="host"></div>`,
  );

  const report = (await page.evaluate(() => {
    const host = document.getElementById("host")!;
    const root = host.attachShadow({ mode: "open" });
    const slot = document.createElement("slot");
    root.appendChild(slot);

    const target = document.createElement("div");
    target.id = "target";
    target.setAttribute(
      "style",
      "position:absolute;left:41px;top:28px;width:120px;height:60px;" +
        "border-left:4px solid #000;border-top:2px solid #000",
    );
    host.appendChild(target);

    const seen: Array<{ listener: string; target: boolean; offset: [number, number] }> = [];
    const record = (listener: string) => (event: MouseEvent) => {
      seen.push({
        listener,
        target: event.target === target,
        offset: [event.offsetX, event.offsetY],
      });
    };
    target.addEventListener("mousedown", record("target"));
    slot.addEventListener("mousedown", record("slot"));
    host.addEventListener("mousedown", record("host"));
    document.body.addEventListener("mousedown", record("body"));
    document.addEventListener("mousedown", record("document"));

    target.dispatchEvent(
      new MouseEvent("mousedown", { clientX: 51, clientY: 37, bubbles: true, composed: true }),
    );
    return seen;
  })) as Array<{ listener: string; target: boolean; offset: [number, number] }>;

  expect(report).toEqual([
    { listener: "target", target: true, offset: [6, 7] },
    { listener: "slot", target: true, offset: [6, 7] },
    { listener: "host", target: true, offset: [6, 7] },
    { listener: "body", target: true, offset: [6, 7] },
    { listener: "document", target: true, offset: [6, 7] },
  ]);
});

test("customElements.define snapshots disabledFeatures case-sensitively with extends", async ({
  page,
}) => {
  await setContent(page, "<!doctype html><html><body></body></html>");

  const report = (await page.evaluate(() => {
    const query: unknown = Reflect.get(
      customElements,
      Symbol.for("kitesurf.customElementDisabledFeatures"),
    );
    if (typeof query !== "function") return { helper: false };
    const isDisabled = (localName: string, isAttr: string, feature: string): boolean =>
      query(localName, isAttr, feature) === true;

    const lowercaseFeatures = ["shadow"];
    class LowercaseShadow extends HTMLElement {}
    Object.defineProperty(LowercaseShadow, "disabledFeatures", { value: lowercaseFeatures });
    customElements.define("ce-lowercase-shadow", LowercaseShadow);
    // define() copies the list, so a later mutation must not change the registry.
    lowercaseFeatures.push("fullscreen");

    class UppercaseShadow extends HTMLElement {}
    Object.defineProperty(UppercaseShadow, "disabledFeatures", { value: ["SHADOW"] });
    customElements.define("ce-uppercase-shadow", UppercaseShadow);

    class Heading extends HTMLElement {}
    Object.defineProperty(Heading, "disabledFeatures", { value: ["shadow"] });
    customElements.define("ce-heading", Heading, { extends: "h2" });

    return {
      helper: true,
      lowercase: isDisabled("ce-lowercase-shadow", "", "shadow"),
      lowercaseAddedLater: isDisabled("ce-lowercase-shadow", "", "fullscreen"),
      uppercaseAskedLower: isDisabled("ce-uppercase-shadow", "", "shadow"),
      uppercaseAskedUpper: isDisabled("ce-uppercase-shadow", "", "SHADOW"),
      builtinRightTag: isDisabled("h2", "ce-heading", "shadow"),
      builtinWrongTag: isDisabled("h3", "ce-heading", "shadow"),
      builtinAsAutonomous: isDisabled("ce-heading", "", "shadow"),
      unknownTag: isDisabled("ce-unknown", "", "shadow"),
    };
  })) as {
    helper: boolean;
    lowercase?: boolean;
    lowercaseAddedLater?: boolean;
    uppercaseAskedLower?: boolean;
    uppercaseAskedUpper?: boolean;
    builtinRightTag?: boolean;
    builtinWrongTag?: boolean;
    builtinAsAutonomous?: boolean;
    unknownTag?: boolean;
  };

  expect(report).toEqual({
    helper: true,
    lowercase: true,
    lowercaseAddedLater: false,
    uppercaseAskedLower: false,
    uppercaseAskedUpper: true,
    builtinRightTag: true,
    builtinWrongTag: false,
    builtinAsAutonomous: false,
    unknownTag: false,
  });
});
