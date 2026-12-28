//! JSONL session persistence under `~/.wizard/sessions/<timestamp>.jsonl`.
//! One [`SessionRecord`] per line, appended after each message lands.
//! Turn boundaries are marked by interleaved [`TurnMarker`] lines so
//! `/rewind` can truncate history at a turn; files without markers (older
//! sessions) still load.

use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::llm::{ChatMessage, Role};
use crate::platform::lockfile::Shared;

/// One line of a session file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionRecord {
    pub timestamp: DateTime<Utc>,
    pub message: ChatMessage,
    /// True for injected system context (background-task notes, subagent
    /// reports, hook output) that must replay into history on resume,
    /// unlike the system prompt, which is recomposed fresh. Old files
    /// (no field) default to false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub system_note: bool,
    /// Set on a compaction note: how many of the messages before it were
    /// still in context when it was written. The note stands for everything
    /// older, so [`Session::load_history`] starts from the last record that
    /// has this. The older records stay in the file for the transcript.
    ///
    /// A count and not a copy of those messages, because they are already in
    /// the file and some carry images. An older Wizard ignores the field and
    /// loads the whole file, as it always did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keeps: Option<usize>,
    /// Set on a reply whose prompt the provider put a size on. A resume reads
    /// the last one back for the context gauge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sized: Option<PromptSize>,
}

/// What the provider said a prompt was, beside Wizard's own estimate of the
/// same prompt. A subscription's count can be twice the estimate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptSize {
    pub reported: u64,
    pub estimate: u64,
    /// `provider/model`, since another one counts differently.
    pub model: String,
}

impl PromptSize {
    /// `estimate`, corrected by how far off the estimate was last time. Left
    /// alone for another model, and when the two counts are so far apart that
    /// one of them is not counting the whole prompt.
    pub fn scale(&self, estimate: u64, model: &str) -> u64 {
        let ratio = self.reported as f64 / self.estimate as f64;
        if self.model != model || !(0.5..=4.0).contains(&ratio) {
            return estimate;
        }
        (estimate as f64 * ratio).round() as u64
    }
}

/// Format version written into every new [`SessionHeader`].
///
/// `1` is the content-block format: `ChatMessage.content` is a block array
/// and tool calls carry provider ids. A header with no `version` (or `0`) is
/// a file from before that, whose messages have a string `content` and
/// sibling `tool_calls`/`tool_name`/`images` fields;
/// [`ChatMessage`]'s deserializer reads both and
/// [`assign_legacy_tool_call_ids`] pairs the old files' call ids up on load.
pub const SESSION_FORMAT_VERSION: u32 = 1;

/// The session file's first line: metadata about the session itself.
/// Old files have none.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionHeader {
    pub timestamp: DateTime<Utc>,
    /// Working directory the session was started in, so `--resume` in one
    /// project cannot replay another project's conversation.
    pub cwd: String,
    /// Format the rest of the file is written in
    /// ([`SESSION_FORMAT_VERSION`]).
    ///
    /// `#[serde(default)]` is load-bearing, not tidiness. [`SessionLine`] is
    /// `#[serde(untagged)]` and discriminated purely by which keys are
    /// present, so a *required* field here would make every header written
    /// before this release fail to parse as a header. It would then fall
    /// through to the other variants, fail those too, and be dropped as a
    /// corrupt line, taking the recorded `cwd` with it: `--resume` would stop
    /// telling one project's sessions from another's. Absent means `0`, the
    /// pre-block format.
    #[serde(default)]
    pub version: u32,
}

/// A turn-boundary line, written just before the turn's user message. Anchors
/// [`Session::truncate_after`] and labels the `/rewind` picker.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnMarker {
    pub timestamp: DateTime<Utc>,
    /// Checkpoint turn id (monotonic per project, see
    /// [`crate::agent::checkpoint::CheckpointStore::begin_turn`]).
    pub turn: u64,
    /// First line of the user prompt that started the turn (truncated).
    #[serde(default)]
    pub prompt: String,
}

/// Any kind of session line. Untagged: a marker has a `turn` field, a header
/// has `cwd`, a message record has `message`, old files (messages only, or
/// messages + markers) parse unchanged.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
enum SessionLine {
    Marker(TurnMarker),
    Header(SessionHeader),
    Message(SessionRecord),
}

/// One parsed session line, publicly enumerable in file order, the GUI's
/// transcript replay needs messages *and* turn markers interleaved, which
/// `Session::load_messages` discards. See [`Session::entries`].
#[derive(Debug, Clone)]
pub enum SessionEntry {
    Header(SessionHeader),
    Marker(TurnMarker),
    Message(SessionRecord),
}

/// Cap on the prompt snippet stored in a [`TurnMarker`].
const MARKER_PROMPT_CHARS: usize = 120;

/// Read the last `n` message lines of session `id` for the dashboard peek
/// panel, as `(role, text)` pairs in file order. Only the tail of the file is
/// read (bounded by `PEEK_TAIL_BYTES`) so a huge transcript stays cheap to
/// poll, and each message's text is clipped to `PEEK_MSG_CHARS`. Best-effort:
/// any error (no such session, unreadable, corrupt) yields an empty vec.
pub fn peek(id: &str, n: usize) -> Vec<(String, String)> {
    use std::io::{Read, Seek, SeekFrom};

    /// Read at most this many bytes from the end of the session file.
    const PEEK_TAIL_BYTES: u64 = 96 * 1024;
    /// Clip each message's text so one huge tool result can't dominate.
    const PEEK_MSG_CHARS: usize = 4000;

    let Ok(dir) = crate::config::Config::sessions_dir() else {
        return Vec::new();
    };
    let Ok(mut file) = std::fs::File::open(dir.join(format!("{id}.jsonl"))) else {
        return Vec::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let seeked = len > PEEK_TAIL_BYTES;
    if seeked && file.seek(SeekFrom::Start(len - PEEK_TAIL_BYTES)).is_err() {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    if file.read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    // The seek may land mid-codepoint; lossily decode and drop the first
    // (partial) line.
    let text = String::from_utf8_lossy(&bytes);
    let mut messages = Vec::new();
    let mut lines = text.lines();
    if seeked {
        lines.next();
    }
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(SessionLine::Message(record)) = serde_json::from_str::<SessionLine>(line) {
            let role = format!("{:?}", record.message.role).to_lowercase();
            let mut content = record.message.text();
            if content.chars().count() > PEEK_MSG_CHARS {
                content = content.chars().take(PEEK_MSG_CHARS).collect::<String>() + " …";
            }
            messages.push((role, content));
        }
    }
    let start = messages.len().saturating_sub(n);
    messages.split_off(start)
}

/// One past session, summarized for the `/resume` picker.
#[derive(Debug, Clone)]
pub struct SessionSummary {
    /// Session id (filename stem), used to reopen the file.
    pub id: String,
    /// The session's name, its first turn's prompt, or its first user line,
    /// clipped to one line of [`SUMMARY_CHARS`].
    pub summary: String,
    /// Working directory recorded in the session header; `None` for old
    /// files. The `/resume` picker can show it (and flag foreign projects).
    pub cwd: Option<String>,
}

/// Longest summary a row keeps, in characters.
const SUMMARY_CHARS: usize = 200;

/// List past sessions in `dir`, last written first, skipping empty ones (no
/// message records). Best-effort: unreadable or corrupt files are dropped.
pub fn summaries(dir: &Path) -> Vec<SessionSummary> {
    files_newest_first(dir)
        .into_iter()
        .filter_map(|(id, path)| summarize(&id, &path))
        .collect()
}

/// The `limit` non-empty sessions other than `skip` written to last.
/// Unlike [`summaries`] it stops reading once it has them, so the cost does
/// not grow with the number of sessions on disk; the welcome card calls this
/// before the first paint.
pub fn recent_summaries(dir: &Path, limit: usize, skip: &str) -> Vec<SessionSummary> {
    files_newest_first(dir)
        .iter()
        .filter(|(id, _)| id != skip)
        .filter_map(|(id, path)| summarize(id, path))
        .take(limit)
        .collect()
}

/// `(id, path)` of every `.jsonl` file in `dir`, the one written to last
/// first; empty if it cannot be read. Nothing is opened, so a caller can
/// summarize them one at a time and stop when it has enough.
pub fn files_newest_first(dir: &Path) -> Vec<(String, PathBuf)> {
    sessions_by_last_write(dir)
        .into_iter()
        .map(|(_, id, path)| (id, path))
        .collect()
}

/// [`files_newest_first`] with the time each was last written to.
///
/// Not the order of the ids: a resumed session, or one named with
/// `--session-id`, is as new as its last message. Two writes within one tick
/// of the filesystem clock fall back to the id, where a second session in the
/// same second sorts after the first.
pub fn sessions_by_last_write(dir: &Path) -> Vec<(SystemTime, String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<(SystemTime, String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "jsonl") {
                return None;
            }
            let id = path.file_stem()?.to_string_lossy().into_owned();
            let written = std::fs::metadata(&path)
                .and_then(|meta| meta.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            Some((written, id, path))
        })
        .collect();
    files.sort_by(|a, b| (b.0, &b.1).cmp(&(a.0, &a.1)));
    files
}

