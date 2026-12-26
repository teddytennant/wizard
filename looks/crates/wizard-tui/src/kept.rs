//! What edits did, kept for when their session is opened again: wizard's history has only what
//! they were asked to do. A resumed call has another id than it had, so one is found again by
//! its turn, what it was asked and what it answered, and only when as many were kept as there
//! are. Anything else is as if nothing had been kept.

use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use agent_core::{FileDiff, HistoryItem, ToolCall, ToolStatus};
use serde_json::{json, Value};

/// The most one edit, one session and all of them take.
const EDIT: usize = 256 << 10;
const SESSION: u64 = 2 << 20;
const SESSIONS: usize = 20;

#[derive(Debug, Default)]
pub struct Kept {
    /// `None` keeps nothing.
    dir: Option<PathBuf>,
}

/// `call` in the turn after `turn` messages.
fn key(turn: usize, call: &ToolCall) -> String {
    let mut h = std::hash::DefaultHasher::new();
    let input = call.input.to_string();
    (turn, &call.name, input, &call.output).hash(&mut h);
    format!("{:016x}", h.finish())
}

/// A call whose whole change is known, and cannot be told from its history.
fn worth_keeping(call: &ToolCall) -> Option<&FileDiff> {
    let followed = matches!(call.name.as_str(), "write_file" | "edit_file");
    let known = call.status == ToolStatus::Completed && crate::edits::partial(call).is_none();
    let diff = call.diff.as_ref().filter(|_| followed && known)?;
    let whole = diff.old.is_some() && !crate::edits::is_snippet(call);
    let size = diff.old.as_ref().map_or(0, String::len) + diff.new.len();
    (whole && size <= EDIT).then_some(diff)
}

impl Kept {
    /// Keep them in `dir`, if only this user can read it.
    pub fn new(dir: PathBuf) -> Kept {
        let ok = crate::files::private_dir(&dir).is_ok();
        Kept {
            dir: ok.then_some(dir),
        }
    }

    fn file(&self, session: &str) -> Option<PathBuf> {
        let plain = |c: char| c.is_ascii_alphanumeric() || "-_.".contains(c);
        let named = !session.is_empty() && !session.starts_with('.') && session.chars().all(plain);
        let dir = self.dir.as_ref().filter(|_| named)?;
        Some(dir.join(session))
    }

    /// `call` finished, in the turn after `turn` messages.
    pub fn add(&self, session: &str, turn: usize, call: &ToolCall) {
        let Some((file, diff)) = self.file(session).zip(worth_keeping(call)) else {
            return;
        };
        let size = std::fs::metadata(&file).map(|m| m.len());
        if size.is_err() {
            self.make_room(&file);
        }
        let line = json!({
            "key": key(turn, call), "path": diff.path, "old": diff.old, "new": diff.new,
        });
        let line = format!("{line}\n");
        if size.unwrap_or(0) + line.len() as u64 > SESSION {
            return;
        }
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        if let Ok(mut f) = options.open(&file) {
            let _ = f.write_all(line.as_bytes());
        }
    }

    /// Drop the oldest sessions' before another has one.
    fn make_room(&self, but: &Path) {
        let files = self.dir.iter().filter_map(|d| std::fs::read_dir(d).ok());
        let mut files: Vec<_> = files
            .flatten()
            .flatten()
            .filter(|e| e.path() != but)
            .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
            .collect();
        files.sort();
        for (_, old) in files.iter().rev().skip(SESSIONS - 1) {
            let _ = std::fs::remove_file(old);
        }
    }

    /// Its turns are not the ones these were kept for any more.
    pub fn forget(&self, session: &str) {
        if let Some(file) = self.file(session) {
            let _ = std::fs::remove_file(file);
        }
    }

    /// What was kept for the calls of a session that is opened again.
    pub fn of(&self, session: &str, items: &[HistoryItem]) -> Found {
        let text = self
            .file(session)
            .and_then(|f| std::fs::read_to_string(f).ok());
        let mut kept: HashMap<String, VecDeque<FileDiff>> = HashMap::new();
        for line in text.iter().flat_map(|t| t.lines()) {
            let read = || -> Option<(String, FileDiff)> {
                let v: Value = serde_json::from_str(line).ok()?;
                let text = |name: &str| Some(v.get(name)?.as_str()?.to_string());
                let (path, old, new) = (text("path")?, Some(text("old")?), text("new")?);
                Some((text("key")?, FileDiff { path, old, new }))
            };
            match read() {
                Some((key, diff)) => kept.entry(key).or_default().push_back(diff),
                // a line that cannot be read may have been one of several that are the same
                None => return Found::default(),
            }
        }
        let (mut turn, mut asked) = (0, HashMap::new());
        for item in items {
            match item {
                HistoryItem::User(_) => turn += 1,
                HistoryItem::Tool(c) => *asked.entry(key(turn, c)).or_insert(0) += 1,
                _ => {}
            }
        }
        kept.retain(|key, diffs| asked.get(key) == Some(&diffs.len()));
        Found(kept)
    }
}

