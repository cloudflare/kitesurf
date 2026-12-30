// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `URL` constructor, static helpers, accessors and prototype installer.

use url::Url;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use crate::binding_macros::IntoJs;
use crate::idl::BindingContext;
use crate::idl::types::UrlIdl;
use crate::state::{install_ctor, make_proto, type_error, with_state, with_state_mut};
use crate::wind_interface;

use super::helpers::{
    arg, arg_string, bool_val, define_hidden, get_hidden, get_hidden_string, install_symbol_data,
    new_object_with_proto, proto_of_global, set_hidden, str_value, this_obj, value_to_string,
};

// ---------------------------------------------------------------------------
// URL and URLSearchParams
// ---------------------------------------------------------------------------

fn strip_tabs_newlines(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect()
}

fn normalize_file_drive_letter(text: &str) -> String {
    let lower = text.get(..5).unwrap_or("").to_ascii_lowercase();
    if lower != "file:" {
        return text.to_owned();
    }
    let bytes = text.as_bytes();
    let mut path_start = 5usize;
    if text[5..].starts_with("//") {
        path_start = 7;
        while path_start < bytes.len() && !matches!(bytes[path_start], b'/' | b'?' | b'#') {
            path_start += 1;
        }
    }
    if path_start + 3 <= bytes.len()
        && bytes[path_start] == b'/'
        && bytes[path_start + 1].is_ascii_alphabetic()
        && bytes[path_start + 2] == b'|'
    {
        let after = path_start + 3;
        if after == bytes.len() || matches!(bytes[after], b'/' | b'?' | b'#') {
            let mut fixed = String::with_capacity(text.len());
            fixed.push_str(&text[..path_start + 2]);
            fixed.push(':');
            fixed.push_str(&text[after..]);
            return fixed;
        }
    }
    text.to_owned()
}

fn normalize_url_input(text: &str) -> String {
    let trimmed = text.trim_matches(|c: char| c <= ' ');
    normalize_file_drive_letter(&strip_tabs_newlines(trimmed))
}

fn scheme_is_special(scheme: &str) -> bool {
    matches!(scheme, "http" | "https" | "ws" | "wss" | "ftp" | "file")
}

fn host_value_prefix(text: &str, special: bool) -> &str {
    match text.find(|c| c == '/' || c == '?' || c == '#' || (special && c == '\\')) {
        Some(index) => &text[..index],
        None => text,
    }
}

fn split_host_port(text: &str) -> (&str, Option<&str>) {
    let mut in_brackets = false;
    for (index, c) in text.char_indices() {
        match c {
            '[' => in_brackets = true,
            ']' => in_brackets = false,
            ':' if !in_brackets => return (&text[..index], Some(&text[index + 1..])),
            _ => {}
        }
    }
    (text, None)
}

#[derive(Clone)]
struct FileParts {
    host: String,
    path: Vec<String>,
    query: Option<String>,
    fragment: Option<String>,
}

impl FileParts {
    fn href(&self) -> String {
        let mut out = format!("file://{}", self.host);
        for segment in &self.path {
            out.push('/');
            out.push_str(segment);
        }
        if let Some(query) = &self.query {
            out.push('?');
            out.push_str(query);
        }
        if let Some(fragment) = &self.fragment {
            out.push('#');
            out.push_str(fragment);
        }
        out
    }

    fn pathname(&self) -> String {
        let mut out = String::new();
        for segment in &self.path {
            out.push('/');
            out.push_str(segment);
        }
        out
    }
}

enum ParsedUrl {
    Standard {
        url: Url,
        raw_host: Option<String>,
        href: String,
    },
    File(FileParts),
}

impl ParsedUrl {
    fn href(&self) -> String {
        match self {
            ParsedUrl::Standard { href, .. } => href.clone(),
            ParsedUrl::File(file) => file.href(),
        }
    }

    fn scheme(&self) -> String {
        match self {
            ParsedUrl::Standard { url, .. } => url.scheme().to_owned(),
            ParsedUrl::File(_) => "file".to_owned(),
        }
    }

    fn origin(&self) -> String {
        match self {
            ParsedUrl::File(_) => "null".to_owned(),
            ParsedUrl::Standard { url, raw_host, .. } => {
                let scheme = url.scheme();
                if scheme == "blob" {
                    return match parse_absolute(url.path()) {
                        Some(inner)
                            if matches!(inner.scheme().as_str(), "http" | "https" | "file") =>
                        {
                            inner.origin()
                        }
                        _ => "null".to_owned(),
                    };
                }
                if let Some(raw) = raw_host
                    && matches!(scheme, "http" | "https" | "ws" | "wss" | "ftp")
                {
                    let mut out = format!("{scheme}://{raw}");
                    if let Some(port) = url.port() {
                        out.push(':');
                        out.push_str(&port.to_string());
                    }
                    return out;
                }
                url.origin().ascii_serialization()
            }
        }
    }
}

