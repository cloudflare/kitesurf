// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// navigator is a Navigator instance whose IDL attributes are prototype getters, not an object
// literal with own data properties. Feature detection reads these before falling back.

import { expect, test } from "./harness";
import { setContent } from "./set-content";

declare global {
  interface Window {
    __ksNavigator?: {
      isInstance: boolean;
      tag: string;
      constructorLength: number;
      values: Record<string, unknown>;
      ownMembers: string[];
      prototypeMembers: string[];
      constructError: string;
      registerNoArgsError: string;
      registerError: string;
    };
  }
}

const NAVIGATOR_MEMBERS = [
  "userAgent",
  "appCodeName",
  "appName",
  "appVersion",
  "platform",
  "product",
  "productSub",
  "vendor",
  "vendorSub",
  "oscpu",
  "language",
  "languages",
  "onLine",
  "cookieEnabled",
  "hardwareConcurrency",
  "maxTouchPoints",
  "pdfViewerEnabled",
  "plugins",
  "mimeTypes",
  "javaEnabled",
  "taintEnabled",
  "registerProtocolHandler",
  "unregisterProtocolHandler",
  "sendBeacon",
];

test("navigator is a Navigator with prototype IDL members", async ({ page }) => {
  // Use a secure origin so [SecureContext] protocol-handler methods exist on Navigator.prototype.
  await page.goto("https://ks.invalid/__fixtures/accessibility.html", { waitUntil: "load" });
  const result = await page.evaluate((members) => {
    // oscpu and taintEnabled are in the pinned IDL but not in TypeScript's lib.dom.
    const nav = navigator as Navigator & { oscpu: string; taintEnabled(): boolean };
    let constructError = "";
    try {
      new Navigator();
    } catch (error) {
      constructError = (error as Error).name;
    }
    const register = navigator.registerProtocolHandler as (...args: string[]) => void;
    let registerNoArgsError = "";
    try {
      register("web+probe");
    } catch (error) {
      registerNoArgsError = (error as Error).name;
    }
    let registerError = "";
    try {
      register("web+probe", "https://example.com/?%s");
    } catch (error) {
      registerError = (error as Error).name;
    }
    return {
      isInstance: navigator instanceof Navigator,
      tag: Object.prototype.toString.call(navigator),
      constructorName: Navigator.name,
      constructorLength: Navigator.length,
      values: {
        userAgent: navigator.userAgent,
        appCodeName: navigator.appCodeName,
        appName: navigator.appName,
        appVersion: navigator.appVersion,
        platform: navigator.platform,
        product: navigator.product,
        productSub: navigator.productSub,
        vendor: navigator.vendor,
        vendorSub: navigator.vendorSub,
        oscpu: nav.oscpu,
        language: navigator.language,
        languages: navigator.languages,
        onLine: navigator.onLine,
        cookieEnabled: navigator.cookieEnabled,
        hardwareConcurrency: navigator.hardwareConcurrency,
        maxTouchPoints: navigator.maxTouchPoints,
        pdfViewerEnabled: navigator.pdfViewerEnabled,
        pluginCount: navigator.plugins.length,
        mimeTypeCount: navigator.mimeTypes.length,
        javaEnabled: navigator.javaEnabled(),
        taintEnabled: nav.taintEnabled(),
        beacon: navigator.sendBeacon("https://example.com/beacon"),
      },
      ownMembers: members.filter((name) => Object.prototype.hasOwnProperty.call(navigator, name)),
      prototypeMembers: members.filter(
        (name) => Object.getOwnPropertyDescriptor(Navigator.prototype, name) !== undefined,
      ),
      constructError,
      registerNoArgsError,
      registerError,
    };
  }, NAVIGATOR_MEMBERS);
  expect(result.isInstance).toBe(true);
  expect(result.tag).toBe("[object Navigator]");
  expect(result.constructorName).toBe("Navigator");
  expect(result.constructorLength).toBe(0);
  expect(result.values.userAgent).toEqual(expect.stringContaining("Kitesurf"));
  expect(result.values).toMatchObject({
    appCodeName: "Mozilla",
    appName: "Kitesurf",
    appVersion: "0.0.1",
    platform: "Cloudflare Workers",
    product: "Gecko",
    productSub: "20030107",
    vendor: "",
    vendorSub: "",
    oscpu: "",
    language: "en-US",
    languages: ["en-US", "en"],
    onLine: true,
    cookieEnabled: false,
    hardwareConcurrency: 1,
    maxTouchPoints: 0,
    pdfViewerEnabled: false,
    pluginCount: 0,
    mimeTypeCount: 0,
    javaEnabled: false,
    taintEnabled: false,
    beacon: true,
  });
  expect(result.ownMembers).toEqual([]);
  expect(result.prototypeMembers).toEqual(NAVIGATOR_MEMBERS);
  expect(result.constructError).toBe("TypeError");
  expect(result.registerNoArgsError).toBe("TypeError");
  expect(result.registerError).toBe("SecurityError");
});

// Negative control: page-script additions (userAgentData, webdriver, storage) still land on the
// instance, UA Client Hints keeps userAgentData absent, and data: hides [SecureContext] methods.
test("page additions still work on the Navigator instance", async ({ page }) => {
  await setContent(page, "<p>navigator</p>");
  const result = await page.evaluate(() => ({
    userAgentData: (navigator as Navigator & { userAgentData?: unknown }).userAgentData,
    webdriver: navigator.webdriver,
    hasStorage: typeof navigator.storage?.estimate === "function",
    languagesSame: navigator.languages === navigator.languages,
    hasRegisterProtocolHandler: "registerProtocolHandler" in navigator,
    hasUnregisterProtocolHandler: "unregisterProtocolHandler" in navigator,
  }));
  expect(result).toEqual({
    userAgentData: undefined,
    webdriver: true,
    hasStorage: true,
    languagesSame: true,
    hasRegisterProtocolHandler: false,
    hasUnregisterProtocolHandler: false,
  });
});

test("a page script sees the same navigator interface", async ({ page }) => {
  await setContent(
    page,
    `<script>
      window.__ksNavigator = {
        isInstance: navigator instanceof Navigator,
        tag: Object.prototype.toString.call(navigator),
        constructorLength: Navigator.length,
        values: {
          userAgent: navigator.userAgent,
          language: navigator.language,
          languages: navigator.languages,
          hardwareConcurrency: navigator.hardwareConcurrency,
        },
        ownMembers: [],
        prototypeMembers: [],
        constructError: "",
        registerNoArgsError: "",
        registerError: "",
      };
    </script>`,
    { waitUntil: "domcontentloaded" },
  );
  const result = await page.evaluate(() => window.__ksNavigator);
  expect(result).toEqual({
    isInstance: true,
    tag: "[object Navigator]",
    constructorLength: 0,
    values: {
      userAgent: expect.stringContaining("Kitesurf"),
      language: "en-US",
      languages: ["en-US", "en"],
      hardwareConcurrency: 1,
    },
    ownMembers: [],
    prototypeMembers: [],
    constructError: "",
    registerNoArgsError: "",
    registerError: "",
  });
});
