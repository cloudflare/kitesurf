// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Leading DOCTYPE sniffing and XHTML prolog decisions shared by the engine and page isolate.

import { test } from "node:test";
import assert from "node:assert/strict";

import { leadingDoctypeOf, parseLeadingDoctype } from "../src/doctype.ts";

test("parseLeadingDoctype normalises PUBLIC and SYSTEM doctypes", () => {
  const pub = '<!DOCTYPE HTML PUBLIC "Pub" "Sys">';
  assert.deepEqual(parseLeadingDoctype(pub), {
    markup: '<!DOCTYPE html PUBLIC "Pub" "Sys">',
    name: "HTML",
    publicId: "Pub",
    systemId: "Sys",
    end: pub.length,
  });
  const sys = '<!DOCTYPE html SYSTEM "about:legacy-compat">';
  assert.deepEqual(parseLeadingDoctype(sys), {
    markup: sys,
    name: "html",
    publicId: "",
    systemId: "about:legacy-compat",
    end: sys.length,
  });
  assert.deepEqual(parseLeadingDoctype('<!DOCTYPE html PUBLIC"id" "sys">'), {
    markup: '<!DOCTYPE html PUBLIC "id" "sys">',
    name: "html",
    publicId: "id",
    systemId: "sys",
    end: '<!DOCTYPE html PUBLIC"id" "sys">'.length,
  });
});

test("parseLeadingDoctype skips BOM, whitespace, comments and processing instructions", () => {
  const html = '\uFEFF \n<!-- c --><?xml version="1.0"?><!DOCTYPE html>';
  const parsed = parseLeadingDoctype(html);
  assert.equal(parsed?.markup, "<!DOCTYPE html>");
  assert.equal(parsed?.end, html.length);
  assert.equal(leadingDoctypeOf(html)?.name, "html");
});

test("parseLeadingDoctype preserves raw markup with unparsed fields", () => {
  const html = '<!doctype html PUBLIC "a" "b" extra>';
  const parsed = parseLeadingDoctype(html);
  assert.equal(parsed?.markup, html);
  assert.equal(parsed?.name, "html");
  assert.equal(parsed?.publicId, "a");
  assert.equal(parsed?.systemId, "b");
  assert.equal(
    parseLeadingDoctype('<!doctype html\u0085PUBLIC "x">')?.markup,
    '<!doctype html\u0085PUBLIC "x">',
  );
});

test("parseLeadingDoctype rejects missing or broken doctypes", () => {
  for (const html of [
    "",
    "<html>",
    "<!doctypes>",
    "x<!doctype html>",
    "\u0085<!doctype html>",
    "<!-- unclosed <!doctype html>",
    "<?unclosed <!doctype html>",
    "<!doctype html",
  ]) {
    assert.equal(parseLeadingDoctype(html), null, html);
    assert.equal(leadingDoctypeOf(html), null, html);
  }
});
