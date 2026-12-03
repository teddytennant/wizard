//! Rows that reach an open picker after it has painted.
//!
//! `/resume` and `/model` open at once and fill in as the rows are read: past
//! sessions newest first, one file at a time, and the model list when the
//! provider answers. Rows are only ever appended, so one that arrives late
//! cannot move the selection or change what Enter picks. Closing the picker
//! drops its [`Feed`], which stops the reading.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::{CLAUDE_ROW, PickerItem, PickerKind};
use crate::tui::event::Event;

/// What a picker's title ends with while rows are still coming.
pub(crate) const LOADING: &str = " · loading…";

/// The reading behind an open picker. Dropping it stops the reading.
#[derive(Debug)]
pub struct Feed {
    /// Which picker this is, so rows for one that has since closed (or been
    /// replaced) are not added to another.
    pub id: u64,
    pub kind: PickerKind,
    cancel: Arc<AtomicBool>,
    task: Option<tokio::task::AbortHandle>,
}

impl Feed {
    pub fn new(id: u64, kind: PickerKind) -> Self {
        Self {
            id,
            kind,
            cancel: Arc::new(AtomicBool::new(false)),
            task: None,
        }
    }

    /// The flag a reader polls; set when the picker closes.
    pub fn cancelled(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancel)
    }

    /// Abort `task` too when the picker closes.
    pub fn abort_with(&mut self, task: tokio::task::AbortHandle) {
        self.task = Some(task);
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

/// A batch of rows for picker `feed`; `done` on the last one.
pub(crate) fn rows(feed: u64, rows: Vec<PickerItem>, done: bool) -> Event {
    Event::PickerRows {
        feed,
        rows,
        done,
        notice: None,
    }
}

/// Collects rows and sends them in batches: the first as soon as there is a
/// screenful, then every [`EVERY`], so the rows show at once without a redraw
/// for every one of ten thousand.
struct Batcher<'a> {
    feed: u64,
    tx: &'a tokio::sync::mpsc::Sender<Event>,
    pending: Vec<PickerItem>,
    sent_any: bool,
    last: Instant,
}

/// Rows in a first batch: a screenful, or what there is after
/// [`FIRST_WITHIN`].
const FIRST: usize = 40;
const FIRST_WITHIN: Duration = Duration::from_millis(30);
/// How often later batches go.
const EVERY: Duration = Duration::from_millis(100);

impl Batcher<'_> {
    /// Queue a row; false when nobody is listening any more.
    fn push(&mut self, row: PickerItem) -> bool {
        self.pending.push(row);
        let due = if self.sent_any {
            self.last.elapsed() >= EVERY
        } else {
            self.pending.len() >= FIRST || self.last.elapsed() >= FIRST_WITHIN
        };
        !due || self.flush(false)
    }

    fn flush(&mut self, done: bool) -> bool {
        self.sent_any = true;
        self.last = Instant::now();
        let batch = std::mem::take(&mut self.pending);
        self.tx.blocking_send(rows(self.feed, batch, done)).is_ok()
    }
}

/// Read the `/resume` rows on the calling thread and send them to picker
/// `feed`: Wizard's own sessions newest first (unless `sessions` is `None`,
/// for `/resume-claude`), then the ones Claude Code recorded for `cwd`. Each row reads only what it shows (see
/// [`crate::agent::session::summarize`] and
/// [`crate::claude::session::preview_file`]). Stops when `cancel` is set.
pub(crate) fn read_resume_rows(
    feed: u64,
    sessions: Option<&Path>,
    cwd: &str,
    current: &str,
    cancel: &AtomicBool,
    tx: &tokio::sync::mpsc::Sender<Event>,
) {
    let mut out = Batcher {
        feed,
        tx,
        pending: Vec::new(),
        sent_any: false,
        last: Instant::now(),
    };
    let now = crate::llm::usage::unix_now();
    let age = |path: &Path| {
        let modified = path.metadata().and_then(|meta| meta.modified()).ok();
        let unix = modified
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(now, |since| since.as_secs());
        crate::agent::session_registry::relative_age(unix, now)
    };
    let wizard = sessions.map(crate::agent::session::files_newest_first);
    for (id, path) in wizard.unwrap_or_default() {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let Some(session) = crate::agent::session::summarize(&id, &path) else {
            continue;
        };
        let row = PickerItem {
            detail: format!("{} · {}", session.summary, age(&path)),
            current: session.id == current,
            value: session.id,
        };
        if !out.push(row) {
            return;
        }
    }
    if let Some(projects) = crate::claude::import::claude_projects_dir() {
        let (paths, verify_cwd): (Vec<PathBuf>, bool) =
            crate::claude::session::session_paths(&projects, cwd);
        for path in paths {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let Some(preview) = crate::claude::session::preview_file(&path)
                .filter(|preview| crate::claude::session::belongs(preview, cwd, verify_cwd))
            else {
                continue;
            };
            // In `/resume` a Claude row is marked and its value tagged; in
            // `/resume-claude` every row is one.
            let row = match sessions {
                Some(_) => PickerItem {
                    detail: format!("claude · {} · {}", preview.title, age(&path)),
                    current: false,
                    value: format!("{CLAUDE_ROW}{}", preview.session_id),
                },
                None => PickerItem {
                    detail: format!("{} · {}", preview.title, age(&path)),
                    current: false,
                    value: preview.session_id,
                },
            };
            if !out.push(row) {
                return;
            }
        }
    }
    out.flush(true);
}
