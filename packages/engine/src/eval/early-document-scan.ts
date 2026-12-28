// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Feeds a text/html document into the scanner while its body downloads, only once the
// charset is known to be UTF-8 with no BOM, so the result matches a whole-body scan.

import { decodeHtmlBytes, encodingFromContentType } from "@kitesurf/dom-shim/html-encoding";
import { mediaTypeEssence } from "@kitesurf/script-gate/mime";
import { DocumentScanStream, type DocScan } from "../wasm.ts";

// Matches META_CHARSET_SNIFF_BYTES in @kitesurf/dom-shim/html-encoding.
const META_SNIFF_BYTES = 1024;
const BOM_PROBE_BYTES = 3;

type ScanState = "waiting" | "scanning" | "disabled";

export class EarlyDocumentScan {
  private readonly contentType: string;
  private readonly headerEncoding: string | null;
  private state: ScanState;
  private buffered: Uint8Array[] = [];
  private bufferedBytes = 0;
  private stream: DocumentScanStream | null = null;

  constructor(
    contentType: string,
    private readonly onScanBytes?: (chunk: Uint8Array) => void,
  ) {
    this.contentType = contentType;
    const mime = mediaTypeEssence(contentType);
    this.headerEncoding = encodingFromContentType(contentType);
    const canStart =
      mime === "text/html" && (this.headerEncoding === null || this.headerEncoding === "utf-8");
    this.state = canStart ? "waiting" : "disabled";
  }

  get isScanning(): boolean {
    return this.state === "scanning";
  }

  push(chunk: Uint8Array): void {
    if (this.state === "disabled") return;
    if (this.state === "scanning") {
      this.stream?.push(chunk);
      this.onScanBytes?.(chunk);
      return;
    }
    this.buffered.push(chunk);
    this.bufferedBytes += chunk.byteLength;
    if (this.bufferedBytes < BOM_PROBE_BYTES) return;
    if (this.hasBom()) {
      this.disable();
      return;
    }
    if (this.headerEncoding === "utf-8") {
      this.startScanning();
      return;
    }
    if (this.bufferedBytes >= META_SNIFF_BYTES) {
      const prefix = this.firstBytes(META_SNIFF_BYTES);
      const charset = decodeHtmlBytes(prefix, this.contentType).charset;
      if (charset === "utf-8") this.startScanning();
      else this.disable();
    }
  }

  finish(): DocScan {
    const stream = this.stream;
    if (this.state !== "scanning" || !stream) {
      throw new Error("EarlyDocumentScan has no scan to finish");
    }
    this.state = "disabled";
    this.stream = null;
    return stream.finish();
  }

  cancel(): void {
    this.stream?.cancel();
    this.stream = null;
    this.buffered = [];
    this.bufferedBytes = 0;
    this.state = "disabled";
  }

  private disable(): void {
    this.stream?.cancel();
    this.stream = null;
    this.buffered = [];
    this.bufferedBytes = 0;
    this.state = "disabled";
  }

  private startScanning(): void {
    const stream = new DocumentScanStream(false);
    this.stream = stream;
    this.state = "scanning";
    for (const chunk of this.buffered) {
      stream.push(chunk);
      this.onScanBytes?.(chunk);
    }
    this.buffered = [];
    this.bufferedBytes = 0;
  }

  private hasBom(): boolean {
    const b = this.firstBytes(BOM_PROBE_BYTES);
    if (b.length >= 2 && ((b[0] === 0xff && b[1] === 0xfe) || (b[0] === 0xfe && b[1] === 0xff))) {
      return true;
    }
    return b.length >= 3 && b[0] === 0xef && b[1] === 0xbb && b[2] === 0xbf;
  }

  private firstBytes(count: number): Uint8Array {
    const out = new Uint8Array(Math.min(count, this.bufferedBytes));
    let at = 0;
    for (const chunk of this.buffered) {
      if (at >= out.byteLength) break;
      const take = Math.min(chunk.byteLength, out.byteLength - at);
      out.set(chunk.subarray(0, take), at);
      at += take;
    }
    return out;
  }
}
