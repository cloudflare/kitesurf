// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// CDATASection, ProcessingInstruction and DOMStringList are real interfaces with their own
// prototypes and inheritance. Before this they were aliases: CDATASection was Text, a processing
// instruction was a Text node with an own target property, and DOMStringList did not exist.

import { expect, test } from "./harness";
import { setContent } from "./set-content";

declare global {
  interface Window {
    __ksCharData?: {
      cdataTag: string;
      piTag: string;
      piTarget: string;
      text: boolean;
      list: boolean;
      cdataObjectParent: boolean;
      piObjectParent: boolean;
      constructError: string;
    };
  }
}

test("CDATASection and ProcessingInstruction are their own interfaces", async ({ page }) => {
  await setContent(page, "<p>text</p>");
  const result = await page.evaluate(() => {
    const xmlDoc = document.implementation.createDocument(null, "root", null);
    const cdata = xmlDoc.createCDATASection("a<b");
    const pi = document.createProcessingInstruction("xml-stylesheet", "href='a.css'");
    const targetDescriptor = Object.getOwnPropertyDescriptor(
      ProcessingInstruction.prototype,
      "target",
    );
    const sheetDescriptor = Object.getOwnPropertyDescriptor(
      ProcessingInstruction.prototype,
      "sheet",
    );
    const beforeData = pi.data;
    pi.data = "href='b.css'";
    return {
      cdataIsCDATASection: cdata instanceof CDATASection,
      cdataIsText: cdata instanceof Text,
      cdataIsCharacterData: cdata instanceof CharacterData,
      cdataTag: Object.prototype.toString.call(cdata),
      cdataNodeType: cdata.nodeType,
      cdataNodeName: cdata.nodeName,
      cdataData: cdata.data,
      cdataWholeText: cdata.wholeText,
      cdataConstructor: CDATASection.name,
      piIsProcessingInstruction: pi instanceof ProcessingInstruction,
      piIsCharacterData: pi instanceof CharacterData,
      piIsText: pi instanceof Text,
      piTag: Object.prototype.toString.call(pi),
      piNodeType: pi.nodeType,
      piNodeName: pi.nodeName,
      piTarget: pi.target,
      piSheet: pi.sheet,
      piDataBefore: beforeData,
      piDataAfter: pi.data,
      piTextContent: pi.textContent,
      targetIsAccessor: targetDescriptor?.get instanceof Function && !("value" in targetDescriptor),
      sheetIsAccessor: sheetDescriptor?.get instanceof Function && !("value" in sheetDescriptor),
      textNodeIsNotProcessingInstruction:
        document.createTextNode("x") instanceof ProcessingInstruction,
    };
  });
  expect(result).toEqual({
    cdataIsCDATASection: true,
    cdataIsText: true,
    cdataIsCharacterData: true,
    cdataTag: "[object CDATASection]",
    cdataNodeType: 4,
    cdataNodeName: "#cdata-section",
    cdataData: "a<b",
    cdataWholeText: "a<b",
    cdataConstructor: "CDATASection",
    piIsProcessingInstruction: true,
    piIsCharacterData: true,
    piIsText: false,
    piTag: "[object ProcessingInstruction]",
    piNodeType: 7,
    piNodeName: "xml-stylesheet",
    piTarget: "xml-stylesheet",
    piSheet: null,
    piDataBefore: "href='a.css'",
    piDataAfter: "href='b.css'",
    piTextContent: "href='b.css'",
    targetIsAccessor: true,
    sheetIsAccessor: true,
    textNodeIsNotProcessingInstruction: false,
  });
});

test("the CDATASection and ProcessingInstruction prototypes inherit from Text and CharacterData", async ({
  page,
}) => {
  await setContent(page, "<p>text</p>");
  // The constructor's own [[Prototype]] does not survive the Boa bridge, so the interface-object
  // links are checked from a page <script> below.
  const result = await page.evaluate(() => ({
    cdataParent: Object.getPrototypeOf(CDATASection.prototype) === Text.prototype,
    piParent: Object.getPrototypeOf(ProcessingInstruction.prototype) === CharacterData.prototype,
    piConstructorLength: ProcessingInstruction.length,
  }));
  expect(result).toEqual({
    cdataParent: true,
    piParent: true,
    piConstructorLength: 1,
  });
});

test("location.ancestorOrigins is a DOMStringList", async ({ page }) => {
  await setContent(page, "<p>text</p>");
  const result = await page.evaluate(() => {
    const list = location.ancestorOrigins;
    return {
      hasInterface: typeof DOMStringList === "function",
      tag: Object.prototype.toString.call(list),
      length: list.length,
      itemZero: list.item(0),
      itemHuge: list.item(4294967295),
      contains: list.contains("http://example.com"),
      entries: [...list],
    };
  });
  expect(result).toEqual({
    hasInterface: true,
    tag: "[object DOMStringList]",
    length: 0,
    itemZero: null,
    itemHuge: null,
    contains: false,
    entries: [],
  });
});

// Negative control: the same interfaces are visible to a page <script> (V8), not only to
// Runtime.evaluate (Boa), and ordinary Text nodes keep their own prototype.
test("a page script sees the same character data interfaces", async ({ page }) => {
  await setContent(
    page,
    `<script>
      const xmlDoc = document.implementation.createDocument(null, "root", null);
      window.__ksCharData = {
        cdataTag: Object.prototype.toString.call(xmlDoc.createCDATASection("x")),
        piTag: Object.prototype.toString.call(document.createProcessingInstruction("t", "d")),
        piTarget: document.createProcessingInstruction("t", "d").target,
        text: document.createTextNode("x") instanceof Text,
        list: location.ancestorOrigins instanceof DOMStringList,
        cdataObjectParent: Object.getPrototypeOf(CDATASection) === Text,
        piObjectParent: Object.getPrototypeOf(ProcessingInstruction) === CharacterData,
        constructError: (() => {
          try {
            new DOMStringList();
            return "";
          } catch (error) {
            return error.name;
          }
        })(),
      };
    </script>`,
    { waitUntil: "domcontentloaded" },
  );
  const result = await page.evaluate(() => window.__ksCharData);
  expect(result).toEqual({
    cdataTag: "[object CDATASection]",
    piTag: "[object ProcessingInstruction]",
    piTarget: "t",
    text: true,
    list: true,
    cdataObjectParent: true,
    piObjectParent: true,
    constructError: "TypeError",
  });
});
