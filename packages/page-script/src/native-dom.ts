// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Owns the package's captured DomHandle methods. Taking each method while the module graph loads,
// before any page script runs, ensures the engine's own paint, scene and resource calls never
// consult a shadowed instance member or a replaced prototype method.

import { DomHandle } from "./wasm-glue.js";
import { nativeApply } from "./native-http.ts";

type DomPrototype = typeof DomHandle.prototype;

const domPrototype: DomPrototype = DomHandle.prototype;

// Paint and scene recording.
export const nativePrepareForPaint = domPrototype.prepareForPaint;
export const nativeSetMediaType = domPrototype.setMediaType;
export const nativeSetColorScheme = domPrototype.setColorScheme;
export const nativeSetViewport = domPrototype.setViewport;
export const nativeViewportSize = domPrototype.viewportSize;
export const nativeResolveLayout = domPrototype.resolveLayout;
export const nativeResolveCounts = domPrototype.resolveCounts;
export const nativeTakeDamageSummary = domPrototype.takeDamageSummary;
export const nativeInkRect = domPrototype.inkRect;
export const nativePinnedRects = domPrototype.pinnedRects;
export const nativeRenderScene = domPrototype.renderScene;
export const nativeRenderSceneRaw = domPrototype.renderSceneRaw;
export const nativeRenderSceneRawStaged = domPrototype.renderSceneRawStaged;
export const nativeStagedScenePtr = domPrototype.stagedScenePtr;
export const nativeRenderSceneClip = domPrototype.renderSceneClip;
export const nativeRenderSceneClipRaw = domPrototype.renderSceneClipRaw;
export const nativeRenderSceneStats = domPrototype.renderSceneStats;
export const nativeRenderSceneInlineResources = domPrototype.renderSceneInlineResources;
export const nativeStartPdfSceneStream = domPrototype.startPdfSceneStream;

// Geometry the paint path and input routing read.
export const nativeGetBoundingClientRect = domPrototype.getBoundingClientRect;
export const nativeOffsetMetrics = domPrototype.offsetMetrics;
export const nativeStickyShift = domPrototype.stickyShift;
export const nativeElementFromPoint = domPrototype.elementFromPoint;
export const nativeElementsFromPoint = domPrototype.elementsFromPoint;
export const nativeElementAtDocumentPoint = domPrototype.elementAtDocumentPoint;
export const nativePseudoKindAtPoint = domPrototype.pseudoKindAtPoint;
export const nativeCaretFromPoint = domPrototype.caretFromPoint;

// Resources and geometry the paint path reads before it records.
export const nativeRenderRbiResources = domPrototype.renderRbiResources;
export const nativeHasPendingCriticalResources = domPrototype.hasPendingCriticalResources;
export const nativeSetIframeImage = domPrototype.setIframeImage;
export const nativeClearIframeImage = domPrototype.clearIframeImage;
export const nativeMatchesInSubtreeBytes = domPrototype.matchesInSubtreeBytes;
export const nativeFlushStyles = domPrototype.flushStyles;
export const nativeDiscoverPendingImages = domPrototype.discoverPendingImages;
export const nativeLoadFontFaces = domPrototype.loadFontFaces;
export const nativeSetPageScroll = domPrototype.setPageScroll;
export const nativeComputedStyle = domPrototype.computedStyle;
export const nativeComputedStylePseudo = domPrototype.computedStylePseudo;
export const nativeComputedStyleValue = domPrototype.computedStyleValue;
export const nativeQuerySelector = domPrototype.querySelector;
export const nativeNodeScrollInfo = domPrototype.nodeScrollInfo;

// The page-facing debug surface. The live DomHandle stays module-private: page source may drive a
// frame bitmap or ask whether a node matches a selector, but nothing here records a scene, reads
// the renderer's resource cache or locates a staged framebuffer, so a cross-origin frame's pixels
// cannot be read back. Every member ignores its receiver, so shadowing one cannot reach the handle.
export interface DomDebugSurface {
  setIframeImage(
    ownerBackendNodeId: number,
    width: number,
    height: number,
    rgba: Uint8Array,
  ): number;
  clearIframeImage(ownerBackendNodeId: number): void;
  matchesInSubtreeBytes(nodeId: number, selector: Uint8Array): boolean;
}

export function createDomDebugSurface(dom: DomHandle): DomDebugSurface {
  return {
    setIframeImage: (ownerBackendNodeId, width, height, rgba) =>
      nativeApply(nativeSetIframeImage, dom, [ownerBackendNodeId, width, height, rgba]),
    clearIframeImage: (ownerBackendNodeId) =>
      nativeApply(nativeClearIframeImage, dom, [ownerBackendNodeId]),
    matchesInSubtreeBytes: (nodeId, selector) =>
      nativeApply(nativeMatchesInSubtreeBytes, dom, [nodeId, selector]),
  };
}
