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