/// Summarize one session file; `None` if it is unreadable or holds nothing
/// said in it.
///
/// Reads from the top only until the first user message, which is all a row
/// shows: the header's `cwd` and a turn marker come before it. A long session
/// costs the same as a short one, and the lines before that message are not
/// decoded past their keys.
pub fn summarize(id: &str, path: &Path) -> Option<SessionSummary> {
    /// Just enough of a line to tell what it is. An untagged
    /// [`SessionLine`] would try every variant on every line, building a
    /// whole message each time.
    #[derive(Deserialize)]
    struct Peek {
        cwd: Option<String>,
        turn: Option<serde::de::IgnoredAny>,
        #[serde(default)]
        prompt: String,
        message: Option<PeekMessage>,
        #[serde(default)]
        system_note: bool,
    }
    #[derive(Deserialize)]
    struct PeekMessage {
        role: Role,
    }

    let file = std::fs::File::open(path).ok()?;
    let mut marker_prompt: Option<String> = None;
    let mut first_user: Option<String> = None;
    let mut said = false;
    let mut cwd: Option<String> = None;
    for line in lossy_lines(file).map_while(Result::ok) {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(peek) = serde_json::from_str::<Peek>(&line) else {
            continue;
        };
        if let Some(message) = peek.message {
            // System notes (hook context, background-task notes) are not
            // conversation: a session holding nothing else has had nothing
            // said in it, and listing it as "(no prompt)" is noise in both
            // the /resume picker and the GUI sidebar.
            if message.role == Role::System || peek.system_note {
                continue;
            }
            said = true;
            if message.role == Role::User {
                if let Ok(SessionLine::Message(record)) = serde_json::from_str(&line) {
                    let text = record.message.text();
                    let typed = match crate::agent::parse_bash_record(&text) {
                        Some((command, _)) => format!("!{command}"),
                        None => text,
                    };
                    first_user = typed.lines().next().map(str::to_string);
                }
                break;
            }
        } else if peek.turn.is_some() {
            if marker_prompt.is_none() && !peek.prompt.is_empty() {
                marker_prompt = Some(peek.prompt);
            }
        } else if cwd.is_none() {
            cwd = peek.cwd;
        }
    }
    if !said {
        return None;
    }
    let summary = crate::claude::session_flags::name_for(path)
        .or(marker_prompt)
        .or(first_user)
        .unwrap_or_else(|| "(no prompt)".to_string());
    let summary = match summary.char_indices().nth(SUMMARY_CHARS) {
        Some((end, _)) => format!("{}…", &summary[..end]),
        None => summary,
    };
    Some(SessionSummary {
        id: id.to_string(),
        summary,
        cwd,
    })
}

/// Handle to one session file. Append-only; cheap to clone the path out of.
#[derive(Debug, Clone)]
pub struct Session {
    /// Session id (the filename stem, e.g. `2026-06-09T13-45-02`).
    pub id: String,
    path: PathBuf,
    /// Working directory recorded in the file header; `None` for old files.
    cwd: Option<String>,
    /// Says to other processes that the session is open here; see [`Session::hold`].
    mark: Option<std::sync::Arc<Shared>>,
}

impl Session {
    /// Create a new session file `<dir>/<timestamp>.jsonl`, creating `dir`
    /// if needed. Ids have 1-second resolution, so on collision (two
    /// sessions in the same second) a `-NNN` suffix disambiguates instead
    /// of truncating the earlier file. The current working directory is
    /// recorded in a header line so resume can filter by project.
    pub fn create(dir: &Path) -> Result<Self> {
        let cwd = std::env::current_dir()
            .ok()
            .map(|path| path.display().to_string());
        Self::create_with_cwd(dir, cwd)
    }

    /// [`Session::create`] with an explicit working directory recorded in
    /// the header instead of the process cwd, the GUI server runs tasks in
    /// workspaces other than its own.
    pub fn create_in(dir: &Path, cwd: &Path) -> Result<Self> {
        Self::create_with_cwd(dir, Some(cwd.display().to_string()))
    }