fn scheme_colon_index(chars: &[char]) -> Option<usize> {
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

fn detect_scheme(input: &str) -> Option<String> {
    let chars: Vec<char> = input.chars().collect();
    let i = scheme_colon_index(&chars)?;
    Some(chars[..i].iter().collect::<String>().to_ascii_lowercase())
}

fn needs_path_encoding(ch: char) -> bool {
    (ch as u32) <= 0x20
        || (ch as u32) > 0x7e
        || matches!(ch, '"' | '#' | '<' | '>' | '?' | '^' | '`' | '{' | '}')
}

fn percent_encode_with(text: &str, predicate: impl Fn(char) -> bool) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if predicate(ch) {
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

fn encode_path(text: &str) -> String {
    percent_encode_with(text, needs_path_encoding)
}

fn encode_special_query(text: &str) -> String {
    percent_encode_with(text, |ch| {
        (ch as u32) <= 0x20 || (ch as u32) > 0x7e || matches!(ch, '"' | '#' | '<' | '>' | '\'')
    })
}

fn encode_fragment(text: &str) -> String {
    percent_encode_with(text, |ch| {
        (ch as u32) <= 0x20 || (ch as u32) > 0x7e || matches!(ch, '"' | '<' | '>' | '`')
    })
}

fn percent_decode_host(input: &str) -> Option<String> {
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

fn parse_file_host_buffer(buffer: &str) -> Option<String> {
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

fn starts_with_windows_drive_letter(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() < 2 || !bytes[0].is_ascii_alphabetic() || !matches!(bytes[1], b':' | b'|') {
        return false;
    }
    bytes.len() == 2 || matches!(bytes[2], b'/' | b'\\' | b'?' | b'#')
}

fn is_windows_drive_letter(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && matches!(bytes[1], b':' | b'|')
}

fn is_normalized_windows_drive_letter(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn is_double_dot_segment(seg: &str) -> bool {
    matches!(
        seg,
        ".." | "%2e%2e" | "%2e%2E" | "%2E%2e" | "%2E%2E" | "%2e." | "%2E." | ".%2e" | ".%2E"
    )
}

fn is_single_dot_segment(seg: &str) -> bool {
    matches!(seg, "." | "%2e" | "%2E")
}

fn shorten_file_path(path: &mut Vec<String>) {
    if path.len() == 1 && is_normalized_windows_drive_letter(&path[0]) {
        return;
    }
    path.pop();
}

fn push_file_path_segment(path: &mut Vec<String>, seg: &str, is_sep: bool) {
    if is_double_dot_segment(seg) {
        shorten_file_path(path);
        if !is_sep {
            path.push(String::new());
        }
    } else if is_single_dot_segment(seg) {
        if !is_sep {
            path.push(String::new());
        }
    } else {
        let out = if path.is_empty() && is_windows_drive_letter(seg) {
            let mut fixed = String::new();
            fixed.push(seg.chars().next().unwrap_or('a'));
            fixed.push(':');
            fixed
        } else {
            seg.to_owned()
        };
        path.push(encode_path(&out));
    }
}

struct FileBase {
    host: String,
    path: Vec<String>,
    query: Option<String>,
}

struct FileUrlState {
    host: String,
    path: Vec<String>,
    query: Option<String>,
    fragment: Option<String>,
}

#[derive(Clone, Copy)]
enum FileState {
    File,
    FileSlash,
    FileHost,
    PathStart,
    Path,
    Query,
    Fragment,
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
            let slice: String = if *pointer >= 0 {
                chars[*pointer as usize..].iter().collect()
            } else {
                String::new()
            };
            if !starts_with_windows_drive_letter(&slice) {
                shorten_file_path(&mut url.path);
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
    let slice: String = if pointer >= 0 {
        chars[pointer as usize..].iter().collect()
    } else {
        String::new()
    };
    if !starts_with_windows_drive_letter(&slice)
        && !base_file.path.is_empty()
        && is_normalized_windows_drive_letter(&base_file.path[0])
    {
        url.path.push(base_file.path[0].clone());
    }
}

fn consume_file_url_segment(url: &mut FileUrlState, seg: &str, is_sep: bool) {
    if is_double_dot_segment(seg) {
        shorten_file_path(&mut url.path);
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
        url.path.push(encode_path(&out));
    }
}

fn finish_file_url(url: FileUrlState) -> FileParts {
    FileParts {
        host: url.host,
        path: url.path,
        query: url.query,
        fragment: url.fragment,
    }
}

fn parse_file_url(pre: &str, base: Option<&FileParts>) -> Option<FileParts> {
    let chars: Vec<char> = pre.chars().collect();
    let base_file = base.map(|parts| FileBase {
        host: parts.host.clone(),
        path: parts.path.clone(),
        query: parts.query.clone(),
    });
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
                    consume_file_url_segment(&mut url, &seg, is_sep);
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
                    url.query = Some(encode_special_query(&buffer));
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
                    url.fragment = Some(encode_fragment(&buffer));
                    buffer.clear();
                } else if let Some(c) = ch {
                    buffer.push(c);
                }
            }
        }
        if pointer >= n {
            return Some(finish_file_url(url));
        }
        pointer += 1;
    }
}

fn set_file_pathname(parts: &mut FileParts, raw: &str) {
    let input = strip_tabs_newlines(raw);
    if input.is_empty() {
        parts.path = vec![String::new()];
        return;
    }
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    if matches!(chars.first(), Some('/') | Some('\\')) {
        i = 1;
    }
    let mut path: Vec<String> = Vec::new();
    let mut buffer = String::new();
    let mut terminated = false;
    while i < chars.len() {
        let c = chars[i];
        if matches!(c, '/' | '\\' | '?' | '#') {
            push_file_path_segment(&mut path, &buffer, matches!(c, '/' | '\\'));
            buffer.clear();
            if c == '?' {
                let mut query = String::new();
                i += 1;
                while i < chars.len() && chars[i] != '#' {
                    query.push(chars[i]);
                    i += 1;
                }
                parts.query = Some(encode_special_query(&query));
                if i < chars.len() && chars[i] == '#' {
                    let fragment: String = chars[i + 1..].iter().collect();
                    parts.fragment = Some(encode_fragment(&fragment));
                }
                terminated = true;
                break;
            }
            if c == '#' {
                let fragment: String = chars[i + 1..].iter().collect();
                parts.fragment = Some(encode_fragment(&fragment));
                terminated = true;
                break;
            }
            i += 1;
            continue;
        }
        buffer.push(c);
        i += 1;
    }
    if !terminated {
        push_file_path_segment(&mut path, &buffer, false);
    }
    parts.path = path;
}

fn host_allowed_for_fallback(host: &str) -> bool {
    !host.is_empty()
        && host.chars().all(|c| {
            c.is_ascii()
                && c > ' '
                && !matches!(
                    c,
                    '#' | '/' | ':' | '<' | '>' | '?' | '@' | '[' | '\\' | ']' | '^' | '|' | '%'
                )
        })
}

fn sanitize_xn_host(host: &str) -> Option<(String, String)> {
    if !host_allowed_for_fallback(host) {
        return None;
    }
    let lower = host.to_ascii_lowercase();
    if !lower.contains("xn--") {
        return None;
    }
    let mut changed = false;
    let labels: Vec<String> = lower
        .split('.')
        .map(|label| {
            if label.starts_with("xn--") {
                changed = true;
                "a".repeat(label.len())
            } else {
                label.to_owned()
            }
        })
        .collect();
    if !changed {
        return None;
    }
    Some((labels.join("."), lower))
}

fn sanitize_absolute_xn(input: &str) -> Option<(String, String)> {
    let chars: Vec<char> = input.chars().collect();
    let colon = scheme_colon_index(&chars)?;
    let scheme: String = chars[..colon]
        .iter()
        .collect::<String>()
        .to_ascii_lowercase();
    let rest_start = colon + 1;
    if chars.get(rest_start) != Some(&'/') || chars.get(rest_start + 1) != Some(&'/') {
        return None;
    }
    let special = matches!(
        scheme.as_str(),
        "http" | "https" | "ws" | "wss" | "ftp" | "file"
    );
    let auth_start = rest_start + 2;
    let mut auth_end = auth_start;
    while auth_end < chars.len() {
        let c = chars[auth_end];
        if matches!(c, '/' | '?' | '#') || (special && c == '\\') {
            break;
        }
        auth_end += 1;
    }
    if auth_end == auth_start {
        return None;
    }
    let auth: String = chars[auth_start..auth_end].iter().collect();
    let host_offset_in_auth = auth.rfind('@').map(|i| i + 1).unwrap_or(0);
    let hostport = &auth[host_offset_in_auth..];
    let host_len = if hostport.starts_with('[') {
        let close = hostport.find(']')?;
        if hostport[close + 1..].starts_with(':') {
            hostport.len()
        } else {
            close + 1
        }
    } else {
        hostport.rfind(':').unwrap_or(hostport.len())
    };
    let host = &hostport[..host_len];
    let (placeholder, raw_host) = sanitize_xn_host(host)?;
    let auth_start_byte: usize = chars[..auth_start].iter().map(|c| c.len_utf8()).sum();
    let host_start = auth_start_byte + auth[..host_offset_in_auth].len();
    let host_end = host_start + host.len();
    let mut out = String::with_capacity(input.len() + 8);
    out.push_str(&input[..host_start]);
    out.push_str(&placeholder);
    out.push_str(&input[host_end..]);
    Some((out, raw_host))
}

fn replace_host_span(href: &str, new_host: &str) -> Option<String> {
    let scheme_end = href.find(':')?;
    if !href[scheme_end + 1..].starts_with("//") {
        return None;
    }
    let auth_start = scheme_end + 3;
    let auth_end = href[auth_start..]
        .find(['/', '?', '#'])
        .map(|i| auth_start + i)
        .unwrap_or(href.len());
    let auth = &href[auth_start..auth_end];
    let host_start = auth
        .rfind('@')
        .map(|i| auth_start + i + 1)
        .unwrap_or(auth_start);
    let host_region = &href[host_start..auth_end];
    let host_end = if host_region.starts_with('[') {
        host_start
            + host_region
                .find(']')
                .map(|i| i + 1)
                .unwrap_or(host_region.len())
    } else {
        host_start + host_region.find(':').unwrap_or(host_region.len())
    };
    let mut out = String::with_capacity(href.len() - (host_end - host_start) + new_host.len());
    out.push_str(&href[..host_start]);
    out.push_str(new_host);
    out.push_str(&href[host_end..]);
    Some(out)
}

fn with_raw_host(url: &Url, raw_host: Option<&str>) -> String {
    let serialized = url.as_str();
    match raw_host {
        Some(raw) => replace_host_span(serialized, raw).unwrap_or_else(|| serialized.to_owned()),
        None => serialized.to_owned(),
    }
}

fn normalize_standard_url(url: &mut Url) {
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
                    *url = parsed;
                }
            }
        }
    } else if !url.cannot_be_a_base() {
        let text = url.as_str().to_owned();
        let mut path_end = text.len();
        if let Some(fragment) = url.fragment() {
            path_end = path_end.saturating_sub(fragment.len() + 1);
        }
        if let Some(query) = url.query() {
            path_end = path_end.saturating_sub(query.len() + 1);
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
                    *url = parsed;
                }
            }
        }
    }
}

