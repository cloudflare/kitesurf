// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Fetch §5.2 multipart/form-data parsing over raw bytes. Workerd's native parser strips a BOM
// from field values, rejects transport padding and epilogues, and accepts invalid delimiter
// shapes, so the shim parses the body itself with strict CRLF delimiters.

import { SHIM_MULTIPART_BOUNDARY_PREFIX } from "./http-shared.ts";

const nativeTextEncoder = new TextEncoder();
// ignoreBOM keeps a leading U+FEFF in a field value.
const nativeTextDecoder = new TextDecoder("utf-8", { fatal: false, ignoreBOM: true });

// A multipart Content-Type's boundary, quoted or bare. A boundary the parser cannot name rejects
// instead of letting the native parser guess.
function extractMultipartBoundary(contentType: string): string | null {
  const parameters = contentType.split(";");
  for (let index = 1; index < parameters.length; index++) {
    const parameter = parameters[index].trim();
    const equals = parameter.indexOf("=");
    if (equals < 0) continue;
    if (parameter.slice(0, equals).trim().toLowerCase() !== "boundary") continue;
    let value = parameter.slice(equals + 1).trim();
    if (value.startsWith('"')) {
      value = value.slice(1);
      const close = value.indexOf('"');
      if (close >= 0) value = value.slice(0, close);
    }
    return value === "" ? null : value;
  }
  return null;
}

function bytesAt(bytes: Uint8Array, offset: number, needle: Uint8Array): boolean {
  if (offset < 0 || offset + needle.length > bytes.length) return false;
  for (let index = 0; index < needle.length; index++) {
    if (bytes[offset + index] !== needle[index]) return false;
  }
  return true;
}

function findBytes(bytes: Uint8Array, needle: Uint8Array, from: number): number {
  const last = bytes.length - needle.length;
  for (let index = Math.max(0, from); index <= last; index++) {
    if (bytesAt(bytes, index, needle)) return index;
  }
  return -1;
}

// RFC 7578 transport padding: spaces and tabs only, never other whitespace.
function skipTransportPadding(bytes: Uint8Array, offset: number): number {
  let position = offset;
  while (position < bytes.length && (bytes[position] === 0x20 || bytes[position] === 0x09)) {
    position++;
  }
  return position;
}

function multipartError(): TypeError {
  return new TypeError("Body.formData() could not parse the multipart body");
}

const MULTIPART_CRLF = new Uint8Array([0x0d, 0x0a]);
const MULTIPART_DASHES = new Uint8Array([0x2d, 0x2d]);
const MULTIPART_HEADER_END = new Uint8Array([0x0d, 0x0a, 0x0d, 0x0a]);

interface MultipartHeaders {
  contentType: string;
  disposition: string;
}

function parseMultipartHeaders(bytes: Uint8Array): MultipartHeaders {
  const headers: MultipartHeaders = { contentType: "", disposition: "" };
  let sawLine = false;
  let offset = 0;
  while (offset < bytes.length) {
    const lineEnd = findBytes(bytes, MULTIPART_CRLF, offset);
    // The block's last line has no trailing CRLF: the CRLFCRLF terminator was already consumed.
    const end = lineEnd < 0 ? bytes.length : lineEnd;
    const line = nativeTextDecoder.decode(bytes.subarray(offset, end));
    offset = end + MULTIPART_CRLF.length;
    if (line === "") continue;
    const colon = line.indexOf(":");
    if (colon <= 0) throw multipartError();
    sawLine = true;
    const name = line.slice(0, colon).trim().toLowerCase();
    const value = line.slice(colon + 1).trim();
    if (name === "content-disposition") headers.disposition = value;
    else if (name === "content-type") headers.contentType = value;
  }
  // A part without a header block has no Content-Disposition, so it cannot name a field.
  if (!sawLine) throw multipartError();
  return headers;
}

