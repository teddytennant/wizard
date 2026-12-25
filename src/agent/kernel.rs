//! `lab/lab/core.py` in Rust: a log of events in, what to do next out. No IO,
//! no clock, no async.
//!
//! Read the two side by side; names and order are the same. They have to give
//! the same bytes, which `lab verify --core "wizard core"` checks on recorded
//! and made-up logs, and `tests/fixtures/kernel.jsonl` checks on `cargo test`.
//! Values are a [`Json`] of our own because Python keeps integers of any size
//! and `serde_json` does not.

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
        let mut parser = Parser { text, at: 0 };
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
                // UTF-8 byte order is code point order.
                let mut entries: Vec<_> = map.0.iter().collect();
                entries.sort_by(|a, b| a.0.cmp(&b.0));
                out.push('{');
                for (i, (key, value)) in entries.into_iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    quote(key, out);
                    out.push(':');
                    value.write(out);
                }
                out.push('}');
            }
        }
    }
}

struct Parser<'a> {
    text: &'a str,
    at: usize,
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
        for (word, value) in [
            ("null", Json::Null),
            ("true", Json::Bool(true)),
            ("false", Json::Bool(false)),
            ("NaN", Json::Float(f64::NAN)),
            ("Infinity", Json::Float(f64::INFINITY)),
            ("-Infinity", Json::Float(f64::NEG_INFINITY)),
        ] {
            if self.eat(word) {
                return Ok(value);
            }
        }
        match self.rest().first() {
            Some(b'"') => Ok(Json::Str(self.string()?)),
            Some(b'[') => {
                self.at += 1;
                let mut list = Vec::new();
                self.space();
                while !self.eat("]") {
                    if !list.is_empty() && !self.eat(",") {
                        return self.bad("expected ',' or ']'");
                    }
                    list.push(self.value(depth + 1)?);
                    self.space();
                }
                Ok(Json::List(list))
            }
            Some(b'{') => {
                self.at += 1;
                let mut map = Map::default();
                // Where each key is, so a big object is not read in the square of its size.
                let mut seen = std::collections::HashMap::new();
                self.space();
                while !self.eat("}") {
                    if !map.0.is_empty() && !self.eat(",") {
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
                    match seen.get(&key) {
                        Some(&i) => {
                            let entry: &mut (String, Json) = &mut map.0[i];
                            entry.1 = value;
                        }
                        None => {
                            seen.insert(key.clone(), map.0.len());
                            map.0.push((key, value));
                        }
                    }
                    self.space();
                }
                Ok(Json::Map(map))
            }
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
        let mut out = String::new();
        loop {
            let plain = self
                .rest()
                .iter()
                .position(|&b| b == b'"' || b == b'\\' || b < 0x20)
                .context("a string with no end")?;
            out.push_str(&self.text[self.at..self.at + plain]);
            self.at += plain;
            if self.eat("\"") {
                return Ok(out);
            }
            if !self.eat("\\") {
                return self.bad("a control character in a string");
            }
            let escape = *self.rest().first().context("a string with no end")?;
            self.at += 1;
            out.push(match escape {
                b'"' => '"',
                b'\\' => '\\',
                b'/' => '/',
                b'b' => '\u{8}',
                b'f' => '\u{c}',
                b'n' => '\n',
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
            });
        }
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

/// A string as `json.dumps(..., ensure_ascii=False)` writes it.
fn quote(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if c < ' ' => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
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
    let mut short = format!("{:e}", f.abs());
    // Halfway between two shortest spellings (2**-25 is), Rust rounds up and
    // Python to even. Formatting to that many digits rounds to even too.
    let digits = short.find('e').expect("`{:e}` writes an e");
    let exact = format!("{:.*e}", digits.saturating_sub(2), f.abs());
    if exact.parse() == Ok(f.abs()) {
        short = exact;
    }
    let (mantissa, exponent) = short.split_once('e').expect("`{:e}` writes an e");
    let exponent: i32 = exponent.parse().expect("`{:e}` writes a number");
    if !(-4..16).contains(&exponent) {
        let sign = if exponent < 0 { '-' } else { '+' };
        let _ = write!(out, "{mantissa}e{sign}{:02}", exponent.abs());
        return;
    }
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    if exponent < 0 {
        out.push_str("0.");
        out.extend(std::iter::repeat_n('0', (-exponent - 1) as usize));
        out.push_str(&digits);
    } else {
        let whole = exponent as usize + 1;
        out.push_str(&digits[..whole.min(digits.len())]);
        out.extend(std::iter::repeat_n('0', whole.saturating_sub(digits.len())));
        out.push('.');
        out.push_str(digits.get(whole..).filter(|d| !d.is_empty()).unwrap_or("0"));
    }
}

/// Code points, which is what `len` counts.
fn len(s: &str) -> usize {
    s.chars().count()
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
    let mut out = String::new();
    value.write(&mut out);
    out
}

pub fn sha(value: &Json) -> String {
    Sha256::digest(canonical(value).as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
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

pub fn text(message: &Json) -> Result<String> {
    let mut out = String::new();
    for block in message.list_at("content")? {
        if block.str_at("type")? == "text" {
            out.push_str(block.str_at("text")?);
        }
    }
    Ok(out)
}

pub fn calls(message: &Json) -> Result<Vec<Json>> {
    let mut out = Vec::new();
    for block in message.list_at("content")? {
        if block.str_at("type")? == "tool_use" {
            out.push(block.clone());
        }
    }
    Ok(out)
}

pub fn said(words: impl Into<Json>) -> Json {
    let block = Json::from([("type", "text".into()), ("text", words.into())]);
    Json::from([("role", "user".into()), ("content", vec![block].into())])
}

/// Where the result of a call sits, so a rewrite can reach it.
#[derive(Debug, Clone)]
struct Place {
    id: String,
    message: usize,
    block: usize,
    step: i128,
}

/// What the log adds up to.
#[derive(Debug, Clone)]
pub struct State {
    pub harness: Map,
    model: Json,
    pub messages: Vec<Json>,
    /// Model calls so far; the reply to call n is step n.
    pub step: i128,
    /// Model calls since the user last spoke.
    pub turn: i128,
    /// Calls of the last reply with no result yet.
    pub pending: Vec<Json>,
    /// Why the last reply ended.
    stop: Json,
    /// The `finish` text was said this turn.
    finished: bool,
    nudges: i128,
    /// Size of the last prompt and its reply.
    pub tokens: i128,
    /// Call id to result block and step, in the order first answered.
    places: Vec<Place>,
}

fn dropped(state: &State, place: &Place) -> Option<String> {
    let content = state.messages[place.message]
        .list_at("content")
        .ok()?
        .get(place.block)?
        .str_at("content")
        .ok()?;
    let small = DATA.int_at("small").expect("small in default.json");
    (len(content) as i128 > small && !content.starts_with("[dropped")).then(|| {
        words_of("dropped")
            .replace("{size}", &len(content).to_string())
            .replace("{step}", &place.step.to_string())
    })
}

impl State {
    pub fn new(harness: Map, head: &Json, log: &[Json]) -> Result<State> {
        let system = harness
            .get("system")
            .and_then(Json::as_str)
            .context("no 'system' in the harness")?
            .replace("{dir}", head.str_at("dir")?);
        let block = Json::from([("type", "text".into()), ("text", system.into())]);
        let mut state = State {
            harness,
            model: head.at("model")?.clone(),
            messages: vec![Json::from([
                ("role", "system".into()),
                ("content", vec![block].into()),
            ])],
            step: 0,
            turn: 0,
            pending: Vec::new(),
            stop: "".into(),
            finished: false,
            nudges: 0,
            tokens: 0,
            places: Vec::new(),
        };
        for event in log {
            state.add(event)?;
        }
        Ok(state)
    }

    pub fn add(&mut self, e: &Json) -> Result<()> {
        match e.str_at("kind")? {
            "user" => {
                self.messages.push(said(e.at("text")?.clone()));
                (self.turn, self.finished, self.nudges) = (0, false, 0);
            }
            "note" => {
                self.messages.push(said(e.at("text")?.clone()));
                if e.at("why")?.as_str() == Some("finish") {
                    self.finished = true;
                } else {
                    self.nudges += 1;
                }
            }
            "reply" => {
                self.step += 1;
                self.turn += 1;
                self.stop = e.at("stop")?.clone();
                let usage = e.at("usage")?;
                self.tokens = usage
                    .int_at("prompt")?
                    .saturating_add(usage.int_at("output")?);
                let message = e.at("message")?;
                self.pending = calls(message)?;
                self.messages.push(message.clone());
            }
            "result" => {
                let id = e.str_at("id")?;
                let at = self
                    .pending
                    .iter()
                    .position(|c| c.str_at("id").ok() == Some(id))
                    .with_context(|| {
                        format!("a result for '{id}', which no call is waiting for")
                    })?;
                let call = self.pending.remove(at);
                let block = Json::from([
                    ("type", "tool_result".into()),
                    ("tool_use_id", id.into()),
                    ("name", call.at("function")?.at("name")?.clone()),
                    ("content", e.at("text")?.clone()),
                ]);
                if self
                    .messages
                    .last()
                    .context("no messages")?
                    .str_at("role")?
                    != "tool"
                {
                    self.messages.push(Json::from([
                        ("role", "tool".into()),
                        ("content", Vec::new().into()),
                    ]));
                }
                let message = self.messages.len() - 1;
                let Some(Json::List(content)) = self.messages[message].content_mut() else {
                    bail!("a tool message with no content list");
                };
                content.push(block);
                let place = Place {
                    id: id.to_string(),
                    message,
                    block: content.len() - 1,
                    step: self.step,
                };
                match self.places.iter_mut().find(|p| p.id == id) {
                    Some(old) => *old = place,
                    None => self.places.push(place),
                }
            }
            "rewrite" => {
                let results = e.at("results")?.as_map().context("'results'")?;
                for (id, words) in &results.0 {
                    let place = self
                        .places
                        .iter()
                        .find(|p| p.id == *id)
                        .with_context(|| format!("a rewrite of '{id}', which has no result"))?;
                    let (message, block) = (place.message, place.block);
                    if let Some(Json::List(content)) = self.messages[message].content_mut()
                        && let Some(Json::Map(block)) = content.get_mut(block)
                    {
                        block.insert("content", words.clone());
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub fn request(&self) -> Result<Json> {
        Ok(Json::from([
            ("model", self.model.clone()),
            ("effort", self.option("effort")?.clone()),
            ("tools", tools(&self.harness)?.into()),
            ("messages", self.messages.clone().into()),
        ]))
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
        self.places.iter().any(|place| place.id == id)
    }

    /// Results that can be dropped, call id to what to say instead. `steps`
    /// picks them, else all but the newest.
    pub fn droppable(&self, steps: Option<&[i128]>) -> Result<Map> {
        let keep = self.number("shrink_keep")?;
        let mut out = Map::default();
        for place in &self.places {
            let old = match steps {
                Some(steps) => steps.contains(&place.step),
                None => place.step <= self.step.saturating_sub(keep),
            };
            if let Some(words) = old.then(|| dropped(self, place)).flatten() {
                out.0.push((place.id.clone(), words.into()));
            }
        }
        Ok(out)
    }

    /// The event that replaces `results`, with the tokens the next request can
    /// no longer read from cache.
    pub fn rewrite(&self, results: Map, why: &str) -> Result<Json> {
        let (mut size, mut before, mut saved) = (0i128, None, 0i128);
        for message in &self.messages {
            for block in message.list_at("content")? {
                let id = block
                    .as_map()
                    .and_then(|b| b.get("tool_use_id"))
                    .and_then(Json::as_str);
                if let Some(words) = id.and_then(|id| results.get(id)) {
                    before.get_or_insert(size);
                    let words = words.as_str().context("a rewrite's words should be text")?;
                    saved += len(block.str_at("content")?) as i128 - len(words) as i128;
                }
                size += len(&canonical(block)) as i128;
            }
        }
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

    /// What to do now: exec, note, rewrite, sample or end.
    pub fn next(&self) -> Result<Json> {
        let cut = matches!(self.stop.as_str(), Some("length" | "max_tokens"));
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
        let last = self.messages.last().context("no messages")?;
        if last.str_at("role")? == "assistant" {
            let nudge = if cut {
                words_of("cut")
            } else if strip(&text(last)?).is_empty() {
                words_of("empty")
            } else {
                ""
            };
            if !nudge.is_empty() && self.nudges < DATA.int_at("nudges")? {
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
        if shrink_at != 0 && self.tokens >= shrink_at {
            let event = self.rewrite(self.droppable(None)?, "shrink")?;
            // Dropping a little saves nothing: the cache behind it is lost either way.
            if event.int_at("saved")?.saturating_mul(4) >= self.tokens {
                return Ok(Json::from([("do", "rewrite".into()), ("event", event)]));
            }
        }
        Ok(Json::from([
            ("do", "sample".into()),
            ("request", self.request()?),
        ]))
    }
}

impl Json {
    fn content_mut(&mut self) -> Option<&mut Json> {
        match self {
            Json::Map(message) => message.get_mut("content"),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cases `lab/tests/kernel_fixture.py` wrote with core.py: the same
    /// harness and the same next action, byte for byte, after every event.
    ///
    /// After changing core.py, default.json or system.md, write them again with
    /// `python3 lab/tests/kernel_fixture.py`.
    #[test]
    fn agrees_with_core_py_on_the_recorded_cases() {
        let cases = include_str!("../../tests/fixtures/kernel.jsonl");
        assert!(cases.lines().count() > 20);
        for line in cases.lines() {
            let case = Json::parse(line).unwrap();
            let name = case.str_at("name").unwrap();
            let model = case.str_at("model").unwrap();
            let harness = lower(case.at("spec").unwrap(), model);
            if case.at("refused").is_ok() {
                assert!(harness.is_err(), "{name} is not refused");
                continue;
            }
            let harness = harness.unwrap();
            assert_eq!(
                sha(&Json::Map(harness.clone())),
                case.str_at("harness").unwrap(),
                "{name}: the compiled harness differs"
            );
            let mut state = State::new(harness, &case, &[]).unwrap();
            let mut got = vec![sha(&state.next().unwrap())];
            for event in case.list_at("log").unwrap() {
                state.add(event).unwrap();
                got.push(sha(&state.next().unwrap()));
            }
            for (n, want) in case.list_at("next").unwrap().iter().enumerate() {
                assert_eq!(
                    got.get(n).map(String::as_str),
                    want.as_str(),
                    "{name}: after event {n}"
                );
            }
            assert_eq!(got.len(), case.list_at("next").unwrap().len(), "{name}");
        }
    }

    /// Spellings Python gives that Rust's own formatting does not.
    #[test]
    fn writes_values_as_json_dumps_does() {
        for (read, written) in [
            ("1e-7", "1e-07"),
            ("2.9802322387695312e-08", "2.9802322387695312e-08"),
            ("1E16", "1e+16"),
            ("1e15", "1000000000000000.0"),
            ("0.0001", "0.0001"),
            ("0.00001", "1e-05"),
            ("1.0", "1.0"),
            ("-0.0", "-0.0"),
            ("-0", "0"),
            ("5e-324", "5e-324"),
            ("1.7976931348623157e308", "1.7976931348623157e+308"),
            ("123456789.125", "123456789.125"),
            (
                "123456789012345678901234567890",
                "123456789012345678901234567890",
            ),
            ("[NaN,-Infinity,1e999]", "[NaN,-Infinity,Infinity]"),
            (
                r#""\u0000\u001f\u007f\u2028\b\f\/""#,
                "\"\\u0000\\u001f\u{7f}\u{2028}\\b\\f/\"",
            ),
            (
                r#"{"\uffff":1,"\ud83d\ude00":2,"a":3,"a":4}"#,
                "{\"a\":4,\"\u{ffff}\":1,\"\u{1f600}\":2}",
            ),
        ] {
            assert_eq!(canonical(&Json::parse(read).unwrap()), written, "{read}");
        }
        for bad in ["", "01", "1.", "\"\\ud800\"", "{\"a\" 1}", "[1,]", "\"\n\""] {
            assert!(Json::parse(bad).is_err(), "{bad:?}");
        }
        assert!(Json::parse(&"[".repeat(100_000)).is_err());
    }

    #[test]
    fn matches_patterns_as_fnmatch_does() {
        for (name, pattern, matches) in [
            ("claude-sonnet-5", "*sonnet*", true),
            ("claude", "c[l]aude*", true),
            ("x", "[!a-c]*", true),
            ("b", "[!a-c]*", false),
            ("[", "[", true),
            ("]", "[]a]", true),
            ("a]b", "a]*", true),
            ("a", "[z-a]", false),
            ("q", "[!z-a]", true),
            ("-", "[a-]", true),
            ("x", "[z-a!x]", false),
            ("y", "[z-a!x]", true),
            ("^", "[^a]", true),
            ("\\", "[\\]", true),
            ("a\nb", "a?b", true),
            ("abc", "a*b", false),
        ] {
            assert_eq!(fnmatchcase(name, pattern), matches, "{name:?} {pattern:?}");
        }
    }

    #[test]
    fn strips_what_python_strips() {
        assert_eq!(strip("\u{1c}\u{1f}\u{85}\u{a0} a \u{3000}"), "a");
        assert_eq!(strip("\u{200b}"), "\u{200b}");
    }
}
