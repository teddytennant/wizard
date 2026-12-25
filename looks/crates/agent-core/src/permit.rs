//! What a permission request asks, in one model for every look: the file change an edit would
//! make (new files included), the lines of it worth showing, and the choices that answer it.
//! A look draws these in its own colours and frame.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::{FileDiff, PermissionRequest};

/// Files larger than this are not read.
const LARGEST: u64 = 4 << 20;

/// `path` as wizard finds it.
pub fn resolve(path: &str, cwd: &Path) -> PathBuf {
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    match path.strip_prefix('~') {
        Some("") => home().unwrap_or_else(|| cwd.join(path)),
        Some(rest) if rest.starts_with('/') => {
            home().map_or_else(|| cwd.join(path), |h| h.join(&rest[1..]))
        }
        _ => cwd.join(path),
    }
}

pub fn text_of(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    (meta.is_file() && meta.len() <= LARGEST).then_some(())?;
    std::fs::read_to_string(path).ok()
}

pub fn arg<'a>(input: &'a Value, name: &str) -> &'a str {
    input.get(name).and_then(Value::as_str).unwrap_or("")
}

pub fn all(input: &Value) -> bool {
    input.get("replace_all").and_then(Value::as_bool) == Some(true)
}

/// The change a call that has not run would make to its file as it is now, and whether it
/// replaces a file whose text cannot be shown. A file that is not there yet is a diff with no
/// old text: every line of it is new.
pub fn proposed(tool: &str, input: &Value, cwd: &Path) -> (Option<FileDiff>, bool) {
    let path = arg(input, "path");
    let file = resolve(path, cwd);
    let before = text_of(&file);
    let of = |old: Option<String>, new: String| FileDiff {
        path: path.to_string(),
        old,
        new,
    };
    match (tool, before) {
        _ if path.is_empty() => (None, false),
        ("write_file", Some(b)) => (Some(of(Some(b), arg(input, "content").to_string())), false),
        ("write_file", None) if file.symlink_metadata().is_ok() => (None, true),
        ("write_file", None) => (Some(of(None, arg(input, "content").to_string())), false),
        ("edit_file", Some(b)) => {
            let old = arg(input, "old_string");
            let n = if old.is_empty() {
                0
            } else {
                b.matches(old).count()
            };
            if n == 1 || (n > 1 && all(input)) {
                let after = b.replace(old, arg(input, "new_string"));
                (Some(of(Some(b), after)), false)
            } else {
                (None, false)
            }
        }
        _ => (None, false),
    }
}

/// A line of a preview.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Add,
    Del,
    Context,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub mark: Mark,
    /// The line's number in the new file (the old one for a deleted line).
    pub line: usize,
    pub text: String,
}

/// The lines of a file change a person decides on: the changed lines with two around them, or
/// the start of a new file, cut at `room` rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preview {
    pub path: String,
    pub new_file: bool,
    pub added: usize,
    pub removed: usize,
    pub rows: Vec<Row>,
    /// Rows left out for want of room.
    pub more: usize,
}

/// What `request` would change, when it is an edit or a write wizard could work out.
pub fn preview(request: &PermissionRequest, room: usize) -> Option<Preview> {
    use similar::{ChangeTag, TextDiff};
    let diff = request.diff.as_ref()?;
    let old = diff.old.as_deref().unwrap_or("");
    let text = TextDiff::from_lines(old, &diff.new);
    let (mut added, mut removed) = (0, 0);
    let mut rows = Vec::new();
    for (n, group) in text.grouped_ops(2).iter().enumerate() {
        if n > 0 {
            // a gap between two hunks
            rows.push(Row {
                mark: Mark::Context,
                line: 0,
                text: String::new(),
            });
        }
        for op in group {
            for change in text.iter_changes(op) {
                let (mark, line) = match change.tag() {
                    ChangeTag::Insert => (Mark::Add, change.new_index()),
                    ChangeTag::Delete => (Mark::Del, change.old_index()),
                    ChangeTag::Equal => (Mark::Context, change.new_index()),
                };
                match mark {
                    Mark::Add => added += 1,
                    Mark::Del => removed += 1,
                    Mark::Context => {}
                }
                rows.push(Row {
                    mark,
                    line: line.map_or(0, |i| i + 1),
                    text: change.value().trim_end_matches('\n').to_string(),
                });
            }
        }
    }
    let more = rows.len().saturating_sub(room);
    rows.truncate(room);
    Some(Preview {
        path: diff.path.clone(),
        new_file: diff.old.is_none(),
        added,
        removed,
        rows,
        more,
    })
}

