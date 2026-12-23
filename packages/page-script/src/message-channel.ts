// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements page MessageChannel and MessagePort with a pure-JavaScript transport, so page JS
// never reaches the native port.
// The realm global the ports install into: the page's globalThis or a dedicated worker's scope.
// The two share no typed shape, so this stays an arbitrary-key view.
type RealmGlobal = Record<PropertyKey, any>;

type PageStructuredClone = (value: unknown, options?: { transfer: ArrayBuffer[] }) => unknown;

// BroadcastChannel buckets are keyed by (origin, name). A page that opens channels under
// ever-new names would grow the registry forever, so the constructor prunes dead buckets past
// this cap before adding another.
const MAX_BROADCAST_CHANNEL_BUCKETS = 64;

export interface EventTargetCtorLike {
  new (): {
    addEventListener(type: any, listener: any, options?: any): void;
    removeEventListener(type: any, listener: any, options?: any): void;
    dispatchEvent(event: any): boolean;
  };
  readonly prototype: object;
}

export interface BroadcastChannelOptions {
  /** The realm's final EventTarget constructor. */
  EventTarget: EventTargetCtorLike;
  /** The current document origin ("null" when opaque) and its opaque-origin id. */
  getOrigin: () => { origin: string; opaqueOriginId: string };
  /** The MessageEvent constructor that delivers broadcast messages. */
  getMessageEventCtor: () => unknown;
  /** DOMException constructor; defaults to the realm global. */
  getDOMExceptionCtor?: () => typeof DOMException;
  /** structuredClone; defaults to the realm global. */
  structuredClone?: (value: unknown) => unknown;
  /** Task scheduler for delivery; defaults to setTimeout(task, 0). */
  queueTask?: (task: () => void) => void;
}

export type BroadcastChannelConstructor = new (name: string) => EventTarget & {
  readonly name: string;
  onmessage: ((event: Event) => void) | null;
  onmessageerror: ((event: Event) => void) | null;
  postMessage(message: unknown): void;
  close(): void;
};

// BroadcastChannel keeps its own listener bookkeeping because the shim's MessageEvents are not
// native events, so the host EventTarget would reject them at dispatch.
type ShimEventListener = ((event: Event) => void) | { handleEvent(event: Event): void };

interface ShimListenerEntry {
  type: string;
  listener: ShimEventListener;
  capture: boolean;
  once: boolean;
}

// WebIDL converts the listener to a callback interface: any non-null object is accepted, and a
// missing handleEvent only fails when the event is dispatched (callShimListener).
function isShimEventListener(value: unknown): value is ShimEventListener {
  return typeof value === "function" || (typeof value === "object" && value !== null);
}

function listenerCapture(options: unknown): boolean {
  if (typeof options === "boolean") return options;
  if (typeof options === "object" && options !== null) {
    return (options as { capture?: unknown }).capture === true;
  }
  return false;
}

function listenerOnce(options: unknown): boolean {
  if (typeof options === "object" && options !== null) {
    return (options as { once?: unknown }).once === true;
  }
  return false;
}

function addShimListener(
  entries: ShimListenerEntry[],
  type: string,
  listener: unknown,
  options?: unknown,
): void {
  if (!isShimEventListener(listener)) return;
  const capture = listenerCapture(options);
  if (
    entries.some(
      (entry) => entry.type === type && entry.listener === listener && entry.capture === capture,
    )
  )
    return;
  entries.push({ type, listener, capture, once: listenerOnce(options) });
}

function removeShimListener(
  entries: ShimListenerEntry[],
  type: string,
  listener: unknown,
  options?: unknown,
): void {
  if (!isShimEventListener(listener)) return;
  const capture = listenerCapture(options);
  const index = entries.findIndex(
    (entry) => entry.type === type && entry.listener === listener && entry.capture === capture,
  );
  if (index !== -1) entries.splice(index, 1);
}

function setShimHandler(
  entries: ShimListenerEntry[],
  type: string,
  previous: ((event: Event) => void) | null,
  next: ((event: Event) => void) | null,
): void {
  if (previous) removeShimListener(entries, type, previous, false);
  if (next) addShimListener(entries, type, next, false);
}

function callShimListener(entry: ShimListenerEntry, target: object, event: Event): void {
  const listener = entry.listener;
  if (typeof listener === "function") {
    Reflect.apply(listener, target, [event]);
    return;
  }
  const handler = listener.handleEvent;
  if (typeof handler !== "function") throw new TypeError("handleEvent is not callable");
  Reflect.apply(handler, listener, [event]);
}

