Write `src/agent/kernel.rs`: `lab/lab/core.py` in Rust, as fast as you can make it.

`core.py` is the source and the only specification. It is a pure function from a log of events to what a coding agent does next. The Rust is generated from it and ships in a release. Nobody will read it or edit it, they will generate it again, so readable code, short code and code without repetition are worth nothing here. Two things count:

1. It does exactly what `core.py` does, byte for byte, on any log.
2. It is fast.

`src/agent/kernel.rs` as it is now is the last version. It is correct. Change it or start over.

# The check

    python3 lab/codegen/check.py

builds it, compares it with `core.py` on thousands of logs, then times it and prints the microseconds. Run it often. You will be judged with other seeds than the default (`--seed 7` gives you others), on a machine that is doing nothing else, against other attempts: of those that agree on every log, the timed ones too, the fastest one ships. `lab/codegen/main.rs` is the clock and `lab/codegen/replay.rs` the comparison. Read both first. Only `src/agent/kernel.rs` is taken from here, so changing anything else does nothing for you.

# What is timed

What a run does with it. A log is read and `lower` compiles its harness, then for every event: `canonical(event)`, `add(event)`, `decide()`, and when that says `sample`, `request_sha()` and `messages_text()`. The logs are a run of 400 model calls with results of up to a few pages, a run of 200 that drops old output as it goes, and 40 short ones.

A conversation only grows, except where a `rewrite` changes the text of old results. Work that is done again for messages that were already there is what makes it slow. Once that is gone, what is left is reading, escaping, hashing and copying each byte once: count how often each byte is touched, and allocations.

# The interface

`src/headless/harness.rs` and the check use exactly this, so it has to stay:

```rust
pub enum Json { Null, Bool(bool), Int(String), Float(f64), Str(String), List(Vec<Json>), Map(Map) }  // Debug, Clone, PartialEq
pub struct Map(pub Vec<(String, Json)>);                       // Debug, Clone, Default, PartialEq
impl Map { get(&self, &str) -> Option<&Json>; get_mut(&mut self, &str) -> Option<&mut Json>; insert(&mut self, impl Into<String>, impl Into<Json>) }
impl Json { parse(&str) -> Result<Json>; as_str; as_map; as_list; as_int -> Option<i128>; truthy; at(&self, &str) -> Result<&Json>; str_at; int_at; list_at }
// and the From impls the file has now
pub fn canonical(&Json) -> String;
pub fn sha(&Json) -> String;
pub fn strip(&str) -> &str;
pub fn lower(spec: &Json, model: &str) -> Result<Map>;
pub fn plain(harness: &mut Map) -> Result<()>;
pub fn tools(harness: &Map) -> Result<Vec<Json>>;
pub struct State { pub harness: Map, pub step: i128, pub tokens: i128, pub pending: Vec<Json>, .. }
impl State {
    pub fn new(harness: Map, head: &Json, log: &[Json]) -> Result<State>;
    pub fn add(&mut self, event: &Json) -> Result<()>;
    pub fn decide(&mut self) -> Result<Json>;                  // next() in core.py, a `sample` without its `request`
    pub fn action_text(&mut self) -> Result<&str>;             // canonical(next()), the request included
    pub fn request_sha(&mut self) -> Result<String>;           // sha(request())
    pub fn messages_text(&mut self) -> Result<&str>;           // canonical(messages)
    pub fn answered(&self, id: &str) -> bool;
    pub fn droppable(&self, steps: Option<&[i128]>) -> Result<Map>;
    pub fn rewrite(&self, results: Map, why: &str) -> Result<Json>;
}
```

`action_text`, `request_sha` and `messages_text` can be asked for in any order, any number of times, or not at all between two events.

# Rules

- `anyhow`, `sha2` and `std`. No other crates, and nothing from `crate::` or `super::`.
- No `unsafe`. It reads what a model and its commands wrote.
- No IO, clocks, threads or environment. `default.json` and `system.md` come in with `include_str!` as they do now.
- No state outside `State`: a `static` is a constant or a `LazyLock` of one, written `static NAME: LazyLock<T> = LazyLock::new(…)` and only read, so no `Mutex`, atomics, `Arc` or `thread_local`. Nothing one log left behind may help with the next.
- What of `std`, which macros and which attributes it may use is listed at the top of `check.py`.
- `Err` for a log or harness that makes no sense, never a panic.
- It has to compile on Rust 1.95 without nightly features, and give the same bytes on x86-64 and aarch64.

# Stop when

`check.py` passes, and your last two real ideas for making it faster did not. Leave the fastest version that passes in `src/agent/kernel.rs`, run the check on it once more, and say in a few lines what made the difference and how long it takes.
