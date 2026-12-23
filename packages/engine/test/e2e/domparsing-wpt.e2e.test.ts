// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const PARSER_ERROR_NS = "http://www.mozilla.org/newlayout/xml/parsererror.xml";
const XML_TYPES = [
  "text/xml",
  "application/xml",
  "application/xhtml+xml",
  "image/svg+xml",
] as const;

test("DOMParser XML MIME types parse strictly and emit parsererror on malformed input", async ({
  page,
}) => {
  await setContent(page, "<!doctype html><html><body></body></html>");
  const result = await page.evaluate(
    (types) => {
      const parser = new DOMParser();
      const docUrl = document.URL;
      return types.map((type) => {
        const ok = parser.parseFromString("<foo/>", type);
        const err = parser.parseFromString("<foo>", type);
        const scriptDoc = parser.parseFromString(
          `<html><head></head><body><script>document.x = 5;</script>` +
            `<noscript><p>test1</p><p>test2</p></noscript></body></html>`,
          type,
        );
        const body = scriptDoc.documentElement?.children[1];
        return {
          type,
          okIsDoc: ok instanceof Document,
          okIsXmlDoc: ok instanceof XMLDocument,
          okUrlMatches: ok.URL === docUrl && ok.documentURI === docUrl && ok.baseURI === docUrl,
          okMeta: [ok.contentType, ok.characterSet, ok.charset, ok.inputEncoding, ok.location],
          okRoot: [
            ok.documentElement?.namespaceURI,
            ok.documentElement?.localName,
            ok.documentElement?.tagName,
          ],
          errIsDoc: err instanceof Document,
          errIsXmlDoc: err instanceof XMLDocument,
          errUrlMatches: err.URL === docUrl && err.baseURI === docUrl,
          errContentType: err.contentType,
          errRoot: [
            err.documentElement?.namespaceURI,
            err.documentElement?.localName,
            err.documentElement?.tagName,
          ],
          errCount: err.getElementsByTagName("parsererror").length,
          scriptRan:
            (scriptDoc as Document & { x?: unknown }).x !== undefined ||
            (document as Document & { x?: unknown }).x !== undefined,
          noscriptChildren: body?.children[1]
            ? Array.from(body.children[1].children, (el) => el.localName)
            : [],
        };
      });
    },
    [...XML_TYPES],
  );

  for (const row of result) {
    expect(row).toEqual({
      type: row.type,
      okIsDoc: true,
      okIsXmlDoc: false,
      okUrlMatches: true,
      okMeta: [row.type, "UTF-8", "UTF-8", "UTF-8", null],
      okRoot: [null, "foo", "foo"],
      errIsDoc: true,
      errIsXmlDoc: false,
      errUrlMatches: true,
      errContentType: row.type,
      errRoot: [PARSER_ERROR_NS, "parsererror", "parsererror"],
      errCount: 1,
      scriptRan: false,
      noscriptChildren: ["p", "p"],
    });
  }
}, 60_000);

