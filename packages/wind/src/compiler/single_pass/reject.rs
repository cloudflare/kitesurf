// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fast pre-scan rejecting constructs outside the single-pass subset.

/// Returns true when the source contains a construct the fast path cannot handle.
pub(super) fn fast_reject(source: &str) -> bool {
    let b = source.as_bytes();
    let n = b.len();
    let mut i = 0usize;
    while i < n {
        let hit = match b[i] {
            b'`' => true,
            b't' => b.get(i + 1) == Some(&b'r') && b.get(i + 2) == Some(&b'y'),
            b'c' => {
                b.get(i + 1) == Some(&b'a')
                    && b.get(i + 2) == Some(&b't')
                    && b.get(i + 3) == Some(&b'c')
                    && b.get(i + 4) == Some(&b'h')
            }
            b'f' => {
                b.get(i + 1) == Some(&b'i')
                    && b.get(i + 2) == Some(&b'n')
                    && b.get(i + 3) == Some(&b'a')
                    && b.get(i + 4) == Some(&b'l')
                    && b.get(i + 5) == Some(&b'l')
                    && b.get(i + 6) == Some(&b'y')
            }
            b's' => {
                b.get(i + 1) == Some(&b'w')
                    && b.get(i + 2) == Some(&b'i')
                    && b.get(i + 3) == Some(&b't')
                    && b.get(i + 4) == Some(&b'c')
                    && b.get(i + 5) == Some(&b'h')
            }
            b'w' => {
                b.get(i + 1) == Some(&b'i')
                    && b.get(i + 2) == Some(&b't')
                    && b.get(i + 3) == Some(&b'h')
            }
            b'e' => {
                b.get(i + 1) == Some(&b'x')
                    && b.get(i + 2) == Some(&b't')
                    && b.get(i + 3) == Some(&b'e')
                    && b.get(i + 4) == Some(&b'n')
                    && b.get(i + 5) == Some(&b'd')
                    && b.get(i + 6) == Some(&b's')
            }
            b'd' => {
                (b.get(i + 1) == Some(&b'e')
                    && b.get(i + 2) == Some(&b'b')
                    && b.get(i + 3) == Some(&b'u')
                    && b.get(i + 4) == Some(&b'g')
                    && b.get(i + 5) == Some(&b'g')
                    && b.get(i + 6) == Some(&b'e')
                    && b.get(i + 7) == Some(&b'r'))
                    || (b.get(i + 1) == Some(&b'e')
                        && b.get(i + 2) == Some(&b'l')
                        && b.get(i + 3) == Some(&b'e')
                        && b.get(i + 4) == Some(&b't')
                        && b.get(i + 5) == Some(&b'e'))
            }
            b'i' => {
                b.get(i + 1) == Some(&b'n')
                    && b.get(i + 2) == Some(&b's')
                    && b.get(i + 3) == Some(&b't')
                    && b.get(i + 4) == Some(&b'a')
                    && b.get(i + 5) == Some(&b'n')
                    && b.get(i + 6) == Some(&b'c')
                    && b.get(i + 7) == Some(&b'e')
                    && b.get(i + 8) == Some(&b'o')
                    && b.get(i + 9) == Some(&b'f')
            }
            b'a' => {
                (b.get(i + 1) == Some(&b's')
                    && b.get(i + 2) == Some(&b'y')
                    && b.get(i + 3) == Some(&b'n')
                    && b.get(i + 4) == Some(&b'c'))
                    || (b.get(i + 1) == Some(&b'w')
                        && b.get(i + 2) == Some(&b'a')
                        && b.get(i + 3) == Some(&b'i')
                        && b.get(i + 4) == Some(&b't'))
            }
            b'y' => {
                b.get(i + 1) == Some(&b'i')
                    && b.get(i + 2) == Some(&b'e')
                    && b.get(i + 3) == Some(&b'l')
                    && b.get(i + 4) == Some(&b'd')
            }
            b'B' => {
                b.get(i + 1) == Some(&b'i')
                    && b.get(i + 2) == Some(&b'g')
                    && b.get(i + 3) == Some(&b'I')
                    && b.get(i + 4) == Some(&b'n')
                    && b.get(i + 5) == Some(&b't')
            }
            b'?' => b.get(i + 1) == Some(&b'.'),
            _ => false,
        };
        if hit {
            return true;
        }
        i += 1;
    }
    false
}
