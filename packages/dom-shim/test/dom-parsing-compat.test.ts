// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Covers the DOMParser XML parser, the DOM-Parsing XML serializer and the dynamic-markup
// helpers. The expectations follow the domparsing WPT files named in each block; where the
// specified DOM-Parsing rule differs from a WPT expectation, the test says so.

import { describe, expect, it } from "vitest";
import {
  PARSERERROR_NS,
  SUPPORTED_DOMPARSER_TYPES,
  XML_MIME_TYPES,
  XmlAttrNode,
  coerceWriteMarkup,
  parseXmlDocument,
  replaceLoneSurrogates,
  serializeNodeToXml,
} from "../src/dom-parsing-compat.js";
import type {
  XmlDocumentNode,
  XmlElementNode,
  XmlSerializableNode,
} from "../src/dom-parsing-compat.js";

const PAGE_URL = "https://example.test/page.html";
const HTML_NS = "http://www.w3.org/1999/xhtml";
const XMLNS_URI = "http://www.w3.org/2000/xmlns/";
const XML_NS = "http://www.w3.org/XML/1998/namespace";
const XLINK_NS = "http://www.w3.org/1999/xlink";

const XML_TYPES = ["text/xml", "application/xml", "application/xhtml+xml", "image/svg+xml"];

class FakeNode {}
class FakeDocument extends FakeNode {}
class FakeXMLDocument extends FakeDocument {}

function parseXml(markup: string, type: string = "text/xml"): XmlDocumentNode {
  return parseXmlDocument(markup, type, PAGE_URL, FakeDocument.prototype);
}

function documentElement(document: XmlDocumentNode): XmlElementNode {
  const element = document.documentElement;
  if (element === null) throw new Error("missing document element");
  return element;
}

function firstChildElement(node: XmlElementNode): XmlElementNode {
  const child = node.children[0];
  if (child === undefined) throw new Error("missing child element");
  return child;
}

function parserErrorCount(document: XmlDocumentNode): number {
  return document.getElementsByTagName("parsererror").length;
}

function serialize(node: unknown): string {
  return serializeNodeToXml(node);
}

function serializeXml(node: XmlSerializableNode): string {
  return serializeNodeToXml(node);
}

function doctypeNode(name: string, publicId: string, systemId: string): XmlSerializableNode {
  return { nodeType: 10, name, publicId, systemId };
}

const XHTML_PROLOGUE =
  '<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Strict//EN"' +
  ' "http://www.w3.org/TR/xhtml1/DTD/xhtml1-strict.dtd">\n' +
  '<html xmlns="http://www.w3.org/1999/xhtml" xml:lang="en" lang="en">\n' +
  "<body>\n";
const XHTML_EPILOGUE = "</body>\n</html>\n";

describe("replaceLoneSurrogates", () => {
  it("returns the input unchanged when no surrogate is present", () => {
    expect(replaceLoneSurrogates("plain text")).toBe("plain text");
  });

  it("replaces an unpaired high or low surrogate with U+FFFD", () => {
    expect(replaceLoneSurrogates(`a${String.fromCharCode(0xd800)}b`)).toBe("a\uFFFDb");
    expect(replaceLoneSurrogates(`a${String.fromCharCode(0xdc00)}b`)).toBe("a\uFFFDb");
    expect(replaceLoneSurrogates(String.fromCharCode(0xd83c))).toBe("\uFFFD");
  });

  it("keeps a valid surrogate pair", () => {
    const pair = String.fromCharCode(0xd83d, 0xdd25);
    expect(replaceLoneSurrogates(`a${pair}b`)).toBe(`a${pair}b`);
  });
});

