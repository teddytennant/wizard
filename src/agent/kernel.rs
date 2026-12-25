//! Generated from lab/lab/core.py by lab/codegen. Do not edit: change core.py and generate it again.
//!
//! A log of events in, what to do next out, with no IO, clock or async. Every action is the same bytes as
//! core.py's; how it gets there is its own affair. `lab/codegen/check.py` holds it to that, and `cargo test`
//! does on the cases in tests/fixtures/kernel.jsonl.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::LazyLock;

use anyhow::{Context, Result, anyhow, bail};
use sha2::{Digest, Sha256};

/// A JSON value as Python holds one: integers keep every digit, and an object
/// keeps the order its keys arrived in.
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    /// The digits, as `str(int)` spells them.
    Int(String),
    Float(f64),
    Str(String),
    List(Vec<Json>),
    Map(Map),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Map(pub Vec<(String, Json)>);

impl Map {
    pub fn get(&self, key: &str) -> Option<&Json> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Json> {
        self.0.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// As on a `dict`: a key already there keeps its place.
    pub fn insert(&mut self, key: impl Into<String>, value: impl Into<Json>) {
        let key = key.into();
        let value = value.into();
        match self.get_mut(&key) {
            Some(old) => *old = value,
            None => self.0.push((key, value)),
        }
    }
}

impl<const N: usize> From<[(&str, Json); N]> for Json {
    fn from(pairs: [(&str, Json); N]) -> Self {
        Json::Map(Map(pairs.map(|(k, v)| (k.to_string(), v)).into()))
    }
}

impl From<&str> for Json {
    fn from(s: &str) -> Self {
        Json::Str(s.to_string())
    }
}

impl From<String> for Json {
    fn from(s: String) -> Self {
        Json::Str(s)
    }
}

impl From<bool> for Json {
    fn from(b: bool) -> Self {
        Json::Bool(b)
    }
}

impl From<f64> for Json {
    fn from(f: f64) -> Self {
        Json::Float(f)
    }
}

impl From<u64> for Json {
    fn from(n: u64) -> Self {
        Json::Int(n.to_string())
    }
}

impl From<i128> for Json {
    fn from(n: i128) -> Self {
        Json::Int(n.to_string())
    }
}

impl From<Vec<Json>> for Json {
    fn from(list: Vec<Json>) -> Self {
        Json::List(list)
    }
}

impl<T: Into<Json>> From<Option<T>> for Json {
    fn from(value: Option<T>) -> Self {
        value.map_or(Json::Null, Into::into)
    }
}

/// Deepest nesting read; Python gives up at about its recursion limit too.
const DEPTH: usize = 500;

impl Json {
    /// `json.loads`, `NaN` and `Infinity` included. A lone surrogate, which
    /// Python would keep and then fail to hash, is refused.
    pub fn parse(text: &str) -> Result<Json> {
        let mut parser = Parser {
            text,
            at: 0,
            scratch: Vec::new(),
            items: Vec::with_capacity(64),
            entries: Vec::with_capacity(64),
        };
        let value = parser.value(0)?;
        parser.space();
        if parser.at < text.len() {
            bail!("extra data at byte {}", parser.at);
        }
        Ok(value)
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_map(&self) -> Option<&Map> {
        match self {
            Json::Map(m) => Some(m),
            _ => None,
        }
    }

    pub fn as_list(&self) -> Option<&[Json]> {
        match self {
            Json::List(l) => Some(l),
            _ => None,
        }
    }

    /// An integer, one past `i128` held at the end it went past.
    pub fn as_int(&self) -> Option<i128> {
        match self {
            Json::Int(digits) => Some(digits.parse().unwrap_or(if digits.starts_with('-') {
                i128::MIN
            } else {
                i128::MAX
            })),
            _ => None,
        }
    }

    /// Python's truth test.
    pub fn truthy(&self) -> bool {
        match self {
            Json::Null => false,
            Json::Bool(b) => *b,
            Json::Int(digits) => digits != "0",
            Json::Float(f) => *f != 0.0,
            Json::Str(s) => !s.is_empty(),
            Json::List(l) => !l.is_empty(),
            Json::Map(m) => !m.0.is_empty(),
        }
    }

    /// The name Python gives the type.
    fn kind(&self) -> &'static str {
        match self {
            Json::Null => "NoneType",
            Json::Bool(_) => "bool",
            Json::Int(_) => "int",
            Json::Float(_) => "float",
            Json::Str(_) => "str",
            Json::List(_) => "list",
            Json::Map(_) => "dict",
        }
    }

    /// `self[key]`
    pub fn at(&self, key: &str) -> Result<&Json> {
        self.as_map()
            .and_then(|map| map.get(key))
            .with_context(|| format!("no '{key}' in {}", self.kind()))
    }

    pub fn str_at(&self, key: &str) -> Result<&str> {
        self.at(key)?
            .as_str()
            .with_context(|| format!("'{key}' should be text"))
    }

    pub fn int_at(&self, key: &str) -> Result<i128> {
        self.at(key)?
            .as_int()
            .with_context(|| format!("'{key}' should be an integer"))
    }

    pub fn list_at(&self, key: &str) -> Result<&[Json]> {
        self.at(key)?
            .as_list()
            .with_context(|| format!("'{key}' should be a list"))
    }

    fn write(&self, out: &mut String) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(true) => out.push_str("true"),
            Json::Bool(false) => out.push_str("false"),
            Json::Int(digits) => out.push_str(digits),
            Json::Float(f) => float_repr(*f, out),
            Json::Str(s) => quote(s, out),
            Json::List(list) => {
                out.push('[');
                for (i, value) in list.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    value.write(out);
                }
                out.push(']');
            }
            Json::Map(map) => {
                out.push('{');
                let mut first = true;
                in_order(map, |key, value| {
                    if !first {
                        out.push(',');
                    }
                    first = false;
                    write_key(key, out);
                    value.write(out);
                });
                out.push('}');
            }
        }
    }

    /// About how long `canonical` is, so it is written without growing.
    fn size(&self) -> usize {
        match self {
            Json::Null | Json::Bool(_) => 6,
            Json::Int(digits) => digits.len() + 1,
            Json::Float(_) => 24,
            Json::Str(s) => s.len() + s.len() / 8 + 8,
            Json::List(list) => list.iter().map(Json::size).sum::<usize>() + 2,
            Json::Map(map) => {
                map.0
                    .iter()
                    .map(|(k, v)| k.len() + 4 + v.size())
                    .sum::<usize>()
                    + 2
            }
        }
    }
}

/// The entries of a map by key. UTF-8 byte order is code point order.
fn in_order<'a>(map: &'a Map, mut each: impl FnMut(&'a str, &'a Json)) {
    let entries = &map.0;
    if entries.windows(2).all(|w| w[0].0 <= w[1].0) {
        for (key, value) in entries {
            each(key, value);
        }
    } else if entries.len() <= 24 {
        let mut order = [0u8; 24];
        for i in 0..entries.len() {
            let mut at = i;
            while at > 0 && entries[usize::from(order[at - 1])].0 > entries[i].0 {
                order[at] = order[at - 1];
                at -= 1;
            }
            order[at] = i as u8;
        }
        for &i in &order[..entries.len()] {
            let (key, value) = &entries[usize::from(i)];
            each(key, value);
        }
    } else {
        let mut sorted: Vec<_> = entries.iter().collect();
        sorted.sort_by(|a, b| a.0.cmp(&b.0));
        for (key, value) in sorted {
            each(key, value);
        }
    }
}

const ONES: u64 = 0x0101_0101_0101_0101;
const HIGH: u64 = 0x8080_8080_8080_8080;

