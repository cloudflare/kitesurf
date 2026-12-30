// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Resolves same-origin external SVG sprites used by <use> elements.
// Inline SVG paints from a usvg snapshot, which cannot fetch, so each sprite is parsed outside the
// page document, the core reads its symbols by id, and `<use>` is rewritten to the local fragment.

import type { ShimElement } from "./types.ts";
import { getInternalState, getInternals } from "./internal-state.js";
import { ksGlobal, state } from "./state.ts";
import { resourceInflight } from "./resource-fetch.ts";
import { nativeSleep } from "./native-scheduling.ts";
import { responseOk, responseStatus, responseText } from "./native-http.ts";

const loadedSprites = new Map<string, Set<string>>();
const failedSprites = new Set<string>();
const spriteElements = new Map<string, string>();
getInternals().svgSpriteElement = (id: string) => spriteElements.get(id);

// A separate parser document never joins the page's tree. Its elements are kept by id for the
// core, which hoists a <use> target from this markup when it snapshots the icon.
function parseSpriteElements(text: string): Map<string, string> {
  const elements = new Map<string, string>();
  const Parser = ksGlobal.DOMParser;
  if (!Parser) return elements;
  const parser = new Parser();
  let parsed: ReturnType<typeof parser.parseFromString> | null = null;
  try {
    parsed = parser.parseFromString(text, "image/svg+xml");
    if (parsed.querySelector("parsererror")) parsed = null;
  } catch {
    parsed = null;
  }
  if (!parsed) {
    try {
      parsed = parser.parseFromString(text, "text/html");
    } catch {
      return elements;
    }
  }
  try {
    for (const element of Array.from(parsed.querySelectorAll("[id]"))) {
      const id = element.getAttribute("id");
      if (id && !elements.has(id)) elements.set(id, element.outerHTML);
    }
  } catch {}
  return elements;
}

interface ExternalRef {
  url: string;
  id: string;
  attr: string;
}

function externalRef(use: any): ExternalRef | null {
  let attr: string | null = null;
  let raw = "";
  try {
    if (use.hasAttribute("href")) {
      attr = "href";
      raw = String(use.getAttribute("href") || "");
    } else if (use.hasAttribute("xlink:href")) {
      attr = "xlink:href";
      raw = String(use.getAttribute("xlink:href") || "");
    }
  } catch {
    return null;
  }
  if (!attr) return null;
  const fragmentIndex = raw.indexOf("#");
  if (fragmentIndex <= 0) return null;
  const id = raw.slice(fragmentIndex + 1);
  if (!id) return null;
  let abs: URL;
  let page: URL;
  try {
    page = new URL(state.pageUrl);
    abs = new URL(raw.slice(0, fragmentIndex), state.pageUrl);
  } catch {
    return null;
  }
  if (abs.origin !== page.origin) return null;
  return { url: abs.toString(), id, attr };
}

function collectUses(): any[] {
  try {
    return Array.from((state.document as any).querySelectorAll("svg use"));
  } catch {
    return [];
  }
}

export function rewriteSpriteUses(uses: any[] = collectUses()): number {
  let rewritten = 0;
  for (const use of uses) {
    const ref = externalRef(use);
    if (!ref) continue;
    const ids = loadedSprites.get(ref.url);
    if (!ids || !ids.has(ref.id)) continue;
    try {
      use.setAttribute("href", "#" + ref.id);
      rewritten++;
    } catch {}
  }
  return rewritten;
}

async function loadSprite(url: string): Promise<void> {
  try {
    const response = await fetch(url);
    if (!response || !responseOk(response)) {
      try {
        console.warn(
          `[ks-sprites] sprite fetch ${url}: HTTP ${response ? responseStatus(response) : "null"}`,
        );
      } catch {}
      failedSprites.add(url);
      return;
    }
    const text = await responseText(response);
    if (!text) {
      try {
        console.warn(`[ks-sprites] sprite rejected ${url}: empty body`);
      } catch {}
      failedSprites.add(url);
      return;
    }
    const elements = parseSpriteElements(text);
    for (const [id, markup] of elements) {
      if (!spriteElements.has(id)) spriteElements.set(id, markup);
    }
    loadedSprites.set(url, new Set(elements.keys()));
  } catch (e) {
    const MAX_SPRITE_ERROR_MESSAGE_CHARS = 160;
    try {
      console.warn(
        `[ks-sprites] sprite load failed ${url}: ${String((e as any)?.message || e).slice(0, MAX_SPRITE_ERROR_MESSAGE_CHARS)}`,
      );
    } catch {}
    failedSprites.add(url);
  }
}

export function resolveExternalSvgSprites(preScannedUses?: ShimElement[]): Promise<void> {
  if (preScannedUses !== undefined && preScannedUses.length === 0) {
    return Promise.resolve();
  }
  const wanted: string[] = [];
  const uses = preScannedUses ?? collectUses();
  for (const use of uses) {
    const ref = externalRef(use);
    if (!ref) continue;
    if (loadedSprites.has(ref.url) || failedSprites.has(ref.url)) continue;
    if (!wanted.includes(ref.url)) wanted.push(ref.url);
  }
  if (wanted.length === 0) {
    rewriteSpriteUses(uses);
    return Promise.resolve();
  }
  try {
    console.warn(`[ks-sprites] fetching ${wanted.length} sprite(s): ${wanted.join(", ")}`);
  } catch {}
  for (const url of wanted) resourceInflight.add("sprite:" + url);
  return (async () => {
    try {
      await Promise.all(
        wanted.map((url) =>
          loadSprite(url).finally(() => resourceInflight.delete("sprite:" + url)),
        ),
      );
      rewriteSpriteUses();
    } catch {
      for (const url of wanted) resourceInflight.delete("sprite:" + url);
    }
  })();
}

const LATE_SPRITE_SWEEP_PASSES = 12;
const LATE_SPRITE_SWEEP_INTERVAL_MS = 1_000;

export function startLateSpriteSweep(
  passes = LATE_SPRITE_SWEEP_PASSES,
  intervalMs = LATE_SPRITE_SWEEP_INTERVAL_MS,
): void {
  void (async () => {
    // A pass searches the whole document, so skip it while the tree is unchanged since the last
    // one: on a 740k-node page each search took about 0.4 s of CPU.
    let scannedTreeSeq: number | null = null;
    for (let i = 0; i < passes; i++) {
      await nativeSleep(intervalMs);
      const treeSeq = getInternalState().treeSeq | 0;
      if (treeSeq === scannedTreeSeq) continue;
      scannedTreeSeq = treeSeq;
      try {
        await resolveExternalSvgSprites();
      } catch {}
    }
  })();
}