fn standard_result(mut url: Url, raw_host: Option<String>) -> ParsedUrl {
    normalize_standard_url(&mut url);
    let href = with_raw_host(&url, raw_host.as_deref());
    ParsedUrl::Standard {
        url,
        raw_host,
        href,
    }
}

fn parse_standard_absolute(input: &str) -> Option<ParsedUrl> {
    if let Ok(url) = Url::parse(input) {
        return Some(standard_result(url, None));
    }
    let (sanitized, raw_host) = sanitize_absolute_xn(input)?;
    let url = Url::parse(&sanitized).ok()?;
    Some(standard_result(url, Some(raw_host)))
}

fn parse_absolute(input: &str) -> Option<ParsedUrl> {
    if detect_scheme(input).as_deref() == Some("file") {
        return parse_file_url(input, None).map(ParsedUrl::File);
    }
    parse_standard_absolute(input)
}

fn normalize_special_slashes(input: &str, scheme: &str) -> String {
    if matches!(scheme, "http" | "https" | "ws" | "wss" | "ftp") {
        let bytes = input.as_bytes();
        let mut n = 0;
        while n < bytes.len() && matches!(bytes[n], b'/' | b'\\') {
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

fn push_non_special_segment(path: &mut Vec<String>, seg: &str, is_sep: bool) {
    if is_double_dot_segment(seg) {
        path.pop();
        if !is_sep {
            path.push(String::new());
        }
    } else if is_single_dot_segment(seg) {
        if !is_sep {
            path.push(String::new());
        }
    } else {
        path.push(encode_path(seg));
    }
}

fn join_non_special_path(
    base: &Url,
    base_raw_host: Option<&str>,
    input: &str,
) -> Option<ParsedUrl> {
    if base.cannot_be_a_base() {
        return None;
    }
    let text = strip_tabs_newlines(input);
    let (before_fragment, fragment) = match text.find('#') {
        Some(i) => (&text[..i], Some(&text[i + 1..])),
        None => (text.as_str(), None),
    };
    let (path_part, query) = match before_fragment.find('?') {
        Some(i) => (&before_fragment[..i], Some(&before_fragment[i + 1..])),
        None => (before_fragment, None),
    };
    let base_path = base.path();
    let mut path: Vec<String> = base_path
        .strip_prefix('/')
        .unwrap_or(base_path)
        .split('/')
        .map(|segment| segment.to_owned())
        .collect();
    let chars: Vec<char> = path_part.chars().collect();
    let mut i = 0;
    if chars.first() == Some(&'/') {
        path.clear();
        i = 1;
    } else if !path.is_empty() {
        path.pop();
    }
    let mut buffer = String::new();
    while i < chars.len() {
        let c = chars[i];
        if c == '/' {
            push_non_special_segment(&mut path, &buffer, true);
            buffer.clear();
            i += 1;
            continue;
        }
        buffer.push(c);
        i += 1;
    }
    push_non_special_segment(&mut path, &buffer, false);
    let mut out = String::new();
    let scheme = base.scheme();
    out.push_str(scheme);
    out.push(':');
    let has_authority = base
        .as_str()
        .get(scheme.len() + 1..)
        .is_some_and(|rest| rest.starts_with("//"));
    if has_authority {
        out.push_str("//");
        if !base.username().is_empty() {
            out.push_str(base.username());
            if let Some(password) = base.password() {
                out.push(':');
                out.push_str(password);
            }
            out.push('@');
        }
        out.push_str(base_raw_host.or_else(|| base.host_str()).unwrap_or(""));
        if let Some(port) = base.port() {
            out.push(':');
            out.push_str(&port.to_string());
        }
    }
    out.push('/');
    out.push_str(&path.join("/"));
    if let Some(query) = query {
        out.push('?');
        out.push_str(query);
    }
    if let Some(fragment) = fragment {
        out.push('#');
        out.push_str(fragment);
    }
    let url = Url::parse(&out).ok()?;
    Some(standard_result(url, base_raw_host.map(str::to_owned)))
}

fn parse_url_with_base_text(input: &str, base: Option<&ParsedUrl>) -> Option<ParsedUrl> {
    let scheme = detect_scheme(input);
    if scheme.as_deref() == Some("file") {
        let base_file = match base {
            Some(ParsedUrl::File(file)) => Some(file),
            _ => None,
        };
        return parse_file_url(input, base_file).map(ParsedUrl::File);
    }
    let Some(base) = base else {
        return parse_absolute(input);
    };
    match base {
        ParsedUrl::File(base_file) => {
            if scheme.is_none() {
                return parse_file_url(input, Some(base_file)).map(ParsedUrl::File);
            }
            parse_absolute(input)
        }
        ParsedUrl::Standard {
            url: base_url,
            raw_host: base_raw_host,
            ..
        } => {
            if scheme.is_none() {
                let base_scheme = base_url.scheme();
                let special_base = matches!(
                    base_scheme,
                    "http" | "https" | "ws" | "wss" | "ftp" | "file"
                );
                if !special_base
                    && !input.is_empty()
                    && !input.starts_with("//")
                    && !input.starts_with('?')
                    && !input.starts_with('#')
                    && let Some(joined) =
                        join_non_special_path(base_url, base_raw_host.as_deref(), input)
                {
                    return Some(joined);
                }
                let normalized = normalize_special_slashes(input, base_scheme);
                if let Ok(url) = base_url.join(&normalized) {
                    let raw_host = if url.host_str() == base_url.host_str() {
                        base_raw_host.clone()
                    } else {
                        None
                    };
                    return Some(standard_result(url, raw_host));
                }
                return None;
            }
            if let Ok(url) = base_url.join(input) {
                let raw_host = if url.host_str() == base_url.host_str() {
                    base_raw_host.clone()
                } else {
                    None
                };
                return Some(standard_result(url, raw_host));
            }
            parse_standard_absolute(input)
        }
    }
}

fn refresh_parsed(parsed: &mut ParsedUrl) {
    if let ParsedUrl::Standard {
        url,
        raw_host,
        href,
    } = parsed
    {
        normalize_standard_url(url);
        *href = with_raw_host(url, raw_host.as_deref());
    }
}

fn set_port_text(url: &mut Url, port_text: &str) {
    let digits: String = port_text
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if let Ok(port) = digits.parse::<u16>() {
        let _ = url.set_port(Some(port));
    }
}

fn apply_protocol(parsed: &mut ParsedUrl, raw: &str) {
    let mut file_input = None;
    {
        let ParsedUrl::Standard { url, raw_host, .. } = parsed else {
            return;
        };
        let stripped = strip_tabs_newlines(raw);
        let scheme = stripped.split(':').next().unwrap_or("");
        let _ = url.set_scheme(scheme);
        if url.scheme() == "file" {
            file_input = Some(with_raw_host(url, raw_host.as_deref()));
        }
    }
    if let Some(serialized) = file_input
        && let Some(file) = parse_file_url(&serialized, None)
    {
        *parsed = ParsedUrl::File(file);
    }
}

fn apply_host(parsed: &mut ParsedUrl, raw: &str, with_port: bool) {
    let input = strip_tabs_newlines(raw);
    if let ParsedUrl::File(file) = parsed {
        let value = host_value_prefix(&input, true);
        let (host_part, port_part) = split_host_port(value);
        if port_part.is_some() {
            return;
        }
        if let Some(host) = parse_file_host_buffer(host_part) {
            file.host = host;
        }
        return;
    }
    let ParsedUrl::Standard { url, raw_host, .. } = parsed else {
        return;
    };
    let scheme = url.scheme().to_owned();
    let special = scheme_is_special(&scheme);
    let value = host_value_prefix(&input, special);
    let (host_part, port_part) = split_host_port(value);
    if host_part.is_empty() && port_part.is_some() {
        return;
    }
    if !with_port && port_part.is_some() {
        return;
    }
    if host_part.is_empty() {
        if special {
            return;
        }
        let has_credentials =
            !url.username().is_empty() || !url.password().unwrap_or("").is_empty();
        if has_credentials || url.port().is_some() {
            return;
        }
        if url.has_host() {
            let _ = url.set_host(Some(""));
            *raw_host = None;
        } else {
            let scheme = url.scheme().to_owned();
            let path = url.path().to_owned();
            let query = url.query().map(|q| format!("?{q}")).unwrap_or_default();
            let fragment = url.fragment().map(|f| format!("#{f}")).unwrap_or_default();
            if let Ok(parsed_url) = Url::parse(&format!("{scheme}://{path}{query}{fragment}")) {
                *url = parsed_url;
                *raw_host = None;
            }
        }
        return;
    }
    let mut candidate = url.clone();
    if candidate.set_host(Some(host_part)).is_ok() {
        if with_port && let Some(port_text) = port_part {
            set_port_text(&mut candidate, port_text);
        }
        *url = candidate;
        *raw_host = None;
        return;
    }
    if let Some((placeholder, raw_lower)) = sanitize_xn_host(host_part) {
        let mut candidate = url.clone();
        if candidate.set_host(Some(&placeholder)).is_ok() {
            if with_port && let Some(port_text) = port_part {
                set_port_text(&mut candidate, port_text);
            }
            *url = candidate;
            *raw_host = Some(raw_lower);
        }
    }
}

fn apply_port(parsed: &mut ParsedUrl, raw: &str) {
    let ParsedUrl::Standard { url, .. } = parsed else {
        return;
    };
    if raw.is_empty() {
        let _ = url.set_port(None);
        return;
    }
    let stripped = strip_tabs_newlines(raw);
    if stripped.is_empty() {
        return;
    }
    set_port_text(url, &stripped);
}

fn apply_pathname(parsed: &mut ParsedUrl, raw: &str) {
    if let ParsedUrl::File(file) = parsed {
        set_file_pathname(file, raw);
        return;
    }
    let ParsedUrl::Standard { url, .. } = parsed else {
        return;
    };
    if url.cannot_be_a_base() {
        return;
    }
    let stripped = strip_tabs_newlines(raw);
    let special = scheme_is_special(url.scheme());
    if stripped.is_empty() {
        if !special && !url.has_host() {
            let scheme_len = url.scheme().len() + 1;
            let has_authority = url
                .as_str()
                .get(scheme_len..)
                .is_some_and(|r| r.starts_with("//"));
            if has_authority {
                url.set_path("");
            } else {
                url.set_path("/");
            }
        } else {
            url.set_path("");
        }
        return;
    }
    let mut input = stripped.replace('^', "%5E");
    if !special {
        input = input.replace('?', "%3F").replace('#', "%23");
    }
    url.set_path(&input);
    if !special && !url.has_host() && url.path().starts_with("//") {
        let scheme = url.scheme().to_owned();
        let rest = url.as_str()[scheme.len() + 1..].to_owned();
        if let Ok(fixed) = Url::parse(&format!("{scheme}:/.{rest}")) {
            *url = fixed;
        }
    }
}

fn apply_search(parsed: &mut ParsedUrl, raw: &str) {
    if raw.is_empty() {
        match parsed {
            ParsedUrl::Standard { url, .. } => {
                url.set_query(None);
            }
            ParsedUrl::File(file) => file.query = None,
        }
        return;
    }
    let query = raw.strip_prefix('?').unwrap_or(raw);
    match parsed {
        ParsedUrl::Standard { url, .. } => {
            url.set_query(Some(query));
        }
        ParsedUrl::File(file) => file.query = Some(encode_special_query(query)),
    }
}

fn apply_hash(parsed: &mut ParsedUrl, raw: &str) {
    if raw.is_empty() {
        match parsed {
            ParsedUrl::Standard { url, .. } => {
                url.set_fragment(None);
            }
            ParsedUrl::File(file) => file.fragment = None,
        }
        return;
    }
    let fragment = raw.strip_prefix('#').unwrap_or(raw);
    match parsed {
        ParsedUrl::Standard { url, .. } => {
            url.set_fragment(Some(fragment));
        }
        ParsedUrl::File(file) => file.fragment = Some(encode_fragment(fragment)),
    }
}

fn parse_parsed_url(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<ParsedUrl, JsError> {
    let text = get_hidden_string(vm, host, obj, "__ks_url")?
        .ok_or_else(|| type_error("Illegal invocation"))?;
    parse_absolute(&text).ok_or_else(|| type_error("Invalid URL"))
}

fn query_of(parsed: &ParsedUrl) -> String {
    match parsed {
        ParsedUrl::Standard { url, .. } => url.query().unwrap_or("").to_owned(),
        ParsedUrl::File(file) => file.query.clone().unwrap_or_default(),
    }
}

fn store_parsed_url(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    parsed: &ParsedUrl,
) -> Result<(), JsError> {
    let href = parsed.href();
    let text = str_value(vm, &href);
    set_hidden(vm, host, obj, "__ks_url", text)?;
    let params_obj = get_hidden(vm, host, obj, "__ks_params_obj")?;
    if let Some(pid) = params_obj.as_object() {
        let query = query_of(parsed);
        let query_val = str_value(vm, &query);
        set_hidden(vm, host, pid, "__ks_params", query_val)?;
    }
    Ok(())
}

struct UrlBinding<'a> {
    ctx: BindingContext<'a>,
    this: Value,
}

impl<'a> UrlBinding<'a> {
    fn new(vm: &'a mut Vm, host: &'a mut dyn HostHooks<Vm>, this: Value) -> Self {
        Self {
            ctx: BindingContext::new(vm, host),
            this,
        }
    }
}

fn url_set_with(
    binding: &UrlBinding<'_>,
    value: &str,
    f: impl FnOnce(&mut ParsedUrl, &str),
) -> Result<(), JsError> {
    binding.ctx.with(|vm, host| {
        let obj = this_obj(binding.this)?;
        let mut parsed = parse_parsed_url(vm, host, obj)?;
        f(&mut parsed, value);
        refresh_parsed(&mut parsed);
        store_parsed_url(vm, host, obj, &parsed)
    })
}

#[allow(non_snake_case)]
impl UrlIdl for UrlBinding<'_> {
    fn static_parse(_url: String, _base: Option<String>) -> Result<Option<Value>, JsError> {
        // URL.parse allocates an object, so install_url_statics keeps the VM-aware handler.
        Err(type_error("URL.parse requires the active VM binding"))
    }

    fn static_canParse(url: String, base: Option<String>) -> Result<bool, JsError> {
        let input = normalize_url_input(&url);
        let parsed = match base {
            Some(base) => match parse_absolute(&normalize_url_input(&base)) {
                Some(base) => parse_url_with_base_text(&input, Some(&base)),
                None => None,
            },
            None => parse_absolute(&input),
        };
        Ok(parsed.is_some())
    }

    fn href(&self) -> Result<String, JsError> {
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            get_hidden_string(vm, host, obj, "__ks_url")?
                .ok_or_else(|| type_error("Illegal invocation"))
        })
    }

    fn set_href(&self, value: String) -> Result<(), JsError> {
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            let input = normalize_url_input(&value);
            let parsed = parse_absolute(&input).ok_or_else(|| type_error("Invalid URL"))?;
            store_parsed_url(vm, host, obj, &parsed)
        })
    }

    fn origin(&self) -> Result<String, JsError> {
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            Ok(parse_parsed_url(vm, host, obj)?.origin())
        })
    }

    fn protocol(&self) -> Result<String, JsError> {
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            let parsed = parse_parsed_url(vm, host, obj)?;
            Ok(format!("{}:", parsed.scheme()))
        })
    }

    fn set_protocol(&self, value: String) -> Result<(), JsError> {
        url_set_with(self, &value, apply_protocol)
    }

    fn username(&self) -> Result<String, JsError> {
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            let text = match parse_parsed_url(vm, host, obj)? {
                ParsedUrl::Standard { url, .. } => url.username().to_owned(),
                ParsedUrl::File(_) => String::new(),
            };
            Ok(text)
        })
    }

    fn set_username(&self, value: String) -> Result<(), JsError> {
        url_set_with(self, &value, |parsed, value| {
            if let ParsedUrl::Standard { url, .. } = parsed {
                let _ = url.set_username(value);
            }
        })
    }

    fn password(&self) -> Result<String, JsError> {
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            let text = match parse_parsed_url(vm, host, obj)? {
                ParsedUrl::Standard { url, .. } => url.password().unwrap_or("").to_owned(),
                ParsedUrl::File(_) => String::new(),
            };
            Ok(text)
        })
    }

    fn set_password(&self, value: String) -> Result<(), JsError> {
        url_set_with(self, &value, |parsed, value| {
            if let ParsedUrl::Standard { url, .. } = parsed {
                let _ = url.set_password(if value.is_empty() { None } else { Some(value) });
            }
        })
    }

    fn host(&self) -> Result<String, JsError> {
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            let text = match parse_parsed_url(vm, host, obj)? {
                ParsedUrl::File(file) => file.host,
                ParsedUrl::Standard { url, raw_host, .. } => {
                    let hostname = raw_host.as_deref().or(url.host_str()).unwrap_or("");
                    match url.port() {
                        Some(port) => format!("{hostname}:{port}"),
                        None => hostname.to_owned(),
                    }
                }
            };
            Ok(text)
        })
    }

    fn set_host(&self, value: String) -> Result<(), JsError> {
        url_set_with(self, &value, |parsed, value| {
            apply_host(parsed, value, true)
        })
    }

    fn hostname(&self) -> Result<String, JsError> {
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            let text = match parse_parsed_url(vm, host, obj)? {
                ParsedUrl::File(file) => file.host,
                ParsedUrl::Standard { url, raw_host, .. } => {
                    raw_host.unwrap_or_else(|| url.host_str().unwrap_or("").to_owned())
                }
            };
            Ok(text)
        })
    }

    fn set_hostname(&self, value: String) -> Result<(), JsError> {
        url_set_with(self, &value, |parsed, value| {
            apply_host(parsed, value, false)
        })
    }

    fn port(&self) -> Result<String, JsError> {
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            let text = match parse_parsed_url(vm, host, obj)? {
                ParsedUrl::Standard { url, .. } => {
                    url.port().map(|port| port.to_string()).unwrap_or_default()
                }
                ParsedUrl::File(_) => String::new(),
            };
            Ok(text)
        })
    }

    fn set_port(&self, value: String) -> Result<(), JsError> {
        url_set_with(self, &value, apply_port)
    }

    fn pathname(&self) -> Result<String, JsError> {
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            let text = match parse_parsed_url(vm, host, obj)? {
                ParsedUrl::Standard { url, .. } => url.path().to_owned(),
                ParsedUrl::File(file) => file.pathname(),
            };
            Ok(text)
        })
    }

    fn set_pathname(&self, value: String) -> Result<(), JsError> {
        url_set_with(self, &value, apply_pathname)
    }

    fn search(&self) -> Result<String, JsError> {
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            let parsed = parse_parsed_url(vm, host, obj)?;
            let query = query_of(&parsed);
            let text = if query.is_empty() {
                String::new()
            } else {
                format!("?{query}")
            };
            Ok(text)
        })
    }

    fn set_search(&self, value: String) -> Result<(), JsError> {
        url_set_with(self, &value, apply_search)
    }

    fn searchParams(&self) -> Result<Value, JsError> {
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            let existing = get_hidden(vm, host, obj, "__ks_params_obj")?;
            if let Some(id) = existing.as_object() {
                return Ok(Value::from_object(id));
            }
            let parsed = parse_parsed_url(vm, host, obj)?;
            let query = query_of(&parsed);
            let params = url_params_object(vm, host, Some(obj), &query)?;
            define_hidden(vm, host, obj, "__ks_params_obj", Value::from_object(params));
            Ok(Value::from_object(params))
        })
    }

    fn hash(&self) -> Result<String, JsError> {
        self.ctx.with(|vm, host| {
            let obj = this_obj(self.this)?;
            let fragment = match parse_parsed_url(vm, host, obj)? {
                ParsedUrl::Standard { url, .. } => url.fragment().map(str::to_owned),
                ParsedUrl::File(file) => file.fragment,
            };
            let text = match fragment {
                Some(fragment) if !fragment.is_empty() => format!("#{fragment}"),
                _ => String::new(),
            };
            Ok(text)
        })
    }

    fn set_hash(&self, value: String) -> Result<(), JsError> {
        url_set_with(self, &value, apply_hash)
    }

    fn toJSON(&self) -> Result<String, JsError> {
        self.href()
    }

    fn static_createObjectURL(_obj: Value) -> Result<String, JsError> {
        let r = with_state_mut(|s| s.next_random_u64());
        Ok(format!("blob:https://kitesurf.invalid/{r:016x}"))
    }

    fn static_revokeObjectURL(_url: String) -> Result<(), JsError> {
        Ok(())
    }

    fn toString(&self) -> Result<String, JsError> {
        self.href()
    }
}

