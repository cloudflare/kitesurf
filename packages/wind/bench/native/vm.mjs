// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { spawn } from "node:child_process";
import { readFileSync } from "node:fs";
import {
  isMainThread,
  MessageChannel,
  receiveMessageOnPort,
  Worker,
  workerData,
} from "node:worker_threads";

/** Reads the process peak RSS, or undefined where /proc is unavailable.
 * @returns {number | undefined} */
export function readPeakRssBytes(pid) {
  try {
    const status = readFileSync(`/proc/${pid}/status`, "utf8");
    const match = status.match(/^VmHWM:\s*(\d+)\s*kB$/m);
    return match ? Number(match[1]) * 1024 : undefined;
  } catch {
    return undefined;
  }
}

// Main thread needs synchronous vm.run calls for steps.mjs without busy-spinning
// on non-blocking pipes, so a worker thread owns the child pipes and wakes futex.
function runWorker() {
  const { binary, args, cwd, signal, port } = workerData;
  let child = null;
  let pending = null;
  let buf = Buffer.alloc(0);
  let stderr = "";
  let exited = null;

  const reply = (message) => {
    port.postMessage(message);
    Atomics.store(signal, 0, 1);
    Atomics.notify(signal, 0);
  };

  const fail = (message) => {
    if (!pending) return;
    const done = pending.resolve;
    pending = null;
    done({ fatal: message });
  };

  const finish = (result) => {
    if (!pending) return;
    const done = pending.resolve;
    pending = null;
    done(result);
  };

  const parseFrames = () => {
    while (pending) {
      const nl = buf.indexOf(0x0a);
      if (nl < 0) return;
      const line = buf.subarray(0, nl).toString("utf8");
      if (line.startsWith("P ")) {
        const len = Number(line.slice(2));
        if (buf.length < nl + 1 + len + 1) return;
        const text = buf.subarray(nl + 1, nl + 1 + len).toString("utf8");
        if (buf[nl + 1 + len] !== 0x0a) {
          fail(`bad P terminator after ${len} bytes`);
          return;
        }
        pending.prints.push(text);
        buf = buf.subarray(nl + 1 + len + 1);
        continue;
      }
      if (line.startsWith("D ")) {
        const ns = Number(line.slice(2));
        buf = buf.subarray(nl + 1);
        finish({ prints: pending.prints, ns, error: null });
        return;
      }
      if (line.startsWith("E ")) {
        const [, nsText, lenText] = line.split(" ");
        const ns = Number(nsText);
        const len = Number(lenText);
        if (buf.length < nl + 1 + len + 1) return;
        const error = buf.subarray(nl + 1, nl + 1 + len).toString("utf8");
        if (buf[nl + 1 + len] !== 0x0a) {
          fail(`bad E terminator after ${len} bytes`);
          return;
        }
        buf = buf.subarray(nl + 1 + len + 1);
        finish({ prints: pending.prints, ns, error });
        return;
      }
      fail(`unexpected native output: ${line}`);
      return;
    }
  };

  const startChild = () =>
    new Promise((resolve) => {
      child = spawn(binary, args, { cwd, stdio: ["pipe", "pipe", "pipe"] });
      child.stderr.setEncoding("utf8");
      child.stderr.on("data", (chunk) => {
        stderr = (stderr + chunk).slice(-8192);
      });
      child.stdin.on("error", (err) => fail(`stdin error: ${err.message}`));
      child.stdout.on("data", (chunk) => {
        buf = buf.length ? Buffer.concat([buf, chunk]) : chunk;
        parseFrames();
      });
      child.on("close", (code, exitSignal) => {
        exited = { code, signal: exitSignal, stderr: stderr.trim() };
        fail(`native process exited (${code ?? exitSignal}): ${exited.stderr}`);
      });
      child.once("error", (err) => {
        exited = { code: -1, signal: null, stderr: err.message };
        resolve({ fatal: `spawn ${binary}: ${err.message}` });
      });
      child.once("spawn", () => resolve({ pid: child.pid }));
    });

  const evalRequest = (source, url) =>
    new Promise((resolve) => {
      if (exited) {
        resolve({
          fatal: `native process already exited (${exited.code ?? exited.signal}): ${exited.stderr}`,
        });
        return;
      }
      pending = { prints: [], resolve };
      const payload = Buffer.from(source, "utf8");
      const header = Buffer.from(`${payload.length} ${url}\n`, "utf8");
      child.stdin.write(Buffer.concat([header, payload]));
    });

  const closeChild = () =>
    new Promise((resolve) => {
      if (!child || exited) {
        resolve(exited ?? { code: 0, signal: null, stderr: "" });
        return;
      }
      child.once("close", (code, exitSignal) =>
        resolve({ code, signal: exitSignal, stderr: stderr.trim() }),
      );
      child.stdin.end();
    });

  port.on("message", async (message) => {
    try {
      if (message.type === "start") {
        reply(await startChild());
      } else if (message.type === "eval") {
        reply(await evalRequest(message.source, message.url));
      } else if (message.type === "close") {
        const status = await closeChild();
        reply(status);
        port.close();
      }
    } catch (err) {
      reply({ fatal: String(err?.stack ?? err) });
    }
  });
}

