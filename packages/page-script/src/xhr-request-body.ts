// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// XMLHttpRequest.send() body extraction and Content-Type negotiation.

import { ksGlobal } from "./state.ts";

const NativeTextEncoder = ksGlobal.TextEncoder;

export interface PreparedBody {
  payload: BodyInit | null;
  byteLength: number;
  defaultContentType: string | null;
  adjustCharset: boolean;
}

function serializeDocumentBody(body: object): string | null {
  const SerializerCtor = ksGlobal.XMLSerializer;
  if (typeof SerializerCtor === "function") {
    try {
      const serializer = new SerializerCtor();
      const serialize = Reflect.get(serializer, "serializeToString");
      if (typeof serialize === "function") {
        const markup: unknown = Reflect.apply(serialize, serializer, [body]);
        if (typeof markup === "string") return markup;
      }
    } catch {}
  }
  const documentElement: unknown = Reflect.get(body, "documentElement");
  if (typeof documentElement === "object" && documentElement !== null) {
    const outer: unknown = Reflect.get(documentElement, "outerHTML");
    if (typeof outer === "string") return outer;
  }
  return null;
}

function encodedTextBody(encoder: TextEncoder, text: string, contentType: string): PreparedBody {
  const bytes = encoder.encode(text);
  return {
    payload: bytes,
    byteLength: bytes.byteLength,
    defaultContentType: contentType,
    adjustCharset: true,
  };
}

// https://xhr.spec.whatwg.org/#the-send()-method body extraction and Content-Type negotiation.
export function prepareRequestBody(body: unknown, method: string): PreparedBody {
  if (method === "GET" || method === "HEAD" || body === null || body === undefined) {
    return { payload: null, byteLength: 0, defaultContentType: null, adjustCharset: false };
  }
  const encoder = new NativeTextEncoder();
  if (typeof body === "string") {
    // TextEncoder replaces unpaired surrogates with U+FFFD, which is the USVString conversion.
    return encodedTextBody(encoder, body, "text/plain;charset=UTF-8");
  }
  if (typeof URLSearchParams === "function" && body instanceof URLSearchParams) {
    return encodedTextBody(
      encoder,
      body.toString(),
      "application/x-www-form-urlencoded;charset=UTF-8",
    );
  }
  const BlobCtor = ksGlobal.Blob;
  if (typeof BlobCtor === "function" && body instanceof BlobCtor) {
    return {
      payload: body,
      byteLength: body.size,
      defaultContentType: body.type !== "" ? body.type : null,
      adjustCharset: false,
    };
  }
  if (body instanceof ArrayBuffer || ArrayBuffer.isView(body)) {
    const copy =
      body instanceof ArrayBuffer
        ? new Uint8Array(body).slice()
        : new Uint8Array(body.buffer, body.byteOffset, body.byteLength).slice();
    return {
      payload: copy,
      byteLength: copy.byteLength,
      defaultContentType: null,
      adjustCharset: false,
    };
  }
  const FormDataCtor = ksGlobal.FormData;
  if (typeof FormDataCtor === "function" && body instanceof FormDataCtor) {
    return { payload: body, byteLength: 0, defaultContentType: null, adjustCharset: false };
  }
  if (typeof body === "object" && body !== null && Reflect.get(body, "nodeType") === 9) {
    const isHtml = Reflect.get(body, "contentType") === "text/html";
    return encodedTextBody(
      encoder,
      serializeDocumentBody(body) ?? "",
      isHtml ? "text/html;charset=UTF-8" : "application/xml;charset=UTF-8",
    );
  }
  return encodedTextBody(encoder, String(body), "text/plain;charset=UTF-8");
}
