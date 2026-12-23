// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const PAGE = `<!doctype html><html><head><title>XPath</title>
<link rel="stylesheet" href="/a.css"><link as="fetch" rel="preload" href="/maps/preview?pb=1">
<script>
  window.__init = document.evaluate("//link[@as='fetch' and @rel='preload']", document.head, null,
    XPathResult.FIRST_ORDERED_NODE_TYPE, null).singleNodeValue.getAttribute("href");
  try { document.evaluate("//li", document, null, XPathResult.NUMBER_TYPE, null).singleNodeValue; window.__native = "no error"; }
  catch (e) { window.__native = e.name; }
</script></head>
<body><h1 id="top">Title  here </h1>
<nav><a href="/one" id="b">One</a> <a HREF="/two" id="c">Two</a></nav>
<ul id="list"><li>1</li><li>2</li><li>3</li><li>4</li></ul>
<p>alpha<!-- note -->beta</p>
<svg><circle r="1"></circle></svg>
</body></html>`;

const PROBE = `(() => {
  const X = XPathResult;
  const ev = (e, t = 0, ctx = document) => document.evaluate(e, ctx, null, t, null);
  const snap = (e, ctx) => { const r = ev(e, X.ORDERED_NODE_SNAPSHOT_TYPE, ctx); return Array.from({ length: r.snapshotLength }, (_, i) => r.snapshotItem(i)); };
  const text = (nodes) => nodes.map((n) => n.nodeType === 2 ? n.value : n.textContent);
  const err = (f) => { try { f(); return "no error"; } catch (e) { return e.name; } };
  const it = ev("//li", X.ORDERED_NODE_ITERATOR_TYPE);
  const first = it.iterateNext().textContent;
  const second = it.iterateNext().textContent;
  document.getElementById("list").appendChild(document.createElement("li"));
  const invalid = it.invalidIteratorState;
  const afterMutation = err(() => it.iterateNext());
  document.getElementById("list").lastChild.remove();
  return {
    init: window.__init,
    nativeWrongAccessor: window.__native,
    globals: [typeof XPathResult, X.FIRST_ORDERED_NODE_TYPE, typeof XPathEvaluator, typeof XPathExpression],
    anyType: ev("//li").resultType,
    upperCase: snap("//LI").length,
    svgUnprefixed: snap("//svg").length,
    svgByLocalName: snap("//*[local-name()='svg']").length,
    positions: text(snap("//li[position() > 2]")),
    lastItem: text(snap("//li[last()]")),
    reverseAxis: text(snap("//li[3]/preceding-sibling::li[1]")),
    ancestor: snap("//a[1]/ancestor::*[1]")[0].localName,
    union: snap("//p | //h1").map((n) => n.localName),
    attrs: text(snap("//a/@href")),
    attrCaseInsensitive: text(snap("//a[@HREF='/two']")),
    textNodes: text(snap("//p/text()")),
    relative: text(snap("li[2]", document.getElementById("list"))),
    parent: snap("..", document.getElementById("list"))[0].localName,
    ids: text(snap("id('c b')")),
    count: ev("count(//li)", X.NUMBER_TYPE).numberValue,
    string: ev("string(//h1)", X.STRING_TYPE).stringValue,
    normalized: ev("normalize-space(//h1)", X.STRING_TYPE).stringValue,
    boolean: ev("boolean(//nav) and not(//table)", X.BOOLEAN_TYPE).booleanValue,
    substring: ev("substring('12345', 1.5, 2.6)", X.STRING_TYPE).stringValue,
    translate: ev("translate('bar', 'abc', 'ABC')", X.STRING_TYPE).stringValue,
    sum: ev("sum(//li)", X.NUMBER_TYPE).numberValue,
    arithmetic: ev("7 mod 3 + 2 * 3 div 4 - -1", X.NUMBER_TYPE).numberValue,
    infinity: ev("string(1 div 0)", X.STRING_TYPE).stringValue,
    bigNumber: ev("string(1000000 * 1000000 * 1000000000)", X.STRING_TYPE).stringValue,
    compareSets: ev("//li = 3", X.BOOLEAN_TYPE).booleanValue,
    expression: document.createExpression("//a").evaluate(document, X.ORDERED_NODE_SNAPSHOT_TYPE).snapshotLength,
    evaluator: new XPathEvaluator().evaluate("name(//nav/*[2])", document, null, X.STRING_TYPE, null).stringValue,
    iterator: [first, second, invalid, afterMutation],
    syntaxError: err(() => ev("//[")),
    namespaceError: err(() => ev("//x:y")),
    typeError: err(() => ev("count(//li)", X.ORDERED_NODE_SNAPSHOT_TYPE)),
    illegalConstructor: err(() => new XPathResult()),
  };
})()`;

test("document.evaluate answers as Chrome does, during parse and after", async ({ page }) => {
  await setContent(page, PAGE);
  const r = (await page.evaluate(PROBE)) as Record<string, unknown>;
  expect(r).toEqual({
    init: "/maps/preview?pb=1",
    nativeWrongAccessor: "TypeError",
    globals: ["function", 9, "function", "function"],
    anyType: 4,
    upperCase: 4,
    svgUnprefixed: 0,
    svgByLocalName: 1,
    positions: ["3", "4"],
    lastItem: ["4"],
    reverseAxis: ["2"],
    ancestor: "nav",
    union: ["h1", "p"],
    attrs: ["/one", "/two"],
    attrCaseInsensitive: ["Two"],
    textNodes: ["alpha", "beta"],
    relative: ["2"],
    parent: "body",
    ids: ["One", "Two"],
    count: 4,
    string: "Title  here ",
    normalized: "Title here",
    boolean: true,
    substring: "234",
    translate: "BAr",
    sum: 10,
    arithmetic: 3.5,
    infinity: "Infinity",
    bigNumber: "1000000000000000000000",
    compareSets: true,
    expression: 2,
    evaluator: "a",
    iterator: ["1", "2", true, "InvalidStateError"],
    syntaxError: "SyntaxError",
    namespaceError: "NamespaceError",
    typeError: "TypeError",
    illegalConstructor: "TypeError",
  });
}, 60_000);

test("document.evaluate reuses a supplied XPathResult", async ({ page }) => {
  await setContent(
    page,
    `<p id="first">first</p><p id="second">second</p>
    <script>
      window.__bigintXPathType = () => {
        try {
          document.evaluate("count(//p)", document, null, BigInt(1), null);
          return "";
        } catch (error) {
          return error.name;
        }
      };
    </script>`,
  );

  const actual = await page.evaluate(() => {
    const result = document.evaluate(
      "//p",
      document,
      null,
      XPathResult.ORDERED_NODE_SNAPSHOT_TYPE,
      null,
    );
    const reused = document.evaluate(
      "//p[@id='second']",
      document,
      null,
      XPathResult.ORDERED_NODE_SNAPSHOT_TYPE,
      result,
    );
    let invalidResult = "";
    try {
      document.evaluate("//p", document, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, {} as never);
    } catch (error) {
      invalidResult = (error as Error).name;
    }
    const coercedTypes = [
      document.evaluate("count(//p)", document, null, 1.9 as never, null).resultType,
      document.evaluate("count(//p)", document, null, 65_536 as never, null).resultType,
    ];
    return {
      sameObject: reused === result,
      snapshotLength: result.snapshotLength,
      secondId: (result.snapshotItem(0) as Element | null)?.id ?? null,
      invalidResult,
      coercedTypes,
    };
  });

  const bigintType = await page.evaluate("window.__bigintXPathType()");
  expect({ ...actual, bigintType }).toEqual({
    sameObject: true,
    snapshotLength: 1,
    secondId: "second",
    invalidResult: "TypeError",
    bigintType: "TypeError",
    coercedTypes: [1, 1],
  });
}, 60_000);

test("XPathResult constants are read-only on the interface and its prototype", async ({ page }) => {
  await setContent(page, "<ul><li>1</li></ul>");
  const r = await page.evaluate(`(() => {
    const res = document.evaluate("//li", document, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null);
    XPathResult.ANY_TYPE = 42;
    res.NUMBER_TYPE = 42;
    return [res.ORDERED_NODE_SNAPSHOT_TYPE, XPathResult.prototype.FIRST_ORDERED_NODE_TYPE, XPathResult.ANY_TYPE, res.NUMBER_TYPE];
  })()`);
  expect(r).toEqual([7, 9, 0, 1]);
}, 60_000);

test("XPathNSResolver preserves callback semantics and converts return values", async ({
  page,
}) => {
  await setContent(page, "<root></root>");

  const result = await page.evaluate(() => {
    let gets = 0;
    let calls = 0;
    let correctThis = true;
    let resolvedPrefix = "";
    const lookup = function (this: unknown, prefix: string) {
      calls++;
      correctThis = correctThis && this === resolver;
      resolvedPrefix = prefix;
      return "";
    };
    const resolver = {
      get lookupNamespaceURI() {
        gets++;
        return lookup;
      },
    };
    const evaluate = (namespaceResolver: unknown) =>
      document.evaluate(
        "/foo:bar",
        document.documentElement,
        namespaceResolver as never,
        XPathResult.ORDERED_NODE_SNAPSHOT_TYPE,
        null,
      );

    const emptyNamespace = evaluate(resolver).snapshotLength;
    evaluate(resolver);
    const primitiveReturns = [0, false].map((value) => evaluate(() => value).resultType);
    const nullishErrors = [null, undefined].map((value) => {
      try {
        evaluate(() => value);
        return "no error";
      } catch (error) {
        return (error as DOMException).name;
      }
    });
    let symbolError = "";
    try {
      evaluate(() => Symbol("namespace"));
    } catch (error) {
      symbolError = (error as Error).name;
    }
    return {
      gets,
      calls,
      correctThis,
      resolvedPrefix,
      emptyNamespace,
      primitiveReturns,
      nullishErrors,
      symbolError,
    };
  });

  expect(result).toEqual({
    gets: 2,
    calls: 2,
    correctThis: true,
    resolvedPrefix: "foo",
    emptyNamespace: 0,
    primitiveReturns: [7, 7],
    nullishErrors: ["NamespaceError", "NamespaceError"],
    symbolError: "NamespaceError",
  });
}, 60_000);

test("XPath id() searches the parsed XML document tree", async ({ page }) => {
  await setContent(page, "<div></div>");
  const result = await page.evaluate(() => {
    const xml = new DOMParser().parseFromString(
      '<root><item id="first"></item><item id="second"></item></root>',
      "text/xml",
    );
    const selectIds = (expression: string) => {
      const result = xml.evaluate(
        expression,
        xml.documentElement,
        null,
        XPathResult.ORDERED_NODE_SNAPSHOT_TYPE,
        null,
      );
      return Array.from({ length: result.snapshotLength }, (_, i) =>
        (result.snapshotItem(i) as Element | null)?.getAttribute("id"),
      );
    };
    return {
      contentType: xml.contentType,
      treeIds: selectIds("//item"),
      idIds: selectIds('id("first second")'),
    };
  });

  expect(result).toEqual({
    contentType: "text/xml",
    treeIds: ["first", "second"],
    idIds: ["first", "second"],
  });
}, 60_000);

test("DOMParser XPath resolvers resolve parsed namespace declarations", async ({ page }) => {
  await setContent(page, "<div></div>");

  const namespaces = await page.evaluate(() => {
    const xml = new DOMParser().parseFromString(
      '<html xmlns:p="urn:example"><body><item></item></body></html>',
      "text/xml",
    );
    const root = xml.documentElement;
    const item = xml.querySelector("item");
    if (!root || !item) throw new Error("Parsed XML document is missing its root or item");
    return [
      xml.createNSResolver(xml).lookupNamespaceURI("p"),
      xml.createNSResolver(root).lookupNamespaceURI("p"),
      xml.createNSResolver(item).lookupNamespaceURI("p"),
      xml.createNSResolver(item).lookupNamespaceURI("missing"),
    ];
  });

  expect(namespaces).toEqual(["urn:example", "urn:example", "urn:example", null]);
}, 60_000);

test("HTML-parsed SVG attributes retain their namespace in XPath", async ({ page }) => {
  await setContent(
    page,
    `<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink"><path id="target" xlink:href="#source"></path></svg>`,
  );
  const result = await page.evaluate(() => {
    const path = document.querySelector("path")!;
    const attr = path.getAttributeNode("xlink:href");
    const selected = document.evaluate(
      "//svg:path[@xlink:href]",
      document,
      (prefix) =>
        prefix === "xlink"
          ? "http://www.w3.org/1999/xlink"
          : prefix === "svg"
            ? "http://www.w3.org/2000/svg"
            : null,
      XPathResult.FIRST_ORDERED_NODE_TYPE,
      null,
    ).singleNodeValue;
    return {
      attr: attr && [attr.name, attr.prefix, attr.localName, attr.namespaceURI, attr.value],
      value: path.getAttributeNS("http://www.w3.org/1999/xlink", "href"),
      selectedPath: selected === path,
    };
  });

  expect(result).toEqual({
    attr: ["xlink:href", "xlink", "href", "http://www.w3.org/1999/xlink", "#source"],
    value: "#source",
    selectedPath: true,
  });
}, 60_000);

