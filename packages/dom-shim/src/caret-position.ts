// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// document.caretPositionFromPoint() and document.caretRangeFromPoint(). Both find the caret that a
// click at the point would set, and never tell about a shadow tree that the page did not name.

import type * as Idl from "./idl/types.generated.js";
import { documentImpl as document, getCaretFromPoint, getCaretRect, nodeFor } from "./state.js";
import { rawElementFromPoint } from "./collections.js";
import { type DOMRect, boundingRectOf } from "./element/rect.js";
import type { Element } from "./element/element.js";
import { RangeImpl, nodeIndexOf, selRescope, shadowRootsOption } from "./range.js";
import { type BoundaryNode, layoutId } from "./rendered-text.js";

const CaretPositionToken = Symbol("kitesurfCaretPosition");

export class CaretPosition implements Idl.CaretPosition {
  readonly #node: BoundaryNode;
  readonly #offset: number;
  constructor(node: BoundaryNode, offset: number, token?: symbol) {
    if (token !== CaretPositionToken) throw new TypeError("Illegal constructor");
    this.#node = node;
    this.#offset = offset;
  }
  get offsetNode(): BoundaryNode {
    return this.#node;
  }
  get offset(): number {
    return this.#offset;
  }
  getClientRect(): DOMRect | null {
    if (isTextField(this.#node)) {
      const id = layoutId(this.#node);
      const rect = id === null ? null : getCaretRect?.(id, this.#offset);
      return rect ? boundingRectOf(rect) : null;
    }
    return rangeAt(this.#node, this.#offset).getBoundingClientRect();
  }
}

function isTextField(node: BoundaryNode): boolean {
  return node.nodeName === "INPUT" || node.nodeName === "TEXTAREA";
}

function rangeAt(node: BoundaryNode, offset: number): RangeImpl {
  const range = new RangeImpl(document);
  range._setStartInternal(node, offset);
  range._setEndInternal(node, offset);
  return range;
}

// An image or a video is one thing in its line, with a caret before and after it. A canvas or a
// shape is not in a line that a caret could be in, so it is the place itself.
function besideElement(el: Element, x: number): [BoundaryNode, number] {
  const parent = el.parentNode;
  if (!parent || !/^(AUDIO|EMBED|IFRAME|IMG|OBJECT|VIDEO)$/.test(el.tagName)) return [el, 0];
  const rect = el.getBoundingClientRect();
  const isAfter = x > rect.x + rect.width / 2;
  return [parent, nodeIndexOf(el) + (isAfter ? 1 : 0)];
}

function hasNoText(el: Element): boolean {
  if (el.namespaceURI === "http://www.w3.org/2000/svg") return true;
  return /^(AUDIO|CANVAS|EMBED|IFRAME|IMG|OBJECT|VIDEO)$/.test(el.tagName);
}

function caretAt(x: number, y: number): [BoundaryNode, number] | null {
  const hit = rawElementFromPoint(x, y);
  if (!hit) return null;
  if (hasNoText(hit)) return besideElement(hit, x);
  const found = getCaretFromPoint?.(x, y);
  const node = found && nodeFor(found[0]);
  return found && node ? [node, found[1]] : [hit, 0];
}

export function caretPositionFromPoint(
  argumentCount: number,
  x: number,
  y: number,
  options?: Idl.CaretPositionFromPointOptions,
): CaretPosition | null {
  const failed = "Failed to execute 'caretPositionFromPoint' on 'Document': ";
  if (argumentCount < 2) {
    throw new TypeError(`${failed}2 arguments required, but only ${argumentCount} present.`);
  }
  const [left, top] = [Number(x), Number(y)];
  if (!Number.isFinite(left) || !Number.isFinite(top)) {
    throw new TypeError(`${failed}The provided double value is non-finite.`);
  }
  const roots = shadowRootsOption(options, failed);
  const caret = caretAt(left, top);
  const visible = caret && selRescope(caret[0], caret[1], roots, 0);
  return visible && new CaretPosition(visible[0], visible[1], CaretPositionToken);
}

export function caretRangeFromPoint(x?: number, y?: number): RangeImpl | null {
  const caret = caretAt(Number(x ?? 0), Number(y ?? 0));
  const visible = caret && selRescope(caret[0], caret[1], [], 0);
  // A range cannot be in the value of a field, so a script only learns which field the point is in.
  // The position tells it more.
  return visible && rangeAt(visible[0], isTextField(visible[0]) ? 0 : visible[1]);
}