// `form-data; name="field"; filename="file.txt"`, quoted or bare. A parameter keeps its raw
// value: only the quotes and the trailing parameter separator are removed.
function parseDispositionParameters(disposition: string): {
  name: string | null;
  filename: string | null;
} {
  const parameters = disposition.split(";");
  let name: string | null = null;
  let filename: string | null = null;
  for (let index = 1; index < parameters.length; index++) {
    const parameter = parameters[index];
    const equals = parameter.indexOf("=");
    if (equals < 0) continue;
    const key = parameter.slice(0, equals).trim().toLowerCase();
    let value = parameter.slice(equals + 1).trim();
    if (value.startsWith('"')) {
      value = value.slice(1);
      const close = value.indexOf('"');
      if (close >= 0) value = value.slice(0, close);
    }
    if (key === "name") name = value;
    else if (key === "filename") filename = value;
  }
  return { name, filename };
}

// After the closing `--`: transport padding, then either the end of the body or a CRLF followed
// by an epilogue the parser ignores. Anything else (a third dash, trailing bytes) is a parse error.
function consumeMultipartEpilogue(bytes: Uint8Array, offset: number): void {
  const position = skipTransportPadding(bytes, offset);
  if (position >= bytes.length) return;
  if (!bytesAt(bytes, position, MULTIPART_CRLF)) throw multipartError();
}

export function parseMultipartFormData(bytes: Uint8Array, contentType: string): FormData {
  const boundary = extractMultipartBoundary(contentType);
  if (boundary === null) throw new TypeError("Body.formData() requires a multipart boundary");
  const formData = new FormData();
  if (bytes.length === 0 && boundary.startsWith(SHIM_MULTIPART_BOUNDARY_PREFIX)) {
    return formData;
  }
  const delimiter = nativeTextEncoder.encode("--" + boundary);
  if (!bytesAt(bytes, 0, delimiter)) throw multipartError();
  let offset = skipTransportPadding(bytes, delimiter.length);
  if (bytesAt(bytes, offset, MULTIPART_DASHES)) {
    // `--boundary--` with no parts; anything after the closing delimiter is an epilogue.
    consumeMultipartEpilogue(bytes, offset + MULTIPART_DASHES.length);
    return formData;
  }
  if (!bytesAt(bytes, offset, MULTIPART_CRLF)) throw multipartError();
  offset += MULTIPART_CRLF.length;

  for (;;) {
    const headerEnd = findBytes(bytes, MULTIPART_HEADER_END, offset);
    if (headerEnd < 0) throw multipartError();
    const headers = parseMultipartHeaders(bytes.subarray(offset, headerEnd));
    const { name, filename } = parseDispositionParameters(headers.disposition);
    if (name === null) throw multipartError();

    const partStart = headerEnd + MULTIPART_HEADER_END.length;
    // The next delimiter is CRLF followed by `--boundary` and then either the closing `--` or a
    // CRLF; a part body may contain either marker alone, so keep scanning until both line up.
    let next = findBytes(bytes, MULTIPART_CRLF, partStart);
    let afterDelimiter = -1;
    while (next >= 0) {
      const candidate = skipTransportPadding(
        bytes,
        next + MULTIPART_CRLF.length + delimiter.length,
      );
      if (
        bytesAt(bytes, candidate, MULTIPART_DASHES) ||
        bytesAt(bytes, candidate, MULTIPART_CRLF)
      ) {
        afterDelimiter = candidate;
        break;
      }
      next = findBytes(bytes, MULTIPART_CRLF, next + MULTIPART_CRLF.length);
    }
    if (next < 0 || afterDelimiter < 0) throw multipartError();
    const partBytes = bytes.subarray(partStart, next);

    if (filename !== null) {
      formData.append(
        name,
        new File([partBytes], filename, { type: headers.contentType || "text/plain" }),
      );
    } else {
      formData.append(name, nativeTextDecoder.decode(partBytes));
    }

    if (bytesAt(bytes, afterDelimiter, MULTIPART_DASHES)) {
      consumeMultipartEpilogue(bytes, afterDelimiter + MULTIPART_DASHES.length);
      return formData;
    }
    offset = afterDelimiter + MULTIPART_CRLF.length;
  }
}
