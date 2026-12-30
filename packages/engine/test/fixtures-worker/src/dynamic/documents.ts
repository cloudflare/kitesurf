// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { Hono } from "hono";
import cookiesHtml from "../../assets/cookies.html";
import euckrChildHtml from "../../assets/euckr-child.html.bin";
import euckrFormHtml from "../../assets/euckr-form.html";
import latin1Css from "../../assets/latin1.css.bin";
import svgDocumentMetadata from "../../assets/svg-document-metadata.svg";
import svgDocumentOverflowing from "../../assets/svg-document-overflowing.svg";
import svgDocumentPrologue from "../../assets/svg-document-prologue.svg";
import svgDocumentSized from "../../assets/svg-document-sized.svg";
import svgDocumentStyled from "../../assets/svg-document-styled.svg";
import svgDocumentViewbox from "../../assets/svg-document-viewbox.svg";
import { escapeHtmlText, intQuery, KIB } from "../util.ts";

export const documents = new Hono();

documents.all("/status-204", (c) => c.body(null, 204));

documents.all("/attachment.html", (c) =>
  c.html("<!doctype html><p>download me</p>", 200, {
    "content-disposition": 'attachment; filename="attachment.html"',
  }),
);

const REDIRECT_HOPS = 3;
documents.all("/redirect-hop", (c) => {
  const hop = parseInt(c.req.query("n") ?? "1", 10);
  return c.redirect(
    hop >= REDIRECT_HOPS ? "/__fixtures/lifecycle.html" : `/__fixtures/redirect-hop?n=${hop + 1}`,
    302,
  );
});

documents.all("/cookies.html", (c) => {
  c.header("set-cookie", "server_cookie=hello; Path=/; Max-Age=3600", { append: true });
  c.header("set-cookie", "session_only=keep; Path=/", { append: true });
  return c.html(cookiesHtml);
});

documents.all("/term-selection-navigation", (c) => {
  if (c.req.header("cookie")?.includes("term-visited=1")) {
    return c.html("<!doctype html><div>zero one two three four</div>");
  }
  return c.html(
    `<!doctype html><a href="/__fixtures/term-selection-navigation">next</a>
<script>for (let i = 0; i < 100; i++) document.body.dataset.n = i;</script>`,
    200,
    { "set-cookie": "term-visited=1; Path=/; SameSite=Lax" },
  );
});

documents.all("/gzip-only-doc.html", (c) => {
  const acceptEncoding = c.req.header("accept-encoding") ?? "";
  const html = `<!doctype html><title>gzip-only</title>
<div id="ae">${escapeHtmlText(acceptEncoding)}</div>
<div id="tail">${"x".repeat(4 * KIB)}complete</div>`;
  const bytes = new TextEncoder().encode(html);
  if (!/\bgzip\b/i.test(acceptEncoding)) {
    const truncated = new ReadableStream<Uint8Array>({
      start(ctl) {
        ctl.enqueue(bytes.subarray(0, 1 * KIB));
      },
      pull(ctl) {
        ctl.error(new Error("gzip-only-doc: connection dropped"));
      },
    });
    return new Response(truncated, { headers: { "content-type": "text/html" } });
  }
  const gzipped = new Blob([bytes]).stream().pipeThrough(new CompressionStream("gzip"));
  return new Response(gzipped, {
    headers: { "content-type": "text/html", "content-encoding": "gzip" },
    encodeBody: "manual",
  });
});

documents.all("/form-echo", async (c) => {
  let body = "";
  try {
    body = await c.req.text();
  } catch {}
  return c.html(`<!doctype html><html><body>
  <div id="method">${escapeHtmlText(c.req.method)}</div>
  <div id="ctype">${escapeHtmlText(c.req.header("content-type") || "")}</div>
  <div id="body">${escapeHtmlText(body)}</div>
  <div id="query">${escapeHtmlText(new URL(c.req.url).search)}</div>
</body></html>`);
});

