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
