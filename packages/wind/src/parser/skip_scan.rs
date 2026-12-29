// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Immediate-call lookahead scanner for lazy function bodies.

pub(crate) fn is_immediately_invoked(source: &str, after_close_brace: usize) -> bool {
    let bytes = source.as_bytes();
    let mut pos = after_close_brace;
    loop {
        let Some(next) = skip_trivia_bytes(bytes, pos) else {
            return false;
        };
        pos = next;
        if bytes.get(pos).copied() != Some(b')') {
            break;
        }
        pos += 1;
    }
    bytes.get(pos).copied() == Some(b'(') || is_member_invoke(bytes, pos)
}

fn is_member_invoke(bytes: &[u8], pos: usize) -> bool {
    if bytes.get(pos).copied() != Some(b'.') {
        return false;
    }
    let rest = bytes.get(pos + 1..).unwrap_or(&[]);
    let len = if rest.starts_with(b"call") {
        4
    } else if rest.starts_with(b"apply") {
        5
    } else if rest.starts_with(b"bind") {
        4
    } else {
        return false;
    };
    bytes
        .get(pos + 1 + len)
        .copied()
        .is_some_and(|b| !is_ident_part(b))
}

fn is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}
fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}
fn is_ident_part(b: u8) -> bool {
    is_ident_continue(b) || b == b'\\' || b >= 0x80
}

fn skip_line_comment(bytes: &[u8], mut pos: usize) -> usize {
    while let Some(&b) = bytes.get(pos) {
        if b == b'\n' || b == b'\r' {
            return pos + 1;
        }
        let sep = b == 0xE2
            && bytes.get(pos + 1).copied() == Some(0x80)
            && bytes
                .get(pos + 2)
                .copied()
                .is_some_and(|b| b == 0xA8 || b == 0xA9);
        if sep {
            return pos + 3;
        }
        pos += 1;
    }
    pos
}

fn skip_block_comment(bytes: &[u8], pos: usize) -> Option<usize> {
    let mut pos = pos + 2;
    loop {
        match bytes.get(pos).copied() {
            Some(b'*') if bytes.get(pos + 1).copied() == Some(b'/') => return Some(pos + 2),
            Some(_) => pos += 1,
            None => return None,
        }
    }
}

fn skip_trivia_bytes(bytes: &[u8], mut pos: usize) -> Option<usize> {
    loop {
        while bytes.get(pos).copied().is_some_and(is_ws) {
            pos += 1;
        }
        if bytes.get(pos).copied() == Some(b'/') {
            match bytes.get(pos + 1).copied() {
                Some(b'/') => {
                    pos = skip_line_comment(bytes, pos + 2);
                    continue;
                }
                Some(b'*') => {
                    pos = skip_block_comment(bytes, pos)?;
                    continue;
                }
                _ => {}
            }
        }
        if bytes.get(pos).copied().is_some_and(|b| b >= 0x80) {
            return None;
        }
        return Some(pos);
    }
}

#[cfg(test)]
#[path = "skip_scan_tests.rs"]
mod tests;
