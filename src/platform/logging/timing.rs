//! Run timing: where a run's wall time went, what stalled, what was done twice.
//!
//! Off unless `timing = true` in config.toml, `--timing`, or `WIZARD_TIMING=1`.
//! Off, a span costs one atomic load. Callers wrap work in a [`span`] of some
//! [`Kind`] with a short detail (a tool name, a startup step). A detail is a
//! name, never content: [`clean`] cuts it to name characters, and a tool call's
//! arguments only ever arrive here as a hash. No prompt, reply, command line,
//! file contents or secret is recorded.
//!
//! Output is `<session log>.timing.json`, rewritten every two seconds and at
//! exit, so a run that hangs or is killed still shows what it was waiting on.
//! `WIZARD_LOG=wizard::timing=debug` also puts one line per span in the
//! session log.
//!
//! Every instant goes to exactly one kind: the latest in [`Kind`]'s order among
//! the spans open then. That is `path`, and with `unaccounted` it adds up to
//! the wall time. `busy` is the plain sum, so two tools side by side for a
//! second are two seconds busy and one on the path.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Set by `--timing` so child Wizard processes time themselves too.
pub const ENV: &str = "WIZARD_TIMING";

/// What a span measures. Later kinds win the path: while a tool runs inside a
/// turn, the instant is the tool's, and the turn keeps only what nothing
/// inside it claimed, which is the loop's own overhead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Turn,
    Subagent,
    Startup,
    Compaction,
    Gate,
    Tool,
    Hook,
    Checkpoint,
    SessionWrite,
    FirstByte,
    FirstToken,
    Stream,
    Backoff,
    Permission,
}

/// Name, the share it counts toward, and the seconds without progress after
/// which it is reported as stalled (0: long is normal, a build or a test run).
const KINDS: [(&str, &str, u64); 14] = [
    ("turn", "wizard", 0),
    ("subagent", "wizard", 0),
    ("startup", "wizard", 10),
    ("compaction", "model", 0),
    ("gate", "tools", 0),
    ("tool", "tools", 0),
    ("hook", "tools", 0),
    ("checkpoint", "wizard", 5),
    ("session.write", "wizard", 2),
    ("model.first_byte", "model", 60),
    ("model.first_token", "model", 0),
    ("model.stream", "model", 60),
    ("retry.backoff", "waiting", 0),
    ("permission", "waiting", 0),
];

impl Kind {
    fn name(self) -> &'static str {
        KINDS[self as usize].0
    }

    /// Containers hold other spans; what only they cover is loop overhead.
    fn container(self) -> bool {
        self <= Kind::Subagent
    }
}

// Spans open on every thread and in every layer, with no handle to pass; one recorder per process.
static RECORDING: AtomicBool = AtomicBool::new(false);
static GLOBAL: OnceLock<Recorder> = OnceLock::new();

const SNAPSHOT: Duration = Duration::from_secs(2);
const SLOWEST: usize = 10;
const MAX_LISTED: usize = 32;
const MAX_DETAILS: usize = 512;
const MAX_CALLS: usize = 4096;
const DETAIL_CHARS: usize = 48;
const SUFFIX: &str = ".timing.json";

/// Start the clock, first thing in `main`. Spans are kept in memory until
/// [`decide`] says whether this run is timed.
pub fn begin() {
    if GLOBAL.set(Recorder::new()).is_ok() {
        RECORDING.store(true, Ordering::Relaxed);
    }
}

/// Settle it once the config is loaded: `configured` or [`ENV`] turns timing
/// on, anything else turns it off for the rest of the process.
pub fn decide(configured: bool) {
    let wanted = configured || std::env::var_os(ENV).is_some_and(|v| !v.is_empty() && v != "0");
    let summary = super::SINK
        .get()
        .map(|sink| sink.lock().path.with_extension("timing.json"));
    match (GLOBAL.get(), summary) {
        (Some(recorder), Some(path)) if wanted && RECORDING.load(Ordering::Relaxed) => {
            if recorder.lock().out.replace(path).is_none() {
                let _ = std::thread::Builder::new()
                    .name("wizard-timing".into())
                    .spawn(move || {
                        loop {
                            std::thread::sleep(SNAPSHOT);
                            recorder.write(None);
                        }
                    });
            }
        }
        _ => RECORDING.store(false, Ordering::Relaxed),
    }
}

