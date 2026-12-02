// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// ReportingObserver and Report, wired to the script gate's CSP refusals. Reports are queued in
// the page isolate and delivered to an observing callback on the next task. Deprecation and
// intervention reports are not produced: the engine has no source for them.

export interface CspViolationInput {
  blockedURL: string;
  disposition: "enforce" | "report";
  documentURL: string;
  effectiveDirective: string;
  originalPolicy: string;
  sample: string;
}

type ReportBody = {
  blockedURL: string;
  disposition: "enforce" | "report";
  documentURL: string;
  effectiveDirective: string;
  originalPolicy: string;
  referrer: string;
  sample: string;
  statusCode: number;
};

type ReportRecord = {
  type: string;
  url: string;
  body: ReportBody;
};

type ObserverState = {
  callback: Function;
  types: string[] | null;
  buffer: object[];
  observing: boolean;
  scheduled: boolean;
};

const reportRecords = new WeakMap<object, ReportRecord>();
const observerStates = new WeakMap<object, ObserverState>();
let observing: object[] = [];
let scheduleDelivery: (callback: () => void) => void = (callback) => queueMicrotask(callback);

class Report {
  constructor() {
    throw new TypeError("Illegal constructor");
  }
  get type(): string {
    return reportRecords.get(this)?.type ?? "";
  }
  get url(): string {
    return reportRecords.get(this)?.url ?? "";
  }
  get body(): ReportBody {
    return reportRecords.get(this)?.body ?? emptyBody();
  }
  toJSON(): ReportRecord {
    return { type: this.type, url: this.url, body: this.body };
  }
  get [Symbol.toStringTag](): string {
    return "Report";
  }
}

function emptyBody(): ReportBody {
  return {
    blockedURL: "",
    disposition: "enforce",
    documentURL: "",
    effectiveDirective: "",
    originalPolicy: "",
    referrer: "",
    sample: "",
    statusCode: 0,
  };
}

function makeReport(type: string, url: string, body: ReportBody): object {
  const report = Object.create(Report.prototype) as object;
  reportRecords.set(report, { type, url, body });
  return report;
}

function stateOf(observer: object, method: string): ObserverState {
  const state = observerStates.get(observer);
  if (!state) {
    throw new TypeError(`Failed to execute '${method}' on 'ReportingObserver': Illegal invocation`);
  }
  return state;
}

class ReportingObserver {
  constructor(callback: unknown, options?: unknown) {
    if (typeof callback !== "function") {
      throw new TypeError(
        "Failed to construct 'ReportingObserver': parameter 1 is not of type 'Function'.",
      );
    }
    const init = (options ?? {}) as Record<string, unknown>;
    const rawTypes = init.types as Iterable<unknown> | undefined;
    const types =
      rawTypes === undefined || rawTypes === null
        ? null
        : Array.from(rawTypes, (type) => String(type));
    observerStates.set(this, {
      callback,
      types,
      buffer: [],
      observing: false,
      scheduled: false,
    });
  }
  observe(): void {
    const state = stateOf(this, "observe");
    state.observing = true;
    if (!observing.includes(this)) observing.push(this);
  }
  disconnect(): void {
    const state = stateOf(this, "disconnect");
    state.observing = false;
    state.buffer = [];
    observing = observing.filter((observer) => observer !== this);
  }
  takeRecords(): object[] {
    const state = stateOf(this, "takeRecords");
    const records = state.buffer;
    state.buffer = [];
    return records;
  }
  get [Symbol.toStringTag](): string {
    return "ReportingObserver";
  }
}

function schedule(observer: object, state: ObserverState): void {
  if (state.scheduled) return;
  state.scheduled = true;
  scheduleDelivery(() => {
    state.scheduled = false;
    if (!state.observing || state.buffer.length === 0) return;
    const records = state.buffer;
    state.buffer = [];
    try {
      state.callback.call(observer, records, observer);
    } catch (error) {
      try {
        (globalThis as { reportError?: (value: unknown) => void }).reportError?.(error);
      } catch {}
    }
  });
}

function enqueue(type: string, url: string, body: ReportBody): void {
  for (const observer of observing.slice()) {
    const state = observerStates.get(observer);
    if (!state || !state.observing) continue;
    if (state.types !== null && !state.types.includes(type)) continue;
    state.buffer.push(makeReport(type, url, body));
    schedule(observer, state);
  }
}

/** Queue a csp-violation report for every observer that accepts the type. */
export function reportCspViolation(input: CspViolationInput): void {
  if (observing.length === 0) return;
  enqueue("csp-violation", input.documentURL, {
    blockedURL: input.blockedURL,
    disposition: input.disposition,
    documentURL: input.documentURL,
    effectiveDirective: input.effectiveDirective,
    originalPolicy: input.originalPolicy,
    referrer: "",
    sample: input.sample,
    statusCode: 200,
  });
}

/** Install ReportingObserver and Report unless the page realm already exposes them. */
export function installReportingObserver(global: object): void {
  observing = [];
  const nativeSetTimeout = (globalThis as { setTimeout?: unknown }).setTimeout;
  scheduleDelivery =
    typeof nativeSetTimeout === "function"
      ? (callback) => {
          Reflect.apply(nativeSetTimeout, globalThis, [callback, 0]);
        }
      : (callback) => queueMicrotask(callback);
  const pageGlobal = global as { ReportingObserver?: unknown; Report?: unknown };
  if (typeof pageGlobal.ReportingObserver === "undefined") {
    Object.defineProperty(global, "ReportingObserver", {
      value: ReportingObserver,
      writable: true,
      configurable: true,
      enumerable: false,
    });
  }
  if (typeof pageGlobal.Report === "undefined") {
    Object.defineProperty(global, "Report", {
      value: Report,
      writable: true,
      configurable: true,
      enumerable: false,
    });
  }
}
