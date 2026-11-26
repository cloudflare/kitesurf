// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const LEGACY_PAIRS = [
  ["transition", "transitionend", "webkitTransitionEnd"],
  ["animation", "animationstart", "webkitAnimationStart"],
  ["animation", "animationend", "webkitAnimationEnd"],
] as const;

const PAGE = `<!doctype html><style>
  @keyframes fade { from { opacity: 0 } to { opacity: 1 } }
  .tx { width: 100px; transition: width 40ms linear }
  .tx.go { width: 200px }
  .anim { animation: fade 40ms linear }
</style>`;

for (const [kind, modern, legacy] of LEGACY_PAIRS) {
  test(`${modern} aliases to ${legacy} only for UA dispatch`, async ({ page }) => {
    await setContent(page, PAGE);

    const result = await page.evaluate(
      async (kind, modern, legacy) => {
        interface SeenEvent {
          target: boolean;
          type: string;
        }

        const waitForEvent = (
          target: Element,
          type: string,
          timeoutMs: number,
        ): Promise<SeenEvent | null> =>
          new Promise((resolve) => {
            const timer = setTimeout(() => resolve(null), timeoutMs);
            target.addEventListener(
              type,
              (event) => {
                clearTimeout(timer);
                resolve({ target: event.target === target, type: event.type });
              },
              { once: true },
            );
          });

        const trigger = (target: Element): void => {
          if (kind === "transition") {
            target.className = "tx";
            getComputedStyle(target).width;
            target.classList.add("go");
          } else {
            target.className = "anim";
            getComputedStyle(target).opacity;
          }
        };

        // A modern listener on an unrelated element keeps the engine's drain armed.
        const arm = document.createElement("div");
        document.body.appendChild(arm);
        arm.addEventListener(modern, () => {});

        const positiveTarget = document.createElement("div");
        document.body.appendChild(positiveTarget);
        const positive = waitForEvent(positiveTarget, legacy, 2_000);
        trigger(positiveTarget);

        const bothTarget = document.createElement("div");
        document.body.appendChild(bothTarget);
        const legacyOnBoth: string[] = [];
        bothTarget.addEventListener(legacy, () => legacyOnBoth.push("legacy"));
        const modernEvent = waitForEvent(bothTarget, modern, 2_000);
        trigger(bothTarget);
        const modernSeen = await modernEvent;
        // Give a wrongly aliased legacy dispatch time to arrive.
        await new Promise((resolve) => setTimeout(resolve, 100));

        const scriptTarget = document.createElement("div");
        document.body.appendChild(scriptTarget);
        const scripted: string[] = [];
        scriptTarget.addEventListener(legacy, (event) => scripted.push(event.type));
        scriptTarget.dispatchEvent(new Event(modern));
        scriptTarget.dispatchEvent(new Event(legacy));

        return {
          positive: await positive,
          both: modernSeen === null ? [] : ["modern", ...legacyOnBoth],
          scripted,
        };
      },
      kind,
      modern,
      legacy,
    );

    expect(result.positive).toEqual({ target: true, type: legacy });
    expect(result.both).toEqual(["modern"]);
    expect(result.scripted).toEqual([legacy]);
  }, 120_000);
}