pub(super) fn url_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
) -> Result<Option<ObjectId>, JsError> {
    if let Some(proto) = with_state(|s| s.protos.url) {
        return Ok(Some(proto));
    }
    let proto = proto_of_global(vm, host, "URL")?;
    with_state_mut(|s| s.protos.url = proto);
    Ok(proto)
}

pub(super) fn url_from_obj(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Url, JsError> {
    match parse_parsed_url(vm, host, obj)? {
        ParsedUrl::Standard { url, .. } => Ok(url),
        ParsedUrl::File(file) => Url::parse(&file.href()).map_err(|_| type_error("Invalid URL")),
    }
}

fn url_parse_with_base(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
) -> Result<Option<ParsedUrl>, JsError> {
    let input = normalize_url_input(&value_to_string(vm, host, arg(args, 0))?);
    let base_arg = arg(args, 1);
    if base_arg.is_undefined() {
        return Ok(parse_absolute(&input));
    }
    let base_text = normalize_url_input(&value_to_string(vm, host, base_arg)?);
    let Some(base) = parse_absolute(&base_text) else {
        return Ok(None);
    };
    Ok(parse_url_with_base_text(&input, Some(&base)))
}

fn url_params_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    owner: Option<ObjectId>,
    query: &str,
) -> Result<ObjectId, JsError> {
    let proto = proto_of_global(vm, host, "URLSearchParams")?;
    let obj = new_object_with_proto(vm, proto);
    let encoded = str_value(vm, query);
    define_hidden(vm, host, obj, "__ks_params", encoded);
    if let Some(owner_id) = owner {
        define_hidden(vm, host, obj, "__ks_owner", Value::from_object(owner_id));
    } else {
        define_hidden(vm, host, obj, "__ks_owner", Value::NULL);
    }
    Ok(obj)
}

