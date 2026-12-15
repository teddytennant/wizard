//! Diagnostics after an edit.
//!
//! `write_file`, `edit_file` and `apply_patch` call [`Watch::begin`] before
//! they write a file and [`Watch::finish`] after. When the file has a
//! language server, `finish` tells the server the new text, waits a bounded
//! time for the diagnostics it publishes, and returns only those that were
//! not there before the edit, to be appended to the tool's result.
//!
//! Nothing here may fail or slow an edit past `timeout_ms`: every problem
//! (no server, a crash, a timeout) ends in `None` and a debug log line.
//!
//! The `[diagnostics]` table of `config.toml` is read at every edit, so the
//! agent can change it between two edits. This works whether or not the
//! `LSP` tool itself is offered to the model: the servers live in a [`Pool`]
//! the tool shares but does not own.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::{OnceCell, watch};
use tokio::task::JoinHandle;

use super::client::{Server, ServerSpec, path_to_uri, project_root};
use crate::config::DiagnosticsConfig;
use crate::platform::host::on_path;

/// Files past this size are not sent to a server for diagnostics.
const MAX_DIAG_FILE_BYTES: u64 = 1_000_000;
/// A server that failed to start is not tried again for this long.
const START_COOLDOWN: Duration = Duration::from_secs(60);
/// After the first fresh publish, how long to wait for a follow-up (a server
/// often sends syntax errors first and type errors a moment later).
const FOLLOW_UP: Duration = Duration::from_millis(150);
/// The longest one message is shown for.
const MAX_MESSAGE_CHARS: usize = 300;

/// How bad a diagnostic is; the lower, the worse (the LSP numbering).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    Error = 1,
    Warning = 2,
    Info = 3,
    Hint = 4,
}

impl Severity {
    fn from_lsp(value: Option<u64>) -> Self {
        match value {
            Some(2) => Self::Warning,
            Some(3) => Self::Info,
            Some(4) => Self::Hint,
            _ => Self::Error,
        }
    }

    /// `"error"`, `"warning"`, `"info"` or `"hint"`, in any case.
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "error" => Some(Self::Error),
            "warning" | "warn" => Some(Self::Warning),
            "info" | "information" => Some(Self::Info),
            "hint" => Some(Self::Hint),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Info => "info",
            Self::Hint => "hint",
        }
    }
}

/// One diagnostic a server published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diag {
    pub severity: Severity,
    pub message: String,
    pub code: Option<String>,
    pub source: Option<String>,
    /// Zero-based, as the server sent them.
    pub line: u32,
    pub col: u32,
}

impl Diag {
    /// What makes two diagnostics "the same" across an edit. The position is
    /// left out on purpose: an edit above an old error moves it.
    fn key(&self) -> (Severity, &str, Option<&str>, Option<&str>) {
        (
            self.severity,
            &self.message,
            self.code.as_deref(),
            self.source.as_deref(),
        )
    }
}