    /// [`Session::create`] under a chosen id (`--session-id`). Fails when a
    /// session with that id is already on disk.
    pub fn create_with_id(dir: &Path, id: &str) -> Result<Self> {
        let plain = !id.is_empty()
            // `..` would name a directory above the per-session ones.
            && !id.starts_with('.')
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        if !plain {
            anyhow::bail!(crate::cli::Refused(format!(
                "a session id is letters, digits, '-', '_' and '.', and does not start with \
                 '.', got '{id}'"
            )));
        }
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let cwd = std::env::current_dir()
            .ok()
            .map(|path| path.display().to_string());
        let path = dir.join(format!("{id}.jsonl"));
        let mut file = match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                anyhow::bail!(crate::cli::Refused(format!(
                    "session id '{id}' is already in use"
                )))
            }
            Err(err) => return Err(err).with_context(|| format!("creating {}", path.display())),
        };
        if let Some(cwd) = &cwd {
            let header = SessionHeader {
                timestamp: Utc::now(),
                cwd: cwd.clone(),
                version: SESSION_FORMAT_VERSION,
            };
            let line = serde_json::to_string(&header).context("serializing session header")?;
            writeln!(file, "{line}").with_context(|| format!("writing {}", path.display()))?;
        }
        Ok(Self {
            id: id.to_string(),
            path,
            cwd,
            mark: None,
        })
    }

    /// A new session in `dir` holding a copy of this one's file, under `id`
    /// or a fresh timestamp id (`--fork-session`, `/branch`).
    pub fn fork(&self, dir: &Path, id: Option<&str>) -> Result<Self> {
        let copy = match id {
            Some(id) => Self::create_with_id(dir, id)?,
            None => Self::create(dir)?,
        };
        crate::platform::paths::copy_as_new(&self.path, &copy.path)
            .with_context(|| format!("copying {}", self.path.display()))?;
        Ok(Self::from_path(copy.path))
    }

    fn create_with_cwd(dir: &Path, cwd: Option<String>) -> Result<Self> {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let stamp = Utc::now().format("%Y-%m-%dT%H-%M-%S").to_string();
        for attempt in 0u32..1000 {
            let id = if attempt == 0 {
                stamp.clone()
            } else {
                // Zero-padded so lexical order stays chronological.
                format!("{stamp}-{:03}", attempt + 1)
            };
            let path = dir.join(format!("{id}.jsonl"));
            let mut file = match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => file,
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(err).with_context(|| format!("creating {}", path.display()));
                }
            };
            if let Some(cwd) = &cwd {
                let header = SessionHeader {
                    timestamp: Utc::now(),
                    cwd: cwd.clone(),
                    version: SESSION_FORMAT_VERSION,
                };
                let line = serde_json::to_string(&header).context("serializing session header")?;
                writeln!(file, "{line}").with_context(|| format!("writing {}", path.display()))?;
            }
            return Ok(Self {
                id,
                path,
                cwd,
                mark: None,
            });
        }
        anyhow::bail!(
            "could not create a unique session file in {}",
            dir.display()
        )
    }

    /// Open the session in `dir` written to last (for `--resume`). Sessions
    /// recorded under the current working directory win; files without a
    /// recorded cwd (old format) are the fallback. Another project's
    /// sessions are never resumed. `None` when nothing qualifies.
    pub fn open_latest(dir: &Path) -> Result<Option<Self>> {
        if !dir.is_dir() {
            return Ok(None);
        }
        std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))?;
        let here = std::env::current_dir()
            .ok()
            .map(|path| path.display().to_string());
        let mut legacy: Option<PathBuf> = None;
        for (_, path) in files_newest_first(dir) {
            match (read_header_cwd(&path), &here) {
                (Some(cwd), Some(here)) if &cwd == here => return Ok(Some(Self::from_path(path))),
                // Another project's session: never a resume candidate.
                (Some(_), Some(_)) => {}
                // No recorded cwd (old file), or our own cwd is unknowable:
                // fall back on recency alone.
                _ => {
                    legacy.get_or_insert(path);
                }
            }
        }
        Ok(legacy.map(Self::from_path))
    }

    /// Open a specific session by id (its filename stem), for `/resume`.
    /// `None` when `id` is empty or no such file exists.
    pub fn open_by_id(dir: &Path, id: &str) -> Result<Option<Self>> {
        if id.is_empty() {
            return Ok(None);
        }
        let path = dir.join(format!("{id}.jsonl"));
        Ok(path.is_file().then(|| Self::from_path(path)))
    }

    fn from_path(path: PathBuf) -> Self {
        let id = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        let cwd = read_header_cwd(&path);
        Self {
            id,
            path,
            cwd,
            mark: None,
        }
    }

    /// Have the session count as open for as long as this handle, or a clone of it, lives.
    pub fn hold(&mut self) {
        self.mark = Shared::hold(&self.path);
    }

    /// Whether another process has the session open, as far as can be told.
    pub fn open_elsewhere(&self) -> bool {
        Shared::hold(&self.path).is_some_and(|mark| !mark.alone())
    }

    /// File this session persists to.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Working directory this session was started in, when recorded (old
    /// files have none). Surfaced by the `/resume` picker.
    pub fn cwd(&self) -> Option<&str> {
        self.cwd.as_deref()
    }

    /// Append one message as a JSONL record.
    pub fn append(&self, message: &ChatMessage) -> Result<()> {
        self.append_record(message, false, None, None)
    }

    /// [`Session::append`] for a reply, with the size of the prompt it answered.
    pub fn append_reply(&self, message: &ChatMessage, sized: Option<PromptSize>) -> Result<()> {
        self.append_record(message, false, None, sized)
    }

    /// The last [`PromptSize`] written here.
    pub fn last_prompt_size(&self) -> Option<PromptSize> {
        let entries = self.entries().ok()?;
        entries.into_iter().rev().find_map(|entry| match entry {
            SessionEntry::Message(record) => record.sized,
            _ => None,
        })
    }

    /// Append an injected system message (background-task note, subagent
    /// report, hook output) flagged so [`Session::load_history`] replays it
    /// on resume instead of dropping it like a stale system prompt.
    pub fn append_system_note(&self, message: &ChatMessage) -> Result<()> {
        self.append_record(message, true, None, None)
    }

    /// Append a compaction note that left the last `keeps` messages in
    /// context ([`SessionRecord::keeps`]). One record, so a kill mid-write
    /// leaves a torn line that load skips and the session loads as it was
    /// before the pass.
    pub fn append_compaction(&self, note: &ChatMessage, keeps: usize) -> Result<()> {
        self.append_record(note, true, Some(keeps), None)
    }

    fn append_record(
        &self,
        message: &ChatMessage,
        system_note: bool,
        keeps: Option<usize>,
        sized: Option<PromptSize>,
    ) -> Result<()> {
        let record = SessionRecord {
            timestamp: Utc::now(),
            message: message.clone(),
            system_note,
            keeps,
            sized,
        };
        let mut file = self.open_for_append()?;
        let line = serde_json::to_string(&record).context("serializing session record")?;
        writeln!(file, "{line}").with_context(|| format!("writing {}", self.path.display()))?;
        Ok(())
    }

    /// Append a turn-boundary marker. `prompt` is reduced to its first line,
    /// capped at [`MARKER_PROMPT_CHARS`] characters.
    pub fn append_marker(&self, turn: u64, prompt: &str) -> Result<()> {
        let snippet: String = prompt
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(MARKER_PROMPT_CHARS)
            .collect();
        let marker = TurnMarker {
            timestamp: Utc::now(),
            turn,
            prompt: snippet,
        };
        let mut file = self.open_for_append()?;
        let line = serde_json::to_string(&marker).context("serializing turn marker")?;
        writeln!(file, "{line}").with_context(|| format!("writing {}", self.path.display()))?;
        Ok(())
    }

    /// Open the session file for appending, after sealing a trailing partial
    /// line.
    ///
    /// A kill mid-`writeln` leaves the last record without its newline. The
    /// next append would then glue onto that fragment, so load skips both the
    /// torn record and the one that followed it. Finishing the line first
    /// keeps them apart: a record that only lost its newline parses, and a
    /// half-written one is one corrupt line that load already skips.
    fn open_for_append(&self) -> Result<std::fs::File> {
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&self.path)
            .with_context(|| format!("opening {}", self.path.display()))?;
        seal_torn_tail(&mut file)?;
        Ok(file)
    }

    /// Every line of this session in file order, header, turn markers, and
    /// message records interleaved as written. Corrupt lines are skipped.
    /// Powers the GUI's transcript replay, which renders turn boundaries
    /// between messages.
    pub fn entries(&self) -> Result<Vec<SessionEntry>> {
        let file = std::fs::File::open(&self.path)
            .with_context(|| format!("opening {}", self.path.display()))?;
        let mut entries = Vec::new();
        for line in lossy_lines(file) {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<SessionLine>(&line) {
                Ok(SessionLine::Header(header)) => entries.push(SessionEntry::Header(header)),
                Ok(SessionLine::Marker(marker)) => entries.push(SessionEntry::Marker(marker)),
                Ok(SessionLine::Message(record)) => entries.push(SessionEntry::Message(record)),
                Err(err) => tracing::warn!("skipping corrupt session line: {err}"),
            }
        }
        Ok(entries)
    }

    /// Load all messages back (for `--resume`). Turn markers, the header,
    /// and corrupt lines are skipped.
    #[cfg(test)]
    pub fn load_messages(&self) -> Result<Vec<ChatMessage>> {
        let file = std::fs::File::open(&self.path)
            .with_context(|| format!("opening {}", self.path.display()))?;
        let mut messages = Vec::new();
        for line in lossy_lines(file) {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<SessionLine>(&line) {
                Ok(SessionLine::Message(record)) => messages.push(record.message),
                Ok(SessionLine::Marker(_) | SessionLine::Header(_)) => {}
                Err(err) => tracing::warn!("skipping corrupt session line: {err}"),
            }
        }
        Ok(messages)
    }

    /// Load the context a resumed agent continues from: the last compaction
    /// note, the messages it kept, and everything written since. A session
    /// that never compacted (or was written before notes recorded what they
    /// kept) is the whole file.
    ///
    /// System-note records replay as System messages, plain System records
    /// (stale system prompts persisted by old versions) are dropped, and
    /// assistant tool calls left without results (crash, interrupt) are
    /// answered with synthesized placeholders so providers accept the history.
    pub fn load_history(&self) -> Result<Vec<ChatMessage>> {
        self.load(true)
    }

    /// [`Session::load_history`] without the cut at the last compaction:
    /// every message of the conversation, for a surface that replays it.
    pub fn load_full_history(&self) -> Result<Vec<ChatMessage>> {
        self.load(false)
    }

    fn load(&self, from_last_compaction: bool) -> Result<Vec<ChatMessage>> {
        let file = std::fs::File::open(&self.path)
            .with_context(|| format!("opening {}", self.path.display()))?;
        let mut messages = Vec::new();
        for line in lossy_lines(file) {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<SessionLine>(&line) {
                Ok(SessionLine::Message(record)) => match record.keeps {
                    Some(keeps) if from_last_compaction => {
                        messages = compacted(messages, record.message, keeps);
                    }
                    _ if record.message.role != Role::System || record.system_note => {
                        messages.push(record.message);
                    }
                    _ => {}
                },
                Ok(SessionLine::Marker(_) | SessionLine::Header(_)) => {}
                Err(err) => tracing::warn!("skipping corrupt session line: {err}"),
            }
        }
        // Pre-v2 files carry no tool-call ids at all; give them one before
        // anything downstream tries to correlate by them.
        assign_legacy_tool_call_ids(&mut messages);
        let repaired = repair_dangling_tool_calls(&mut messages);
        if repaired > 0 {
            tracing::warn!(
                "session {}: synthesized {repaired} missing tool result(s) from an interrupted run",
                self.path.display()
            );
        }
        Ok(messages)
    }

    /// All turn markers in this session, in file order. Old-format files
    /// (no markers) yield an empty vec.
    pub fn turn_markers(&self) -> Result<Vec<TurnMarker>> {
        let file = std::fs::File::open(&self.path)
            .with_context(|| format!("opening {}", self.path.display()))?;
        let mut markers = Vec::new();
        for line in lossy_lines(file) {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(SessionLine::Marker(marker)) = serde_json::from_str::<SessionLine>(&line) {
                markers.push(marker);
            }
        }
        Ok(markers)
    }

    /// Drop turn `turn_id` and everything after it: the file is cut at the
    /// first marker with `turn >= turn_id` (`>=` so a rewind survives gaps
    /// in the marker sequence). Old-format files without markers are left
    /// unchanged. Returns true when the file was truncated.
    pub fn truncate_after(&self, turn_id: u64) -> Result<bool> {
        let bytes = std::fs::read(&self.path)
            .with_context(|| format!("reading {}", self.path.display()))?;
        let raw = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = raw.lines().collect();
        let cut = lines.iter().position(|line| {
            matches!(
                serde_json::from_str::<SessionLine>(line),
                Ok(SessionLine::Marker(marker)) if marker.turn >= turn_id
            )
        });
        let Some(cut) = cut else {
            return Ok(false);
        };
        let mut kept = lines[..cut].join("\n");
        if !kept.is_empty() {
            kept.push('\n');
        }
        // Write beside the file and rename over it: `fs::write` truncates
        // first, so a kill mid-rewind would leave the whole history cut short.
        let tmp = self.path.with_extension("jsonl.tmp");
        std::fs::write(&tmp, kept).with_context(|| format!("writing {}", tmp.display()))?;
        std::fs::rename(&tmp, &self.path)
            .with_context(|| format!("replacing {}", self.path.display()))?;
        if let Some(mark) = &self.mark {
            mark.moved();
        }
        Ok(true)
    }
}

/// The context a compaction left: `note`, then the last `keeps` of the
/// `messages` loaded before it.
///
/// The count was taken from the history in memory, and the file can disagree
/// with that by a message: a placeholder a load synthesized for a call a crash
/// left unanswered, a record that failed to write, a line torn by a kill,
/// `/ultra` guidance that is never written. The tail is then a message longer
/// or shorter than it was, which is harmless except when it opens on a tool
/// result whose call was cut away. Providers reject that, so leading tool
/// results are dropped.
///
/// Dangling calls are not repaired here but at the end of the load, as always:
/// the `compact` tool writes its note while its own batch is unanswered, and
/// those results are the next record in the file.
fn compacted(mut messages: Vec<ChatMessage>, note: ChatMessage, keeps: usize) -> Vec<ChatMessage> {
    let tail = messages.split_off(messages.len().saturating_sub(keeps));
    let mut context = vec![note];
    context.extend(tail.into_iter().skip_while(|m| m.role == Role::Tool));
    context
}

/// The lines of `file`, with bytes that are not UTF-8 replaced rather than
/// failing the read: a write torn through a multi-byte character leaves one
/// such line, and it must cost that line, not the whole session.
fn lossy_lines(file: std::fs::File) -> impl Iterator<Item = std::io::Result<String>> {
    BufReader::new(file).split(b'\n').map(|line| {
        line.map(|bytes| {
            let line = String::from_utf8_lossy(&bytes);
            line.strip_suffix('\r').unwrap_or(&line).to_string()
        })
    })
}