test("DOMParser XML validates doctypes, entities, and malformed fragments", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");
  const result = await page.evaluate(() => {
    const parser = new DOMParser();
    const serializer = new XMLSerializer();

    const omittedSys = parser.parseFromString(
      '<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Strict//EN"><html><div id="test"/></html>',
      "application/xhtml+xml",
    );
    const emptySys = parser.parseFromString(
      '<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Strict//EN" ""><html><div id="test"/></html>',
      "application/xhtml+xml",
    );
    const quotedSys = parser.parseFromString(
      '<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Strict//EN" "x"><html><div id="test"/></html>',
      "application/xhtml+xml",
    );

    const subsetDoc = parser.parseFromString(
      '<!DOCTYPE foo [ <!ENTITY x "y"> ]><foo>&x;</foo>',
      "text/xml",
    );

    const prologue =
      '<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Strict//EN"' +
      ' "http://www.w3.org/TR/xhtml1/DTD/xhtml1-strict.dtd">\n' +
      '<html xmlns="http://www.w3.org/1999/xhtml" xml:lang="en" lang="en">\n<body>\n';
    const epilogue = "</body>\n</html>\n";
    const badFragments = [
      '<span x:test="testing">1</span>',
      "< span>2</span>",
      '<span :test="testing">3</span>',
      "<span><em>4</span></em>",
      "<span>5",
      "6</span>",
      "<span>7< /span>",
      "<span>8</ span>",
      "<span novalue>9</span>",
      '<span ="noattr">10</span>',
      '<span ::="test">11</span>',
      '<span xmlns:="urn:x-test:test">12</span>',
      '<span xmlns:xmlns="">13</span>',
      "<span data-test=testing>14</span>",
      "15<span",
      '<8:test xmlns:8="urn:x-test:test">16</8:test>',
      '<span xmlns:p1 xmlns:p2="urn:x-test:test"/>17',
    ];
    const badCounts = badFragments.map((fragment) => {
      const src = prologue + fragment + epilogue;
      const errDoc = parser.parseFromString(src, "application/xhtml+xml");
      return errDoc.getElementsByTagName("parsererror").length;
    });

    const parseCdata = (text: string) =>
      parser.parseFromString("<rss><title><![CDATA[" + text + "]]></title></rss>", "text/xml");
    const loneDoc = parseCdata("broken " + String.fromCharCode(0xd83c));
    const pair = String.fromCharCode(0xd83d, 0xdd25);
    const pairDoc = parseCdata("works " + pair);

    const dt = subsetDoc.doctype;
    const rootEl = subsetDoc.documentElement;
    const kelvinDoc = parser.parseFromString(
      '<root><unmatch xml:lang="&#x212A;o"/></root>',
      "text/xml",
    );
    const kelvinMatch = kelvinDoc.evaluate(
      'lang("ko")',
      kelvinDoc.documentElement!.firstChild!,
      null,
      XPathResult.BOOLEAN_TYPE,
      null,
    ).booleanValue;

    return {
      omittedFound: omittedSys.getElementById("test") !== null,
      emptyFound: emptySys.getElementById("test") !== null,
      quotedFound: quotedSys.getElementById("test") !== null,
      doctype: dt ? [dt.name, dt.publicId, dt.systemId] : null,
      serializedRoot: rootEl ? serializer.serializeToString(rootEl) : null,
      serializedDoctype: dt ? serializer.serializeToString(dt) : null,
      allBadHaveOneError: badCounts.every((n) => n === 1),
      loneRoot: loneDoc.documentElement?.localName,
      loneText: loneDoc.querySelector("title")?.textContent,
      pairRoot: pairDoc.documentElement?.localName,
      pairText: pairDoc.querySelector("title")?.textContent,
      expectedPair: "works " + pair,
      kelvinMatch,
    };
  });

  expect(result).toEqual({
    omittedFound: false,
    emptyFound: true,
    quotedFound: true,
    doctype: ["foo", "", ""],
    serializedRoot: "<foo>y</foo>",
    serializedDoctype: "<!DOCTYPE foo>",
    allBadHaveOneError: true,
    loneRoot: "rss",
    loneText: "broken \uFFFD",
    pairRoot: "rss",
    pairText: result.expectedPair,
    expectedPair: result.expectedPair,
    kelvinMatch: false,
  });
}, 60_000);

