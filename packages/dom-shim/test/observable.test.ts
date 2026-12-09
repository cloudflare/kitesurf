// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it, vi } from "vitest";
import {
  Observable,
  Subscriber,
  finalizeObservableInterfaces,
  installEventTargetWhen,
} from "../src/observable.js";

finalizeObservableInterfaces();
installEventTargetWhen(EventTarget.prototype);

describe("Observable", () => {
  it("subscribes synchronously and completes", () => {
    const values: unknown[] = [];
    const source = new Observable((subscriber) => {
      subscriber.next(1);
      subscriber.next(2);
      subscriber.complete();
      subscriber.next(3);
    });
    source.subscribe({
      next: (value: unknown) => values.push(value),
      complete: () => values.push("complete"),
    });
    expect(values).toEqual([1, 2, "complete"]);
  });

  it("rejects illegal construction and foreign receivers", () => {
    expect(() => Reflect.construct(Observable, [])).toThrow(TypeError);
    expect(() => Reflect.construct(Subscriber, [])).toThrow(TypeError);
    const source = new Observable(() => {});
    const subscribe = source.subscribe;
    expect(() => Reflect.apply(subscribe, {}, [])).toThrow(TypeError);
    expect(Object.prototype.toString.call(source)).toBe("[object Observable]");
    expect(source.subscribe.length).toBe(0);
    expect(Observable.from.length).toBe(1);
  });

  it("runs teardowns in LIFO order after aborting the subscriber signal", () => {
    const events: string[] = [];
    const holder: { subscriber: Subscriber | null } = { subscriber: null };
    const source = new Observable((current) => {
      holder.subscriber = current;
      current.addTeardown(() => events.push("teardown 1"));
      current.addTeardown(() => events.push("teardown 2"));
      current.signal.addEventListener("abort", () => events.push("abort"));
    });
    const controller = new AbortController();
    source.subscribe({}, { signal: controller.signal });
    controller.abort();
    expect(events).toEqual(["abort", "teardown 2", "teardown 1"]);
    expect(holder.subscriber?.active).toBe(false);
  });

  it("starts inactive with a pre-aborted signal and preserves its reason", () => {
    const holder: { subscriber: Subscriber | null } = { subscriber: null };
    const source = new Observable((current) => {
      holder.subscriber = current;
    });
    source.subscribe({}, { signal: AbortSignal.abort("initially aborted") });
    expect(holder.subscriber?.active).toBe(false);
    expect(holder.subscriber?.signal.aborted).toBe(true);
    expect(holder.subscriber?.signal.reason).toBe("initially aborted");
  });

  it("shares a producer until the last subscriber leaves", () => {
    const events: string[] = [];
    let starts = 0;
    const source = new Observable((subscriber) => {
      starts++;
      events.push("start");
      subscriber.addTeardown(() => events.push("teardown"));
    });
    const first = new AbortController();
    const second = new AbortController();
    source.subscribe({}, { signal: first.signal });
    source.subscribe({}, { signal: second.signal });
    expect(starts).toBe(1);
    first.abort();
    expect(events).toEqual(["start"]);
    second.abort();
    expect(events).toEqual(["start", "teardown"]);
  });

  it("maps, filters, takes, and drops", () => {
    const source = new Observable((subscriber) => {
      for (let value = 1; value <= 5; value++) subscriber.next(value);
      subscriber.complete();
    });
    const mapped: unknown[] = [];
    source
      .map((value: unknown, index: number) => Number(value) * 10 + index)
      .filter((value: unknown) => Number(value) % 2 === 0)
      .take(2)
      .subscribe((value: unknown) => mapped.push(value));
    expect(mapped).toEqual([10, 32]);

    const dropped: unknown[] = [];
    source.drop(3).subscribe((value: unknown) => dropped.push(value));
    expect(dropped).toEqual([4, 5]);
  });

  it("converts iterables and promises", async () => {
    const fromArray: unknown[] = [];
    Observable.from([1, 2, 3]).subscribe((value: unknown) => fromArray.push(value));
    expect(fromArray).toEqual([1, 2, 3]);

    const fromPromise: unknown[] = [];
    await new Promise<void>((resolve) => {
      Observable.from(Promise.resolve("value")).subscribe({
        next: (value: unknown) => fromPromise.push(value),
        complete: () => resolve(),
      });
    });
    expect(fromPromise).toEqual(["value"]);
    expect(() => Observable.from(10)).toThrow(TypeError);
  });

  it("takeUntil completes on the notifier", () => {
    const events: unknown[] = [];
    const notifier = new Observable((subscriber) => {
      subscriber.next("stop");
      subscriber.complete();
    });
    new Observable((subscriber) => subscriber.next(1)).takeUntil(notifier).subscribe({
      next: (value: unknown) => events.push(value),
      complete: () => events.push("complete"),
    });
    expect(events).toEqual(["complete"]);
  });

  it("catch and finally handle error and completion", () => {
    const events: unknown[] = [];
    new Observable((subscriber) => subscriber.error("error"))
      .catch(() => [1, 2])
      .finally(() => events.push("finally"))
      .subscribe({
        next: (value: unknown) => events.push(value),
        complete: () => events.push("complete"),
      });
    expect(events).toEqual([1, 2, "finally", "complete"]);
  });

  it("exposes EventTarget.when", () => {
    const target = new EventTarget() as EventTarget & {
      when(type: string): Observable;
    };
    const events: Event[] = [];
    const controller = new AbortController();
    target
      .when("test")
      .subscribe((event: unknown) => events.push(event as Event), { signal: controller.signal });
    const first = new Event("test");
    const second = new Event("test");
    target.dispatchEvent(first);
    controller.abort();
    target.dispatchEvent(second);
    expect(events).toEqual([first]);
  });

  it("runs source teardowns before the completion they trigger", () => {
    const events: unknown[] = [];
    const source = new Observable((subscriber) => {
      subscriber.addTeardown(() => events.push("source teardown"));
      subscriber.next(1);
      subscriber.next(2);
      subscriber.next(3);
      subscriber.complete();
    });
    source.take(2).subscribe({
      next: (value: unknown) => events.push(value),
      complete: () => events.push("complete"),
    });
    expect(events).toEqual([1, 2, "source teardown", "complete"]);
  });

  it("keeps a shared producer open while another subscription remains", () => {
    const events: string[] = [];
    const holder: { subscriber: Subscriber | null } = { subscriber: null };
    const source = new Observable((subscriber) => {
      holder.subscriber = subscriber;
      subscriber.addTeardown(() => events.push("teardown"));
    });
    const first = new AbortController();
    const second = new AbortController();
    source.subscribe({}, { signal: first.signal });
    source.subscribe({}, { signal: second.signal });
    first.abort();
    expect(holder.subscriber?.signal.aborted).toBe(false);
    expect(events).toEqual([]);
    second.abort();
    expect(holder.subscriber?.signal.aborted).toBe(true);
    expect(events).toEqual(["teardown"]);
  });

  it("rejects reduce() with the options signal's abort reason", async () => {
    const controller = new AbortController();
    const promise = new Observable(() => {}).reduce((accumulator: unknown) => accumulator, "seed", {
      signal: controller.signal,
    });
    controller.abort();
    await expect(promise).rejects.toMatchObject({ name: "AbortError" });
  });

  it("finishes a shared producer after first() and some() close their subscription", async () => {
    const run = async (kind: "first" | "some"): Promise<void> => {
      let starts = 0;
      let teardowns = 0;
      let producer: Subscriber | null = null;
      const source = new Observable((subscriber) => {
        starts++;
        producer = subscriber;
        subscriber.addTeardown(() => teardowns++);
      });

      // Keep the producer alive past its own subscriber, with only the promise
      // operator's child subscription left to close it.
      const owner = new AbortController();
      source.subscribe({}, { signal: owner.signal });
      const promise = kind === "first" ? source.first() : source.some(() => true);
      owner.abort();
      producer!.next(1);

      await expect(promise).resolves.toBe(kind === "first" ? 1 : true);
      expect(teardowns).toBe(1);

      // A closed producer is not reused: a later subscription starts a new one.
      const nextOwner = new AbortController();
      source.subscribe({}, { signal: nextOwner.signal });
      expect(starts).toBe(2);
      nextOwner.abort();
    };

    await run("first");
    await run("some");
  });

  it("removes the abort listener when a subscription closes normally", () => {
    const controller = new AbortController();
    const signal = controller.signal;
    const added: Array<{ type: string; listener: unknown }> = [];
    const removed: Array<{ type: string; listener: unknown }> = [];
    const nativeAdd = signal.addEventListener.bind(signal);
    const nativeRemove = signal.removeEventListener.bind(signal);
    Object.defineProperty(signal, "addEventListener", {
      configurable: true,
      value(type: string, listener: unknown, options?: unknown): void {
        added.push({ type, listener });
        nativeAdd(
          type,
          listener as EventListener,
          options as { capture?: boolean; passive?: boolean; once?: boolean },
        );
      },
    });
    Object.defineProperty(signal, "removeEventListener", {
      configurable: true,
      value(type: string, listener: unknown, options?: unknown): void {
        removed.push({ type, listener });
        nativeRemove(type, listener as EventListener, options as { capture?: boolean });
      },
    });

    new Observable((subscriber) => subscriber.complete()).subscribe({}, { signal });

    expect(added).toHaveLength(1);
    expect(added[0].type).toBe("abort");
    expect(removed).toHaveLength(1);
    expect(removed[0].type).toBe("abort");
    expect(removed[0].listener).toBe(added[0].listener);
  });

  it("aborts the switchMap inner controller when the inner completes", () => {
    const anySpy = vi.spyOn(AbortSignal, "any");
    try {
      const inner = new Observable((subscriber) => {
        subscriber.next("inner");
        subscriber.complete();
      });
      const outer = new Observable((subscriber) => {
        subscriber.next("outer");
        subscriber.complete();
      });
      const values: unknown[] = [];
      outer.switchMap(() => inner).subscribe((value: unknown) => values.push(value));

      expect(values).toEqual(["inner"]);
      const combined = anySpy.mock.results[0]?.value as AbortSignal | undefined;
      expect(combined).toBeInstanceOf(AbortSignal);
      expect(combined?.aborted).toBe(true);
    } finally {
      anySpy.mockRestore();
    }
  });

  it("normalizes when() options and rejects non-object options", () => {
    const added: unknown[] = [];
    const removed: unknown[] = [];
    const target = {
      addEventListener(_type: string, _listener: unknown, options: unknown): void {
        added.push(options);
      },
      removeEventListener(_type: string, _listener: unknown, options: unknown): void {
        removed.push(options);
      },
    };
    const when = (
      EventTarget.prototype as EventTarget & {
        when(this: unknown, type: unknown, options?: unknown): Observable;
      }
    ).when;

    const controller = new AbortController();
    const observable: Observable = Reflect.apply(when, target, [
      "test",
      { capture: 1, passive: 1, once: true },
    ]);
    observable.subscribe({}, { signal: controller.signal });
    expect(added).toEqual([{ capture: true, passive: true }]);
    controller.abort();
    expect(removed).toEqual([true]);

    expect(() => Reflect.apply(when, target, ["test", true])).toThrow(TypeError);
    expect(() => Reflect.apply(when, target, ["test", 1])).toThrow(TypeError);
    expect(() => Reflect.apply(when, target, ["test", "yes"])).toThrow(TypeError);
    expect(() => Reflect.apply(when, target, ["test", null])).not.toThrow();
  });

  it("returns a rejected promise for an illegal toArray receiver", async () => {
    const toArray = Observable.prototype.toArray;
    let result: unknown;
    expect(() => {
      result = Reflect.apply(toArray, {}, []);
    }).not.toThrow();
    await expect(result).rejects.toBeInstanceOf(TypeError);
  });

  it("throws TypeError for take(Symbol()) and BigInt amounts", () => {
    const source = new Observable(() => {});
    expect(() => source.take(Symbol())).toThrow(TypeError);
    expect(() => source.take(1n)).toThrow(TypeError);
    const throwing = {
      valueOf(): never {
        throw new RangeError("boom");
      },
    };
    expect(() => source.take(throwing)).toThrow(RangeError);
  });

  it("calls the initializer with undefined this", () => {
    let seen: unknown = "unset";
    const source = new Observable(function (this: unknown) {
      seen = this;
    });
    source.subscribe({});
    expect(seen).toBeUndefined();
  });
});
