// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Supplies document.currentScript values while PageScript runs classic scripts.

import { getInternalState } from "./internal-state.js";
import { ELEMENT_NODE } from "./constants.js";

const syntheticScriptCache: Map<string, Record<string, unknown>> = new Map();

export function getOrMakeSyntheticScript(src: string, rawSrc?: string): Record<string, unknown> {
  const attrSrc = typeof rawSrc === "string" && rawSrc.length > 0 ? rawSrc : src;
  const cached = syntheticScriptCache.get(src);
  if (cached) return cached;
  const el: Record<string, unknown> = {
    tagName: "SCRIPT",
    nodeName: "SCRIPT",
    nodeType: ELEMENT_NODE,
    src,
    type: "",
    async: false,
    defer: false,
    text: "",
    textContent: "",
    innerHTML: "",
    dataset: {},
    parentElement: null,
    parentNode: null,
    ownerDocument: null,
    children: [],
    childNodes: [],
    getAttribute(name: string): string | null {
      if (name === "src") return attrSrc || null;
      return null;
    },
    hasAttribute(name: string): boolean {
      return name === "src" && !!attrSrc;
    },
    hasAttributes(): boolean {
      return !!attrSrc;
    },
    getAttributeNames(): string[] {
      return attrSrc ? ["src"] : [];
    },
    setAttribute() {},
    removeAttribute() {},
  };
  syntheticScriptCache.set(src, el);
  return el;
}

// One frame per script that is executing, so a nested insert or document.write restores the
// enclosing script's currentScript when it finishes. https://html.spec.whatwg.org/#concept-script
export interface CurrentScriptFrame {
  readonly src: string;
  readonly domIndex: number | undefined;
  readonly bodyKey: string | undefined;
  readonly rawSrc: string | undefined;
  readonly nodeId: number | undefined;
  readonly inShadowTree: boolean;
  readonly isModule: boolean;
}

export interface CurrentScriptFrameInput {
  readonly src: string;
  readonly domIndex?: number;
  readonly bodyKey?: string;
  readonly rawSrc?: string;
  readonly nodeId?: number;
  readonly inShadowTree?: boolean;
  readonly isModule?: boolean;
}

const currentScriptStack: CurrentScriptFrame[] = [];

// HTML §4.12.1.1 step 7: currentScript is null while a module script runs, and while a classic
// script whose root is a shadow root runs.
export function isCurrentScriptSuppressed(
  frame: Pick<CurrentScriptFrame, "inShadowTree" | "isModule">,
): boolean {
  return frame.inShadowTree || frame.isModule;
}

// document.ts reads these five fields directly, so every stack change keeps them in step.
function syncInternalStateFromTop(): void {
  const cs = getInternalState();
  const top = currentScriptStack[currentScriptStack.length - 1];
  if (!top || isCurrentScriptSuppressed(top)) {
    cs.currentScriptSrc = undefined;
    cs.currentScriptDomIndex = undefined;
    cs.currentScriptBodyKey = undefined;
    cs.currentScriptRawSrc = undefined;
    cs.currentScriptNodeId = undefined;
    return;
  }
  cs.currentScriptSrc = top.src;
  cs.currentScriptDomIndex = top.domIndex;
  cs.currentScriptBodyKey = top.bodyKey;
  cs.currentScriptRawSrc = top.rawSrc;
  cs.currentScriptNodeId = top.nodeId;
}

export function pushCurrentScript(input: CurrentScriptFrameInput): CurrentScriptFrame {
  const frame: CurrentScriptFrame = {
    src: input.src,
    domIndex:
      typeof input.domIndex === "number" && input.domIndex >= 0 ? input.domIndex : undefined,
    bodyKey:
      typeof input.bodyKey === "string" && input.bodyKey.length > 0 ? input.bodyKey : undefined,
    rawSrc: typeof input.rawSrc === "string" && input.rawSrc.length > 0 ? input.rawSrc : undefined,
    nodeId: typeof input.nodeId === "number" && input.nodeId >= 0 ? input.nodeId : undefined,
    inShadowTree: input.inShadowTree === true,
    isModule: input.isModule === true,
  };
  currentScriptStack.push(frame);
  syncInternalStateFromTop();
  return frame;
}

export function popCurrentScript(): CurrentScriptFrame | undefined {
  const frame = currentScriptStack.pop();
  syncInternalStateFromTop();
  return frame;
}

export function peekCurrentScript(): CurrentScriptFrame | null {
  const top = currentScriptStack[currentScriptStack.length - 1];
  if (!top || isCurrentScriptSuppressed(top)) return null;
  return top;
}

export function currentScriptStackDepth(): number {
  return currentScriptStack.length;
}

export function resetCurrentScriptStack(): void {
  currentScriptStack.length = 0;
  syncInternalStateFromTop();
}

export function withCurrentScript<T>(input: CurrentScriptFrameInput, run: () => T): T {
  pushCurrentScript(input);
  try {
    return run();
  } finally {
    popCurrentScript();
  }
}

// Legacy contract: PageScript's bundled classic runner writes the five fields directly through
// this hook, so it must keep working without going through the stack.
export function installCurrentScriptHook(): void {
  const cs = getInternalState();
  if (typeof cs.setCurrentScript === "function") return;
  cs.setCurrentScript = (
    src: string | null | undefined,
    domIndex?: number,
    bodyKey?: string,
    rawSrc?: string,
    nodeId?: number,
  ) => {
    if (src === null || src === undefined) {
      cs.currentScriptSrc = undefined;
      cs.currentScriptDomIndex = undefined;
      cs.currentScriptBodyKey = undefined;
      cs.currentScriptRawSrc = undefined;
      cs.currentScriptNodeId = undefined;
    } else {
      cs.currentScriptSrc = String(src);
      cs.currentScriptDomIndex =
        typeof domIndex === "number" && domIndex >= 0 ? domIndex : undefined;
      cs.currentScriptBodyKey =
        typeof bodyKey === "string" && bodyKey.length > 0 ? bodyKey : undefined;
      cs.currentScriptRawSrc =
        typeof rawSrc === "string" && rawSrc.length > 0 ? String(rawSrc) : undefined;
      cs.currentScriptNodeId = typeof nodeId === "number" && nodeId >= 0 ? nodeId : undefined;
    }
  };
}