test("DOMParser HTML ParsedElement resyncs and canonicalizes inline style attributes", async ({
  page,
}) => {
  await setContent(page, "<!doctype html><html><body></body></html>");
  const result = await page.evaluate(() => {
    const doc = new DOMParser().parseFromString('<div style="color: red">Foo</div>', "text/html");
    const div = doc.querySelector("div") as HTMLElement;
    const style = div.style;
    const initial = [style.cssText, style.color, div.getAttribute("style")];

    div.setAttribute("style", "color:: invalid");
    const invalid = [style.cssText, style.color, div.getAttribute("style")];

    div.setAttribute("style", "color: green");
    const valid = [style.cssText, style.color, div.getAttribute("style")];

    style.backgroundColor = "blue";
    const updated = [style.cssText, style.color, div.getAttribute("style")];

    div.removeAttribute("style");
    const removed = [style.cssText, style.color, div.getAttribute("style")];

    const varDiv = doc.createElement("div");
    varDiv.setAttribute("style", "font: var(--a);");
    const varShorthand = varDiv.style.cssText;

    return { initial, invalid, valid, updated, removed, varShorthand };
  });

  expect(result).toEqual({
    initial: ["color: red;", "red", "color: red"],
    invalid: ["", "", "color:: invalid"],
    valid: ["color: green;", "green", "color: green"],
    updated: [
      "color: green; background-color: blue;",
      "green",
      "color: green; background-color: blue;",
    ],
    removed: ["", "", null],
    varShorthand: "font: var(--a);",
  });
}, 60_000);

test("DOMParser inherits bound document URL across realms and iframe navigations", async ({
  page,
}) => {
  await page.setRequestInterception(true);
  page.on("request", (req) => {
    const url = req.url();
    if (url === "https://ks.invalid/domparsing-url-host.html") {
      return void req.respond({
        status: 200,
        contentType: "text/html",
        body: "<!doctype html><html><body></body></html>",
      });
    }
    if (url.startsWith("https://ks.invalid/blank.html")) {
      return void req.respond({
        status: 200,
        contentType: "text/html",
        body: "<!doctype html><html><body>blank</body></html>",
      });
    }
    return void req.continue();
  });

  await page.goto("https://ks.invalid/domparsing-url-host.html", {
    waitUntil: "load",
    timeout: 30_000,
  });

  const result = await page.evaluate(async () => {
    const types: DOMParserSupportedType[] = [
      "text/html",
      "text/xml",
      "application/xml",
      "application/xhtml+xml",
      "image/svg+xml",
    ];
    const iframe = document.createElement("iframe");
    const waitLoad = () =>
      new Promise<void>((resolve) => {
        iframe.onload = () => resolve();
      });

    let loaded = waitLoad();
    iframe.src = "/blank.html?1";
    document.body.appendChild(iframe);
    await loaded;

    const child = iframe.contentWindow as Window & { DOMParser: typeof DOMParser };
    const url1 = child.document.URL;
    const dpBeforeNav = new child.DOMParser();

    const beforeNav = types.map((type) => {
      const parentDp = new DOMParser();
      const childDp = new child.DOMParser();
      return {
        type,
        parent: parentDp.parseFromString("<html></html>", type).URL === document.URL,
        child: childDp.parseFromString("<html></html>", type).URL === url1,
        parentWithChildMethod:
          child.DOMParser.prototype.parseFromString.call(parentDp, "<html></html>", type).URL ===
          document.URL,
        childWithParentMethod:
          DOMParser.prototype.parseFromString.call(childDp, "<html></html>", type).URL === url1,
      };
    });

    loaded = waitLoad();
    iframe.src = "/blank.html?2";
    await loaded;

    const url2 = child.document.URL;
    const afterNav = types.map((type) => ({
      type,
      crossingNav: dpBeforeNav.parseFromString("<html></html>", type).URL === url1,
      afterNav: new child.DOMParser().parseFromString("<html></html>", type).URL === url2,
    }));

    return { url1, url2, beforeNav, afterNav };
  });

  expect(result.url1).toBe("https://ks.invalid/blank.html?1");
  expect(result.url2).toBe("https://ks.invalid/blank.html?2");
  for (const row of result.beforeNav) {
    expect(row).toEqual({
      type: row.type,
      parent: true,
      child: true,
      parentWithChildMethod: true,
      childWithParentMethod: true,
    });
  }
  for (const row of result.afterNav) {
    expect(row).toEqual({
      type: row.type,
      crossingNav: true,
      afterNav: true,
    });
  }
}, 60_000);