function dispatchShimEvent(target: object, entries: ShimListenerEntry[], event: Event): boolean {
  try {
    Object.defineProperty(event, "target", { value: target, configurable: true });
    Object.defineProperty(event, "currentTarget", { value: target, configurable: true });
    Object.defineProperty(event, "srcElement", { value: target, configurable: true });
  } catch {}
  const type = event.type;
  const captureListeners = entries.filter((entry) => entry.type === type && entry.capture);
  const bubbleListeners = entries.filter((entry) => entry.type === type && !entry.capture);
  for (const entry of [...captureListeners, ...bubbleListeners]) {
    if (entry.once) {
      const index = entries.indexOf(entry);
      if (index !== -1) entries.splice(index, 1);
    }
    try {
      callShimListener(entry, target, event);
    } catch (error) {
      try {
        console.error(error);
      } catch {}
    }
  }
  return !event.defaultPrevented;
}

type IframeOwner = { isConnected?: boolean };

// A frame channel whose owner iframe was removed must not observe or deliver messages.
const ownerIframeDisconnected = (target: object): boolean =>
  (target as { __ksOwnerIframe?: IframeOwner }).__ksOwnerIframe?.isConnected === false;

export function installMessageChannel(
  ksGlobal: RealmGlobal,
  pageMessageEventCtor: () => unknown,
  queueTask: (task: () => void) => void = (task) => {
    setTimeout(task, 0);
  },
  canDispatch: () => boolean = () => true,
  isBridged: (value: unknown) => boolean = () => false,
  eventTargetCtor?: EventTargetCtorLike,
): void {
  type QueuedMessage = { data: unknown; ports: KsMessagePort[]; userActivation: unknown };
  type PageMessageEventConstructor = new (
    type: string,
    init: { data: unknown; ports: readonly KsMessagePort[]; userActivation?: unknown },
  ) => object;

  const canStructuredClone = typeof ksGlobal.structuredClone === "function";
  const dataCloneError = (message: string) => {
    try {
      return new (ksGlobal.DOMException as typeof DOMException)(message, "DataCloneError");
    } catch {
      const error = new Error(message);
      error.name = "DataCloneError";
      return error;
    }
  };
  const EventTargetConstructor: EventTargetCtorLike = eventTargetCtor ?? ksGlobal.EventTarget;
  const MessageEventConstructor: unknown = ksGlobal.MessageEvent;
  const PORT_TOKEN = Symbol("kitesurf-port-token");
  // structuredClone cannot carry a MessagePort in either direction, so a transferred port is
  // swapped for a placeholder object before cloning and for the receiver's port afterwards. The
  // key is unique per message, so a page value that happens to look like a placeholder can never
  // be mistaken for one.
  let placeholderNonce = 0;
  const nextPlaceholderKey = (): string =>
    "__ks_port_" + ++placeholderNonce + "_" + Math.random().toString(36).slice(2);
  const callPortListener = (listener: any, target: any, event: any): void => {
    if (typeof listener === "function") listener.call(target, event);
    else listener.handleEvent.call(listener, event);
  };
  // The placeholder is a one-key plain object, so the clone keeps it and the restore walk can
  // recognize it without touching any other message value.
  const placeholderIndex = (node: object, placeholderKey: string): number | null => {
    const keys = Object.keys(node);
    if (keys.length !== 1 || keys[0] !== placeholderKey) return null;
    const index = (node as Record<string, unknown>)[placeholderKey];
    return typeof index === "number" ? index : null;
  };
  // A Boa-bridged V8 object exposes a foreign Object.prototype, so a prototype comparison alone
  // would miss it; the host's bridge check identifies the ones the clone shim materializes.
  const isPlainRecord = (node: object): boolean => {
    const prototype: object | null = Object.getPrototypeOf(node);
    if (prototype === Object.prototype || prototype === null) return true;
    return isBridged(node) && isBridged(prototype);
  };
  // Copies the containers that can hold a transferred port and leaves every other builtin value
  // for structuredClone, which would otherwise serialize the port itself. A class instance is
  // copied through its own enumerable keys so a port it carries survives, where structuredClone
  // would reject the instance's prototype.
  const isBuiltinClone = (node: object): boolean => {
    if (node instanceof Date || node instanceof RegExp || node instanceof Error) return true;
    if (node instanceof (ksGlobal.ArrayBuffer as typeof ArrayBuffer)) return true;
    if ((ksGlobal.ArrayBuffer as typeof ArrayBuffer).isView(node)) return true;
    if (typeof ksGlobal.Blob === "function" && node instanceof (ksGlobal.Blob as typeof Blob))
      return true;
    if (typeof ksGlobal.URL === "function" && node instanceof (ksGlobal.URL as typeof URL))
      return true;
    return node instanceof KsMessagePort;
  };
  const substitutePorts = (value: unknown, placeholders: Map<KsMessagePort, object>): unknown => {
    const seen = new Map<object, unknown>();
    const walk = (node: unknown): unknown => {
      if (typeof node !== "object" || node === null) return node;
      const placeholder = placeholders.get(node as KsMessagePort);
      if (placeholder !== undefined) return placeholder;
      const copied = seen.get(node);
      if (copied !== undefined) return copied;
      if (Array.isArray(node)) {
        const copy: unknown[] = [];
        seen.set(node, copy);
        for (const item of node as unknown[]) copy.push(walk(item));
        return copy;
      }
      if (node instanceof Map) {
        const copy = new Map<unknown, unknown>();
        seen.set(node, copy);
        for (const [key, item] of node as Map<unknown, unknown>) copy.set(walk(key), walk(item));
        return copy;
      }
      if (node instanceof Set) {
        const copy = new Set<unknown>();
        seen.set(node, copy);
        for (const item of node as Set<unknown>) copy.add(walk(item));
        return copy;
      }
      if (isPlainRecord(node) || !isBuiltinClone(node)) {
        const copy: Record<string, unknown> = {};
        seen.set(node, copy);
        const source = node as Record<string, unknown>;
        for (const key of Object.keys(source)) {
          // defineProperty keeps an own "__proto__" key a property instead of a prototype write.
          Object.defineProperty(copy, key, {
            value: walk(source[key]),
            writable: true,
            enumerable: true,
            configurable: true,
          });
        }
        return copy;
      }
      return node;
    };
    return walk(value);
  };
  // The clone is ours, so the placeholders are replaced in place.
  const restorePorts = (
    value: unknown,
    ports: readonly KsMessagePort[],
    placeholderKey: string,
  ): unknown => {
    const seen = new Set<object>();
    const walk = (node: unknown): unknown => {
      if (typeof node !== "object" || node === null) return node;
      const index = placeholderIndex(node, placeholderKey);
      if (index !== null) return ports[index] ?? node;
      if (seen.has(node)) return node;
      seen.add(node);
      if (Array.isArray(node)) {
        const array = node as unknown[];
        for (let i = 0; i < array.length; i++) array[i] = walk(array[i]);
        return array;
      }
      if (node instanceof Map) {
        const map = node as Map<unknown, unknown>;
        let changed = false;
        const restored = [...map].map(([key, item]) => {
          const nextKey = walk(key);
          const nextItem = walk(item);
          if (nextKey !== key || nextItem !== item) changed = true;
          return [nextKey, nextItem] as [unknown, unknown];
        });
        if (changed) {
          // Re-adding in iteration order keeps the original key order, where delete+set would move
          // a changed key to the end.
          map.clear();
          for (const [key, item] of restored) map.set(key, item);
        }
        return map;
      }
      if (node instanceof Set) {
        const set = node as Set<unknown>;
        let changed = false;
        const restored = [...set].map((item) => {
          const next = walk(item);
          if (next !== item) changed = true;
          return next;
        });
        if (changed) {
          // Re-adding in iteration order keeps the original element order, where delete+add would
          // move a changed element to the end.
          set.clear();
          for (const item of restored) set.add(item);
        }
        return set;
      }
      const object = node as Record<string, unknown>;
      for (const key of Object.keys(object)) {
        // defineProperty keeps an own "__proto__" key a property instead of a prototype write.
        Object.defineProperty(object, key, {
          value: walk(object[key]),
          writable: true,
          enumerable: true,
          configurable: true,
        });
      }
      return object;
    };
    return walk(value);
  };
  // The entanglement must not keep either port alive: a port the page drops is collected, and the
  // surviving peer then receives a close event. The link is therefore a WeakRef where available.
  const WeakRefConstructor: typeof WeakRef | undefined = ksGlobal.WeakRef;
  const FinalizationRegistryConstructor: typeof FinalizationRegistry | undefined =
    ksGlobal.FinalizationRegistry;
  // A port whose message queue is enabled (onmessage/start) or that has a message listener must
  // not be collected: its peer link is weak, so without this a dropped port with a listener would
  // silently stop delivering. HTML keeps such a port alive until it closes.
  const livePorts = new Set<KsMessagePort>();
  const closeRegistry =
    typeof FinalizationRegistryConstructor === "function" && WeakRefConstructor
      ? new FinalizationRegistryConstructor<{ peer: WeakRef<KsMessagePort> }>((held) => {
          const peer = held.peer.deref();
          if (peer) peer._peerCollected();
        })
      : null;
  // WebIDL operations and accessors reject a receiver that is not a port.
  function messagePortOf(receiver: unknown): KsMessagePort {
    if (!(receiver instanceof KsMessagePort)) throw new TypeError("Illegal invocation");
    return receiver;
  }
  class KsMessagePort extends EventTargetConstructor {
    _peerRef: WeakRef<KsMessagePort> | null = null;
    _strongPeer: KsMessagePort | null = null;
    _gcToken: object = {};
    _queue: QueuedMessage[] = [];
    _listeners: Array<{ type: string; listener: any }> = [];
    _started = false;
    _closed = false;
    _detached = false;
    _transferredTo: KsMessagePort | null = null;
    _onmessage: any = null;
    _onmessageerror: any = null;
    _onclose: any = null;
    __ksOwnerIframe?: { isConnected?: boolean };
    // Rest parameters keep the interface's `.length` at 0; only the entangled peer token passes.
    constructor(...args: unknown[]) {
      super();
      if (args[0] !== PORT_TOKEN) throw new TypeError("Illegal constructor");
    }
    get _other(): KsMessagePort | null {
      return this._peerRef ? (this._peerRef.deref() ?? null) : this._strongPeer;
    }
    set _other(port: KsMessagePort | null) {
      if (WeakRefConstructor) {
        this._peerRef = port ? new WeakRefConstructor(port) : null;
        this._strongPeer = null;
      } else {
        this._strongPeer = port;
        this._peerRef = null;
      }
    }
    __ksTrackPeer(peer: KsMessagePort | null): void {
      if (closeRegistry) closeRegistry.unregister(this._gcToken);
      if (!closeRegistry || !peer || !WeakRefConstructor) return;
      closeRegistry.register(this, { peer: new WeakRefConstructor(peer) }, this._gcToken);
    }
    _peerCollected(): void {
      if (this._closed || this._detached) return;
      this._other = null;
      this.__ksTrackPeer(null);
      this._queueClose();
    }
    _queueClose(): void {
      queueTask(() => {
        if (this._closed || this._detached) return;
        let event: any;
        try {
          const EventConstructor: any = ksGlobal.Event;
          event =
            typeof EventConstructor === "function"
              ? new EventConstructor("close")
              : { type: "close" };
        } catch {
          event = { type: "close" };
        }
        this.dispatchEvent(event);
        // A close event leaves nothing to deliver, so the retention ends with it.
        livePorts.delete(this);
      });
    }
    get onmessage(): any {
      return messagePortOf(this)._onmessage;
    }
    set onmessage(handler: any) {
      const port = messagePortOf(this);
      port._onmessage = typeof handler === "function" ? handler : null;
      port.start();
    }
    get onmessageerror(): any {
      return messagePortOf(this)._onmessageerror;
    }
    set onmessageerror(handler: any) {
      messagePortOf(this)._onmessageerror = typeof handler === "function" ? handler : null;
    }
    get onclose(): any {
      return messagePortOf(this)._onclose;
    }
    set onclose(handler: any) {
      messagePortOf(this)._onclose = typeof handler === "function" ? handler : null;
    }
    addEventListener(type: string, listener: any): void {
      if (
        typeof listener !== "function" &&
        !(listener && typeof listener.handleEvent === "function")
      )
        return;
      if (this._listeners.some((entry) => entry.type === type && entry.listener === listener))
        return;
      this._listeners.push({ type, listener });
      if (type === "message") livePorts.add(this);
    }
    removeEventListener(type: string, listener: any): void {
      const listenerIndex = this._listeners.findIndex(
        (entry) => entry.type === type && entry.listener === listener,
      );
      if (listenerIndex === -1) return;
      this._listeners.splice(listenerIndex, 1);
      // A listener-only port was kept alive for that listener. Once the last one is gone and
      // the queue is still disabled, let it be collected again.
      if (
        type === "message" &&
        !this._started &&
        this._onmessage === null &&
        !this._listeners.some((entry) => entry.type === "message")
      ) {
        livePorts.delete(this);
      }
    }
    dispatchEvent(event: any): boolean {
      if (!canDispatch()) return true;
      const type = event && typeof event.type === "string" ? event.type : "";
      for (const entry of this._listeners.slice()) {
        if (entry.type !== type) continue;
        try {
          callPortListener(entry.listener, this, event);
        } catch (error) {
          try {
            console.error(error);
          } catch {}
        }
      }
      const handler =
        type === "message"
          ? this._onmessage
          : type === "messageerror"
            ? this._onmessageerror
            : type === "close"
              ? this._onclose
              : null;
      if (handler) {
        try {
          handler.call(this, event);
        } catch (error) {
          try {
            console.error(error);
          } catch {}
        }
      }
      return !(event && event.defaultPrevented);
    }
    start(): void {
      const port = messagePortOf(this);
      port._started = true;
      livePorts.add(port);
      const pending = port._queue;
      port._queue = [];
      for (const queuedMessage of pending) {
        port._deliver(queuedMessage.data, queuedMessage.ports, queuedMessage.userActivation);
      }
    }
    _deliver(data: unknown, ports: KsMessagePort[] = [], userActivation: unknown = null): void {
      const ownerIframe = this.__ksOwnerIframe;
      if (ownerIframe && ownerIframe.isConnected === false) return;
      queueTask(() => {
        const owner = this.__ksOwnerIframe;
        if (owner && owner.isConnected === false) return;
        let target: any = this;
        while (target._transferredTo) target = target._transferredTo;
        if (target !== this) {
          target._enqueue(data, ports, userActivation);
          return;
        }
        if (this._closed) return;
        const MessageEventCtor: any =
          pageMessageEventCtor() || ksGlobal.MessageEvent || MessageEventConstructor;
        const frozenPorts = Object.freeze(ports.slice());
        let event: object;
        try {
          event = new (MessageEventCtor as PageMessageEventConstructor)("message", {
            data,
            ports: frozenPorts,
            userActivation,
          });
        } catch {
          event = { type: "message", data };
        }
        if (data === undefined) {
          try {
            Object.defineProperty(event, "data", {
              value: undefined,
              configurable: true,
              enumerable: true,
            });
          } catch {}
        }
        for (const [propertyName, propertyValue] of [
          ["ports", frozenPorts],
          ["target", this],
          ["currentTarget", this],
          ["srcElement", this],
        ] as Array<[string, any]>) {
          try {
            Object.defineProperty(event, propertyName, {
              value: propertyValue,
              configurable: true,
              enumerable: true,
            });
          } catch {}
        }
        this.dispatchEvent(event);
      });
    }
    _enqueue(data: unknown, ports: KsMessagePort[] = [], userActivation: unknown = null): void {
      if (this._closed) return;
      if (!this._started) {
        if (this._queue.length < 10_000) {
          this._queue.push({ data, ports, userActivation });
        }
        return;
      }
      this._deliver(data, ports, userActivation);
    }
    __ksTransfer(): KsMessagePort {
      const receivingPort = new KsMessagePort(PORT_TOKEN);
      // The port message queue moves with the port, in order. It starts disabled per the HTML
      // transfer-receiving steps until the receiver installs onmessage or calls start().
      receivingPort._queue = this._queue;
      const peer = this._other;
      if (peer && !peer._closed) {
        receivingPort._other = peer;
        peer._other = receivingPort;
        receivingPort.__ksTrackPeer(peer);
        peer.__ksTrackPeer(receivingPort);
      }
      this._detached = true;
      this._closed = true;
      livePorts.delete(this);
      this._transferredTo = receivingPort;
      this._other = null;
      this.__ksTrackPeer(null);
      this._queue = [];
      return receivingPort;
    }
    postMessage(message: unknown, transferOrOptions: unknown = undefined): void {
      const sourcePort = messagePortOf(this);
      if (arguments.length === 0) {
        throw new TypeError(
          "Failed to execute 'postMessage' on 'MessagePort': 1 argument required, but only 0 present.",
        );
      }
      let transfer: unknown[] = [];
      let includeUserActivation = false;
      const options = transferOrOptions;
      if (options !== undefined && options !== null) {
        if (typeof options !== "object" && typeof options !== "function") {
          throw new TypeError("The provided value is not of type 'StructuredSerializeOptions'.");
        }
        const sequence = options as { [Symbol.iterator]?: unknown; transfer?: unknown };
        if (typeof sequence[Symbol.iterator] === "function") {
          transfer = Array.from(options as Iterable<unknown>);
        } else {
          includeUserActivation =
            (options as { includeUserActivation?: unknown }).includeUserActivation === true;
          const transferList = sequence.transfer;
          if (transferList !== undefined) {
            const iterable = transferList as { [Symbol.iterator]?: unknown } | null;
            if (
              iterable === null ||
              (typeof iterable !== "object" && typeof iterable !== "function") ||
              typeof iterable[Symbol.iterator] !== "function"
            ) {
              throw new TypeError("The provided value cannot be converted to a sequence.");
            }
            transfer = Array.from(transferList as Iterable<unknown>);
          }
        }
      }
      // A closed or detached port still validates and serializes the message: an uncloneable
      // value throws DataCloneError even though the message is then dropped. The check moves
      // below so the port and its transfer list are left untouched only after serialization.
      const seen = new Set<unknown>();
      const portsToTransfer: KsMessagePort[] = [];
      const buffers: ArrayBuffer[] = [];
      for (const transferable of transfer) {
        // sequence<object> rejects primitives; a list built by hand can still reach them.
        if (typeof transferable !== "object" || transferable === null) {
          throw new TypeError("The provided value is not of type 'object'.");
        }
        if (seen.has(transferable)) throw dataCloneError("Duplicate transferable in transfer list");
        seen.add(transferable);
        if (transferable === sourcePort)
          throw dataCloneError("The source port cannot be transferred");
        if (transferable instanceof KsMessagePort) {
          if (transferable._closed || transferable._detached)
            throw dataCloneError("MessagePort is already detached");
          portsToTransfer.push(transferable);
        } else if (transferable instanceof (ksGlobal.ArrayBuffer as typeof ArrayBuffer)) {
          if ((transferable as ArrayBuffer & { detached?: boolean }).detached === true) {
            throw dataCloneError("ArrayBuffer is already detached");
          }
          buffers.push(transferable);
        } else {
          throw dataCloneError("Value is not transferable");
        }
      }
      const placeholderKey = nextPlaceholderKey();
      const placeholders = new Map<KsMessagePort, object>();
      for (const [index, port] of portsToTransfer.entries()) {
        placeholders.set(port, { [placeholderKey]: index });
      }
      const cloneError = (error: unknown): unknown => {
        const name = (error as { name?: unknown } | null)?.name;
        if (name === "DataCloneError") return error;
        return dataCloneError(String((error as { message?: unknown } | null)?.message ?? error));
      };
      // A transferred port has no cloneable form, so every message that carries one is cloned
      // with placeholders that the delivery swaps back for the receiving ports.
      const hasPlaceholders = placeholders.size > 0;
      let cloned: unknown = message;
      if (canStructuredClone) {
        const clone = (value: unknown): unknown =>
          buffers.length
            ? (ksGlobal.structuredClone as PageStructuredClone)(value, { transfer: buffers })
            : (ksGlobal.structuredClone as PageStructuredClone)(value);
        try {
          cloned = clone(hasPlaceholders ? substitutePorts(message, placeholders) : message);
        } catch (error) {
          throw cloneError(error);
        }
      } else {
        for (const buffer of buffers) {
          if (typeof (buffer as { transfer?: unknown }).transfer === "function") {
            try {
              (buffer as { transfer: () => void }).transfer();
            } catch {}
          }
        }
      }
      // Only now does a closed or detached port drop the message, so no port is neutered.
      if (sourcePort._closed || sourcePort._detached) return;
      const outputPorts = portsToTransfer.map((port) => port.__ksTransfer());
      const peer = sourcePort._other;
      if (!peer) return;
      const delivered =
        hasPlaceholders && canStructuredClone
          ? restorePorts(cloned, outputPorts, placeholderKey)
          : cloned;
      const userActivation = includeUserActivation
        ? Object.freeze({ isActive: false, hasBeenActive: false })
        : null;
      peer._enqueue(delivered, outputPorts, userActivation);
    }
    close(): void {
      const port = messagePortOf(this);
      if (port._closed) return;
      port._closed = true;
      livePorts.delete(port);
      port.__ksTrackPeer(null);
      const peer = port._other;
      port._other = null;
      if (!peer || peer._closed || peer._detached) return;
      peer._other = null;
      peer.__ksTrackPeer(null);
      peer._queueClose();
    }
  }
  // WebIDL puts these members on the prototype as enumerable, and postMessage/start/close carry
  // the interface's argument counts (postMessage.length is 1 because of its defaulted parameter).
  for (const key of ["onmessage", "onmessageerror", "onclose", "postMessage", "start", "close"]) {
    const descriptor = Object.getOwnPropertyDescriptor(KsMessagePort.prototype, key);
    if (descriptor) {
      Object.defineProperty(KsMessagePort.prototype, key, { ...descriptor, enumerable: true });
    }
  }
  Object.defineProperty(KsMessagePort, "name", {
    value: "MessagePort",
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(KsMessagePort, "length", {
    value: 0,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(KsMessagePort.prototype, Symbol.toStringTag, {
    value: "MessagePort",
    writable: false,
    enumerable: false,
    configurable: true,
  });
  // The entangled ports live off-instance so a channel exposes port1/port2 only through its
  // prototype accessors, as the interface does.
  const channelPorts = new WeakMap<object, { port1: KsMessagePort; port2: KsMessagePort }>();
  class KsMessageChannel {
    constructor() {
      const port1 = new KsMessagePort(PORT_TOKEN);
      const port2 = new KsMessagePort(PORT_TOKEN);
      port1._other = port2;
      port2._other = port1;
      port1.__ksTrackPeer(port2);
      port2.__ksTrackPeer(port1);
      channelPorts.set(this, { port1, port2 });
    }
    get port1(): KsMessagePort {
      const pair = channelPorts.get(this);
      if (!pair) throw new TypeError("Illegal invocation");
      return pair.port1;
    }
    get port2(): KsMessagePort {
      const pair = channelPorts.get(this);
      if (!pair) throw new TypeError("Illegal invocation");
      return pair.port2;
    }
  }
  for (const key of ["port1", "port2"]) {
    const descriptor = Object.getOwnPropertyDescriptor(KsMessageChannel.prototype, key);
    if (descriptor) {
      Object.defineProperty(KsMessageChannel.prototype, key, { ...descriptor, enumerable: true });
    }
  }
  Object.defineProperty(KsMessageChannel, "name", {
    value: "MessageChannel",
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(KsMessageChannel, "length", {
    value: 0,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(KsMessageChannel.prototype, Symbol.toStringTag, {
    value: "MessageChannel",
    writable: false,
    enumerable: false,
    configurable: true,
  });
  const installGlobal = (name: string, value: unknown): void => {
    try {
      Object.defineProperty(ksGlobal, name, {
        value,
        writable: true,
        configurable: true,
        enumerable: false,
      });
    } catch {
      ksGlobal[name] = value;
    }
  };
  installGlobal("MessageChannel", KsMessageChannel);
  installGlobal("MessagePort", KsMessagePort);
}

type BroadcastMessageEventInit = { data: unknown; origin: string; ports: readonly unknown[] };

type BroadcastMessageEventConstructor = new (
  type: string,
  init: BroadcastMessageEventInit,
) => Event;

// The MessageEvent constructor arrives from the realm as unknown; this is the boundary parse.
function isBroadcastMessageEventConstructor(
  value: unknown,
): value is BroadcastMessageEventConstructor {
  return typeof value === "function";
}

interface BroadcastChannelState {
  name: string;
  origin: string;
  registryKey: string;
  closed: boolean;
  listeners: ShimListenerEntry[];
  onmessage: ((event: Event) => void) | null;
  onmessageerror: ((event: Event) => void) | null;
}

export function createBroadcastChannelClass(
  options: BroadcastChannelOptions,
): BroadcastChannelConstructor {
  const EventTargetConstructor = options.EventTarget;
  const queueTask =
    options.queueTask ??
    ((task: () => void): void => {
      setTimeout(task, 0);
    });
  const cloneValue =
    options.structuredClone ??
    ((value: unknown): unknown => {
      const clone = globalThis.structuredClone;
      return typeof clone === "function" ? clone(value) : value;
    });
  const domExceptionCtor = (): typeof DOMException =>
    options.getDOMExceptionCtor?.() ?? DOMException;
  // Every channel in this realm that shares an origin and name receives a posted message. Opaque
  // origins are keyed by their per-document id so sandboxed documents never hear each other.
  // Peers are held weakly and pruned on register/post so a dropped channel leaves no bucket.
  const peersByOriginAndName = new Map<string, Set<WeakRef<object>>>();
  const stateByChannel = new WeakMap<object, BroadcastChannelState>();
  const livePeers = (registryKey: string): Set<WeakRef<object>> | undefined => {
    const peers = peersByOriginAndName.get(registryKey);
    if (!peers) return undefined;
    for (const peerRef of peers) {
      if (peerRef.deref() === undefined) peers.delete(peerRef);
    }
    if (peers.size === 0) {
      peersByOriginAndName.delete(registryKey);
      return undefined;
    }
    return peers;
  };
  const stateOf = (receiver: unknown): BroadcastChannelState => {
    if (typeof receiver !== "object" || receiver === null) {
      throw new TypeError("Illegal invocation");
    }
    const state = stateByChannel.get(receiver);
    if (!state) throw new TypeError("Illegal invocation");
    return state;
  };
  const createMessageEvent = (data: unknown, origin: string): Event | null => {
    const MessageEventCtor = options.getMessageEventCtor();
    if (!isBroadcastMessageEventConstructor(MessageEventCtor)) return null;
    const init: BroadcastMessageEventInit = { data, origin, ports: [] };
    try {
      const event = new MessageEventCtor("message", init);
      if (data === undefined) {
        try {
          Object.defineProperty(event, "data", {
            value: undefined,
            configurable: true,
            enumerable: true,
          });
        } catch {}
      }
      return event;
    } catch {
      return null;
    }
  };
  const deliverMessage = (
    channel: object,
    state: BroadcastChannelState,
    origin: string,
    data: unknown,
  ): void => {
    if (state.closed || ownerIframeDisconnected(channel)) return;
    // Each receiver gets its own clone of the serialized value.
    const event = createMessageEvent(cloneValue(data), origin);
    if (!event) return;
    try {
      Object.defineProperty(event, "ports", {
        value: Object.freeze([]),
        configurable: true,
        enumerable: true,
      });
    } catch {}
    dispatchShimEvent(channel, state.listeners, event);
  };
  class BroadcastChannel extends EventTargetConstructor {
    __ksOwnerIframe?: IframeOwner;
    constructor(name: unknown) {
      super();
      if (arguments.length === 0) {
        throw new TypeError(
          "Failed to construct 'BroadcastChannel': 1 argument required, but only 0 present.",
        );
      }
      const channelName = String(name);
      const { origin: rawOrigin, opaqueOriginId } = options.getOrigin();
      const origin = rawOrigin === "" ? "null" : rawOrigin;
      // Same origin and same name share a bucket. An opaque document also needs its per-document
      // id so two sandboxed documents never hear each other.
      const originKey = origin === "null" ? `null:${opaqueOriginId}` : origin;
      const registryKey = `${originKey}\u0000${channelName}`;
      stateByChannel.set(this, {
        name: channelName,
        origin,
        registryKey,
        closed: false,
        listeners: [],
        onmessage: null,
        onmessageerror: null,
      });
      const registered = livePeers(registryKey);
      const peers = registered ?? new Set<WeakRef<object>>();
      if (!registered) {
        // Past the cap, prune every dead bucket before adding another so the map stays bounded
        // by live peers, not by history.
        if (peersByOriginAndName.size > MAX_BROADCAST_CHANNEL_BUCKETS) {
          for (const key of [...peersByOriginAndName.keys()]) livePeers(key);
        }
        peersByOriginAndName.set(registryKey, peers);
      }
      peers.add(new WeakRef(this));
    }
    get name(): string {
      return stateOf(this).name;
    }
    get onmessage(): ((event: Event) => void) | null {
      return stateOf(this).onmessage;
    }
    set onmessage(handler: ((event: Event) => void) | null) {
      const state = stateOf(this);
      const next = typeof handler === "function" ? handler : null;
      setShimHandler(state.listeners, "message", state.onmessage, next);
      state.onmessage = next;
    }
    get onmessageerror(): ((event: Event) => void) | null {
      return stateOf(this).onmessageerror;
    }
    set onmessageerror(handler: ((event: Event) => void) | null) {
      const state = stateOf(this);
      const next = typeof handler === "function" ? handler : null;
      setShimHandler(state.listeners, "messageerror", state.onmessageerror, next);
      state.onmessageerror = next;
    }
    addEventListener(type: string, listener: unknown, options?: unknown): void {
      addShimListener(stateOf(this).listeners, type, listener, options);
    }
    removeEventListener(type: string, listener: unknown, options?: unknown): void {
      removeShimListener(stateOf(this).listeners, type, listener, options);
    }
    dispatchEvent(event: Event): boolean {
      return dispatchShimEvent(this, stateOf(this).listeners, event);
    }
    postMessage(message: unknown): void {
      const state = stateOf(this);
      if (arguments.length === 0) {
        throw new TypeError(
          "Failed to execute 'postMessage' on 'BroadcastChannel': 1 argument required, but only 0 present.",
        );
      }
      if (state.closed) {
        const DOMExceptionCtor = domExceptionCtor();
        throw new DOMExceptionCtor("BroadcastChannel is closed", "InvalidStateError");
      }
      // Serialize once at post time so an uncloneable value throws DataCloneError synchronously.
      const cloned = cloneValue(message);
      if (ownerIframeDisconnected(this)) return;
      const peers = livePeers(state.registryKey);
      if (!peers) return;
      for (const peerRef of [...peers]) {
        const peer = peerRef.deref();
        if (!peer || peer === this) continue;
        const peerState = stateByChannel.get(peer);
        if (!peerState || peerState.closed || ownerIframeDisconnected(peer)) continue;
        queueTask(() => {
          deliverMessage(peer, peerState, state.origin, cloned);
        });
      }
    }
    close(): void {
      const state = stateOf(this);
      if (state.closed) return;
      state.closed = true;
      const peers = peersByOriginAndName.get(state.registryKey);
      if (!peers) return;
      for (const peerRef of peers) {
        if (peerRef.deref() === this) peers.delete(peerRef);
      }
      if (peers.size === 0) peersByOriginAndName.delete(state.registryKey);
    }
  }
  // WebIDL members live on the prototype and are enumerable.
  for (const key of ["name", "onmessage", "onmessageerror", "postMessage", "close"]) {
    const descriptor = Object.getOwnPropertyDescriptor(BroadcastChannel.prototype, key);
    if (descriptor) {
      Object.defineProperty(BroadcastChannel.prototype, key, { ...descriptor, enumerable: true });
    }
  }
  Object.defineProperty(BroadcastChannel, "name", {
    value: "BroadcastChannel",
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(BroadcastChannel, "length", {
    value: 1,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(BroadcastChannel.prototype, Symbol.toStringTag, {
    value: "BroadcastChannel",
    writable: false,
    enumerable: false,
    configurable: true,
  });
  return BroadcastChannel;
}

export function installBroadcastChannel(
  targetGlobal: RealmGlobal,
  options: BroadcastChannelOptions,
): BroadcastChannelConstructor {
  const BroadcastChannelClass = createBroadcastChannelClass(options);
  try {
    Object.defineProperty(targetGlobal, "BroadcastChannel", {
      value: BroadcastChannelClass,
      writable: true,
      configurable: true,
      enumerable: false,
    });
  } catch {
    targetGlobal.BroadcastChannel = BroadcastChannelClass;
  }
  return BroadcastChannelClass;
}
