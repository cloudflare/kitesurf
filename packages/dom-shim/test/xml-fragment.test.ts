// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// DOM-Parsing parses innerHTML/outerHTML with an XML parser in a non-HTML
// document. The core has no XML parser, so element.ts validates the fragment
// and expands self-closing tags before the HTML parser sees it.
// https://w3c.github.io/DOM-Parsing/#xml-fragment-parsing-algorithm
import { expect, test } from "vitest";
import { assertXmlFragment } from "../src/element/element.js";

test("well-formed markup passes through unchanged", () => {
  expect(assertXmlFragment("<b>x</b>")).toBe("<b>x</b>");
  expect(assertXmlFragment("text <i>and</i> more")).toBe("text <i>and</i> more");
  expect(assertXmlFragment("a &amp; b &#38; c")).toBe("a &amp; b &#38; c");
});

test("a self-closing non-void tag is expanded for the HTML parser", () => {
  // The HTML parser does not honor "/>" on an arbitrary tag, so it would nest.
  expect(assertXmlFragment("<b/>")).toBe("<b></b>");
  expect(assertXmlFragment("<svg:rect x='1'/>")).toBe("<svg:rect x='1'></svg:rect>");
});

test("a self-closing HTML void tag is left alone", () => {
  expect(assertXmlFragment("<br/>")).toBe("<br/>");
  expect(assertXmlFragment("<img src='a.png'/>")).toBe("<img src='a.png'/>");
});

test("an end tag on an HTML void element is dropped", () => {
  // `</br>` would make the HTML parser start a second <br>.
  expect(assertXmlFragment("<br></br>")).toBe("<br>");
  expect(assertXmlFragment("<img src='a.png'></img>")).toBe("<img src='a.png'>");
});

test("comments, CDATA and processing instructions are preserved", () => {
  expect(assertXmlFragment("<!--c--><b>x</b>")).toBe("<!--c--><b>x</b>");
  expect(assertXmlFragment("<?pi data?>")).toBe("<?pi data?>");
});

test("CDATA becomes escaped character data for the HTML parser", () => {
  // The HTML parser would read <![CDATA[ as a bogus comment and then parse the
  // body as markup; escaped text keeps it inert.
  expect(assertXmlFragment("<![CDATA[<x>]]>")).toBe("&lt;x&gt;");
  expect(assertXmlFragment("<![CDATA[a>b<b>c</b>]]>")).toBe("a&gt;b&lt;b&gt;c&lt;/b&gt;");
  expect(assertXmlFragment("<![CDATA[a & b]]>")).toBe("a &amp; b");
});

test("malformed markup throws a SyntaxError", () => {
  expect(() => assertXmlFragment("<b>")).toThrow("not well-formed XML");
  expect(() => assertXmlFragment("</b>")).toThrow("not well-formed XML");
  expect(() => assertXmlFragment("<b attr=1></b>")).toThrow("not well-formed XML");
  expect(() => assertXmlFragment("a & b")).toThrow("not well-formed XML");
  expect(() => assertXmlFragment("text ]]> text")).toThrow("not well-formed XML");
  expect(() => assertXmlFragment("<!DOCTYPE html>")).toThrow("not well-formed XML");
  expect(() => assertXmlFragment("<1bad></1bad>")).toThrow("not well-formed XML");
});