test("DOMParser HTML elements match HTML*Element instanceof checks and rawtext noembed", async ({
  page,
}) => {
  await setContent(page, "<!doctype html><html><body></body></html>");
  const result = await page.evaluate(() => {
    const parser = new DOMParser();
    const doc = parser.parseFromString(
      '<html id="root"><head></head><body></body></html>',
      "text/html",
    );
    const root = doc.documentElement!;
    const noscriptDoc = parser.parseFromString(
      '<body><noscript><p id="test1">test1<p id="test2">test2</noscript>',
      "text/html",
    );
    const p1 = noscriptDoc.body!.firstChild!.childNodes[0] as Element;
    const p2 = noscriptDoc.body!.firstChild!.childNodes[1] as Element;
    const noembedDoc = parser.parseFromString("<noembed>&lt;a&gt;</noembed>", "text/html");
    const xmlDoc = parser.parseFromString("<p/>", "text/xml");

    return {
      rootIsHtml: root instanceof HTMLHtmlElement,
      rootIsHtmlElement: root instanceof HTMLElement,
      rootIsNotParagraph: !(root instanceof HTMLParagraphElement),
      rootId: root.id,
      p1IsParagraph: p1 instanceof HTMLParagraphElement,
      p1Id: p1.id,
      p2IsParagraph: p2 instanceof HTMLParagraphElement,
      p2Id: p2.id,
      noembedText: noembedDoc.querySelector("noembed")?.textContent,
      xmlNotHtml: !(xmlDoc.documentElement instanceof HTMLElement),
      xmlNotParagraph: !(xmlDoc.documentElement instanceof HTMLParagraphElement),
    };
  });

  expect(result).toEqual({
    rootIsHtml: true,
    rootIsHtmlElement: true,
    rootIsNotParagraph: true,
    rootId: "root",
    p1IsParagraph: true,
    p1Id: "test1",
    p2IsParagraph: true,
    p2Id: "test2",
    noembedText: "&lt;a&gt;",
    xmlNotHtml: true,
    xmlNotParagraph: true,
  });
}, 60_000);

test("ParsedElement XML mutations, setAttributeNS, and Attr XMLSerializer", async ({ page }) => {
  await setContent(page, "<!doctype html><html><body></body></html>");
  const result = await page.evaluate(() => {
    const parser = new DOMParser();
    const serializer = new XMLSerializer();

    const xml = parser.parseFromString("<root><a/><b/></root>", "text/xml");
    const root = xml.documentElement!;
    let innerHtmlErr = "";
    try {
      root.firstElementChild!.innerHTML = "x</foo--><!--y";
    } catch (err) {
      innerHtmlErr = err instanceof DOMException ? err.name : String(err);
    }

    const c = xml.createElementNS(null, "c");
    root.insertBefore(c, root.lastChild);
    const d = xml.createElementNS(null, "d");
    const replaced = root.replaceChild(d, root.firstChild!);

    d.setAttributeNS("urn:example", "p:k", "v");
    const attrValueViaNs = d.getAttributeNS("urn:example", "k");
    const serializedXml = serializer.serializeToString(root);

    const liveAttr = document.createAttribute("data-x");
    liveAttr.value = "123";
    const serializedAttr = serializer.serializeToString(liveAttr);

    return {
      innerHtmlErr,
      replacedTag: (replaced as Element).localName,
      attrValueViaNs,
      serializedXml,
      serializedAttr,
    };
  });

  expect(result).toEqual({
    innerHtmlErr: "SyntaxError",
    replacedTag: "a",
    attrValueViaNs: "v",
    serializedXml: '<root><d xmlns:p="urn:example" p:k="v"/><c/><b/></root>',
    serializedAttr: "",
  });
}, 60_000);