fn new_url_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    parsed: &ParsedUrl,
) -> Result<ObjectId, JsError> {
    let proto = url_proto(vm, host)?;
    let obj = new_object_with_proto(vm, proto);
    let text = str_value(vm, &parsed.href());
    define_hidden(vm, host, obj, "__ks_url", text);
    let query = query_of(parsed);
    let params = url_params_object(vm, host, Some(obj), &query)?;
    define_hidden(vm, host, obj, "__ks_params_obj", Value::from_object(params));
    Ok(obj)
}

pub(super) fn url_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error("Invalid URL"));
    }
    let url = url_parse_with_base(vm, host, args)?.ok_or_else(|| type_error("Invalid URL"))?;
    Ok(Value::from_object(new_url_object(vm, host, &url)?))
}

pub(super) fn url_can_parse(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let ok = url_parse_with_base(vm, host, args)?.is_some();
    Ok(bool_val(ok))
}

pub(super) fn url_parse_static(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    match url_parse_with_base(vm, host, args)? {
        Some(url) => Ok(Value::from_object(new_url_object(vm, host, &url)?)),
        None => Ok(Value::NULL),
    }
}

pub(super) fn url_create_object_url(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let r = with_state_mut(|s| s.next_random_u64());
    Ok(str_value(
        vm,
        &format!("blob:https://kitesurf.invalid/{r:016x}"),
    ))
}

