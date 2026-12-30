// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("a shadow host cannot enter its own shadow tree", async ({ page }) => {
  await setContent(
    page,
    '<div id="outer"><div id="host"><span id="kid">k</span></div></div>' +
      '<div id="box"><template id="t"><b>in</b></template></div>',
  );
  const result = await page.evaluate(() => {
    const attempt = (fn: () => void): string => {
      try {
        fn();
        return "ok";
      } catch (e) {
        return (e as Error).name;
      }
    };
    const outer = document.getElementById("outer")!;
    const host = document.getElementById("host")!;
    const root = host.attachShadow({ mode: "open" });
    const desc = root.appendChild(document.createElement("div"));
    const leaf = desc.appendChild(document.createElement("span"));
    const snap = () => [document.body.innerHTML, root.innerHTML].join("|");
    const before = snap();
    const errors = [
      attempt(() => root.appendChild(host)),
      attempt(() => root.insertBefore(host, null)),
      attempt(() => root.append(host)),
      attempt(() => leaf.appendChild(host)),
      attempt(() => root.appendChild(outer)),
    ];
    const unchanged = snap() === before;
    const innerHost = desc.appendChild(document.createElement("div"));
    const inner = innerHost.attachShadow({ mode: "open" });
    const nestedBefore = snap();
    const nested = attempt(() => inner.appendChild(host));
    const nestedUnchanged = snap() === nestedBefore;
    const closedHost = document.createElement("div");
    document.body.append(closedHost);
    const closed = closedHost.attachShadow({ mode: "closed" });
    const closedChild = closed.appendChild(document.createElement("p"));
    const closedBefore = document.body.innerHTML;
    const closedErrors = [
      attempt(() => closed.appendChild(closedHost)),
      attempt(() => closedChild.appendChild(closedHost)),
    ];
    const closedUnchanged = document.body.innerHTML === closedBefore;
    const outsider = document.createElement("em");
    root.appendChild(outsider);
    const kid = document.getElementById("kid")!;
    root.appendChild(kid);
    const box = document.getElementById("box")!;
    const template = document.getElementById("t") as HTMLTemplateElement;
    const templateErr = attempt(() => template.content.appendChild(box));
    return {
      errors,
      unchanged,
      nested,
      nestedUnchanged,
      closedErrors,
      closedUnchanged,
      outerStillHasHost: host.parentNode === outer,
      outsiderInRoot: outsider.parentNode === root,
      kidInRoot: kid.parentNode === root,
      hostLightEmpty: host.childNodes.length === 0,
      templateErr,
      templateOuter: template.outerHTML,
      boxHasTemplate: box.firstChild === template,
    };
  });
  expect(result).toEqual({
    errors: Array(5).fill("HierarchyRequestError"),
    unchanged: true,
    nested: "HierarchyRequestError",
    nestedUnchanged: true,
    closedErrors: Array(2).fill("HierarchyRequestError"),
    closedUnchanged: true,
    outerStillHasHost: true,
    outsiderInRoot: true,
    kidInRoot: true,
    hostLightEmpty: true,
    templateErr: "HierarchyRequestError",
    templateOuter: '<template id="t"><b>in</b></template>',
    boxHasTemplate: true,
  });
});
