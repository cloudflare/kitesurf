// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Defines structured-clone records shared across PageScript RPC calls.

import type { Protocol } from "devtools-protocol";

// Prefix of the `[ks-kill] <tail token> <reason>` line logged before `killIsolate`
// aborts. workerd reports the cancelled RPC as hung; the tail treats it as the kill.
export type IsolateKillMarker = "[ks-kill]";

export type PackedResultType =
  | "object"
  | "undefined"
  | "string"
  | "number"
  | "boolean"
  | "bigint"
  | "symbol"
  | "function";

export interface PackedResult {
  ok: true;
  type: PackedResultType;
  subtype?: "null" | "array" | "error" | "node";
  className?: string;
  description?: string;
  valueJson?: string;
  unserializableValue?: string;
  serializationError: string | null;
  objectId?: string;
}

export interface PackedException {
  ok: false;
  exception: {
    text: "Uncaught";
    message: string;
    stack: string | null;
    className: string;
  };
}

export type ConsoleLevel =
  | "log"
  | "info"
  | "warning"
  | "error"
  | "debug"
  | "trace"
  | "dir"
  | "table"
  | "warn";

export interface ConsoleEntry {
  level: ConsoleLevel;
  args: PackedResult[];
  timestamp: number;
}

export interface ExceptionEntry {
  timestamp: number;
  text: string;
  scriptId: string;
  url: string;
  className: string;
  message: string;
  stack: string;
}

export type RawCdpMutation =
  | {
      kind: "childNodeInserted";
      parentNodeId: number;
      previousNodeId: number;
      nodeId: number;
    }
  | { kind: "childNodeRemoved"; parentNodeId: number; nodeId: number }
  | { kind: "childNodeCountUpdated"; nodeId: number; childNodeCount: number }
  | { kind: "attributeModified"; nodeId: number; name: string; value: string }
  | { kind: "attributeRemoved"; nodeId: number; name: string }
  | { kind: "characterDataModified"; nodeId: number; characterData: string }
  | { kind: "shadowRootPushed"; hostId: number; root: Protocol.DOM.Node };

// Structural changes carry the parent's child count, for clients that know the parent but
// not its children (`DOM.childNodeCountUpdated` instead).
export type CdpMutation =
  | Exclude<RawCdpMutation, { kind: "childNodeInserted" | "childNodeRemoved" }>
  | {
      kind: "childNodeInserted";
      parentNodeId: number;
      previousNodeId: number;
      node: Protocol.DOM.Node;
      parentChildNodeCount: number;
    }
  | { kind: "childNodeRemoved"; parentNodeId: number; nodeId: number; parentChildNodeCount: number }
  | { kind: "stylesheetResourceLoaded" };

export interface JsWindowDrain {
  console: ConsoleEntry[];
  cookieWrites: string[];
  cdpMutations: CdpMutation[];
}

/** One session history entry of a document. The engine stores `state` and never reads it: it is
 * the text dom-shim's history-state.ts writes, null when the entry has none. */
export interface HistoryEntryRecord {
  url: string;
  state: string | null;
  scrollX: number;
  scrollY: number;
  scrollRestoration: "auto" | "manual";
  // The same entry of the page as the record before, whose state it shares: only a frame was
  // navigated between them.
  continues?: boolean;
  // Where the frames that were navigated are, by their place in the document's markup: the URL
  // the page gave one, or the engine's key for a document that the frame's own script went to.
  frames?: Array<[index: number, url: string]>;
}

/** A tab's session history as one document may see it: its own entries, and only the number of
 * entries before and after them, which belong to other documents. */
export interface DocumentHistory {
  entries: HistoryEntryRecord[];
  index: number;
  before: number;
  after: number;
}