pub(super) fn url_revoke_object_url(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

pub(super) fn url_href_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = {
        let binding = UrlBinding::new(vm, host, this);
        <UrlBinding as UrlIdl>::href(&binding)?
    };
    value.into_js(vm, host)
}

pub(super) fn url_href_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let value = arg_string(vm, host, args, 0)?;
    {
        let binding = UrlBinding::new(vm, host, this);
        <UrlBinding as UrlIdl>::set_href(&binding, value)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn url_protocol_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = {
        let binding = UrlBinding::new(vm, host, this);
        <UrlBinding as UrlIdl>::protocol(&binding)?
    };
    value.into_js(vm, host)
}

pub(super) fn url_protocol_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let value = arg_string(vm, host, args, 0)?;
    {
        let binding = UrlBinding::new(vm, host, this);
        <UrlBinding as UrlIdl>::set_protocol(&binding, value)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn url_username_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = {
        let binding = UrlBinding::new(vm, host, this);
        <UrlBinding as UrlIdl>::username(&binding)?
    };
    value.into_js(vm, host)
}

pub(super) fn url_username_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let value = arg_string(vm, host, args, 0)?;
    {
        let binding = UrlBinding::new(vm, host, this);
        <UrlBinding as UrlIdl>::set_username(&binding, value)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn url_password_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = {
        let binding = UrlBinding::new(vm, host, this);
        <UrlBinding as UrlIdl>::password(&binding)?
    };
    value.into_js(vm, host)
}