#[derive(Debug, Default)]
pub struct Found(HashMap<String, VecDeque<FileDiff>>);

impl Found {
    /// The next one for `call`. Ask once for each call, in order.
    pub fn take(&mut self, turn: usize, call: &ToolCall) -> Option<FileDiff> {
        let diff = self.0.get_mut(&key(turn, call))?.pop_front()?;
        (call.diff.as_ref()?.path == diff.path).then_some(diff)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    fn kept(name: &str) -> (Kept, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("wizard-tui-kept-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        (Kept::new(dir.clone()), dir)
    }

    fn write(id: &str, old: Option<&str>, new: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            name: "write_file".into(),
            status: ToolStatus::Completed,
            input: json!({"path": "f", "content": new}),
            output: Some(format!("Overwrote f ({} bytes)", new.len())),
            diff: Some(FileDiff {
                path: "f".into(),
                old: old.map(Into::into),
                new: new.into(),
            }),
            ..ToolCall::default()
        }
    }

    /// As wizard gives it back: another id, and nothing of what was there.
    fn again(call: &ToolCall) -> HistoryItem {
        HistoryItem::Tool(write("history-x", None, &call.diff.as_ref().unwrap().new))
    }

    fn user() -> HistoryItem {
        HistoryItem::User("go".into())
    }

    fn olds(k: &Kept, session: &str, items: &[HistoryItem]) -> Vec<Option<String>> {
        let (mut found, mut turn, mut out) = (k.of(session, items), 0, Vec::new());
        for item in items {
            match item {
                HistoryItem::User(_) => turn += 1,
                HistoryItem::Tool(c) => out.push(found.take(turn, c).and_then(|d| d.old)),
                _ => {}
            }
        }
        out
    }

    #[test]
    fn an_edit_is_found_again_by_all_that_it_was() {
        let (k, dir) = kept("found");
        let (a, b) = (
            write("call-0", Some("one"), "x"),
            write("call-1", Some("two"), "x"),
        );
        // the same call twice in a turn, and once in the next
        k.add("s", 1, &a);
        k.add("s", 1, &b);
        k.add("s", 2, &write("call-0", Some("three"), "x"));
        let all = [user(), again(&a), again(&b), user(), again(&a)];
        let some = |s: &str| Some(s.to_string());
        assert_eq!(
            olds(&k, "s", &all),
            [some("one"), some("two"), some("three")]
        );
        // one is missing: which one is not known
        let fewer = [user(), again(&a), user(), again(&a)];
        assert_eq!(olds(&k, "s", &fewer), [None, some("three")]);
        // one more than the TUI saw, another turn, another answer, another session
        let more = [user(), again(&a), again(&a), again(&a)];
        assert_eq!(olds(&k, "s", &more), [None, None, None]);
        assert_eq!(olds(&k, "s", &[user(), user(), user(), again(&a)]), [None]);
        let other = again(&write("call-0", None, "y"));
        assert_eq!(olds(&k, "s", &[user(), user(), other]), [None]);
        assert_eq!(olds(&k, "t", &all), [None, None, None]);
        // a rewind, or a file that was damaged
        std::fs::write(
            dir.join("t"),
            std::fs::read_to_string(dir.join("s")).unwrap() + "{\"k",
        )
        .unwrap();
        assert_eq!(olds(&k, "t", &all), [None, None, None]);
        k.forget("s");
        assert_eq!(olds(&k, "s", &all), [None, None, None]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn only_what_is_known_is_kept_privately_and_within_bounds() {
        let (k, dir) = kept("bounds");
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        k.add("none", 1, &write("1", None, "x"));
        k.add("none", 1, &write("1", Some(&"a".repeat(EDIT)), "x"));
        for bad in ["", "../up", ".hidden", "a/b"] {
            k.add(bad, 1, &write("1", Some("a"), "x"));
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        for i in 0..SESSIONS + 5 {
            k.add(&format!("s{i}"), 1, &write("1", Some("a"), "x"));
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), SESSIONS);
        assert!(dir.join(format!("s{}", SESSIONS + 4)).exists() && !dir.join("s0").exists());
        for i in 0..30 {
            k.add("big", i, &write("1", Some(&"a".repeat(EDIT / 2)), "x"));
        }
        assert!(std::fs::metadata(dir.join("big")).unwrap().len() <= SESSION);
        assert_eq!((mode(&dir), mode(&dir.join("big"))), (0o700, 0o600));
        // open to others: nothing is put there
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(Kept::new(dir.clone()).dir.is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
