//! What wizard's edits did to files. Wizard sends what an edit was asked to do (a snippet and
//! what to put there, or a file's new text), not what was in the file. The rest is worked out
//! here, and only when it can be checked. What is not certain is left out, and said to be.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use agent_core::{FileDiff, ToolCall, ToolKind, ToolStatus};
use serde_json::Value;

/// Files larger than this are not read.
const LARGEST: u64 = 4 << 20;

/// `path` as wizard finds it.
fn resolve(path: &str, cwd: &Path) -> PathBuf {
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    match path.strip_prefix('~') {
        Some("") => home().unwrap_or_else(|| cwd.join(path)),
        Some(rest) if rest.starts_with('/') => {
            home().map_or_else(|| cwd.join(path), |h| h.join(&rest[1..]))
        }
        _ => cwd.join(path),
    }
}

fn text_of(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    (meta.is_file() && meta.len() <= LARGEST).then_some(())?;
    std::fs::read_to_string(path).ok()
}

fn arg<'a>(input: &'a Value, name: &str) -> &'a str {
    input.get(name).and_then(Value::as_str).unwrap_or("")
}

fn all(input: &Value) -> bool {
    input.get("replace_all").and_then(Value::as_bool) == Some(true)
}

fn line_of(text: &str, at: usize) -> usize {
    text[..at].matches('\n').count() + 1
}

/// How many places wizard says an edit changed, and the line of the first.
fn report(output: &str) -> Option<(usize, usize)> {
    let said = output.lines().next()?.strip_prefix("Edited ")?;
    let (_, said) = said.rsplit_once(": replaced ")?;
    let (count, said) = said.split_once(' ')?;
    let (_, line) = said.rsplit_once("line ")?;
    Some((count.parse().ok()?, line.strip_suffix(')')?.parse().ok()?))
}

/// A finished `edit_file`, with what wizard said of it.
struct Swap<'a> {
    old: &'a str,
    new: &'a str,
    count: usize,
    line: usize,
}

impl Swap<'_> {
    fn of(call: &ToolCall) -> Option<Swap<'_>> {
        let (count, line) = report(call.output.as_deref()?)?;
        let old = arg(&call.input, "old_string");
        let allowed = count == 1 || (count > 1 && all(&call.input));
        (allowed && !old.is_empty()).then(|| Swap {
            old,
            new: arg(&call.input, "new_string"),
            count,
            line,
        })
    }

    /// What it makes of `before`, if that is what wizard says it did.
    fn apply(&self, before: &str) -> Option<String> {
        let first = line_of(before, before.find(self.old)?);
        let same = before.matches(self.old).count() == self.count && first == self.line;
        same.then(|| before.replace(self.old, self.new))
    }

    /// What it was made of, if only one text can be that.
    fn undo(&self, after: &str) -> Option<String> {
        if self.new.is_empty() {
            return None;
        }
        // all the places it could be, those that overlap too
        let places = |text: &str| {
            let at = |(i, _): (usize, char)| text[i..].starts_with(self.new).then_some(i);
            text.char_indices().filter_map(at).collect::<Vec<_>>()
        };
        let before = if self.count == 1 {
            let start: usize = after
                .split_inclusive('\n')
                .take(self.line - 1)
                .map(str::len)
                .sum();
            let len = after[start..]
                .find('\n')
                .map_or(after.len() - start, |n| n + 1);
            let from = |(i, _): (usize, char)| {
                (i < len && after[start + i..].starts_with(self.new)).then_some(start + i)
            };
            let here: Vec<usize> = after[start..]
                .char_indices()
                .map_while(|c| (c.0 < len).then_some(c))
                .filter_map(from)
                .collect();
            let [at] = here[..] else { return None };
            format!(
                "{}{}{}",
                &after[..at],
                self.old,
                &after[at + self.new.len()..]
            )
        } else {
            if places(after).len() != self.count {
                return None;
            }
            after.replace(self.new, self.old)
        };
        (self.apply(&before).as_deref() == Some(after)).then_some(before)
    }
}

fn change(call: &ToolCall, old: String, new: String) -> Option<FileDiff> {
    let path = call.diff.as_ref()?.path.clone();
    let old = Some(old);
    Some(FileDiff { path, old, new })
}