/// Write the final summary. Called once, on the way out of `main`.
pub fn finish(exit: i32) {
    if let Some(recorder) = GLOBAL.get().filter(|_| RECORDING.load(Ordering::Relaxed)) {
        recorder.write(Some(exit));
    }
}

/// Open a span. It ends at [`Span::end`], or as `dropped` when the guard goes
/// away first (an error return, a cancelled future).
pub fn span(kind: Kind, detail: &str) -> Span {
    match GLOBAL.get().filter(|_| RECORDING.load(Ordering::Relaxed)) {
        Some(recorder) => recorder.open(kind, detail, false),
        None => Span(None),
    }
}

/// A span for work with no outcome to report: it ends as `ok` when the guard
/// goes out of scope.
pub fn scope(kind: Kind, detail: &str) -> Span {
    let mut span = span(kind, detail);
    if let Some(open) = &mut span.0 {
        open.2 = true;
    }
    span
}

/// A completion arrived unusable (empty, or cut off mid-call) and was asked
/// for again.
pub fn reasked() {
    if let Some(recorder) = GLOBAL.get().filter(|_| RECORDING.load(Ordering::Relaxed)) {
        recorder.lock().reasked += 1;
    }
}

/// Guard for one open span: the recorder, the span's id, and whether dropping
/// it counts as done.
pub struct Span(Option<(&'static Recorder, u64, bool)>);

impl Span {
    /// Whether anything is recorded, for callers that would otherwise compute
    /// something only the span needs.
    pub fn live(&self) -> bool {
        self.0.is_some()
    }

    /// The work made progress (a stream chunk arrived), so a stall is measured
    /// from here and not from the start.
    pub fn touch(&self) {
        if let Some((recorder, id, _)) = self.0
            && let Some(open) = recorder.lock().open.get_mut(&id)
        {
            let now = Instant::now();
            open.quiet = open.quiet.max(now - open.touched);
            open.touched = now;
        }
    }

    /// Mark the call this span covers with a hash of what was asked, so
    /// identical repeats can be counted. Only the count is ever written.
    pub fn identity(&self, hash: u64) {
        if let Some((recorder, id, _)) = self.0
            && let Some(open) = recorder.lock().open.get_mut(&id)
        {
            open.hash = Some(hash);
        }
    }

    /// End as done and carry on as the next phase or step of the same work.
    pub fn advance(&mut self, kind: Kind, detail: &str) {
        if let Some((recorder, id, drop_ok)) = self.0.take() {
            recorder.close(id, "ok");
            let next = recorder.open(kind, detail, drop_ok);
            *self = next;
        }
    }

    pub fn end(mut self, ok: bool) {
        if let Some((recorder, id, _)) = self.0.take() {
            recorder.close(id, if ok { "ok" } else { "failed" });
        }
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        if let Some((recorder, id, drop_ok)) = self.0.take() {
            recorder.close(id, if drop_ok { "ok" } else { "dropped" });
        }
    }
}

struct Open {
    kind: Kind,
    detail: String,
    start: Instant,
    touched: Instant,
    /// Longest stretch between touches so far.
    quiet: Duration,
    hash: Option<u64>,
}

struct State {
    /// Up to where wall time has been handed out.
    swept: Instant,
    active: [u32; KINDS.len()],
    path: [Duration; KINDS.len()],
    unaccounted: Duration,
    next_id: u64,
    open: BTreeMap<u64, Open>,
    /// One per kind, in [`KINDS`] order, and one per kind and detail.
    kinds: Vec<Total>,
    details: BTreeMap<(Kind, String), Total>,
    slowest: Vec<Event>,
    stalled: Vec<Event>,
    /// Per call hash, the repeats after the first call: count and time.
    calls: HashMap<u64, Total>,
    reasked: u64,
    /// The summary file, once [`decide`] turned timing on.
    out: Option<PathBuf>,
}

/// One timed run. The process has one; tests build their own.
pub struct Recorder {
    start: Instant,
    started: String,
    state: Mutex<State>,
    /// Held while the summary is written; true once the final one is, so a
    /// late snapshot cannot put an unfinished one back.
    finished: Mutex<bool>,
}

impl Recorder {
    fn new() -> Self {
        let start = Instant::now();
        Self {
            start,
            started: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            finished: Mutex::new(false),
            state: Mutex::new(State {
                swept: start,
                active: [0; KINDS.len()],
                path: [Duration::ZERO; KINDS.len()],
                unaccounted: Duration::ZERO,
                next_id: 0,
                open: BTreeMap::new(),
                kinds: KINDS
                    .iter()
                    .map(|(name, ..)| Total::named(name, ""))
                    .collect(),
                details: BTreeMap::new(),
                slowest: Vec::new(),
                stalled: Vec::new(),
                calls: HashMap::new(),
                reasked: 0,
                out: None,
            }),
        }
    }

    /// A poisoned lock still holds usable totals, and timing must never be
    /// the reason a run fails.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn open(&'static self, kind: Kind, detail: &str, drop_ok: bool) -> Span {
        let mut state = self.lock();
        let now = Instant::now();
        state.sweep(now);
        state.active[kind as usize] += 1;
        let id = state.next_id;
        state.next_id += 1;
        state.open.insert(
            id,
            Open {
                kind,
                detail: clean(detail),
                start: now,
                touched: now,
                quiet: Duration::ZERO,
                hash: None,
            },
        );
        Span(Some((self, id, drop_ok)))
    }

    fn close(&self, id: u64, outcome: &str) {
        let mut state = self.lock();
        let Some(open) = state.open.remove(&id) else {
            return;
        };
        let now = Instant::now();
        state.sweep(now);
        state.active[open.kind as usize] -= 1;
        let took = now - open.start;
        let quiet = open.quiet.max(now - open.touched);
        let event = Event {
            kind: open.kind.name().to_string(),
            detail: open.detail.clone(),
            at_us: micros(open.start - self.start),
            us: micros(took),
            outcome: outcome.to_string(),
        };
        let ok = outcome == "ok";
        state.kinds[open.kind as usize].add(event.us, ok);
        let mut key = (open.kind, open.detail);
        if state.details.len() >= MAX_DETAILS && !state.details.contains_key(&key) {
            key.1 = "(other)".to_string();
        }
        let row = Total::named(&event.kind, &key.1);
        state.details.entry(key).or_insert(row).add(event.us, ok);
        if let Some(hash) = open.hash
            && (state.calls.len() < MAX_CALLS || state.calls.contains_key(&hash))
        {
            match state.calls.entry(hash) {
                Entry::Vacant(first) => drop(first.insert(Total::named("tool", &event.detail))),
                Entry::Occupied(mut repeat) => repeat.get_mut().add(event.us, ok),
            }
        }
        let limit = KINDS[open.kind as usize].2;
        if limit > 0 && quiet.as_secs() >= limit && state.stalled.len() < MAX_LISTED {
            state.stalled.push(Event {
                outcome: format!("{outcome}, {} without progress", secs(micros(quiet))),
                ..event.clone()
            });
        }
        if !open.kind.container() {
            keep_slowest(&mut state.slowest, event.clone());
        }
        drop(state);
        tracing::debug!(
            target: "wizard::timing",
            kind = event.kind,
            detail = event.detail,
            at_us = event.at_us,
            us = event.us,
            outcome = event.outcome,
        );
    }

    /// The run so far; `exit` is set only on the final call.
    fn summary(&self, exit: Option<i32>) -> Summary {
        let mut state = self.lock();
        let now = Instant::now();
        state.sweep(now);
        let mut kinds = state.kinds.clone();
        for (row, path) in kinds.iter_mut().zip(state.path) {
            row.path_us = micros(path);
        }
        kinds.retain(|row| row.count > 0 || row.path_us > 0);
        let mut stalled = state.stalled.clone();
        let mut open = Vec::new();
        for span in state.open.values() {
            let event = Event {
                kind: span.kind.name().to_string(),
                detail: span.detail.clone(),
                at_us: micros(span.start - self.start),
                us: micros(now - span.start),
                outcome: "running".to_string(),
            };
            let quiet = span.quiet.max(now - span.touched);
            let limit = KINDS[span.kind as usize].2;
            if limit > 0 && quiet.as_secs() >= limit {
                stalled.push(Event {
                    outcome: format!("still running, {} without progress", secs(micros(quiet))),
                    ..event.clone()
                });
            }
            open.push(event);
        }
        let mut repeats: Vec<Total> = state
            .calls
            .values()
            .filter(|row| row.count > 0)
            .cloned()
            .collect();
        repeats.sort_by(|a, b| {
            b.busy_us
                .cmp(&a.busy_us)
                .then_with(|| a.detail.cmp(&b.detail))
        });
        repeats.truncate(SLOWEST);
        Summary {
            pid: std::process::id(),
            started: self.started.clone(),
            exit,
            wall_us: micros(now - self.start),
            unaccounted_us: micros(state.unaccounted),
            kinds,
            details: state.details.values().cloned().collect(),
            slowest: state.slowest.clone(),
            stalled,
            open,
            repeats,
            reasked: state.reasked,
        }
    }

    /// Replace the summary file. The first write also prunes old summaries.
    fn write(&self, exit: Option<i32>) {
        let mut finished = self.finished.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(path) = self.lock().out.clone() else {
            return;
        };
        if *finished {
            return;
        }
        *finished = exit.is_some();
        let Ok(text) = serde_json::to_vec(&self.summary(exit)) else {
            return;
        };
        if let Some(sink) = super::SINK.get() {
            sink.prepare_dir();
        }
        if !path.exists()
            && let Some(dir) = path.parent()
        {
            let _ = std::fs::create_dir_all(dir);
            super::prune(dir, super::MAX_SESSION_LOGS.saturating_sub(1), SUFFIX);
        }
        let _ = write_private(&path, &text);
    }
}

impl State {
    /// Hand the time since the last sweep to the latest open kind.
    fn sweep(&mut self, now: Instant) {
        let passed = now.saturating_duration_since(self.swept);
        self.swept = self.swept.max(now);
        match self.active.iter().rposition(|open| *open > 0) {
            Some(index) => self.path[index] += passed,
            None => self.unaccounted += passed,
        }
    }
}

/// Everything `wizard doctor --timing` shows, as written to
/// `<session log>.timing.json`. Durations are microseconds.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Summary {
    pub pid: u32,
    pub started: String,
    /// `None` while the run is going, or when it was killed.
    pub exit: Option<i32>,
    pub wall_us: u64,
    pub unaccounted_us: u64,
    /// One row per kind; the `path_us` column and `unaccounted_us` add up to
    /// `wall_us`.
    pub kinds: Vec<Total>,
    /// One row per kind and detail (tool name, startup step).
    pub details: Vec<Total>,
    pub slowest: Vec<Event>,
    /// Spans that went past their kind's limit without progress.
    pub stalled: Vec<Event>,
    /// Spans open when this was written; `us` is their age.
    pub open: Vec<Event>,
    /// Tool calls that repeated an earlier call with the same arguments.
    pub repeats: Vec<Total>,
    pub reasked: u64,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Total {
    pub kind: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub detail: String,
    pub count: u64,
    pub busy_us: u64,
    pub path_us: u64,
    pub max_us: u64,
    pub failed: u64,
    pub failed_us: u64,
}

impl Total {
    fn named(kind: &str, detail: &str) -> Self {
        Self {
            kind: kind.to_string(),
            detail: detail.to_string(),
            ..Self::default()
        }
    }

    fn add(&mut self, us: u64, ok: bool) {
        self.count += 1;
        self.busy_us += us;
        self.max_us = self.max_us.max(us);
        if !ok {
            self.failed += 1;
            self.failed_us += us;
        }
    }
}

/// One span: where it started, how long it took or has been running.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Event {
    pub kind: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub detail: String,
    pub at_us: u64,
    pub us: u64,
    pub outcome: String,
}