test("an Object.prototype member name is not an XPath function", async ({ page }) => {
  await setContent(page, "<ul><li>1</li></ul>");
  const r =
    await page.evaluate(`["constructor()", "toString()", "hasOwnProperty('x')", "__proto__()"].map((e) => {
    try { document.evaluate(e, document, null, 0, null); return "no error"; }
    catch (err) { return err instanceof DOMException ? err.name : "not a DOMException: " + err; }
  })`);
  expect(r).toEqual(["SyntaxError", "SyntaxError", "SyntaxError", "SyntaxError"]);
}, 60_000);

const FIXTURE =
  `<!doctype html><html><head><title>XPath</title></head><body><div id="root">` +
  `<ul id="list1" class="list"><li id="l1" class="x">one</li><li id="l2">two <span class="s" id="s2">2a</span></li><li id="l3" class="x">three</li><li id="l4">four</li></ul>` +
  `<ul id="list2"><li id="m1" class="x">five</li><li id="m2">six</li></ul>` +
  `<table id="tbl"><tbody><tr id="r1"><td id="c1">A</td><td id="c2">B</td></tr><tr id="r2"><td id="c3">C</td><td id="c4">D</td></tr></tbody></table>` +
  `<p id="p1">alpha<!-- note -->beta<span id="sp">gamma</span></p>` +
  `<div id="x"><span id="xs">inside</span></div>` +
  `<div id="y"><p id="yp"><span id="ys">deep</span></p></div>` +
  `<a id="a1" href="/one">link1</a><a id="a2" href="/two">link2</a><a id="a3">link3</a>` +
  `<svg id="svg1"><circle id="circle1" r="1"></circle><g id="g1"><rect id="rect1"></rect></g></svg>` +
  `<template id="tpl"><span id="tplspan">tpl</span></template>` +
  `</div></body></html>`;

