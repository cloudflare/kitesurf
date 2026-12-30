// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! URL parsing and normalisation helpers for anchor and area elements.

use url::Url;
use crate::state::with_state;

#[derive(Clone)]
pub(super) struct AnchorParts {
    pub(super) href: String,
    pub(super) protocol: String,
    pub(super) username: String,
    pub(super) password: String,
    pub(super) host: String,
    pub(super) hostname: String,
    pub(super) port: String,
    pub(super) pathname: String,
    pub(super) search: String,
    pub(super) hash: String,
    pub(super) origin: String,
}

pub(super) enum AnchorResolved {
    Url(Url),
    Parts(AnchorParts),
}

impl AnchorResolved {
    pub(super) fn parts(&self) -> AnchorParts {
        match self {
            AnchorResolved::Url(url) => anchor_parts_from_url(url),
            AnchorResolved::Parts(parts) => parts.clone(),
        }
    }

    pub(super) fn into_url(self) -> Option<Url> {
        match self {
            AnchorResolved::Url(url) => Some(url),
            AnchorResolved::Parts(parts) => Url::parse(&parts.href).ok(),
        }
    }
}

pub(super) fn anchor_parts_from_url(url: &Url) -> AnchorParts {
    let scheme = url.scheme();
    let origin = if scheme == "blob" {
        match Url::parse(url.path()) {
            Ok(inner) if matches!(inner.scheme(), "http" | "https" | "file") => {
                inner.origin().ascii_serialization()
            }
            _ => "null".to_owned(),
        }
    } else {
        url.origin().ascii_serialization()
    };
    let host = match url.port() {
        Some(port) => format!("{}:{}", url.host_str().unwrap_or(""), port),
        None => url.host_str().unwrap_or("").to_owned(),
    };
    AnchorParts {
        href: url.to_string(),
        protocol: format!("{scheme}:"),
        username: url.username().to_owned(),
        password: url.password().unwrap_or("").to_owned(),
        host,
        hostname: url.host_str().unwrap_or("").to_owned(),
        port: url.port().map(|p| p.to_string()).unwrap_or_default(),
        pathname: url.path().to_owned(),
        search: match url.query() {
            Some(q) if !q.is_empty() => format!("?{q}"),
            _ => String::new(),
        },
        hash: match url.fragment() {
            Some(f) if !f.is_empty() => format!("#{f}"),
            _ => String::new(),
        },
        origin,
    }
}

pub(super) fn preprocess_url_input(raw: &str) -> String {
    let mut filtered = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if matches!(ch, '\t' | '\n' | '\r') {
            continue;
        }
        filtered.push(ch);
    }
    filtered
        .trim_matches(|c: char| (c as u32) <= 0x20)
        .to_owned()
}

pub(super) fn scheme_colon_index(chars: &[char]) -> Option<usize> {
    if chars.is_empty() || !chars[0].is_ascii_alphabetic() {
        return None;
    }
    let mut i = 1;
    while i < chars.len()
        && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '+' | '-' | '.'))
    {
        i += 1;
    }
    if i < chars.len() && chars[i] == ':' {
        Some(i)
    } else {
        None
    }
}

pub(super) fn detect_scheme(input: &str) -> Option<String> {
    let chars: Vec<char> = input.chars().collect();
    let i = scheme_colon_index(&chars)?;
    Some(chars[..i].iter().collect::<String>().to_ascii_lowercase())
}

pub(super) fn normalize_special_slashes(input: &str, base: &Url) -> String {
    if matches!(base.scheme(), "http" | "https" | "ws" | "wss" | "ftp") {
        let bytes = input.as_bytes();
        let mut n = 0;
        while n < bytes.len() && (bytes[n] == b'/' || bytes[n] == b'\\') {
            n += 1;
        }
        if n >= 2 {
            let mut out = String::with_capacity(input.len() - n + 2);
            out.push_str("//");
            out.push_str(&input[n..]);
            return out;
        }
    }
    input.to_owned()
}