describe("DOMParser XML documents", () => {
  it("parses a valid document for every XML MIME type", () => {
    for (const type of XML_TYPES) {
      const document = parseXml("<foo/>", type);
      expect(document instanceof FakeDocument).toBe(true);
      expect(document.URL).toBe(PAGE_URL);
      expect(document.documentURI).toBe(PAGE_URL);
      expect(document.baseURI).toBe(PAGE_URL);
      expect(document.characterSet).toBe("UTF-8");
      expect(document.charset).toBe("UTF-8");
      expect(document.inputEncoding).toBe("UTF-8");
      expect(document.contentType).toBe(type);
      expect(document.compatMode).toBe("CSS1Compat");
      expect(document.location).toBeNull();
      const root = documentElement(document);
      expect(root.namespaceURI).toBeNull();
      expect(root.localName).toBe("foo");
      expect(root.tagName).toBe("foo");
    }
  });

  it("is a Document but never an XMLDocument", () => {
    for (const type of XML_TYPES) {
      const document = parseXml("<foo/>", type);
      expect(document instanceof FakeDocument).toBe(true);
      expect(document instanceof FakeXMLDocument).toBe(false);
    }
  });

  it("does not execute scripts and keeps noscript children", () => {
    const markup =
      "<html><head></head><body>" +
      "<script>document.x = 5;</script>" +
      "<noscript><p>test1</p><p>test2</p></noscript>" +
      "</body></html>";
    for (const type of XML_TYPES) {
      const document = parseXml(markup, type);
      expect("x" in document).toBe(false);
      const body = documentElement(document).children[1];
      expect(body.localName).toBe("body");
      expect(body.children[1].localName).toBe("noscript");
      expect(body.children[1].children.length).toBe(2);
      expect(body.children[1].children[0].localName).toBe("p");
      expect(body.children[1].children[1].localName).toBe("p");
      expect(body.children[0].textContent).toBe("document.x = 5;");
    }
  });

  it("parses namespaces, prefixes and default namespaces", () => {
    const document = parseXml(
      '<r xmlns="urn:default" xmlns:p="urn:p"><p:child a="1" p:b="2"/></r>',
    );
    const root = documentElement(document);
    expect(root.namespaceURI).toBe("urn:default");
    expect(root.prefix).toBeNull();
    const child = firstChildElement(root);
    expect(child.namespaceURI).toBe("urn:p");
    expect(child.prefix).toBe("p");
    expect(child.getAttribute("a")).toBe("1");
    expect(child.getAttributeNS("urn:p", "b")).toBe("2");
  });

  it("exposes the document, doctype, text and query APIs", () => {
    const document = parseXml("<!DOCTYPE foo><foo><p>one</p><p>two</p></foo>");
    expect(document.doctype?.name).toBe("foo");
    expect(document.getElementsByTagName("p").length).toBe(2);
    expect(document.getElementsByTagName("*").length).toBe(3);
    expect(document.querySelector("p")?.textContent).toBe("one");
    expect(document.querySelectorAll("foo p").length).toBe(2);
    expect(document.getElementById("missing")).toBeNull();
  });

  it("supports tree mutation and cloning", () => {
    const document = parseXml("<root><a/></root>");
    const root = documentElement(document);
    const created = document.createElement("b");
    root.appendChild(created);
    expect(root.children.length).toBe(2);
    const clone = root.cloneNode(true);
    expect(clone.textContent).toBe(root.textContent);
    root.removeChild(created);
    expect(root.children.length).toBe(1);
    const replacement = document.createElement("c");
    root.replaceChild(replacement, firstChildElement(root));
    expect(firstChildElement(root).localName).toBe("c");
  });

  it("rejects malformed markup with a parsererror document", () => {
    const fragments = [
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
    for (const fragment of fragments) {
      const document = parseXml(
        `${XHTML_PROLOGUE}${fragment}${XHTML_EPILOGUE}`,
        "application/xhtml+xml",
      );
      expect(parserErrorCount(document), fragment).toBe(1);
    }
  });

  it("preserves the requested contentType on the error document", () => {
    for (const type of XML_TYPES) {
      const document = parseXml('<span x:test="testing">1</span>', type);
      expect(document.contentType).toBe(type);
      const root = documentElement(document);
      expect(root.namespaceURI).toBe(PARSERERROR_NS);
      expect(root.localName).toBe("parsererror");
      expect(root.tagName).toBe("parsererror");
      expect(parserErrorCount(document)).toBe(1);
    }
  });

  it("replaces lone surrogates and keeps valid pairs in CDATA", () => {
    const lone = parseXml(
      `<rss><title><![CDATA[broken ${String.fromCharCode(0xd83c)}]]></title></rss>`,
    );
    expect(documentElement(lone).localName).toBe("rss");
    expect(lone.querySelector("title")?.textContent).toBe("broken \uFFFD");

    const pair = String.fromCharCode(0xd83d, 0xdd25);
    const valid = parseXml(`<rss><title><![CDATA[works ${pair}]]></title></rss>`);
    expect(valid.querySelector("title")?.textContent).toBe(`works ${pair}`);
  });

  it("requires a system identifier after a PUBLIC identifier", () => {
    const omitted = parseXml(
      '<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Strict//EN">' + '<html><div id="test"/></html>',
      "application/xhtml+xml",
    );
    expect(omitted.getElementById("test")).toBeNull();

    const empty = parseXml(
      '<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Strict//EN" "">' +
        '<html><div id="test"/></html>',
      "application/xhtml+xml",
    );
    expect(empty.getElementById("test")).not.toBeNull();

    const quoted = parseXml(
      '<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Strict//EN" "x">' +
        '<html><div id="test"/></html>',
      "application/xhtml+xml",
    );
    expect(quoted.getElementById("test")).not.toBeNull();
  });

  it("parses the internal subset without exposing it on the doctype", () => {
    const document = parseXml('<!DOCTYPE foo [ <!ENTITY x "y"> ]><foo>&x;</foo>');
    const doctype = document.doctype;
    if (doctype === null) throw new Error("missing doctype");
    expect(doctype.name).toBe("foo");
    expect(doctype.publicId).toBe("");
    expect(doctype.systemId).toBe("");
    expect(serialize(documentElement(document))).toBe("<foo>y</foo>");
    expect(serialize(doctype)).toBe("<!DOCTYPE foo>");
  });

  it("fails cleanly when entity expansion exceeds the bound", () => {
    const huge = "x".repeat(70_000);
    const single = parseXml(`<!DOCTYPE lolz [<!ENTITY big "${huge}">]><lolz>&big;</lolz>`);
    expect(parserErrorCount(single)).toBe(1);

    const repeated = parseXml(
      `<!DOCTYPE r [<!ENTITY e "${"y".repeat(40)}">]><r>${"&e;".repeat(2000)}</r>`,
    );
    expect(parserErrorCount(repeated)).toBe(1);
  });

  it("fails cleanly past the nesting bound and accepts the limit", () => {
    const atLimit = parseXml(`${"<a>".repeat(512)}${"</a>".repeat(512)}`);
    expect(parserErrorCount(atLimit)).toBe(0);
    expect(documentElement(atLimit).localName).toBe("a");

    const tooDeep = parseXml(`${"<a>".repeat(513)}${"</a>".repeat(513)}`);
    expect(parserErrorCount(tooDeep)).toBe(1);
  });

  it("parses a large text node in one pass", () => {
    const text = "a".repeat(200_000);
    const document = parseXml(`<root>${text}</root>`);
    expect(documentElement(document).textContent).toBe(text);
  });
});

describe("DOMParser type validation", () => {
  it("lists the supported types", () => {
    expect(SUPPORTED_DOMPARSER_TYPES.has("text/html")).toBe(true);
    for (const type of XML_TYPES) {
      expect(XML_MIME_TYPES.has(type)).toBe(true);
      expect(SUPPORTED_DOMPARSER_TYPES.has(type)).toBe(true);
    }
    expect(XML_MIME_TYPES.has("text/html")).toBe(false);
  });
});

describe("XMLSerializer", () => {
  it("serializes a parsed document", () => {
    const document = parseXml(
      '<?xml version="1.0" encoding="UTF-8"?><root><child1>value1</child1></root>',
    );
    expect(serialize(documentElement(document))).toBe("<root><child1>value1</child1></root>");
    expect(
      serialize(parseXml("<html><head></head><body><div></div><span></span></body></html>")),
    ).toBe("<html><head/><body><div/><span/></body></html>");
  });

  it("resets the default namespace", () => {
    const document = parseXml("<root><child1>value1</child1></root>");
    const root = documentElement(document);
    const element = document.createElementNS("urn:foo", "another");
    const child = root.firstChild;
    if (child === null) throw new Error("missing child");
    root.replaceChild(element, child);
    element.appendChild(child);
    expect(serialize(root)).toBe(
      '<root><another xmlns="urn:foo"><child1 xmlns="">value1</child1></another></root>',
    );
  });

  it("drops redundant and inconsistent xmlns declarations", () => {
    expect(
      serialize(
        parseXml('<root xmlns="urn:bar"><outer xmlns=""><inner>value1</inner></outer></root>'),
      ),
    ).toBe('<root xmlns="urn:bar"><outer xmlns=""><inner>value1</inner></outer></root>');
    expect(serialize(parseXml('<root><child xmlns=""/></root>'))).toBe("<root><child/></root>");
    expect(serialize(parseXml('<root xmlns=""><child xmlns=""/></root>'))).toBe(
      "<root><child/></root>",
    );
    expect(serialize(parseXml('<root xmlns="u1"><child xmlns="u1"/></root>'))).toBe(
      '<root xmlns="u1"><child/></root>',
    );
  });

  it("drops inconsistent xmlns values set through the DOM", () => {
    const document = parseXml('<root xmlns="uri1"/>');
    const root = documentElement(document);

    const child = document.createElement("child");
    child.setAttributeNS(XMLNS_URI, "xmlns", "FAIL1");
    root.appendChild(child);

    const child2 = document.createElementNS("uri2", "child2");
    child2.setAttributeNS(XMLNS_URI, "xmlns", "FAIL2");
    root.appendChild(child2);

    const child3 = document.createElementNS("uri1", "child3");
    child3.setAttributeNS(XMLNS_URI, "xmlns", "FAIL3");
    root.appendChild(child3);

    const child4 = document.createElementNS("uri4", "child4");
    child4.setAttributeNS(XMLNS_URI, "xmlns", "uri4");
    root.appendChild(child4);

    const child5 = document.createElement("child5");
    child5.setAttributeNS(XMLNS_URI, "xmlns", "");
    root.appendChild(child5);

    expect(serialize(root)).toBe(
      '<root xmlns="uri1"><child xmlns=""/><child2 xmlns="uri2"/><child3/>' +
        '<child4 xmlns="uri4"/><child5 xmlns=""/></root>',
    );
  });

  it("drops an xmlns attribute that names another namespace", () => {
    const idpf = "http://www.idpf.org/2007/opf";
    const root1 = parseXml("<package></package>");
    const packageElement = documentElement(root1);
    packageElement.setAttribute("xmlns", idpf);
    const manifest1 = packageElement.appendChild(root1.createElement("manifest"));
    manifest1.setAttribute("xmlns", idpf);
    expect(serialize(packageElement)).toBe("<package><manifest/></package>");

    const root2 = parseXml(`<package xmlns="${idpf}"></package>`);
    const package2 = documentElement(root2);
    package2.appendChild(root2.createElement("manifest"));
    expect(serialize(package2)).toBe(`<package xmlns="${idpf}"><manifest xmlns=""/></package>`);

    const root3 = parseXml(`<package xmlns="${idpf}"></package>`);
    const package3 = documentElement(root3);
    const manifest3 = root3.createElement("manifest");
    manifest3.setAttribute("xmlns", idpf);
    package3.appendChild(manifest3);
    expect(serialize(package3)).toBe(`<package xmlns="${idpf}"><manifest xmlns=""/></package>`);
  });

  it("uses the nearest declared prefix for namespaced attributes", () => {
    const root = parseXml('<r xmlns:xx="uri"></r>');
    documentElement(root).setAttributeNS("uri", "name", "v");
    expect(serialize(documentElement(root))).toBe('<r xmlns:xx="uri" xx:name="v"/>');

    const root2 = parseXml('<r xmlns:xx="uri"><b/></r>');
    firstChildElement(documentElement(root2)).setAttributeNS("uri", "name", "v");
    expect(serialize(documentElement(root2))).toBe('<r xmlns:xx="uri"><b xx:name="v"/></r>');

    const root3 = parseXml('<r xmlns:x0="uri" xmlns:x2="uri"><b xmlns:x1="uri"/></r>');
    firstChildElement(documentElement(root3)).setAttributeNS("uri", "name", "v");
    expect(serialize(documentElement(root3))).toBe(
      '<r xmlns:x0="uri" xmlns:x2="uri"><b xmlns:x1="uri" x1:name="v"/></r>',
    );
  });

  it("uses a shadowed prefix for a namespaced attribute (DOM-Parsing issue 45)", () => {
    const root = parseXml('<el1 xmlns:p="u1" xmlns:q="u1"><el2 xmlns:q="u2"/></el1>');
    firstChildElement(documentElement(root)).setAttributeNS("u1", "name", "v");
    expect(serialize(documentElement(root))).toBe(
      '<el1 xmlns:p="u1" xmlns:q="u1"><el2 xmlns:q="u2" q:name="v"/></el1>',
    );
  });

  it("replaces an attribute prefix with an existing prefix for the namespace", () => {
    const root = parseXml('<r xmlns:xx="uri"></r>');
    documentElement(root).setAttributeNS("uri", "p:name", "v");
    expect(serialize(documentElement(root))).toBe('<r xmlns:xx="uri" xx:name="v"/>');

    const root2 = parseXml('<r xmlns:xx="uri"><b/></r>');
    firstChildElement(documentElement(root2)).setAttributeNS("uri", "p:name", "value");
    expect(serialize(documentElement(root2))).toBe('<r xmlns:xx="uri"><b xx:name="value"/></r>');
  });

  it("generates ns1 for an unmapped attribute namespace (DOM-Parsing issue 29)", () => {
    const root = parseXml('<r xmlns:xx="uri"></r>');
    documentElement(root).setAttributeNS("uri2", "p:name", "value");
    expect(serialize(documentElement(root))).toBe(
      '<r xmlns:xx="uri" xmlns:ns1="uri2" ns1:name="value"/>',
    );

    const root2 = parseXml('<r xmlns:xx="uri"></r>');
    documentElement(root2).setAttributeNS("uri2", "xx:name", "value");
    expect(serialize(documentElement(root2))).toBe(
      '<r xmlns:xx="uri" xmlns:ns1="uri2" ns1:name="value"/>',
    );
  });

  it("escapes attribute values", () => {
    expect(serialize(parseXml('<root attr="&lt;"/>'))).toBe('<root attr="&lt;"/>');
    expect(serialize(parseXml('<root attr=">"/>'))).toBe('<root attr="&gt;"/>');
    expect(serialize(parseXml("<root attr='\"'/>"))).toBe('<root attr="&quot;"/>');
    expect(serialize(parseXml('<root attr="\'"/>'))).toBe('<root attr="\'"/>');

    const root = parseXml("<root />");
    const element = documentElement(root);
    element.setAttribute("attr", "\t");
    expect(serialize(element)).toBe('<root attr="&#9;"/>');
    element.setAttribute("attr", "\n");
    expect(serialize(element)).toBe('<root attr="&#10;"/>');
    element.setAttribute("attr", "\r");
    expect(serialize(element)).toBe('<root attr="&#13;"/>');
  });

  it("accounts for xmlns attributes that follow a namespaced attribute", () => {
    const document = parseXml("<root/>");
    const root = document.createElement("root");
    root.setAttributeNS("uri1", "p:foobar", "value1");
    root.setAttributeNS(XMLNS_URI, "xmlns:p", "uri2");
    expect(serialize(root)).toBe('<root xmlns:ns1="uri1" ns1:foobar="value1" xmlns:p="uri2"/>');

    const ancestor = parseXml('<root xmlns:p="uri1"><child/></root>');
    firstChildElement(documentElement(ancestor)).setAttributeNS("uri2", "p:foobar", "v");
    expect(serialize(documentElement(ancestor))).toBe(
      '<root xmlns:p="uri1"><child xmlns:ns1="uri2" ns1:foobar="v"/></root>',
    );
  });

  it("drops an element prefix that matches the inherited default namespace", () => {
    expect(serialize(parseXml("<root><child/></root>"))).toBe("<root><child/></root>");
    expect(serialize(parseXml('<root xmlns="u1"><p:child xmlns:p="u1"/></root>'))).toBe(
      '<root xmlns="u1"><child xmlns:p="u1"/></root>',
    );
  });

  it("finds an appropriate prefix for a created element", () => {
    const document = parseXml('<root xmlns:p1="u1"><child xmlns:p2="u1"/></root>');
    const root = documentElement(document);
    const child = firstChildElement(root);
    const child2 = document.createElementNS("u1", "child2");
    child.appendChild(child2);
    expect(serialize(root)).toBe(
      '<root xmlns:p1="u1"><child xmlns:p2="u1"><p2:child2/></child></root>',
    );

    const document2 = parseXml('<root xmlns:p1="u1"><child xmlns:p2="u1"/></root>');
    const root2 = documentElement(document2);
    const child3 = document2.createElementNS("u1", "child2");
    const grandchild = document2.createElementNS("u1", "grandchild");
    child3.appendChild(grandchild);
    firstChildElement(root2).appendChild(child3);
    expect(serialize(root2)).toBe(
      '<root xmlns:p1="u1"><child xmlns:p2="u1"><p2:child2><p2:grandchild/></p2:child2></child></root>',
    );
  });

  it("generates a prefix when the element prefix is bound elsewhere", () => {
    const document = parseXml("<root/>");
    const root = document.createElementNS("uri1", "p:root");
    root.setAttributeNS(XMLNS_URI, "xmlns:p", "uri2");
    expect(serialize(root)).toBe('<ns1:root xmlns:ns1="uri1" xmlns:p="uri2"/>');
  });

  it("keeps the original prefix when only an ancestor declared it", () => {
    const document = parseXml("<root/>");
    const root = document.createElement("root");
    root.setAttributeNS(XMLNS_URI, "xmlns:p", "uri2");
    const child = document.createElementNS("uri1", "p:child");
    root.appendChild(child);
    expect(serialize(root)).toBe('<root xmlns:p="uri2"><p:child xmlns:p="uri1"/></root>');
  });

  it("keeps the ancestor prefix over a new default namespace (DOM-Parsing issue 52)", () => {
    expect(serialize(parseXml('<root xmlns:x="uri1"><table xmlns="uri1"></table></root>'))).toBe(
      '<root xmlns:x="uri1"><x:table xmlns="uri1"/></root>',
    );
  });

  it("uses the xml prefix for the XML namespace", () => {
    const document = parseXml("<root/>");
    const root = documentElement(document);
    const child = document.createElementNS(XML_NS, "foo");
    const grandchild = document.createElementNS(XML_NS, "bar");
    child.appendChild(grandchild);
    root.appendChild(child);
    expect(serialize(root)).toBe("<root><xml:foo><xml:bar/></xml:foo></root>");
  });

  it("shares the generated prefix counter across the call", () => {
    const root = parseXml("<root><child1/><child2/></root>");
    const element = documentElement(root);
    firstChildElement(element).setAttributeNS("uri1", "attr1", "value1");
    firstChildElement(element).setAttributeNS("uri2", "attr2", "value2");
    element.children[1].setAttributeNS("uri3", "attr3", "value3");
    expect(serialize(element)).toBe(
      '<root><child1 xmlns:ns1="uri1" ns1:attr1="value1" xmlns:ns2="uri2" ns2:attr2="value2"/>' +
        '<child2 xmlns:ns3="uri3" ns3:attr3="value3"/></root>',
    );
  });

  it("generates ns1 even when the element declares xmlns:ns1 (DOM-Parsing issue 44)", () => {
    const root = parseXml('<root xmlns:ns2="uri2"><child xmlns:ns1="uri1"/></root>');
    firstChildElement(documentElement(root)).setAttributeNS("uri3", "attr1", "value1");
    expect(serialize(documentElement(root))).toBe(
      '<root xmlns:ns2="uri2"><child xmlns:ns1="uri1" xmlns:ns1="uri3" ns1:attr1="value1"/></root>',
    );
  });

  it("has no special XLink prefix handling", () => {
    const document = parseXml("<root/>");
    const root = document.createElement("root");
    root.setAttributeNS(XLINK_NS, "href", "v");
    expect(serialize(root)).toBe(`<root xmlns:ns1="${XLINK_NS}" ns1:href="v"/>`);

    // DOM-Parsing generates ns1 whenever the attribute namespace has no prefix in scope.
    // WPT XMLSerializer-serializeToString.html:277 instead keeps the "xl" prefix (issue 29).
    const root2 = document.createElement("root");
    root2.setAttributeNS(XLINK_NS, "xl:type", "v");
    expect(serialize(root2)).toBe(`<root xmlns:ns1="${XLINK_NS}" ns1:type="v"/>`);
  });

  it("serializes a DocumentFragment of HTML elements", () => {
    const document = parseXml("<root/>");
    const fragment = document.createDocumentFragment();
    fragment.appendChild(document.createElementNS(HTML_NS, "div"));
    fragment.appendChild(document.createElementNS(HTML_NS, "span"));
    expect(serialize(fragment)).toBe(
      `<div xmlns="${HTML_NS}"></div><span xmlns="${HTML_NS}"></span>`,
    );
  });

  it("keeps children of a void HTML element", () => {
    const document = parseXml("<root/>");
    const image = document.createElementNS(HTML_NS, "img");
    image.appendChild(document.createElementNS(HTML_NS, "style"));
    image.appendChild(document.createElementNS(HTML_NS, "style"));
    expect(serialize(image)).toBe(`<img xmlns="${HTML_NS}"><style></style><style></style></img>`);
  });

  it("preserves a prefix bound to an empty namespace", () => {
    const root = parseXml('<root xmlns="" xmlns:foo="urn:bar"/>');
    documentElement(root).setAttributeNS(XMLNS_URI, "xmlns:foo", "");
    // The equal-namespace rule drops the redundant xmlns=""; WPT line 298 keeps it.
    expect(serialize(documentElement(root))).toBe('<root xmlns:foo=""/>');
  });

  it("serializes comments, processing instructions and doctypes", () => {
    const document = parseXml("<root/>");
    expect(serialize(document.createComment("--"))).toBe("<!------>");
    expect(serialize(document.createComment("- x"))).toBe("<!--- x-->");
    expect(serialize(document.createComment("x -"))).toBe("<!--x --->");
    expect(serialize(document.createComment("-->"))).toBe("<!---->-->");
    expect(serialize(document.createProcessingInstruction("a", ""))).toBe("<?a ?>");
    expect(serialize(document.createProcessingInstruction("a", "b"))).toBe("<?a b?>");
    expect(serialize(document.createProcessingInstruction("xml", "b"))).toBe("<?xml b?>");
    expect(serialize(document.createProcessingInstruction("x:y", "b"))).toBe("<?x:y b?>");

    expect(serializeXml(doctypeNode("html", "", ""))).toBe("<!DOCTYPE html>");
    expect(serializeXml(doctypeNode("html", "a", ""))).toBe('<!DOCTYPE html PUBLIC "a">');
    expect(serializeXml(doctypeNode("html", "", "a"))).toBe('<!DOCTYPE html SYSTEM "a">');
    expect(serializeXml(doctypeNode("html", "a", "b"))).toBe('<!DOCTYPE html PUBLIC "a" "b">');
  });

  it("escapes text nodes", () => {
    const document = parseXml("<root/>");
    expect(serialize(document.createTextNode("a<b&c>d"))).toBe("a&lt;b&amp;c&gt;d");
  });

  it("serializes HTML attributes without percent-encoding", () => {
    const document = parseXml("<root/>");
    const anchor = document.createElementNS(HTML_NS, "a");
    anchor.setAttribute(
      "href",
      "\u3042\u3044\u3046 !\"#$%&'()*+,-./0123456789:;<=>?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abc",
    );
    expect(serialize(anchor)).toBe(
      `<a xmlns="${HTML_NS}" href="\u3042\u3044\u3046 !&quot;#$%&amp;'()*+,-./0123456789:;` +
        '&lt;=&gt;?@ABCDEFGHIJKLMNOPQRSTUVWXYZ[\\]^_`abc"></a>',
    );
  });

  it("serializes an attribute node as the empty string", () => {
    expect(serialize(new XmlAttrNode("foobar", null, "foobar", null, "value"))).toBe("");
  });

  it("rejects values that are not nodes", () => {
    for (const value of [null, undefined, {}, "str", 42]) {
      expect(() => serializeNodeToXml(value)).toThrow(TypeError);
    }
  });

  it("round-trips CDATA sections verbatim", () => {
    const line = "12345678901234567890123456789012345678901234567890123456789012345678901234567890";
    const body = `\n${new Array<string>(11).fill(line).join("\n")}\n`;
    const large = `<root><![CDATA[${body}]]></root>`;
    expect(serialize(parseXml(large))).toBe(large);

    const multiple =
      "<root><htmlDefn><![CDATA[<div><![CDATA[  Just Rubbish Data $#$^#^$ ]]]]>" +
      "<![CDATA[></div><div></div>]]></htmlDefn></root>";
    expect(serialize(parseXml(multiple))).toBe(multiple);
  });
});

describe("coerceWriteMarkup", () => {
  it("stringifies every argument", () => {
    expect(coerceWriteMarkup([null])).toBe("null");
    expect(coerceWriteMarkup([undefined])).toBe("undefined");
    expect(coerceWriteMarkup(["a", null, "b"])).toBe("anullb");
    expect(coerceWriteMarkup([1, 2])).toBe("12");
  });

  it("appends a newline for writeln", () => {
    expect(coerceWriteMarkup([null], true)).toBe("null\n");
    expect(coerceWriteMarkup([undefined], true)).toBe("undefined\n");
    expect(coerceWriteMarkup([], true)).toBe("\n");
    expect(coerceWriteMarkup([])).toBe("");
  });
});

describe("parseXmlDocument seam", () => {
  it("uses the given base URL and content type", () => {
    const document = parseXmlDocument("<foo/>", "image/svg+xml", "https://example.test/x");
    expect(document.URL).toBe("https://example.test/x");
    expect(document.documentURI).toBe("https://example.test/x");
    expect(document.baseURI).toBe("https://example.test/x");
    expect(document.contentType).toBe("image/svg+xml");
  });

  it("links the supplied document prototype", () => {
    const document = parseXmlDocument("<foo/>", "text/xml", PAGE_URL, FakeDocument.prototype);
    expect(document instanceof FakeDocument).toBe(true);
    expect(document instanceof FakeXMLDocument).toBe(false);
    expect(document instanceof FakeNode).toBe(true);
  });
});