test("XPath results agree across document, detached and XML trees", async ({ page }) => {
  await setContent(page, FIXTURE);
  const r = await page.evaluate(`(() => {
    const detached = document.createElement('div');
    detached.id = 'detached';
    const dul = document.createElement('ul');
    dul.id = 'dul';
    const d1 = document.createElement('li');
    d1.id = 'd1'; d1.className = 'x'; d1.textContent = 'd-one';
    const d2 = document.createElement('li');
    d2.id = 'd2'; d2.textContent = 'd-two';
    dul.appendChild(d1); dul.appendChild(d2); detached.appendChild(dul);
    const xml = new DOMParser().parseFromString(
      '<root><item id="i1">a</item><group><item id="i2">b</item></group></root>', 'text/xml');
    const run = (expr, ctx) => typeof ctx.evaluate === 'function'
      ? ctx.evaluate(expr, ctx, null, XPathResult.ANY_TYPE, null)
      : document.evaluate(expr, ctx, null, XPathResult.ANY_TYPE, null);
    const label = (n) => {
      if (n.nodeType === 1) return n.localName + (n.id ? '#' + n.id : '');
      if (n.nodeType === 2) return '@' + n.name + '=' + n.value;
      if (n.nodeType === 3) return 'text(' + JSON.stringify(n.data) + ')';
      if (n.nodeType === 8) return 'comment(' + JSON.stringify(n.data) + ')';
      if (n.nodeType === 9) return '#document';
      return n.nodeType + ':' + (n.nodeName || '');
    };
    const describe = (expr, ctx) => {
      const res = run(expr, ctx);
      if (res.resultType === XPathResult.NUMBER_TYPE) return 'number:' + res.numberValue;
      if (res.resultType === XPathResult.STRING_TYPE) return 'string:' + res.stringValue;
      if (res.resultType === XPathResult.BOOLEAN_TYPE) return 'boolean:' + res.booleanValue;
      if (res.resultType === XPathResult.UNORDERED_NODE_ITERATOR_TYPE) {
        const items = [];
        for (let n = res.iterateNext(); n !== null; n = res.iterateNext()) items.push(label(n));
        return 'nodes:' + items.length + ':' + items.join(',');
      }
      return 'type:' + res.resultType;
    };
    const out = {};
    const expressions = [
      "//li", "//li[1]", "//li[last()]", "//li[position()=2]", "(//li)[2]",
      "//ul/li[2]", "//*[@id='x']", "//div//span", "//div[span]", "//div[count(span)]",
      "//div[count(span)=1]", "//li[string-length(.)]", "//a[@href][1]", "//text()",
      "//comment()", "//@id", "//li[//ul[position()=1]]", "//*[self::li or self::p]",
      "id('x')//li", "id('list1')//li", "id('l1 l3')", "//span/ancestor::*",
      "//span/ancestor::*[1]", "//span/ancestor-or-self::*", "//li[1]/following::*",
      "//li[1]/following::li[1]", "//li[1]/ancestor::ul[1]",
      "//li[last()]/preceding::td[1]", "count(//*)", "//ul", "//ul/li",
      "//li[@class='x']", "//li[@class='x'][2]", "//li[2]/preceding-sibling::li",
      "//li[last()]/following-sibling::*", "//td/preceding::li", "//table//td[2]",
      "//tr[2]/td", "//li/text()", "//p/node()", "//p/*[1]", "//@href", "//a/@href",
      "//a[@HREF='/two']", "//*[local-name()='circle']", "//li[not(@class)]",
      "//li[contains(.,'o')]", "//li[position()=last()]", "//li[position()>2]",
      "//li[last()-1]", "//li[count(span)]", "//li[string-length(.)>3]", "//div[span][1]",
      "count(//li)", "count(//@*)", "//li | //td", "//ul/li[1]/following-sibling::li[2]",
      "//tr/td[last()]", "//td[text()='B']", "//nonexistent", "//p//text()",
      "//comment()/following::span", "//li/..", "//span[2]", "(//span)[2]",
      "//*[@id='x']//span", "//ul[1]", "(//ul)[1]", "//*[local-name()='svg']//*",
      "//template", "//*[@id='tplspan']", "//*[@id='rect1']"
    ];
    for (const expr of expressions) out[expr] = describe(expr, document);
    out['element:.//li'] = describe('.//li', document.getElementById('list1'));
    out['element:.'] = describe('.', document.getElementById('list1'));
    out['element:descendant::li'] = describe('descendant::li', document.getElementById('list1'));
    out['detached:.//li'] = describe('.//li', detached);
    out['detached://li'] = describe('//li', detached);
    out["detached:id('d2')"] = describe("id('d2')", detached);
    out['xml://item'] = describe('//item', xml);
    out['xml://item[1]'] = describe('//item[1]', xml);
    out['xml:(//item)[2]'] = describe('(//item)[2]', xml);
    out['xml:.//item'] = describe('.//item', xml.documentElement);
    out['xml:id("i1 i2")'] = describe('id("i1 i2")', xml);
    return out;
  })()`);
  expect(r).toEqual({
    "//li": "nodes:6:li#l1,li#l2,li#l3,li#l4,li#m1,li#m2",
    "//li[1]": "nodes:2:li#l1,li#m1",
    "//li[last()]": "nodes:2:li#l4,li#m2",
    "//li[position()=2]": "nodes:2:li#l2,li#m2",
    "(//li)[2]": "nodes:1:li#l2",
    "//ul/li[2]": "nodes:2:li#l2,li#m2",
    "//*[@id='x']": "nodes:1:div#x",
    "//div//span": "nodes:5:span#s2,span#sp,span#xs,span#ys,span#tplspan",
    "//div[span]": "nodes:1:div#x",
    "//div[count(span)]": "nodes:1:div#x",
    "//div[count(span)=1]": "nodes:1:div#x",
    "//li[string-length(.)]": "nodes:1:li#l4",
    "//a[@href][1]": "nodes:1:a#a1",
    "//text()":
      'nodes:21:text("XPath"),text("one"),text("two "),text("2a"),text("three"),text("four"),text("five"),text("six"),text("A"),text("B"),text("C"),text("D"),text("alpha"),text("beta"),text("gamma"),text("inside"),text("deep"),text("link1"),text("link2"),text("link3"),text("tpl")',
    "//comment()": 'nodes:1:comment(" note ")',
    "//@id":
      "nodes:33:@id=root,@id=list1,@id=l1,@id=l2,@id=s2,@id=l3,@id=l4,@id=list2,@id=m1,@id=m2,@id=tbl,@id=r1,@id=c1,@id=c2,@id=r2,@id=c3,@id=c4,@id=p1,@id=sp,@id=x,@id=xs,@id=y,@id=yp,@id=ys,@id=a1,@id=a2,@id=a3,@id=svg1,@id=circle1,@id=g1,@id=rect1,@id=tpl,@id=tplspan",
    "//li[//ul[position()=1]]": "nodes:6:li#l1,li#l2,li#l3,li#l4,li#m1,li#m2",
    "//*[self::li or self::p]": "nodes:8:li#l1,li#l2,li#l3,li#l4,li#m1,li#m2,p#p1,p#yp",
    "id('x')//li": "nodes:0:",
    "id('list1')//li": "nodes:4:li#l1,li#l2,li#l3,li#l4",
    "id('l1 l3')": "nodes:2:li#l1,li#l3",
    "//span/ancestor::*":
      "nodes:10:html,body,div#root,ul#list1,li#l2,p#p1,div#x,div#y,p#yp,template#tpl",
    "//span/ancestor::*[1]": "nodes:5:li#l2,p#p1,div#x,p#yp,template#tpl",
    "//span/ancestor-or-self::*":
      "nodes:15:html,body,div#root,ul#list1,li#l2,span#s2,p#p1,span#sp,div#x,span#xs,div#y,p#yp,span#ys,template#tpl,span#tplspan",
    "//li[1]/following::*":
      "nodes:31:li#l2,span#s2,li#l3,li#l4,ul#list2,li#m1,li#m2,table#tbl,tbody,tr#r1,td#c1,td#c2,tr#r2,td#c3,td#c4,p#p1,span#sp,div#x,span#xs,div#y,p#yp,span#ys,a#a1,a#a2,a#a3,svg#svg1,circle#circle1,g#g1,rect#rect1,template#tpl,span#tplspan",
    "//li[1]/following::li[1]": "nodes:2:li#l2,li#m2",
    "//li[1]/ancestor::ul[1]": "nodes:2:ul#list1,ul#list2",
    "//li[last()]/preceding::td[1]": "nodes:0:",
    "count(//*)": "number:38",
    "//ul": "nodes:2:ul#list1,ul#list2",
    "//ul/li": "nodes:6:li#l1,li#l2,li#l3,li#l4,li#m1,li#m2",
    "//li[@class='x']": "nodes:3:li#l1,li#l3,li#m1",
    "//li[@class='x'][2]": "nodes:1:li#l3",
    "//li[2]/preceding-sibling::li": "nodes:2:li#l1,li#m1",
    "//li[last()]/following-sibling::*": "nodes:0:",
    "//td/preceding::li": "nodes:6:li#l1,li#l2,li#l3,li#l4,li#m1,li#m2",
    "//table//td[2]": "nodes:2:td#c2,td#c4",
    "//tr[2]/td": "nodes:2:td#c3,td#c4",
    "//li/text()":
      'nodes:6:text("one"),text("two "),text("three"),text("four"),text("five"),text("six")',
    "//p/node()": 'nodes:5:text("alpha"),comment(" note "),text("beta"),span#sp,span#ys',
    "//p/*[1]": "nodes:2:span#sp,span#ys",
    "//@href": "nodes:2:@href=/one,@href=/two",
    "//a/@href": "nodes:2:@href=/one,@href=/two",
    "//a[@HREF='/two']": "nodes:1:a#a2",
    "//*[local-name()='circle']": "nodes:1:circle#circle1",
    "//li[not(@class)]": "nodes:3:li#l2,li#l4,li#m2",
    "//li[contains(.,'o')]": "nodes:3:li#l1,li#l2,li#l4",
    "//li[position()=last()]": "nodes:2:li#l4,li#m2",
    "//li[position()>2]": "nodes:2:li#l3,li#l4",
    "//li[last()-1]": "nodes:2:li#l3,li#m1",
    "//li[count(span)]": "nodes:0:",
    "//li[string-length(.)>3]": "nodes:4:li#l2,li#l3,li#l4,li#m1",
    "//div[span][1]": "nodes:1:div#x",
    "count(//li)": "number:6",
    "count(//@*)": "number:41",
    "//li | //td": "nodes:10:li#l1,li#l2,li#l3,li#l4,li#m1,li#m2,td#c1,td#c2,td#c3,td#c4",
    "//ul/li[1]/following-sibling::li[2]": "nodes:1:li#l3",
    "//tr/td[last()]": "nodes:2:td#c2,td#c4",
    "//td[text()='B']": "nodes:1:td#c2",
    "//nonexistent": "nodes:0:",
    "//p//text()": 'nodes:4:text("alpha"),text("beta"),text("gamma"),text("deep")',
    "//comment()/following::span": "nodes:4:span#sp,span#xs,span#ys,span#tplspan",
    "//li/..": "nodes:2:ul#list1,ul#list2",
    "//span[2]": "nodes:0:",
    "(//span)[2]": "nodes:1:span#sp",
    "//*[@id='x']//span": "nodes:1:span#xs",
    "//ul[1]": "nodes:1:ul#list1",
    "(//ul)[1]": "nodes:1:ul#list1",
    "//*[local-name()='svg']//*": "nodes:3:circle#circle1,g#g1,rect#rect1",
    "//template": "nodes:1:template#tpl",
    "//*[@id='tplspan']": "nodes:1:span#tplspan",
    "//*[@id='rect1']": "nodes:1:rect#rect1",
    "element:.//li": "nodes:4:li#l1,li#l2,li#l3,li#l4",
    "element:.": "nodes:1:ul#list1",
    "element:descendant::li": "nodes:4:li#l1,li#l2,li#l3,li#l4",
    "detached:.//li": "nodes:2:li#d1,li#d2",
    "detached://li": "nodes:2:li#d1,li#d2",
    "detached:id('d2')": "nodes:1:li#d2",
    "xml://item": "nodes:2:item#i1,item#i2",
    "xml://item[1]": "nodes:2:item#i1,item#i2",
    "xml:(//item)[2]": "nodes:1:item#i2",
    "xml:.//item": "nodes:2:item#i1,item#i2",
    'xml:id("i1 i2")': "nodes:2:item#i1,item#i2",
  });
}, 60_000);