documents.all("/chunked-utf8.html", (c) => {
  const encoder = new TextEncoder();
  const head = new Uint8Array([...encoder.encode("<!doctype html><title>Chunked "), 0xe2]);
  const tail = new Uint8Array([
    0x82,
    0xac,
    ...encoder.encode('</title><p id="text">café €</p>'),
  ]);
  let timer: ReturnType<typeof setTimeout> | undefined;
  const body = new ReadableStream<Uint8Array>({
    start(controller) {
      controller.enqueue(head);
      timer = setTimeout(() => {
        controller.enqueue(tail);
        controller.close();
      }, 30);
    },
    cancel() {
      clearTimeout(timer);
    },
  });
  return c.body(body, 200, { "content-type": "text/html; charset=utf-8" });
});

// Serves the `body` query in pieces cut at byte offsets from `cuts`, one timer apart, so each
// arrives as its own chunk; `fail` errors the stream once that many pieces were sent.
documents.all("/chunked-doc.html", (c) => {
  const bytes = new TextEncoder().encode(c.req.query("body") ?? "");
  const cuts = (c.req.query("cuts") ?? "")
    .split(",")
    .filter((s) => s.length > 0)
    .map((s) => Math.min(Math.max(parseInt(s, 10), 0), bytes.byteLength))
    .sort((a, b) => a - b);
  const parts: Uint8Array[] = [];
  let at = 0;
  for (const cut of cuts) {
    parts.push(bytes.subarray(at, cut));
    at = cut;
  }
  parts.push(bytes.subarray(at));
  const failAfter = intQuery(c, "fail", { fallback: -1, min: -1 });
  const ms = intQuery(c, "ms", { fallback: 20, min: 0, max: 5000 });
  let timer: ReturnType<typeof setTimeout> | undefined;
  let next = 0;
  const body = new ReadableStream<Uint8Array>({
    start(controller) {
      const step = () => {
        if (failAfter >= 0 && next === failAfter) {
          controller.error(new Error("chunked-doc: connection dropped"));
          return;
        }
        const part = parts[next++];
        if (part === undefined) {
          controller.close();
          return;
        }
        controller.enqueue(part);
        timer = setTimeout(step, ms);
      };
      step();
    },
    cancel() {
      clearTimeout(timer);
    },
  });
  return c.body(body, 200, { "content-type": "text/html; charset=utf-8" });
});

documents.all("/oversize-doc.html", (c) => {
  const headers: Record<string, string> = { "content-type": "text/html; charset=utf-8" };
  const declared = c.req.query("declared");
  if (declared) headers["content-length"] = declared;
  if (c.req.query("endless") === "1") {
    const chunk = new TextEncoder().encode("<p>".padEnd(64 * KIB, "x"));
    const endless = new ReadableStream<Uint8Array>({
      pull(controller) {
        controller.enqueue(chunk);
      },
    });
    return c.body(endless, 200, headers);
  }
  return c.body("<html><body>small</body></html>", 200, headers);
});

const SVG_DOCUMENTS: Record<string, string> = {
  sized: svgDocumentSized,
  prologue: svgDocumentPrologue,
  viewbox: svgDocumentViewbox,
  metadata: svgDocumentMetadata,
  overflowing: svgDocumentOverflowing,
  styled: svgDocumentStyled,
};
documents.all("/svg-document.svg", (c) =>
  c.body(SVG_DOCUMENTS[c.req.query("case") ?? ""] ?? svgDocumentSized, 200, {
    "content-type": "image/svg+xml; charset=utf-8",
  }),
);

documents.all("/latin1.css", (c) =>
  c.body(latin1Css, 200, { "content-type": "text/css; charset=iso-8859-15" }),
);
documents.all("/euckr-child.html", (c) =>
  c.body(euckrChildHtml, 200, { "content-type": "text/html; charset=euc-kr" }),
);
documents.all("/euckr-form.html", (c) =>
  c.body(euckrFormHtml, 200, { "content-type": "text/html; charset=euc-kr" }),
);
