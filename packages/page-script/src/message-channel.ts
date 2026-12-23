// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements page MessageChannel and MessagePort with a pure-JavaScript transport, so page JS
// never reaches the native port.
// The realm global the ports install into: the page's globalThis or a dedicated worker's scope.
// The two share no typed shape, so this stays an arbitrary-key view.
type RealmGlobal = Record<PropertyKey, any>;

type PageStructuredClone = (value: unknown, options?: { transfer: ArrayBuffer[] }) => unknown;

export function installMessageChannel(
  ksGlobal: RealmGlobal,
  pageMessageEventCtor: () => unknown,
  queueTask: (task: () => void) => void = (task) => {
    setTimeout(task, 0);
  },
  canDispatch: () => boolean = () => true,
  isBridged: (value: unknown) => boolean = () => false,
  markTrusted?: (event: unknown, trusted?: boolean) => void,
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
  const EventTargetConstructor: typeof EventTarget = ksGlobal.EventTarget;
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
    constructor(token?: any) {
      super();
      if (token !== PORT_TOKEN) throw new TypeError("Illegal constructor");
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
        markTrusted?.(event, true);
        this._dispatch(event);
        // A close event leaves nothing to deliver, so the retention ends with it.
        livePorts.delete(this);
      });
    }
    get onmessage(): any {
      return this._onmessage;
    }
    set onmessage(handler: any) {
      this._onmessage = typeof handler === "function" ? handler : null;
      this.start();
    }
    get onmessageerror(): any {
      return this._onmessageerror;
    }
    set onmessageerror(handler: any) {
      this._onmessageerror = typeof handler === "function" ? handler : null;
    }
    get onclose(): any {
      return this._onclose;
    }
    set onclose(handler: any) {
      this._onclose = typeof handler === "function" ? handler : null;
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
      markTrusted?.(event, false);
      return this._dispatch(event);
    }
    _dispatch(event: any): boolean {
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
      this._started = true;
      livePorts.add(this);
      while (this._queue.length) {
        const queuedMessage = this._queue.shift()!;
        this._deliver(queuedMessage.data, queuedMessage.ports, queuedMessage.userActivation);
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
          const createTrusted = MessageEventCtor?.__ksCreateTrusted;
          event =
            typeof createTrusted === "function"
              ? createTrusted("message", {
                  data,
                  ports: frozenPorts,
                  userActivation,
                })
              : new (MessageEventCtor as PageMessageEventConstructor)("message", {
                  data,
                  ports: frozenPorts,
                  userActivation,
                });
        } catch {
          event = { type: "message", data };
        }
        for (const [propertyName, propertyValue] of [
          ["ports", frozenPorts],
          ["userActivation", userActivation],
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
        markTrusted?.(event, true);
        this._dispatch(event);
      });
    }
    _enqueue(data: unknown, ports: KsMessagePort[] = [], userActivation: unknown = null): void {
      if (this._closed) return;
      if (!this._started) {
        this._queue.push({ data, ports, userActivation });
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
    postMessage(data?: unknown, transferOrOptions?: unknown): void {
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
        if (transferable === this) throw dataCloneError("The source port cannot be transferred");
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
      let cloned: unknown = data;
      if (canStructuredClone) {
        const clone = (value: unknown): unknown =>
          buffers.length
            ? (ksGlobal.structuredClone as PageStructuredClone)(value, { transfer: buffers })
            : (ksGlobal.structuredClone as PageStructuredClone)(value);
        try {
          cloned = clone(hasPlaceholders ? substitutePorts(data, placeholders) : data);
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
      if (this._closed || this._detached) return;
      const outputPorts = portsToTransfer.map((port) => port.__ksTransfer());
      const peer = this._other;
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
      if (this._closed) return;
      this._closed = true;
      livePorts.delete(this);
      this.__ksTrackPeer(null);
      const peer = this._other;
      this._other = null;
      if (!peer || peer._closed || peer._detached) return;
      peer._other = null;
      peer.__ksTrackPeer(null);
      peer._queueClose();
    }
  }
  {
    const desc = Object.getOwnPropertyDescriptor(KsMessagePort.prototype, "onmessageerror");
    if (desc)
      Object.defineProperty(KsMessagePort.prototype, "onmessageerror", {
        ...desc,
        enumerable: true,
      });
  }
  class KsMessageChannel {
    port1: KsMessagePort;
    port2: KsMessagePort;
    constructor() {
      this.port1 = new KsMessagePort(PORT_TOKEN);
      this.port2 = new KsMessagePort(PORT_TOKEN);
      this.port1._other = this.port2;
      this.port2._other = this.port1;
      this.port1.__ksTrackPeer(this.port2);
      this.port2.__ksTrackPeer(this.port1);
    }
  }
  ksGlobal.MessageChannel = KsMessageChannel;
  ksGlobal.MessagePort = KsMessagePort;
}
