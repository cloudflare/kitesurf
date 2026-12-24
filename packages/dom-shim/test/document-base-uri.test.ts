// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, it, vi } from "vitest";
import { DocumentImpl } from "../src/document.js";

const current = vi.hoisted(() => ({ url: "", documentUrl: "" }));
vi.mock("../src/state.js", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../src/state.js")>()),
  getCurrentUrl: () => current.url,
  getDocumentUrl: () => current.documentUrl || current.url,
}));

it("document.baseURI keeps the committed document URL while a navigation is pending", () => {
  current.url = "https://origin.test/app/page";
  current.documentUrl = "https://origin.test/app/page";
  const document = new DocumentImpl();
  expect(document.baseURI).toBe("https://origin.test/app/page");

  // A cross-document location write advances the page URL; the document has not changed yet.
  current.url = "https://other.test/login";
  expect(document.baseURI).toBe("https://origin.test/app/page");
  expect(new URL("/chunk.js", document.baseURI).href).toBe("https://origin.test/chunk.js");

  // A same-document change commits both.
  current.url = "https://origin.test/app/next";
  current.documentUrl = "https://origin.test/app/next";
  expect(document.baseURI).toBe("https://origin.test/app/next");
});