/// The high bit of every byte that is a quote, a backslash or a control character.
#[inline(always)]
fn special(x: u64) -> u64 {
    let quote = x ^ (ONES * b'"' as u64);
    let slash = x ^ (ONES * b'\\' as u64);
    !((((quote & !HIGH) + !HIGH) | quote)
        & (((slash & !HIGH) + !HIGH) | slash)
        & (((x & !HIGH) + ONES * 0x60) | x))
        & HIGH
}

/// Where the next such byte is from `at` on, or the length.
#[inline(always)]
fn next_special(bytes: &[u8], mut at: usize) -> usize {
    while let Some(chunk) = bytes.get(at..).and_then(<[u8]>::first_chunk::<8>) {
        let mask = special(u64::from_le_bytes(*chunk));
        if mask != 0 {
            return at + (mask.trailing_zeros() / 8) as usize;
        }
        at += 8;
    }
    while at < bytes.len() {
        let b = bytes[at];
        if b < 0x20 || b == b'"' || b == b'\\' {
            break;
        }
        at += 1;
    }
    at
}

struct Parser<'a> {
    text: &'a str,
    at: usize,
    scratch: Vec<u8>,
    /// What the lists and maps still open have so far, so each is allocated once, at its size.
    items: Vec<Json>,
    entries: Vec<(String, Json)>,
}

impl Parser<'_> {
    fn rest(&self) -> &[u8] {
        &self.text.as_bytes()[self.at..]
    }

    fn space(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.rest().first() {
            self.at += 1;
        }
    }

    fn eat(&mut self, word: &str) -> bool {
        let found = self.rest().starts_with(word.as_bytes());
        if found {
            self.at += word.len();
        }
        found
    }

    fn bad<T>(&self, what: &str) -> Result<T> {
        Err(anyhow!("{what} at byte {}", self.at))
    }

    fn value(&mut self, depth: usize) -> Result<Json> {
        if depth > DEPTH {
            return self.bad("too deeply nested");
        }
        self.space();
        match self.rest().first().copied() {
            Some(b'"') => Ok(Json::Str(self.string()?)),
            Some(b'[') => {
                self.at += 1;
                let mark = self.items.len();
                self.space();
                while !self.eat("]") {
                    if self.items.len() > mark && !self.eat(",") {
                        return self.bad("expected ',' or ']'");
                    }
                    let item = self.value(depth + 1)?;
                    self.items.push(item);
                    self.space();
                }
                Ok(Json::List(self.items.split_off(mark)))
            }
            Some(b'{') => {
                self.at += 1;
                let mark = self.entries.len();
                // Where each key is, so a big object is not read in the square of its size.
                let mut seen: Option<HashMap<String, usize>> = None;
                self.space();
                while !self.eat("}") {
                    if self.entries.len() > mark && !self.eat(",") {
                        return self.bad("expected ',' or '}'");
                    }
                    self.space();
                    if self.rest().first() != Some(&b'"') {
                        return self.bad("expected a key");
                    }
                    let key = self.string()?;
                    self.space();
                    if !self.eat(":") {
                        return self.bad("expected ':'");
                    }
                    let value = self.value(depth + 1)?;
                    let found = match &seen {
                        Some(seen) => seen.get(&key).copied(),
                        None => self.entries[mark..].iter().position(|(k, _)| *k == key),
                    };
                    match found {
                        Some(i) => self.entries[mark + i].1 = value,
                        None => {
                            let count = self.entries.len() - mark;
                            if count == 16 {
                                let keys = self.entries[mark..].iter().enumerate();
                                seen = Some(keys.map(|(i, (k, _))| (k.clone(), i)).collect());
                            }
                            if let Some(seen) = &mut seen {
                                seen.insert(key.clone(), count);
                            }
                            self.entries.push((key, value));
                        }
                    }
                    self.space();
                }
                Ok(Json::Map(Map(self.entries.split_off(mark))))
            }
            Some(b'n') if self.eat("null") => Ok(Json::Null),
            Some(b't') if self.eat("true") => Ok(Json::Bool(true)),
            Some(b'f') if self.eat("false") => Ok(Json::Bool(false)),
            Some(b'N') if self.eat("NaN") => Ok(Json::Float(f64::NAN)),
            Some(b'I') if self.eat("Infinity") => Ok(Json::Float(f64::INFINITY)),
            Some(b'-') if self.eat("-Infinity") => Ok(Json::Float(f64::NEG_INFINITY)),
            _ => self.number(),
        }
    }

    fn digits(&mut self) -> usize {
        let n = self
            .rest()
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        self.at += n;
        n
    }

    fn number(&mut self) -> Result<Json> {
        let start = self.at;
        self.eat("-");
        if !self.eat("0") && self.digits() == 0 {
            return self.bad("expected a value");
        }
        let mut float = false;
        if self.rest().first() == Some(&b'.') && self.rest().get(1).is_some_and(u8::is_ascii_digit)
        {
            self.at += 1;
            self.digits();
            float = true;
        }
        if let Some(b'e' | b'E') = self.rest().first() {
            let mark = self.at;
            self.at += 1;
            if let Some(b'+' | b'-') = self.rest().first() {
                self.at += 1;
            }
            if self.digits() == 0 {
                self.at = mark;
            } else {
                float = true;
            }
        }
        let word = &self.text[start..self.at];
        Ok(if float {
            Json::Float(word.parse().context("a number")?)
        } else if word == "-0" {
            Json::Int("0".to_string())
        } else {
            Json::Int(word.to_string())
        })
    }

    fn string(&mut self) -> Result<String> {
        self.at += 1;
        let text = self.text;
        let bytes = text.as_bytes();
        let start = self.at;
        self.at = next_special(bytes, start);
        if bytes.get(self.at) == Some(&b'"') {
            self.at += 1;
            return Ok(text[start..self.at - 1].to_owned());
        }
        self.unescape(start)
    }

    /// The rest of a string that has escapes, from the first one at `at`. It is put together in
    /// `scratch` with copies of a fixed width, and looked over once at the end.
    fn unescape(&mut self, start: usize) -> Result<String> {
        let text = self.text;
        let bytes = text.as_bytes();
        let mut out = std::mem::take(&mut self.scratch);
        let mut n = self.at - start;
        if out.len() < n + 256 {
            out.resize((n + 256).next_power_of_two(), 0);
        }
        out[..n].copy_from_slice(&bytes[start..self.at]);
        // The next chunk of the input, and how much of it the escape before has taken.
        let mut base = self.at;
        let mut skip = 0;
        loop {
            let padded;
            let window: &[u8; 128] = match bytes.get(base..).and_then(<[u8]>::first_chunk::<128>) {
                Some(window) => window,
                None => {
                    let rest = bytes.get(base..).unwrap_or_default();
                    let mut filled = [0u8; 128];
                    filled[..rest.len()].copy_from_slice(rest);
                    padded = filled;
                    &padded
                }
            };
            let chunk: &[u8; 64] = window.first_chunk().context("a chunk")?;
            if out.len() < n + 256 {
                out.resize(out.len() * 2, 0);
            }
            let room: &mut [u8; 192] = out
                .get_mut(n..)
                .and_then(<[u8]>::first_chunk_mut)
                .context("room")?;
            let mut mask = mask64(chunk) & (u64::MAX << skip);
            put64(room, 0, window, skip);
            // What byte 0 of the chunk would be at in `room`, were it copied: it only goes down.
            let mut shift = skip;
            let mut taken = 64;
            let mut slow = None;
            while mask != 0 {
                let i = mask.trailing_zeros() as usize & 63;
                mask &= mask - 1;
                let simple = UNSPELT[usize::from(window[(i + 1) & 127])];
                if window[i] != b'\\' || simple == 0 {
                    slow = Some(i);
                    break;
                }
                let d = (i - shift) & 127;
                room[d] = simple;
                put64(room, d + 1, window, i + 2);
                shift += 1;
                // The second byte of the pair is not another one.
                mask &= !(2u64 << i);
                if i == 63 {
                    taken = 65;
                }
            }
            match slow {
                None => {
                    n += taken - shift;
                    skip = taken - 64;
                    base += 64;
                }
                Some(i) => {
                    n += i - shift;
                    self.at = base + i;
                    match bytes.get(self.at) {
                        None => bail!("a string with no end"),
                        Some(b'"') => {
                            self.at += 1;
                            let owned = std::str::from_utf8(&out[..n]).map(str::to_owned);
                            self.scratch = out;
                            return Ok(owned?);
                        }
                        Some(_) => {
                            let c = self.escape()?;
                            n += c.encode_utf8(&mut out[n..n + 4]).len();
                        }
                    }
                    base = self.at;
                    skip = 0;
                }
            }
        }
    }

    /// The escape at `at`, or the control character that has no business there.
    fn escape(&mut self) -> Result<char> {
        let backslash = self.rest().first() == Some(&b'\\');
        self.at += 1;
        if !backslash {
            return self.bad("a control character in a string");
        }
        let escape = *self.rest().first().context("a string with no end")?;
        self.at += 1;
        Ok(match escape {
            b'n' => '\n',
            b'"' => '"',
            b'\\' => '\\',
            b'/' => '/',
            b'b' => '\u{8}',
            b'f' => '\u{c}',
            b'r' => '\r',
            b't' => '\t',
            b'u' => {
                let mut code = self.hex()?;
                if (0xD800..0xDC00).contains(&code) && self.eat("\\u") {
                    let low = self.hex()?;
                    if !(0xDC00..0xE000).contains(&low) {
                        return self.bad("half a surrogate pair");
                    }
                    code = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                }
                match char::from_u32(code) {
                    Some(c) => c,
                    None => return self.bad("half a surrogate pair"),
                }
            }
            _ => return self.bad("unknown escape"),
        })
    }

    fn hex(&mut self) -> Result<u32> {
        let code = self
            .text
            .get(self.at..self.at + 4)
            .filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))
            .and_then(|h| u32::from_str_radix(h, 16).ok())
            .context("a bad \\u escape")?;
        self.at += 4;
        Ok(code)
    }
}

