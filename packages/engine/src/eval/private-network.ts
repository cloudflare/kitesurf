// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Private Network Access: a document may not reach an address space more private than its own.
// Hostnames and IP literals are classified here. A public name that resolves to a private
// address (DNS rebinding) needs egress-level pinning; Workers cannot pin arbitrary raw TCP.

export type AddressSpace = "loopback" | "private" | "public";

const RANK: Record<AddressSpace, number> = { loopback: 0, private: 1, public: 2 };

function ipv4Space(host: string): AddressSpace | null {
  const parts = host.split(".");
  if (parts.length !== 4) return null;
  const octets: number[] = [];
  for (const part of parts) {
    if (!/^\d{1,3}$/.test(part)) return null;
    const value = Number(part);
    if (value > 255) return null;
    octets.push(value);
  }
  const [a = 0, b = 0, c = 0] = octets;
  if (a === 127 || a === 0) return "loopback";
  if (
    a === 10 ||
    (a === 172 && b >= 16 && b <= 31) ||
    (a === 192 && b === 168) ||
    (a === 100 && b >= 64 && b <= 127) ||
    (a === 192 && b === 0 && (c === 0 || c === 2)) ||
    (a === 192 && b === 88 && c === 99) ||
    (a === 198 && (b === 18 || b === 19)) ||
    (a === 198 && b === 51 && c === 100) ||
    (a === 203 && b === 0 && c === 113)
  ) {
    return "private";
  }
  // Link-local, multicast and reserved.
  if ((a === 169 && b === 254) || a >= 224) return "private";
  return "public";
}

function parseIpv6(host: string): number[] | null {
  let text = host;
  const zone = text.indexOf("%");
  if (zone >= 0) text = text.slice(0, zone);
  const lastColon = text.lastIndexOf(":");
  if (lastColon >= 0 && text.includes(".", lastColon)) {
    const tail = text
      .slice(lastColon + 1)
      .split(".")
      .map(Number);
    if (tail.length !== 4 || tail.some((n) => !Number.isInteger(n) || n < 0 || n > 255)) {
      return null;
    }
    const [a = 0, b = 0, c = 0, d = 0] = tail;
    const hi = ((a << 8) | b).toString(16);
    const lo = ((c << 8) | d).toString(16);
    text = `${text.slice(0, lastColon)}:${hi}:${lo}`;
  }
  const halves = text.split("::");
  if (halves.length > 2) return null;
  const parseSide = (side: string): number[] | null => {
    if (side === "") return [];
    const out: number[] = [];
    for (const group of side.split(":")) {
      if (!/^[0-9a-fA-F]{1,4}$/.test(group)) return null;
      out.push(Number.parseInt(group, 16));
    }
    return out;
  };
  const left = parseSide(halves[0] ?? "");
  const right = halves.length === 2 ? parseSide(halves[1] ?? "") : [];
  if (!left || !right) return null;
  if (halves.length === 2) {
    const missing = 8 - left.length - right.length;
    if (missing < 1) return null;
    return [...left, ...new Array<number>(missing).fill(0), ...right];
  }
  return left.length === 8 ? left : null;
}

function embeddedIpv4(hi: number, lo: number): string {
  return `${hi >> 8}.${hi & 0xff}.${lo >> 8}.${lo & 0xff}`;
}

function ipv6Space(host: string): AddressSpace {
  const parsed = parseIpv6(host);
  if (!parsed) return "private";
  const [g0 = 0, g1 = 0, g2 = 0, g3 = 0, g4 = 0, g5 = 0, g6 = 0, g7 = 0] = parsed;
  if (parsed.every((v) => v === 0) || (parsed.slice(0, 7).every((v) => v === 0) && g7 === 1)) {
    return "loopback";
  }
  if (g0 === 0 && g1 === 0 && g2 === 0 && g3 === 0 && g4 === 0 && g5 === 0xffff) {
    return ipv4Space(embeddedIpv4(g6, g7)) ?? "public";
  }
  if (g0 === 0 && g1 === 0 && g2 === 0 && g3 === 0 && g4 === 0xffff && g5 === 0) {
    return ipv4Space(embeddedIpv4(g6, g7)) ?? "public";
  }
  if (g0 === 0 && g1 === 0 && g2 === 0 && g3 === 0 && g4 === 0 && g5 === 0) {
    return ipv4Space(embeddedIpv4(g6, g7)) ?? "private";
  }
  // NAT64 well-known and local-use prefixes, 6to4 and Teredo transition ranges.
  if (g0 === 0x64 && g1 === 0xff9b) return "private";
  if (g0 === 0x2002 || (g0 === 0x2001 && g1 === 0)) return "private";
  // Documentation, benchmarking, ORCHID, discard-only, unique local, link/site-local, multicast.
  if (
    (g0 === 0x2001 && g1 === 0xdb8) ||
    (g0 === 0x2001 && g1 === 2) ||
    (g0 === 0x2001 && g1 >= 0x10 && g1 <= 0x1f) ||
    (g0 === 0x100 && g1 === 0) ||
    (g0 & 0xfe00) === 0xfc00 ||
    (g0 & 0xffc0) === 0xfe80 ||
    (g0 & 0xffc0) === 0xfec0 ||
    (g0 & 0xff00) === 0xff00
  ) {
    return "private";
  }
  return "public";
}

/** The address space a URL's host names, from the parsed (normalised) hostname. */
export function addressSpaceOf(url: URL): AddressSpace {
  // `url.hostname` keeps a trailing dot, and `localhost.` still resolves to loopback.
  const host = url.hostname.toLowerCase().replace(/\.$/, "");
  if (host.startsWith("[") && host.endsWith("]")) return ipv6Space(host.slice(1, -1));
  if (host === "localhost" || host.endsWith(".localhost")) return "loopback";
  return ipv4Space(host) ?? "public";
}

/** Why a request from `initiatorOrigin` may not reach `target`, or null when it may.
 *  An opaque or unknown initiator counts as public. */
export function privateNetworkRefusal(target: URL, initiatorOrigin: string): string | null {
  const targetSpace = addressSpaceOf(target);
  if (targetSpace === "public") return null;
  let initiatorSpace: AddressSpace = "public";
  try {
    if (initiatorOrigin) initiatorSpace = addressSpaceOf(new URL(initiatorOrigin));
  } catch {}
  if (RANK[targetSpace] >= RANK[initiatorSpace]) return null;
  return (
    `kitesurf: a ${initiatorSpace} document may not reach the ${targetSpace} address ` +
    `${target.host} (set KITESURF_ALLOW_PRIVATE_NETWORK=1 to allow it)`
  );
}
