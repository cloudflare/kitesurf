// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// An XHR response parses into a document: responseXML for XML, and response for
// responseType "document", which also takes HTML. XML goes through DOMParser's parser, so these
// checks avoid documentElement, which that parser wraps in html.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("responseXML and document responses parse the response body", async ({ page }) => {
  await setContent(page, "<p>x</p>", { waitUntil: "domcontentloaded" });
  const got = await page.evaluate(async () => {
    const load = (body: string, type: string, responseType: XMLHttpRequestResponseType) =>
      new Promise<XMLHttpRequest>((resolve) => {
        const url = URL.createObjectURL(new Blob([body], { type }));
        const xhr = new XMLHttpRequest();
        xhr.open("GET", url);
        xhr.responseType = responseType;
        xhr.onloadend = () => resolve(xhr);
        xhr.send();
      });
    const xml = await load("<root><item n='1'/><item n='2'/></root>", "application/xml", "");
    const atom = await load("<feed><entry/></feed>", "application/atom+xml", "");
    const htmlText = await load("<p id=a>hi</p>", "text/html", "");
    const htmlDoc = await load("<p id=a>hi</p>", "text/html", "document");
    const plain = await load("<root/>", "text/plain", "document");
    const json = await load("{}", "application/json", "json");
    const failed = await new Promise<XMLHttpRequest>((resolve) => {
      const url = URL.createObjectURL(new Blob(["<root/>"], { type: "application/xml" }));
      URL.revokeObjectURL(url);
      const xhr = new XMLHttpRequest();
      xhr.open("GET", url);
      xhr.onloadend = () => resolve(xhr);
      xhr.send();
    });
    const xmlDoc = xml.responseXML!;
    let jsonError = "none";
    try {
      void json.responseXML;
    } catch (e) {
      jsonError = (e as DOMException).name;
    }
    return {
      items: xmlDoc.getElementsByTagName("item").length,
      same: xml.responseXML === xmlDoc,
      url: xmlDoc.URL.startsWith("blob:"),
      atom: atom.responseXML?.getElementsByTagName("entry").length,
      htmlWithoutDocumentType: htmlText.responseXML,
      htmlDocument: (htmlDoc.response as Document).getElementById("a")?.textContent,
      plain: plain.response,
      jsonError,
      networkError: [failed.status, failed.responseXML],
    };
  });
  expect(got).toEqual({
    items: 2,
    same: true,
    url: true,
    atom: 1,
    htmlWithoutDocumentType: null,
    htmlDocument: "hi",
    plain: null,
    jsonError: "InvalidStateError",
    networkError: [0, null],
  });
});

test("document responses follow the final MIME type and the body", async ({ page }) => {
  // The page builds the UTF-16 blob: evaluated code passes typed arrays to Blob as text.
  const bytes = [0xff, 0xfe, ...[..."<root>é</root>"].flatMap((c) => [c.charCodeAt(0), 0])];
  await setContent(
    page,
    `<p>x</p><script>window.utf16Url = URL.createObjectURL(
      new Blob([new Uint8Array(${JSON.stringify(bytes)})], { type: "text/xml;charset=utf-16le" }));
    </script>`,
    { waitUntil: "domcontentloaded" },
  );
  const got = await page.evaluate(async () => {
    type Setup = (xhr: XMLHttpRequest) => void;
    const open = (url: string, setup: Setup = () => {}) =>
      new Promise<XMLHttpRequest>((resolve) => {
        const xhr = new XMLHttpRequest();
        xhr.open("GET", url);
        setup(xhr);
        xhr.onloadend = () => resolve(xhr);
        xhr.send();
      });
    const load = (body: string, type: string, setup?: Setup) =>
      open(URL.createObjectURL(new Blob([body], { type })), setup);
    const doc = (xhr: XMLHttpRequest) => xhr.responseXML;
    return {
      empty: doc(await load("", "text/xml")),
      blank: doc(await load("  \n ", "application/xml")),
      commentOnly: doc(await load("<?xml version='1.0'?><!-- none -->", "text/xml")),
      bogusType: doc(await load("<root/>", "bogus")) !== null,
      emptyOverride: doc(await load("<root/>", "text/xml", (x) => x.overrideMimeType(""))),
      contentType: doc(await load("<root/>", "text/xml"))?.contentType,
      switched: (
        await load("<root>1</root>", "text/xml", (x) => {
          x.responseType = "arraybuffer";
          x.onreadystatechange = () => {
            if (x.readyState === 2) x.responseType = "document";
          };
        })
      ).responseXML?.getElementsByTagName("root")[0]?.textContent,
      utf16: doc(await open(Reflect.get(window, "utf16Url")))?.getElementsByTagName("root")[0]
        ?.textContent,
    };
  });
  expect(got).toEqual({
    empty: null,
    blank: null,
    commentOnly: null,
    bogusType: true,
    emptyOverride: null,
    contentType: "text/xml",
    switched: "1",
    utf16: "é",
  });
});