/// Sixty-four bytes of `from` to `to`, what is past the run wanted being written over later.
/// The places are in bounds; they are masked so that nothing has to be checked.
#[inline(always)]
fn put64<const N: usize>(to: &mut [u8; N], at: usize, from: &[u8; 128], start: usize) {
    let start = start.min(64);
    let at = at.min(N - 64);
    if let (Some(into), Some(chunk)) = (
        to[at..].first_chunk_mut::<64>(),
        from[start..].first_chunk::<64>(),
    ) {
        *into = *chunk;
    }
}

/// The byte a two-byte escape stands for, by its second; 0 if it is not one.
const UNSPELT: [u8; 256] = {
    let mut table = [0u8; 256];
    let pairs = [
        (b'n', b'\n'),
        (b'"', b'"'),
        (b'\\', b'\\'),
        (b'/', b'/'),
        (b'b', 8),
        (b'f', 12),
        (b'r', b'\r'),
        (b't', b'\t'),
    ];
    let mut i = 0;
    while i < pairs.len() {
        table[pairs[i].0 as usize] = pairs[i].1;
        i += 1;
    }
    table
};

/// The bits of the bytes that are a quote, a backslash or a control character.
#[inline(always)]
fn mask64(c: &[u8; 64]) -> u64 {
    let mut flags = [0u8; 64];
    for i in 0..64 {
        flags[i] = u8::from((c[i] < 0x20) | (c[i] == b'"') | (c[i] == b'\\'));
    }
    let mut mask = 0u64;
    for (k, word) in flags.as_chunks::<8>().0.iter().enumerate() {
        mask |= (u64::from_le_bytes(*word).wrapping_mul(0x0102_0408_1020_4080) >> 56) << (8 * k);
    }
    mask
}

/// What is written for each byte below 128 that needs an escape, and how long it is.
const SPELT: [([u8; 8], u8); 128] = {
    let mut table = [([0u8; 8], 0u8); 128];
    let hex = b"0123456789abcdef";
    let mut c = 0;
    while c < 32 {
        table[c] = ([b'\\', b'u', b'0', b'0', hex[c >> 4], hex[c & 15], 0, 0], 6);
        c += 1;
    }
    let short = [
        (b'\n', b'n'),
        (b'"', b'"'),
        (b'\\', b'\\'),
        (b'\r', b'r'),
        (b'\t', b't'),
        (8, b'b'),
        (12, b'f'),
    ];
    let mut i = 0;
    while i < short.len() {
        table[short[i].0 as usize] = ([b'\\', short[i].1, 0, 0, 0, 0, 0, 0], 2);
        i += 1;
    }
    table
};

#[inline(always)]
fn escape(b: u8, out: &mut String) {
    match b {
        b'\n' => out.push_str("\\n"),
        b'"' => out.push_str("\\\""),
        b'\\' => out.push_str("\\\\"),
        b'\r' => out.push_str("\\r"),
        b'\t' => out.push_str("\\t"),
        8 => out.push_str("\\b"),
        12 => out.push_str("\\f"),
        c => {
            let _ = write!(out, "\\u{:04x}", c);
        }
    }
}

/// How much of a long string is escaped at a time.
const PIECE: usize = 1024;

fn escaped_long(s: &str, out: &mut String) {
    let bytes = s.as_bytes();
    // Six bytes for one at the worst, and room to write past the end.
    const ROOM: usize = 6 * PIECE + 128;
    let mut buf = [0u8; ROOM];
    let mut from = 0;
    while from < bytes.len() {
        let mut to = bytes.len().min(from + PIECE);
        while !s.is_char_boundary(to) {
            to -= 1;
        }
        let mut n = 0;
        let mut at = from;
        while at < to {
            let left = to - at;
            let padded;
            let window: &[u8; 128] = match bytes[at..to].first_chunk::<128>() {
                Some(window) => window,
                None => {
                    let mut filled = [b' '; 128];
                    filled[..left].copy_from_slice(&bytes[at..to]);
                    padded = filled;
                    &padded
                }
            };
            let Some(chunk) = window.first_chunk::<64>() else {
                break;
            };
            let width = left.min(64);
            let mut mask = mask64(chunk);
            put64(&mut buf, n, window, 0);
            // How much longer the output is than the input, in this chunk.
            let mut more = 0;
            while mask != 0 {
                let i = mask.trailing_zeros() as usize & 63;
                mask &= mask - 1;
                let (word, len) = SPELT[usize::from(window[i] & 127)];
                let d = (n + i + more).min(ROOM - 8);
                if let Some(into) = buf[d..].first_chunk_mut::<8>() {
                    *into = word;
                }
                put64(&mut buf, d + usize::from(len), window, i + 1);
                more += usize::from(len) - 1;
            }
            n += width + more;
            at += width;
        }
        // Whole characters of `s` and ASCII, so this cannot fail.
        out.push_str(std::str::from_utf8(&buf[..n.min(ROOM)]).unwrap_or_default());
        from = to;
    }
}

