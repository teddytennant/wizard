//! Pure helpers that turn ACP JSON into `agent-core` values. No I/O, no state.

use agent_core::{
    Config, DuringTurn, FileDiff, ModelOption, NoticeLevel, SessionInfo, SlashCommand, StopReason,
    Todo, TodoStatus, ToolCall, ToolKind, ToolStatus, Usage,
};
use serde_json::Value;

pub fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// `xai-oauth/grok-4.6` -> (`xai-oauth`, `grok-4.6`); only the first `/` splits,
/// so `openrouter/anthropic/claude-sonnet-5` keeps its vendor prefix in the name.
pub fn split_model(id: &str) -> (&str, &str) {
    match id.split_once('/') {
        Some((p, n)) => (p, n),
        None => ("", id),
    }
}

fn option_values(opt: &Value) -> Vec<String> {
    opt.get("options")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|o| str_of(o, "value").to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn find_option<'a>(options: &'a [Value], id: &str, category: &str) -> Option<&'a Value> {
    options
        .iter()
        .find(|o| str_of(o, "id") == id)
        .or_else(|| options.iter().find(|o| str_of(o, "category") == category))
}

/// Build the frontend's `Config` from a session's `configOptions`.
pub fn build_config(options: &[Value], cwd: &str, backend: &str) -> Config {
    let mut c = Config {
        cwd: cwd.to_string(),
        backend: backend.to_string(),
        ..Default::default()
    };
    if let Some(m) = find_option(options, "model", "model") {
        c.model = str_of(m, "currentValue").to_string();
        c.models = option_values(m)
            .into_iter()
            .map(|id| {
                let (provider, name) = split_model(&id);
                ModelOption {
                    name: name.to_string(),
                    provider: provider.to_string(),
                    id: id.clone(),
                }
            })
            .collect();
    }
    if let Some(e) = find_option(options, "thought_level", "thought_level") {
        c.effort = str_of(e, "currentValue").to_string();
        c.efforts = option_values(e);
    }
    if let Some(p) = options
        .iter()
        .find(|o| str_of(o, "id") == "permission_mode")
    {
        c.permission_mode = str_of(p, "currentValue").to_string();
        c.permission_modes = option_values(p);
    }
    c
}

pub fn parse_commands(update: &Value) -> Vec<SlashCommand> {
    update
        .get("availableCommands")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|c| SlashCommand {
                    name: str_of(c, "name").trim_start_matches('/').to_string(),
                    description: str_of(c, "description").to_string(),
                    input_hint: c
                        .get("input")
                        .map(|i| str_of(i, "hint").to_string())
                        .unwrap_or_default(),
                    during_turn: match c.pointer("/_meta/duringTurn").and_then(Value::as_str) {
                        Some("now") => DuringTurn::Now,
                        Some("at_end") => DuringTurn::AtEnd,
                        _ => DuringTurn::Wait,
                    },
                })
                .filter(|c| !c.name.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// The user's own commands in an `available_commands_update`: wizard marks them in `_meta`,
/// because a prompt naming one is expanded and goes to the model rather than being answered.
pub fn custom_commands(update: &Value) -> Vec<String> {
    update
        .get("availableCommands")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter(|c| c.pointer("/_meta/custom").and_then(Value::as_bool) == Some(true))
                .map(|c| str_of(c, "name").trim_start_matches('/').to_string())
                .collect()
        })
        .unwrap_or_default()
}

pub fn parse_session(s: &Value) -> SessionInfo {
    SessionInfo {
        id: str_of(s, "sessionId").to_string(),
        title: str_of(s, "title").to_string(),
        cwd: str_of(s, "cwd").to_string(),
        updated: parse_rfc3339(str_of(s, "updatedAt")),
    }
}

/// Unix seconds from `2026-10-05T17:21:40.665160287+00:00`; 0 when it does not parse.
pub fn parse_rfc3339(s: &str) -> i64 {
    fn num(s: &str, a: usize, b: usize) -> Option<i64> {
        s.get(a..b)?.parse().ok()
    }
    let parse = || -> Option<i64> {
        let (y, mo, d) = (num(s, 0, 4)?, num(s, 5, 7)?, num(s, 8, 10)?);
        let (h, mi, se) = (num(s, 11, 13)?, num(s, 14, 16)?, num(s, 17, 19)?);
        let mut rest = s.get(19..)?;
        if let Some(frac) = rest.strip_prefix('.') {
            rest = frac.trim_start_matches(|c: char| c.is_ascii_digit());
        }
        let offset = match rest.chars().next() {
            Some('Z') | None => 0,
            Some(sign @ ('+' | '-')) => {
                let secs = num(rest, 1, 3)? * 3600 + num(rest, 4, 6).unwrap_or(0) * 60;
                if sign == '+' {
                    secs
                } else {
                    -secs
                }
            }
            _ => return None,
        };
        Some(days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + se - offset)
    };
    parse().unwrap_or(0)
}