if (!isMainThread) runWorker();

/** Starts the synchronous native VM client used by the benchmark runners.
 * @returns {object} */
export function startNativeVm(binary, cwd, args = []) {
  const signal = new Int32Array(new SharedArrayBuffer(4));
  const { port1, port2 } = new MessageChannel();
  const worker = new Worker(new URL(import.meta.url), {
    workerData: { binary, args, cwd, signal, port: port2 },
    transferList: [port2],
  });
  let closed = false;
  let failed = false;
  let stepNs = 0;
  const reports = {};

  const call = (message) => {
    Atomics.store(signal, 0, 0);
    port1.postMessage(message);
    Atomics.wait(signal, 0, 0);
    const received = receiveMessageOnPort(port1);
    if (!received) {
      failed = true;
      throw new Error("native vm worker exited unexpectedly");
    }
    if (received.message.fatal) {
      failed = true;
      throw new Error(received.message.fatal);
    }
    return received.message;
  };

  const { pid } = call({ type: "start" });

  function run(source, url = "bench.js") {
    const { prints, ns, error } = call({ type: "eval", source, url });
    stepNs += ns;
    for (const line of prints) Object.assign(reports, JSON.parse(line));
    if (error) throw new Error(`${url}: ${error}`);
  }

  // Steps finish only once promises and simulated workload timers have drained,
  // matching workerd/worker.mjs so JetStream async benchmarks do identical work.
  function finish(expression) {
    Object.assign(reports, { done: false, error: null });
    run(`(function () {
      const report = (error) => __print(JSON.stringify({ done: true, error }));
      const fail = (error) => report(String(error) + "\\n" + (error && error.stack));
      try {
        const result = ${expression};
        if (result && result.then) result.then(() => report(null), fail);
        else report(null);
      } catch (error) { fail(error); }
    })()`);
    for (;;) {
      run(
        '__print(JSON.stringify({ timers: typeof __timers === "undefined" ? 0 : __timers.length }))',
      );
      if (reports.timers === 0) break;
      run("__tick()");
    }
    if (reports.error || !reports.done) throw new Error(reports.error ?? "a promise never settled");
  }

  function close() {
    if (closed) return;
    closed = true;
    try {
      if (!failed) {
        const status = call({ type: "close" });
        if (status.code !== 0 || status.signal) {
          throw new Error(
            `native process exited (${status.code ?? status.signal}): ${status.stderr}`,
          );
        }
      }
    } finally {
      port1.close();
      worker.unref();
    }
  }

  return {
    pid,
    reports,
    run,
    finish,
    resetStepNs: () => {
      stepNs = 0;
    },
    takeStepNs: () => stepNs,
    close,
  };
}