/// If `file` does not end in a newline, write one.
///
/// `O_APPEND` ignores the seek position for the write, so the newline lands
/// at the end even after the read that looked at the last byte.
fn seal_torn_tail(file: &mut std::fs::File) -> Result<()> {
    let len = file
        .metadata()
        .context("reading the session file length")?
        .len();
    if len == 0 {
        return Ok(());
    }
    file.seek(SeekFrom::End(-1))
        .context("seeking the session file tail")?;
    let mut last = [0u8; 1];
    file.read_exact(&mut last)
        .context("reading the session file tail")?;
    if last[0] == b'\n' {
        return Ok(());
    }
    file.write_all(b"\n")
        .context("sealing a torn session line")?;
    Ok(())
}

/// The cwd recorded in a session file's header line, if any. Only the first
/// few lines are scanned (the header is written first; old files have none).
fn read_header_cwd(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    for line in BufReader::new(file).lines().map_while(Result::ok).take(3) {
        if let Ok(SessionLine::Header(header)) = serde_json::from_str::<SessionLine>(&line) {
            return Some(header.cwd);
        }
    }
    None
}

/// Placeholder result content synthesized for a tool call whose real result
/// never landed (crash or interrupt mid-batch).
///
/// It must not say "not executed", which Wizard cannot know: the call was in
/// flight, and after a SIGKILL its command may still be running. A model told
/// it never ran runs it again, on top of the first one.
pub(crate) const INTERRUPTED_TOOL_RESULT: &str = "(interrupted: the run stopped while this call \
    was in flight, so it may have run partly or fully. Check before you repeat it.)";

/// The user message that follows a reply cut short by an interrupt, in the
/// words the placeholder above uses. [`turn::request`](super::turn::request)
/// sends it together with what the user says next.
pub(crate) const INTERRUPTED_REPLY: &str = "(interrupted: the run stopped while this reply \
    was being written, so what is above is unfinished.)";

/// Answer every assistant tool call that has no tool result with a
/// synthesized placeholder, in place, matched by call id.
///
/// A batch's results all live on one `Tool`-role message, so the group after
/// an assistant turn is every `Tool` message before the *next* assistant
/// turn (system notes and the user message a tool's images ride back on may
/// interleave), and what is missing is whichever call ids no result block
/// names. The placeholders join the group's first `Tool` message when there
/// is one, so a half-answered batch stays one message in the one position
/// Anthropic accepts; otherwise that message is created there.
///
/// Returns how many results were synthesized.
pub(crate) fn repair_dangling_tool_calls(messages: &mut Vec<ChatMessage>) -> usize {
    let mut repaired = 0;
    let mut i = 0;
    while i < messages.len() {
        let calls: Vec<(String, String)> = messages[i]
            .tool_calls()
            .into_iter()
            .map(|call| (call.id.clone(), call.function.name.clone()))
            .collect();
        if messages[i].role != Role::Assistant || calls.is_empty() {
            i += 1;
            continue;
        }
        // The tool messages answering this turn, and the ids they cover. Only
        // the next *assistant* turn ends the group: a system note (hook
        // context, a background-task report) and a user message (the payload
        // a tool's images ride back on) both land inside one, and treating
        // either as the end would report a result that is right there as
        // missing and answer the same call twice.
        let mut answered: Vec<String> = Vec::new();
        let mut first_result: Option<usize> = None;
        let mut j = i + 1;
        while j < messages.len() && answered.len() < calls.len() {
            match messages[j].role {
                Role::Assistant => break,
                Role::Tool => {
                    answered.extend(
                        messages[j]
                            .tool_results()
                            .into_iter()
                            .map(|result| result.tool_use_id.clone()),
                    );
                    first_result.get_or_insert(j);
                }
                Role::System | Role::User => {}
            }
            j += 1;
        }
        let missing: Vec<(String, String)> = calls
            .into_iter()
            .filter(|(id, _)| !answered.contains(id))
            .collect();
        repaired += missing.len();
        if !missing.is_empty() {
            // The placeholders join the batch's *first* result message, which
            // is the one immediately following the assistant turn: the only
            // place Anthropic accepts results for it. With nothing answered
            // at all, that message is created there.
            match first_result {
                Some(index) => {
                    for (id, name) in missing {
                        messages[index].push_tool_result(id, name, INTERRUPTED_TOOL_RESULT);
                    }
                }
                None => {
                    let mut message = ChatMessage::new(Role::Tool, Vec::new());
                    for (id, name) in missing {
                        message.push_tool_result(id, name, INTERRUPTED_TOOL_RESULT);
                    }
                    messages.insert(i + 1, message);
                    j += 1;
                }
            }
        }
        i = j.max(i + 1);
    }
    repaired
}