fn micros(duration: Duration) -> u64 {
    duration.as_micros() as u64
}

/// A detail is a name, never content: short, and only name characters.
fn clean(detail: &str) -> String {
    detail
        .chars()
        .take(DETAIL_CHARS)
        .map(|c| {
            if c.is_ascii_alphanumeric() || "_.:-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn keep_slowest(rows: &mut Vec<Event>, row: Event) {
    let at = rows.partition_point(|other| other.us >= row.us);
    if at < SLOWEST {
        rows.insert(at, row);
        rows.truncate(SLOWEST);
    }
}

/// Replace `path` with `data`, owner-only. A reader sees the old summary or
/// the new one. No fsync: it is rewritten every two seconds.
fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let scratch = path.with_extension("json.tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(&scratch)?.write_all(data)?;
    std::fs::rename(&scratch, path)
}

/// The summary to report on: `run` when given (a summary, or the session log
/// it sits beside), otherwise the newest in `dir`.
pub fn load(dir: &Path, run: Option<&Path>) -> anyhow::Result<(PathBuf, Summary)> {
    let path = match run {
        Some(run) if run.to_string_lossy().ends_with(SUFFIX) => run.to_path_buf(),
        Some(run) => run.with_extension("timing.json"),
        None => std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.to_string_lossy().ends_with(SUFFIX))
            .max_by_key(|path| (std::fs::metadata(path).and_then(|m| m.modified()).ok(), path.clone()))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "no timing summary in {}; run with --timing or set `timing = true` in config.toml",
                    dir.display()
                )
            })?,
    };
    let raw =
        std::fs::read(&path).map_err(|err| anyhow::anyhow!("reading {}: {err}", path.display()))?;
    let summary = serde_json::from_slice(&raw)
        .map_err(|err| anyhow::anyhow!("{} is not a timing summary: {err}", path.display()))?;
    Ok((path, summary))
}

