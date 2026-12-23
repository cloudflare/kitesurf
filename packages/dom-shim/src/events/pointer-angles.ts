// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Pointer Events Level 3 §4.1.1 tilt and spherical angle conversion.

const RAD_TO_DEG = 180 / Math.PI;
const HALF_PI = Math.PI / 2;
const THREE_HALF_PI = (3 * Math.PI) / 2;
const TWO_PI = 2 * Math.PI;

function normalizeZero(value: number): number {
  return value === 0 ? 0 : value;
}

export function tiltToSpherical(
  tiltX: number,
  tiltY: number,
): { altitudeAngle: number; azimuthAngle: number } {
  const x = normalizeZero(tiltX);
  const y = normalizeZero(tiltY);
  const xRad = (x * Math.PI) / 180;
  const yRad = (y * Math.PI) / 180;
  return {
    altitudeAngle: altitudeFromTilt(x, y, xRad, yRad),
    azimuthAngle: azimuthFromTilt(x, y, xRad, yRad),
  };
}

function altitudeFromTilt(x: number, y: number, xRad: number, yRad: number): number {
  // A tilt of 90 degrees is vertical, where tan is not a finite slope.
  if (Math.abs(x) === 90 || Math.abs(y) === 90) return 0;
  const tanX = Math.tan(xRad);
  const tanY = Math.tan(yRad);
  return Math.atan(1 / Math.sqrt(tanX * tanX + tanY * tanY));
}

function azimuthFromTilt(x: number, y: number, xRad: number, yRad: number): number {
  // On an axis the azimuth is one of the four cardinal directions.
  if (x === 0) return y > 0 ? HALF_PI : y < 0 ? THREE_HALF_PI : 0;
  if (y === 0) return x < 0 ? Math.PI : 0;
  if (Math.abs(x) === 90 || Math.abs(y) === 90) return 0;
  const azimuth = Math.atan2(Math.tan(yRad), Math.tan(xRad));
  return azimuth < 0 ? azimuth + TWO_PI : azimuth;
}

export function sphericalToTilt(
  altitudeAngle: number,
  azimuthAngle: number,
): { tiltX: number; tiltY: number } {
  const altitude = normalizeZero(altitudeAngle);
  const azimuth = normalizeZero(azimuthAngle);
  if (altitude === 0) return tiltAtHorizon(azimuth);
  if (altitude === HALF_PI) return { tiltX: 0, tiltY: 0 };
  const tanAltitude = Math.tan(altitude);
  const tiltX = Math.round(Math.atan(Math.cos(azimuth) / tanAltitude) * RAD_TO_DEG);
  const tiltY = Math.round(Math.atan(Math.sin(azimuth) / tanAltitude) * RAD_TO_DEG);
  return { tiltX: normalizeZero(tiltX), tiltY: normalizeZero(tiltY) };
}

function tiltAtHorizon(azimuthAngle: number): { tiltX: number; tiltY: number } {
  // Reduce negative and multiple-turn azimuths once so the cardinal directions match.
  const azimuth = ((azimuthAngle % TWO_PI) + TWO_PI) % TWO_PI;
  if (azimuth === 0) return { tiltX: 90, tiltY: 0 };
  if (azimuth === HALF_PI) return { tiltX: 0, tiltY: 90 };
  if (azimuth === Math.PI) return { tiltX: -90, tiltY: 0 };
  if (azimuth === THREE_HALF_PI) return { tiltX: 0, tiltY: -90 };
  return {
    tiltX: Math.cos(azimuth) >= 0 ? 90 : -90,
    tiltY: Math.sin(azimuth) >= 0 ? 90 : -90,
  };
}