/// Give the tool calls and results read out of a **pre-v2** session file the
/// ids they never carried, in place.
///
/// Files written before content blocks recorded neither a call id nor a
/// result id: the adapters re-invented ids on every request and paired them
/// by tool name plus first-in-first-out order. That correlation is gone from
/// the adapters, so it happens here instead: once, at load, where the whole
/// message sequence is in view rather than on every request, and only for the
/// messages that arrived without ids.
///
/// Within one assistant turn the results are matched to the calls
/// positionally, which is exactly what a legacy file's ordering means, and
/// the ids minted are globally unique so a repaired history is
/// indistinguishable from one written today.
pub(crate) fn assign_legacy_tool_call_ids(messages: &mut [ChatMessage]) {
    let mut pending: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    for message in messages.iter_mut() {
        match message.role {
            Role::Assistant => {
                // A new assistant turn abandons any call the old file left
                // unanswered; its results are never coming.
                pending.clear();
                for block in message.content.iter_mut() {
                    if let crate::llm::ContentBlock::ToolUse(call) = block {
                        if call.id.is_empty() {
                            call.id = crate::llm::synthetic_tool_call_id();
                        }
                        pending.push_back(call.id.clone());
                    }
                }
            }
            Role::Tool => {
                for block in message.content.iter_mut() {
                    if let crate::llm::ContentBlock::ToolResult(result) = block
                        && result.tool_use_id.is_empty()
                        && let Some(id) = pending.pop_front()
                    {
                        result.tool_use_id = id;
                    }
                }
            }
            // Neither a system note (hook context, background-task reports)
            // nor a user message ends the group. That is not a nicety for old
            // files: it is exactly what they look like. Pre-v2 sessions pushed
            // a tool's images back on a user message the moment that tool
            // returned, so a two-call batch in one reads
            // assistant, result, *user*, result. Treating the user message as
            // the end of the batch would leave the second result with no id
            // at all, and an empty `tool_use_id` is a 400 on the first request
            // of the resumed session.
            //
            // The next assistant turn is the only thing that ends a group,
            // and it clears `pending` above.
            Role::System | Role::User => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::llm::{Role, ToolCall};

    /// Temp sessions dir removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("wizard-test-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn round_trips_messages_including_tool_calls() {
        let tmp = TempDir::new();
        let session = Session::create(&tmp.0).unwrap();

        let mut assistant = ChatMessage::assistant("I'll read that file.");
        assistant.push_tool_call(ToolCall::new(
            "read_file".to_string(),
            json!({ "path": "src/main.rs" }),
        ));
        let messages = [
            ChatMessage::system("You are Wizard."),
            ChatMessage::user("read main.rs"),
            assistant,
            ChatMessage::tool_result("call_read_file", "read_file", "fn main() {}"),
        ];
        for message in &messages {
            session.append(message).unwrap();
        }

        let loaded = session.load_messages().unwrap();
        assert_eq!(loaded.len(), 4);
        assert_eq!(loaded[0].role, Role::System);
        assert_eq!(loaded[1].text(), "read main.rs");
        assert_eq!(loaded[2].tool_calls().len(), 1);
        assert_eq!(loaded[2].tool_calls()[0].function.name, "read_file");
        assert_eq!(
            loaded[2].tool_calls()[0].function.arguments["path"],
            "src/main.rs"
        );
        assert_eq!(loaded[3].role, Role::Tool);
        assert_eq!(loaded[3].tool_name(), Some("read_file"));
        assert_eq!(loaded[3].text(), "fn main() {}");
    }

    #[test]
    fn save_then_load_round_trips_through_a_fresh_handle() {
        let dir = tempfile::tempdir().unwrap();
        let session = Session::create(dir.path()).unwrap();
        let messages = [
            ChatMessage::user("hello"),
            ChatMessage::assistant("hi there"),
            ChatMessage::tool_result("call_git_status", "git_status", "clean"),
        ];
        for message in &messages {
            session.append(message).unwrap();
        }

        // Reload through open_latest, as `--resume` would.
        let reopened = Session::open_latest(dir.path())
            .unwrap()
            .expect("session exists");
        assert_eq!(reopened.id, session.id);
        let loaded = reopened.load_messages().unwrap();
        assert_eq!(loaded.len(), messages.len());
        for (loaded, original) in loaded.iter().zip(&messages) {
            assert_eq!(loaded.role, original.role);
            assert_eq!(loaded.content, original.content);
            assert_eq!(loaded.tool_name(), original.tool_name());
        }
    }

    #[test]
    fn corrupt_and_blank_lines_are_skipped() {
        let tmp = TempDir::new();
        let session = Session::create(&tmp.0).unwrap();
        session.append(&ChatMessage::user("first")).unwrap();

        // Simulate a crash mid-write plus stray whitespace.
        let mut file = OpenOptions::new()
            .append(true)
            .open(session.path())
            .unwrap();
        writeln!(file, "{{\"timestamp\":\"2026-").unwrap();
        writeln!(file).unwrap();
        drop(file);
        session.append(&ChatMessage::user("second")).unwrap();

        let loaded = session.load_messages().unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].text(), "first");
        assert_eq!(loaded[1].text(), "second");
    }

    #[test]
    fn a_line_torn_inside_a_character_costs_only_that_line() {
        let tmp = TempDir::new();
        let session = Session::create(&tmp.0).unwrap();
        session.append(&ChatMessage::user("first")).unwrap();

        let mut file = OpenOptions::new()
            .append(true)
            .open(session.path())
            .unwrap();
        file.write_all(b"{\"timestamp\":\"2026-\xe2\x82").unwrap();
        drop(file);
        session.append(&ChatMessage::user("second")).unwrap();

        let loaded = session.load_messages().unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(session.load_history().unwrap().len(), 2);
        assert_eq!(session.entries().unwrap().len(), 3);
    }

    #[test]
    fn create_names_file_after_id() {
        let tmp = TempDir::new();
        let session = Session::create(&tmp.0).unwrap();
        assert!(session.path().exists());
        assert_eq!(
            session.path().file_name().unwrap().to_string_lossy(),
            format!("{}.jsonl", session.id)
        );
        assert!(
            session.load_messages().unwrap().is_empty(),
            "new session is empty"
        );
    }

    #[test]
    fn open_latest_picks_the_newest_session() {
        let tmp = TempDir::new();
        std::fs::write(tmp.0.join("2026-06-08T10-00-00.jsonl"), "").unwrap();
        std::fs::write(tmp.0.join("2026-06-09T09-30-00.jsonl"), "").unwrap();
        std::fs::write(tmp.0.join("notes.txt"), "not a session").unwrap();

        let latest = Session::open_latest(&tmp.0)
            .unwrap()
            .expect("a session exists");
        assert_eq!(latest.id, "2026-06-09T09-30-00");
    }

    fn written_at(session: &Session, secs: u64) {
        std::fs::File::options()
            .write(true)
            .open(session.path())
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs))
            .unwrap();
    }

    fn talked(dir: &Path, id: &str, secs: u64) -> Session {
        let session = Session::create_with_id(dir, id).unwrap();
        session.append(&ChatMessage::user(id)).unwrap();
        written_at(&session, secs);
        session
    }

    fn order(dir: &Path) -> Vec<String> {
        summaries(dir).into_iter().map(|row| row.id).collect()
    }

    fn latest(dir: &Path) -> String {
        Session::open_latest(dir).unwrap().expect("a session").id
    }

    #[test]
    fn the_latest_session_is_the_one_written_to_last() {
        let tmp = TempDir::new();
        let old = talked(&tmp.0, "2026-01-01T00-00-00", 1_000);
        talked(&tmp.0, "2026-02-02T00-00-00", 2_000);
        // An id from `--session-id` says nothing about when.
        talked(&tmp.0, "0b9c-uuid", 3_000);
        assert_eq!(latest(&tmp.0), "0b9c-uuid");

        // Resuming writes to the older one, which makes it the latest.
        old.append(&ChatMessage::user("again")).unwrap();
        assert_eq!(latest(&tmp.0), old.id);
        assert_eq!(
            order(&tmp.0),
            ["2026-01-01T00-00-00", "0b9c-uuid", "2026-02-02T00-00-00"]
        );
        assert_eq!(recent_summaries(&tmp.0, 1, &old.id)[0].id, "0b9c-uuid");
    }

    #[test]
    fn a_fork_is_new_and_a_rename_is_not_a_write() {
        let tmp = TempDir::new();
        let old = talked(&tmp.0, "old", 1_000);
        let new = talked(&tmp.0, "new", 2_000);
        crate::claude::session_flags::set_name(old.path(), "a name").unwrap();
        assert_eq!(latest(&tmp.0), new.id);

        let fork = old.fork(&tmp.0, Some("copy")).unwrap();
        assert_eq!(latest(&tmp.0), fork.id);
    }

    #[test]
    fn sessions_written_at_the_same_instant_go_by_id() {
        let tmp = TempDir::new();
        talked(&tmp.0, "2026-01-01T00-00-00-002", 1_000);
        talked(&tmp.0, "2026-01-01T00-00-00", 1_000);
        assert_eq!(latest(&tmp.0), "2026-01-01T00-00-00-002");
    }

    /// Looking through sessions must leave their ages alone, or cleanup never
    /// comes due, and cleanup goes by the last write, not the id.
    #[test]
    fn cleanup_keeps_an_old_id_still_in_use() {
        let tmp = TempDir::new();
        let used = talked(&tmp.0, "2020-01-01T00-00-00", 1_000);
        let idle = talked(&tmp.0, "2026-01-01T00-00-00", 1_000);
        used.append(&ChatMessage::user("today")).unwrap();

        latest(&tmp.0);
        order(&tmp.0);
        let written = |session: &Session| {
            std::fs::metadata(session.path())
                .unwrap()
                .modified()
                .unwrap()
        };
        assert_eq!(
            written(&idle),
            SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000)
        );
        assert_eq!(crate::claude::session_flags::prune(&tmp.0, 30, None), 1);
        assert!(used.path().exists());
        assert!(!idle.path().exists());
    }

    #[test]
    fn turn_markers_are_skipped_by_load_and_listed_separately() {
        let tmp = TempDir::new();
        let session = Session::create(&tmp.0).unwrap();
        session
            .append_marker(1, "first prompt\nsecond line ignored")
            .unwrap();
        session.append(&ChatMessage::user("first prompt")).unwrap();
        session.append(&ChatMessage::assistant("reply")).unwrap();
        session.append_marker(2, "second prompt").unwrap();
        session.append(&ChatMessage::user("second prompt")).unwrap();

        let messages = session.load_messages().unwrap();
        assert_eq!(messages.len(), 3, "markers are not messages");
        let markers = session.turn_markers().unwrap();
        assert_eq!(markers.len(), 2);
        assert_eq!(markers[0].turn, 1);
        assert_eq!(markers[0].prompt, "first prompt");
        assert_eq!(markers[1].turn, 2);
    }

    #[test]
    fn truncate_after_drops_the_turn_and_its_tail() {
        let tmp = TempDir::new();
        let session = Session::create(&tmp.0).unwrap();
        session.append_marker(1, "one").unwrap();
        session.append(&ChatMessage::user("one")).unwrap();
        session.append(&ChatMessage::assistant("ack one")).unwrap();
        session.append_marker(2, "two").unwrap();
        session.append(&ChatMessage::user("two")).unwrap();
        session.append(&ChatMessage::assistant("ack two")).unwrap();

        assert!(session.truncate_after(2).unwrap());
        let messages = session.load_messages().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].text(), "one");
        assert_eq!(messages[1].text(), "ack one");
        assert_eq!(session.turn_markers().unwrap().len(), 1);

        // Appending continues to work after the rewrite.
        session.append_marker(3, "three").unwrap();
        session.append(&ChatMessage::user("three")).unwrap();
        assert_eq!(session.load_messages().unwrap().len(), 3);
    }

    /// A reader holding the session file must keep the whole history after a
    /// rewind: the rewrite replaces the file rather than truncating the inode
    /// a kill could leave half-written.
    #[test]
    fn a_reader_holding_the_session_keeps_the_pre_rewind_history() {
        use std::io::Read;

        let tmp = TempDir::new();
        let session = Session::create(&tmp.0).unwrap();
        session.append_marker(1, "one").unwrap();
        session.append(&ChatMessage::user("one")).unwrap();
        session.append_marker(2, "two").unwrap();
        session.append(&ChatMessage::user("two")).unwrap();

        let mut held = std::fs::File::open(session.path()).unwrap();
        assert!(session.truncate_after(2).unwrap());

        let mut raw = String::new();
        held.read_to_string(&mut raw).unwrap();
        assert!(
            raw.contains("\"two\""),
            "the inode a reader already had must keep the rewound turn: {raw}"
        );
        assert_eq!(session.load_messages().unwrap().len(), 1);
    }

    #[test]
    fn truncate_after_matches_the_next_marker_across_gaps() {
        let tmp = TempDir::new();
        let session = Session::create(&tmp.0).unwrap();
        session.append_marker(1, "one").unwrap();
        session.append(&ChatMessage::user("one")).unwrap();
        session.append_marker(5, "five").unwrap();
        session.append(&ChatMessage::user("five")).unwrap();

        // Turn 3 has no marker: the cut lands on the next marker (5).
        assert!(session.truncate_after(3).unwrap());
        let messages = session.load_messages().unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].text(), "one");
    }

    #[test]
    fn old_format_files_without_markers_load_and_survive_truncate() {
        let tmp = TempDir::new();
        let session = Session::create(&tmp.0).unwrap();
        // Old format: message records only.
        session.append(&ChatMessage::user("hello")).unwrap();
        session.append(&ChatMessage::assistant("hi")).unwrap();

        assert!(session.turn_markers().unwrap().is_empty());
        assert!(
            !session.truncate_after(1).unwrap(),
            "no marker to anchor on: the file is left unchanged"
        );
        let messages = session.load_messages().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].text(), "hello");
    }

    #[test]
    fn open_by_id_finds_the_named_session_only() {
        let tmp = TempDir::new();
        let session = Session::create(&tmp.0).unwrap();
        session.append(&ChatMessage::user("hi")).unwrap();

        let reopened = Session::open_by_id(&tmp.0, &session.id)
            .unwrap()
            .expect("found by id");
        assert_eq!(reopened.id, session.id);
        assert_eq!(reopened.load_messages().unwrap().len(), 1);

        assert!(Session::open_by_id(&tmp.0, "nope").unwrap().is_none());
        assert!(Session::open_by_id(&tmp.0, "").unwrap().is_none());
    }

    #[test]
    fn summaries_lists_nonempty_sessions_newest_first_with_prompts() {
        let tmp = TempDir::new();
        // Oldest: marker prompt wins over the user message.
        let a = Session::create(&tmp.0).unwrap();
        std::fs::rename(a.path(), tmp.0.join("2026-06-08T10-00-00.jsonl")).unwrap();
        let a = Session::open_by_id(&tmp.0, "2026-06-08T10-00-00")
            .unwrap()
            .unwrap();
        a.append_marker(1, "fix the parser\nignored").unwrap();
        a.append(&ChatMessage::user("fix the parser")).unwrap();
        a.append(&ChatMessage::assistant("on it")).unwrap();

        // Newest: no marker, so the first user line is used.
        let b = Session::create(&tmp.0).unwrap();
        std::fs::rename(b.path(), tmp.0.join("2026-06-09T09-30-00.jsonl")).unwrap();
        let b = Session::open_by_id(&tmp.0, "2026-06-09T09-30-00")
            .unwrap()
            .unwrap();
        b.append(&ChatMessage::user("add resume\nmore")).unwrap();

        // Empty session: excluded.
        Session::create(&tmp.0).unwrap();

        let list = summaries(&tmp.0);
        assert_eq!(list.len(), 2, "the empty session is skipped");
        assert_eq!(list[0].id, "2026-06-09T09-30-00", "newest first");
        assert_eq!(list[0].summary, "add resume");
        assert_eq!(list[1].summary, "fix the parser");
    }

    #[test]
    fn recent_summaries_takes_the_newest_and_skips_the_current_session() {
        let tmp = TempDir::new();
        for (id, prompt) in [
            ("2026-06-09T08-00-00", "oldest"),
            ("2026-06-09T09-00-00", "middle"),
            ("2026-06-09T10-00-00", "newest"),
        ] {
            let session = Session::create(&tmp.0).unwrap();
            std::fs::rename(session.path(), tmp.0.join(format!("{id}.jsonl"))).unwrap();
            let session = Session::open_by_id(&tmp.0, id).unwrap().unwrap();
            session.append(&ChatMessage::user(prompt)).unwrap();
        }
        // Empty sessions do not count toward the limit.
        Session::create(&tmp.0).unwrap();

        let list = recent_summaries(&tmp.0, 2, "2026-06-09T10-00-00");
        let ids: Vec<&str> = list.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["2026-06-09T09-00-00", "2026-06-09T08-00-00"]);
        assert!(recent_summaries(&tmp.0.join("missing"), 3, "").is_empty());
    }

    #[test]
    fn open_latest_is_none_for_missing_or_empty_dir() {
        let tmp = TempDir::new();
        assert!(Session::open_latest(&tmp.0).unwrap().is_none());
        assert!(
            Session::open_latest(&tmp.0.join("missing"))
                .unwrap()
                .is_none(),
            "missing dir is not an error"
        );
    }

    #[test]
    fn create_in_the_same_second_yields_unique_files() {
        let tmp = TempDir::new();
        let sessions: Vec<Session> = (0..5).map(|_| Session::create(&tmp.0).unwrap()).collect();
        let mut ids: Vec<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 5, "every session got its own id/file");
        for session in &sessions {
            session.append(&ChatMessage::user("mine")).unwrap();
        }
        for session in &sessions {
            assert_eq!(
                session.load_messages().unwrap().len(),
                1,
                "no session clobbered another"
            );
        }
    }

    #[test]
    fn create_records_the_cwd_and_open_latest_prefers_it() {
        let tmp = TempDir::new();
        let here = std::env::current_dir().unwrap().display().to_string();

        let mine = Session::create(&tmp.0).unwrap();
        assert_eq!(mine.cwd(), Some(here.as_str()));

        // A newer session from another project must not shadow ours.
        let foreign = SessionHeader {
            timestamp: Utc::now(),
            cwd: "/somewhere/else".to_string(),
            version: SESSION_FORMAT_VERSION,
        };
        std::fs::write(
            tmp.0.join("2999-01-01T00-00-00.jsonl"),
            format!("{}\n", serde_json::to_string(&foreign).unwrap()),
        )
        .unwrap();

        let latest = Session::open_latest(&tmp.0).unwrap().expect("found");
        assert_eq!(latest.id, mine.id, "cwd match beats recency");
        assert_eq!(latest.cwd(), Some(here.as_str()));
    }

    #[test]
    fn open_latest_falls_back_to_headerless_files_only() {
        let tmp = TempDir::new();
        // Old-format file (no header): resumable from anywhere.
        std::fs::write(tmp.0.join("2026-01-01T00-00-00.jsonl"), "").unwrap();
        // Foreign session, newer: never picked.
        let foreign = SessionHeader {
            timestamp: Utc::now(),
            cwd: "/somewhere/else".to_string(),
            version: SESSION_FORMAT_VERSION,
        };
        std::fs::write(
            tmp.0.join("2999-01-01T00-00-00.jsonl"),
            format!("{}\n", serde_json::to_string(&foreign).unwrap()),
        )
        .unwrap();

        let latest = Session::open_latest(&tmp.0).unwrap().expect("found");
        assert_eq!(latest.id, "2026-01-01T00-00-00");
        assert_eq!(latest.cwd(), None);
    }

    #[test]
    fn a_new_session_records_the_format_version() {
        let tmp = TempDir::new();
        let session = Session::create(&tmp.0).unwrap();
        let header = std::fs::read_to_string(session.path()).unwrap();
        let line: serde_json::Value =
            serde_json::from_str(header.lines().next().expect("a header line")).unwrap();
        assert_eq!(line["version"], SESSION_FORMAT_VERSION);
    }

    /// A session file written by a release before content blocks: the header
    /// has no `version`, `content` is a bare string, and `tool_calls`,
    /// `tool_name` and `images` are sibling fields with no ids anywhere.
    ///
    /// Two things have to survive it. [`SessionLine`] is `#[serde(untagged)]`
    /// and discriminated by which keys are present, so a required `version`
    /// would reclassify the header line as corrupt and silently lose the
    /// recorded `cwd`. And the tool call and the result answering it have to
    /// come back paired, or the first request of the resumed session is a 400.
    #[test]
    fn a_pre_v2_session_file_still_loads_and_gets_its_tool_call_ids() {
        let tmp = TempDir::new();
        let here = std::env::current_dir().unwrap().display().to_string();
        let path = tmp.0.join("2026-01-01T00-00-00.jsonl");
        let legacy = format!(
            concat!(
                r#"{{"timestamp":"2026-01-01T00:00:00Z","cwd":"{cwd}"}}"#,
                "\n",
                r#"{{"timestamp":"2026-01-01T00:00:01Z","turn":1,"prompt":"read both"}}"#,
                "\n",
                r#"{{"timestamp":"2026-01-01T00:00:02Z","message":{{"role":"user","content":"read both"}}}}"#,
                "\n",
                r#"{{"timestamp":"2026-01-01T00:00:03Z","message":{{"role":"assistant","content":"on it","#,
                r#""tool_calls":[{{"function":{{"name":"read_file","arguments":{{"path":"a"}}}}}},"#,
                r#"{{"function":{{"name":"read_file","arguments":{{"path":"b"}}}}}}]}}}}"#,
                "\n",
                r#"{{"timestamp":"2026-01-01T00:00:04Z","message":{{"role":"tool","tool_name":"read_file","content":"body a"}}}}"#,
                "\n",
                // The shape old files really have: a tool's images were
                // pushed the moment that tool returned, so a user message
                // sits between the two results of one batch.
                r#"{{"timestamp":"2026-01-01T00:00:05Z","message":{{"role":"user","content":"Image(s) returned by `read_file`:","#,
                r#""images":[{{"b64":"QUJD","mime":"image/png"}}]}}}}"#,
                "\n",
                r#"{{"timestamp":"2026-01-01T00:00:06Z","message":{{"role":"tool","tool_name":"read_file","content":"body b"}}}}"#,
                "\n",
            ),
            cwd = here.replace('\\', "\\\\")
        );
        std::fs::write(&path, legacy).unwrap();

        // The header still parses, so the file is still this project's.
        let session = Session::open_latest(&tmp.0).unwrap().expect("resumable");
        assert_eq!(session.cwd(), Some(here.as_str()));
        assert_eq!(session.turn_markers().unwrap().len(), 1);

        let history = session.load_history().unwrap();
        assert_eq!(history.len(), 5);
        assert_eq!(history[0].text(), "read both");
        assert_eq!(history[1].text(), "on it");
        assert_eq!(history[3].images().len(), 1, "the images message survives");

        // Both legacy calls got an id, and the results answering them got the
        // matching one. There is nothing else to pair them by: the file
        // records the same tool name twice. The second result is on the far
        // side of that user message, which is where old files put it.
        let calls = history[1].tool_calls();
        assert_eq!(calls.len(), 2);
        assert!(!calls[0].id.is_empty() && !calls[1].id.is_empty());
        assert_ne!(calls[0].id, calls[1].id);
        assert_eq!(history[2].tool_results()[0].tool_use_id, calls[0].id);
        assert_eq!(history[2].tool_results()[0].content, "body a");
        assert_eq!(history[2].tool_results()[0].name, "read_file");
        assert_eq!(history[4].tool_results()[0].tool_use_id, calls[1].id);
        assert_eq!(history[4].tool_results()[0].content, "body b");

        // Nothing was mistaken for a dangling call, so no placeholder was
        // synthesized on top.
        assert!(
            !history
                .iter()
                .any(|message| message.text().contains(INTERRUPTED_TOOL_RESULT)),
            "the old file was already complete"
        );
    }

    #[test]
    fn a_pre_v2_user_message_keeps_its_images() {
        let legacy: ChatMessage = serde_json::from_str(
            r#"{"role":"user","content":"what is this?","images":[{"b64":"QUJD","mime":"image/png"}]}"#,
        )
        .unwrap();
        assert_eq!(legacy.text(), "what is this?");
        assert_eq!(legacy.images().len(), 1);
        assert_eq!(legacy.images()[0].b64, "QUJD");
    }

    #[test]
    fn system_notes_replay_in_load_history_but_stale_prompts_do_not() {
        let tmp = TempDir::new();
        let session = Session::create(&tmp.0).unwrap();
        // Old-style persisted system prompt (from an old version's file).
        session
            .append(&ChatMessage::system("You are Wizard."))
            .unwrap();
        session
            .append(&ChatMessage::user("start the build"))
            .unwrap();
        session
            .append_system_note(&ChatMessage::system("[background task #1 finished] ok"))
            .unwrap();
        session.append(&ChatMessage::assistant("done")).unwrap();

        let history = session.load_history().unwrap();
        let contents: Vec<String> = history.iter().map(ChatMessage::text).collect();
        assert_eq!(
            contents,
            [
                "start the build",
                "[background task #1 finished] ok",
                "done"
            ]
        );
        assert_eq!(history[1].role, Role::System, "the note replays as system");

        // load_messages (transcript view) still returns everything.
        assert_eq!(session.load_messages().unwrap().len(), 4);
    }

    #[test]
    fn load_history_repairs_dangling_tool_calls() {
        let tmp = TempDir::new();
        let session = Session::create(&tmp.0).unwrap();
        let mut assistant = ChatMessage::assistant("working on it");
        for name in ["read_file", "execute"] {
            assistant.push_tool_call(ToolCall::new(name.to_string(), json!({})));
        }
        let answered = assistant.tool_calls()[0].id.clone();
        let dangling = assistant.tool_calls()[1].id.clone();
        session.append(&ChatMessage::user("go")).unwrap();
        session.append(&assistant).unwrap();
        // Only the first call got a result before the crash.
        session
            .append(&ChatMessage::tool_result(
                &answered,
                "read_file",
                "contents",
            ))
            .unwrap();

        let history = session.load_history().unwrap();
        // The placeholder joins the batch's own message rather than starting a
        // second one: Anthropic takes exactly one message of results per
        // assistant turn.
        assert_eq!(history.len(), 3);
        let results = history[2].tool_results();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].tool_use_id, answered);
        assert_eq!(results[0].content, "contents");
        assert_eq!(results[1].tool_use_id, dangling);
        assert_eq!(results[1].name, "execute");
        assert_eq!(results[1].content, INTERRUPTED_TOOL_RESULT);
    }

    /// A kill during `writeln` leaves the last line without a newline. The
    /// next append must not glue onto it: that makes both lines unreadable,
    /// and the turn that survived the crash disappears with the one that didn't.
    #[test]
    fn appending_after_a_killed_write_keeps_the_next_record() {
        let tmp = TempDir::new();
        let session = Session::create(&tmp.0).unwrap();
        session.append(&ChatMessage::user("kept")).unwrap();

        let path = session.path().to_path_buf();
        let raw = std::fs::read(&path).unwrap();
        assert!(raw.ends_with(b"\n"));
        // Drop the newline and a tail of the record, the shape a killed
        // `write` leaves.
        std::fs::write(&path, &raw[..raw.len() - 40]).unwrap();

        session
            .append(&ChatMessage::assistant("after the kill"))
            .unwrap();
        let loaded = session.load_messages().unwrap();
        let texts: Vec<String> = loaded.iter().map(ChatMessage::text).collect();
        assert!(
            texts.iter().any(|text| text == "after the kill"),
            "the record written after the kill must load on its own line: {texts:?}"
        );
    }

    /// A record that was written in full and only lost its newline is still
    /// that record. Sealing the line makes it parse instead of discarding it.
    #[test]
    fn a_record_that_only_lost_its_newline_is_recovered() {
        let tmp = TempDir::new();
        let session = Session::create(&tmp.0).unwrap();
        session.append(&ChatMessage::user("kept")).unwrap();

        let path = session.path().to_path_buf();
        let raw = std::fs::read(&path).unwrap();
        std::fs::write(&path, &raw[..raw.len() - 1]).unwrap();

        session
            .append(&ChatMessage::assistant("after the kill"))
            .unwrap();
        let texts: Vec<String> = session
            .load_messages()
            .unwrap()
            .iter()
            .map(ChatMessage::text)
            .collect();
        assert_eq!(texts, ["kept", "after the kill"]);
    }

    #[test]
    fn repair_matches_results_to_calls_by_id_not_by_order() {
        let call = |name: &str| ToolCall::new(name.to_string(), json!({}));
        let mut a1 = ChatMessage::assistant("");
        a1.push_tool_call(call("execute"));
        let mut a2 = ChatMessage::assistant("");
        for call in [call("read_file"), call("todo")] {
            a2.push_tool_call(call);
        }
        let first = a1.tool_calls()[0].id.clone();
        // The batch's *second* call is the one that got answered, so a
        // positional repair would "fix" the wrong one and leave a duplicate.
        let answered = a2.tool_calls()[1].id.clone();
        let dangling = a2.tool_calls()[0].id.clone();
        let mut messages = vec![
            ChatMessage::user("go"),
            a1,
            // Answered, with a system note interleaved before the result.
            ChatMessage::system("[note]"),
            ChatMessage::tool_result(&first, "execute", "ok"),
            a2,
            ChatMessage::tool_result(&answered, "todo", "noted"),
            // `read_file` never answered; the next user turn follows directly.
            ChatMessage::user("next"),
        ];
        assert_eq!(repair_dangling_tool_calls(&mut messages), 1);
        let results = messages[5].tool_results();
        assert_eq!(results.len(), 2, "both results live on one message");
        assert_eq!(results[0].tool_use_id, answered);
        assert_eq!(results[1].tool_use_id, dangling);
        assert_eq!(results[1].name, "read_file");
        assert_eq!(messages[6].text(), "next");

        // A clean history is left untouched.
        let before = messages.clone();
        assert_eq!(repair_dangling_tool_calls(&mut messages), 0);
        assert_eq!(messages.len(), before.len());
        assert_eq!(messages[5].tool_results().len(), 2);
    }

    #[test]
    fn peek_reads_the_tail_and_clips_long_messages() {
        // peek resolves ids against the sessions dir (test-redirected under
        // a per-process temp home), so create the session there.
        let dir = crate::config::Config::sessions_dir().unwrap();
        let session = Session::create(&dir).unwrap();
        session.append(&ChatMessage::user("first")).unwrap();
        session.append(&ChatMessage::assistant("second")).unwrap();
        session
            .append(&ChatMessage::user("x".repeat(5000)))
            .unwrap();

        let peeked = peek(&session.id, 2);
        assert_eq!(peeked.len(), 2, "only the requested tail");
        assert_eq!(peeked[0], ("assistant".to_string(), "second".to_string()));
        assert_eq!(peeked[1].0, "user");
        assert!(
            peeked[1].1.ends_with(" …") && peeked[1].1.chars().count() < 5000,
            "one huge message cannot dominate the peek panel"
        );

        assert!(peek("no-such-session", 5).is_empty(), "unknown id is empty");
        let _ = std::fs::remove_file(session.path());
    }

    #[test]
    fn entries_replays_header_markers_and_messages_in_file_order() {
        let tmp = TempDir::new();
        let session = Session::create(&tmp.0).unwrap();
        session.append_marker(1, "the prompt").unwrap();
        session.append(&ChatMessage::user("the prompt")).unwrap();
        session.append(&ChatMessage::assistant("reply")).unwrap();

        let entries = session.entries().unwrap();
        assert_eq!(entries.len(), 4);
        assert!(matches!(&entries[0], SessionEntry::Header(header) if !header.cwd.is_empty()));
        assert!(matches!(&entries[1], SessionEntry::Marker(marker) if marker.turn == 1));
        assert!(matches!(
            &entries[2],
            SessionEntry::Message(record)
                if record.message.role == Role::User && record.message.text() == "the prompt"
        ));
        assert!(matches!(
            &entries[3],
            SessionEntry::Message(record) if record.message.role == Role::Assistant
        ));
    }

    fn texts(messages: &[ChatMessage]) -> Vec<String> {
        messages.iter().map(ChatMessage::text).collect()
    }

    /// A call and the message that answers it.
    fn step(name: &str) -> (ChatMessage, ChatMessage) {
        let call = ToolCall::new("execute", json!({ "command": name }));
        let result = ChatMessage::tool_result(&call.id, "execute", format!("{name} ran"));
        let mut assistant = ChatMessage::assistant(name);
        assistant.push_tool_call(call);
        (assistant, result)
    }

    /// A resume starts from the last compaction: the note, the messages it
    /// kept, and what was written since. The file keeps every record, and the
    /// transcript loaders still read all of them.
    #[test]
    fn load_history_starts_at_the_last_compaction() {
        let tmp = TempDir::new();
        let session = Session::create(&tmp.0).unwrap();
        session.append(&ChatMessage::user("the task")).unwrap();
        for name in ["one", "two", "three"] {
            let (call, result) = step(name);
            session.append(&call).unwrap();
            session.append(&result).unwrap();
        }
        // The first pass kept the last step.
        let note = ChatMessage::user("[Compacted progress summary]\nfirst note");
        session.append_compaction(&note, 2).unwrap();
        assert_eq!(
            texts(&session.load_history().unwrap()),
            [
                "[Compacted progress summary]\nfirst note",
                "three",
                "three ran"
            ]
        );

        // More work, then a second pass that kept the first pass's tail and
        // everything after it. The count is in terms of what a load holds at
        // that point: the first note sits ahead of those four and is replaced.
        let (call, result) = step("four");
        session.append(&call).unwrap();
        session.append(&result).unwrap();
        let second = ChatMessage::system("[Compacted progress summary]\nsecond note");
        session.append_compaction(&second, 4).unwrap();
        session.append(&ChatMessage::user("and then")).unwrap();
        assert_eq!(
            texts(&session.load_history().unwrap()),
            [
                "[Compacted progress summary]\nsecond note",
                "three",
                "three ran",
                "four",
                "four ran",
                "and then"
            ]
        );

        // Nothing left the file.
        assert_eq!(session.load_messages().unwrap().len(), 12);
        let full = texts(&session.load_full_history().unwrap());
        assert_eq!(full.len(), 12);
        assert_eq!(full[0], "the task");
        assert_eq!(full[7], "[Compacted progress summary]\nfirst note");
    }

    /// The record an older Wizard reads: the same note it always wrote, with
    /// one field it does not know and ignores. It loads the whole file.
    #[test]
    fn a_compaction_record_is_a_plain_note_to_a_reader_without_the_field() {
        #[derive(Deserialize)]
        struct OldRecord {
            #[allow(dead_code)]
            timestamp: DateTime<Utc>,
            message: ChatMessage,
            #[serde(default)]
            system_note: bool,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum OldLine {
            #[allow(dead_code)]
            Marker(TurnMarker),
            #[allow(dead_code)]
            Header(SessionHeader),
            Message(OldRecord),
        }

        let tmp = TempDir::new();
        let session = Session::create(&tmp.0).unwrap();
        session.append(&ChatMessage::user("the task")).unwrap();
        let note = ChatMessage::new(
            Role::System,
            vec![
                crate::llm::ContentBlock::text("[Compacted progress summary]\nnote"),
                crate::llm::ContentBlock::text("\n\n[User message, word for word]\nthe task"),
            ],
        );
        session.append_compaction(&note, 0).unwrap();

        let raw = std::fs::read_to_string(session.path()).unwrap();
        let last = raw.lines().last().unwrap();
        assert!(last.contains(r#""system_note":true,"keeps":0"#), "{last}");
        let OldLine::Message(old) = serde_json::from_str::<OldLine>(last).unwrap() else {
            panic!("an old reader takes the record for a message");
        };
        assert!(old.system_note);
        assert_eq!(old.message.text(), note.text());
        // And a plain record still serializes without the field.
        assert!(!raw.lines().nth(1).unwrap().contains("keeps"));
    }

    /// A call a crash left unanswered is answered by a placeholder at load, in
    /// memory only, so a later note's count includes a message the file does
    /// not have. The tail then reaches one message further back, and the call
    /// is still answered exactly once.
    #[test]
    fn a_tail_holding_a_call_a_crash_left_unanswered_still_loads_paired() {
        let tmp = TempDir::new();
        let session = Session::create(&tmp.0).unwrap();
        session.append(&ChatMessage::user("the task")).unwrap();
        let (call, _never_written) = step("killed");
        session.append(&call).unwrap();
        // Resumed: memory was [task, call, placeholder, "go on"], and the pass
        // kept the last three.
        session.append(&ChatMessage::user("go on")).unwrap();
        let note = ChatMessage::system("[Compacted progress summary]\nnote");
        session.append_compaction(&note, 3).unwrap();

        let history = session.load_history().unwrap();
        assert_eq!(
            texts(&history[1..]),
            ["the task", "killed", INTERRUPTED_TOOL_RESULT, "go on"]
        );
    }

    /// The `compact` tool writes its note while the batch it was called in is
    /// still unanswered; the results are the next record. The call must come
    /// back with those results and no placeholder beside them.
    #[test]
    fn a_note_written_mid_batch_keeps_the_call_and_its_real_result() {
        let tmp = TempDir::new();
        let session = Session::create(&tmp.0).unwrap();
        session.append(&ChatMessage::user("the task")).unwrap();
        let (call, result) = step("compact");
        session.append(&call).unwrap();
        let note = ChatMessage::user("[Compacted progress summary]\nnote");
        session.append_compaction(&note, 1).unwrap();
        session.append(&result).unwrap();

        let history = session.load_history().unwrap();
        assert_eq!(texts(&history[1..]), ["compact", "compact ran"]);
        assert_eq!(history[2].tool_results().len(), 1);
    }

    /// A count that is off by one (a record that failed to write) can start
    /// the tail on a tool result whose call was cut away. No provider accepts
    /// that, so the orphan goes.
    #[test]
    fn a_tail_never_opens_on_a_tool_result() {
        let tmp = TempDir::new();
        let session = Session::create(&tmp.0).unwrap();
        session.append(&ChatMessage::user("the task")).unwrap();
        let (call, result) = step("one");
        session.append(&call).unwrap();
        session.append(&result).unwrap();
        session.append(&ChatMessage::assistant("done")).unwrap();
        let note = ChatMessage::user("[Compacted progress summary]\nnote");
        session.append_compaction(&note, 2).unwrap();

        assert_eq!(
            texts(&session.load_history().unwrap()),
            ["[Compacted progress summary]\nnote", "done"]
        );
        // A count larger than what is loaded keeps all of it.
        session.append_compaction(&note, 99).unwrap();
        assert_eq!(session.load_history().unwrap().len(), 3);
    }

    /// `/rewind` to a turn before a compaction cuts the note off with the turn
    /// it was written in, so the older history loads whole again. To a turn
    /// after it, the note stays and so does the cut.
    #[test]
    fn truncating_before_a_compaction_brings_the_older_history_back() {
        let tmp = TempDir::new();
        let session = Session::create(&tmp.0).unwrap();
        session.append_marker(1, "one").unwrap();
        session.append(&ChatMessage::user("one")).unwrap();
        session.append(&ChatMessage::assistant("first")).unwrap();
        session.append_marker(2, "two").unwrap();
        session.append(&ChatMessage::user("two")).unwrap();
        let note = ChatMessage::system("[Compacted progress summary]\nnote");
        session.append_compaction(&note, 1).unwrap();
        session.append(&ChatMessage::assistant("second")).unwrap();
        session.append_marker(3, "three").unwrap();
        session.append(&ChatMessage::user("three")).unwrap();

        assert!(session.truncate_after(3).unwrap());
        assert_eq!(
            texts(&session.load_history().unwrap()),
            ["[Compacted progress summary]\nnote", "two", "second"]
        );
        assert!(session.truncate_after(2).unwrap());
        assert_eq!(texts(&session.load_history().unwrap()), ["one", "first"]);
    }

    /// A kill while the compaction record is being written leaves part of a
    /// line. Load skips it, so the session is what it was before the pass, and
    /// the next record lands on its own line.
    #[test]
    fn a_torn_compaction_record_is_skipped() {
        let tmp = TempDir::new();
        let session = Session::create(&tmp.0).unwrap();
        session.append(&ChatMessage::user("the task")).unwrap();
        session.append(&ChatMessage::assistant("working")).unwrap();
        let before = std::fs::read(session.path()).unwrap();
        let note = ChatMessage::system("[Compacted progress summary]\nnote");
        session.append_compaction(&note, 0).unwrap();
        let after = std::fs::read(session.path()).unwrap();

        // Every cut point inside the new record. (One that only lost its
        // newline is whole, and is read.)
        for cut in before.len() + 1..after.len() - 1 {
            std::fs::write(session.path(), &after[..cut]).unwrap();
            assert_eq!(
                texts(&session.load_history().unwrap()),
                ["the task", "working"],
                "cut at byte {cut}"
            );
        }
        std::fs::write(session.path(), &after[..after.len() - 20]).unwrap();
        session.append(&ChatMessage::user("next")).unwrap();
        assert_eq!(
            texts(&session.load_history().unwrap()),
            ["the task", "working", "next"]
        );
    }

    #[test]
    fn a_session_that_opens_with_a_shell_command_is_listed_by_the_command() {
        let dir = tempfile::tempdir().unwrap();
        let log = Session::create(dir.path()).unwrap();
        log.append(&ChatMessage::user(
            "<bash-input>echo hiya</bash-input>\n<bash-output>hiya</bash-output>",
        ))
        .unwrap();
        let summary = summarize("s", log.path()).unwrap();
        assert_eq!(summary.summary, "!echo hiya");
    }
}