/// The change a call that has not run would make to its file as it is now, and whether it
/// replaces a file whose text cannot be shown.
pub fn proposed(tool: &str, input: &Value, cwd: &Path) -> (Option<FileDiff>, bool) {
    let path = arg(input, "path");
    let file = resolve(path, cwd);
    let before = text_of(&file);
    let of = |old: String, new: String| FileDiff {
        path: path.to_string(),
        old: Some(old),
        new,
    };
    match (tool, before) {
        _ if path.is_empty() => (None, false),
        ("write_file", Some(b)) => (Some(of(b, arg(input, "content").to_string())), false),
        ("write_file", None) => (None, file.symlink_metadata().is_ok()),
        ("edit_file", Some(b)) => {
            let old = arg(input, "old_string");
            let n = if old.is_empty() {
                0
            } else {
                b.matches(old).count()
            };
            if n == 1 || (n > 1 && all(input)) {
                let after = b.replace(old, arg(input, "new_string"));
                (Some(of(b, after)), false)
            } else {
                (None, false)
            }
        }
        _ => (None, false),
    }
}

/// A finished edit placed in its file as the file is now. `None` when it does not fit there in
/// just one way.
pub fn rebuilt(call: &ToolCall, cwd: &Path) -> Option<FileDiff> {
    if call.name != "edit_file" || call.status != ToolStatus::Completed {
        return None;
    }
    let after = text_of(&resolve(arg(&call.input, "path"), cwd))?;
    let before = Swap::of(call)?.undo(&after)?;
    change(call, before, after)
}

/// Why the diff of a call is not all of what it did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Partial {
    /// It replaced a file, and what was in it is not known.
    Overwrite,
    /// It has not said yet whether it replaces one.
    Unsaid,
    /// The diff is one of this many places (`None`: every one that matches).
    Places(Option<usize>),
}

/// The diff is only what the call was asked to swap.
pub fn is_snippet(call: &ToolCall) -> bool {
    call.name == "edit_file"
        && call.diff.as_ref().is_some_and(|d| {
            d.old.as_deref() == Some(arg(&call.input, "old_string"))
                && d.new == arg(&call.input, "new_string")
        })
}

pub fn partial(call: &ToolCall) -> Option<Partial> {
    let d = call.diff.as_ref()?;
    let output = call.output.as_deref().unwrap_or("");
    if call.name == "write_file" && d.old.is_none() {
        return match call.status {
            ToolStatus::Completed => output
                .starts_with("Overwrote ")
                .then_some(Partial::Overwrite),
            _ => Some(Partial::Unsaid),
        };
    }
    if !is_snippet(call) || !all(&call.input) {
        return None;
    }
    match report(output) {
        Some((1, _)) => None,
        said => Some(Partial::Places(said.map(|s| s.0))),
    }
}

/// The line of the file the diff begins at, when that is known.
pub fn first_line(call: &ToolCall) -> Option<usize> {
    if !is_snippet(call) {
        return Some(1);
    }
    report(call.output.as_deref()?).map(|(_, line)| line)
}

/// A line of the index of wizard's copies.
struct Record {
    turn: u64,
    tool: String,
    path: PathBuf,
    snap: String,
    existed_before: bool,
}

impl Record {
    fn read(line: &str) -> Option<Record> {
        let v: Value = serde_json::from_str(line).ok()?;
        Some(Record {
            turn: v.get("turn")?.as_u64()?,
            tool: arg(&v, "tool").to_string(),
            path: PathBuf::from(arg(&v, "path")),
            snap: arg(&v, "snap").to_string(),
            existed_before: v.get("existed_before")?.as_bool()?,
        })
    }
}

/// Follows a turn's calls to know what was in a file before each edit.
///
/// Wizard copies a file before the first edit to it in a turn, and before it says the call has
/// started, so a copy that is new when a call starts was made for that call, unless something
/// that can edit files by itself ran in between. After that, a file is as the last edit left
/// it for as long as nothing else ran.
#[derive(Debug, Default)]
pub struct Edits {
    seen: HashSet<(u64, PathBuf)>,
    /// Copies not used yet, with the tool each was made for.
    fresh: HashMap<PathBuf, (String, PathBuf)>,
    /// Files as the last edit left them.
    left: HashMap<PathBuf, String>,
    /// What was in the file of a call that is running.
    before: HashMap<String, String>,
    /// An agent was started: it may still be at work, beside what is seen here.
    shared: bool,
}

impl Edits {
    /// A turn starts.
    pub fn turn(&mut self, cwd: &Path) {
        self.before.clear();
        self.scan(cwd);
        self.disturbed();
    }

    /// Something ran that may have changed any file.
    pub fn disturbed(&mut self) {
        self.fresh.clear();
        self.left.clear();
    }