fn escaped(s: &str, out: &mut String) {
    let bytes = s.as_bytes();
    // Keys and names: short, and nothing in them to escape.
    if bytes.len() < 24 && bytes.iter().all(|&b| b >= 0x20 && b != b'"' && b != b'\\') {
        return out.push_str(s);
    }
    if bytes.len() >= LONG {
        return escaped_long(s, out);
    }
    let (mut done, mut at) = (0, 0);
    while at < bytes.len() {
        let (mut mask, step) = match bytes[at..].first_chunk::<8>() {
            Some(chunk) => (special(u64::from_le_bytes(*chunk)), 8),
            None => {
                let mut last = [b' '; 8];
                last[..bytes.len() - at].copy_from_slice(&bytes[at..]);
                (special(u64::from_le_bytes(last)), bytes.len() - at)
            }
        };
        while mask != 0 {
            let i = at + (mask.trailing_zeros() / 8) as usize;
            mask &= mask - 1;
            out.push_str(&s[done..i]);
            done = i + 1;
            escape(bytes[i], out);
        }
        at += step;
    }
    out.push_str(&s[done..]);
}

/// `"key":`, for the short plain keys a log is made of.
#[inline]
fn write_key(key: &str, out: &mut String) {
    out.push('"');
    if key.len() < 24 && key.bytes().all(|b| b >= 0x20 && b != b'"' && b != b'\\') {
        out.push_str(key);
        out.push_str("\":");
    } else {
        escaped(key, out);
        out.push_str("\":");
    }
}

const LONG: usize = 160;

/// A string as `json.dumps(..., ensure_ascii=False)` writes it.
fn quote(s: &str, out: &mut String) {
    out.push('"');
    escaped(s, out);
    out.push('"');
}

/// A float being spelled, on the stack.
#[derive(Default)]
struct Small {
    bytes: [u8; 32],
    len: usize,
}

impl Small {
    fn text(&self) -> &str {
        std::str::from_utf8(&self.bytes[..self.len]).unwrap_or_default()
    }
}

impl std::fmt::Write for Small {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let end = self.len + s.len();
        let into = self.bytes.get_mut(self.len..end).ok_or(std::fmt::Error)?;
        into.copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}

/// `repr(float)`: the shortest digits that read back, with an exponent below
/// 1e-4 and from 1e16 up.
fn float_repr(f: f64, out: &mut String) {
    if f.is_nan() {
        return out.push_str("NaN");
    }
    if f.is_sign_negative() {
        out.push('-');
    }
    if f.is_infinite() {
        return out.push_str("Infinity");
    }
    if short_float(f.abs(), out) {
        return;
    }
    let mut first = Small::default();
    let _ = write!(first, "{:e}", f.abs());
    let mut short = first.text();
    // Halfway between two shortest spellings (2**-25 is), Rust rounds up and
    // Python to even. Formatting to that many digits rounds to even too. It
    // takes 15 digits for two spellings of one length to both read back.
    let digits = short.find('e').expect("`{:e}` writes an e");
    let mut second = Small::default();
    if digits > 14 {
        let _ = write!(second, "{:.*e}", digits.saturating_sub(2), f.abs());
        if second.text().parse() == Ok(f.abs()) {
            short = second.text();
        }
    }
    let (mantissa, exponent) = short.split_once('e').expect("`{:e}` writes an e");
    let exponent: i32 = exponent.parse().expect("`{:e}` writes a number");
    if !(-4..16).contains(&exponent) {
        let sign = if exponent < 0 { '-' } else { '+' };
        let _ = write!(out, "{mantissa}e{sign}{:02}", exponent.abs());
        return;
    }
    let mut joined = Small::default();
    for part in mantissa.split('.') {
        let _ = joined.write_str(part);
    }
    let digits = joined.text();
    if exponent < 0 {
        out.push_str("0.");
        out.extend(std::iter::repeat_n('0', (-exponent - 1) as usize));
        out.push_str(digits);
    } else {
        let whole = exponent as usize + 1;
        out.push_str(&digits[..whole.min(digits.len())]);
        out.extend(std::iter::repeat_n('0', whole.saturating_sub(digits.len())));
        out.push('.');
        out.push_str(digits.get(whole..).filter(|d| !d.is_empty()).unwrap_or("0"));
    }
}

/// Times, costs and the like have few decimals, and are spelt without the general machinery:
/// if `f` is a count of ten thousandths, and below 1e11 no other such count reads back as it,
/// then those digits without their trailing zeros are the shortest that do.
fn short_float(f: f64, out: &mut String) -> bool {
    if !(1e-4..1e11).contains(&f) {
        return false;
    }
    let count = (f * 1e4).round();
    if count / 1e4 != f {
        return false;
    }
    let count = count as u64;
    let mut buf = [b'0'; 32];
    let mut at = 27;
    let mut fraction = count % 10_000;
    for i in (0..4).rev() {
        buf[28 + i] = b'0' + (fraction % 10) as u8;
        fraction /= 10;
    }
    let mut end = 32;
    while end > 29 && buf[end - 1] == b'0' {
        end -= 1;
    }
    buf[at] = b'.';
    let mut whole = count / 10_000;
    loop {
        at -= 1;
        buf[at] = b'0' + (whole % 10) as u8;
        whole /= 10;
        if whole == 0 {
            break;
        }
    }
    out.push_str(std::str::from_utf8(&buf[at..end]).unwrap_or_default());
    true
}

/// Code points, which is what `len` counts.
fn len(s: &str) -> usize {
    let (chunks, rest) = s.as_bytes().as_chunks::<128>();
    let more = |b: &u8| u8::from((*b as i8) < -0x40);
    let mut not = rest.iter().map(|b| usize::from(more(b))).sum::<usize>();
    for chunk in chunks {
        not += usize::from(chunk.iter().map(more).fold(0u8, u8::wrapping_add));
    }
    s.len() - not
}

/// `str.strip()`, whose whitespace also has the four ASCII separators.
pub fn strip(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
}

/// `fnmatch.fnmatchcase`
fn fnmatchcase(name: &str, pattern: &str) -> bool {
    enum Token {
        Star,
        Any,
        One(char),
        /// Negated, and the ranges it covers; no ranges and not negated matches nothing.
        Class(bool, Vec<(char, char)>),
    }
    let pat: Vec<char> = pattern.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < pat.len() {
        let c = pat[i];
        i += 1;
        tokens.push(match c {
            '*' => Token::Star,
            '?' => Token::Any,
            '[' => {
                let mut j = i;
                if pat.get(j) == Some(&'!') {
                    j += 1;
                }
                if pat.get(j) == Some(&']') {
                    j += 1;
                }
                while j < pat.len() && pat[j] != ']' {
                    j += 1;
                }
                if j >= pat.len() {
                    Token::One('[')
                } else {
                    let (negated, ranges) = class(&pat, i, j);
                    i = j + 1;
                    Token::Class(negated, ranges)
                }
            }
            c => Token::One(c),
        });
    }

    let name: Vec<char> = name.chars().collect();
    let (mut t, mut n) = (0, 0);
    // The last star, and how much of the name it has taken.
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        let matched = match tokens.get(t) {
            Some(Token::Star) => {
                star = Some((t, n));
                t += 1;
                continue;
            }
            Some(Token::Any) => true,
            Some(Token::One(c)) => *c == name[n],
            Some(Token::Class(negated, ranges)) => {
                ranges.iter().any(|(a, b)| (*a..=*b).contains(&name[n])) != *negated
            }
            None => false,
        };
        if matched {
            t += 1;
            n += 1;
        } else if let Some((at, taken)) = star {
            star = Some((at, taken + 1));
            t = at + 1;
            n = taken + 1;
        } else {
            return false;
        }
    }
    tokens[t..].iter().all(|token| matches!(token, Token::Star))
}