test("XML responses must be well-formed and decode by their declaration", async ({ page }) => {
  // windows-1252 reads E6 A9 9F as three characters; UTF-8 reads it as one.
  const bytes = [..."<?xml version='1.0' encoding='windows-1252'?><x>"].map((c) => c.charCodeAt(0));
  bytes.push(0xe6, 0xa9, 0x9f, ...[..."</x>"].map((c) => c.charCodeAt(0)));
  await setContent(
    page,
    `<p>x</p><script>window.declared = (type) => URL.createObjectURL(
      new Blob([new Uint8Array(${JSON.stringify(bytes)})], { type }));
    </script>`,
    { waitUntil: "domcontentloaded" },
  );
  const got = await page.evaluate(async () => {
    const open = (url: string) =>
      new Promise<XMLHttpRequest>((resolve) => {
        const xhr = new XMLHttpRequest();
        xhr.open("GET", url);
        xhr.onloadend = () => resolve(xhr);
        xhr.send();
      });
    const load = async (body: string, type = "application/xml") =>
      (await open(URL.createObjectURL(new Blob([body], { type })))).responseXML;
    const declared = async (type: string) => {
      const doc = (await open(Reflect.get(window, "declared")(type))).responseXML;
      return [doc?.getElementsByTagName("x")[0]?.textContent, doc?.characterSet];
    };
    const quotedDoctype = await load(`<!DOCTYPE r SYSTEM "a>b.dtd"><r/>`);
    return {
      mismatched: await load("<r><a></r>"),
      unclosed: await load("<r>"),
      unknownPrefix: await load("<p:r/>"),
      textAfterRoot: await load("<r/>junk"),
      doctype: [quotedDoctype?.doctype?.name, quotedDoctype?.doctype?.systemId],
      internalSubset: (await load(`<!DOCTYPE r [<!ENTITY e "]">]><r>&e;</r>`)) !== null,
      xhtmlEntity:
        (await load(
          `<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Strict//EN" "x.dtd">` +
            `<html xmlns="http://www.w3.org/1999/xhtml">&nbsp;</html>`,
          "application/xhtml+xml",
        )) !== null,
      undeclaredEntity: await load("<r>&nbsp;</r>"),
      declared: await declared("application/xml"),
      charsetWins: await declared("application/xml;charset=utf-8"),
    };
  });
  expect(got).toEqual({
    mismatched: null,
    unclosed: null,
    unknownPrefix: null,
    textAfterRoot: null,
    doctype: ["r", "a>b.dtd"],
    internalSubset: true,
    xhtmlEntity: true,
    undeclaredEntity: null,
    declared: ["\u00e6\u00a9\u0178", "windows-1252"],
    charsetWins: ["\u6a5f", "UTF-8"],
  });
});

test("fetched responses keep text and parse documents from the body", async ({ page }) => {
  await page.goto("https://ks.invalid/__fixtures/response-shapes/page.html", {
    waitUntil: "domcontentloaded",
  });
  const got = await page.evaluate(async () => {
    const load = (responseType: XMLHttpRequestResponseType) =>
      new Promise<XMLHttpRequest>((resolve) => {
        const xhr = new XMLHttpRequest();
        xhr.open("GET", "/__fixtures/svg-document.svg?case=sized");
        xhr.responseType = responseType;
        xhr.onloadend = () => resolve(xhr);
        xhr.send();
      });
    const plain = await load("");
    const doc = await load("document");
    const html = await load("text");
    return {
      text: plain.responseText.includes("<svg"),
      xml: plain.responseXML?.getElementsByTagName("svg").length,
      document: (doc.response as Document | null)?.getElementsByTagName("svg").length,
      contentType: (doc.response as Document | null)?.contentType,
      textOnly: html.responseText.includes("<svg"),
    };
  });
  expect(got).toEqual({
    text: true,
    xml: 1,
    document: 1,
    contentType: "image/svg+xml",
    textOnly: true,
  });
});

test("XML responses keep namespaces and adopt into other documents", async ({ page }) => {
  await setContent(page, "<p>x</p>", { waitUntil: "domcontentloaded" });
  const got = await page.evaluate(async () => {
    const load = (body: string) =>
      new Promise<XMLHttpRequest>((resolve) => {
        const xhr = new XMLHttpRequest();
        xhr.open("GET", URL.createObjectURL(new Blob([body], { type: "application/xml" })));
        xhr.onloadend = () => resolve(xhr);
        xhr.send();
      });
    const doc = (
      await load(
        "<tests xmlns:p='urn:p'><tree><mu xml:id='a'><rho title='t' xml:lang='en'/>" +
          "<p:rho/></mu></tree></tests>",
      )
    ).responseXML!;
    const root = doc.documentElement;
    const tree = root.firstElementChild!;
    const prefixed = tree.firstElementChild!.lastElementChild!;
    const target = document.implementation.createDocument("", "");
    const mu = target.adoptNode(tree.firstElementChild!);
    target.appendChild(mu);
    const result = target.evaluate(
      "//mu[@xml:id='a']/rho[@title][@xml:lang='en']",
      mu,
      target.createNSResolver(mu),
      XPathResult.ANY_TYPE,
      null,
    );
    const matched = result.iterateNext();
    const plain = target.getElementsByTagNameNS("", "rho");
    const deep = (await load("<a>".repeat(600) + "</a>".repeat(600))).responseXML;
    return {
      root: [root.tagName, root.namespaceURI],
      prefixed: [prefixed.tagName, prefixed.namespaceURI, prefixed.prefix],
      adopted: [mu.namespaceURI, mu.getAttributeNS("http://www.w3.org/XML/1998/namespace", "id")],
      sameNode: target.documentElement === mu,
      matched: [plain.length, matched !== null && matched === plain[0]],
      prefixedAdopted: target.getElementsByTagNameNS("urn:p", "rho").length,
      deep,
      afterDeep: (await load("<r/>")).responseXML !== null,
    };
  });
  expect(got).toEqual({
    root: ["tests", null],
    prefixed: ["p:rho", "urn:p", "p"],
    adopted: [null, "a"],
    sameNode: true,
    matched: [1, true],
    prefixedAdopted: 1,
    deep: null,
    afterDeep: true,
  });
});