    fn scan(&mut self, cwd: &Path) {
        let root = cwd.join(".wizard/checkpoints");
        let Some(index) = text_of(&root.join("index.jsonl")) else {
            return;
        };
        let records: Vec<Record> = index.lines().filter_map(Record::read).collect();
        let last = records.iter().map(|r| r.turn).max();
        for r in records {
            if self.seen.insert((r.turn, r.path.clone()))
                && r.existed_before
                && Some(r.turn) == last
            {
                self.fresh.insert(r.path, (r.tool, root.join(r.snap)));
            }
        }
    }

    /// The file of a call whose effect on it can be followed.
    fn file(call: &ToolCall, cwd: &Path) -> Option<PathBuf> {
        let path = arg(&call.input, "path");
        let followed = matches!(call.name.as_str(), "write_file" | "edit_file");
        (followed && !path.is_empty()).then(|| resolve(path, cwd))
    }

    fn only_looks(call: &ToolCall) -> bool {
        matches!(call.kind, ToolKind::Read | ToolKind::Search)
    }

    pub fn start(&mut self, call: &ToolCall, cwd: &Path) {
        self.scan(cwd);
        if let Some(file) = Self::file(call, cwd) {
            let left = self.left.remove(&file);
            let copy = self.fresh.remove(&file);
            if !self.shared {
                let copy = copy.filter(|c| c.0 == call.name);
                if let Some(text) = left.or_else(|| text_of(&copy?.1)) {
                    self.before.insert(call.id.clone(), text);
                }
            }
        } else if !Self::only_looks(call) {
            self.shared |= crate::transcript::is_agent(call);
            self.disturbed();
        }
    }

    /// Put what is known in the diff of a call, running or finished.
    pub fn fill(&self, call: &mut ToolCall) {
        if call.name == "write_file" {
            if let (Some(d), Some(b)) = (&mut call.diff, self.before.get(&call.id)) {
                d.old.get_or_insert_with(|| b.clone());
            }
        }
    }