test("XPath queries over a large page return the same result", async ({ page }) => {
  const lists = Array.from({ length: 200 }, (_, i) => {
    const items = Array.from({ length: 100 }, (_, j) => {
      const id = i === 199 && j === 99 ? ' id="last"' : "";
      return `<li${id} class="x">${i}-${j}</li>`;
    }).join("");
    return `<ul id="u${i}">${items}</ul>`;
  }).join("");
  await setContent(page, `<!doctype html><html><body>${lists}</body></html>`);
  const r = await page.evaluate(`(() => {
    const last = document.evaluate("//*[@id='last']", document, null,
      XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null);
    const xs = document.evaluate("//li[@class='x']", document, null,
      XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null);
    return {
      lastLength: last.snapshotLength,
      lastId: last.snapshotItem(0) && last.snapshotItem(0).id,
      xsLength: xs.snapshotLength,
      firstX: xs.snapshotItem(0) && xs.snapshotItem(0).textContent,
      lastX: xs.snapshotItem(xs.snapshotLength - 1) && xs.snapshotItem(xs.snapshotLength - 1).textContent,
    };
  })()`);
  expect(r).toEqual({
    lastLength: 1,
    lastId: "last",
    xsLength: 20_000,
    firstX: "0-0",
    lastX: "199-99",
  });
}, 120_000);

