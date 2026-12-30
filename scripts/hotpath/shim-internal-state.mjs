// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

const internalsKey = Symbol.for("kitesurf.internals");
const internals = Object.create(null);
if (!(internalsKey in globalThis)) {
  Object.defineProperty(globalThis, internalsKey, { value: internals });
}

/** @returns {object} */
export function createInternalState() {
  return Object.assign(Object.create(null), {
    attrSeq: 0,
    childSeq: 0,
    treeSeq: 0,
    mutationSeq: 0,
    lastMutationAt: 0,
    paintNeutralSeq: 0,
    damageNodes: new Set(),
    layoutDirtySinceRecord: false,
    pendingCanvasPushes: new Set(),
    lastRecordSeq: -1,
    styleSheetsDirty: false,
    documentReopened: false,
    setCurrentScript: null,
    currentScriptSrc: undefined,
    endClassicScript: null,
    pushException: null,
    parserScriptLifecycle: null,
    bundleDiag: null,
    afterIframeInsert: null,
    afterIframeRemove: null,
    afterScriptInsert: null,
    afterIframeSrcChange: null,
    afterTrackInsert: null,
    fetchTextTrack: null,
    navigateIframe: null,
    markNative: null,
    markNativeSource: null,
    markRenamed: null,
    viewportW: 1280,
    viewportH: 720,
    dispatchingUserEvent: false,
    pendingSubmitNav: null,
    frameContext: null,
  });
}

const state = createInternalState();

/** @returns {object} */
export function getInternalState() {
  return state;
}

/** @returns {object} */
export function getInternals() {
  return globalThis[internalsKey];
}

/** @returns {void} */
export function sendUpstreamEvent() {}

/** @returns {void} */
export function registerUpstreamSender() {}

/** @returns {void} */
export function clearUpstreamSender() {}

/** @returns {boolean} */
export function takeDocumentReopened() {
  const value = state.documentReopened;
  state.documentReopened = false;
  return value;
}
