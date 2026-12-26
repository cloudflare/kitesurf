// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! WHATWG `URLPattern` implementation and prototype installer.

use url::Url;
use wind::error::JsError;
use wind::host::{HostHooks, PropDesc};
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, define_own_property, get_element};

use crate::state::{install_ctor, install_data, install_method, make_js_array, make_proto, type_error};
use crate::strings::intern_js_str;

use super::helpers::{
    arg, array_len, bool_val, define_hidden, get_hidden, get_prop_named, global_value,
    install_symbol_data, new_object_with_proto, proto_of_global, str_value, this_obj, to_bool,
    value_to_string,
};

fn scan_regexp_group(input: &str, regexp_start: usize) -> Option<usize> {
    let mut rpos = regexp_start;
    let mut depth = 1usize;
    while rpos < input.len() {
        let (c, nxt) = char_at(input, rpos)?;
        if !c.is_ascii() || (rpos == regexp_start && c == '?') {
            return None;
        }
        if c == '\\' {
            let (escaped, escaped_next) = char_at(input, nxt)?;
            if !escaped.is_ascii() {
                return None;
            }
            rpos = escaped_next;
            continue;
        }
        if c == ')' {
            depth -= 1;
            if depth == 0 {
                return (nxt > regexp_start + 1).then_some(nxt);
            }
            rpos = nxt;
            continue;
        }
        if c == '(' {
            depth += 1;
            let (inside, _) = char_at(input, nxt)?;
            if inside != '?' {
                return None;
            }
            rpos = nxt;
            continue;
        }
        rpos = nxt;
    }
    None
}

fn protocol_matches_special(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: &str,
) -> Result<bool, JsError> {
    for scheme in SPECIAL_SCHEMES {
        if regexp_matches(vm, host, source, false, scheme)? {
            return Ok(true);
        }
    }
    Ok(false)
}

const COMPONENT_NAMES: [&str; 8] = [
    "protocol", "username", "password", "hostname", "port", "pathname", "search", "hash",
];

