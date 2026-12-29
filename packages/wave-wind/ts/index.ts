// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Drop-V8 page isolate: wraps wave-wind's wasm behind the PageScript RPC surface.

import { WorkerEntrypoint, abortIsolate } from "cloudflare:workers";
import { RetainedPageScriptSession } from "./session.ts";
import type { SessionInit } from "./types.ts";

interface PageScriptEnv {
  KS_ISOLATE_STAMP?: string;
  KS_INIT_SCRIPTS?: string;
  KS_USER_AGENT?: string;
  KS_REFERRER?: string;
}

interface PageScriptCtxProps {
  KS_ISOLATE_STAMP?: string;
}

export class PageScript extends WorkerEntrypoint<PageScriptEnv> {
  private readonly stamp: string;
  private readonly initScripts: string[];
  private readonly userAgent: string;
  private readonly referrer: string;

  constructor(ctx: ExecutionContext<PageScriptCtxProps>, env: PageScriptEnv) {
    super(ctx, env);
    const props = (ctx as ExecutionContext & { props?: PageScriptCtxProps }).props;
    this.stamp = (env && env.KS_ISOLATE_STAMP) || (props && props.KS_ISOLATE_STAMP) || "";
    this.initScripts = [];
    const rawInit = env && typeof env.KS_INIT_SCRIPTS === "string" ? env.KS_INIT_SCRIPTS : "";
    if (rawInit) {
      try {
        const parsed: unknown = JSON.parse(rawInit);
        if (Array.isArray(parsed)) {
          this.initScripts = parsed.filter((item): item is string => typeof item === "string");
        }
      } catch {}
    }
    this.userAgent = env && typeof env.KS_USER_AGENT === "string" ? env.KS_USER_AGENT : "";
    this.referrer = env && typeof env.KS_REFERRER === "string" ? env.KS_REFERRER : "";
  }

  openSession(init?: SessionInit): RetainedPageScriptSession {
    return new RetainedPageScriptSession(init, this.stamp, {
      initScripts: this.initScripts,
      userAgent: this.userAgent,
      referrer: this.referrer,
    });
  }

  killIsolate(reason?: string): void {
    try {
      abortIsolate(`kitesurf: ${reason || "generation retired"}`);
    } catch {}
  }
}

export default PageScript;