impl Preview {
    /// What the change is called: `new file w.txt +30` or `edit main.rs +1 -1`.
    pub fn heading(&self) -> String {
        let name = self.path.rsplit('/').next().unwrap_or(&self.path);
        match (self.new_file, self.removed) {
            (true, _) => format!("new file {name} +{}", self.added),
            (false, 0) => format!("edit {name} +{}", self.added),
            (false, removed) => format!("edit {name} +{} -{removed}", self.added),
        }
    }
}

impl Row {
    /// `  12 +text`, the line number padded to `digits`.
    pub fn line(&self, digits: usize) -> String {
        if self.line == 0 {
            return format!("{:>digits$} ...", "");
        }
        let sign = match self.mark {
            Mark::Add => '+',
            Mark::Del => '-',
            Mark::Context => ' ',
        };
        format!("{:>digits$} {sign}{}", self.line, self.text)
    }
}

/// What an option of a permission prompt does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Allow,
    Always,
    Deny,
}

impl Answer {
    /// What the option is called, in every look.
    pub fn label(self) -> &'static str {
        match self {
            Answer::Allow => "allow",
            Answer::Always => "always allow",
            Answer::Deny => "deny",
        }
    }
}

/// The options of a permission prompt, in the order they are numbered, with the key of each:
/// `y`, `a` (only when wizard has a rule to remember) and `n`.
pub fn choices(request: &PermissionRequest) -> Vec<(Answer, char, String)> {
    let mut all = vec![(Answer::Allow, 'y', Answer::Allow.label().to_string())];
    if !request.rule.is_empty() {
        let rule = request
            .rule
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        // "allow all edits and file commands during this session" already says it
        let label = if rule.starts_with("allow ") {
            format!("always {rule}")
        } else {
            format!("{} {rule}", Answer::Always.label())
        };
        let label = match request.kept.as_str() {
            "" => label,
            kept => format!("{label} ({kept})"),
        };
        all.push((Answer::Always, 'a', label));
    }
    all.push((Answer::Deny, 'n', Answer::Deny.label().to_string()));
    all
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_new_file_shows_its_lines() {
        let dir = std::env::temp_dir().join(format!("permit-new-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let input = json!({"path": "w.txt", "content": "one\ntwo\nthree\n"});
        let (diff, replaces) = proposed("write_file", &input, &dir);
        assert!(!replaces);
        let request = PermissionRequest {
            diff,
            ..PermissionRequest::default()
        };
        let preview = preview(&request, 2).expect("a preview");
        assert!(preview.new_file);
        assert_eq!((preview.added, preview.removed, preview.more), (3, 0, 1));
        assert_eq!(preview.rows[0].text, "one");
        assert_eq!(preview.rows[1].line, 2);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_edit_shows_the_change_with_its_neighbours() {
        let request = PermissionRequest {
            diff: Some(FileDiff {
                path: "m.rs".into(),
                old: Some("a\nb\nc\nd\ne\nf\ng\n".into()),
                new: "a\nb\nc\nD\ne\nf\ng\n".into(),
            }),
            ..PermissionRequest::default()
        };
        let rows = preview(&request, 50).expect("a preview").rows;
        let marks: Vec<Mark> = rows.iter().map(|r| r.mark).collect();
        assert_eq!(marks.iter().filter(|m| **m == Mark::Del).count(), 1);
        assert_eq!(rows.len(), 6, "{rows:?}");
        assert_eq!((rows[2].line, rows[2].text.as_str()), (4, "d"));
    }

    #[test]
    fn the_always_choice_says_how_long_it_lasts() {
        let request = PermissionRequest {
            rule: "git commit:*".into(),
            kept: "saved in .claude/settings.local.json".into(),
            ..PermissionRequest::default()
        };
        assert_eq!(
            choices(&request)[1].2,
            "always allow git commit:* (saved in .claude/settings.local.json)"
        );
    }

    #[test]
    fn the_session_choice_reads_once() {
        let request = PermissionRequest {
            rule: "allow all edits and file commands during this session".into(),
            ..PermissionRequest::default()
        };
        assert_eq!(
            choices(&request)[1].2,
            "always allow all edits and file commands during this session"
        );
    }
}