/// What `fnmatch.translate` makes of `pat[i..j]`, the inside of `[...]`:
/// hyphens split it into chunks, a backwards range takes both its ends out,
/// and only then does a leading `!` negate.
fn class(pat: &[char], mut i: usize, j: usize) -> (bool, Vec<(char, char)>) {
    let mut chunks: Vec<Vec<char>> = Vec::new();
    let mut k = if pat[i] == '!' { i + 2 } else { i + 1 };
    while k < j {
        let Some(found) = pat[k..j].iter().position(|&c| c == '-') else {
            break;
        };
        k += found;
        chunks.push(pat[i..k].to_vec());
        i = k + 1;
        k += 3;
    }
    if i < j {
        chunks.push(pat[i..j].to_vec());
    } else if let Some(last) = chunks.last_mut() {
        last.push('-');
    }
    for k in (1..chunks.len()).rev() {
        if let (Some(&low), Some(&high)) = (chunks[k - 1].last(), chunks[k].first())
            && low > high
        {
            let after = chunks.remove(k);
            chunks[k - 1].pop();
            chunks[k - 1].extend_from_slice(&after[1..]);
        }
    }
    // The joined set, each character marked if it is the hyphen of a range.
    let mut set: Vec<(char, bool)> = Vec::new();
    for (n, chunk) in chunks.iter().enumerate() {
        if n > 0 {
            set.push(('-', true));
        }
        set.extend(chunk.iter().map(|&c| (c, false)));
    }
    if set.is_empty() {
        return (false, Vec::new());
    }
    let negated = set[0].0 == '!';
    let set = &set[usize::from(negated)..];
    if set.is_empty() {
        return (true, Vec::new());
    }
    let mut ranges = Vec::new();
    let mut at = 0;
    while at < set.len() {
        if set.get(at + 1).is_some_and(|c| c.1) && at + 2 < set.len() {
            ranges.push((set[at].0, set[at + 2].0));
            at += 3;
        } else {
            ranges.push((set[at].0, set[at].0));
            at += 1;
        }
    }
    (negated, ranges)
}

/// What the model is told, and every key a harness may set. The type of a
/// default is the type of its key.
static DATA: LazyLock<Json> = LazyLock::new(|| {
    Json::parse(include_str!("../../lab/lab/default.json")).expect("lab/lab/default.json")
});

static DEFAULT: LazyLock<Map> = LazyLock::new(|| {
    let system = include_str!("../../lab/lab/system.md").replace("\r\n", "\n");
    let mut default = Map::default();
    default.insert("system", system.trim_end_matches('\n'));
    for (key, value) in &map_of("harness").0 {
        default.insert(key.clone(), value.at("default").expect("a default").clone());
    }
    default
});

fn map_of(key: &str) -> &'static Map {
    DATA.at(key).ok().and_then(Json::as_map).expect("an object")
}

fn words_of(key: &str) -> &'static str {
    DATA.str_at(key).expect("text in default.json")
}

/// One spelling per value: sorted keys, no spaces, UTF-8 left alone.
pub fn canonical(value: &Json) -> String {
    let mut out = String::with_capacity(value.size());
    value.write(&mut out);
    out
}

pub fn sha(value: &Json) -> String {
    hex(Sha256::digest(canonical(value).as_bytes()).as_slice())
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from(b"0123456789abcdef"[usize::from(byte >> 4)]));
        out.push(char::from(b"0123456789abcdef"[usize::from(byte & 15)]));
    }
    out
}

/// What each pattern of `models` that matches says, the longest last and then
/// the model's own name.
fn matching<'a>(models: &'a Map, model: &'a str) -> impl Iterator<Item = &'a (String, Json)> {
    let mut patterns: Vec<_> = models.0.iter().collect();
    patterns.sort_by_key(|(p, _)| (p == model, len(p), p));
    patterns
        .into_iter()
        .filter(move |(p, _)| p == model || fnmatchcase(model, p))
        .filter_map(|(_, layer)| layer.as_map())
        .flat_map(|layer| layer.0.iter().filter(|(k, _)| k != "evidence"))
}

/// Compile a spec for one model: the defaults, what `lab search` found for the
/// model, the spec, and the spec's own `models`.
pub fn lower(spec: &Json, model: &str) -> Result<Map> {
    let spec = spec.as_map().context("a harness should be a JSON object")?;
    let shape = "`models` should be an object of objects, {PATTERN: {KEY: VALUE}}";
    let none = Map::default();
    let models = match spec.get("models") {
        Some(models) => models.as_map().context(shape)?,
        None => &none,
    };
    // All of them are looked at: a mistake shouldn't wait for the model it is about.
    if models.0.iter().any(|(_, layer)| layer.as_map().is_none()) {
        bail!(shape);
    }
    let own = spec.0.iter().filter(|(k, _)| k != "models" && k != "space");
    let given = matching(map_of("models"), model)
        .chain(own)
        .chain(matching(models, model));
    let mut flat = DEFAULT.clone();
    let keys = || {
        DEFAULT
            .0
            .iter()
            .map(|(k, _)| k.as_str())
            .collect::<Vec<_>>()
    };
    for (key, value) in given {
        let Some(default) = DEFAULT.get(key) else {
            bail!("unknown harness key '{key}' (have: {})", keys().join(", "));
        };
        if value.kind() != default.kind() {
            bail!(
                "harness key '{key}' should be {}, not {}",
                default.kind(),
                value.kind()
            );
        }
        let about = map_of("harness").get(key).and_then(Json::as_map);
        if let (Some(options), Some(given)) = (
            about
                .and_then(|about| about.get("options"))
                .and_then(Json::as_list),
            value.as_str(),
        ) && !options.iter().any(|option| option.as_str() == Some(given))
        {
            let have: Vec<_> = options
                .iter()
                .filter_map(Json::as_str)
                .map(|option| if option.is_empty() { "nothing" } else { option })
                .collect();
            bail!(
                "harness key '{key}' should be one of {}, not '{given}'",
                have.join(", ")
            );
        }
        let least = about
            .and_then(|about| about.get("least"))
            .and_then(Json::as_int);
        if let (Some(least), Some(given)) = (least, value.as_int())
            && given < least
        {
            bail!("harness key '{key}' should be at least {least}, not {given}");
        }
        flat.insert(key.clone(), value.clone());
    }
    let tools = map_of("tools");
    for tool in flat
        .get("tools")
        .and_then(Json::as_list)
        .unwrap_or_default()
    {
        if tool.as_str().and_then(|name| tools.get(name)).is_none() {
            let name = tool
                .as_str()
                .map_or_else(|| canonical(tool), str::to_string);
            let have: Vec<_> = tools.0.iter().map(|(k, _)| k.as_str()).collect();
            bail!("unknown tool '{name}' (have: {})", have.join(", "));
        }
    }
    Ok(flat)
}

/// The harness of a run without private mounts: it is not told of a /tmp of
/// its own, or of copies it can't make.
pub fn plain(harness: &mut Map) -> Result<()> {
    let system = harness.get("system").and_then(Json::as_str);
    let mut system = system.context("a system prompt")?.to_string();
    for words in DATA.list_at("private")? {
        system = system.replace(words.as_str().context("text")?, "");
    }
    harness.insert("system", system);
    Ok(())
}

pub fn tools(harness: &Map) -> Result<Vec<Json>> {
    let mut out = Vec::new();
    let number = |key: &str| {
        harness
            .get(key)
            .map(canonical)
            .with_context(|| format!("no '{key}' in the harness"))
    };
    let (timeout, max_timeout) = (number("timeout")?, number("max_timeout")?);
    for name in harness
        .get("tools")
        .and_then(Json::as_list)
        .context("no 'tools' in the harness")?
    {
        let name = name.as_str().context("a tool's name should be text")?;
        let mut tool = map_of("tools")
            .get(name)
            .and_then(Json::as_map)
            .with_context(|| format!("unknown tool '{name}'"))?
            .clone();
        if let Some(Json::Map(parameters)) = tool.get_mut("parameters")
            && let Some(Json::Map(properties)) = parameters.get_mut("properties")
        {
            for (_, prop) in &mut properties.0 {
                if let Json::Map(prop) = prop
                    && let Some(Json::Str(description)) = prop.get_mut("description")
                {
                    *description = description
                        .replace("{timeout}", &timeout)
                        .replace("{max_timeout}", &max_timeout);
                }
            }
        }
        tool.insert("name", name);
        out.push(Json::Map(tool));
    }
    Ok(out)
}

