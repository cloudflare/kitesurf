// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// customElements is a CustomElementRegistry instance with the IDL prototype members, not an
// anonymous object literal. getName() is what libraries use to map a constructor back to a tag.

import { expect, test } from "./harness";
import { setContent } from "./set-content";

declare global {
  interface Window {
    __ksRegistry?: {
      isInstance: boolean;
      tag: string;
      length: number;
      ownMembers: string[];
      prototypeMembers: string[];
    };
  }
  interface CustomElementRegistry {
    // The pinned IDL has initialize(); TypeScript's lib.dom does not yet.
    initialize(root: Node): void;
  }
}

test("customElements is a CustomElementRegistry with the IDL members", async ({ page }) => {
  await setContent(page, "<p>registry</p>");
  const result = await page.evaluate(() => {
    class ProbeElement extends HTMLElement {}
    class UnregisteredElement extends HTMLElement {}
    customElements.define("x-probe", ProbeElement);
    let constructError = "";
    try {
      new CustomElementRegistry();
    } catch (error) {
      constructError = (error as Error).name;
    }
    let initializeError = "";
    try {
      customElements.initialize(document.body);
    } catch (error) {
      initializeError = (error as Error).name;
    }
    let upgradeError = "";
    try {
      customElements.upgrade({} as Node);
    } catch (error) {
      upgradeError = (error as Error).name;
    }
    return {
      isInstance: customElements instanceof CustomElementRegistry,
      tag: Object.prototype.toString.call(customElements),
      constructorName: CustomElementRegistry.name,
      constructorLength: CustomElementRegistry.length,
      defined: customElements.get("x-probe") === ProbeElement,
      unknown: customElements.get("x-unknown"),
      getName: customElements.getName(ProbeElement),
      getNameUnknown: customElements.getName(UnregisteredElement),
      upgradeIsNoop: customElements.upgrade(document.createElement("div")),
      constructError,
      initializeError,
      upgradeError,
    };
  });
  expect(result).toEqual({
    isInstance: true,
    tag: "[object CustomElementRegistry]",
    constructorName: "CustomElementRegistry",
    constructorLength: 0,
    defined: true,
    unknown: undefined,
    getName: "x-probe",
    getNameUnknown: null,
    upgradeIsNoop: undefined,
    constructError: "TypeError",
    initializeError: "NotSupportedError",
    upgradeError: "TypeError",
  });
});

test("whenDefined() resolves once the tag is defined", async ({ page }) => {
  await setContent(page, "<p>registry</p>");
  const result = await page.evaluate(async () => {
    class LaterElement extends HTMLElement {}
    const pending = customElements.whenDefined("x-later");
    let resolvedBefore = false;
    void pending.then(() => {
      resolvedBefore = true;
    });
    await new Promise((resolve) => setTimeout(resolve, 0));
    const beforeDefine = resolvedBefore;
    customElements.define("x-later", LaterElement);
    const resolved = await pending;
    return { beforeDefine, resolvedSame: resolved === LaterElement };
  });
  expect(result).toEqual({ beforeDefine: false, resolvedSame: true });
});

// Negative control: the members live on the prototype, and the old object-literal shape is gone,
// so a page that patches the prototype affects the live registry.
test("a page script sees the same registry prototype", async ({ page }) => {
  await setContent(
    page,
    `<script>
      const members = ["define", "get", "getName", "whenDefined", "upgrade", "initialize"];
      window.__ksRegistry = {
        isInstance: customElements instanceof CustomElementRegistry,
        tag: Object.prototype.toString.call(customElements),
        length: CustomElementRegistry.length,
        ownMembers: members.filter((name) => Object.prototype.hasOwnProperty.call(customElements, name)),
        prototypeMembers: members.filter(
          (name) => typeof CustomElementRegistry.prototype[name] === "function",
        ),
      };
    </script>`,
    { waitUntil: "domcontentloaded" },
  );
  const result = await page.evaluate(() => window.__ksRegistry);
  expect(result).toEqual({
    isInstance: true,
    tag: "[object CustomElementRegistry]",
    length: 0,
    ownMembers: [],
    prototypeMembers: ["define", "get", "getName", "whenDefined", "upgrade", "initialize"],
  });
});