    pub fn finish(&mut self, call: &mut ToolCall, cwd: &Path) {
        let Some(file) = Self::file(call, cwd) else {
            if !Self::only_looks(call) {
                // the copies made for what it did itself
                self.scan(cwd);
                self.disturbed();
            }
            return;
        };
        let before = self.before.remove(&call.id);
        if call.status != ToolStatus::Completed {
            return;
        }
        let after = if call.name == "write_file" {
            let output = call.output.as_deref().unwrap_or("");
            match before.filter(|_| output.starts_with("Overwrote ")) {
                Some(b) => {
                    let new = arg(&call.input, "content").to_string();
                    call.diff = change(call, b, new).or(call.diff.take());
                }
                None => {
                    if let Some(d) = call
                        .diff
                        .as_mut()
                        .filter(|_| output.starts_with("Created "))
                    {
                        d.old = None;
                    }
                }
            }
            Some(arg(&call.input, "content").to_string())
        } else {
            let redone = Swap::of(call).zip(before).and_then(|(s, b)| {
                let after = s.apply(&b)?;
                change(call, b, after)
            });
            let placed = redone.or_else(|| rebuilt(call, cwd));
            let after = placed.as_ref().map(|d| d.new.clone());
            call.diff = placed.or(call.diff.take());
            after
        };
        // a formatter that ran after it, or the next edit already, makes it something else
        if let Some(after) = after.filter(|a| text_of(&file).as_ref() == Some(a)) {
            self.left.insert(file, after);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::diff_counts;
    use serde_json::json;

    /// A project with wizard's copies, and its tools as wizard runs them.
    struct Project {
        dir: PathBuf,
        edits: Edits,
        turn: u64,
        copied: HashSet<String>,
        calls: usize,
    }

    impl Project {
        fn new(name: &str) -> Project {
            let dir = std::env::temp_dir()
                .join(format!("wizard-tui-edits-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join(".wizard/checkpoints")).unwrap();
            let mut p = Project {
                dir,
                edits: Edits::default(),
                turn: 0,
                copied: HashSet::new(),
                calls: 0,
            };
            p.turn();
            p
        }

        fn turn(&mut self) {
            self.turn += 1;
            self.copied.clear();
            self.edits.turn(&self.dir);
        }

        fn put(&self, file: &str, text: &str) {
            std::fs::write(self.dir.join(file), text).unwrap();
        }

        fn copy(&mut self, tool: &str, file: &str) {
            if !self.copied.insert(file.into()) {
                return;
            }
            let (root, path) = (self.dir.join(".wizard/checkpoints"), self.dir.join(file));
            let snap = format!("{}/{}.snap", self.turn, self.copied.len());
            std::fs::create_dir_all(root.join(self.turn.to_string())).unwrap();
            let existed_before = std::fs::copy(&path, root.join(&snap)).is_ok();
            let snap = if existed_before { snap } else { String::new() };
            let r = json!({"turn": self.turn, "tool": tool, "path": path, "snap": snap,
                "existed_before": existed_before});
            let mut index = std::fs::read_to_string(root.join("index.jsonl")).unwrap_or_default();
            index.push_str(&format!("{r}\n"));
            std::fs::write(root.join("index.jsonl"), index).unwrap();
        }

        fn begin(&mut self, name: &str, kind: ToolKind, input: Value) -> ToolCall {
            self.calls += 1;
            let path = arg(&input, "path").to_string();
            let diff = match name {
                "write_file" => Some((None, "content")),
                "edit_file" => Some((Some(arg(&input, "old_string").to_string()), "new_string")),
                _ => None,
            };
            let call = ToolCall {
                id: self.calls.to_string(),
                name: name.into(),
                kind,
                status: ToolStatus::Running,
                diff: diff.map(|(old, new)| FileDiff {
                    path: path.clone(),
                    old,
                    new: arg(&input, new).to_string(),
                }),
                input,
                ..ToolCall::default()
            };
            if call.diff.is_some() {
                self.copy(name, &path);
            }
            self.edits.start(&call, &self.dir);
            call
        }

        fn end(&mut self, mut call: ToolCall, output: String) -> ToolCall {
            call.status = ToolStatus::Completed;
            call.output = Some(output);
            self.edits.finish(&mut call, &self.dir);
            call
        }

        fn write(&mut self, file: &str, text: &str) -> ToolCall {
            let input = json!({"path": file, "content": text});
            let call = self.begin("write_file", ToolKind::Edit, input);
            let existed = self.dir.join(file).exists();
            self.put(file, text);
            let verb = if existed { "Overwrote" } else { "Created" };
            self.end(call, format!("{verb} {file} ({} bytes)", text.len()))
        }

        fn edit(&mut self, file: &str, old: &str, new: &str, all: bool) -> ToolCall {
            let input =
                json!({"path": file, "old_string": old, "new_string": new, "replace_all": all});
            let call = self.begin("edit_file", ToolKind::Edit, input);
            let text = std::fs::read_to_string(self.dir.join(file)).unwrap();
            let (n, line) = (
                text.matches(old).count(),
                line_of(&text, text.find(old).unwrap()),
            );
            assert!(n == 1 || all);
            self.put(file, &text.replace(old, new));
            self.end(
                call,
                match n {
                    1 => format!("Edited {file}: replaced 1 occurrence (line {line})"),
                    n => format!("Edited {file}: replaced {n} occurrences (first at line {line})"),
                },
            )
        }

        fn run(&mut self, kind: ToolKind, name: &str, what: impl FnOnce(&mut Project)) {
            let call = self.begin(name, kind, json!({}));
            what(self);
            self.end(call, String::new());
        }
    }

    impl Drop for Project {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn counts(c: &ToolCall) -> (usize, usize) {
        assert_eq!(partial(c), None, "all of it is known");
        diff_counts(c.diff.as_ref().unwrap())
    }

    const NAMES: &str =
        "let foo = 1;\nlet x = 0;\nlet foo = 2;\nfoo\nfoo\nlet bar = 9;\nfoo\nfoo\n";

    #[test]
    fn what_an_overwrite_removed_and_every_replaced_place_are_there() {
        let mut p = Project::new("true");
        let config: String = (0..40).map(|i| format!("line {i}\n")).collect();
        p.put("config.txt", &config);
        p.put("names.txt", NAMES);
        assert_eq!(counts(&p.write("config.txt", "one\n")), (1, 40));
        // one `bar` was there before: only the copy tells it from the new ones
        assert_eq!(counts(&p.edit("names.txt", "foo", "bar", true)), (6, 6));
        // edited again: the copy is not what was there any more, what the last one left is
        assert_eq!(counts(&p.write("config.txt", "one\ntwo\n")), (1, 0));
        assert_eq!(counts(&p.edit("config.txt", "two\n", "", false)), (0, 1));
        assert_eq!(counts(&p.write("new.txt", "a\nb\n")), (2, 0));
        p.turn();
        assert_eq!(counts(&p.write("config.txt", "")), (0, 1));
    }

    #[test]
    fn what_may_have_changed_in_between_is_not_made_up() {
        let mut p = Project::new("between");
        p.put("a.txt", "1\n2\n3\n");
        p.write("a.txt", "4\n");
        p.run(ToolKind::Execute, "execute", |p| p.put("a.txt", "5\n6\n"));
        let c = p.write("a.txt", "7\n");
        assert_eq!(partial(&c), Some(Partial::Overwrite));
        assert_eq!(c.diff.unwrap().old, None);
        // reading changes nothing
        p.run(ToolKind::Read, "read_file", |_| {});
        assert_eq!(counts(&p.write("a.txt", "7\n8\n")), (1, 0));
        // a formatter after the edit
        p.edits.left.clear();
        let input = json!({"path": "a.txt", "content": "x"});
        let call = p.begin("write_file", ToolKind::Edit, input);
        p.put("a.txt", "x\n");
        p.end(call, "Overwrote a.txt (1 bytes)".into());
        let c = p.write("a.txt", "y\n");
        assert_eq!(partial(&c), Some(Partial::Overwrite));
        // a tool that edits files by itself: the copy was made for it
        p.turn();
        p.run(ToolKind::Other, "code", |p| {
            p.copy("write_file", "a.txt");
            p.put("a.txt", "from the tool\n");
        });
        let c = p.write("a.txt", "z\n");
        assert_eq!(partial(&c), Some(Partial::Overwrite));
    }

    #[test]
    fn an_edit_is_placed_by_the_file_only_when_it_fits_one_way() {
        let p = Project::new("placed");
        let call = |old: &str, new: &str, all: bool, output: &str| ToolCall {
            name: "edit_file".into(),
            kind: ToolKind::Edit,
            status: ToolStatus::Completed,
            input: json!({"path": "f", "old_string": old, "new_string": new, "replace_all": all}),
            output: Some(output.into()),
            diff: Some(FileDiff {
                path: "f".into(),
                old: Some(old.into()),
                new: new.into(),
            }),
            ..ToolCall::default()
        };
        let one = |line: usize| format!("Edited f: replaced 1 occurrence (line {line})");
        // the line says which of the two it was
        p.put("f", "b\nx\nb\n");
        let c = call("a", "b", false, &one(3));
        assert_eq!(rebuilt(&c, &p.dir).unwrap().old.unwrap(), "b\nx\na\n");
        assert_eq!((first_line(&c), partial(&c)), (Some(3), None));
        // twice on its line, overlapping itself, gone since, or a line that is not there
        for (text, new, line) in [
            ("b b\n", "b", 1),
            ("aaa\n", "aa", 1),
            ("c\n", "b", 1),
            ("b\n", "b", 9),
        ] {
            p.put("f", text);
            assert_eq!(
                rebuilt(&call("q", new, false, &one(line)), &p.dir),
                None,
                "{text:?}"
            );
        }
        // what it took out leaves no trace of where
        assert_eq!(rebuilt(&call("q", "", false, &one(1)), &p.dir), None);
        let six = "Edited f: replaced 6 occurrences (first at line 1)";
        let c = call("foo", "bar", true, six);
        p.put("f", &NAMES.replace("foo", "bar"));
        assert_eq!(rebuilt(&c, &p.dir), None, "seven are there now");
        assert_eq!(partial(&c), Some(Partial::Places(Some(6))));
        p.put("f", &NAMES.replace("bar", "baz").replace("foo", "bar"));
        assert_eq!(diff_counts(&rebuilt(&c, &p.dir).unwrap()), (6, 6));
        // wizard says it some other way: no number is made up
        assert_eq!(first_line(&call("a", "b", false, "ok")), None);
        assert_eq!(
            report("Edited a: replaced 2 occurrences (first at line 7)\nmore"),
            Some((2, 7))
        );
    }

    #[test]
    fn a_prompt_shows_what_would_really_change() {
        let p = Project::new("prompt");
        p.put("f", NAMES);
        let of = |tool: &str, input: Value| proposed(tool, &input, &p.dir);
        let (d, hidden) = of("write_file", json!({"path": "f", "content": "x\n"}));
        assert_eq!((diff_counts(&d.unwrap()), hidden), ((1, 8), false));
        let swap =
            json!({"path": "f", "old_string": "foo", "new_string": "bar", "replace_all": true});
        assert_eq!(diff_counts(&of("edit_file", swap).0.unwrap()), (6, 6));
        // not unique: wizard will not do it
        let swap = json!({"path": "f", "old_string": "foo", "new_string": "bar"});
        assert_eq!(of("edit_file", swap), (None, false));
        let new = json!({"path": "new", "content": "x"});
        assert_eq!(of("write_file", new), (None, false));
        std::fs::write(p.dir.join("binary"), [0xff, 0xfe, 0]).unwrap();
        let over = json!({"path": "binary", "content": "x"});
        assert_eq!(of("write_file", over), (None, true), "there, and not text");
    }
}
