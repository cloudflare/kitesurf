// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Spreads page fetches over extra loopback invocations so each stays under the 6-socket cap.

import { RpcTarget, WorkerEntrypoint } from "cloudflare:workers";

const SLOTS_PER_INVOCATION = 6;
const MAX_LANE_CONTROLLERS = 256;

export const MAX_FETCH_LANES = 7;

export type LaneReply = { status: number; response: Response } | { error: string };

export type LaneStub = {
  send(id: number, request: Request): Promise<LaneReply>;
  cancel(id: number): void;
  [Symbol.dispose]?(): void;
};

export type FetchVia = (request: Request) => Promise<Response>;

export class FetchLaneHandle extends RpcTarget {
  private controllers = new Map<number, AbortController>();

  async send(id: number, request: Request): Promise<LaneReply> {
    const controller = new AbortController();
    this.controllers.set(id, controller);
    if (this.controllers.size > MAX_LANE_CONTROLLERS) {
      const oldest = this.controllers.keys().next().value;
      if (oldest !== undefined) this.controllers.delete(oldest);
    }
    try {
      const response = await fetch(new Request(request, { signal: controller.signal }));
      if (response.status >= 200 && response.status <= 599) {
        return { status: response.status, response };
      }
      // The RPC receiver cannot rebuild a status outside 200-599, so carry the real one.
      return {
        status: response.status,
        response: new Response(response.body, { status: 500, headers: response.headers }),
      };
    } catch (err) {
      this.controllers.delete(id);
      return { error: err instanceof Error ? err.message : String(err) };
    }
  }

  cancel(id: number): void {
    const controller = this.controllers.get(id);
    if (!controller) return;
    this.controllers.delete(id);
    controller.abort();
  }
}

export class FetchLane extends WorkerEntrypoint {
  open(): FetchLaneHandle {
    return new FetchLaneHandle();
  }
}

type SlotLease = { via: FetchVia; release(): void };
type Waiter = { resolve(lease: SlotLease): void; reject(reason: unknown): void; detach(): void };
type Lane = { handle: LaneStub; inFlight: number; retired: boolean };

function laneResponse(result: { status: number; response: Response }): Response {
  const response = result.response;
  if (result.status === response.status) return response;
  Object.defineProperty(response, "status", { value: result.status, configurable: true });
  return response;
}

export class FetchLanes {
  private readonly openLane: (() => Promise<LaneStub>) | undefined;
  private readonly maxLanes: number;
  private readonly lanes: Lane[] = [];
  private readonly waiters: Waiter[] = [];
  private directInFlight = 0;
  private opening = 0;
  private lanesDisabled = false;
  private nextRequestId = 0;

  constructor(openLane: (() => Promise<LaneStub>) | undefined, maxLanes: number) {
    this.openLane = openLane;
    this.maxLanes = maxLanes;
  }

  async run<T>(
    signal: AbortSignal | null | undefined,
    send: (via: FetchVia) => Promise<T>,
  ): Promise<T> {
    const lease = await this.acquire(signal);
    try {
      return await send(lease.via);
    } finally {
      lease.release();
    }
  }

  private acquire(signal: AbortSignal | null | undefined): Promise<SlotLease> {
    if (signal?.aborted) return Promise.reject(signal.reason);
    return Promise.resolve(this.claimDirect() ?? this.claimLane() ?? this.enqueue(signal));
  }

  private enqueue(signal: AbortSignal | null | undefined): Promise<SlotLease> {
    return new Promise<SlotLease>((resolve, reject) => {
      const waiter: Waiter = { resolve, reject, detach: () => {} };
      if (signal) {
        const onAbort = (): void => {
          const index = this.waiters.indexOf(waiter);
          if (index !== -1) this.waiters.splice(index, 1);
          reject(signal.reason);
        };
        signal.addEventListener("abort", onAbort, { once: true });
        waiter.detach = () => signal.removeEventListener("abort", onAbort);
      }
      this.waiters.push(waiter);
      this.openLanesForWaiters();
    });
  }

  private openLanesForWaiters(): void {
    const openLane = this.openLane;
    if (!openLane) return;
    while (
      !this.lanesDisabled &&
      this.lanes.length + this.opening < this.maxLanes &&
      this.waiters.length > this.opening * SLOTS_PER_INVOCATION
    ) {
      this.opening += 1;
      Promise.resolve()
        .then(openLane)
        .then(
          (handle) => {
            this.opening -= 1;
            this.lanes.push({ handle, inFlight: 0, retired: false });
            this.dispatchWaiters();
          },
          () => {
            this.opening -= 1;
            if (this.lanesDisabled) return;
            this.lanesDisabled = true;
            console.warn("[ks-fetch-lanes] failed to open a fetch lane; using direct slots only");
          },
        );
    }
  }

  private claimDirect(): SlotLease | null {
    if (this.directInFlight >= SLOTS_PER_INVOCATION) return null;
    this.directInFlight += 1;
    return {
      via: fetch,
      release: () => {
        this.directInFlight -= 1;
        this.dispatchWaiters();
      },
    };
  }

  private claimLane(): SlotLease | null {
    for (const lane of this.lanes) {
      if (lane.inFlight >= SLOTS_PER_INVOCATION) continue;
      lane.inFlight += 1;
      return {
        via: (request) => this.sendOnLane(lane, request),
        release: () => {
          lane.inFlight -= 1;
          if (lane.retired && lane.inFlight === 0) this.disposeLane(lane);
          this.dispatchWaiters();
        },
      };
    }
    return null;
  }

  private sendOnLane(lane: Lane, request: Request): Promise<Response> {
    const signal = request.signal;
    if (signal.aborted) return Promise.reject(signal.reason);
    const id = ++this.nextRequestId;
    const stripped = new Request(request, { signal: null });
    return new Promise<Response>((resolve, reject) => {
      signal.addEventListener(
        "abort",
        () => {
          void Promise.resolve()
            .then(() => lane.handle.cancel(id))
            .catch(() => {});
          reject(signal.reason);
        },
        { once: true },
      );
      Promise.resolve()
        .then(() => lane.handle.send(id, stripped))
        .then(
          (result) => {
            if (signal.aborted) {
              if ("response" in result) void result.response.body?.cancel().catch(() => {});
              return;
            }
            if ("error" in result) reject(new TypeError(result.error));
            else resolve(laneResponse(result));
          },
          (err) => {
            if (signal.aborted) return;
            this.retireLane(lane);
            reject(err);
          },
        );
    });
  }

  private dispatchWaiters(): void {
    while (this.waiters.length > 0) {
      const lease = this.claimDirect() ?? this.claimLane();
      if (!lease) return;
      const waiter = this.waiters.shift();
      if (!waiter) return;
      waiter.detach();
      waiter.resolve(lease);
    }
  }

  private retireLane(lane: Lane): void {
    if (lane.retired) return;
    lane.retired = true;
    const index = this.lanes.indexOf(lane);
    if (index !== -1) this.lanes.splice(index, 1);
    if (lane.inFlight === 0) this.disposeLane(lane);
    this.openLanesForWaiters();
  }

  private disposeLane(lane: Lane): void {
    try {
      lane.handle[Symbol.dispose]?.();
    } catch {}
  }
}