/// Whether the text blocks of a message strip to nothing; `None` if one has no text.
fn blank(message: &Json) -> Option<bool> {
    let mut blank = true;
    for block in message.list_at("content").ok()? {
        if block.str_at("type").ok()? == "text" {
            blank &= strip(block.str_at("text").ok()?).is_empty();
        }
    }
    Some(blank)
}

fn calls(message: &Json) -> Result<Vec<Json>> {
    let mut out = Vec::new();
    for block in message.list_at("content")? {
        if block.str_at("type")? == "tool_use" {
            out.push(block.clone());
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Role {
    Assistant,
    Tool,
    Other,
    /// No role, or one that is not text.
    Missing,
}

/// One block of one message, as it sits in `buf`.
#[derive(Debug, Clone)]
struct Block {
    start: usize,
    end: usize,
    /// Code points of its `canonical`.
    chars: usize,
    /// Code points of the `canonical` of all blocks before it.
    before: usize,
}

/// A block with a `tool_use_id`.
#[derive(Debug, Clone)]
struct ToolBlock {
    block: usize,
    id: String,
    /// Code points of its content, if that is text.
    content: Option<usize>,
}

/// Where the result of a call sits, so a rewrite can reach it.
#[derive(Debug, Clone)]
struct Place {
    id: String,
    block: usize,
    tool: usize,
    /// Where the content ends, from the start of the block.
    content_end: usize,
    step: i128,
    /// Code points of the content, if it is long enough to drop and was not.
    big: Option<usize>,
}

/// The parts of a request around its messages, and what they were made of.
#[derive(Debug, Clone)]
struct Frame {
    effort: Json,
    tools: Option<Json>,
    timeout: Option<Json>,
    max_timeout: Option<Json>,
    head: String,
    tail: String,
}

const CONTENT: &str = "{\"content\":";

/// What the log adds up to.
#[derive(Debug, Clone)]
pub struct State {
    pub harness: Map,
    /// `canonical` of the model.
    model: String,
    /// `canonical` of the messages, up to the end of the last block of the last one.
    buf: String,
    /// What the last message has after its blocks.
    suffix: String,
    /// `buf` has the suffix and the closing bracket on it, from here.
    closed: Option<usize>,
    /// The last message's role, how many blocks it has, and whether it says nothing.
    role: Role,
    count: usize,
    blank: Option<bool>,
    blocks: Vec<Block>,
    tool_blocks: Vec<ToolBlock>,
    /// Code points of all blocks.
    size: usize,
    /// Some id is on two blocks, or on one that is no result.
    odd: bool,
    /// Model calls so far; the reply to call n is step n.
    pub step: i128,
    /// Model calls since the user last spoke.
    turn: i128,
    /// Calls of the last reply with no result yet.
    pub pending: Vec<Json>,
    /// Why the last reply ended was for length.
    cut: bool,
    /// The `finish` text was said this turn.
    finished: bool,
    nudges: i128,
    /// Size of the last prompt and its reply.
    pub tokens: i128,
    /// Call id to result block and step, in the order first answered.
    places: Vec<Place>,
    by_id: HashMap<String, usize>,
    frame: Option<Frame>,
    /// Hashes of the request's head and of `buf` up to each offset.
    hashes: Vec<(usize, Sha256)>,
    text: String,
}

static SMALL: LazyLock<i128> =
    LazyLock::new(|| DATA.int_at("small").expect("small in default.json"));
static NUDGES: LazyLock<i128> =
    LazyLock::new(|| DATA.int_at("nudges").expect("nudges in default.json"));
static DROPPED: LazyLock<&str> = LazyLock::new(|| words_of("dropped"));
/// Code points of the `dropped` words without their numbers, and how often each number is in them.
static DROPPED_LEN: LazyLock<(usize, usize, usize)> = LazyLock::new(|| {
    let words = *DROPPED;
    (
        len(&words.replace("{size}", "").replace("{step}", "")),
        words.matches("{size}").count(),
        words.matches("{step}").count(),
    )
});

fn digits(n: i128) -> usize {
    let mut left = n.unsigned_abs();
    let mut count = 1 + usize::from(n < 0);
    while left >= 10 {
        left /= 10;
        count += 1;
    }
    count
}

fn big(content: &Json, chars: Option<usize>) -> Option<usize> {
    let content = content.as_str()?;
    let chars = chars?;
    (chars as i128 > *SMALL && !content.starts_with("[dropped")).then_some(chars)
}

fn dropped(size: usize, step: i128) -> String {
    DROPPED
        .replace("{size}", &size.to_string())
        .replace("{step}", &step.to_string())
}

impl State {
    pub fn new(harness: Map, head: &Json, log: &[Json]) -> Result<State> {
        let system = harness
            .get("system")
            .and_then(Json::as_str)
            .context("no 'system' in the harness")?
            .replace(
                "{meter}",
                if harness
                    .get("meter")
                    .context("no 'meter' in the harness")?
                    .truthy()
                {
                    words_of("metered")
                } else {
                    ""
                },
            )
            .replace("{dir}", head.str_at("dir")?);
        let model = canonical(head.at("model")?);
        let mut state = State {
            harness,
            model,
            buf: String::with_capacity(64 * 1024),
            suffix: String::new(),
            closed: None,
            role: Role::Missing,
            count: 0,
            blank: None,
            blocks: Vec::new(),
            tool_blocks: Vec::new(),
            size: 0,
            odd: false,
            step: 0,
            turn: 0,
            pending: Vec::new(),
            cut: false,
            finished: false,
            nudges: 0,
            tokens: 0,
            places: Vec::new(),
            by_id: HashMap::new(),
            frame: None,
            hashes: Vec::new(),
            text: String::new(),
        };
        state.buf.push('[');
        state.plain_message("system", &Json::Str(system));
        for event in log {
            state.add(event)?;
        }
        Ok(state)
    }

    /// Takes the closing off `buf` before it grows.
    fn open(&mut self) {
        if let Some(at) = self.closed.take() {
            self.buf.truncate(at);
        }
    }

    /// Ends the last message, if there is one.
    fn end_message(&mut self) {
        if self.buf.len() > 1 {
            self.buf.push_str(&self.suffix);
            self.buf.push(',');
        }
        self.suffix.clear();
        self.count = 0;
    }

    /// Notes the block written from `start` to the end of `buf`.
    fn block(&mut self, start: usize) {
        self.counted(start, len(&self.buf[start..]));
    }

    fn counted(&mut self, start: usize, chars: usize) {
        self.blocks.push(Block {
            start,
            end: self.buf.len(),
            chars,
            before: self.size,
        });
        self.size += chars;
        self.count += 1;
    }

    /// A message of one text block.
    fn plain_message(&mut self, role: &str, words: &Json) {
        self.end_message();
        self.buf.push_str("{\"content\":[");
        let start = self.buf.len();
        self.buf.push_str("{\"text\":");
        words.write(&mut self.buf);
        self.buf.push_str(",\"type\":\"text\"}");
        self.block(start);
        let _ = write!(self.suffix, "],\"role\":\"{role}\"}}");
        self.role = Role::Other;
        self.blank = None;
    }

    /// The message of a reply, whose `content` is a list.
    fn reply(&mut self, message: &Json) -> Result<()> {
        let map = message.as_map().context("a message should be an object")?;
        self.end_message();
        self.buf.push('{');
        // Everything up to the blocks goes to `buf`, everything after them to `suffix`.
        let mut entries: Vec<(&str, &Json)> = Vec::with_capacity(map.0.len());
        in_order(map, |key, value| entries.push((key, value)));
        let mut after = false;
        let mut suffix = std::mem::take(&mut self.suffix);
        for (i, &(key, value)) in entries.iter().enumerate() {
            let out = if after { &mut suffix } else { &mut self.buf };
            if i > 0 {
                out.push(',');
            }
            quote(key, out);
            out.push(':');
            match value {
                Json::List(content) if key == "content" && !after => {
                    out.push('[');
                    for block in content {
                        if self.count > 0 {
                            self.buf.push(',');
                        }
                        let start = self.buf.len();
                        block.write(&mut self.buf);
                        if let Some(map) = block.as_map()
                            && let Some(id) = map.get("tool_use_id").and_then(Json::as_str)
                        {
                            self.odd = true;
                            self.tool_blocks.push(ToolBlock {
                                block: self.blocks.len(),
                                id: id.to_string(),
                                content: map.get("content").and_then(Json::as_str).map(len),
                            });
                        }
                        self.block(start);
                    }
                    suffix.push(']');
                    after = true;
                }
                _ => value.write(out),
            }
        }
        suffix.push('}');
        self.suffix = suffix;
        self.role = match map.get("role").and_then(Json::as_str) {
            Some("assistant") => Role::Assistant,
            Some("tool") => Role::Tool,
            Some(_) => Role::Other,
            None => Role::Missing,
        };
        self.blank = blank(message);
        Ok(())
    }

    pub fn add(&mut self, e: &Json) -> Result<()> {
        match e.str_at("kind")? {
            "user" => {
                let words = e.at("text")?;
                self.open();
                self.plain_message("user", words);
                (self.turn, self.finished, self.nudges) = (0, false, 0);
            }
            "note" => {
                let words = e.at("text")?;
                self.open();
                self.plain_message("user", words);
                if e.at("why")?.as_str() == Some("finish") {
                    self.finished = true;
                } else {
                    self.nudges += 1;
                }
            }
            "reply" => {
                self.step += 1;
                self.turn += 1;
                self.cut = matches!(e.at("stop")?.as_str(), Some("length" | "max_tokens"));
                let usage = e.at("usage")?;
                self.tokens = usage
                    .int_at("prompt")?
                    .saturating_add(usage.int_at("output")?);
                let message = e.at("message")?;
                self.pending = calls(message)?;
                self.open();
                self.reply(message)?;
            }
            "result" => self.result(e)?,
            "rewrite" => self.apply(e)?,
            _ => {}
        }
        Ok(())
    }

    fn result(&mut self, e: &Json) -> Result<()> {
        let id = e.str_at("id")?;
        let at = self
            .pending
            .iter()
            .position(|c| c.str_at("id").ok() == Some(id))
            .with_context(|| format!("a result for '{id}', which no call is waiting for"))?;
        let call = self.pending.remove(at);
        let name = call.at("function")?.at("name")?;
        let content = e.at("text")?;
        if self.role == Role::Missing {
            bail!("no 'role' in the last message");
        }
        self.open();
        if self.role != Role::Tool {
            self.end_message();
            self.buf.push_str("{\"content\":[");
            self.suffix.push_str("],\"role\":\"tool\"}");
            self.role = Role::Tool;
        }
        if self.count > 0 {
            self.buf.push(',');
        }
        let start = self.buf.len();
        self.buf.push_str(CONTENT);
        content.write(&mut self.buf);
        let content_end = self.buf.len() - start;
        self.buf.push_str(",\"name\":");
        name.write(&mut self.buf);
        self.buf.push_str(",\"tool_use_id\":");
        quote(id, &mut self.buf);
        self.buf.push_str(",\"type\":\"tool_result\"}");
        let chars = content.as_str().map(len);
        let place = Place {
            id: id.to_string(),
            block: self.blocks.len(),
            tool: self.tool_blocks.len(),
            content_end,
            step: self.step,
            big: big(content, chars),
        };
        self.tool_blocks.push(ToolBlock {
            block: self.blocks.len(),
            id: id.to_string(),
            content: chars,
        });
        // Escapes are ASCII, so what is longer than its code points is what is longer in the
        // strings themselves.
        match (content.as_str(), chars, name.as_str()) {
            (Some(content), Some(chars), Some(name)) => {
                let extra = content.len() - chars + (name.len() - len(name)) + (id.len() - len(id));
                self.counted(start, self.buf.len() - start - extra);
            }
            _ => self.block(start),
        }
        match self.by_id.get(id) {
            Some(&old) => {
                self.odd = true;
                self.places[old] = place;
            }
            None => {
                self.by_id.insert(id.to_string(), self.places.len());
                self.places.push(place);
            }
        }
        Ok(())
    }

    /// A `rewrite` event: what is before the first block it changes stays as it is.
    fn apply(&mut self, e: &Json) -> Result<()> {
        let results = e.at("results")?.as_map().context("'results'")?;
        let mut changes = Vec::with_capacity(results.0.len());
        for (id, words) in &results.0 {
            let &place = self
                .by_id
                .get(id.as_str())
                .with_context(|| format!("a rewrite of '{id}', which has no result"))?;
            changes.push((self.places[place].block, place, words));
        }
        if changes.is_empty() {
            return Ok(());
        }
        changes.sort_unstable_by_key(|c| c.0);
        self.open();
        let first = changes[0].0;
        let from = self.blocks[first].start;
        let old = self.buf[from..].to_string();
        self.buf.truncate(from);
        while self.hashes.last().is_some_and(|h| h.0 > from) {
            self.hashes.pop();
        }
        let mut changes = changes.into_iter().peekable();
        let mut size = self.blocks[first].before;
        let mut copied = from;
        for index in first..self.blocks.len() {
            let Block {
                start,
                end,
                mut chars,
                ..
            } = self.blocks[index];
            self.buf.push_str(&old[copied - from..start - from]);
            copied = end;
            let new_start = self.buf.len();
            if let Some((_, at, words)) = changes.next_if(|c| c.0 == index) {
                let place = &mut self.places[at];
                let rest = start + place.content_end;
                self.buf.push_str(CONTENT);
                words.write(&mut self.buf);
                place.content_end = self.buf.len() - new_start;
                let counted = words.as_str().map(len);
                place.big = big(words, counted);
                self.tool_blocks[place.tool].content = counted;
                self.buf.push_str(&old[rest - from..end - from]);
                chars = len(&self.buf[new_start..]);
            } else {
                self.buf.push_str(&old[start - from..end - from]);
            }
            self.blocks[index] = Block {
                start: new_start,
                end: self.buf.len(),
                chars,
                before: size,
            };
            size += chars;
        }
        self.buf.push_str(&old[copied - from..]);
        self.size = size;
        Ok(())
    }

    fn option(&self, key: &str) -> Result<&Json> {
        self.harness
            .get(key)
            .with_context(|| format!("no '{key}' in the harness"))
    }

    fn number(&self, key: &str) -> Result<i128> {
        self.option(key)?
            .as_int()
            .with_context(|| format!("harness key '{key}' should be an integer"))
    }

    /// Whether a call with this id has had its result.
    pub fn answered(&self, id: &str) -> bool {
        self.by_id.contains_key(id)
    }

    /// Results that can be dropped, call id to what to say instead. `steps`
    /// picks them, else all but the newest.
    pub fn droppable(&self, steps: Option<&[i128]>) -> Result<Map> {
        let keep = self.number("shrink_keep")?;
        let newest = self.step.saturating_sub(keep);
        let mut out = Map::default();
        for place in &self.places {
            let old = match steps {
                Some(steps) => steps.contains(&place.step),
                None => place.step <= newest,
            };
            if let Some(size) = place.big
                && old
            {
                out.0
                    .push((place.id.clone(), Json::Str(dropped(size, place.step))));
            }
        }
        Ok(out)
    }

    /// The event that replaces `results`, with the tokens the next request can
    /// no longer read from cache.
    pub fn rewrite(&self, results: Map, why: &str) -> Result<Json> {
        let (mut before, mut saved) = (None, 0i128);
        let many: Option<HashMap<&str, &Json>> = (results.0.len() > 8).then(|| {
            results
                .0
                .iter()
                .rev()
                .map(|(k, v)| (k.as_str(), v))
                .collect()
        });
        for tool in &self.tool_blocks {
            let words = match &many {
                Some(many) => many.get(tool.id.as_str()).copied(),
                None => results.get(&tool.id),
            };
            if let Some(words) = words {
                before.get_or_insert(self.blocks[tool.block].before as i128);
                let words = words.as_str().context("a rewrite's words should be text")?;
                let content = tool.content.context("'content' should be text")?;
                saved += content as i128 - len(words) as i128;
            }
        }
        let size = self.size as i128;
        let per = self.tokens as f64 / size.max(1) as f64;
        let uncached = size - before.unwrap_or(0) - saved;
        Ok(Json::from([
            ("kind", "rewrite".into()),
            ("why", why.into()),
            ("results", Json::Map(results)),
            ("saved", ((saved as f64 * per) as i128).into()),
            ("uncached", ((uncached as f64 * per) as i128).into()),
        ]))
    }

    /// Whether dropping the old results frees a quarter of the tokens, told without making the event.
    fn worth(&self) -> Result<bool> {
        let newest = self.step.saturating_sub(self.number("shrink_keep")?);
        let (words, sizes, steps) = *DROPPED_LEN;
        let mut saved = 0i128;
        for place in &self.places {
            if let Some(size) = place.big
                && place.step <= newest
            {
                let new = words + sizes * digits(size as i128) + steps * digits(place.step);
                saved += size as i128 - new as i128;
            }
        }
        let per = self.tokens as f64 / (self.size as i128).max(1) as f64;
        Ok(((saved as f64 * per) as i128).saturating_mul(4) >= self.tokens)
    }

    /// Brings the parts of the request around the messages up to the harness.
    fn frame(&mut self) -> Result<()> {
        let effort = self
            .harness
            .get("effort")
            .context("no 'effort' in the harness")?;
        let (names, timeout, max_timeout) = (
            self.harness.get("tools"),
            self.harness.get("timeout"),
            self.harness.get("max_timeout"),
        );
        if let Some(frame) = &self.frame
            && frame.effort == *effort
            && frame.tools.as_ref() == names
            && frame.timeout.as_ref() == timeout
            && frame.max_timeout.as_ref() == max_timeout
        {
            return Ok(());
        }
        let tools = canonical(&Json::List(tools(&self.harness)?));
        let head = format!("{{\"effort\":{},\"messages\":", canonical(effort));
        let tail = format!(",\"model\":{},\"tools\":{tools}}}", self.model);
        if self.frame.as_ref().is_none_or(|f| f.head != head) {
            self.hashes.clear();
        }
        self.frame = Some(Frame {
            effort: effort.clone(),
            tools: names.cloned(),
            timeout: timeout.cloned(),
            max_timeout: max_timeout.cloned(),
            head,
            tail,
        });
        Ok(())
    }

    /// `canonical` of what to do now, a `sample` with its whole request.
    pub fn action_text(&mut self) -> Result<&str> {
        let action = self.decide()?;
        if action.get_do() != Some("sample") {
            self.text = canonical(&action);
            return Ok(&self.text);
        }
        self.frame()?;
        self.close();
        let frame = self.frame.as_ref().context("no frame")?;
        self.text = [
            "{\"do\":\"sample\",\"request\":",
            &frame.head,
            &self.buf,
            &frame.tail,
            "}",
        ]
        .concat();
        Ok(&self.text)
    }

    /// `sha` of the request a `sample` sends.
    pub fn request_sha(&mut self) -> Result<String> {
        self.frame()?;
        let frame = self.frame.as_ref().context("no frame")?;
        let stable = self.closed.unwrap_or(self.buf.len());
        let (done, mut hash) = match self.hashes.last() {
            Some((done, hash)) => (*done, hash.clone()),
            None => {
                let mut hash = Sha256::new();
                hash.update(frame.head.as_bytes());
                (0, hash)
            }
        };
        if done < stable {
            hash.update(&self.buf.as_bytes()[done..stable]);
            self.hashes.push((stable, hash.clone()));
        }
        self.text.clear();
        self.text.push_str(&self.suffix);
        self.text.push(']');
        self.text.push_str(&frame.tail);
        hash.update(self.text.as_bytes());
        Ok(hex(hash.finalize().as_slice()))
    }

    fn close(&mut self) {
        if self.closed.is_none() {
            self.closed = Some(self.buf.len());
            self.buf.push_str(&self.suffix);
            self.buf.push(']');
        }
    }

    /// `canonical` of the request's messages.
    pub fn messages_text(&mut self) -> Result<&str> {
        self.close();
        Ok(&self.buf)
    }

    /// What to do now: exec, note, rewrite, sample or end. A `sample` comes without its request.
    pub fn decide(&mut self) -> Result<Json> {
        let cut = self.cut;
        if !self.pending.is_empty() {
            let calls = Json::List(self.pending.clone());
            return Ok(if cut {
                Json::from([
                    ("do", "refuse".into()),
                    ("calls", calls),
                    ("text", words_of("refused").into()),
                ])
            } else {
                Json::from([("do", "exec".into()), ("calls", calls)])
            });
        }
        let note = |why: &str, words: Json| {
            Json::from([("do", "note".into()), ("why", why.into()), ("text", words)])
        };
        let end = |status: &str| Json::from([("do", "end".into()), ("status", status.into())]);
        if self.role == Role::Missing {
            bail!("no 'role' in the last message");
        }
        if self.role == Role::Assistant {
            let nudge = if cut {
                words_of("cut")
            } else if self.blank.context("a text block with no text")? {
                words_of("empty")
            } else {
                ""
            };
            if !nudge.is_empty() && self.nudges < *NUDGES {
                return Ok(note("nudge", nudge.into()));
            }
            let finish = self.option("finish")?;
            if finish.truthy() && !self.finished {
                return Ok(note("finish", finish.clone()));
            }
            return Ok(end(if nudge.is_empty() { "done" } else { "gave up" }));
        }
        let steps = self.number("steps")?;
        if steps != 0 && self.turn >= steps {
            return Ok(end("out of steps"));
        }
        let shrink_at = self.number("shrink_at")?;
        // With an id on two blocks the short way does not add up: then the event is made and read.
        if shrink_at != 0 && self.tokens >= shrink_at && (self.odd || self.worth()?) {
            let event = self.rewrite(self.droppable(None)?, "shrink")?;
            // Dropping a little saves nothing: the cache behind it is lost either way.
            if event.int_at("saved")?.saturating_mul(4) >= self.tokens {
                return Ok(Json::from([("do", "rewrite".into()), ("event", event)]));
            }
        }
        Ok(Json::from([("do", "sample".into())]))
    }
}

impl Json {
    fn get_do(&self) -> Option<&str> {
        self.as_map()?.get("do")?.as_str()
    }
}