pub(super) fn normalize_opaque_url(mut url: Url) -> Url {
    let special = matches!(
        url.scheme(),
        "http" | "https" | "ws" | "wss" | "ftp" | "file"
    );
    if !special && url.cannot_be_a_base() {
        let text = url.as_str().to_owned();
        if let Some(colon) = text.find(':') {
            let after = colon + 1;
            let rest = &text[after..];
            let end_rel = rest.find(['?', '#']).unwrap_or(rest.len());
            if end_rel > 0 && rest.as_bytes()[end_rel - 1] == b' ' {
                let mut fixed = String::with_capacity(text.len() + 2);
                fixed.push_str(&text[..after + end_rel - 1]);
                fixed.push_str("%20");
                fixed.push_str(&text[after + end_rel..]);
                if let Ok(parsed) = Url::parse(&fixed) {
                    url = parsed;
                }
            }
        }
    } else if !url.cannot_be_a_base() {
        let text = url.as_str().to_owned();
        let mut path_end = text.len();
        if let Some(fragment) = url.fragment() {
            path_end -= fragment.len() + 1;
        }
        if let Some(query) = url.query() {
            path_end -= query.len() + 1;
        }
        let path_len = url.path().len();
        if path_end >= path_len {
            let path_start = path_end - path_len;
            if text[path_start..path_end].contains('^') {
                let mut fixed = String::with_capacity(text.len() + 2);
                fixed.push_str(&text[..path_start]);
                fixed.push_str(&text[path_start..path_end].replace('^', "%5E"));
                fixed.push_str(&text[path_end..]);
                if let Ok(parsed) = Url::parse(&fixed) {
                    url = parsed;
                }
            }
        }
    }
    url
}

pub(super) fn parse_xn_fallback(input: &str) -> Option<AnchorParts> {
    let colon = input.find(':')?;
    let scheme = input[..colon].to_ascii_lowercase();
    if scheme.is_empty()
        || !scheme
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return None;
    }
    let rest = input[colon + 1..].strip_prefix("//")?;
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    if authority.contains('@') || authority.contains(':') {
        return None;
    }
    let host = authority.to_ascii_lowercase();
    if !host.contains("xn--") {
        return None;
    }
    if !host.split('.').all(|label| {
        !label.is_empty() && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    }) {
        return None;
    }
    let tail = &rest[auth_end..];
    let (before_fragment, fragment) = match tail.find('#') {
        Some(i) => (&tail[..i], Some(&tail[i + 1..])),
        None => (tail, None),
    };
    let (path_part, query) = match before_fragment.find('?') {
        Some(i) => (&before_fragment[..i], Some(&before_fragment[i + 1..])),
        None => (before_fragment, None),
    };
    let special = matches!(
        scheme.as_str(),
        "http" | "https" | "ws" | "wss" | "ftp" | "file"
    );
    let pathname = if path_part.is_empty() && special {
        "/".to_owned()
    } else {
        path_part.to_owned()
    };
    let mut href = format!("{scheme}://{host}{pathname}");
    if let Some(q) = query {
        href.push('?');
        href.push_str(q);
    }
    if let Some(f) = fragment {
        href.push('#');
        href.push_str(f);
    }
    let origin = if matches!(scheme.as_str(), "http" | "https" | "ws" | "wss" | "ftp") {
        format!("{scheme}://{host}")
    } else {
        "null".to_owned()
    };
    Some(AnchorParts {
        href,
        protocol: format!("{scheme}:"),
        username: String::new(),
        password: String::new(),
        host: host.clone(),
        hostname: host,
        port: String::new(),
        pathname,
        search: query.map(|q| format!("?{q}")).unwrap_or_default(),
        hash: fragment.map(|f| format!("#{f}")).unwrap_or_default(),
        origin,
    })
}

pub(super) struct FileBase {
    host: String,
    path: Vec<String>,
    query: Option<String>,
}

impl FileBase {
    pub(super) fn from_url(url: &Url) -> Self {
        let host = url.host_str().unwrap_or("").to_owned();
        let path_str = url.path();
        let path = match path_str.strip_prefix('/') {
            Some(stripped) => stripped.split('/').map(|s| s.to_owned()).collect(),
            None => path_str.split('/').map(|s| s.to_owned()).collect(),
        };
        FileBase {
            host,
            path,
            query: url.query().map(|q| q.to_owned()),
        }
    }
}

pub(super) struct FileUrlState {
    host: String,
    path: Vec<String>,
    query: Option<String>,
    fragment: Option<String>,
}

