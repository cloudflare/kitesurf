// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { spawn } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

const START_TIMEOUT_MS = 30000;
const POLL_INTERVAL_MS = 100;

// Aliases copied from MACOS_PROFILE in packages/core/src/resources/fonts.rs.
const ALIASES = [
  ["Arial", "Arimo"],
  ["Helvetica", "Arimo"],
  ["Helvetica Neue", "Arimo"],
  ["Liberation Sans", "Arimo"],
  ["sans-serif", "Arimo"],
  ["Times New Roman", "Tinos"],
  ["Times", "Tinos"],
  ["Liberation Serif", "Tinos"],
  ["serif", "Tinos"],
  ["Georgia", "Gelasio"],
  ["Courier New", "Noto Sans Mono"],
  ["Courier", "Noto Sans Mono"],
  ["monospace", "Noto Sans Mono"],
];

function xmlEscape(text) {
  return text.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");
}

function fontsConf(fontDir, workDir) {
  const dir = xmlEscape(fontDir);
  const cache = xmlEscape(path.join(workDir, "fontconfig-cache"));
  const aliases = ALIASES.map(
    ([family, prefer]) =>
      `  <alias binding="same"><family>${xmlEscape(family)}</family><prefer><family>${prefer}</family></prefer></alias>`,
  ).join("\n");
  return [
    '<?xml version="1.0"?>',
    '<!DOCTYPE fontconfig SYSTEM "urn:fontconfig:fonts.dtd">',
    "<fontconfig>",
    `  <dir>${dir}</dir>`,
    `  <cachedir>${cache}</cachedir>`,
    "  <selectfont>",
    "    <rejectfont>",
    `      <glob>${dir}/*.shaping.otf</glob>`,
    "    </rejectfont>",
    "  </selectfont>",
    "  <match target=\"font\">",
    "    <edit name=\"hinting\" mode=\"assign\"><bool>false</bool></edit>",
    "    <edit name=\"hintstyle\" mode=\"assign\"><const>hintnone</const></edit>",
    "    <edit name=\"autohint\" mode=\"assign\"><bool>false</bool></edit>",
    "    <edit name=\"antialias\" mode=\"assign\"><bool>true</bool></edit>",
    "    <edit name=\"rgba\" mode=\"assign\"><const>none</const></edit>",
    "  </match>",
    aliases,
    "</fontconfig>",
    "",
  ].join("\n");
}

/**
 * @param {{ binary: string, libDir?: string, fontDir?: string, workDir: string, port: number }} options
 * @returns {Promise<{ endpoint: string, stop: () => Promise<void> }>}
 */
export async function startChrome({ binary, libDir, fontDir, workDir, port }) {
  fs.mkdirSync(workDir, { recursive: true });
  const env = { ...process.env, HOME: workDir };
  delete env.LD_LIBRARY_PATH;
  delete env.FONTCONFIG_FILE;
  if (libDir !== undefined) env.LD_LIBRARY_PATH = libDir;
  if (fontDir !== undefined) {
    const conf = path.join(workDir, "fonts.conf");
    fs.writeFileSync(conf, fontsConf(fontDir, workDir));
    env.FONTCONFIG_FILE = conf;
  }
  const args = [
    "--no-sandbox",
    "--disable-gpu",
    "--hide-scrollbars",
    "--font-render-hinting=none",
    "--disable-lcd-text",
    "--force-color-profile=srgb",
    "--disable-features=IsolateOrigins,site-per-process",
    "--disable-site-isolation-trials",
    `--user-data-dir=${path.join(workDir, "user-data")}`,
    `--remote-debugging-port=${port}`,
  ];
  const child = spawn(binary, args, { env, stdio: ["ignore", "ignore", "pipe"] });
  let stderr = "";
  child.stderr.setEncoding("utf8");
  child.stderr.on("data", (chunk) => {
    stderr += chunk;
  });
  let exitInfo = null;
  child.on("exit", (code, signal) => {
    exitInfo = signal ? `signal ${signal}` : `exit code ${code}`;
  });
  const stop = () => {
    if (child.exitCode !== null || child.signalCode !== null) return Promise.resolve();
    return new Promise((resolve) => {
      child.once("exit", () => resolve());
      child.kill("SIGKILL");
    });
  };
  const versionUrl = `http://127.0.0.1:${port}/json/version`;
  const deadline = Date.now() + START_TIMEOUT_MS;
  let lastError = "";
  while (Date.now() < deadline) {
    if (exitInfo !== null) {
      throw new Error(`chrome: ${binary} stopped (${exitInfo}) before /json/version:\n${stderr}`);
    }
    try {
      const response = await fetch(versionUrl, { signal: AbortSignal.timeout(1000) });
      if (response.ok) {
        const version = await response.json();
        const endpoint = version.webSocketDebuggerUrl;
        if (typeof endpoint === "string" && endpoint !== "") {
          return { endpoint, stop };
        }
        lastError = "/json/version has no webSocketDebuggerUrl";
      } else {
        lastError = `HTTP ${response.status}`;
      }
    } catch (error) {
      lastError = error.message;
    }
    await new Promise((resolve) => setTimeout(resolve, POLL_INTERVAL_MS));
  }
  await stop();
  throw new Error(
    `chrome: /json/version on port ${port} not ready after ${START_TIMEOUT_MS / 1000}s (${lastError}):\n${stderr}`,
  );
}