// Howard Hinnant's days_from_civil.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

pub fn stop_reason(s: &str) -> StopReason {
    match s {
        "cancelled" => StopReason::Cancelled,
        "max_turn_requests" | "max_tokens" => StopReason::MaxTurns,
        "refusal" => StopReason::Error,
        _ => StopReason::EndTurn,
    }
}

/// One line for a JSON-RPC error object: message plus whatever `data` carries.
pub fn rpc_error_text(err: &Value) -> String {
    let msg = str_of(err, "message");
    let data = match err.get("data") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        // structured detail: its own message if it has one, never the raw JSON
        Some(Value::Object(o)) => ["message", "detail", "error", "reason"]
            .iter()
            .find_map(|k| o.get(*k).and_then(Value::as_str))
            .unwrap_or("")
            .to_string(),
        Some(v) => v.to_string(),
    };
    match (msg.is_empty(), data.is_empty()) {
        (_, true) => msg.to_string(),
        (true, false) => data,
        (false, false) => format!("{msg}: {data}"),
    }
}

pub fn is_turn_running_error(err: &Value) -> bool {
    let t = rpc_error_text(err).to_lowercase();
    t.contains("turn is running") || t.contains("between turns")
}

// ---- tools ----------------------------------------------------------------

/// Wizard titles are `name` or `name: detail`; the wire has no separate name field.
pub fn tool_name(wire_title: &str) -> String {
    match wire_title.split_once(": ") {
        Some((n, _)) if !n.contains(char::is_whitespace) => n.to_string(),
        _ if wire_title.contains(char::is_whitespace) => String::new(),
        _ => wire_title.to_string(),
    }
}

/// Short title for the UI: the thing the tool acts on, from rawInput when it
/// has one, else whatever followed `name: ` on the wire.
pub fn tool_title(name: &str, wire_title: &str, raw: &Value) -> String {
    for key in ["command", "pattern", "path", "url", "query"] {
        if let Some(s) = raw.get(key).and_then(Value::as_str) {
            if !s.is_empty() {
                return s.to_string();
            }
        }
    }
    match wire_title
        .strip_prefix(name)
        .and_then(|r| r.strip_prefix(": "))
    {
        Some(rest) => rest.to_string(),
        None if name.is_empty() => wire_title.to_string(),
        None => String::new(),
    }
}

pub fn tool_kind(s: &str) -> ToolKind {
    match s {
        "read" => ToolKind::Read,
        "edit" | "delete" | "move" => ToolKind::Edit,
        "search" => ToolKind::Search,
        "execute" => ToolKind::Execute,
        "fetch" => ToolKind::Fetch,
        "think" => ToolKind::Think,
        _ => ToolKind::Other,
    }
}

pub fn tool_status(s: &str) -> Option<ToolStatus> {
    match s {
        "pending" => Some(ToolStatus::Pending),
        "in_progress" => Some(ToolStatus::Running),
        "completed" => Some(ToolStatus::Completed),
        "failed" => Some(ToolStatus::Failed),
        _ => None,
    }
}

/// Text and (real ACP) diff blocks out of a `content` array.
pub fn tool_content(content: &Value) -> (Option<String>, Option<FileDiff>) {
    let mut texts: Vec<&str> = Vec::new();
    let mut diff = None;
    for item in content.as_array().into_iter().flatten() {
        match str_of(item, "type") {
            "content" => {
                if let Some(inner) = item.get("content") {
                    if str_of(inner, "type") == "text" {
                        texts.push(str_of(inner, "text"));
                    }
                }
            }
            "diff" => {
                diff = Some(FileDiff {
                    path: str_of(item, "path").to_string(),
                    old: item
                        .get("oldText")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    new: str_of(item, "newText").to_string(),
                });
            }
            _ => {}
        }
    }
    let text = if texts.is_empty() {
        None
    } else {
        Some(cap_output(texts.join("\n")))
    };
    (text, diff)
}