#[derive(Clone, Copy)]
pub(super) enum FileState {
    File,
    FileSlash,
    FileHost,
    PathStart,
    Path,
    Query,
    Fragment,
}

pub(super) enum UrlEncodeSet {
    Path,
    SpecialQuery,
    Fragment,
}

pub(super) fn percent_encode_url(text: &str, set: UrlEncodeSet) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        let cp = ch as u32;
        let encode = cp <= 0x20
            || cp > 0x7e
            || match set {
                UrlEncodeSet::Path => {
                    matches!(ch, '"' | '#' | '<' | '>' | '?' | '^' | '`' | '{' | '}')
                }
                UrlEncodeSet::SpecialQuery => matches!(ch, '"' | '#' | '<' | '>' | '\''),
                UrlEncodeSet::Fragment => matches!(ch, '"' | '<' | '>' | '`'),
            };
        if encode {
            let mut buf = [0u8; 4];
            for &byte in ch.encode_utf8(&mut buf).as_bytes() {
                out.push('%');
                out.push_str(&format!("{byte:02X}"));
            }
        } else {
            out.push(ch);
        }
    }
    out
}

pub(super) fn starts_with_windows_drive_letter(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() < 2 || !bytes[0].is_ascii_alphabetic() || !matches!(bytes[1], b':' | b'|') {
        return false;
    }
    bytes.len() == 2 || matches!(bytes[2], b'/' | b'\\' | b'?' | b'#')
}

pub(super) fn is_windows_drive_letter(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && matches!(bytes[1], b':' | b'|')
}

