// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// HTML event handler attributes for the XMLHttpRequest interfaces.

import {
  defineEventHandlerAttributes as defineHandlers,
  type HandlerTargetClass,
} from "./event-handler-attributes.ts";

export { hasEventHandlerSlots } from "./event-handler-attributes.ts";

export function defineEventHandlerAttributes(
  brand: abstract new (...args: never[]) => EventTarget,
  types: readonly string[],
  hasBrand: (receiver: object) => boolean,
  EventTarget: HandlerTargetClass,
): void {
  defineHandlers({
    proto: brand.prototype,
    types,
    EventTarget,
    requireReceiver: (receiver) => {
      if (typeof receiver !== "object" || receiver === null || !hasBrand(receiver)) {
        throw new TypeError("Illegal invocation");
      }
      return receiver;
    },
  });
}