/// Most of a tool's output the transcript keeps. The UI re-cleans and re-wraps it on every
/// frame of a running call, and a `cat` of a log can be tens of megabytes.
pub const OUTPUT_CAP: usize = 256 * 1024;
/// The part of the cap taken from the start; the rest comes from the end, where a build's
/// error or a test's summary is.
const OUTPUT_HEAD: usize = 32 * 1024;

/// `s` unchanged when it fits [`OUTPUT_CAP`], else its start and end around a line saying how
/// much came out of the middle.
pub fn cap_output(s: String) -> String {
    if s.len() <= OUTPUT_CAP {
        return s;
    }
    let mut head = OUTPUT_HEAD;
    while !s.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = s.len() - (OUTPUT_CAP - OUTPUT_HEAD);
    while !s.is_char_boundary(tail) {
        tail += 1;
    }
    let lines = s[head..tail].matches('\n').count();
    format!(
        "{}\n[{lines} lines ({} bytes) hidden]\n{}",
        &s[..head],
        tail - head,
        &s[tail..]
    )
}

/// Wizard's edit tools never send a diff block, so rebuild what the arguments
/// say. `edit_file` gives the replaced snippet, not the whole file; `write_file`
/// gives the new content with no old side (an overwrite looks like a new file).
pub fn synth_diff(name: &str, raw: &Value) -> Option<FileDiff> {
    let path = raw.get("path").and_then(Value::as_str)?;
    match name {
        "write_file" => Some(FileDiff {
            path: path.to_string(),
            old: None,
            new: str_of(raw, "content").to_string(),
        }),
        "edit_file" => Some(FileDiff {
            path: path.to_string(),
            old: Some(str_of(raw, "old_string").to_string()),
            new: str_of(raw, "new_string").to_string(),
        }),
        _ => None,
    }
}

/// A `tool_call` update (or its replay twin) as a full `ToolCall`.
pub fn tool_from_update(u: &Value) -> ToolCall {
    let wire_title = str_of(u, "title");
    let name = tool_name(wire_title);
    let input = u.get("rawInput").cloned().unwrap_or(Value::Null);
    let (output, diff) = u.get("content").map(tool_content).unwrap_or((None, None));
    let status = tool_status(str_of(u, "status")).unwrap_or(ToolStatus::Pending);
    let diff = diff.or_else(|| synth_diff(&name, &input));
    let kind = tool_kind(str_of(u, "kind"));
    let output = output.map(|text| for_a_person(kind, text));
    ToolCall {
        id: str_of(u, "toolCallId").to_string(),
        kind,
        title: tool_title(&name, wire_title, &input),
        name,
        input,
        status,
        output,
        diff,
        parent_id: None,
    }
}

/// A command's result without the lines wizard wrote in it for the model.
fn for_a_person(kind: ToolKind, output: String) -> String {
    match kind {
        ToolKind::Execute => agent_core::command_said(&output),
        _ => output,
    }
}

/// Fold a `tool_call_update` into the call it refers to.
pub fn apply_tool_update(call: &mut ToolCall, u: &Value) {
    if let Some(s) = u
        .get("status")
        .and_then(Value::as_str)
        .and_then(tool_status)
    {
        call.status = s;
    }
    if let Some(t) = u.get("title").and_then(Value::as_str) {
        let name = tool_name(t);
        if !name.is_empty() {
            call.name = name;
        }
    }
    if let Some(k) = u.get("kind").and_then(Value::as_str) {
        call.kind = tool_kind(k);
    }
    if let Some(raw) = u.get("rawInput") {
        call.input = raw.clone();
    }
    if let Some(c) = u.get("content") {
        let (text, diff) = tool_content(c);
        if let Some(text) = text {
            call.output = Some(for_a_person(call.kind, text));
        }
        if diff.is_some() {
            call.diff = diff;
        }
    }
    if u.get("title").is_some() || u.get("rawInput").is_some() {
        let wire = u.get("title").and_then(Value::as_str).unwrap_or("");
        call.title = tool_title(&call.name, wire, &call.input);
    }
    if call.status == ToolStatus::Failed {
        call.diff = None;
    }
    // wizard says the call was stopped; a look reads that from the output
    if u.pointer("/_meta/wizard/interrupted") == Some(&Value::Bool(true)) {
        let out = call.output.get_or_insert_default();
        if !agent_core::interrupted(out) {
            out.push('\n');
            out.push_str(agent_core::STOPPED_BY_USER);
        }
    }
}

fn todo_status(s: &str) -> TodoStatus {
    match s {
        "in_progress" => TodoStatus::InProgress,
        "completed" => TodoStatus::Completed,
        _ => TodoStatus::Pending,
    }
}