pub(super) fn is_normalized_windows_drive_letter(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

pub(super) fn is_double_dot_segment(seg: &str) -> bool {
    matches!(
        seg,
        ".." | "%2e%2e" | "%2e%2E" | "%2E%2e" | "%2E%2E" | "%2e." | "%2E." | ".%2e" | ".%2E"
    )
}

pub(super) fn is_single_dot_segment(seg: &str) -> bool {
    matches!(seg, "." | "%2e" | "%2E")
}

pub(super) fn shorten_file_path(url: &mut FileUrlState) {
    if url.path.len() == 1 && is_normalized_windows_drive_letter(&url.path[0]) {
        return;
    }
    url.path.pop();
}

pub(super) fn percent_decode_host(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

pub(super) fn parse_file_host_buffer(buffer: &str) -> Option<String> {
    if buffer.is_empty() {
        return Some(String::new());
    }
    if buffer.starts_with('[') {
        if !buffer.ends_with(']') {
            return None;
        }
        let parsed = Url::parse(&format!("http://{buffer}/")).ok()?;
        return Some(parsed.host_str()?.to_owned());
    }
    let decoded = percent_decode_host(buffer)?;
    let lower = decoded.to_ascii_lowercase();
    for ch in lower.chars() {
        if (ch as u32) <= 0x20 || (ch as u32) > 0x7e {
            return None;
        }
        if matches!(
            ch,
            ':' | '/' | '?' | '#' | '@' | '[' | '\\' | ']' | '^' | '|' | '<' | '>' | '%'
        ) {
            return None;
        }
    }
    if lower == "localhost" {
        return Some(String::new());
    }
    if let Ok(parsed) = Url::parse(&format!("http://{lower}/"))
        && let Some(host) = parsed.host_str()
    {
        return Some(host.to_owned());
    }
    if lower.contains("xn--") {
        let labels_ok = lower.split('.').all(|label| {
            !label.is_empty() && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        });
        if labels_ok {
            return Some(lower);
        }
    }
    None
}

pub(super) fn finish_file_url(url: &FileUrlState) -> AnchorParts {
    let mut pathname = String::new();
    for segment in &url.path {
        pathname.push('/');
        pathname.push_str(segment);
    }
    let mut href = format!("file://{}{}", url.host, pathname);
    let search = match &url.query {
        Some(q) if !q.is_empty() => format!("?{q}"),
        _ => String::new(),
    };
    let hash = match &url.fragment {
        Some(f) if !f.is_empty() => format!("#{f}"),
        _ => String::new(),
    };
    if let Some(q) = &url.query {
        href.push('?');
        href.push_str(q);
    }
    if let Some(f) = &url.fragment {
        href.push('#');
        href.push_str(f);
    }
    AnchorParts {
        href,
        protocol: "file:".to_owned(),
        username: String::new(),
        password: String::new(),
        host: url.host.clone(),
        hostname: url.host.clone(),
        port: String::new(),
        pathname,
        search,
        hash,
        origin: "null".to_owned(),
    }
}

fn file_path_slice(chars: &[char], pointer: isize) -> String {
    if pointer >= 0 {
        chars[pointer as usize..].iter().collect()
    } else {
        String::new()
    }
}

fn apply_file_base(
    url: &mut FileUrlState,
    base_file: &FileBase,
    ch: Option<char>,
    chars: &[char],
    pointer: &mut isize,
    state: &mut FileState,
) {
    url.host = base_file.host.clone();
    url.path = base_file.path.clone();
    url.query = base_file.query.clone();
    match ch {
        Some('?') => {
            url.query = Some(String::new());
            *state = FileState::Query;
        }
        Some('#') => {
            url.fragment = Some(String::new());
            *state = FileState::Fragment;
        }
        Some(_) => {
            url.query = None;
            let slice = file_path_slice(chars, *pointer);
            if !starts_with_windows_drive_letter(&slice) {
                shorten_file_path(url);
            } else {
                url.path.clear();
            }
            *state = FileState::Path;
            *pointer -= 1;
        }
        None => {}
    }
}

fn apply_file_slash_base(
    url: &mut FileUrlState,
    base_file: &FileBase,
    chars: &[char],
    pointer: isize,
) {
    url.host = base_file.host.clone();
    let slice = file_path_slice(chars, pointer);
    if !starts_with_windows_drive_letter(&slice)
        && !base_file.path.is_empty()
        && is_normalized_windows_drive_letter(&base_file.path[0])
    {
        url.path.push(base_file.path[0].clone());
    }
}

fn consume_file_path_segment(url: &mut FileUrlState, seg: &str, is_sep: bool) {
    if is_double_dot_segment(seg) {
        shorten_file_path(url);
        if !is_sep {
            url.path.push(String::new());
        }
    } else if is_single_dot_segment(seg) {
        if !is_sep {
            url.path.push(String::new());
        }
    } else {
        let out = if url.path.is_empty() && is_windows_drive_letter(seg) {
            let mut fixed = String::new();
            fixed.push(seg.chars().next().unwrap_or('a'));
            fixed.push(':');
            fixed
        } else {
            seg.to_owned()
        };
        url.path.push(percent_encode_url(&out, UrlEncodeSet::Path));
    }
}

pub(super) fn parse_file_url_parts(pre: &str, base: &Url) -> Option<AnchorParts> {
    let chars: Vec<char> = pre.chars().collect();
    let doc_enc = crate::web_apis::encoding::current_document_encoding().output_encoding();
    let base_file = if base.scheme() == "file" {
        Some(FileBase::from_url(base))
    } else {
        None
    };
    let ptr = if let Some(colon) = scheme_colon_index(&chars) {
        let scheme: String = chars[..colon]
            .iter()
            .collect::<String>()
            .to_ascii_lowercase();
        if scheme != "file" {
            return None;
        }
        colon as isize + 1
    } else {
        base_file.as_ref()?;
        0
    };
    let mut state = FileState::File;
    let mut pointer = ptr;
    let mut buffer = String::new();
    let n = chars.len() as isize;
    let mut url = FileUrlState {
        host: String::new(),
        path: Vec::new(),
        query: None,
        fragment: None,
    };
    loop {
        let ch: Option<char> = if pointer >= 0 && pointer < n {
            Some(chars[pointer as usize])
        } else {
            None
        };
        match state {
            FileState::File => {
                url.host.clear();
                if matches!(ch, Some('/') | Some('\\')) {
                    state = FileState::FileSlash;
                } else if let Some(base_file) = base_file.as_ref() {
                    apply_file_base(&mut url, base_file, ch, &chars, &mut pointer, &mut state);
                } else {
                    state = FileState::Path;
                    pointer -= 1;
                }
            }
            FileState::FileSlash => {
                if matches!(ch, Some('/') | Some('\\')) {
                    state = FileState::FileHost;
                } else {
                    if let Some(base_file) = base_file.as_ref() {
                        apply_file_slash_base(&mut url, base_file, &chars, pointer);
                    }
                    state = FileState::Path;
                    pointer -= 1;
                }
            }
            FileState::FileHost => {
                if ch.is_none() || matches!(ch, Some('/') | Some('\\') | Some('?') | Some('#')) {
                    pointer -= 1;
                    if is_windows_drive_letter(&buffer) {
                        state = FileState::Path;
                    } else if buffer.is_empty() {
                        url.host.clear();
                        state = FileState::PathStart;
                    } else {
                        let host = parse_file_host_buffer(&buffer)?;
                        url.host = host;
                        buffer.clear();
                        state = FileState::PathStart;
                    }
                } else if let Some(c) = ch {
                    buffer.push(c);
                }
            }
            FileState::PathStart => {
                state = FileState::Path;
                if !matches!(ch, Some('/') | Some('\\')) {
                    pointer -= 1;
                }
            }
            FileState::Path => {
                if ch.is_none() || matches!(ch, Some('/') | Some('\\') | Some('?') | Some('#')) {
                    let is_sep = matches!(ch, Some('/') | Some('\\'));
                    let seg = buffer.clone();
                    consume_file_path_segment(&mut url, &seg, is_sep);
                    buffer.clear();
                    match ch {
                        Some('?') => {
                            url.query = Some(String::new());
                            state = FileState::Query;
                        }
                        Some('#') => {
                            url.fragment = Some(String::new());
                            state = FileState::Fragment;
                        }
                        _ => {}
                    }
                } else if let Some(c) = ch {
                    buffer.push(c);
                }
            }
            FileState::Query => {
                if ch.is_none() || ch == Some('#') {
                    url.query = Some(encode_query_text(&buffer, doc_enc));
                    buffer.clear();
                    if ch == Some('#') {
                        url.fragment = Some(String::new());
                        state = FileState::Fragment;
                    }
                } else if let Some(c) = ch {
                    buffer.push(c);
                }
            }
            FileState::Fragment => {
                if ch.is_none() {
                    url.fragment = Some(percent_encode_url(&buffer, UrlEncodeSet::Fragment));
                    buffer.clear();
                } else if let Some(c) = ch {
                    buffer.push(c);
                }
            }
        }
        if pointer >= n {
            return Some(finish_file_url(&url));
        }
        pointer += 1;
    }
}

fn encode_query_text(text: &str, doc_enc: &'static encoding_rs::Encoding) -> String {
    if doc_enc == encoding_rs::UTF_8 {
        percent_encode_url(text, UrlEncodeSet::SpecialQuery)
    } else {
        crate::web_apis::encoding::encode_with_encoding_and_percent(text, doc_enc, false)
    }
}

/// Re-encodes a raw URL query with the document encoding when it is not UTF-8.
fn apply_document_query_encoding(url: &mut Url, pre: &str) {
    if !matches!(url.scheme(), "http" | "https" | "ftp" | "file") {
        return;
    }
    let before_fragment = pre.split('#').next().unwrap_or(pre);
    let Some(qpos) = before_fragment.find('?') else {
        return;
    };
    let doc_enc = crate::web_apis::encoding::current_document_encoding().output_encoding();
    if doc_enc == encoding_rs::UTF_8 {
        return;
    }
    let raw_query = &before_fragment[qpos + 1..];
    let encoded = encode_query_text(raw_query, doc_enc);
    url.set_query(Some(&encoded));
}

pub(super) fn parse_anchor_href(raw: &str) -> Option<AnchorResolved> {
    let pre = preprocess_url_input(raw);
    let base = with_state(|s| s.page.doc.base_url().clone());
    let scheme = detect_scheme(&pre);
    if scheme.as_deref() == Some("file") || (scheme.is_none() && base.scheme() == "file") {
        return parse_file_url_parts(&pre, &base).map(AnchorResolved::Parts);
    }
    let input = normalize_special_slashes(&pre, &base);
    if let Ok(url) = base.join(&input) {
        let mut url = normalize_opaque_url(url);
        apply_document_query_encoding(&mut url, &pre);
        return Some(AnchorResolved::Url(url));
    }
    parse_xn_fallback(&input).map(AnchorResolved::Parts)
}