test("an XPath iterator survives paint-only changes and dies on a tree change", async ({
  page,
}) => {
  await setContent(
    page,
    `<div style="height:3000px"><ul><li>1</li><li>2</li></ul><canvas></canvas><p id="p">text</p></div>`,
  );
  const iterator = (name: string) =>
    `window.${name} = document.evaluate("//li", document, null, XPathResult.ORDERED_NODE_ITERATOR_TYPE, null)`;
  await page.evaluate(`(() => {
    ${iterator("__it")};
    document.querySelector("canvas").getContext("2d").fillRect(0, 0, 10, 10);
    window.scrollTo(0, 200);
    getSelection().selectAllChildren(document.getElementById("p"));
  })()`);
  await page.setViewport({ width: 700, height: 500 });
  const paintOnly = await page.evaluate(`(() => {
    const invalid = __it.invalidIteratorState;
    try { return [invalid, __it.iterateNext().textContent]; } catch (e) { return [invalid, e.name]; }
  })()`);
  const treeChanges = await page.evaluate(`(() => {
    const p = document.getElementById("p");
    ${iterator("__attr")}; p.setAttribute("data-x", "1");
    ${iterator("__data")}; p.firstChild.data = "changed";
    ${iterator("__child")}; p.append("more");
    return [__attr.invalidIteratorState, __data.invalidIteratorState, __child.invalidIteratorState];
  })()`);
  expect({ paintOnly, treeChanges }).toEqual({
    paintOnly: [false, "1"],
    treeChanges: [true, true, true],
  });
}, 60_000);