fn active_of(v: &Value, key: &str) -> Option<String> {
    Some(str_of(v, key).to_string()).filter(|f| !f.is_empty())
}

/// The list an ACP `plan` update carries: entries with a status, and the present-tense phrasing
/// in `_meta.active_form` when the task has one.
pub fn todos_of_plan(update: &Value) -> Vec<Todo> {
    update
        .get("entries")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .map(|e| Todo {
                    text: str_of(e, "content").to_string(),
                    status: todo_status(str_of(e, "status")),
                    active: e
                        .pointer("/_meta/active_form")
                        .and_then(Value::as_str)
                        .filter(|f| !f.is_empty())
                        .map(str::to_string),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The list a finished `todo` call leaves behind: its `items` argument on a
/// write, the glyph lines of its output on a read.
pub fn todos_of(call: &ToolCall) -> Option<Vec<Todo>> {
    if call.name != "todo" || call.status != ToolStatus::Completed {
        return None;
    }
    if let Some(items) = call.input.get("items").and_then(Value::as_array) {
        return Some(
            items
                .iter()
                .map(|i| Todo {
                    text: str_of(i, "content").to_string(),
                    status: todo_status(str_of(i, "status")),
                    active: active_of(i, "active_form"),
                })
                .collect(),
        );
    }
    let out = call.output.as_deref()?;
    if out.trim() == "(todo list is empty)" {
        return Some(Vec::new());
    }
    let list = parse_todo_lines(out);
    if list.is_empty() {
        None
    } else {
        Some(list)
    }
}

/// `✓ done`, `▸ doing`, `☐ later`, as `/todos` and the todo tool print them.
pub fn parse_todo_lines(text: &str) -> Vec<Todo> {
    text.lines()
        .filter_map(|l| {
            let mut ch = l.chars();
            let status = match ch.next()? {
                '✓' => TodoStatus::Completed,
                '▸' => TodoStatus::InProgress,
                '☐' => TodoStatus::Pending,
                _ => return None,
            };
            Some(Todo {
                text: ch.as_str().trim().to_string(),
                status,
                active: None,
            })
        })
        .collect()
}

// ---- usage ----------------------------------------------------------------

/// One turn wizard's bare `/rewind` offers to go back to.
#[derive(Clone, Debug, PartialEq)]
pub struct RewindCandidate {
    pub turn: u64,
    /// The first line of the prompt that started it, as wizard shortened it.
    pub prompt: String,
    pub files: Vec<String>,
    /// The row after its turn number, as it came.
    detail: String,
}

impl RewindCandidate {
    /// Wizard keeps the first line of a message, cut to this many characters and no more: it
    /// can start or end in spaces, and they tell messages apart like any other character.
    const PROMPT_CHARS: usize = 120;

    /// Every label wizard may have kept for `prompt`. It puts files in place of `@path`
    /// before it keeps one: an image as its name, any other file as a code block, whose first
    /// row ends the line. A path that was no file then stays as it is, and which it was cannot
    /// be seen now.
    fn labels(prompt: &str) -> Vec<String> {
        const IMAGES: &[&str] = &["png", "jpg", "jpeg", "gif", "webp"];
        let first = prompt.lines().next().unwrap_or("");
        // the line so far, and whether a code block ended it
        let mut all = vec![(String::new(), false)];
        for word in first.split_inclusive(char::is_whitespace) {
            let token = word.trim_end_matches(char::is_whitespace);
            let path = token
                .strip_prefix('@')
                .filter(|p| !p.is_empty() && !p.starts_with('@') && all.len() < 64);
            let mut ended = Vec::new();
            for (line, done) in all.iter_mut().filter(|l| !l.1) {
                if let Some(path) = path {
                    let file = std::path::Path::new(path);
                    let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("");
                    if IMAGES.contains(&ext.to_ascii_lowercase().as_str()) {
                        let name = file.file_name().and_then(|n| n.to_str()).unwrap_or(path);
                        let space = &word[token.len()..];
                        ended.push((format!("{line}[image: {name}]{space}"), *done));
                    } else {
                        // the fence is longer than any in the file
                        let fences = (3..=6).map(|n| "`".repeat(n));
                        ended.extend(fences.map(|f| (format!("{line}{f}{path}"), true)));
                    }
                }
                line.push_str(word);
            }
            all.extend(ended);
        }
        let cut = |l: String| l.chars().take(Self::PROMPT_CHARS).collect();
        all.into_iter().map(|(l, _)| cut(l)).collect()
    }

    /// What follows `prompt` on the row, when the row is that message's.
    fn after(&self, prompt: &str) -> Option<&str> {
        Self::labels(prompt).iter().find_map(|label| {
            let rest = self.detail.strip_prefix(label.as_str())?;
            (rest.is_empty() || rest.starts_with(" · ")).then_some(rest)
        })
    }

    /// The files of this turn. Knowing the message tells a ` · ` in it from the one before
    /// the files.
    fn files_of(&self, prompt: Option<&String>) -> Vec<String> {
        match prompt.and_then(|p| self.after(p)) {
            Some("") => Vec::new(),
            Some(rest) => split_files(rest.strip_prefix(" · ").unwrap_or(rest)),
            None => self.files.clone(),
        }
    }
}

fn split_files(s: &str) -> Vec<String> {
    s.split(", ").map(str::to_string).collect()
}

/// Wizard's `/rewind` list (`rewind to before turn:` then `  12 — prompt · a.rs, b.rs` rows),
/// oldest first. A row whose detail has no ` · ` is a prompt with no files.
pub fn parse_rewind_list(text: &str) -> Vec<RewindCandidate> {
    let mut v: Vec<RewindCandidate> = text
        .lines()
        .filter_map(|l| {
            // the spaces after the dash are the message's own, but for the first
            let (n, rest) = l.strip_prefix("  ")?.split_once(" —")?;
            let turn = n.parse().ok()?;
            let detail = rest.strip_prefix(' ').unwrap_or(rest).to_string();
            let (prompt, files) = match detail.rsplit_once(" · ") {
                Some((p, f)) => (p.to_string(), split_files(f)),
                None => (detail.clone(), Vec::new()),
            };
            Some(RewindCandidate {
                turn,
                prompt,
                files,
                detail,
            })
        })
        .collect();
    v.sort_by_key(|c| c.turn);
    v
}

/// The candidate for the `turn`th user message of `prompts`, or `None` unless it is certain:
/// going back to another one deletes work nobody agreed to lose.
///
/// Wizard lists its most recent turns, so they are lined up from the newest end, and this
/// message and every one after it has to be its row's. Otherwise a turn is missing on one
/// side, and only a message that is there exactly once on both is still known.
pub fn rewind_target<'a>(
    turn: usize,
    prompts: &[String],
    cands: &'a [RewindCandidate],
) -> Option<&'a RewindCandidate> {
    let want = prompts.get(turn)?;
    let from_end = prompts.len() - turn;
    if let Some(rows) = cands.len().checked_sub(from_end).map(|i| &cands[i..]) {
        let mut pairs = prompts[turn..].iter().zip(rows);
        // a command of the user's own is expanded before it is a turn, so its row differs
        let same = |(p, c): (&String, &RewindCandidate)| c.after(p).is_some() || p.starts_with('/');
        if rows[0].after(want).is_some() && pairs.all(same) {
            return Some(&rows[0]);
        }
    }
    let mut rows = cands.iter().filter(|c| c.after(want).is_some());
    let only = rows.next().filter(|_| rows.next().is_none())?;
    // and no other message could be that row's
    let times = prompts.iter().filter(|p| only.after(p).is_some()).count();
    let blank = want.lines().next().unwrap_or("").trim().is_empty();
    (times == 1 && !blank).then_some(only)
}

/// Every file going back to before `target` changes: wizard undoes that turn's edits and
/// those of all the turns after it.
pub fn rewind_files(
    target: &RewindCandidate,
    prompts: &[String],
    cands: &[RewindCandidate],
) -> Vec<String> {
    let mut files: Vec<String> = Vec::new();
    let offset = prompts.len() as isize - cands.len() as isize;
    for (i, c) in cands
        .iter()
        .enumerate()
        .filter(|(_, c)| c.turn >= target.turn)
    {
        let prompt = usize::try_from(i as isize + offset)
            .ok()
            .and_then(|i| prompts.get(i));
        for f in c.files_of(prompt) {
            if !files.contains(&f) {
                files.push(f);
            }
        }
    }
    files
}

/// What wizard's answer to `/rewind <n>` says it did to files, in plain words. It lists files
/// it deleted as restored too; `exists` tells them apart.
pub fn rewind_report(said: &str, exists: impl Fn(&str) -> bool) -> Option<String> {
    let (_, rest) = said.split_once(": restored ")?;
    let names = rest.rsplit_once("; conversation").map_or(rest, |(n, _)| n);
    let (back, gone): (Vec<String>, Vec<String>) = split_files(names.trim())
        .into_iter()
        .partition(|f| exists(f));
    let mut parts = Vec::new();
    if !back.is_empty() {
        parts.push(format!("put back {}", back.join(", ")));
    }
    if !gone.is_empty() {
        parts.push(format!("deleted {}", gone.join(", ")));
    }
    Some(format!("rewind {}", parts.join(" and ")))
}

/// Parse `/status` or `/cost` text: `usage: 27821 prompt + 196 completion tokens`
/// and `context: 9377 tokens`. ACP carries no usage notification, so this is
/// the only per-session number the server will give.
///
/// What the text does not say stays as it is in `base`. The count of background commands is
/// never read from it: `_wizard/tasks` says that.
pub fn parse_usage(text: &str, base: &Usage) -> Option<Usage> {
    let mut u = base.clone();
    let mut found = false;
    for line in text.lines() {
        let toks: Vec<&str> = line.split_whitespace().collect();
        if let Some(i) = toks.iter().position(|t| *t == "prompt") {
            if i >= 1 && toks.get(i + 1) == Some(&"+") {
                if let (Ok(p), Some(Ok(c))) = (
                    toks[i - 1].parse::<u64>(),
                    toks.get(i + 2).map(|t| t.parse::<u64>()),
                ) {
                    u.input_tokens = p;
                    u.output_tokens = c;
                    found = true;
                }
            }
        }
        if toks.first() == Some(&"context:") {
            if let Some(Ok(n)) = toks.get(1).map(|t| t.parse::<u64>()) {
                u.context_tokens = n;
                found = true;
            }
        }
    }
    found.then_some(u)
}

/// Wizard routes its own errors and notices into the message stream as
/// `[wizard] text`; returns the text and a level when a chunk is one of those.
/// `level` is the chunk's `_meta.wizard.level` (`info` for a notice, `error`
/// for an error), absent from an older wizard.
pub fn wizard_notice(chunk: &str, level: Option<&str>) -> Option<(NoticeLevel, String)> {
    let rest = chunk
        .trim_start_matches('\n')
        .strip_prefix("[wizard] ")?
        .trim();
    // An older wizard sends no level; `plan mode off` after an approved plan is news like
    // `/plan`'s answer, not a warning
    let level = match (level, rest) {
        (Some("info"), _) | (None, "plan mode off") => NoticeLevel::Info,
        _ => NoticeLevel::Warn,
    };
    Some((level, rest.to_string()))
}

/// The rows of a `_wizard/subagents` notification.
pub fn subagents(params: &Value) -> Vec<agent_core::Subagent> {
    let rows = params.get("subagents").and_then(Value::as_array);
    rows.into_iter()
        .flatten()
        .map(|row| agent_core::Subagent {
            run: row["run"].as_u64().unwrap_or_default(),
            task: str_of(row, "task").into(),
            recent: row["recent"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            name: str_of(row, "name").to_string(),
            activity: str_of(row, "activity").to_string(),
            background: row.get("background").and_then(Value::as_bool) == Some(true),
            started: row.get("started").and_then(Value::as_u64).unwrap_or(0),
            ended: row.get("ended").and_then(Value::as_u64),
            failed: row
                .get("failed")
                .and_then(Value::as_str)
                .map(str::to_string),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Finding 12: outputs were stored whole, so a 16 MB `cat` cost 48 ms a frame.
    #[test]
    fn a_huge_tool_output_keeps_its_ends_and_says_what_it_dropped() {
        let big: String = (0..200_000).map(|i| format!("line {i}\n")).collect();
        let u = serde_json::json!({
            "toolCallId": "t", "title": "bash: cat log", "kind": "execute", "status": "completed",
            "content": [{"type": "content", "content": {"type": "text", "text": big}}],
        });
        let call = tool_from_update(&u);
        let out = call.output.unwrap();
        assert!(out.len() < OUTPUT_CAP + 100, "{} bytes kept", out.len());
        assert!(out.starts_with("line 0\n"));
        assert!(out.ends_with("line 199999\n"));
        assert!(
            out.contains(" lines (") && out.contains("hidden]"),
            "no marker"
        );
    }

    #[test]
    fn a_cap_never_cuts_inside_a_character() {
        let s = "é".repeat(OUTPUT_CAP);
        let out = cap_output(s);
        assert!(out.starts_with('é') && out.ends_with('é'));
    }

    #[test]
    fn a_call_wizard_marks_stopped_reads_as_interrupted() {
        let u = serde_json::json!({
            "toolCallId": "t", "title": "spawn_subagent", "status": "failed",
            "content": [{"type": "content", "content": {"type": "text", "text": "gave up midway"}}],
            "_meta": {"wizard": {"interrupted": true}},
        });
        let mut call = tool_from_update(&u);
        apply_tool_update(&mut call, &u);
        let out = call.output.unwrap();
        assert!(agent_core::interrupted(&out), "{out}");
        assert!(out.starts_with("gave up midway"), "{out}");
    }

    #[test]
    fn a_small_output_is_untouched() {
        assert_eq!(cap_output("hello\n".into()), "hello\n");
    }
}

#[cfg(test)]
mod rewind_tests {
    use super::*;

    #[test]
    fn the_rewind_list_parses_oldest_first() {
        let c = parse_rewind_list(
            "rewind to before turn:\n  12 — b · x.rs, y.rs\n  9 — a\n\n/rewind <turn> ...",
        );
        assert_eq!(c.len(), 2);
        assert_eq!(
            (c[0].turn, c[0].prompt.as_str(), c[0].files.len()),
            (9, "a", 0)
        );
        assert_eq!(c[1].files, ["x.rs", "y.rs"]);
        assert!(parse_rewind_list("nothing to rewind yet").is_empty());
    }

    fn turn(turn: usize, prompts: &[&str], list: &str) -> Option<u64> {
        let prompts: Vec<String> = prompts.iter().map(|p| p.to_string()).collect();
        rewind_target(turn, &prompts, &parse_rewind_list(list)).map(|c| c.turn)
    }

    #[test]
    fn a_message_lines_up_from_the_newest_end() {
        let prompts = ["old, before the window", "first", "second"];
        let list = "  5 — second\n  4 — first";
        assert_eq!(turn(2, &prompts, list), Some(5));
        assert_eq!(turn(1, &prompts, list), Some(4));
        assert_eq!(turn(0, &prompts, list), None);
        // the same words twice are told apart by where they are
        let list = "  3 — ok\n  2 — ok · a.rs\n  1 — go";
        assert_eq!(turn(1, &["go", "ok", "ok"], list), Some(2));
        // a command of the user's own is expanded, so its row reads differently
        assert_eq!(
            turn(0, &["go", "/mine"], "  2 — Do this\n  1 — go"),
            Some(1)
        );
        // wizard keeps the first line, cut to 120 characters
        let long = "x".repeat(200);
        let list = format!("  2 — {}\n  1 — one", "x".repeat(120));
        assert_eq!(turn(1, &["one\ntwo", &long], &list), Some(2));
        assert_eq!(turn(0, &["one\ntwo", &long], &list), Some(1));
        // a message may look like one with files, and a turn may have neither
        assert_eq!(turn(0, &["a · b", ""], "  2 — \n  1 — a · b"), Some(1));
    }

    /// The list as wizard writes it: the first line of each message, cut to 120 characters
    /// and not trimmed, and the files after ` · `.
    fn wizards_list(turns: &[(&str, &str)]) -> String {
        let mut text = String::from("rewind to before turn:\n");
        for (i, (prompt, files)) in turns.iter().enumerate().rev() {
            let first = prompt.lines().next().unwrap_or_default();
            let said: String = first.chars().take(120).collect();
            let detail = match (said.is_empty(), files.is_empty()) {
                (false, false) => format!("{said} · {files}"),
                (false, true) => said,
                (true, false) => files.to_string(),
                (true, true) => String::new(),
            };
            text.push_str(&format!("  {} — {detail}\n", i + 1));
        }
        text + "\n/rewind <turn> restores the files and truncates the conversation."
    }

    #[test]
    fn every_message_is_found_wherever_its_spaces_are() {
        let at = |n: usize| format!("{} {}", "x".repeat(n - 1), "y".repeat(40));
        let mut prompts: Vec<String> = (117..=123).map(at).collect();
        prompts.extend([
            format!("{}   {}", "x".repeat(118), "y".repeat(40)),
            format!("{}\t{}", "x".repeat(119), "y".repeat(40)),
            format!("{} · {}", "x".repeat(117), "y".repeat(40)),
            format!("{} · {}", "x".repeat(118), "y".repeat(40)),
            format!("{} · {}", "x".repeat(119), "y".repeat(40)),
            format!("日{} 本", "x".repeat(118)),
            "  indented".into(),
            "trailing   \nsecond line".into(),
            "\ttab".into(),
            "a — b".into(),
            "a · b.rs, c.rs".into(),
        ]);
        for prompt in &prompts {
            for files in ["", "README.md", "a.rs, b.rs"] {
                let all = ["before".to_string(), prompt.clone(), "after".to_string()];
                let turns = [("before", ""), (prompt.as_str(), files), ("after", "z.rs")];
                let cands = parse_rewind_list(&wizards_list(&turns));
                let found = rewind_target(1, &all, &cands);
                let found = found.unwrap_or_else(|| panic!("{prompt:?} with {files:?}: {cands:?}"));
                assert_eq!(found.turn, 2, "{prompt:?}");
                let mut want = match files {
                    "" => Vec::new(),
                    f => split_files(f),
                };
                want.push("z.rs".to_string());
                assert_eq!(rewind_files(found, &all, &cands), want, "{prompt:?}");
            }
        }
    }

    #[test]
    fn messages_that_name_files_are_found() {
        for (prompt, label) in [
            ("fix @src/main.rs please", "fix ```src/main.rs"),
            ("@README.md", "```README.md"),
            ("see @a.md and @b.md", "see ```a.md"),
            ("see @gone.md and @b.md", "see @gone.md and ````b.md"),
            ("see @gone.md there", "see @gone.md there"),
            ("what is @/tmp/shot.png ?", "what is [image: shot.png] ?"),
            ("@a.PNG vs @b.rs", "[image: a.PNG] vs ```b.rs"),
            ("mail me@host @@x @", "mail me@host @@x @"),
        ] {
            for files in ["", "x.rs"] {
                let all = [prompt.to_string(), "after".to_string()];
                let list = wizards_list(&[(label, files), ("after", "")]);
                let cands = parse_rewind_list(&list);
                let found = rewind_target(0, &all, &cands).map(|c| c.turn);
                assert_eq!(found, Some(1), "{prompt:?} as {label:?}");
            }
        }
        // two messages with one label are told apart by where they are, or not at all
        let two = ["fix @a.rs now".to_string(), "fix @a.rs again".to_string()];
        let list = wizards_list(&[("fix ```a.rs", "a.rs"), ("fix ```a.rs", "b.rs")]);
        let cands = parse_rewind_list(&list);
        assert_eq!(rewind_target(0, &two, &cands).map(|c| c.turn), Some(1));
        assert_eq!(rewind_target(1, &two, &cands).map(|c| c.turn), Some(2));
        let short = parse_rewind_list(&wizards_list(&[("fix ```a.rs", "a.rs"), ("other", "")]));
        assert_eq!(rewind_target(0, &two, &short), None);
        // many names do not take forever
        let many = "@a.rs ".repeat(60);
        assert!(RewindCandidate::labels(&many).len() < 400);
    }

    #[test]
    fn spaces_still_tell_messages_apart() {
        // the same but for where its spaces are is another message
        let two = ["a  b".to_string(), "a b".to_string()];
        let list = wizards_list(&[("a b", "x.rs"), ("a b", "")]);
        assert_eq!(rewind_target(0, &two, &parse_rewind_list(&list)), None);
        assert_eq!(turn(0, &["one "], "  1 — one more"), None);
    }

    #[test]
    fn a_message_that_may_be_another_is_not_rewound() {
        // the frontend is one message short, or long
        assert_eq!(
            turn(0, &["ok", "ok"], "  3 — ok\n  2 — new\n  1 — ok"),
            None
        );
        assert_eq!(turn(1, &["a", "ok", "b"], "  2 — ok\n  1 — ok"), None);
        // one that only starts the same is another message
        assert_eq!(turn(0, &["ok"], "  1 — okay, delete it"), None);
        assert_eq!(turn(0, &["fix it"], "  1 — fix"), None);
        // a turn nobody typed (wizard's own) shifts the rows, but this text is there once
        let list = "  3 — b\n  2 — wizard's own\n  1 — a";
        assert_eq!(turn(0, &["a", "b"], list), Some(1));
    }

    #[test]
    fn a_moved_command_is_told_to_a_person_not_the_model() {
        let note = "one\n[still running after 2s; moved to background task #1. \
                    task_output(1, wait=true) blocks until it lands; task_kill(1) stops it.]";
        let update = serde_json::json!({
            "toolCallId": "a",
            "title": "execute: sleep 40",
            "kind": "execute",
            "status": "completed",
            "content": [{"type": "content", "content": {"type": "text", "text": note}}],
        });
        let said = tool_from_update(&update).output.unwrap();
        assert_eq!(
            said,
            "one\nstill running after 2s, so it moved to the background as task 1"
        );
    }
}