const SPECIAL_SCHEMES: [&str; 6] = ["ftp", "file", "http", "https", "ws", "wss"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum TokKind {
    Open,
    Close,
    Regexp,
    Name,
    Char,
    EscapedChar,
    OtherModifier,
    Asterisk,
    End,
    InvalidChar,
}

#[derive(Clone)]
struct Token {
    kind: TokKind,
    index: usize,
    value: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PartKind {
    FixedText,
    Regexp,
    SegmentWildcard,
    FullWildcard,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Modifier {
    None,
    Optional,
    ZeroOrMore,
    OneOrMore,
}

fn modifier_to_str(modifier: Modifier) -> &'static str {
    match modifier {
        Modifier::Optional => "?",
        Modifier::ZeroOrMore => "*",
        Modifier::OneOrMore => "+",
        Modifier::None => "",
    }
}

fn modifier_from_token(token: Option<&Token>) -> Modifier {
    match token.map(|t| t.value.as_str()) {
        Some("?") => Modifier::Optional,
        Some("*") => Modifier::ZeroOrMore,
        Some("+") => Modifier::OneOrMore,
        _ => Modifier::None,
    }
}

#[derive(Clone)]
struct Part {
    kind: PartKind,
    value: String,
    modifier: Modifier,
    name: String,
    prefix: String,
    suffix: String,
}

#[derive(Clone, Copy)]
struct Options {
    delimiter: &'static str,
    prefix: &'static str,
    ignore_case: bool,
}

impl Options {
    const DEFAULT: Self = Self {
        delimiter: "",
        prefix: "",
        ignore_case: false,
    };
    const HOSTNAME: Self = Self {
        delimiter: ".",
        prefix: "",
        ignore_case: false,
    };
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ComponentKind {
    Protocol,
    Username,
    Password,
    Hostname,
    Ipv6Hostname,
    Port,
    Pathname,
    OpaquePathname,
    Search,
    Hash,
}

struct Component {
    pattern: String,
    source: String,
    names: Vec<String>,
    has_regexp: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MatchKind {
    Pattern,
    Url,
}

fn char_at(text: &str, start: usize) -> Option<(char, usize)> {
    let rest = text.get(start..)?;
    rest.chars().next().map(|ch| (ch, start + ch.len_utf8()))
}

fn is_ident_start(ch: char) -> bool {
    ch == '$'
        || ch == '_'
        || ch.is_ascii_alphabetic()
        || (!ch.is_ascii() && (ch.is_alphabetic() || matches!(ch, '\u{2118}' | '\u{212E}')))
}

fn is_ident_part(ch: char) -> bool {
    if is_ident_start(ch) || ch.is_ascii_digit() {
        return true;
    }
    if ch.is_alphanumeric() || matches!(ch, '\u{200C}' | '\u{200D}') {
        return true;
    }
    matches!(
        ch as u32,
        0x0300..=0x036F
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20FF
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
            | 0xE0100..=0xE01EF
    )
}

fn is_valid_name_char(ch: char, first: bool) -> bool {
    if first {
        is_ident_start(ch)
    } else {
        is_ident_part(ch)
    }
}

fn tokenize(input: &str, strict: bool) -> Result<Vec<Token>, JsError> {
    let mut tokens = Vec::new();
    let mut index = 0usize;
    while index < input.len() {
        let (ch, next) = char_at(input, index).unwrap();
        match ch {
            '*' => {
                tokens.push(Token {
                    kind: TokKind::Asterisk,
                    index,
                    value: "*".to_owned(),
                });
                index = next;
            }
            '+' | '?' => {
                tokens.push(Token {
                    kind: TokKind::OtherModifier,
                    index,
                    value: ch.to_string(),
                });
                index = next;
            }
            '\\' => {
                if next >= input.len() {
                    if strict {
                        return Err(type_error("Invalid pattern"));
                    }
                    tokens.push(Token {
                        kind: TokKind::InvalidChar,
                        index,
                        value: "\\".to_owned(),
                    });
                    index = next;
                    continue;
                }
                let (escaped, escaped_next) = char_at(input, next).unwrap();
                tokens.push(Token {
                    kind: TokKind::EscapedChar,
                    index,
                    value: escaped.to_string(),
                });
                index = escaped_next;
            }
            '{' => {
                tokens.push(Token {
                    kind: TokKind::Open,
                    index,
                    value: "{".to_owned(),
                });
                index = next;
            }
            '}' => {
                tokens.push(Token {
                    kind: TokKind::Close,
                    index,
                    value: "}".to_owned(),
                });
                index = next;
            }
            ':' => {
                let name_start = next;
                let mut pos = name_start;
                while pos < input.len() {
                    let (c, next_pos) = char_at(input, pos).unwrap();
                    let first = pos == name_start;
                    if !is_valid_name_char(c, first) {
                        break;
                    }
                    pos = next_pos;
                }
                if pos <= name_start {
                    if strict {
                        return Err(type_error("Invalid pattern"));
                    }
                    tokens.push(Token {
                        kind: TokKind::InvalidChar,
                        index,
                        value: ":".to_owned(),
                    });
                    index = name_start;
                    continue;
                }
                tokens.push(Token {
                    kind: TokKind::Name,
                    index,
                    value: input[name_start..pos].to_owned(),
                });
                index = pos;
            }
            '(' => {
                let open_index = index;
                let regexp_start = next;
                let Some(rpos) = scan_regexp_group(input, regexp_start) else {
                    if strict {
                        return Err(type_error("Invalid pattern"));
                    }
                    tokens.push(Token {
                        kind: TokKind::InvalidChar,
                        index: open_index,
                        value: "(".to_owned(),
                    });
                    index = regexp_start;
                    continue;
                };
                let inner_end = rpos - 1;
                let value = input[regexp_start..inner_end].to_owned();
                if value.is_empty() {
                    if strict {
                        return Err(type_error("Invalid pattern"));
                    }
                    tokens.push(Token {
                        kind: TokKind::InvalidChar,
                        index: open_index,
                        value: "(".to_owned(),
                    });
                    index = regexp_start;
                    continue;
                }
                tokens.push(Token {
                    kind: TokKind::Regexp,
                    index: open_index,
                    value,
                });
                index = rpos;
            }
            _ => {
                tokens.push(Token {
                    kind: TokKind::Char,
                    index,
                    value: ch.to_string(),
                });
                index = next;
            }
        }
    }
    tokens.push(Token {
        kind: TokKind::End,
        index: input.len(),
        value: String::new(),
    });
    Ok(tokens)
}

#[derive(Clone, Copy)]
enum EncodeSet {
    Userinfo,
    Path,
    Search,
    Hash,
    Opaque,
}

fn percent_encode(text: &str, set: EncodeSet) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        let cp = ch as u32;
        let encode = match set {
            EncodeSet::Userinfo => {
                cp <= 0x20
                    || cp > 0x7E
                    || matches!(
                        ch,
                        '"' | '#'
                            | '<'
                            | '>'
                            | '?'
                            | '^'
                            | '`'
                            | '{'
                            | '}'
                            | '/'
                            | ':'
                            | ';'
                            | '='
                            | '@'
                            | '['
                            | '\\'
                            | ']'
                            | '|'
                    )
            }
            EncodeSet::Path => {
                cp <= 0x20
                    || cp > 0x7E
                    || matches!(ch, '"' | '#' | '<' | '>' | '?' | '^' | '`' | '{' | '}')
            }
            EncodeSet::Search => {
                cp <= 0x20 || cp > 0x7E || matches!(ch, '"' | '#' | '<' | '>' | '\'')
            }
            EncodeSet::Hash => cp <= 0x20 || cp > 0x7E || matches!(ch, '"' | '<' | '>' | '`'),
            EncodeSet::Opaque => cp <= 0x1F || cp > 0x7E,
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

fn is_single_dot_segment(seg: &str) -> bool {
    matches!(seg, "." | "%2e" | "%2E")
}

fn is_double_dot_segment(seg: &str) -> bool {
    matches!(
        seg,
        ".." | "%2e%2e" | "%2e%2E" | "%2E%2e" | "%2E%2E" | "%2e." | "%2E." | ".%2e" | ".%2E"
    )
}

fn canonicalize_special_path(value: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    let leading = value.starts_with('/');
    let modified = if leading {
        value.to_owned()
    } else {
        format!("/-{value}")
    };
    let chars: Vec<char> = modified.chars().collect();
    let mut i = 0usize;
    if i < chars.len() && matches!(chars[i], '/' | '\\') {
        i += 1;
    }
    let mut segs: Vec<String> = Vec::new();
    let mut buf = String::new();
    loop {
        if i < chars.len() {
            let c = chars[i];
            if matches!(c, '/' | '\\') {
                finish_path_segment(&mut segs, &buf, true);
                buf.clear();
                i += 1;
                continue;
            }
            buf.push(c);
            i += 1;
            continue;
        }
        finish_path_segment(&mut segs, &buf, false);
        break;
    }
    let mut out = String::new();
    for seg in &segs {
        out.push('/');
        out.push_str(seg);
    }
    if out.is_empty() {
        out.push('/');
    }
    if leading {
        out
    } else {
        out.get(2..).unwrap_or("").to_owned()
    }
}

fn finish_path_segment(segs: &mut Vec<String>, buf: &str, is_sep: bool) {
    if is_double_dot_segment(buf) {
        if !segs.is_empty() {
            segs.pop();
        }
        if !is_sep {
            segs.push(String::new());
        }
    } else if is_single_dot_segment(buf) {
        if !is_sep {
            segs.push(String::new());
        }
    } else {
        segs.push(percent_encode(buf, EncodeSet::Path));
    }
}

fn canonicalize_protocol(value: &str) -> Result<String, JsError> {
    if value.is_empty() {
        return Ok(String::new());
    }
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return Ok(String::new());
    };
    if !first.is_ascii_alphabetic() {
        return Err(type_error("Invalid protocol"));
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
        return Err(type_error("Invalid protocol"));
    }
    Ok(value.to_ascii_lowercase())
}

fn canonicalize_port(value: &str) -> Result<String, JsError> {
    if value.is_empty() {
        return Ok(String::new());
    }
    let cleaned: String = value
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    let mut digits = String::new();
    for ch in cleaned.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
        } else {
            break;
        }
    }
    if digits.is_empty() {
        return Err(type_error("Invalid port"));
    }
    let port: u32 = digits.parse().map_err(|_| type_error("Invalid port"))?;
    if port > 65535 {
        return Err(type_error("Invalid port"));
    }
    Ok(port.to_string())
}

fn default_port_for_scheme(scheme: &str) -> Option<&'static str> {
    match scheme {
        "ftp" => Some("21"),
        "http" | "ws" => Some("80"),
        "https" | "wss" => Some("443"),
        _ => None,
    }
}

fn canonicalize_port_with_protocol(value: &str, protocol: &str) -> Result<String, JsError> {
    let port = canonicalize_port(value)?;
    if port.is_empty() {
        return Ok(port);
    }
    if default_port_for_scheme(protocol) == Some(port.as_str()) {
        return Ok(String::new());
    }
    Ok(port)
}

fn valid_percent_encoding(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return false;
            }
            if !bytes[i + 1].is_ascii_hexdigit() || !bytes[i + 2].is_ascii_hexdigit() {
                return false;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    true
}

fn canonicalize_hostname(value: &str) -> Result<String, JsError> {
    if value.is_empty() {
        return Ok(String::new());
    }
    let cleaned: String = value
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    let mut host = String::new();
    for ch in cleaned.chars() {
        match ch {
            ':' => return Err(type_error("Invalid hostname")),
            '#' | '/' | '?' | '\\' => break,
            _ => host.push(ch),
        }
    }
    if host.is_empty() {
        return Ok(String::new());
    }
    if host == "." {
        return Ok(".".to_owned());
    }
    for ch in host.chars() {
        let cp = ch as u32;
        if cp <= 0x20 || cp == 0x7F || matches!(ch, '<' | '>' | '@' | '[' | ']' | '^' | '|') {
            return Err(type_error("Invalid hostname"));
        }
    }
    if !valid_percent_encoding(&host) {
        return Err(type_error("Invalid hostname"));
    }
    if let Ok(mut dummy) = Url::parse("https://dummy.invalid/")
        && dummy.set_host(Some(&host)).is_ok()
        && let Some(parsed) = dummy.host_str()
    {
        return Ok(parsed.to_owned());
    }
    if host.is_ascii() {
        let lower = host.to_ascii_lowercase();
        if lower.split('.').any(|label| label.starts_with("xn--"))
            && lower.split('.').all(|label| !label.is_empty())
        {
            return Ok(lower);
        }
    }
    Err(type_error("Invalid hostname"))
}

fn canonicalize_ipv6_hostname(value: &str) -> Result<String, JsError> {
    if value.is_empty() {
        return Ok(String::new());
    }
    for ch in value.chars() {
        if !(ch.is_ascii_hexdigit() || matches!(ch, '[' | ']' | ':')) {
            return Err(type_error("Invalid IPv6 hostname"));
        }
    }
    Ok(value.to_ascii_lowercase())
}

fn canonicalize_component(kind: ComponentKind, value: &str) -> Result<String, JsError> {
    match kind {
        ComponentKind::Protocol => canonicalize_protocol(value),
        ComponentKind::Username | ComponentKind::Password => {
            Ok(percent_encode(value, EncodeSet::Userinfo))
        }
        ComponentKind::Hostname => canonicalize_hostname(value),
        ComponentKind::Ipv6Hostname => canonicalize_ipv6_hostname(value),
        ComponentKind::Port => canonicalize_port(value),
        ComponentKind::Pathname => Ok(canonicalize_special_path(value)),
        ComponentKind::OpaquePathname => Ok(percent_encode(value, EncodeSet::Opaque)),
        ComponentKind::Search => Ok(percent_encode(value, EncodeSet::Search)),
        ComponentKind::Hash => Ok(percent_encode(value, EncodeSet::Hash)),
    }
}

fn escape_regexp_string(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if matches!(
            ch,
            '.' | '+'
                | '*'
                | '?'
                | '^'
                | '$'
                | '{'
                | '}'
                | '('
                | ')'
                | '['
                | ']'
                | '|'
                | '/'
                | '\\'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn escape_pattern_string(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if matches!(ch, '+' | '*' | '?' | ':' | '{' | '}' | '(' | ')' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn segment_wildcard_regexp(options: Options) -> String {
    format!("[^{}]+?", escape_regexp_string(options.delimiter))
}

struct PatternParser {
    tokens: Vec<Token>,
    index: usize,
    next_numeric_name: u32,
    pending: String,
    parts: Vec<Part>,
    options: Options,
    kind: ComponentKind,
}

impl PatternParser {
    fn try_consume(&mut self, kind: TokKind) -> Option<Token> {
        if self.index < self.tokens.len() && self.tokens[self.index].kind == kind {
            let token = self.tokens[self.index].clone();
            self.index += 1;
            Some(token)
        } else {
            None
        }
    }

    fn try_consume_regexp_or_wildcard(&mut self, has_name: bool) -> Option<Token> {
        let token = self.try_consume(TokKind::Regexp);
        if has_name || token.is_some() {
            return token;
        }
        self.try_consume(TokKind::Asterisk)
    }

    fn try_consume_modifier(&mut self) -> Option<Token> {
        self.try_consume(TokKind::OtherModifier)
            .or_else(|| self.try_consume(TokKind::Asterisk))
    }

    fn consume_text(&mut self) -> String {
        let mut out = String::new();
        loop {
            let token = self
                .try_consume(TokKind::Char)
                .or_else(|| self.try_consume(TokKind::EscapedChar));
            let Some(token) = token else {
                break;
            };
            out.push_str(&token.value);
        }
        out
    }

    fn consume_required(&mut self, kind: TokKind) -> Result<(), JsError> {
        if self.try_consume(kind).is_none() {
            return Err(type_error("Invalid pattern"));
        }
        Ok(())
    }

    fn maybe_add_fixed(&mut self) -> Result<(), JsError> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let encoded = canonicalize_component(self.kind, &self.pending)?;
        self.pending.clear();
        self.parts.push(Part {
            kind: PartKind::FixedText,
            value: encoded,
            modifier: Modifier::None,
            name: String::new(),
            prefix: String::new(),
            suffix: String::new(),
        });
        Ok(())
    }

    fn add_part(
        &mut self,
        prefix: String,
        name_token: Option<Token>,
        regexp_token: Option<Token>,
        suffix: String,
        modifier_token: Option<Token>,
    ) -> Result<(), JsError> {
        let modifier = modifier_from_token(modifier_token.as_ref());
        if name_token.is_none() && regexp_token.is_none() && modifier == Modifier::None {
            self.pending.push_str(&prefix);
            return Ok(());
        }
        self.maybe_add_fixed()?;
        if name_token.is_none() && regexp_token.is_none() {
            if prefix.is_empty() {
                return Ok(());
            }
            let encoded = canonicalize_component(self.kind, &prefix)?;
            self.parts.push(Part {
                kind: PartKind::FixedText,
                value: encoded,
                modifier,
                name: String::new(),
                prefix: String::new(),
                suffix: String::new(),
            });
            return Ok(());
        }
        let seg_wildcard = segment_wildcard_regexp(self.options);
        let mut regexp_value = match &regexp_token {
            None => seg_wildcard.clone(),
            Some(token) if token.kind == TokKind::Asterisk => ".*".to_owned(),
            Some(token) => token.value.clone(),
        };
        let mut kind = PartKind::Regexp;
        if regexp_value == seg_wildcard {
            kind = PartKind::SegmentWildcard;
            regexp_value.clear();
        } else if regexp_value == ".*" {
            kind = PartKind::FullWildcard;
            regexp_value.clear();
        }
        let name = if let Some(token) = name_token {
            token.value
        } else if regexp_token.is_some() {
            let name = self.next_numeric_name.to_string();
            self.next_numeric_name += 1;
            name
        } else {
            String::new()
        };
        if !name.is_empty() && self.parts.iter().any(|part| part.name == name) {
            return Err(type_error("Duplicate pattern name"));
        }
        let encoded_prefix = canonicalize_component(self.kind, &prefix)?;
        let encoded_suffix = canonicalize_component(self.kind, &suffix)?;
        self.parts.push(Part {
            kind,
            value: regexp_value,
            modifier,
            name,
            prefix: encoded_prefix,
            suffix: encoded_suffix,
        });
        Ok(())
    }

    fn parse(mut self) -> Result<Vec<Part>, JsError> {
        while self.index < self.tokens.len() {
            let char_token = self.try_consume(TokKind::Char);
            let name_token = self.try_consume(TokKind::Name);
            let regexp_or_wildcard = self.try_consume_regexp_or_wildcard(name_token.is_some());
            if name_token.is_some() || regexp_or_wildcard.is_some() {
                let mut prefix = char_token.map(|t| t.value).unwrap_or_default();
                if !prefix.is_empty() && prefix != self.options.prefix {
                    self.pending.push_str(&prefix);
                    prefix.clear();
                }
                self.maybe_add_fixed()?;
                let modifier_token = self.try_consume_modifier();
                self.add_part(
                    prefix,
                    name_token,
                    regexp_or_wildcard,
                    String::new(),
                    modifier_token,
                )?;
                continue;
            }
            let mut fixed_token = char_token;
            if fixed_token.is_none() {
                fixed_token = self.try_consume(TokKind::EscapedChar);
            }
            if let Some(token) = fixed_token {
                self.pending.push_str(&token.value);
                continue;
            }
            if self.try_consume(TokKind::Open).is_some() {
                let prefix = self.consume_text();
                let name_token = self.try_consume(TokKind::Name);
                let regexp_or_wildcard = self.try_consume_regexp_or_wildcard(name_token.is_some());
                let suffix = self.consume_text();
                self.consume_required(TokKind::Close)?;
                let modifier_token = self.try_consume_modifier();
                self.add_part(
                    prefix,
                    name_token,
                    regexp_or_wildcard,
                    suffix,
                    modifier_token,
                )?;
                continue;
            }
            self.maybe_add_fixed()?;
            self.consume_required(TokKind::End)?;
            break;
        }
        Ok(self.parts)
    }
}

fn parse_pattern_string(
    input: &str,
    options: Options,
    kind: ComponentKind,
) -> Result<Vec<Part>, JsError> {
    let tokens = tokenize(input, true)?;
    PatternParser {
        tokens,
        index: 0,
        next_numeric_name: 0,
        pending: String::new(),
        parts: Vec::new(),
        options,
        kind,
    }
    .parse()
}

fn generate_regexp_and_name_list(parts: &[Part], options: Options) -> (String, Vec<String>) {
    let mut out = String::from("^");
    let mut names = Vec::new();
    for part in parts {
        if part.kind == PartKind::FixedText {
            let escaped = escape_regexp_string(&part.value);
            if part.modifier == Modifier::None {
                out.push_str(&escaped);
            } else {
                out.push_str("(?:");
                out.push_str(&escaped);
                out.push(')');
                out.push_str(modifier_to_str(part.modifier));
            }
            continue;
        }
        names.push(part.name.clone());
        let regexp_value = match part.kind {
            PartKind::SegmentWildcard => segment_wildcard_regexp(options),
            PartKind::FullWildcard => ".*".to_owned(),
            PartKind::Regexp => part.value.clone(),
            PartKind::FixedText => String::new(),
        };
        if part.prefix.is_empty() && part.suffix.is_empty() {
            if matches!(part.modifier, Modifier::None | Modifier::Optional) {
                out.push('(');
                out.push_str(&regexp_value);
                out.push(')');
                out.push_str(modifier_to_str(part.modifier));
            } else {
                out.push_str("((?:");
                out.push_str(&regexp_value);
                out.push(')');
                out.push_str(modifier_to_str(part.modifier));
                out.push(')');
            }
        } else if matches!(part.modifier, Modifier::None | Modifier::Optional) {
            out.push_str("(?:");
            out.push_str(&escape_regexp_string(&part.prefix));
            out.push('(');
            out.push_str(&regexp_value);
            out.push(')');
            out.push_str(&escape_regexp_string(&part.suffix));
            out.push(')');
            out.push_str(modifier_to_str(part.modifier));
        } else {
            out.push_str("(?:");
            out.push_str(&escape_regexp_string(&part.prefix));
            out.push_str("((?:");
            out.push_str(&regexp_value);
            out.push_str(")(?:");
            out.push_str(&escape_regexp_string(&part.suffix));
            out.push_str(&escape_regexp_string(&part.prefix));
            out.push_str("(?:");
            out.push_str(&regexp_value);
            out.push_str("))*");
            out.push(')');
            out.push_str(&escape_regexp_string(&part.suffix));
            out.push(')');
            if part.modifier == Modifier::ZeroOrMore {
                out.push('?');
            }
        }
    }
    out.push('$');
    (out, names)
}

fn generate_pattern_string(parts: &[Part], options: Options) -> String {
    let mut out = String::new();
    for (index, part) in parts.iter().enumerate() {
        let previous = if index > 0 {
            parts.get(index - 1)
        } else {
            None
        };
        let next = parts.get(index + 1);
        if part.kind == PartKind::FixedText {
            let escaped = escape_pattern_string(&part.value);
            if part.modifier == Modifier::None {
                out.push_str(&escaped);
            } else {
                out.push('{');
                out.push_str(&escaped);
                out.push('}');
                out.push_str(modifier_to_str(part.modifier));
            }
            continue;
        }
        let custom_name = part
            .name
            .chars()
            .next()
            .map(|c| !c.is_ascii_digit())
            .unwrap_or(false);
        let mut needs_grouping =
            !part.suffix.is_empty() || (!part.prefix.is_empty() && part.prefix != options.prefix);
        if !needs_grouping
            && custom_name
            && part.kind == PartKind::SegmentWildcard
            && part.modifier == Modifier::None
            && let Some(next) = next
            && next.prefix.is_empty()
            && next.suffix.is_empty()
        {
            if next.kind == PartKind::FixedText {
                if let Some(first) = next.value.chars().next()
                    && is_valid_name_char(first, false)
                {
                    needs_grouping = true;
                }
            } else if next.name.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                needs_grouping = true;
            }
        }
        if !needs_grouping
            && part.prefix.is_empty()
            && let Some(previous) = previous
            && previous.kind == PartKind::FixedText
            && !options.prefix.is_empty()
            && previous
                .value
                .chars()
                .last()
                .is_some_and(|c| c.to_string() == options.prefix)
        {
            needs_grouping = true;
        }
        if needs_grouping {
            out.push('{');
        }
        out.push_str(&escape_pattern_string(&part.prefix));
        if custom_name {
            out.push(':');
            out.push_str(&part.name);
        }
        if part.kind == PartKind::Regexp {
            out.push('(');
            out.push_str(&part.value);
            out.push(')');
        } else if part.kind == PartKind::SegmentWildcard && !custom_name {
            out.push('(');
            out.push_str(&segment_wildcard_regexp(options));
            out.push(')');
        } else if part.kind == PartKind::FullWildcard {
            let append_star = !custom_name
                && (previous.is_none()
                    || previous.is_some_and(|p| p.kind == PartKind::FixedText)
                    || previous.is_some_and(|p| p.modifier != Modifier::None)
                    || needs_grouping
                    || !part.prefix.is_empty());
            if append_star {
                out.push('*');
            } else {
                out.push_str("(.*)");
            }
        }
        if part.kind == PartKind::SegmentWildcard
            && custom_name
            && !part.suffix.is_empty()
            && part
                .suffix
                .chars()
                .next()
                .is_some_and(|c| is_valid_name_char(c, false))
        {
            out.push('\\');
        }
        out.push_str(&escape_pattern_string(&part.suffix));
        if needs_grouping {
            out.push('}');
        }
        out.push_str(modifier_to_str(part.modifier));
    }
    out
}

fn new_regexp_obj(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: &str,
    ignore_case: bool,
) -> Result<Value, JsError> {
    let ctor = global_value(vm, "RegExp");
    let source_val = str_value(vm, source);
    let flags_val = str_value(vm, if ignore_case { "vi" } else { "v" });
    vm.call_value(ctor, Value::UNDEFINED, &[source_val, flags_val], host)
        .map_err(|_| type_error("Invalid regular expression"))
}

fn regexp_matches(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: &str,
    ignore_case: bool,
    input: &str,
) -> Result<bool, JsError> {
    let regexp = new_regexp_obj(vm, host, source, ignore_case)?;
    let exec_fn = get_prop_named(vm, host, regexp, "exec")?;
    let input_val = str_value(vm, input);
    let result = vm.call_value(exec_fn, regexp, &[input_val], host)?;
    Ok(!result.is_null() && !result.is_undefined())
}

fn compile_component(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    input: &str,
    kind: ComponentKind,
    options: Options,
) -> Result<Component, JsError> {
    let parts = parse_pattern_string(input, options, kind)?;
    let (source, names) = generate_regexp_and_name_list(&parts, options);
    let _ = new_regexp_obj(vm, host, &source, options.ignore_case)?;
    let pattern = generate_pattern_string(&parts, options);
    let has_regexp = parts.iter().any(|part| part.kind == PartKind::Regexp);
    Ok(Component {
        pattern,
        source,
        names,
        has_regexp,
    })
}

#[derive(Clone, Default)]
struct Fields {
    protocol: Option<String>,
    username: Option<String>,
    password: Option<String>,
    hostname: Option<String>,
    port: Option<String>,
    pathname: Option<String>,
    search: Option<String>,
    hash: Option<String>,
}

impl Fields {
    fn empty_strings() -> Self {
        Self {
            protocol: Some(String::new()),
            username: Some(String::new()),
            password: Some(String::new()),
            hostname: Some(String::new()),
            port: Some(String::new()),
            pathname: Some(String::new()),
            search: Some(String::new()),
            hash: Some(String::new()),
        }
    }

    fn fill_missing_defaults(&mut self) {
        if self.protocol.is_none() {
            self.protocol = Some("*".to_owned());
        }
        if self.username.is_none() {
            self.username = Some("*".to_owned());
        }
        if self.password.is_none() {
            self.password = Some("*".to_owned());
        }
        if self.hostname.is_none() {
            self.hostname = Some("*".to_owned());
        }
        if self.port.is_none() {
            self.port = Some("*".to_owned());
        }
        if self.pathname.is_none() {
            self.pathname = Some("*".to_owned());
        }
        if self.search.is_none() {
            self.search = Some("*".to_owned());
        }
        if self.hash.is_none() {
            self.hash = Some("*".to_owned());
        }
    }

    fn get(&self, name: &str) -> String {
        match name {
            "protocol" => self.protocol.clone().unwrap_or_default(),
            "username" => self.username.clone().unwrap_or_default(),
            "password" => self.password.clone().unwrap_or_default(),
            "hostname" => self.hostname.clone().unwrap_or_default(),
            "port" => self.port.clone().unwrap_or_default(),
            "pathname" => self.pathname.clone().unwrap_or_default(),
            "search" => self.search.clone().unwrap_or_default(),
            "hash" => self.hash.clone().unwrap_or_default(),
            _ => String::new(),
        }
    }
}

#[derive(Clone, Default)]
struct PatternInit {
    protocol: Option<String>,
    username: Option<String>,
    password: Option<String>,
    hostname: Option<String>,
    port: Option<String>,
    pathname: Option<String>,
    search: Option<String>,
    hash: Option<String>,
    base_url: Option<String>,
}

fn process_base_url_string(input: &str, kind: MatchKind) -> String {
    if kind == MatchKind::Pattern {
        escape_pattern_string(input)
    } else {
        input.to_owned()
    }
}

fn is_absolute_pathname(input: &str, kind: MatchKind) -> bool {
    if input.is_empty() {
        return false;
    }
    if input.starts_with('/') {
        return true;
    }
    if kind == MatchKind::Url {
        return false;
    }
    let bytes = input.as_bytes();
    bytes.len() >= 2 && matches!(bytes[0], b'\\' | b'{') && bytes[1] == b'/'
}

fn process_protocol(value: &str, kind: MatchKind) -> Result<String, JsError> {
    let stripped = value.strip_suffix(':').unwrap_or(value);
    match kind {
        MatchKind::Pattern => Ok(stripped.to_owned()),
        MatchKind::Url => canonicalize_protocol(stripped),
    }
}

fn process_pathname(value: &str, protocol: &str, kind: MatchKind) -> Result<String, JsError> {
    if kind == MatchKind::Pattern {
        return Ok(value.to_owned());
    }
    let special = protocol.is_empty() || SPECIAL_SCHEMES.contains(&protocol);
    if special {
        Ok(canonicalize_special_path(value))
    } else {
        Ok(percent_encode(value, EncodeSet::Opaque))
    }
}

fn process_url_pattern_init(
    init: &PatternInit,
    kind: MatchKind,
    initial: Option<Fields>,
) -> Result<Fields, JsError> {
    let mut result = initial.unwrap_or_default();
    let mut base_url: Option<Url> = None;
    if let Some(raw_base) = &init.base_url {
        let parsed = Url::parse(raw_base).map_err(|_| type_error("Invalid baseURL"))?;
        base_url = Some(parsed);
    }
    if let Some(base) = &base_url {
        let has_protocol = init.protocol.is_some();
        let has_hostname = init.hostname.is_some();
        let has_port = init.port.is_some();
        let has_pathname = init.pathname.is_some();
        let has_search = init.search.is_some();
        let has_username = init.username.is_some();
        let has_password = init.password.is_some();
        if !has_protocol {
            result.protocol = Some(process_base_url_string(base.scheme(), kind));
        }
        if kind == MatchKind::Url && !(has_protocol || has_hostname || has_port || has_username) {
            result.username = Some(process_base_url_string(base.username(), kind));
        }
        if kind == MatchKind::Url
            && !(has_protocol || has_hostname || has_port || has_username || has_password)
        {
            result.password = Some(process_base_url_string(base.password().unwrap_or(""), kind));
        }
        if !has_protocol && !has_hostname {
            let host = base.host_str().unwrap_or("").to_owned();
            result.hostname = Some(process_base_url_string(&host, kind));
        }
        if !has_protocol && !has_hostname && !has_port {
            result.port = Some(base.port().map(|p| p.to_string()).unwrap_or_default());
        }
        if !has_protocol && !has_hostname && !has_port && !has_pathname {
            let path = base.path().to_owned();
            result.pathname = Some(process_base_url_string(&path, kind));
        }
        if !has_protocol && !has_hostname && !has_port && !has_pathname && !has_search {
            let query = base.query().unwrap_or("").to_owned();
            result.search = Some(process_base_url_string(&query, kind));
        }
        if !has_protocol
            && !has_hostname
            && !has_port
            && !has_pathname
            && !has_search
            && init.hash.is_none()
        {
            let fragment = base.fragment().unwrap_or("").to_owned();
            result.hash = Some(process_base_url_string(&fragment, kind));
        }
    }
    let mut fields = Fields {
        protocol: result.protocol.clone(),
        username: result.username.clone(),
        password: result.password.clone(),
        hostname: result.hostname.clone(),
        port: result.port.clone(),
        pathname: result.pathname.clone(),
        search: result.search.clone(),
        hash: result.hash.clone(),
    };
    if let Some(value) = &init.protocol {
        fields.protocol = Some(process_protocol(value, kind)?);
    }
    if let Some(value) = &init.username {
        fields.username = Some(match kind {
            MatchKind::Pattern => value.clone(),
            MatchKind::Url => percent_encode(value, EncodeSet::Userinfo),
        });
    }
    if let Some(value) = &init.password {
        fields.password = Some(match kind {
            MatchKind::Pattern => value.clone(),
            MatchKind::Url => percent_encode(value, EncodeSet::Userinfo),
        });
    }
    if let Some(value) = &init.hostname {
        fields.hostname = Some(match kind {
            MatchKind::Pattern => value.clone(),
            MatchKind::Url => canonicalize_hostname(value)?,
        });
    }
    let protocol_string = fields.protocol.clone().unwrap_or_default();
    if let Some(value) = &init.port {
        fields.port = Some(match kind {
            MatchKind::Pattern => value.clone(),
            MatchKind::Url => canonicalize_port_with_protocol(value, &protocol_string)?,
        });
    }
    if let Some(value) = &init.pathname {
        let mut pathname = value.clone();
        if let Some(base) = &base_url
            && !base.cannot_be_a_base()
            && !is_absolute_pathname(&pathname, kind)
        {
            let base_path = process_base_url_string(base.path(), kind);
            if let Some(slash) = base_path.rfind('/') {
                let mut new_path = String::with_capacity(slash + 1 + pathname.len());
                new_path.push_str(&base_path[..=slash]);
                new_path.push_str(&pathname);
                pathname = new_path;
            }
        }
        fields.pathname = Some(process_pathname(&pathname, &protocol_string, kind)?);
    }
    if let Some(value) = &init.search {
        let stripped = value.strip_prefix('?').unwrap_or(value);
        fields.search = Some(match kind {
            MatchKind::Pattern => stripped.to_owned(),
            MatchKind::Url => percent_encode(stripped, EncodeSet::Search),
        });
    }
    if let Some(value) = &init.hash {
        let stripped = value.strip_prefix('#').unwrap_or(value);
        fields.hash = Some(match kind {
            MatchKind::Pattern => stripped.to_owned(),
            MatchKind::Url => percent_encode(stripped, EncodeSet::Hash),
        });
    }
    Ok(fields)
}

fn read_init_member(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    name: &str,
) -> Result<Option<String>, JsError> {
    let value = get_prop_named(vm, host, obj, name)?;
    if value.is_undefined() {
        Ok(None)
    } else {
        Ok(Some(value_to_string(vm, host, value)?))
    }
}

fn read_pattern_init(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    input: Value,
) -> Result<PatternInit, JsError> {
    if !input.is_object() {
        return Ok(PatternInit::default());
    }
    Ok(PatternInit {
        protocol: read_init_member(vm, host, input, "protocol")?,
        username: read_init_member(vm, host, input, "username")?,
        password: read_init_member(vm, host, input, "password")?,
        hostname: read_init_member(vm, host, input, "hostname")?,
        port: read_init_member(vm, host, input, "port")?,
        pathname: read_init_member(vm, host, input, "pathname")?,
        search: read_init_member(vm, host, input, "search")?,
        hash: read_init_member(vm, host, input, "hash")?,
        base_url: read_init_member(vm, host, input, "baseURL")?,
    })
}

fn fields_from_url(url: &Url) -> Fields {
    Fields {
        protocol: Some(url.scheme().to_owned()),
        username: Some(url.username().to_owned()),
        password: Some(url.password().unwrap_or("").to_owned()),
        hostname: Some(url.host_str().unwrap_or("").to_owned()),
        port: Some(url.port().map(|p| p.to_string()).unwrap_or_default()),
        pathname: Some(url.path().to_owned()),
        search: Some(url.query().unwrap_or("").to_owned()),
        hash: Some(url.fragment().unwrap_or("").to_owned()),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CState {
    Init,
    Protocol,
    Authority,
    Username,
    Password,
    Hostname,
    Port,
    Pathname,
    Search,
    Hash,
    Done,
}

struct ConstructorParser<'a> {
    input: &'a str,
    tokens: Vec<Token>,
    token_index: usize,
    result: PatternInit,
    state: CState,
    component_start: usize,
    token_increment: usize,
    group_depth: usize,
    hostname_ipv6_depth: usize,
    protocol_special: bool,
}

impl<'a> ConstructorParser<'a> {
    fn safe_token(&self, index: usize) -> &Token {
        if index < self.tokens.len() {
            &self.tokens[index]
        } else {
            &self.tokens[self.tokens.len() - 1]
        }
    }

    fn is_non_special_pattern_char(&self, index: usize, value: &str) -> bool {
        let token = self.safe_token(index);
        token.value == value
            && matches!(
                token.kind,
                TokKind::Char | TokKind::EscapedChar | TokKind::InvalidChar
            )
    }

    fn is_protocol_suffix(&self) -> bool {
        self.is_non_special_pattern_char(self.token_index, ":")
    }

    fn next_is_authority_slashes(&self) -> bool {
        self.is_non_special_pattern_char(self.token_index + 1, "/")
            && self.is_non_special_pattern_char(self.token_index + 2, "/")
    }

    fn is_identity_terminator(&self) -> bool {
        self.is_non_special_pattern_char(self.token_index, "@")
    }

    fn is_password_prefix(&self) -> bool {
        self.is_non_special_pattern_char(self.token_index, ":")
    }

    fn is_pathname_start(&self) -> bool {
        self.is_non_special_pattern_char(self.token_index, "/")
    }

    fn is_search_prefix(&self) -> bool {
        if self.is_non_special_pattern_char(self.token_index, "?") {
            return true;
        }
        let Some(token) = self.tokens.get(self.token_index) else {
            return false;
        };
        if token.value != "?" {
            return false;
        }
        if self.token_index == 0 {
            return true;
        }
        let previous = self.safe_token(self.token_index - 1);
        !matches!(
            previous.kind,
            TokKind::Name | TokKind::Regexp | TokKind::Close | TokKind::Asterisk
        )
    }

    fn is_hash_prefix(&self) -> bool {
        self.is_non_special_pattern_char(self.token_index, "#")
    }

    fn is_group_open(&self) -> bool {
        self.tokens
            .get(self.token_index)
            .is_some_and(|t| t.kind == TokKind::Open)
    }

    fn is_group_close(&self) -> bool {
        self.tokens
            .get(self.token_index)
            .is_some_and(|t| t.kind == TokKind::Close)
    }

    fn is_ipv6_open(&self) -> bool {
        self.is_non_special_pattern_char(self.token_index, "[")
    }

    fn is_ipv6_close(&self) -> bool {
        self.is_non_special_pattern_char(self.token_index, "]")
    }

    fn make_component_string(&self) -> String {
        let end = self.safe_token(self.token_index).index;
        let start = self.safe_token(self.component_start).index;
        if start <= end && end <= self.input.len() {
            self.input[start..end].to_owned()
        } else {
            String::new()
        }
    }

    fn rewind(&mut self) {
        self.token_index = self.component_start;
        self.token_increment = 0;
    }

    fn set_result_state(&mut self) {
        if matches!(self.state, CState::Init | CState::Authority | CState::Done) {
            return;
        }
        let name = match self.state {
            CState::Protocol => "protocol",
            CState::Username => "username",
            CState::Password => "password",
            CState::Hostname => "hostname",
            CState::Port => "port",
            CState::Pathname => "pathname",
            CState::Search => "search",
            CState::Hash => "hash",
            _ => return,
        };
        let value = self.make_component_string();
        match name {
            "protocol" => self.result.protocol = Some(value),
            "username" => self.result.username = Some(value),
            "password" => self.result.password = Some(value),
            "hostname" => self.result.hostname = Some(value),
            "port" => self.result.port = Some(value),
            "pathname" => self.result.pathname = Some(value),
            "search" => self.result.search = Some(value),
            "hash" => self.result.hash = Some(value),
            _ => {}
        }
    }

    fn change_state(&mut self, new_state: CState, skip: usize) {
        self.set_result_state();
        if self.state != CState::Init && new_state != CState::Done {
            let old = self.state;
            if matches!(
                old,
                CState::Protocol | CState::Authority | CState::Username | CState::Password
            ) && matches!(
                new_state,
                CState::Port | CState::Pathname | CState::Search | CState::Hash
            ) && self.result.hostname.is_none()
            {
                self.result.hostname = Some(String::new());
            }
            if matches!(
                old,
                CState::Protocol
                    | CState::Authority
                    | CState::Username
                    | CState::Password
                    | CState::Hostname
                    | CState::Port
            ) && matches!(new_state, CState::Search | CState::Hash)
                && self.result.pathname.is_none()
            {
                self.result.pathname = Some(if self.protocol_special {
                    "/".to_owned()
                } else {
                    String::new()
                });
            }
            if matches!(
                old,
                CState::Protocol
                    | CState::Authority
                    | CState::Username
                    | CState::Password
                    | CState::Hostname
                    | CState::Port
                    | CState::Pathname
            ) && new_state == CState::Hash
                && self.result.search.is_none()
            {
                self.result.search = Some(String::new());
            }
        }
        self.state = new_state;
        self.token_index += skip;
        self.component_start = self.token_index;
        self.token_increment = 0;
    }

    fn parse(mut self, vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<PatternInit, JsError> {
        while self.token_index < self.tokens.len() {
            self.token_increment = 1;
            let kind = self.safe_token(self.token_index).kind;
            if kind == TokKind::End {
                if self.state == CState::Init {
                    self.rewind();
                    if self.is_hash_prefix() {
                        self.change_state(CState::Hash, 1);
                    } else if self.is_search_prefix() {
                        self.change_state(CState::Search, 1);
                    } else {
                        self.change_state(CState::Pathname, 0);
                    }
                    self.token_index += self.token_increment;
                    continue;
                }
                if self.state == CState::Authority {
                    self.rewind();
                    self.state = CState::Hostname;
                    self.token_index += self.token_increment;
                    continue;
                }
                self.change_state(CState::Done, 0);
                break;
            }
            if self.is_group_open() {
                self.group_depth += 1;
                self.token_index += self.token_increment;
                continue;
            }
            if self.group_depth > 0 {
                if self.is_group_close() {
                    self.group_depth -= 1;
                } else {
                    self.token_index += self.token_increment;
                    continue;
                }
            }
            match self.state {
                CState::Init => {
                    if self.is_protocol_suffix() {
                        self.rewind();
                        self.state = CState::Protocol;
                    }
                }
                CState::Protocol => {
                    if self.is_protocol_suffix() {
                        let protocol_string = self.make_component_string();
                        let protocol_component = compile_component(
                            vm,
                            host,
                            &protocol_string,
                            ComponentKind::Protocol,
                            Options::DEFAULT,
                        )?;
                        let special =
                            protocol_matches_special(vm, host, &protocol_component.source)?;
                        self.protocol_special = special;
                        let mut next_state = CState::Pathname;
                        let mut skip = 1;
                        if self.next_is_authority_slashes() {
                            next_state = CState::Authority;
                            skip = 3;
                        } else if special {
                            next_state = CState::Authority;
                        }
                        self.change_state(next_state, skip);
                    }
                }
                CState::Authority => {
                    if self.is_identity_terminator() {
                        self.rewind();
                        self.state = CState::Username;
                    } else if self.is_pathname_start()
                        || self.is_search_prefix()
                        || self.is_hash_prefix()
                    {
                        self.rewind();
                        self.state = CState::Hostname;
                    }
                }
                CState::Username => {
                    if self.is_password_prefix() {
                        self.change_state(CState::Password, 1);
                    } else if self.is_identity_terminator() {
                        self.change_state(CState::Hostname, 1);
                    }
                }
                CState::Password => {
                    if self.is_identity_terminator() {
                        self.change_state(CState::Hostname, 1);
                    }
                }
                CState::Hostname => {
                    if self.is_ipv6_open() {
                        self.hostname_ipv6_depth += 1;
                    } else if self.is_ipv6_close() {
                        self.hostname_ipv6_depth = self.hostname_ipv6_depth.saturating_sub(1);
                    } else if self.is_password_prefix() && self.hostname_ipv6_depth == 0 {
                        self.change_state(CState::Port, 1);
                    } else if self.is_pathname_start() {
                        self.change_state(CState::Pathname, 0);
                    } else if self.is_search_prefix() {
                        self.change_state(CState::Search, 1);
                    } else if self.is_hash_prefix() {
                        self.change_state(CState::Hash, 1);
                    }
                }
                CState::Port => {
                    if self.is_pathname_start() {
                        self.change_state(CState::Pathname, 0);
                    } else if self.is_search_prefix() {
                        self.change_state(CState::Search, 1);
                    } else if self.is_hash_prefix() {
                        self.change_state(CState::Hash, 1);
                    }
                }
                CState::Pathname => {
                    if self.is_search_prefix() {
                        self.change_state(CState::Search, 1);
                    } else if self.is_hash_prefix() {
                        self.change_state(CState::Hash, 1);
                    }
                }
                CState::Search => {
                    if self.is_hash_prefix() {
                        self.change_state(CState::Hash, 1);
                    }
                }
                CState::Hash | CState::Done => {}
            }
            self.token_index += self.token_increment;
        }
        if self.result.hostname.is_some() && self.result.port.is_none() {
            self.result.port = Some(String::new());
        }
        Ok(self.result)
    }
}

fn parse_constructor_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    input: &str,
) -> Result<PatternInit, JsError> {
    let tokens = tokenize(input, false)?;
    ConstructorParser {
        input,
        tokens,
        token_index: 0,
        result: PatternInit::default(),
        state: CState::Init,
        component_start: 0,
        token_increment: 0,
        group_depth: 0,
        hostname_ipv6_depth: 0,
        protocol_special: false,
    }
    .parse(vm, host)
}

fn hostname_is_ipv6_pattern(input: &str) -> bool {
    let bytes = input.as_bytes();
    if bytes.len() < 2 {
        return false;
    }
    bytes[0] == b'[' || (matches!(bytes[0], b'{' | b'\\') && bytes[1] == b'[')
}

fn urlpattern_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let input_val = arg(args, 0);
    let second = arg(args, 1);
    let third = arg(args, 2);
    let mut options_val = Value::UNDEFINED;
    let mut base_arg: Option<String> = None;
    let input_is_dict = input_val.is_object() || input_val.is_undefined() || input_val.is_null();
    let init;
    if input_is_dict {
        if args.len() > 2 && !third.is_undefined() {
            return Err(type_error("Invalid arguments"));
        }
        if second.is_object() {
            options_val = second;
        } else if !second.is_undefined() && !second.is_null() {
            return Err(type_error("Invalid arguments"));
        }
        init = read_pattern_init(vm, host, input_val)?;
    } else {
        if second.is_object() {
            options_val = second;
            if !third.is_undefined() {
                return Err(type_error("Invalid arguments"));
            }
        } else if !second.is_string() && !second.is_undefined() && !second.is_null() {
            return Err(type_error("Invalid arguments"));
        } else if second.is_string() {
            base_arg = Some(value_to_string(vm, host, second)?);
            if !third.is_undefined() {
                if third.is_object() {
                    options_val = third;
                } else {
                    return Err(type_error("Invalid arguments"));
                }
            }
        } else if !third.is_undefined() {
            if third.is_object() {
                options_val = third;
            } else {
                return Err(type_error("Invalid arguments"));
            }
        }
        let input_str = value_to_string(vm, host, input_val)?;
        let mut parsed = parse_constructor_string(vm, host, &input_str)?;
        if base_arg.is_none() && parsed.protocol.is_none() {
            return Err(type_error("Invalid URLPattern"));
        }
        if let Some(base) = base_arg {
            parsed.base_url = Some(base);
        }
        init = parsed;
    }
    let ignore_case = if options_val.is_object() {
        let value = get_prop_named(vm, host, options_val, "ignoreCase")?;
        !value.is_undefined() && to_bool(vm, value)
    } else {
        false
    };
    let mut processed = process_url_pattern_init(&init, MatchKind::Pattern, None)?;
    processed.fill_missing_defaults();
    let protocol_string = processed.get("protocol");
    if matches!(
        protocol_string.as_str(),
        "ftp" | "http" | "https" | "ws" | "wss"
    ) {
        let port = processed.get("port");
        if !port.is_empty()
            && port.chars().all(|c| c.is_ascii_digit())
            && default_port_for_scheme(&protocol_string) == Some(port.as_str())
        {
            processed.port = Some(String::new());
        }
    }
    let protocol_comp = compile_component(
        vm,
        host,
        &processed.get("protocol"),
        ComponentKind::Protocol,
        Options::DEFAULT,
    )?;
    let mut protocol_special = false;
    for scheme in SPECIAL_SCHEMES {
        if regexp_matches(vm, host, &protocol_comp.source, false, scheme)? {
            protocol_special = true;
            break;
        }
    }
    let username_comp = compile_component(
        vm,
        host,
        &processed.get("username"),
        ComponentKind::Username,
        Options::DEFAULT,
    )?;
    let password_comp = compile_component(
        vm,
        host,
        &processed.get("password"),
        ComponentKind::Password,
        Options::DEFAULT,
    )?;
    let hostname_input = processed.get("hostname");
    let hostname_kind = if hostname_is_ipv6_pattern(&hostname_input) {
        ComponentKind::Ipv6Hostname
    } else {
        ComponentKind::Hostname
    };
    let hostname_comp =
        compile_component(vm, host, &hostname_input, hostname_kind, Options::HOSTNAME)?;
    let port_comp = compile_component(
        vm,
        host,
        &processed.get("port"),
        ComponentKind::Port,
        Options::DEFAULT,
    )?;
    let pathname_kind = if protocol_special {
        ComponentKind::Pathname
    } else {
        ComponentKind::OpaquePathname
    };
    let pathname_options = if protocol_special {
        Options {
            delimiter: "/",
            prefix: "/",
            ignore_case,
        }
    } else {
        Options {
            delimiter: "",
            prefix: "",
            ignore_case,
        }
    };
    let pathname_comp = compile_component(
        vm,
        host,
        &processed.get("pathname"),
        pathname_kind,
        pathname_options,
    )?;
    let compile_options = Options {
        delimiter: "",
        prefix: "",
        ignore_case,
    };
    let search_comp = compile_component(
        vm,
        host,
        &processed.get("search"),
        ComponentKind::Search,
        compile_options,
    )?;
    let hash_comp = compile_component(
        vm,
        host,
        &processed.get("hash"),
        ComponentKind::Hash,
        compile_options,
    )?;
    let components = [
        protocol_comp,
        username_comp,
        password_comp,
        hostname_comp,
        port_comp,
        pathname_comp,
        search_comp,
        hash_comp,
    ];
    let mut pattern_vals = Vec::with_capacity(8);
    let mut source_vals = Vec::with_capacity(8);
    let mut name_arrays = Vec::with_capacity(8);
    let mut flag_vals = Vec::with_capacity(8);
    let mut has_regexp = false;
    for (index, component) in components.iter().enumerate() {
        pattern_vals.push(str_value(vm, &component.pattern));
        source_vals.push(str_value(vm, &component.source));
        let names: Vec<Value> = component
            .names
            .iter()
            .map(|name| str_value(vm, name))
            .collect();
        name_arrays.push(make_js_array(vm, host, &names, None));
        let flag = index >= 5 && ignore_case;
        flag_vals.push(bool_val(flag));
        has_regexp |= component.has_regexp;
    }
    let patterns_array = make_js_array(vm, host, &pattern_vals, None);
    let sources_array = make_js_array(vm, host, &source_vals, None);
    let names_array = make_js_array(vm, host, &name_arrays, None);
    let flags_array = make_js_array(vm, host, &flag_vals, None);
    let proto = proto_of_global(vm, host, "URLPattern")?
        .ok_or_else(|| type_error("URLPattern is unavailable"))?;
    let obj = new_object_with_proto(vm, Some(proto));
    define_hidden(vm, host, obj, "__ks_wp", patterns_array);
    define_hidden(vm, host, obj, "__ks_wr", sources_array);
    define_hidden(vm, host, obj, "__ks_wn", names_array);
    define_hidden(vm, host, obj, "__ks_wf", flags_array);
    define_hidden(vm, host, obj, "__ks_wh", bool_val(has_regexp));
    Ok(Value::from_object(obj))
}

fn urlpattern_match(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    args: &[Value],
) -> Result<Option<ObjectId>, JsError> {
    let input_val = arg(args, 0);
    let base_arg = arg(args, 1);
    let has_base = !base_arg.is_undefined();
    let mut inputs_vals: Vec<Value> = Vec::new();
    let fields;
    if input_val.is_object() {
        if has_base {
            return Err(type_error("baseURL cannot be given with an object input"));
        }
        inputs_vals.push(input_val);
        let dict = read_pattern_init(vm, host, input_val)?;
        match process_url_pattern_init(&dict, MatchKind::Url, Some(Fields::empty_strings())) {
            Ok(result) => fields = result,
            Err(_) => return Ok(None),
        }
    } else if input_val.is_undefined() || input_val.is_null() {
        if has_base {
            return Err(type_error("baseURL cannot be given with an object input"));
        }
        let empty = new_object_with_proto(vm, vm.intrinsics.object_proto);
        inputs_vals.push(Value::from_object(empty));
        match process_url_pattern_init(
            &PatternInit::default(),
            MatchKind::Url,
            Some(Fields::empty_strings()),
        ) {
            Ok(result) => fields = result,
            Err(_) => return Ok(None),
        }
    } else {
        let input_str = value_to_string(vm, host, input_val)?;
        inputs_vals.push(if input_val.is_string() {
            input_val
        } else {
            str_value(vm, &input_str)
        });
        let url = if has_base {
            let base_str = value_to_string(vm, host, base_arg)?;
            let Ok(base) = Url::parse(&base_str) else {
                return Ok(None);
            };
            inputs_vals.push(str_value(vm, &base_str));
            match base.join(&input_str) {
                Ok(url) => url,
                Err(_) => return Ok(None),
            }
        } else {
            match Url::parse(&input_str) {
                Ok(url) => url,
                Err(_) => return Ok(None),
            }
        };
        fields = fields_from_url(&url);
    }
    let patterns_array = get_hidden(vm, host, obj, "__ks_wp")?;
    let sources_array = get_hidden(vm, host, obj, "__ks_wr")?;
    let names_array = get_hidden(vm, host, obj, "__ks_wn")?;
    let flags_array = get_hidden(vm, host, obj, "__ks_wf")?;
    let _ = patterns_array;
    let mut component_vals = Vec::with_capacity(8);
    for (i, comp_name) in COMPONENT_NAMES.iter().enumerate() {
        let source_val = get_element(vm, host, sources_array, Value::from_i32(i as i32))?;
        let source = value_to_string(vm, host, source_val)?;
        let flag_val = get_element(vm, host, flags_array, Value::from_i32(i as i32))?;
        let ignore_case = to_bool(vm, flag_val);
        let regexp = new_regexp_obj(vm, host, &source, ignore_case)?;
        let exec_fn = get_prop_named(vm, host, regexp, "exec")?;
        let input_string = fields.get(comp_name);
        let component_input = str_value(vm, &input_string);
        let exec_result = vm.call_value(exec_fn, regexp, &[component_input], host)?;
        if exec_result.is_null() || exec_result.is_undefined() {
            return Ok(None);
        }
        let names_val = get_element(vm, host, names_array, Value::from_i32(i as i32))?;
        let name_count = array_len(vm, host, names_val);
        let groups_obj = new_object_with_proto(vm, vm.intrinsics.object_proto);
        for j in 0..name_count {
            let name_val = get_element(vm, host, names_val, Value::from_i32(j as i32))?;
            let name = value_to_string(vm, host, name_val)?;
            let capture = get_element(vm, host, exec_result, Value::from_i32((j + 1) as i32))?;
            install_data(vm, host, groups_obj, &name, capture, true, true, true);
        }
        let component_obj = new_object_with_proto(vm, vm.intrinsics.object_proto);
        install_data(
            vm,
            host,
            component_obj,
            "input",
            component_input,
            true,
            true,
            true,
        );
        install_data(
            vm,
            host,
            component_obj,
            "groups",
            Value::from_object(groups_obj),
            true,
            true,
            true,
        );
        component_vals.push(Value::from_object(component_obj));
    }
    let result = new_object_with_proto(vm, vm.intrinsics.object_proto);
    let inputs_array = make_js_array(vm, host, &inputs_vals, None);
    install_data(vm, host, result, "inputs", inputs_array, true, true, true);
    for (index, name) in COMPONENT_NAMES.iter().enumerate() {
        install_data(
            vm,
            host,
            result,
            name,
            component_vals[index],
            true,
            true,
            true,
        );
    }
    Ok(Some(result))
}

fn urlpattern_test(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let matched = urlpattern_match(vm, host, obj, args)?;
    Ok(bool_val(matched.is_some()))
}

fn urlpattern_exec(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    match urlpattern_match(vm, host, obj, args)? {
        Some(result) => Ok(Value::from_object(result)),
        None => Ok(Value::NULL),
    }
}

fn urlpattern_component_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let patterns = get_hidden(vm, host, obj, "__ks_wp")?;
    let value = get_element(vm, host, patterns, Value::from_i32(magic as i32))?;
    if value.is_string() {
        Ok(value)
    } else {
        Ok(str_value(vm, ""))
    }
}

fn urlpattern_has_regexp_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let value = get_hidden(vm, host, obj, "__ks_wh")?;
    Ok(bool_val(to_bool(vm, value)))
}

pub(super) fn install_url_pattern(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    let _ctor = install_ctor(vm, host, "URLPattern", proto, urlpattern_ctor);
    install_method(vm, host, proto, "test", urlpattern_test);
    install_method(vm, host, proto, "exec", urlpattern_exec);
    for (index, name) in COMPONENT_NAMES.iter().enumerate() {
        let atom = vm.intern(&format!("get {name}"));
        let getter = vm.register_magic_native(atom, urlpattern_component_get, index as u16);
        let key = intern_js_str(vm, name);
        let desc = PropDesc {
            value: None,
            writable: None,
            get: Some(getter),
            set: None,
            enumerable: Some(true),
            configurable: Some(true),
        };
        let _ = define_own_property(vm, host, Value::from_object(proto), key, &desc);
    }
    let regexp_atom = vm.intern("get hasRegExpGroups");
    let regexp_getter = vm.register_native(regexp_atom, urlpattern_has_regexp_get);
    let regexp_key = intern_js_str(vm, "hasRegExpGroups");
    let regexp_desc = PropDesc {
        value: None,
        writable: None,
        get: Some(regexp_getter),
        set: None,
        enumerable: Some(true),
        configurable: Some(true),
    };
    let _ = define_own_property(
        vm,
        host,
        Value::from_object(proto),
        regexp_key,
        &regexp_desc,
    );
    let tag = str_value(vm, "URLPattern");
    install_symbol_data(vm, host, proto, "toStringTag", tag);
}
