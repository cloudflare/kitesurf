// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements NodeRange and CaretPosition, and links NodeRange into the range
// hierarchy its IDL declares.

import type * as Idl from "./idl/types.generated.js";
import { ELEMENT_NODE } from "./constants.js";
import { DOMRect } from "./element/rect.js";
import { AbstractRangeImpl, RangeImpl, StaticRangeImpl } from "./range.js";
import { finalizeInterface, idlInterfaceMeta } from "./webidl.js";

type InterfaceObject = Function & { readonly prototype: object };

// NodeRange sits between AbstractRange and Range/StaticRange. It extends the
// implementation class so a Range's `super()` still reaches AbstractRange.

const NODE_RANGE_ACCESSORS = ["startContainer", "endContainer"] as const;

class NodeRangeImpl extends AbstractRangeImpl {}

/**
 * Inserts NodeRange between AbstractRange and Range/StaticRange, moving the two
 * container accessors onto the new prototype so every subclass keeps reading them.
 */
function wireNodeRangeHierarchy(
  abstractRange: InterfaceObject,
  range: InterfaceObject,
  staticRange: InterfaceObject,
): void {
  const proto = NodeRangeImpl.prototype;
  Object.setPrototypeOf(proto, abstractRange.prototype);
  Object.setPrototypeOf(NodeRangeImpl, abstractRange);
  for (const name of NODE_RANGE_ACCESSORS) {
    if (Object.prototype.hasOwnProperty.call(proto, name)) continue;
    const descriptor = Object.getOwnPropertyDescriptor(abstractRange.prototype, name);
    const getter = descriptor?.get;
    if (typeof getter === "function") {
      // WebIDL requires each interface attribute accessor to be a distinct function object.
      Object.defineProperty(proto, name, {
        enumerable: true,
        configurable: true,
        get(this: unknown) {
          return getter.call(this);
        },
      });
    }
  }
  finalizeInterface(
    NodeRangeImpl,
    idlInterfaceMeta("NodeRange", { parent: abstractRange, brandAttrs: true }),
  );
  for (const ctor of [range, staticRange]) {
    if (Object.getPrototypeOf(ctor.prototype) !== proto) {
      Object.setPrototypeOf(ctor.prototype, proto);
    }
    if (Object.getPrototypeOf(ctor) !== NodeRangeImpl) Object.setPrototypeOf(ctor, NodeRangeImpl);
  }
}

// CaretPosition

const CARET_POSITION_TOKEN = Symbol("kitesurfCaretPosition");

type RectSource = { getBoundingClientRect(): Idl.DOMRect };

function isRectSource(value: object): value is RectSource {
  return typeof Reflect.get(value, "getBoundingClientRect") === "function";
}

function zeroWidthRectOf(source: RectSource): Idl.DOMRect | null {
  try {
    const rect = source.getBoundingClientRect();
    return new DOMRect(rect.left, rect.top, 0, rect.height);
  } catch {
    return null;
  }
}

function caretRectOf(node: object): Idl.DOMRect | null {
  if (isRectSource(node)) return zeroWidthRectOf(node);
  const parent: unknown = Reflect.get(node, "parentNode");
  if (parent === null || typeof parent !== "object") return null;
  if (Reflect.get(parent, "nodeType") !== ELEMENT_NODE || !isRectSource(parent)) return null;
  return zeroWidthRectOf(parent);
}

class CaretPositionImpl implements Idl.CaretPosition {
  readonly #offsetNode: Idl.Node;
  readonly #offset: number;
  constructor(token?: symbol, offsetNode?: Idl.Node, offset?: number) {
    if (token !== CARET_POSITION_TOKEN || !offsetNode) throw new TypeError("Illegal constructor");
    this.#offsetNode = offsetNode;
    this.#offset = (offset ?? 0) >>> 0;
  }
  get offsetNode(): Idl.Node {
    return this.#offsetNode;
  }
  get offset(): number {
    return this.#offset;
  }
  getClientRect(): Idl.DOMRect | null {
    return caretRectOf(this.#offsetNode);
  }
}

function createCaretPosition(offsetNode: Idl.Node, offset: number): CaretPositionImpl {
  return new CaretPositionImpl(CARET_POSITION_TOKEN, offsetNode, offset);
}

// Installation

export interface MiscWebApiInstallTargets {
  AbstractRange?: Function & { readonly prototype: object };
  Range?: Function & { readonly prototype: object };
  StaticRange?: Function & { readonly prototype: object };
}

export function installMiscWebApiIdlGaps(targets: MiscWebApiInstallTargets = {}): {
  NodeRange: typeof NodeRangeImpl;
  CaretPosition: typeof CaretPositionImpl;
} {
  wireNodeRangeHierarchy(
    targets.AbstractRange ?? AbstractRangeImpl,
    targets.Range ?? RangeImpl,
    targets.StaticRange ?? StaticRangeImpl,
  );
  finalizeInterface(
    CaretPositionImpl,
    idlInterfaceMeta("CaretPosition", { brandOps: true, brandAttrs: true }),
  );

  return {
    NodeRange: NodeRangeImpl,
    CaretPosition: CaretPositionImpl,
  };
}

export { NodeRangeImpl, CaretPositionImpl, createCaretPosition };