pub(super) fn url_password_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let value = arg_string(vm, host, args, 0)?;
    {
        let binding = UrlBinding::new(vm, host, this);
        <UrlBinding as UrlIdl>::set_password(&binding, value)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn url_host_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = {
        let binding = UrlBinding::new(vm, host, this);
        <UrlBinding as UrlIdl>::host(&binding)?
    };
    value.into_js(vm, host)
}

pub(super) fn url_host_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let value = arg_string(vm, host, args, 0)?;
    {
        let binding = UrlBinding::new(vm, host, this);
        <UrlBinding as UrlIdl>::set_host(&binding, value)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn url_hostname_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = {
        let binding = UrlBinding::new(vm, host, this);
        <UrlBinding as UrlIdl>::hostname(&binding)?
    };
    value.into_js(vm, host)
}

pub(super) fn url_hostname_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let value = arg_string(vm, host, args, 0)?;
    {
        let binding = UrlBinding::new(vm, host, this);
        <UrlBinding as UrlIdl>::set_hostname(&binding, value)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn url_port_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = {
        let binding = UrlBinding::new(vm, host, this);
        <UrlBinding as UrlIdl>::port(&binding)?
    };
    value.into_js(vm, host)
}

pub(super) fn url_port_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let value = arg_string(vm, host, args, 0)?;
    {
        let binding = UrlBinding::new(vm, host, this);
        <UrlBinding as UrlIdl>::set_port(&binding, value)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn url_pathname_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = {
        let binding = UrlBinding::new(vm, host, this);
        <UrlBinding as UrlIdl>::pathname(&binding)?
    };
    value.into_js(vm, host)
}

