//! How each finished thing reads in the scrollback: the user's message, a tool call, an edit's
//! diff, a notice, the payout line. Pure functions from data to rows.

use std::path::Path;

use agent_core::{FileDiff, PermissionRequest, ToolCall, ToolKind, ToolStatus};
use ratatui::style::{Color, Modifier, Style};

use crate::edits::{self, Partial};
use crate::style;
use crate::text::{self, plain, span, wrap, Line};
use crate::tint;

/// The column everything the agent says starts in.
pub const INDENT: usize = 2;

/// Rows of a failed command's output: the end of it, where the error is.
const FAILED_ROWS: usize = 6;
/// Rows of a command's output shown under it once it worked: how it began.
const OUTPUT_ROWS: usize = 4;
/// Rows of an edit's diff shown in the scrollback.
const DIFF_ROWS: usize = 14;

/// The user's message: the prompt glyph, then the text, wrapped under itself.
/// How many rows of a long message (a log pasted into it) the conversation shows.
const USER_ROWS: usize = 10;

/// `user`, cut when it is long: the pop-out has all of it.
pub fn user_short(text: &str, cols: usize, marks: bool) -> Vec<Line> {
    let mut rows = user(text, cols, marks);
    // a row or two more are shown rather than counted
    if rows.len() > USER_ROWS + 2 {
        let more = rows.len() - USER_ROWS;
        rows.truncate(USER_ROWS);
        rows.push(Line::new(vec![
            plain("  "),
            span(format!("… +{}", count(more, "row", "rows")), style::dim()),
        ]));
    }
    rows
}

pub fn user(text: &str, cols: usize, marks: bool) -> Vec<Line> {
    let mut rows = Vec::new();
    for (i, para) in text::clean(text).lines().enumerate() {
        let lead = if i == 0 {
            span("› ", style::bold())
        } else {
            plain("  ")
        };
        let line = Line::new(vec![lead, span(para.to_string(), style::bold())]);
        rows.extend(wrap(&line, cols, 2));
    }
    if rows.is_empty() {
        rows.push(Line::new(vec![span("› ", style::bold())]));
    }
    if marks {
        // the message is a prompt for the terminal's jump-to-prompt, its answer the output
        let first = std::mem::take(&mut rows[0].raw);
        rows[0].raw = format!("{}{first}", crate::termcap::mark_prompt());
    }
    rows
}

/// It puts a whole new text in place of a file's.
fn overwrites(call: &ToolCall) -> bool {
    let known = call.diff.as_ref().is_some_and(|d| d.old.is_some());
    call.name == "write_file" && (known || edits::partial(call) == Some(Partial::Overwrite))
}