/// Seconds from one second up, milliseconds below.
fn secs(us: u64) -> String {
    match us as f64 {
        us if us >= 1e6 => format!("{:.1}s", us / 1e6),
        us if us >= 1e4 => format!("{:.0}ms", us / 1e3),
        us => format!("{:.1}ms", us / 1e3),
    }
}

/// The plain-text report: kinds by time on the path, then the slowest spans,
/// stalls, what was running, and time spent twice.
pub fn render(summary: &Summary) -> String {
    let mut out = String::new();
    let state = match summary.exit {
        Some(code) => format!("finished, exit {code}"),
        None => "did not finish; this is its last record".to_string(),
    };
    let _ = writeln!(
        out,
        "run   {} pid {}, {state}",
        summary.started, summary.pid
    );
    let mut shares: BTreeMap<&str, u64> = BTreeMap::from([("wizard", summary.unaccounted_us)]);
    for row in &summary.kinds {
        let share = KINDS
            .iter()
            .find(|(name, ..)| *name == row.kind)
            .map_or("wizard", |k| k.1);
        *shares.entry(share).or_default() += row.path_us;
    }
    let wall = summary.wall_us.max(1) as f64;
    let shares: Vec<String> = shares
        .iter()
        .map(|(name, us)| format!("{name} {:.0}%", *us as f64 * 100.0 / wall))
        .collect();
    let _ = writeln!(
        out,
        "wall  {}: {} ({} unaccounted)",
        secs(summary.wall_us),
        shares.join(", "),
        secs(summary.unaccounted_us)
    );

    let _ = writeln!(
        out,
        "\n{:<26}{:>9}{:>9}{:>7}{:>9}",
        "kind", "path", "busy", "count", "max"
    );
    let mut kinds = summary.kinds.clone();
    kinds.sort_by(|a, b| {
        b.path_us
            .cmp(&a.path_us)
            .then_with(|| b.busy_us.cmp(&a.busy_us))
    });
    for kind in &kinds {
        let row = |label: &str, path: &str, row: &Total| {
            format!(
                "{label:<26}{path:>9}{:>9}{:>7}{:>9}\n",
                secs(row.busy_us),
                row.count,
                secs(row.max_us)
            )
        };
        out.push_str(&row(&kind.kind, &secs(kind.path_us), kind));
        let mut details: Vec<&Total> = summary
            .details
            .iter()
            .filter(|row| row.kind == kind.kind && !row.detail.is_empty())
            .collect();
        details.sort_by_key(|row| std::cmp::Reverse(row.busy_us));
        for detail in details.iter().take(8) {
            out.push_str(&row(&format!("  {}", detail.detail), "", detail));
        }
    }

    let list = |title: &str, rows: &[Event], out: &mut String| {
        if rows.is_empty() {
            return;
        }
        let _ = writeln!(out, "\n{title}");
        for row in rows.iter().take(8) {
            let name = format!("{} {}", row.kind, row.detail);
            let _ = writeln!(
                out,
                "{:>9}  {} at {}  {}",
                secs(row.us),
                name.trim_end(),
                secs(row.at_us),
                row.outcome
            );
        }
    };
    // Under a millisecond is noise in a list of slow things.
    let slowest: Vec<Event> = summary
        .slowest
        .iter()
        .filter(|row| row.us >= 1000)
        .cloned()
        .collect();
    list("slowest", &slowest, &mut out);
    list("stalled", &summary.stalled, &mut out);
    if summary.exit.is_none() {
        list("running", &summary.open, &mut out);
    }

    let mut waste = Vec::new();
    let repeated: u64 = summary.repeats.iter().map(|row| row.count).sum();
    if let Some(top) = summary.repeats.first() {
        let spent: u64 = summary.repeats.iter().map(|row| row.busy_us).sum();
        waste.push(format!(
            "{repeated} tool call(s) repeated an earlier call with the same arguments, {} \
             (most: {} x{})",
            secs(spent),
            top.detail,
            top.count
        ));
    }
    let model = ["model.first_byte", "model.first_token", "model.stream"];
    let (failed, failed_us) = summary
        .kinds
        .iter()
        .filter(|row| model.contains(&row.kind.as_str()))
        .fold((0, 0), |(n, us), row| (n + row.failed, us + row.failed_us));
    let backoff = summary.kinds.iter().find(|row| row.kind == "retry.backoff");
    if failed > 0 || backoff.is_some() {
        waste.push(format!(
            "{failed} model request phase(s) did not complete, {}; {} backoff wait(s), {}",
            secs(failed_us),
            backoff.map_or(0, |row| row.count),
            secs(backoff.map_or(0, |row| row.busy_us))
        ));
    }
    if summary.reasked > 0 {
        waste.push(format!(
            "{} completion(s) arrived unusable (empty or cut off) and were asked for again",
            summary.reasked
        ));
    }
    if !waste.is_empty() {
        let _ = writeln!(out, "\nwasted");
        for line in waste {
            let _ = writeln!(out, "  {line}");
        }
    }
    out
}

#[cfg(test)]
mod tests;