pub(super) fn url_pathname_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let value = arg_string(vm, host, args, 0)?;
    {
        let binding = UrlBinding::new(vm, host, this);
        <UrlBinding as UrlIdl>::set_pathname(&binding, value)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn url_search_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = {
        let binding = UrlBinding::new(vm, host, this);
        <UrlBinding as UrlIdl>::search(&binding)?
    };
    value.into_js(vm, host)
}

pub(super) fn url_search_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let value = arg_string(vm, host, args, 0)?;
    {
        let binding = UrlBinding::new(vm, host, this);
        <UrlBinding as UrlIdl>::set_search(&binding, value)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn url_hash_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = {
        let binding = UrlBinding::new(vm, host, this);
        <UrlBinding as UrlIdl>::hash(&binding)?
    };
    value.into_js(vm, host)
}

pub(super) fn url_hash_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let value = arg_string(vm, host, args, 0)?;
    {
        let binding = UrlBinding::new(vm, host, this);
        <UrlBinding as UrlIdl>::set_hash(&binding, value)?;
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn url_origin_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = {
        let binding = UrlBinding::new(vm, host, this);
        <UrlBinding as UrlIdl>::origin(&binding)?
    };
    value.into_js(vm, host)
}

pub(super) fn url_search_params_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = {
        let binding = UrlBinding::new(vm, host, this);
        <UrlBinding as UrlIdl>::searchParams(&binding)?
    };
    value.into_js(vm, host)
}

pub(super) fn url_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = {
        let binding = UrlBinding::new(vm, host, this);
        <UrlBinding as UrlIdl>::toString(&binding)?
    };
    value.into_js(vm, host)
}

pub(super) fn url_to_json(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = {
        let binding = UrlBinding::new(vm, host, this);
        <UrlBinding as UrlIdl>::toJSON(&binding)?
    };
    value.into_js(vm, host)
}

wind_interface! {
    fn install_url_proto(vm, host, proto) {
        prop "href" => (url_href_getter, url_href_setter);
        prop "protocol" => (url_protocol_getter, url_protocol_setter);
        prop "username" => (url_username_getter, url_username_setter);
        prop "password" => (url_password_getter, url_password_setter);
        prop "host" => (url_host_getter, url_host_setter);
        prop "hostname" => (url_hostname_getter, url_hostname_setter);
        prop "port" => (url_port_getter, url_port_setter);
        prop "pathname" => (url_pathname_getter, url_pathname_setter);
        prop "search" => (url_search_getter, url_search_setter);
        prop "hash" => (url_hash_getter, url_hash_setter);
        readonly "origin" => url_origin_getter;
        readonly "searchParams" => url_search_params_getter;
        method "toString" => url_to_string;
        method "toJSON" => url_to_json;
    }
}

wind_interface! {
    fn install_url_statics(vm, host, ctor) {
        method "canParse" => url_can_parse;
        method "parse" => url_parse_static;
        method "createObjectURL" => url_create_object_url;
        method "revokeObjectURL" => url_revoke_object_url;
    }
}

pub(super) fn install_url(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    with_state_mut(|s| s.protos.url = Some(proto));
    let ctor = install_ctor(vm, host, "URL", proto, url_ctor);
    install_url_proto(vm, host, proto);
    let url_tag = str_value(vm, "URL");
    install_symbol_data(vm, host, proto, "toStringTag", url_tag);
    install_url_statics(vm, host, ctor);
}