/// The diagnostics in `params` of a `textDocument/publishDiagnostics`.
pub fn parse_diagnostics(params: &Value) -> Vec<Diag> {
    let Some(list) = params.get("diagnostics").and_then(Value::as_array) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|item| {
            let message = item.get("message")?.as_str()?.to_string();
            let text = |key: &str| match item.get(key)? {
                Value::String(s) => Some(s.clone()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            };
            let at = |key: &str| {
                item.pointer(&format!("/range/start/{key}"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as u32
            };
            Some(Diag {
                severity: Severity::from_lsp(item.get("severity").and_then(Value::as_u64)),
                message,
                code: text("code"),
                source: text("source"),
                line: at("line"),
                col: at("character"),
            })
        })
        .collect()
}

/// The diagnostics in `after` that `before` did not already have, comparing
/// (severity, message, code, source) as a multiset: two identical errors
/// before and three after is one new error.
pub fn new_diagnostics(before: &[Diag], after: &[Diag]) -> Vec<Diag> {
    let mut left: HashMap<_, usize> = HashMap::new();
    for d in before {
        *left.entry(d.key()).or_default() += 1;
    }
    let mut out: Vec<Diag> = after
        .iter()
        .filter(|d| match left.get_mut(&d.key()) {
            Some(n) if *n > 0 => {
                *n -= 1;
                false
            }
            _ => true,
        })
        .cloned()
        .collect();
    out.sort_by_key(|d| (d.line, d.col));
    out
}

/// `path:line:col severity[code]: message`, the message cut to its first line.
fn format_item(shown: &str, d: &Diag) -> String {
    let code = d
        .code
        .as_deref()
        .map(|c| format!("[{c}]"))
        .unwrap_or_default();
    let first = d.message.lines().next().unwrap_or("").trim();
    let message = if first.chars().count() > MAX_MESSAGE_CHARS {
        let cut: String = first.chars().take(MAX_MESSAGE_CHARS).collect();
        format!("{cut}...")
    } else {
        first.to_string()
    };
    format!(
        "{shown}:{}:{} {}{code}: {message}",
        d.line + 1,
        d.col + 1,
        d.severity.label()
    )
}

/// The new diagnostics of one file, ready to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub lines: Vec<String>,
    /// Diagnostics past `max_items`, counted and not listed.
    pub more: usize,
}

/// `new`, filtered to `min` and worse and capped at `max_items`; `None` when
/// nothing is left.
pub fn report(shown: &str, new: Vec<Diag>, min: Severity, max_items: usize) -> Option<Report> {
    let kept: Vec<Diag> = new.into_iter().filter(|d| d.severity <= min).collect();
    if kept.is_empty() {
        return None;
    }
    let more = kept.len().saturating_sub(max_items);
    let lines = kept
        .iter()
        .take(max_items)
        .map(|d| format_item(shown, d))
        .collect();
    Some(Report { lines, more })
}

/// The text appended to a tool result: every report, then the switch.
/// Empty when there is nothing to say, so a clean edit's result is unchanged.
pub fn render(reports: &[Report]) -> String {
    let total: usize = reports.iter().map(|r| r.lines.len() + r.more).sum();
    if total == 0 {
        return String::new();
    }
    let mut out = format!(
        "\nFound {total} new diagnostic issue{}:",
        if total == 1 { "" } else { "s" }
    );
    for r in reports {
        for line in &r.lines {
            out.push('\n');
            out.push_str(line);
        }
        if r.more > 0 {
            out.push_str(&format!("\nand {} more", r.more));
        }
    }
    out.push_str(
        "\n(diagnostics: set enabled = false under [diagnostics] in ~/.wizard/config.toml to turn these off)",
    );
    out
}

/// What a server last published for one document.
struct Published {
    seq: u64,
    version: Option<i64>,
    items: Vec<Diag>,
}

/// The diagnostics a server has published, per document URI.
pub struct DiagStore {
    map: Mutex<HashMap<String, Published>>,
    seq: AtomicU64,
    changed: watch::Sender<u64>,
}

impl Default for DiagStore {
    fn default() -> Self {
        Self {
            map: Mutex::default(),
            seq: AtomicU64::new(0),
            changed: watch::channel(0).0,
        }
    }
}

impl DiagStore {
    /// Record a `publishDiagnostics` and wake whoever waits for one.
    pub fn publish(&self, params: &Value) {
        let Some(uri) = params.get("uri").and_then(Value::as_str) else {
            return;
        };
        let items = parse_diagnostics(params);
        let version = params.get("version").and_then(Value::as_i64);
        let seq = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(uri.to_string(), Published { seq, version, items });
        self.changed.send_replace(seq);
    }

    /// The last publish for `uri`: its sequence number and diagnostics.
    pub fn snapshot(&self, uri: &str) -> Option<(u64, Vec<Diag>)> {
        let map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        map.get(uri).map(|p| (p.seq, p.items.clone()))
    }

    /// The sequence number of the last publish for `uri`, 0 for none.
    pub fn seq_of(&self, uri: &str) -> u64 {
        self.snapshot(uri).map_or(0, |(seq, _)| seq)
    }

    fn fresh(&self, uri: &str, after: u64, version: i64) -> Option<u64> {
        let map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        map.get(uri)
            .filter(|p| p.seq > after && p.version.is_none_or(|v| v >= version))
            .map(|p| p.seq)
    }

    /// Wait until `uri` has a publish newer than `after` that is for
    /// `version` or later (or names no version), then a moment for a
    /// follow-up. `false` if `until` passes first.
    pub async fn wait_fresh(&self, uri: &str, after: u64, version: i64, until: Instant) -> bool {
        let mut rx = self.changed.subscribe();
        let mut seen = loop {
            if let Some(seq) = self.fresh(uri, after, version) {
                break seq;
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() || tokio::time::timeout(left, rx.changed()).await.is_err() {
                return false;
            }
        };
        // Servers often publish twice (syntax, then types); take the later one.
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let window = left.min(FOLLOW_UP);
            if window.is_zero() || tokio::time::timeout(window, rx.changed()).await.is_err() {
                return true;
            }
            if let Some(seq) = self.fresh(uri, after, version) {
                seen = seen.max(seq);
            }
        }
    }
}

type Key = (String, PathBuf);

/// Running language servers, one per (server, project root), shared by the
/// `LSP` tool and by diagnostics.
#[derive(Default)]
pub struct Pool {
    slots: Mutex<HashMap<Key, Arc<OnceCell<Arc<Server>>>>>,
    failed: Mutex<HashMap<Key, Instant>>,
}

/// The pool a session's tools share.
pub fn global_pool() -> Arc<Pool> {
    static POOL: OnceLock<Arc<Pool>> = OnceLock::new();
    Arc::clone(POOL.get_or_init(Arc::default))
}

impl Pool {
    fn cell(&self, key: &Key) -> Arc<OnceCell<Arc<Server>>> {
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        if slots
            .get(key)
            .and_then(|cell| cell.get())
            .is_some_and(|server| !server.is_alive())
        {
            // A server that died is started afresh, not talked to forever.
            slots.remove(key);
        }
        Arc::clone(slots.entry(key.clone()).or_default())
    }

    /// The server for `key` if it is up.
    pub fn running(&self, key: &Key) -> Option<Arc<Server>> {
        self.cell(key).get().filter(|s| s.is_alive()).cloned()
    }

    /// The server for `key`, started if it is not up. Concurrent callers wait
    /// for the one start.
    pub async fn ensure(&self, spec: &ServerSpec, root: &Path) -> Result<Arc<Server>, String> {
        let key = (spec.name.clone(), root.to_path_buf());
        let cell = self.cell(&key);
        cell.get_or_try_init(|| Server::start(spec, root))
            .await
            .cloned()
    }

    /// Start the server in a task that outlives the caller, so an edit that
    /// gives up waiting leaves a warm server for the next one.
    fn start_in_background(
        self: &Arc<Self>,
        spec: ServerSpec,
        root: PathBuf,
    ) -> Option<JoinHandle<Result<Arc<Server>, String>>> {
        let key = (spec.name.clone(), root.clone());
        {
            let failed = self.failed.lock().unwrap_or_else(|e| e.into_inner());
            if failed
                .get(&key)
                .is_some_and(|at| at.elapsed() < START_COOLDOWN)
            {
                return None;
            }
        }
        let pool = Arc::clone(self);
        Some(tokio::spawn(async move {
            let result = pool.ensure(&spec, &root).await;
            if let Err(err) = &result {
                tracing::debug!("diagnostics: {} did not start: {err}", spec.name);
                pool.failed
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(key, Instant::now());
            }
            result
        }))
    }
}

/// The `[diagnostics]` table of `config.toml`, read now. A missing or
/// unreadable file, or a table that does not parse, is the defaults.
#[cfg(not(test))]
fn settings() -> DiagnosticsConfig {
    let Ok(path) = crate::config::Config::path() else {
        return DiagnosticsConfig::default();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return DiagnosticsConfig::default();
    };
    settings_from(&text)
}

/// `[diagnostics]` out of the text of a `config.toml`.
pub fn settings_from(text: &str) -> DiagnosticsConfig {
    text.parse::<toml::Table>()
        .ok()
        .and_then(|table| table.get("diagnostics").cloned())
        .and_then(|value| value.try_into().ok())
        .unwrap_or_default()
}

#[cfg(test)]
tokio::task_local! {
    /// The settings a test runs an edit with; without one, diagnostics are
    /// off so that no other test starts a language server.
    pub static TEST_SETTINGS: DiagnosticsConfig;
}

#[cfg(test)]
fn settings() -> DiagnosticsConfig {
    TEST_SETTINGS
        .try_with(Clone::clone)
        .unwrap_or(DiagnosticsConfig {
            enabled: false,
            ..DiagnosticsConfig::default()
        })
}

/// A file about to be edited, with whatever the server knew of it.
pub struct Watch {
    settings: DiagnosticsConfig,
    path: PathBuf,
    shown: String,
    language: String,
    server: Option<Arc<Server>>,
    start: Option<JoinHandle<Result<Arc<Server>, String>>>,
    /// The diagnostics before the edit; `None` when the server has not seen
    /// the file yet.
    baseline: Option<Vec<Diag>>,
    /// The file as it was, to show a server that has not seen it.
    old_text: Option<String>,
}

impl Watch {
    /// Look at `path` before an edit. `None` when diagnostics are off for it
    /// or it has no server. Never waits for a server.
    pub async fn begin(cwd: &Path, path: &Path) -> Option<Watch> {
        let settings = settings();
        if !settings.enabled {
            return None;
        }
        let extension = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{e}"))?;
        let specs = super::candidate_specs(cwd);
        let spec = specs
            .iter()
            .find(|s| s.language_for(&extension).is_some() && on_path(&s.command))?;
        let language = spec.language_for(&extension)?.to_string();
        if settings
            .disabled_languages
            .iter()
            .any(|l| l.eq_ignore_ascii_case(&language))
        {
            return None;
        }
        if std::fs::metadata(path).is_ok_and(|m| m.len() > MAX_DIAG_FILE_BYTES) {
            return None;
        }
        let root = project_root(path, cwd);
        let key = (spec.name.clone(), root.clone());
        let pool = global_pool();
        let server = pool.running(&key);
        let mut start = None;
        if server.is_none() {
            if !settings.start_servers {
                return None;
            }
            start = Some(pool.start_in_background(spec.clone(), root)?);
        }
        let uri = path_to_uri(path);
        let mut baseline = None;
        let mut old_text = None;
        if let Some(server) = &server
            && server.is_open(&uri).await
        {
            baseline = Some(
                server
                    .diags()
                    .snapshot(&uri)
                    .map(|(_, items)| items)
                    .unwrap_or_default(),
            );
        }
        if baseline.is_none() {
            old_text = std::fs::read_to_string(path).ok();
        }
        let shown = path
            .strip_prefix(cwd)
            .unwrap_or(path)
            .display()
            .to_string();
        Some(Watch {
            settings,
            path: path.to_path_buf(),
            shown,
            language,
            server,
            start,
            baseline,
            old_text,
        })
    }

    /// After the edit wrote `new_text`: the new diagnostics, if any. Waits at
    /// most `timeout_ms`.
    pub async fn finish(self, new_text: &str) -> Option<Report> {
        let started = Instant::now();
        let limit = Duration::from_millis(self.settings.timeout_ms);
        let until = started + limit;
        let server = match self.server {
            Some(server) => server,
            None => {
                let handle = self.start?;
                match tokio::time::timeout_at(until.into(), handle).await {
                    Ok(Ok(Ok(server))) => server,
                    _ => {
                        tracing::debug!("diagnostics: {} not ready in time", self.shown);
                        return None;
                    }
                }
            }
        };
        let uri = path_to_uri(&self.path);
        let before = match self.baseline {
            Some(before) => before,
            None => match self.old_text {
                // The server has not seen the file: show it the old text and
                // give it part of the time to say what was wrong already.
                Some(old) => {
                    let share = until.saturating_duration_since(Instant::now()) * 2 / 5;
                    let (_, version) = server
                        .sync_doc(&self.path, &self.language, old)
                        .await
                        .inspect_err(|e| tracing::debug!("diagnostics: {e}"))
                        .ok()?;
                    server
                        .diags()
                        .wait_fresh(&uri, 0, version, Instant::now() + share)
                        .await;
                    server
                        .diags()
                        .snapshot(&uri)
                        .map(|(_, items)| items)
                        .unwrap_or_default()
                }
                None => Vec::new(),
            },
        };
        let seq = server.diags().seq_of(&uri);
        let (_, version) = server
            .sync_doc(&self.path, &self.language, new_text.to_string())
            .await
            .inspect_err(|e| tracing::debug!("diagnostics: {e}"))
            .ok()?;
        if self.settings.notify_save
            && let Err(err) = server.did_save(&uri).await
        {
            tracing::debug!("diagnostics: {err}");
            return None;
        }
        if !server.diags().wait_fresh(&uri, seq, version, until).await {
            tracing::debug!("diagnostics: {} timed out", self.shown);
            return None;
        }
        let (_, after) = server.diags().snapshot(&uri)?;
        let min = Severity::parse(&self.settings.min_severity).unwrap_or(Severity::Warning);
        report(
            &self.shown,
            new_diagnostics(&before, &after),
            min,
            self.settings.max_items,
        )
    }
}

#[cfg(test)]
mod tests;