/// What a tool is called on screen: a short verb, not the backend's function name.
pub fn label(call: &ToolCall) -> String {
    if is_agent(call) {
        return "agent".into();
    }
    if is_listing(call) {
        return "list".into();
    }
    match call.kind {
        ToolKind::Execute => "run".into(),
        ToolKind::Read => "read".into(),
        ToolKind::Edit if overwrites(call) => "overwrite".into(),
        ToolKind::Edit if call.diff.as_ref().is_some_and(|d| d.old.is_none()) => "write".into(),
        // refused or failed: there is no diff to tell by
        ToolKind::Edit if call.name == "write_file" && call.diff.is_none() => "write".into(),
        ToolKind::Edit => "edit".into(),
        ToolKind::Search => "search".into(),
        ToolKind::Fetch => "fetch".into(),
        ToolKind::Think => "think".into(),
        ToolKind::Other => {
            let n = call.name.trim();
            // an MCP tool is `mcp__server__tool`: say the server and the tool, once each
            let n = n.strip_prefix("mcp__").unwrap_or(n);
            match n {
                "todo_write" | "TodoWrite" | "update_plan" => "plan".into(),
                "" => "tool".into(),
                n => n
                    .split("__")
                    .filter(|p| !p.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ")
                    .replace('_', " "),
            }
        }
    }
}

/// A directory listing or a glob, which reads names rather than a file.
pub fn is_listing(call: &ToolCall) -> bool {
    matches!(
        call.name.as_str(),
        "list_files" | "list_dir" | "list_directory" | "glob" | "Glob" | "LS" | "ls"
    )
}

/// What copying `text` is said to have done.
pub fn copied(text: &str) -> String {
    match text.lines().count() {
        1 => format!("copied {}", count(text.chars().count(), "char", "chars")),
        n => format!("copied {n} lines"),
    }
}

/// `1 line`, `3 lines`.
pub fn count(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

/// A subagent run, whose own calls carry its id as their parent.
pub fn is_agent(call: &ToolCall) -> bool {
    matches!(
        call.name.as_str(),
        "task" | "Task" | "agent" | "Agent" | "subagent" | "spawn_agent" | "delegate"
    )
}

/// All of what a permission request would do, uncut: its command, or what it names.
pub fn request_text(req: &PermissionRequest) -> String {
    let cmd = req.input.get("command").and_then(|v| v.as_str());
    let text = text::clean(cmd.unwrap_or(&req.title));
    if text.trim().is_empty() {
        return target(&request_call(req));
    }
    text
}

fn request_call(req: &PermissionRequest) -> ToolCall {
    ToolCall {
        name: req.tool.clone(),
        kind: req.kind,
        title: req.title.clone(),
        input: req.input.clone(),
        diff: req.diff.clone(),
        ..ToolCall::default()
    }
}

/// `request_text` wrapped to `cols`.
pub fn request_rows(req: &PermissionRequest, cols: usize) -> Vec<Line> {
    request_text(req)
        .lines()
        .flat_map(|l| {
            let row = Line::new(vec![plain(" ".repeat(INDENT + 2)), plain(l.to_string())]);
            text::wrap(&row, cols, INDENT + 2)
        })
        .collect()
}

/// What the tool acted on, in one line.
pub fn target(call: &ToolCall) -> String {
    let from_input = |k: &str| {
        call.input
            .get(k)
            .and_then(|v| v.as_str())
            .map(str::to_string)
    };
    let t = if is_agent(call) {
        from_input("description").unwrap_or_else(|| call.title.clone())
    } else if !call.title.is_empty() {
        call.title.clone()
    } else {
        [
            "command",
            "file_path",
            "path",
            "pattern",
            "glob",
            "url",
            "query",
        ]
        .iter()
        .find_map(|k| from_input(k))
        .unwrap_or_default()
    };
    let t = text::clean(&t);
    // a title that only names the tool again (`brave:browser_click`) says nothing new
    let squash = |s: &str| {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .collect::<String>()
            .to_lowercase()
    };
    if !t.is_empty()
        && (squash(&t) == squash(&label(call))
            || squash(&t) == squash(&call.name.replace("mcp__", "")))
    {
        return String::new();
    }
    let first = t.lines().next().unwrap_or("").trim();
    // a command of several lines says that it goes on
    if t.trim().lines().count() > 1 {
        format!("{first} …")
    } else {
        first.to_string()
    }
}

/// The target is a file path that can be a link.
fn path_target(call: &ToolCall) -> Option<String> {
    if let Some(d) = &call.diff {
        return Some(d.path.clone());
    }
    match call.kind {
        ToolKind::Read | ToolKind::Edit
            if !is_listing(call) || call.input.get("path").is_some() =>
        {
            let t = target(call);
            (!t.is_empty() && !t.contains(' ')).then_some(t)
        }
        _ => None,
    }
}

/// `+12 −3` for an edit.
pub fn diff_counts(d: &FileDiff) -> (usize, usize) {
    let old = d.old.as_deref().unwrap_or("");
    let diff = similar::TextDiff::from_lines(old, &d.new);
    let mut add = 0;
    let mut del = 0;
    for c in diff.iter_all_changes() {
        match c.tag() {
            similar::ChangeTag::Insert => add += 1,
            similar::ChangeTag::Delete => del += 1,
            similar::ChangeTag::Equal => {}
        }
    }
    (add, del)
}

/// The facts that go after a finished call's target: line counts, match counts, exit codes.
fn facts(call: &ToolCall) -> Vec<text::Span> {
    let mut out = Vec::new();
    if let Some(partial) = edits::partial(call) {
        // any count of lines would be wrong
        let said = match partial {
            Partial::Places(Some(n)) => format!("{n} places"),
            Partial::Places(None) => "every match".into(),
            Partial::Overwrite => "old text not known".into(),
            Partial::Unsaid => return out,
        };
        out.push(span(said, style::dim()));
        return out;
    }
    if let Some(d) = &call.diff {
        let (a, r) = diff_counts(d);
        out.push(span(format!("+{a}"), style::ok()));
        if r > 0 {
            out.push(plain(" "));
            out.push(span(format!("−{r}"), style::err()));
        }
        return out;
    }
    let output = call.output.as_deref().unwrap_or("");
    let n = output.lines().count();
    match call.kind {
        _ if is_listing(call) && call.status == ToolStatus::Completed => {
            let names = output
                .lines()
                .filter(|l| !l.trim().is_empty() && !l.starts_with('('))
                .count();
            out.push(span(
                if names == 0 {
                    "empty".into()
                } else {
                    count(names, "entry", "entries")
                },
                style::dim(),
            ))
        }
        ToolKind::Read if call.status == ToolStatus::Completed && n > 0 => {
            out.push(span(count(n, "line", "lines"), style::dim()))
        }
        ToolKind::Search if call.status == ToolStatus::Completed => {
            let m = output.lines().filter(|l| !l.trim().is_empty()).count();
            out.push(span(
                if m == 1 {
                    "1 match".into()
                } else {
                    format!("{m} matches")
                },
                style::dim(),
            ))
        }
        _ => {}
    }
    if call.status == ToolStatus::Failed {
        if let Some(code) = exit_code(output) {
            out.push(span(format!("exit {code}"), style::err()));
        }
    }
    out
}

/// Output that is not text: replacement characters from a lossy decode, or many control bytes.
pub fn looks_binary(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    let sample: Vec<char> = s.chars().take(2048).collect();
    let bad = sample
        .iter()
        .filter(|c| {
            **c == '\u{FFFD}' || (c.is_control() && !matches!(c, '\n' | '\r' | '\t' | '\x1b'))
        })
        .count();
    bad * 20 > sample.len()
}

/// An exit status the output states, `exit code: 2` or `exit status 2`.
pub fn exit_code(output: &str) -> Option<i32> {
    let lower = output.to_ascii_lowercase();
    for key in [
        "exit code: ",
        "exit code ",
        "exit status: ",
        "exit status ",
        "exited with ",
    ] {
        if let Some(i) = lower.rfind(key) {
            let rest = &lower[i + key.len()..];
            let digits: String = rest
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '-')
                .collect();
            if let Ok(n) = digits.parse() {
                return Some(n);
            }
        }
    }
    None
}

/// The glyph that says where a call is.
pub fn state_glyph(status: ToolStatus, spin: &'static str) -> text::Span {
    match status {
        ToolStatus::Pending | ToolStatus::Running => plain(spin),
        ToolStatus::Completed => span("●", style::ok()),
        ToolStatus::Failed => span("✕", style::err()),
    }
}

/// A header for a call the user stopped or refused: a dim square and the word, not a red cross.
pub fn mark_quiet(head: &mut Line, word: &str, cols: usize) {
    // the word has its room before anything else does
    *head = std::mem::take(head).truncate(cols.saturating_sub(word.len() + 2));
    if let Some(g) = head.spans.get_mut(1) {
        *g = span("◼", style::dim());
    }
    // the exit code of a killed command is not news
    head.spans
        .retain(|s| !(s.text.starts_with("exit ") && s.style == style::err()));
    head.push(span(format!("  {word}"), style::dim()));
}

/// What the user typed when they turned a call down, under its header.
pub fn reason_rows(reason: &str, cols: usize) -> Vec<Line> {
    crate::text::clean(reason)
        .lines()
        .flat_map(|l| {
            let row = Line::new(vec![
                plain(" ".repeat(INDENT + 2)),
                span(l.to_string(), style::dim()),
            ]);
            crate::text::wrap(&row, cols, INDENT + 2)
        })
        .collect()
}

/// The one header row of a call: glyph, label, target, facts, time.
pub fn tool_header(
    call: &ToolCall,
    spin: &'static str,
    elapsed: Option<std::time::Duration>,
    children: usize,
    cols: usize,
    cwd: &Path,
) -> Line {
    let mut l = Line::new(vec![
        plain(" ".repeat(INDENT)),
        state_glyph(call.status, spin),
        plain(" "),
    ]);
    l.push(span(label(call), style::bold()));
    l.push(plain("  "));
    let t = near_target(call, cwd);
    let mut tail: Vec<text::Span> = Vec::new();
    for f in facts(call) {
        tail.push(f);
    }
    if children > 0 {
        if !tail.is_empty() {
            tail.push(plain(" "));
        }
        tail.push(span(
            if children == 1 {
                "1 step".into()
            } else {
                format!("{children} steps")
            },
            style::dim(),
        ));
    }
    if let Some(e) = elapsed.filter(|e| e.as_millis() >= 100) {
        if !tail.is_empty() {
            tail.push(plain("  "));
        }
        let s = if e.as_secs() < 10 {
            format!("{:.1}s", e.as_secs_f64())
        } else {
            crate::feel::duration(e)
        };
        tail.push(span(s, style::dim()));
    }
    let tail_w: usize =
        tail.iter().map(text::Span::width).sum::<usize>() + if tail.is_empty() { 0 } else { 2 };
    let room = cols.saturating_sub(l.width() + tail_w).max(8);
    let shown = Line::new(vec![plain(t.clone())]).truncate(room).text();
    let mut target_span = span(shown, Style::default());
    if let Some(url) = path_target(call).and_then(|p| tuikit::link::file(&p, cwd)) {
        target_span = target_span.link(url);
    }
    l.push(target_span);
    if !tail.is_empty() {
        l.push(plain("  "));
        for s in tail {
            l.push(s);
        }
    }
    l
}

/// `target`, with a path inside the project relative to it, like everything else on screen.
fn near_target(call: &ToolCall, cwd: &Path) -> String {
    let t = target(call);
    let here = format!("{}/", cwd.display());
    match t.strip_prefix(&here) {
        Some(rel) if !rel.is_empty() => rel.to_string(),
        Some(_) => ".".into(),
        None if *t == *here.trim_end_matches('/') => ".".into(),
        _ => t,
    }
}

/// A call that worked and changed no file the TUI knows of: a read, a search, a plain command. A
/// check keeps its row, since it is why the end of the turn says what it says.
pub fn is_routine(call: &ToolCall) -> bool {
    call.status == ToolStatus::Completed && may_be_routine(call)
}

/// `is_routine`, of a call that has not ended, if it works.
pub fn may_be_routine(call: &ToolCall) -> bool {
    if call.diff.is_some() || is_agent(call) {
        return false;
    }
    match call.kind {
        // a command keeps its row and the start of what it printed
        ToolKind::Edit | ToolKind::Execute => false,
        _ => true,
    }
}

/// The whole command of a call that runs one.
pub fn command(call: &ToolCall) -> String {
    let cmd = call.input.get("command").and_then(|v| v.as_str());
    cmd.map_or_else(|| target(call), str::to_string)
}

/// `cmd`, whole, after a glyph and a word.
pub fn command_rows(glyph: text::Span, word: &str, cmd: &str, cols: usize) -> Vec<Line> {
    let lead = Line::new(vec![
        plain(" ".repeat(INDENT)),
        glyph,
        plain(" "),
        span(word.to_string(), style::bold()),
        plain("  "),
    ]);
    let hang = lead.width();
    let cmd = text::clean(cmd);
    let mut rows = Vec::new();
    for (i, l) in cmd.trim_end().lines().enumerate() {
        let row = match i {
            0 => lead.clone().with(plain(l.to_string())),
            _ => Line::new(vec![plain(" ".repeat(hang)), plain(l.to_string())]),
        };
        rows.extend(wrap(&row, cols, hang));
    }
    if rows.is_empty() {
        rows.push(lead);
    }
    rows
}

/// The last of `output`, in at most `max` rows, with how many lines are above them.
pub fn tail_rows(output: &str, cols: usize, max: usize) -> Vec<Line> {
    let pad = " ".repeat(INDENT + 2);
    let out = text::clean(output);
    let lines: Vec<&str> = out.trim_end().lines().collect();
    let skip = match lines.len() > max {
        true => lines.len() + 1 - max.max(1),
        false => 0,
    };
    let mut rows = Vec::new();
    if skip > 0 {
        let more = format!("… +{} above · ctrl+o", count(skip, "line", "lines"));
        rows.push(Line::new(vec![
            plain(pad.clone()),
            span(more, style::dim()),
        ]));
    }
    rows.extend(lines[skip..].iter().map(|l| {
        Line::new(vec![plain(pad.clone()), span(l.to_string(), style::dim())]).truncate(cols)
    }));
    rows
}

/// A call's output as a person wants it: without the labels written for the
/// model. The header already says that it failed and with what status.
fn as_said(out: &str, failed: bool) -> String {
    let mut out = out.strip_prefix("stderr:\n").unwrap_or(out);
    if failed {
        // a reopened session says `Error: ` before the same words
        out = out.strip_prefix("Error: ").unwrap_or(out);
        if let Some(rest) = out
            .strip_prefix("tool '")
            .and_then(|rest| rest.split_once("' failed: "))
        {
            out = rest.1;
        }
        let status = |line: &str| exit_code(line).is_some() && line.trim().len() < 24;
        if let Some((first, rest)) = out.split_once('\n') {
            if status(first) {
                out = rest;
            }
        }
        out = out.trim_end();
        match out.rsplit_once('\n') {
            Some((rest, last)) if status(last) => out = rest,
            None if status(out) => out = "",
            _ => {}
        }
    }
    out.to_string()
}

/// The lines `execute` writes to the model about a command, said to a person, or left out
/// where the row already says it.
fn command_said(out: &str) -> String {
    if matches!(
        out.trim(),
        "(command succeeded with no output)" | "(Bash completed with no output)"
    ) {
        return String::new();
    }
    let number = |text: &str| -> String { text.chars().take_while(char::is_ascii_digit).collect() };
    if let Some(rest) = out.strip_prefix("Background task #") {
        let id = number(rest);
        if rest[id.len()..].starts_with(" started") {
            return format!("running in the background as task {id}");
        }
    }
    let (above, last) = out.rsplit_once('\n').unwrap_or(("", out));
    let Some((why, after)) = last
        .strip_prefix('[')
        .filter(|_| last.ends_with("stops it.]"))
        .and_then(|note| note.split_once("; moved to background task #"))
    else {
        return out.to_string();
    };
    let id = number(after);
    let said = match why.strip_prefix("the user moved it to the background (ctrl+b) after ") {
        Some(secs) => format!("you moved it to the background after {secs}, as task {id}"),
        None => {
            let secs = why.rsplit(' ').next().unwrap_or(why);
            format!("still running after {secs}, so it moved to the background as task {id}")
        }
    };
    match above {
        "" => said,
        above => format!("{above}\n{said}"),
    }
}

/// How much of one name a fold shows, so that the rest of it fits too.
const FOLD_NAME: usize = 40;

/// Routine calls as one row. `None` when there is nothing to say.
pub fn fold_row(calls: &[ToolCall], cols: usize, cwd: &Path) -> Option<Line> {
    let said = fold_text(calls, false, cwd);
    (!said.is_empty()).then(|| {
        Line::new(vec![
            plain(" ".repeat(INDENT + 2)),
            span(said, style::dim()),
        ])
        .truncate(cols)
    })
}

/// Routine calls in words: the only one of its kind by name, several as a count. `now` for
/// calls that are still running.
pub fn fold_text(calls: &[ToolCall], now: bool, cwd: &Path) -> String {
    struct Group {
        verbs: (&'static str, &'static str),
        nouns: (&'static str, &'static str),
        calls: usize,
        names: Vec<String>,
    }
    let mut groups: Vec<Group> = Vec::new();
    for c in calls {
        let (verbs, nouns) = match c.kind {
            _ if is_listing(c) => (("listed", "listing"), ("folder", "folders")),
            ToolKind::Read => (("read", "reading"), ("file", "files")),
            ToolKind::Search => (("searched", "searching"), ("time", "times")),
            ToolKind::Execute => (("ran", "running"), ("command", "commands")),
            ToolKind::Fetch => (("fetched", "fetching"), ("page", "pages")),
            ToolKind::Think => continue,
            ToolKind::Edit | ToolKind::Other => (("used", "using"), ("tool", "tools")),
        };
        let name = match verbs.0 {
            "used" => label(c),
            _ => near_target(c, cwd),
        };
        let at = groups.iter().position(|g| g.verbs == verbs);
        let at = at.unwrap_or_else(|| {
            groups.push(Group {
                verbs,
                nouns,
                calls: 0,
                names: Vec::new(),
            });
            groups.len() - 1
        });
        groups[at].calls += 1;
        if !groups[at].names.contains(&name) {
            groups[at].names.push(name);
        }
    }
    let said: Vec<String> = groups
        .iter()
        .map(|g| {
            let verb = if now { g.verbs.1 } else { g.verbs.0 };
            // a file read twice is one file; a command run twice is two
            let n = match g.verbs.0 {
                "read" => g.names.len(),
                _ => g.calls,
            };
            // alone on its row, a name has all of it
            let room = match groups.len() {
                1 => usize::MAX,
                _ => FOLD_NAME,
            };
            match &g.names[..] {
                [name] if !name.is_empty() && (g.calls == 1 || g.verbs.0 != "ran") => {
                    let name = Line::new(vec![plain(name.clone())]).truncate(room);
                    format!("{verb} {}", name.text())
                }
                _ => format!("{verb} {}", count(n, g.nouns.0, g.nouns.1)),
            }
        })
        .collect();
    said.join(", ")
}

/// Whether output says, in one of the ways a long one is cut short on its way
/// here, that it is not all of what was printed.
fn was_cut(out: &str) -> bool {
    out.ends_with("… (truncated)")
        || out.lines().any(|line| {
            line.starts_with("... [output truncated]")
                || line.starts_with("(Omitted ") && line.contains(" bytes here.")
                || line.starts_with('[') && line.ends_with(" bytes) hidden]")
        })
}

/// The rows that hang under a finished call in the scrollback: a few lines of output, or the
/// diff. `full` shows everything (for the pop-out).
pub fn tool_body(call: &ToolCall, cols: usize, full: bool) -> Vec<Line> {
    if call.diff.is_some() {
        return change_rows(call, cols, if full { usize::MAX } else { DIFF_ROWS });
    }
    // a failure shows how it ended, a command how it began; anything else that worked says
    // so on its row, and its output is in the pop-out
    let failed = call.status == ToolStatus::Failed;
    if !(full || failed || call.kind == ToolKind::Execute) {
        return Vec::new();
    }
    let raw = call.output.as_deref().unwrap_or("");
    // bytes that are not text are not shown as if they were
    if looks_binary(raw) {
        return vec![Line::new(vec![
            plain(" ".repeat(INDENT + 1)),
            span("╰ ", style::dim()),
            span(format!("binary output, {} bytes", raw.len()), style::dim()),
        ])];
    }
    let out = text::clean(raw);
    let mut out = as_said(&out, failed);
    if call.kind == ToolKind::Execute {
        out = command_said(&out);
    }
    let lines: Vec<&str> = out
        .lines()
        .filter(|l| !l.trim().is_empty() || full)
        .collect();
    if lines.is_empty() {
        return Vec::new();
    }
    // a failure says what went wrong at its end, a command's output starts with what it did
    let keep = match (full, failed) {
        (true, _) => lines.len(),
        (false, true) => FAILED_ROWS,
        (false, false) => OUTPUT_ROWS,
    };
    let hidden = lines.len().saturating_sub(keep);
    let shown = if failed {
        &lines[hidden..]
    } else {
        &lines[..lines.len() - hidden]
    };
    // the column the output's text starts in, under `╰ `
    let pad = INDENT + 3;
    let more = Line::new(vec![
        plain(" ".repeat(pad)),
        span(
            format!(
                "… +{}{}",
                count(hidden, "line", "lines"),
                // the count is of what was kept
                if was_cut(raw) { ", and more cut" } else { "" }
            ),
            style::dim(),
        ),
    ]);
    let mut rows = Vec::new();
    if hidden > 0 && failed {
        rows.push(more.clone());
    }
    for (i, l) in shown.iter().enumerate() {
        let lead = if i == 0 && (hidden == 0 || !failed) {
            "╰ "
        } else {
            "  "
        };
        let line = Line::new(vec![
            plain(" ".repeat(INDENT + 1)),
            span(lead, style::dim()),
            span(l.to_string(), style::dim()),
        ]);
        if full {
            rows.extend(wrap(&line, cols, pad));
        } else {
            rows.push(line.truncate(cols));
        }
    }
    if hidden > 0 && !failed {
        rows.push(more);
    }
    rows
}

/// What an edit changed. What is not known of it is on its header.
pub fn change_rows(call: &ToolCall, cols: usize, max: usize) -> Vec<Line> {
    let diff = call.diff.as_ref();
    let from = edits::first_line(call).map(|n| (n, n));
    diff.map(|d| diff_rows_at(d, cols, max, from))
        .unwrap_or_default()
}

/// What a call that waits for an answer would change.
pub fn proposed_rows(p: &crate::app::Pending, cols: usize, max: usize) -> Vec<Line> {
    let note = "replaces a file that can't be shown";
    let note = p.replaces.then(|| note_row(note.into(), cols));
    let mut rows: Vec<Line> = note.into_iter().collect();
    let max = max.saturating_sub(rows.len());
    rows.extend(change_rows(&request_call(&p.req), cols, max));
    rows
}

fn note_row(note: String, cols: usize) -> Line {
    let lead = plain(" ".repeat(INDENT + 1));
    Line::new(vec![lead, span(note, style::warn())]).truncate(cols)
}

/// A whole-file diff.
pub fn diff_rows(d: &FileDiff, cols: usize, max: usize) -> Vec<Line> {
    diff_rows_at(d, cols, max, Some((1, 1)))
}

/// `git diff` output (what `/diff` answers with) in the same look as an edit's diff: a row
/// naming each file with what it gained and lost, then its hunks, numbered as in the file.
pub fn unified_rows(src: &str, cols: usize) -> Vec<Line> {
    struct File {
        path: String,
        note: Option<&'static str>,
        /// Each hunk's text before and after, and the lines both start on.
        hunks: Vec<(String, String, usize, usize)>,
        added: usize,
        removed: usize,
    }
    let mut sections: Vec<(Option<String>, Vec<File>)> = vec![(None, Vec::new())];
    // the answer was cut at its cap; that is said once, at the end
    let mut cut = false;
    for line in src.lines() {
        if line == "… (truncated)" {
            cut = true;
            continue;
        }
        if let Some(rest) = line
            .strip_prefix("# --- ")
            .and_then(|r| r.strip_suffix(" ---"))
        {
            sections.push((Some(rest.to_string()), Vec::new()));
            continue;
        }
        let files = &mut sections.last_mut().expect("starts with one").1;
        if let Some(rest) = line.strip_prefix("diff --git ") {
            // `a/x b/x`: the new name is the second half
            let path = rest.rsplit(" b/").next().unwrap_or(rest).to_string();
            files.push(File {
                path,
                note: None,
                hunks: Vec::new(),
                added: 0,
                removed: 0,
            });
            continue;
        }
        let Some(f) = files.last_mut() else { continue };
        if line.starts_with("new file mode") {
            f.note = Some("new");
        } else if line.starts_with("deleted file mode") {
            f.note = Some("deleted");
        } else if line.starts_with("Binary files") {
            f.note = Some("binary");
        } else if let Some(at) = line.strip_prefix("@@ ") {
            let start = |sign: char| {
                at.split_whitespace()
                    .find_map(|w| w.strip_prefix(sign))
                    .and_then(|w| w.split(',').next())
                    .and_then(|n| n.parse::<usize>().ok())
                    .unwrap_or(1)
                    .max(1)
            };
            f.hunks
                .push((String::new(), String::new(), start('-'), start('+')));
        } else if let Some((old, new, _, _)) = f.hunks.last_mut() {
            // `---`/`+++` come before the first hunk, so a line here is the hunk's
            let (sign, body) = line.split_at(line.len().min(1));
            match sign {
                "+" => {
                    new.push_str(body);
                    new.push('\n');
                    f.added += 1;
                }
                "-" => {
                    old.push_str(body);
                    old.push('\n');
                    f.removed += 1;
                }
                " " | "" => {
                    for side in [&mut *old, &mut *new] {
                        side.push_str(body);
                        side.push('\n');
                    }
                }
                // `\ No newline at end of file`
                _ => {}
            }
        }
    }
    let mut rows = Vec::new();
    for (title, files) in sections {
        if files.is_empty() {
            continue;
        }
        if let Some(t) = title {
            if !rows.is_empty() {
                rows.push(Line::blank());
            }
            rows.push(Line::new(vec![
                plain(" ".repeat(INDENT)),
                span(t, style::dim()),
            ]));
        }
        for f in files {
            if !rows.is_empty() {
                rows.push(Line::blank());
            }
            let mut head = Line::new(vec![
                plain(" ".repeat(INDENT)),
                span("● ", style::dim()),
                span(f.path.clone(), style::bold()),
                plain("  "),
            ]);
            if let Some(n) = f.note {
                head.push(span(format!("{n} "), style::dim()));
            }
            if f.added + f.removed > 0 {
                head.push(span(format!("+{}", f.added), style::ok()));
                head.push(plain(" "));
                head.push(span(format!("−{}", f.removed), style::err()));
            }
            rows.extend(wrap(&head, cols, INDENT + 2));
            for (i, (old, new, from_old, from_new)) in f.hunks.into_iter().enumerate() {
                if i > 0 {
                    rows.push(Line::new(vec![
                        plain(" ".repeat(INDENT + 1)),
                        span("┄", style::dim()),
                    ]));
                }
                let d = FileDiff {
                    path: f.path.clone(),
                    old: Some(old),
                    new,
                };
                rows.extend(diff_rows_at(
                    &d,
                    cols,
                    usize::MAX,
                    Some((from_old, from_new)),
                ));
            }
        }
    }
    if cut {
        rows.push(Line::new(vec![
            plain(" ".repeat(INDENT)),
            span("… truncated", style::dim()),
        ]));
    }
    rows
}

/// A line as it is shown, and for each of its characters whether it is in a word that changed.
/// None is when all of them are: that says no more than that the line changed.
fn changed_words(parts: impl Iterator<Item = (bool, String)>) -> (String, Vec<bool>) {
    let (mut line, mut shown, mut words) = (String::new(), String::new(), Vec::new());
    for (changed, part) in parts {
        let part = part.trim_end_matches('\n');
        line.push_str(part);
        let part = text::clean(part);
        words.extend(part.chars().map(|_| changed));
        shown.push_str(&part);
    }
    let line = text::clean(&line);
    let mut letters = shown
        .chars()
        .zip(&words)
        .filter(|(c, _)| !c.is_whitespace());
    if line != shown || letters.all(|(_, changed)| *changed) {
        words.clear();
    }
    (line, words)
}

/// `st` on the tint of its line, or of its words. Where there are no tints words are underlined.
fn mark(st: Style, band: Option<(Color, Color)>, word: bool) -> Style {
    match band {
        Some((line, words)) => st.bg(if word { words } else { line }),
        None if word => st.add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        None => st,
    }
}

/// A line diff whose old and new text begin at lines `from` of their files, or who knows
/// where: a dim gutter of line numbers, `+`/`-` on the changed lines, unchanged lines dim as
/// context, long unchanged runs folded.
fn diff_rows_at(d: &FileDiff, cols: usize, max: usize, from: Option<(usize, usize)>) -> Vec<Line> {
    let old = d.old.as_deref().unwrap_or("");
    let diff = similar::TextDiff::from_lines(old, &d.new);
    let mut rows = Vec::new();
    let mut hidden = 0usize;
    let top = from.map_or(1, |(o, n)| o.max(n));
    let numw = (d.new.lines().count().max(old.lines().count()) + top)
        .to_string()
        .len()
        .max(2);
    let syntax = tuikit::syntax::find_syntax_for_path(&d.path);
    let tinted = tint::known();
    for group in diff.grouped_ops(2) {
        if !rows.is_empty() {
            rows.push(Line::new(vec![
                plain(" ".repeat(INDENT + 1 + numw)),
                span(" ┄", style::dim()),
            ]));
        }
        for op in group {
            for change in diff.iter_inline_changes(&op) {
                use similar::ChangeTag::{Delete, Equal, Insert};
                let (sign, num, old_side, st, tints) = match change.tag() {
                    Delete => (
                        "-",
                        change.old_index(),
                        true,
                        style::err(),
                        Some((tint::REMOVED, tint::REMOVED_WORDS)),
                    ),
                    Insert => (
                        "+",
                        change.new_index(),
                        false,
                        style::ok(),
                        Some((tint::ADDED, tint::ADDED_WORDS)),
                    ),
                    Equal => (" ", change.new_index(), false, style::dim(), None),
                };
                if rows.len() >= max {
                    hidden += 1;
                    continue;
                }
                let from = from.map(|(o, n)| if old_side { o } else { n });
                let num = num.zip(from).map(|(n, from)| (n + from).to_string());
                let num = num.unwrap_or_default();
                let (body, words) = changed_words(
                    change
                        .iter_strings_lossy()
                        .map(|(changed, s)| (changed, s.into_owned())),
                );
                let band = tints.filter(|_| tinted);
                let sign_st = match band {
                    Some((line, _)) => st.bg(line),
                    None => st,
                };
                let mut l = Line::new(vec![
                    plain(" ".repeat(INDENT + 1)),
                    span(format!("{num:>numw$} "), style::dim()),
                    span(format!("{sign} "), sign_st),
                ]);
                // on a tint it can be read as code; without one its color says what it is
                let code = match (band, syntax) {
                    (Some(_), Some(sy)) => {
                        let mut h = tuikit::syntax::LineHighlighter::new(Some(sy));
                        let spans = h.line(&body, style::theme());
                        let ours = |s: &ratatui::text::Span| {
                            (s.content.to_string(), style::to_palette(s.style))
                        };
                        spans.iter().map(ours).collect()
                    }
                    (Some(_), None) => vec![(body, Style::default())],
                    (None, _) => vec![(body, st)],
                };
                let mut at = 0;
                for (text, st) in code {
                    let mut run = String::new();
                    let mut marked = false;
                    for c in text.chars() {
                        let on = words.get(at) == Some(&true);
                        if on != marked && !run.is_empty() {
                            l.push(span(std::mem::take(&mut run), mark(st, band, marked)));
                        }
                        (marked, at) = (on, at + 1);
                        run.push(c);
                    }
                    l.push(span(run, mark(st, band, marked)));
                }
                let fill = |l: Line| match band {
                    Some((line, _)) => {
                        let room = cols.saturating_sub(INDENT + l.width());
                        let mut l = l;
                        l.push(span(" ".repeat(room), Style::default().bg(line)));
                        l
                    }
                    None => l,
                };
                // the uncut view wraps a long line under its code column; the scrollback cuts it
                if max == usize::MAX {
                    let wrapped = wrap(&l, cols, INDENT + 1 + numw + 3);
                    rows.extend(wrapped.into_iter().map(fill));
                } else {
                    rows.push(fill(l.truncate(cols.saturating_sub(INDENT))));
                }
            }
        }
    }
    if hidden > 0 {
        rows.push(Line::new(vec![
            plain(" ".repeat(INDENT + 2)),
            span(format!("… +{hidden} lines"), style::dim()),
        ]));
    }
    rows
}

/// What a permission request is about, in one line, for a notification.
pub fn target_of_request(req: &PermissionRequest) -> String {
    let call = request_call(req);
    format!("{} {}", label(&call), target(&call))
}

/// A notice from the backend or from the TUI itself.
pub fn notice(level: agent_core::NoticeLevel, msg: &str, cols: usize) -> Vec<Line> {
    use agent_core::NoticeLevel::*;
    let (glyph, st) = match level {
        Info => ("", style::dim()),
        Warn => ("! ", style::warn()),
        Error => ("✕ ", style::err()),
    };
    let mut rows = Vec::new();
    let msg = text::clean(msg);
    for (i, l) in msg.trim().lines().map(str::trim_end).enumerate() {
        let lead = if i == 0 { glyph } else { "  " };
        let lead = if level == Info { "" } else { lead };
        let line = Line::new(vec![
            plain(" ".repeat(INDENT)),
            span(lead, st),
            span(l.to_string(), if level == Info { style::dim() } else { st }),
        ]);
        rows.extend(wrap(&line, cols, INDENT + 2));
    }
    rows
}

/// Markdown at `cols`, indented, in the palette.
pub fn markdown(src: &str, cols: usize) -> Vec<Line> {
    let w = cols.saturating_sub(INDENT).max(10) as u16;
    let (rows, joins) =
        tuikit::markdown::render_joins(src, w, style::theme(), &style::markdown_opts());
    let mut joins = joins.into_iter().peekable();
    rows.iter()
        .enumerate()
        .map(|(i, l)| {
            let mut ours = text::from_ratatui(l);
            ours.join = joins.next_if(|j| j.row == i).map(|j| text::Join {
                glue: j.glue,
                skip: j.skip,
            });
            for s in &mut ours.spans {
                s.style = style::to_palette(s.style);
            }
            ours.indent(INDENT)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_newlines_stay_line_breaks() {
        let rows: Vec<String> = markdown("a\nb\n\n- c\nd", 80)
            .iter()
            .map(|l| l.text())
            .collect();
        let rows: Vec<&str> = rows.iter().map(|r| r.trim()).collect();
        assert_eq!(rows, ["a", "b", "", "- c", "d"]);
    }

    #[test]
    fn markdown_links_open_only_where_their_text_says() {
        let rows = markdown(
            "[docs](https://example.com/d) [x](javascript:y) [https://good.com](https://evil.com)",
            120,
        );
        let links: Vec<(String, String)> = rows
            .iter()
            .flat_map(|r| &r.spans)
            .filter_map(|s| Some((s.text.clone(), s.link.as_deref()?.to_string())))
            .collect();
        assert!(
            links.contains(&("docs".into(), "https://example.com/d".into())),
            "{links:?}"
        );
        // the address shown after a label is linked to itself
        assert!(
            links.contains(&("https://evil.com".into(), "https://evil.com".into())),
            "{links:?}"
        );
        assert!(
            links.iter().all(|(t, u)| t != "x"
                && !u.starts_with("javascript")
                && !(t.contains("good") && u.contains("evil"))),
            "{links:?}"
        );
    }

    fn call(kind: ToolKind, name: &str, title: &str) -> ToolCall {
        ToolCall {
            id: "1".into(),
            name: name.into(),
            kind,
            title: title.into(),
            status: ToolStatus::Completed,
            ..ToolCall::default()
        }
    }

    #[test]
    fn labels_are_short_verbs() {
        assert_eq!(label(&call(ToolKind::Execute, "execute", "ls")), "run");
        assert_eq!(label(&call(ToolKind::Other, "task", "x")), "agent");
        assert_eq!(
            label(&call(ToolKind::Other, "mcp__github_search", "x")),
            "github search"
        );
    }

    #[test]
    fn a_finished_command_shows_its_start_and_a_failed_one_its_tail() {
        let mut c = call(ToolKind::Execute, "execute", "make");
        c.output = Some((1..=10).map(|i| format!("line {i}\n")).collect());
        let rows: Vec<String> = tool_body(&c, 80, false).iter().map(Line::text).collect();
        assert_eq!(rows.len(), 5, "{rows:?}");
        assert!(rows[0].contains("╰ line 1") && rows[3].contains("line 4"));
        assert!(rows[4].contains("+6 lines"));
        let mut read = call(ToolKind::Read, "read_file", "a.rs");
        read.output = c.output.clone();
        assert!(
            tool_body(&read, 80, false).is_empty(),
            "a read says so on its row"
        );
        assert!(
            is_routine(&read) && !is_routine(&c),
            "a command keeps its row"
        );
        assert_eq!(
            tool_body(&c, 80, true).len(),
            10,
            "all of it in the pop-out"
        );
        assert!(looks_binary("\u{FFFD}PNG\u{1}\u{2}IHDR\u{FFFD}\u{FFFD}"));
        assert!(!looks_binary("plain text\nwith lines"));
        c.status = ToolStatus::Failed;
        let rows: Vec<String> = tool_body(&c, 80, false).iter().map(Line::text).collect();
        assert!(rows[0].contains("+4 lines") && rows.last().unwrap().contains("line 10"));
    }

    #[test]
    fn diffs_count_and_fold() {
        let d = FileDiff {
            path: "a.txt".into(),
            old: Some((1..=40).map(|i| format!("{i}\n")).collect()),
            new: (1..=40)
                .map(|i| {
                    if i == 20 {
                        "twenty\n".into()
                    } else {
                        format!("{i}\n")
                    }
                })
                .collect(),
        };
        assert_eq!(diff_counts(&d), (1, 1));
        let rows: Vec<String> = diff_rows(&d, 80, 50).iter().map(Line::text).collect();
        assert!(rows.iter().any(|r| r.contains("- 20")));
        assert!(rows.iter().any(|r| r.contains("+ twenty")));
        assert!(rows.len() < 10, "unchanged lines folded: {rows:?}");
    }

    #[test]
    fn a_git_diff_draws_like_an_edit() {
        let src = "diff --git a/src/a.rs b/src/a.rs\n\
                   index 1..2 100644\n\
                   --- a/src/a.rs\n\
                   +++ b/src/a.rs\n\
                   @@ -10,3 +10,3 @@ fn f() {\n \
                   let x = 1;\n\
                   -let y = 2;\n\
                   +let y = 3;\n \
                   x + y\n\
                   diff --git a/new.txt b/new.txt\n\
                   new file mode 100644\n\
                   --- /dev/null\n\
                   +++ b/new.txt\n\
                   @@ -0,0 +1 @@\n\
                   +hello\n";
        let rows: Vec<String> = unified_rows(src, 80).iter().map(Line::text).collect();
        assert!(
            rows.iter().any(|r| r.contains("src/a.rs  +1 −1")),
            "{rows:?}"
        );
        assert!(
            rows.iter().any(|r| r.contains("new.txt  new +1 −0")),
            "{rows:?}"
        );
        // line numbers come from the hunk header, not from 1
        assert!(
            rows.iter()
                .any(|r| r.contains("11") && r.contains("let y = 3;")),
            "{rows:?}"
        );
        assert!(
            !rows
                .iter()
                .any(|r| r.contains("index 1..2") || r.contains("+++")),
            "{rows:?}"
        );
        // a diff cut at the answer cap says so once, at the end
        let cut = format!("{src}… (truncated)\n");
        let rows: Vec<String> = unified_rows(&cut, 80).iter().map(Line::text).collect();
        assert_eq!(
            rows.last().map(|r| r.trim()),
            Some("… truncated"),
            "{rows:?}"
        );
        assert!(!rows.iter().any(|r| r.contains("(truncated)")), "{rows:?}");
    }

    #[test]
    fn a_count_of_hidden_lines_says_when_there_were_more() {
        let body = |output: String| {
            let call = ToolCall {
                kind: ToolKind::Execute,
                status: ToolStatus::Completed,
                output: Some(output),
                ..Default::default()
            };
            let rows = tool_body(&call, 100, false);
            rows.iter().map(Line::text).collect::<Vec<_>>().join("\n")
        };
        let lines = "1\n2\n3\n4\n5\n6\n7\n8\n";
        let whole = body(lines.to_string());
        assert!(whole.contains("lines") && !whole.contains("cut"), "{whole}");
        for marker in [
            "… (truncated)",
            "... [output truncated] 900 bytes omitted from the middle; rerun ...\n9",
            "(Omitted 105154 bytes here. The tool's full result is at /tmp/x.)",
        ] {
            let cut = body(format!("{lines}{marker}"));
            assert!(cut.contains("lines, and more cut"), "{marker}: {cut}");
        }
    }

    #[test]
    fn output_is_shown_without_the_models_labels() {
        assert_eq!(
            as_said("stderr:\nsh: no such command\nexit code: 127", true),
            "sh: no such command"
        );
        assert_eq!(
            as_said(
                "tool 'execute' failed: interrupted before it finished",
                true
            ),
            "interrupted before it finished"
        );
        assert_eq!(
            as_said("Error: tool 'execute' failed: interrupted", true),
            "interrupted"
        );
        assert_eq!(as_said("exit code: 3", true), "");
        assert_eq!(as_said("stderr:\n   Compiling x", false), "   Compiling x");
        assert_eq!(as_said("ok\nexit code: 0", false), "ok\nexit code: 0");
    }

    #[test]
    fn what_execute_tells_the_model_is_said_to_a_person() {
        assert_eq!(command_said("(command succeeded with no output)"), "");
        assert_eq!(
            command_said(
                "Background task #1 started. You will be notified when it finishes; \
                 task_output(1, wait=true) blocks until it does, task_kill(1) stops it."
            ),
            "running in the background as task 1"
        );
        let note = |why: &str| {
            format!(
                "one\n[{why} after 1s; moved to background task #2. Output above is what it had \
                 produced by then. task_kill(2) stops it.]"
            )
        };
        assert_eq!(
            command_said(&note("the user moved it to the background (ctrl+b)")),
            "one\nyou moved it to the background after 1s, as task 2"
        );
        assert_eq!(
            command_said(&note("still running")),
            "one\nstill running after 1s, so it moved to the background as task 2"
        );
        assert_eq!(command_said("[1, 2]"), "[1, 2]");
    }

    #[test]
    fn exit_codes_are_read_from_the_output() {
        assert_eq!(exit_code("boom\nexit code: 2"), Some(2));
        assert_eq!(exit_code("all good"), None);
    }

    #[test]
    fn the_user_row_carries_the_prompt_mark() {
        let rows = user("hello", 40, true);
        assert!(rows[0].raw.starts_with("\x1b]133;A"));
        assert_eq!(rows[0].text(), "› hello");
    }
}
