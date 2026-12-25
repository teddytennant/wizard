//! The live region: everything below the last finished row. Built fresh every frame, so it is
//! always exactly the current state, and kept short, so a frame is a few rows of bytes.

use std::time::Duration;

use agent_core::{StopReason, ToolStatus};
use ratatui::style::{Modifier, Style};

use crate::app::{questions, todo_rows, App, Block, Payout, Pick, Setting};
use crate::feel;
use crate::menu::{self, Kind};
use crate::style;
use crate::text::{self, plain, span, Line};
use crate::transcript::{self, INDENT};

/// How the footer's offer to send what is queued begins.
const SEND_QUEUED: &str = "↵ send queued";

/// The rows, and where the cursor goes among them.
/// The live rows, where the cursor goes among them, and how many of the first rows belong to
/// the conversation (the block being written, running calls, a question) rather than to the
/// pinned bottom (the status row, the composer, the footer).
pub fn build(app: &mut App) -> (Vec<Line>, Option<(usize, usize)>, usize) {
    let cols = app.cols;
    let ms = app.ms();
    let reduced = app.reduced();

    // the bottom first: the block being streamed gets whatever room is left above it
    let mut bottom: Vec<Line> = Vec::new();
    let mut cursor = None;

    // the status is where the line it lands as will be, right under the conversation, unless
    // that is scrolled out of sight
    let mut status = status_row(app, ms).filter(|_| app.pending.is_none());
    if app.below == 0 || app.turn.is_some() {
        app.missed = None;
    }
    if status.is_none() {
        let landing = |p: &Payout| {
            let since = p.ended.elapsed().as_millis() as u64;
            payout_row(p, since, reduced, cols)
        };
        status = app.payout.as_ref().map(landing);
        if app.below > 0 {
            // what the turn came to stays where its status was, until it can be seen
            app.missed = app.payout.clone().or(app.missed.take());
        }
        if let Some(p) = app.missed.as_ref().filter(|_| app.pending.is_none()) {
            bottom.push(Line::blank());
            bottom.push(landing(p));
        }
    } else if app.below > 0 {
        bottom.push(Line::blank());
        bottom.extend(status.take().iter().flat_map(|row| status_wrap(row, cols)));
    }
    if let Some(hold) = app.hold {
        bottom.push(Line::blank());
        bottom.push(Line::new(vec![
            plain(" ".repeat(INDENT)),
            span(
                match hold {
                    crate::app::Hold::Rewind => "rewinding…",
                    _ => "loading the session…",
                },
                style::dim(),
            ),
        ]));
    }
    if let Some(wait) = &app.loading {
        bottom.push(Line::blank());
        let said = Line::new(vec![
            plain(" ".repeat(INDENT)),
            span(format!("{wait} · esc stops it"), style::dim()),
        ]);
        bottom.extend(text::wrap(&said, cols, INDENT));
    }
    for row in agent_core::subagents::lines(&app.subagents, cols.saturating_sub(INDENT)) {
        bottom.push(Line::new(vec![
            plain(" ".repeat(INDENT)),
            span(row, style::dim()),
        ]));
    }
    for q in &app.steering {
        bottom.push(
            Line::new(vec![
                plain(" ".repeat(INDENT)),
                span("↳ ", style::dim()),
                span(q.lines().next().unwrap_or("").to_string(), style::dim()),
                span("  not read yet", style::dim()),
            ])
            .truncate(cols),
        );
    }
    // one hint for sending now: the footer's `↵` when it has it, the chord when not
    let footer = footer(app);
    let entered = footer.text().contains(SEND_QUEUED);
    for (i, q) in app.queue.iter().enumerate().take(crate::app::QUEUE_SHOWN) {
        let lead = if i == 0 { "↳ " } else { "  " };
        bottom.push(
            Line::new(vec![
                plain(" ".repeat(INDENT)),
                span(lead, style::dim()),
                span(q.lines().next().unwrap_or("").to_string(), style::dim()),
                span(
                    if i == 0 && !entered {
                        format!("  {}", agent_core::turn_keys::SEND_NOW_HINT)
                    } else {
                        String::new()
                    },
                    style::dim(),
                ),
            ])
            .truncate(cols),
        );
    }
    if app.queue.len() > crate::app::QUEUE_SHOWN {
        bottom.push(Line::new(vec![
            plain(" ".repeat(INDENT + 2)),
            span(
                format!("+{} more queued", app.queue.len() - crate::app::QUEUE_SHOWN),
                style::dim(),
            ),
        ]));
    }
    // a menu or the keys open over the end of the conversation, so that neither it nor the
    // composer moves; inline has nothing to draw over, and they go above the composer
    let mut over = Vec::new();
    if app.help {
        over.extend(help_rows(cols));
    }
    if app.status {
        over.extend(status_panel(app));
    }
    // what the list cannot use: the composer, its rule, the footer and the blank row that
    // opens the list
    let under = match app.menu {
        Some(_) => composer_rows(app).0.len() + app.statusline_rows().len() + 3,
        None => 0,
    };
    if let Some(m) = &app.menu {
        let room = app.rows.saturating_sub(bottom.len() + over.len() + under);
        over.extend(menu_rows(m, cols, feel::spinner(ms, reduced), room));
    }
    if !over.is_empty() {
        over.insert(0, Line::blank());
    }
    app.overlay.clear();
    if app.fullscreen {
        app.overlay = over;
    } else {
        bottom.extend(over);
    }
    // the question is pinned with the composer, where scrolling back cannot hide it
    let question_at = bottom.len();
    bottom.push(Line::new(vec![span("─".repeat(cols), style::dim())]));
    let (composer, (cr, cc), first) = composer_rows(app);
    let base = bottom.len();
    let composer_len = composer.len();
    // while a question waits, the question is where to answer: no second, empty place to type
    let hide = app.pending.as_ref().is_some_and(|p| !p.note) && app.editor.is_empty();
    app.composer_at = (!hide).then_some((base, first, composer_len));
    if !hide {
        bottom.extend(composer);
    }
    if !hide {
        cursor = Some((base + cr, cc));
    }
    bottom.extend(app.statusline_rows());
    bottom.push(footer);
    if app.pending.is_some() {
        // with room for it, a row of the conversation and a blank one stay above the question
        let room = app.rows.saturating_sub(bottom.len() + 2);
        let mut question = permission_rows(app, room);
        if bottom.len() + question.len() < app.rows {
            question.insert(0, Line::blank());
        }
        cursor = cursor.map(|(r, c)| (r + question.len(), c));
        if let Some(at) = &mut app.composer_at {
            at.0 += question.len();
        }
        bottom.splice(question_at..question_at, question);
        // keys do not answer a question that is cut off, and it says why
        if bottom.len() > app.rows {
            if let Some(last) = bottom.last_mut() {
                *last = Line::new(vec![
                    plain(" ".repeat(INDENT)),
                    span("window too short to answer · esc to deny", style::warn()),
                ])
                .truncate(cols);
            }
        }
    }

    // what is running, where it will stay, with the blank rows it will have
    let mut middle: Vec<Line> = Vec::new();
    let mut above = app.last_block;
    if app
        .turn
        .as_ref()
        .is_some_and(|t| !t.text[t.text_done..].trim().is_empty())
    {
        above = Block::Text;
    }
    let mut calls: Vec<Line> = Vec::new();
    // what one running command can take: the screen, less the rows around it
    let room = app.rows.saturating_sub(bottom.len() + 6).max(3);
    if let Some(turn) = &app.turn {
        let ctx = crate::piece::Ctx {
            caps: &app.caps,
            cwd: &app.cwd,
        };
        let mut going = Vec::new();
        for id in &turn.order {
            if let Some(piece) = turn.ended.get(id) {
                let piece = crate::piece::Piece::Call(Box::new(piece.clone()));
                calls.extend(piece.render(cols, &ctx));
                continue;
            }
            let Some(call) = app.calls.get(id).filter(|_| turn.running.contains(id)) else {
                continue;
            };
            // the call waiting on the user is the question below, not a row of its own
            if app
                .pending
                .as_ref()
                .is_some_and(|p| call.status == ToolStatus::Pending || call.name == p.req.tool)
            {
                continue;
            }
            let elapsed = turn.tool_started.get(id).map(|t| t.elapsed());
            let clock = elapsed.and_then(|e| call_clock(e, turn));
            // a command is read while it can still be stopped: all of it, and it only joins the
            // row of routine calls once it has ended
            if call.kind == agent_core::ToolKind::Execute {
                calls.extend(running_command(app, call, clock, room));
                let waiting = elapsed.is_some_and(|e| e >= Duration::from_secs(2));
                if waiting
                    && call
                        .input
                        .get("run_in_background")
                        .and_then(|v| v.as_bool())
                        != Some(true)
                {
                    let hint = agent_core::turn_keys::background_hint();
                    calls.push(Line::new(vec![span(format!("  ({hint})"), style::dim())]));
                }
                continue;
            }
            if transcript::may_be_routine(call) {
                going.push((call.clone(), elapsed.unwrap_or_default()));
                continue;
            }
            calls.push(running_row(app, call, clock));
        }
        // routine calls, ended and running, are one row
        let last = going.iter().map(|g| g.1).max().unwrap_or_default();
        let going: Vec<_> = going.into_iter().map(|g| g.0).collect();
        let now = transcript::fold_text(&going, true, &app.cwd);
        let mut done = transcript::fold_text(&app.fold, false, &app.cwd);
        if !now.is_empty() {
            if !done.is_empty() {
                done.push_str(", ");
            }
            let mut row = Line::new(vec![
                plain(" ".repeat(INDENT)),
                span(STILL, style::dim()),
                plain(" "),
                span(done, style::dim()),
                plain(now),
            ]);
            if let Some(clock) = call_clock(last, turn) {
                row.push(span(format!("  {}", feel::duration(clock)), style::dim()));
            }
            calls.insert(0, row.truncate(cols));
        } else {
            calls.splice(0..0, transcript::fold_row(&app.fold, cols, &app.cwd));
        }
    }
    if !calls.is_empty() {
        let first = app.turn.as_ref().and_then(|t| t.order.first());
        let first = first.filter(|_| app.fold.is_empty());
        let first = first.and_then(|id| app.calls.get(id));
        let kind = first.map_or(Block::Tool, Block::of);
        if above != Block::None && (above, kind) != (Block::Tool, Block::Tool) {
            middle.push(Line::blank());
        }
        above = Block::Tool;
        middle.extend(calls);
    }
    if let Some(row) = status {
        if above != Block::None {
            middle.push(Line::blank());
        }
        middle.extend(status_wrap(&row, cols));
    }
    if app.todos_live() {
        middle.push(Line::blank());
        middle.extend(todo_rows(&app.todos, cols, true));
    }
    if app.rewind.is_some() {
        middle.push(Line::blank());
        middle.extend(rewind_rows(app));
    }
    let max = app.rows.saturating_sub(1).max(1);
    let room = max.saturating_sub(bottom.len() + middle.len()).max(2);
    let mut rows = app.tail_rows(room);
    let top = rows.len() + middle.len();
    rows.extend(middle);
    rows.extend(bottom);
    let cursor = cursor.map(|(r, c)| (r + top, c));
    (rows, cursor, top)
}

/// At most `max` rows, the last of them saying how many more there are.
fn cut_rows(rows: &mut Vec<Line>, max: usize, cols: usize) {
    if rows.len() > max {
        let keep = max.saturating_sub(1);
        let more = format!("… +{} more rows · ctrl+o", rows.len() - keep);
        rows.truncate(keep);
        rows.push(
            Line::new(vec![
                plain(" ".repeat(INDENT + 2)),
                span(more, style::warn()),
            ])
            .truncate(cols),
        );
    }
}

/// What a call that runs begins with. It does not move: the status row does.
const STILL: &str = "●";

/// How long a call has run, when the turn's clock does not say as much.
fn call_clock(ran: Duration, turn: &crate::app::Turn) -> Option<Duration> {
    let long = ran >= Duration::from_secs(10);
    let more = turn.worked().saturating_sub(ran) >= Duration::from_secs(5);
    (long && more).then_some(ran)
}

/// Rows of a running command's output shown under it.
const TAIL_ROWS: usize = 3;

/// The newest lines of what a command has printed, always [`TAIL_ROWS`] of them once there is
/// any, so that what is below stays where it is. Nothing for a command that has said nothing.
fn tail_rows(output: &str, cols: usize) -> Vec<Line> {
    let mut lines: Vec<String> = output
        .lines()
        .rev()
        // a progress bar rewrites its line: only the last state of it is on a terminal
        .filter_map(|l| {
            l.rsplit('\r')
                .map(text::clean)
                .find(|part| !part.trim().is_empty())
        })
        .take(TAIL_ROWS)
        .collect();
    if lines.is_empty() {
        return Vec::new();
    }
    lines.reverse();
    lines.resize(TAIL_ROWS, String::new());
    lines
        .into_iter()
        .map(|l| {
            let l = l.trim_end();
            Line::new(vec![span(format!("     {l}"), style::dim())]).truncate(cols)
        })
        .collect()
}

/// A command that is running, whole, with its clock, and the newest of what it has printed.
/// `max` rows at most, and it says when that is not all of it.
fn running_command(
    app: &App,
    call: &agent_core::ToolCall,
    clock: Option<Duration>,
    max: usize,
) -> Vec<Line> {
    let cols = app.cols;
    let cmd = transcript::command(call);
    let mut rows = transcript::command_rows(span(STILL, style::dim()), "run", &cmd, cols);
    let tail = tail_rows(call.output.as_deref().unwrap_or(""), cols);
    cut_rows(&mut rows, max.saturating_sub(tail.len()).max(2), cols);
    // after the command where there is room, and never in place of any of it
    if let (Some(last), Some(ran)) = (rows.last_mut(), clock) {
        let said = format!("  {}", feel::duration(ran));
        let left = cols.saturating_sub(last.width());
        if left >= 8 {
            let said = Line::new(vec![span(said, style::dim())]).truncate(left);
            last.spans.extend(said.spans);
        }
    }
    rows.extend(tail);
    rows
}

/// The row of a running call, and at its end, where there is room, the newest thing it is
/// doing: a subagent's last step, a command's last line. Always one row, so that what is below
/// it stays where it is.
fn running_row(app: &App, call: &agent_core::ToolCall, clock: Option<Duration>) -> Line {
    let kids = app.turn.as_ref().and_then(|t| t.children.get(&call.id));
    let steps = kids.map_or(0, |k| k.0);
    let mut row = transcript::tool_header(call, STILL, clock, steps, app.cols, &app.cwd);
    if let Some(glyph) = row.spans.get_mut(1) {
        glyph.style = style::dim();
    }
    let newest = match kids {
        Some((_, last)) if !last.is_empty() => Some(last.clone()),
        _ => call.output.as_deref().and_then(|o| {
            text::clean(o)
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .map(|l| l.trim().to_string())
        }),
    };
    match newest {
        Some(n) if row.width() + 12 <= app.cols => row
            .with(span(format!(" · {n}"), style::dim()))
            .truncate(app.cols),
        _ => row,
    }
}

/// The reel line of a running turn: the glyph, the verb it rolled, the clock, the tokens, and
/// what is in flight right now.
fn status_row(app: &mut App, ms: u64) -> Option<Line> {
    let reduced = app.reduced();
    let cols = app.cols;
    let pending = app.pending.is_some();
    let doing = doing(app);
    let turn = app.turn.as_mut().filter(|t| !t.quiet)?;
    if turn.command && !turn.stopping {
        return Some(
            Line::new(vec![
                plain(" ".repeat(INDENT)),
                span(feel::spinner(ms, reduced), Style::default()),
                span(format!(" {}", text::clean(&turn.prompt)), style::dim()),
            ])
            .truncate(cols),
        );
    }
    // stopping: nothing turns any more, it only says so until the backend confirms
    if turn.stopping {
        return Some(Line::new(vec![
            plain(" ".repeat(INDENT)),
            span("◼ ", style::dim()),
            span(
                format!("stopping · {}", feel::duration(turn.worked())),
                style::dim(),
            ),
        ]));
    }
    turn.tokens.step(reduced);
    let since = turn.worked();
    let (at, tools) = (turn.ms(), !turn.running.is_empty());
    turn.motion.step(at, tools);
    let (now, held) = feel::verb_at(turn.verb, turn.seed, since.as_millis() as u64, reduced);
    let mut l = Line::new(vec![plain(" ".repeat(INDENT))]);
    let glyph = if pending {
        "◌"
    } else {
        turn.motion.face(at, tools, reduced)
    };
    let glow = match turn.motion.faded(at, tools) {
        0 => style::glow(0.3 + 0.7 * turn.motion.light(reduced)),
        1 => style::glow(0.0),
        _ => style::dim(),
    };
    l.push(span(glyph, glow));
    l.push(plain(" "));
    let word = format!("{now}…");
    let band = match held && !pending {
        true => turn.motion.band(at, tools, word.chars().count(), reduced),
        false => None,
    };
    for (i, c) in word.chars().enumerate() {
        let light = band.map_or(0.0, |b| feel::falloff(i as f64 - b, crate::motion::REACH));
        let st = match held {
            true => style::glow(light),
            false => style::dim(),
        };
        l.push(span(c.to_string(), st));
    }
    let mut facts = vec![feel::duration(Duration::from_secs(since.as_secs()))];
    let shown = turn.tokens.shown();
    if shown > 0 {
        // counted from the text until wizard says what it was, at the end
        facts.push(format!("~{} tokens", feel::compact(shown)));
    }
    for f in facts {
        l.push(span(" · ", style::dim()));
        l.push(span(f, style::dim()));
    }
    if !doing.is_empty() {
        l.push(span(" · ", style::dim()));
        l.push(plain(doing));
    }
    // the one key a running turn needs, and only once something is queued, the other.
    // Why it is retrying is at the end of the line, so that line wraps instead.
    let retrying = turn.retry.is_some() && app.pending.is_none();
    Some(if retrying { l } else { l.truncate(cols) })
}

fn status_wrap(row: &Line, cols: usize) -> Vec<Line> {
    text::wrap(row, cols, INDENT + 2)
}

/// What the turn is doing this moment, in plain words.
fn doing(app: &App) -> String {
    let Some(turn) = &app.turn else {
        return String::new();
    };
    if app.pending.is_some() {
        return "waiting for you".into();
    }
    if let Some(r) = &turn.retry {
        return r.clone();
    }
    if let Some(id) = turn.running.last() {
        // the rows right above say what is running, when they are on screen
        if app.below == 0 {
            return turn.motion.label(turn.ms(), true, false);
        }
        if let Some(c) = app.calls.get(id) {
            let what = match c.kind {
                agent_core::ToolKind::Execute => {
                    format!("running {}", first_word(&transcript::target(c)))
                }
                agent_core::ToolKind::Read => "reading".into(),
                agent_core::ToolKind::Edit => "editing".into(),
                agent_core::ToolKind::Search => "searching".into(),
                agent_core::ToolKind::Fetch => "fetching".into(),
                _ if transcript::is_agent(c) => "agent at work".into(),
                _ => transcript::label(c),
            };
            return if turn.running.len() > 1 {
                format!("{what} +{}", turn.running.len() - 1)
            } else {
                what
            };
        }
    }
    turn.motion.label(turn.ms(), false, app.below > 0)
}

fn first_word(cmd: &str) -> String {
    let mut words = cmd.split_whitespace().filter(|w| !w.contains('='));
    let w = words.next().unwrap_or("");
    let base = w.rsplit('/').next().unwrap_or(w);
    match base {
        "cargo" | "npm" | "pnpm" | "yarn" | "go" | "git" | "make" | "uv" | "bun" | "zig"
        | "python" | "python3" => match words.next() {
            Some(sub) if !sub.starts_with('-') => format!("{base} {sub}"),
            _ => base.to_string(),
        },
        _ => base.to_string(),
    }
}

/// The payout line, `ms` after the turn ended. `reduced` (or a time far enough on) shows it
/// landed.
pub fn payout_row(p: &Payout, ms: u64, reduced: bool, cols: usize) -> Line {
    let mut l = Line::new(vec![plain(" ".repeat(INDENT))]);
    let jackpot = p.landing == feel::Landing::Jackpot;
    let all_landed = reduced || ms >= feel::LAND_MS;
    let (face, landed) = feel::landing_face(p.landing, ms, reduced);
    // a good turn lands at its brightest and settles; it is never dimmer than the wait was
    let light = match p.landing {
        feel::Landing::Jackpot | feel::Landing::Clean => feel::bloom(ms, reduced),
        feel::Landing::Red | feel::Landing::Stopped => 0.0,
    };
    let st = if !landed {
        style::glow(light)
    } else {
        match p.landing {
            feel::Landing::Jackpot => style::bold(),
            feel::Landing::Clean => style::glow(light),
            feel::Landing::Red => style::err(),
            feel::Landing::Stopped => style::dim(),
        }
    };
    l.push(span(face, st));
    l.push(plain(" "));
    // no time at all rather than `0.0s`
    let took = if p.took < crate::app::TOO_QUICK_TO_TIME {
        String::new()
    } else if p.took < Duration::from_secs(10) {
        format!("{:.1}s", p.took.as_secs_f64())
    } else {
        feel::duration(p.took)
    };
    // what went wrong comes first, and the word is only for a turn that went right
    let failing = (p.failed_runs > 0).then(|| match p.failed_runs {
        1 => "1 check failing".to_string(),
        n => format!("{n} checks failing"),
    });
    let (lead, word) = match (p.stop, &failing) {
        (StopReason::Cancelled, _) => ("Stopped after", false),
        (StopReason::MaxTurns, _) => ("Turn limit after", false),
        (StopReason::Error, _) => ("Failed after", false),
        (_, Some(f)) => (f.as_str(), false),
        _ => (p.past, true),
    };
    let said_failing = p.stop == StopReason::EndTurn && failing.is_some();
    let lead_st = match jackpot && all_landed {
        true => style::bold(),
        false => Style::default(),
    };
    // what the rows above do not add up to
    let mut facts: Vec<Vec<text::Span>> = Vec::new();
    if let Some(f) = failing.as_ref().filter(|_| !said_failing) {
        facts.push(vec![span(f.clone(), style::err())]);
    }
    if p.went_green > 0 {
        let green = format!("{} red → green", p.went_green);
        facts.push(vec![span(green, style::ok())]);
    }
    if p.edits > 1 {
        let mut fact = vec![span(format!("{} edits", p.edits), style::dim())];
        // only when that is all they did
        if !p.unsure {
            fact.push(span(format!(" +{} ", p.added), style::ok()));
            fact.push(span(format!("−{}", p.removed), style::err()));
        }
        facts.push(fact);
    }
    if let Some(c) = p.cost.filter(|c| *c >= 0.005) {
        facts.push(vec![span(format!("${c:.2}"), style::dim())]);
    }
    let timed = !took.is_empty();
    let row = |with_word: bool, with_clock: bool| {
        let mut l = l.clone();
        if said_failing {
            l.push(span(lead.to_string(), style::err()));
            if timed {
                l.push(span(format!(" after {took}"), lead_st));
            }
        } else if !word {
            let lead = match timed {
                true => format!("{lead} {took}"),
                false => lead.trim_end_matches(" after").to_string(),
            };
            l.push(span(lead, lead_st));
        } else if with_word || !timed {
            let lead = match timed {
                true => format!("{lead} for {took}"),
                false => lead.to_string(),
            };
            l.push(span(lead, lead_st));
        } else {
            l.push(span(took.clone(), lead_st));
        }
        for f in &facts {
            l.push(span(" · ", style::dim()));
            l.spans.extend(f.iter().cloned());
        }
        if with_clock && !p.at.is_empty() {
            l.push(span(format!(" · {}", p.at), style::dim()));
        }
        l
    };
    // the clock goes first, then the word, before any of the result does
    let l = [(true, true), (true, false), (false, false)]
        .into_iter()
        .map(|(word, clock)| row(word, clock))
        .find(|l| l.width() <= cols)
        .unwrap_or_else(|| row(false, false));
    let l = l.truncate(cols);
    // a jackpot: once the last reel lands, one bright band runs along the line
    match feel::sweep(ms, l.width(), jackpot && !reduced) {
        Some(at) => {
            let reach = feel::reach(l.width());
            sweep(l, at, reach)
        }
        None => l,
    }
}

/// `l` with light on the columns around `at`.
fn sweep(l: Line, at: f64, reach: f64) -> Line {
    let mut out = Line {
        spans: Vec::new(),
        raw: l.raw,
        rowless: l.rowless,
        join: None,
    };
    let mut col = 0;
    for s in l.spans {
        for ch in s.text.chars() {
            let w = text::width(&ch.to_string());
            let light = feel::falloff(col as f64 - at, reach);
            // only what is dim has room to light up, and its edge is what the row is in any case
            let dim = s.style.add_modifier.contains(Modifier::DIM);
            let st = match dim && light >= 0.2 {
                true => style::glow(light),
                false => s.style,
            };
            out.spans.push(text::Span {
                text: ch.to_string(),
                style: st,
                link: s.link.clone(),
            });
            col += w;
        }
    }
    out
}

/// A click at a row of the pinned rows and a column: in the composer, it moves the cursor
/// and starts a selection there.
pub fn click(app: &mut App, row: usize, col: usize) {
    let Some((at, _, len)) = app.composer_at else {
        return;
    };
    if !(at..at + len).contains(&row) {
        return;
    }
    if let Some(to) = composer_byte(app, row as isize, col) {
        app.editor.set_cursor(to);
        app.composer_pick = Some(Pick {
            anchor: to,
            head: to,
            held: true,
        });
    }
}

/// The pointer moved with the button down, after a press in the composer: the selection
/// follows it. Above the composer is its first row shown, below it the end of its last.
pub fn drag(app: &mut App, row: isize, col: usize) {
    let Some(to) = composer_byte(app, row, col) else {
        return;
    };
    if let Some(p) = &mut app.composer_pick {
        p.head = to;
        app.editor.set_cursor(to);
    }
}

/// The button came up after a press in the composer: what it selected, with pastes as their
/// text. A click that selected nothing leaves no selection behind.
pub fn release(app: &mut App) -> Option<String> {
    let p = app.composer_pick.as_mut()?;
    p.held = false;
    let Some((a, b)) = picked(app) else {
        app.composer_pick = None;
        return None;
    };
    Some(app.pastes.expand(&app.editor.text()[a..b]))
}

/// The bytes of the draft the mouse selected, while they are still bytes of it.
fn picked(app: &App) -> Option<(usize, usize)> {
    let p = app.composer_pick?;
    let (a, b) = (p.anchor.min(p.head), p.anchor.max(p.head));
    let text = app.editor.text();
    (a < b && b <= text.len() && text.is_char_boundary(a) && text.is_char_boundary(b))
        .then_some((a, b))
}

/// The byte of the draft at a row of the pinned rows and a column of the composer.
fn composer_byte(app: &App, row: isize, col: usize) -> Option<usize> {
    let (at, first, len) = app.composer_at?;
    if len == 0 || app.editor.is_empty() {
        return None;
    }
    let rows = app.editor.layout(app.cols.saturating_sub(2).max(1));
    let rel = row - at as isize;
    if rel < 0 {
        return rows.get(first).map(|r| r.start);
    }
    if rel >= len as isize {
        return rows.get(first + len - 1).map(|r| r.end);
    }
    let r = rows.get(first + rel as usize)?;
    let text = &app.editor.text()[r.start..r.end];
    Some(r.start + text::take_cols(text, col.saturating_sub(2)).len())
}

/// Its rows, where the cursor goes among them, and which row of the draft is the first.
fn composer_rows(app: &mut App) -> (Vec<Line>, (usize, usize), usize) {
    let cols = app.cols;
    let inner = cols.saturating_sub(2).max(1);
    app.editor.set_wrap_width(inner as u16);
    let busy = app.turn.is_some();
    let glyph_st = if busy || app.pending.is_some() {
        style::dim()
    } else {
        style::bold()
    };
    let text = app.editor.text().to_string();
    if text.is_empty() {
        let hint = if app.pending.as_ref().is_some_and(|p| p.note) {
            "why"
        } else if app.pending.is_some() || busy {
            ""
        } else if !app.spoken {
            "? for shortcuts"
        } else {
            ""
        };
        let l = Line::new(vec![span("› ", glyph_st), span(hint, style::dim())]).truncate(cols);
        return (vec![l], (0, 2), 0);
    }
    let picked = crate::modal::selection(app).or_else(|| picked(app));
    let layout = app.editor.layout(inner);
    let cursor = app.editor.cursor();
    let mut crow = 0;
    let mut ccol = 0;
    for (i, r) in layout.iter().enumerate() {
        if cursor >= r.start && (cursor < r.next || (r.last_in_line && cursor <= r.next)) {
            crow = i;
            ccol = text::width(&text[r.start..cursor.clamp(r.start, r.end.max(r.start))]);
            if cursor > r.end {
                ccol = text::width(&text[r.start..r.end]);
            }
            break;
        }
    }
    const MAX: usize = 8;
    let start = if layout.len() > MAX {
        (crow + 1).saturating_sub(MAX)
    } else {
        0
    };
    let end = (start + MAX).min(layout.len());
    let mut rows = Vec::new();
    for (i, r) in layout[start..end].iter().enumerate() {
        let lead = if start + i == 0 {
            span("› ", glyph_st)
        } else {
            plain("  ")
        };
        let (from, to) = picked.map_or((r.end, r.end), |(a, b)| {
            (a.clamp(r.start, r.end), b.clamp(r.start, r.end))
        });
        let body = |a: usize, b: usize| text[a..b].replace('\t', "    ");
        let mut row = Line::new(vec![lead, plain(body(r.start, from))]);
        if from < to {
            let st = Style::default().add_modifier(Modifier::REVERSED);
            row.push(span(body(from, to), st));
            row.push(plain(body(to, r.end)));
        }
        rows.push(row);
    }
    if layout.len() > MAX {
        let more = layout.len() - MAX;
        if let Some(last) = rows.last_mut() {
            let _ = more;
            let w = last.width();
            let tag = format!("{} rows", layout.len());
            if w + tag.len() + 2 < cols {
                last.push(plain(" ".repeat(cols - w - tag.len())));
                last.push(span(tag, style::dim()));
            }
        }
    }
    (rows, (crow - start, ccol + 2), start)
}

fn menu_rows(m: &menu::List, cols: usize, spinner: &'static str, room: usize) -> Vec<Line> {
    let mut rows = Vec::new();
    if m.kind == Kind::Field {
        // what is asked for, the answer as it is typed (a key as dots), and the two keys
        let typed = match m.masked {
            true => "•".repeat(m.query.chars().count()),
            false => m.query.clone(),
        };
        for row in tuikit::provider_picker::note_rows(&m.note, cols.saturating_sub(2).max(8)) {
            rows.push(Line::new(vec![plain("  "), span(row, style::dim())]));
        }
        rows.push(Line::new(vec![
            plain("  "),
            span(typed, style::bold()),
            span("▏", Style::default()),
        ]));
        // the key is the last thing asked for
        let keys = match m.masked {
            true => "enter checks it · esc cancels",
            false => "enter goes on · esc cancels",
        };
        rows.push(Line::new(vec![plain("  "), span(keys, style::dim())]));
        return rows;
    }
    if m.loading && !m.note.is_empty() {
        // a check that is with wizard
        rows.push(Line::new(vec![
            plain("  "),
            span(spinner, Style::default()),
            span(format!(" {}", m.note), style::dim()),
        ]));
        return rows;
    }
    if !m.note.is_empty() {
        rows.push(Line::new(vec![
            plain("  "),
            span(m.note.clone(), style::bold()),
        ]));
    }
    // lists with a filter of their own show it, so what is typed is never invisible
    if matches!(
        m.kind,
        Kind::Models
            | Kind::Sessions
            | Kind::Rewind
            | Kind::Providers
            | Kind::Efforts
            | Kind::Modes
    ) && !m.query.is_empty()
    {
        rows.push(Line::new(vec![
            plain("  "),
            span(format!("{} ", m.title), style::dim()),
            span(m.query.clone(), style::bold()),
            span("▏", Style::default()),
        ]));
    }
    if m.loading && m.shown.is_empty() {
        rows.push(Line::new(vec![
            plain("  "),
            span(
                match m.kind {
                    Kind::Providers => "loading providers…",
                    Kind::Files => "searching…",
                    _ => "loading sessions…",
                },
                style::dim(),
            ),
        ]));
        return rows;
    }
    if m.kind == Kind::Slash && m.all.len() <= crate::keys::LOCAL.len() && m.shown.len() < 6 {
        // wizard's own commands are not here yet: say so rather than that nothing matches
        let mut rows_out = rows;
        let filled = !m.shown.is_empty();
        if !filled {
            rows_out.push(Line::new(vec![
                plain("  "),
                span("loading wizard's commands…", style::dim()),
            ]));
            return rows_out;
        }
        rows = rows_out;
    }
    if m.shown.is_empty() {
        let what = match m.kind {
            Kind::Files if !m.complete => "searching…",
            Kind::Files if m.cut => "nothing matches in the part that was searched",
            Kind::Files => "no file matches",
            Kind::History => "no earlier message matches",
            Kind::Sessions => "no saved sessions",
            _ => "nothing matches",
        };
        rows.push(Line::new(vec![plain("  "), span(what, style::dim())]));
        return rows;
    }
    if m.kind == Kind::Rewind {
        rows.push(Line::new(vec![
            plain("  "),
            span("rewind ", style::bold()),
            span("to before which message?", style::dim()),
        ]));
    }
    if m.kind == Kind::History {
        rows.push(Line::new(vec![
            plain("  "),
            span("history ", style::dim()),
            span(m.query.clone(), style::bold()),
            span("▏", Style::default()),
        ]));
    }
    // fewer rows than usual in a short window, so that the selected one stays on it, with
    // one kept for the count under them
    let win = m.window(room.saturating_sub(rows.len() + 1).clamp(1, menu::ROWS));
    let label_w = m.shown[win.clone()]
        .iter()
        .map(|(i, _)| text::width(&i.label))
        .max()
        .unwrap_or(0)
        .min(cols / 2);
    for idx in win.clone() {
        let (item, hits) = &m.shown[idx];
        let sel = idx == m.sel;
        let mut l = Line::new(vec![span(if sel { "▸ " } else { "  " }, Style::default())]);
        let base = if sel { style::bold() } else { Style::default() };
        for (ci, ch) in item.label.chars().enumerate() {
            let st = if hits.contains(&ci) {
                base.add_modifier(Modifier::UNDERLINED)
            } else {
                base
            };
            l.push(span(ch.to_string(), st));
        }
        let l = Line::new(l.spans).truncate(label_w + 2);
        let mut l = l.pad_to(label_w + 4);
        if !item.detail.is_empty() {
            l.push(span(item.detail.clone(), style::dim()));
        }
        rows.push(l.truncate(cols));
    }
    let total = m.shown.len().max(m.total);
    if total > win.len() {
        let mut said = format!("{}/{total}", m.sel + 1);
        if m.cut {
            said.push_str(" · too many files here to search them all");
        }
        rows.push(Line::new(vec![plain("  "), span(said, style::dim())]));
    }
    rows
}

fn footer(app: &App) -> Line {
    let cols = app.cols;
    let mut parts: Vec<text::Span> = Vec::new();
    // a setting that was picked is shown next to the one there is, until wizard has made it
    let when = if app.turn.as_ref().is_some_and(|t| !t.quiet) {
        " after this turn"
    } else {
        "…"
    };
    let said = |now: &str, what: Setting| {
        let now = if now == "default" { "" } else { now };
        match app.wanted.iter().find(|(w, _)| *w == what) {
            Some((_, to)) => format!("{now} → {}{when}", shown_model(app, to)),
            None => now.to_string(),
        }
    };
    let model = said(&answering_model(app), Setting::Model);
    let effort = said(&app.cfg.effort, Setting::Effort);
    let chat = match app.cfg.mode.as_str() {
        "genie" => "",
        m => m,
    };
    let mode = said(chat, Setting::Mode);
    for part in [model, effort] {
        if !part.is_empty() {
            parts.push(plain(part.trim_start().to_string()));
        }
    }
    if let Some(on) = app.plan_next() {
        let what = if on {
            "plan after this turn"
        } else {
            "plan until this turn ends"
        };
        parts.push(span(what, style::dim()));
    } else if app.plan {
        parts.push(span("plan", style::warn()));
    } else if !mode.is_empty() {
        parts.push(plain(mode.trim_start().to_string()));
    }
    match app.cfg.permission_mode.as_str() {
        "" => {}
        "default" => parts.push(plain("ask".to_string())),
        other => parts.push(plain(other.to_string())),
    }
    if !app.branch.is_empty() {
        parts.push(plain(format!("⎇ {}", app.branch)));
    }
    if app.usage.background_tasks > 0 {
        parts.push(span(
            format!(
                "{} shell{}",
                app.usage.background_tasks,
                if app.usage.background_tasks == 1 {
                    ""
                } else {
                    "s"
                }
            ),
            style::dim(),
        ));
    }
    if let Some(mode) = app.vim.label().filter(|_| crate::modal::active(app)) {
        let st = match crate::modal::commands(app) {
            true => style::bold(),
            false => style::dim(),
        };
        parts.insert(0, span(mode.to_lowercase(), st));
    }
    let mut l = Line::new(vec![plain("  ")]);
    for (i, p) in parts.into_iter().enumerate() {
        if i > 0 {
            l.push(span(" · ", style::dim()));
        }
        let mut p = p;
        if p.style == Style::default() {
            p.style = style::dim();
        }
        l.push(p);
    }
    // right side: a message that is passing, or the context gauge
    let rhs: Vec<text::Span> = if let Some(e) = &app.fatal {
        vec![span(
            format!(
                "wizard stopped: {}",
                text::clean(e).lines().next().unwrap_or("")
            ),
            style::err(),
        )]
    } else if app.quit_armed.is_some() {
        let again = match app.usage.background_tasks {
            0 => "ctrl+c again to quit".to_string(),
            _ => format!("{} · ctrl+c again", app.kills_on_quit()),
        };
        vec![span(again, style::warn())]
    } else if let Some((f, _)) = &app.flash {
        vec![span(f.clone(), Style::default())]
    } else if app.plan_away() {
        vec![span("waiting for your answer · End", style::warn())]
    } else if app.below > 0 {
        vec![span(
            format!("↓ {} more · End", app.below),
            Style::default(),
        )]
    } else if app.stoppable() && app.pending.is_none() {
        // the one key a running turn needs, after the one that leaves vim's INSERT
        let esc = match crate::modal::active(app) && !crate::modal::commands(app) {
            true => "esc esc to interrupt",
            false => "esc to interrupt",
        };
        let hint = if app.turn.as_ref().is_some_and(|t| t.stopping) {
            "ctrl+c again to force it".to_string()
        } else if !app.editor.is_empty() {
            // with a draft in the composer `↵` queues it too, and sends nothing now
            esc.to_string()
        } else if (app.command_running() || app.writing())
            && !(app.queue.is_empty() && app.steering.is_empty())
        {
            format!("{SEND_QUEUED} now · {esc}")
        } else if app.queue.is_empty() {
            esc.to_string()
        } else {
            format!("{SEND_QUEUED} at the next step · {esc}")
        };
        vec![span(hint, style::dim())]
    } else {
        gauge(app)
    };
    let rw: usize = rhs.iter().map(text::Span::width).sum();
    let lw = l.width();
    if lw + rw + 3 <= cols {
        l.push(plain(" ".repeat(cols - lw - rw)));
        for s in rhs {
            l.push(s);
        }
        l
    } else {
        // narrow: the message wins over the chips
        let mut short = Line::new(vec![plain("  ")]);
        for s in rhs {
            short.push(s);
        }
        if app.flash.is_some() || app.quit_armed.is_some() || app.fatal.is_some() {
            short.truncate(cols)
        } else {
            l.truncate(cols)
        }
    }
}

/// `━━━━──── 41%` when the window is known, `41k ctx` when only the size is.
fn gauge(app: &App) -> Vec<text::Span> {
    let u = &app.usage;
    if u.context_tokens == 0 {
        return Vec::new();
    }
    if let Some(pct) = (u.context_tokens * 100).checked_div(u.context_window) {
        let pct = pct.min(100) as usize;
        let filled = (pct * 8).div_ceil(100).min(8);
        let st = if pct >= 85 {
            style::warn()
        } else {
            style::dim()
        };
        vec![
            span("━".repeat(filled), st),
            span("─".repeat(8 - filled), style::dim()),
            span(format!(" {pct}%"), st),
        ]
    } else {
        vec![span(
            format!("{} ctx", feel::compact(u.context_tokens)),
            style::dim(),
        )]
    }
}

pub fn model_name(id: &str) -> String {
    id.rsplit('/').next().unwrap_or(id).to_string()
}

/// The model's name where wizard gives it one (`Opus 5.5`), and its id without the provider
/// where the name is only that.
fn shown_model(app: &App, id: &str) -> String {
    let tag = model_name(id);
    let named = app.cfg.models.iter().find(|m| m.id == id);
    match named.map(|m| m.name.trim()) {
        Some(name) if !name.is_empty() && !name.starts_with(&tag) => name.to_string(),
        _ => tag,
    }
}

/// The model in use: the one picked, or the one that took over when safeguards flagged a
/// request, and what it took over from.
fn answering_model(app: &App) -> String {
    let picked = shown_model(app, &app.cfg.model);
    let served = &app.cfg.served_by;
    if served.is_empty() {
        return picked;
    }
    // wizard names it without the provider, which is the picked model's
    let id = match app.cfg.model.rsplit_once('/') {
        Some((provider, _)) => format!("{provider}/{served}"),
        None => served.clone(),
    };
    format!("{} (fallback from {picked})", shown_model(app, &id))
}

fn permission_rows(app: &App, room: usize) -> Vec<Line> {
    let Some(p) = &app.pending else {
        return Vec::new();
    };
    let cols = app.cols;
    let req = &p.req;
    let mut rows = Vec::new();
    let qs = questions(req);
    if !qs.is_empty() && p.question >= qs.len() {
        rows.push(Line::new(vec![
            plain(" ".repeat(INDENT)),
            span("? ", style::warn()),
            span("your answers", style::bold()),
        ]));
        for (i, q) in qs.iter().enumerate() {
            let said = text::clean(&p.answer_to(i, q));
            let (said, st) = match said.is_empty() {
                true => ("not answered".to_string(), style::dim()),
                false => (said, style::bold()),
            };
            let row = Line::new(vec![
                plain(" ".repeat(INDENT + 3)),
                span(format!("{} ", i + 1), Style::default()),
                span(text::clean(&q.question).replace('\n', " "), style::dim()),
                span("  → ", style::dim()),
                span(said, st),
            ]);
            // all of it: this is what is sent
            rows.extend(text::wrap(&row, cols, INDENT + 5));
        }
        rows.push(question_hint(app, "↵ to send · a number to change one"));
        return rows;
    }
    if !qs.is_empty() {
        let q = &qs[p.question];
        let head = if q.header.is_empty() {
            "question".to_string()
        } else {
            q.header.to_lowercase()
        };
        let head = Line::new(vec![
            plain(" ".repeat(INDENT)),
            span("? ", style::warn()),
            span(text::clean(&head).replace('\n', " "), style::dim()),
            span(
                if qs.len() > 1 {
                    format!("  {}/{}", p.question + 1, qs.len())
                } else {
                    String::new()
                },
                style::dim(),
            ),
        ]);
        rows.extend(text::wrap(&head, cols, INDENT + 2));
        // a title of several lines (pi's confirm joins title and message) keeps its breaks
        for part in text::clean(&q.question).split('\n') {
            rows.extend(text::wrap(
                &Line::new(vec![
                    plain(" ".repeat(INDENT + 2)),
                    span(part, style::bold()),
                ]),
                cols,
                INDENT + 2,
            ));
        }
        for (i, (label, desc)) in q.options.iter().enumerate().take(9) {
            let on = p
                .picked
                .get(p.question)
                .and_then(|v| v.get(i))
                .copied()
                .unwrap_or(false);
            let mark = if q.multi {
                if on {
                    "● "
                } else {
                    "○ "
                }
            } else {
                ""
            };
            let lw = q
                .options
                .iter()
                .map(|o| text::width(&text::clean(&o.0)))
                .max()
                .unwrap_or(0);
            let here = i == p.sel && !p.note && !app.held();
            let mut l = Line::new(vec![
                plain(" ".repeat(INDENT + 1)),
                span(if here { "▸ " } else { "  " }, Style::default()),
                span(format!("{} ", i + 1), Style::default()),
                span(mark, Style::default()),
                span(
                    text::clean(label),
                    if here {
                        style::bold()
                    } else {
                        Style::default()
                    },
                ),
            ]);
            if !desc.is_empty() {
                // the descriptions in one column
                let pad = lw.saturating_sub(text::width(&text::clean(label)));
                l.push(span(
                    format!("{}  {}", " ".repeat(pad), text::clean(desc)),
                    style::dim(),
                ));
            }
            rows.push(l.truncate(cols));
        }
        if let Some(typed) = p.typed.get(p.question).filter(|t| !t.is_empty()) {
            let row = Line::new(vec![
                plain(" ".repeat(INDENT + 5)),
                span("● ", Style::default()),
                plain(text::clean(typed)),
            ]);
            rows.extend(text::wrap(&row, cols, INDENT + 7));
        }
        let mut keys = match () {
            _ if p.note => "↵ to keep it · esc to go back",
            _ if q.multi => "space to pick · ↵ when done · tab to type an answer",
            _ => "tab to type an answer",
        }
        .to_string();
        if qs.len() > 1 && !p.note {
            keys.push_str(" · ← →");
        }
        rows.push(question_hint(app, &keys));
        return rows;
    }
    if crate::app::is_plan_request(req) {
        // the plan itself went into the scrollback when it arrived, whole; this is the question
        let has = !crate::app::plan_text(req).is_empty();
        rows.push(Line::new(vec![
            plain(" ".repeat(INDENT)),
            span("? ", style::warn()),
            span("build this plan?", Style::default()),
            span(
                if has {
                    ""
                } else {
                    "  (wizard sent no plan text)"
                },
                style::dim(),
            ),
        ]));
        rows.extend(option_rows(p, app.held(), cols));
        rows.push(question_hint(
            app,
            if p.note {
                "↵ to send · esc to go back"
            } else {
                "tab to say what to change"
            },
        ));
        return rows;
    }
    let call = agent_core::ToolCall {
        id: req.id.clone(),
        name: req.tool.clone(),
        kind: req.kind,
        title: req.title.clone(),
        input: req.input.clone(),
        status: ToolStatus::Pending,
        diff: req.diff.clone(),
        ..Default::default()
    };
    let mut head = transcript::tool_header(&call, "?", None, 0, cols, &app.cwd);
    if let Some(g) = head.spans.get_mut(1) {
        g.style = style::warn();
    }
    rows.push(head);
    // what is being approved, all of it, when the header had to cut it
    let room = room.saturating_sub(rows.len() + answer_rows(p) + 1);
    let mut detail = Vec::new();
    if !rows[0]
        .text()
        .contains(transcript::request_text(req).trim())
    {
        detail = transcript::request_rows(req, cols);
    }
    if detail.len() > room {
        let keep = room.saturating_sub(1);
        let more = detail.len() - keep;
        detail.truncate(keep);
        detail.push(
            Line::new(vec![
                plain(" ".repeat(INDENT + 2)),
                span(
                    format!("… +{more} more rows · ctrl+o shows all of it"),
                    style::warn(),
                ),
            ])
            .truncate(cols),
        );
    }
    let room = room.saturating_sub(detail.len());
    rows.extend(detail);
    // one row of the room is for the count of what does not fit
    rows.extend(transcript::proposed_rows(
        p,
        cols,
        room.saturating_sub(1).min(16),
    ));
    rows.extend(option_rows(p, app.held(), cols));
    rows.push(question_hint(
        app,
        if p.note {
            "↵ to deny with this reason · esc to go back"
        } else {
            "tab to add a reason"
        },
    ));
    rows
}

fn answer_rows(p: &crate::app::Pending) -> usize {
    crate::app::answer_options(&p.req).len()
}

/// The numbered answers of a permission or plan prompt, the highlighted one marked.
fn option_rows(p: &crate::app::Pending, held: bool, cols: usize) -> Vec<Line> {
    crate::app::answer_options(&p.req)
        .iter()
        .enumerate()
        .map(|(i, (a, label))| {
            let here = i == p.sel && !p.note && !held;
            let st = match a {
                crate::app::Answer::Deny => Style::default(),
                _ if here => style::bold(),
                _ => Style::default(),
            };
            Line::new(vec![
                plain(" ".repeat(INDENT + 1)),
                span(if here { "▸ " } else { "  " }, Style::default()),
                span(
                    format!("{} ", i + 1),
                    if held { style::dim() } else { Style::default() },
                ),
                span(
                    label.clone(),
                    if here {
                        st.add_modifier(Modifier::BOLD)
                    } else if held {
                        style::dim()
                    } else {
                        st
                    },
                ),
            ])
            .truncate(cols)
        })
        .collect()
}

/// What the keys do for the question, or why they do nothing for it now.
fn question_hint(app: &App, keys: &str) -> Line {
    if app.held() {
        let text = "waiting for your answer · pause typing to answer";
        let row = Line::new(vec![
            plain(" ".repeat(INDENT + 2)),
            span(text, style::warn()),
        ]);
        return row.truncate(app.cols);
    }
    match app.stash {
        Some(_) => hint_row(&format!("{keys} · your message is kept"), app.cols),
        None => hint_row(keys, app.cols),
    }
}

fn hint_row(text: &str, cols: usize) -> Line {
    Line::new(vec![
        plain(" ".repeat(INDENT + 2)),
        span(text.to_string(), style::dim()),
    ])
    .truncate(cols)
}

fn rewind_rows(app: &App) -> Vec<Line> {
    let Some(r) = &app.rewind else {
        return Vec::new();
    };
    let cols = app.cols;
    let first = text::clean(r.text.lines().next().unwrap_or(""));
    let mut rows = vec![Line::new(vec![
        plain(" ".repeat(INDENT)),
        span("↶ ", Style::default()),
        span("rewind to before ", Style::default()),
        span(format!("“{first}”"), style::bold()),
    ])
    .truncate(cols)];
    let pad = || plain(" ".repeat(INDENT + 2));
    let Some(p) = &r.preview else {
        rows.push(Line::new(vec![
            pad(),
            span("asking what it would undo…", style::dim()),
        ]));
        return rows;
    };
    // every file by name: this undoes their edits, and there is no going forward again
    let mut code = Line::new(vec![pad(), span("code  ", style::bold())]);
    if !p.can_rewind_files {
        code.push(span("can't be put back", style::dim()));
    } else if p.files.is_empty() {
        code.push(span("no edits to undo", style::dim()));
    } else {
        code.push(plain(transcript::count(p.files.len(), "file", "files")));
        // a backend that does not count lines says nothing rather than +0 −0
        if p.insertions + p.deletions > 0 {
            code.push(span(format!("  +{}", p.insertions), style::ok()));
            code.push(span(format!(" −{}", p.deletions), style::err()));
        }
        code.push(plain(format!("  {}", text::clean(&p.files.join(", ")))));
    }
    rows.extend(text::wrap(&code, cols, INDENT + 8));
    if p.can_rewind_files && !p.files.is_empty() {
        let warning =
            "edits since then are undone, new files are deleted, and this can't be undone";
        let row = Line::new(vec![pad(), span(warning, style::warn())]);
        rows.extend(text::wrap(&row, cols, INDENT + 2));
    }
    if !p.note.is_empty() {
        let row = Line::new(vec![pad(), span(text::clean(&p.note), style::dim())]);
        rows.extend(text::wrap(&row, cols, INDENT + 2));
    }
    let mut keys = Line::new(vec![pad()]);
    let both = p.can_rewind_conversation && p.can_rewind_files && !p.together;
    if p.together && p.can_rewind_conversation {
        keys.push(span("↵", Style::default()));
        keys.push(span(" code and conversation · ", style::dim()));
        keys.push(span("esc", Style::default()));
        keys.push(span(" cancel", style::dim()));
        rows.push(keys.truncate(cols));
        return rows;
    }
    if both {
        keys.push(span("↵", Style::default()));
        keys.push(span(" code and conversation · ", style::dim()));
        keys.push(span("c", Style::default()));
        keys.push(span(" conversation only · ", style::dim()));
        keys.push(span("f", Style::default()));
        keys.push(span(" code only · ", style::dim()));
        if p.can_summarize {
            keys.push(span("s", Style::default()));
            keys.push(span(" summarize from here · ", style::dim()));
        }
    } else if p.can_rewind_conversation || p.can_rewind_files {
        keys.push(span("↵", Style::default()));
        keys.push(span(
            if p.can_rewind_conversation {
                " conversation · "
            } else {
                " code · "
            },
            style::dim(),
        ));
    }
    keys.push(span("esc", Style::default()));
    keys.push(span(" cancel", style::dim()));
    rows.push(keys.truncate(cols));
    rows
}

/// `/status`, from what is known here: it is there at once, a turn running or not.
fn status_panel(app: &App) -> Vec<Line> {
    let c = &app.cfg;
    let ctx = match (app.usage.context_tokens, app.usage.context_window) {
        (0, _) => String::new(),
        (used, 0) => feel::compact(used),
        (used, size) => format!("{} of {}", feel::compact(used), feel::compact(size)),
    };
    let turn = match &app.turn {
        Some(t) if !t.quiet => format!("running for {}", feel::duration(t.worked())),
        _ => "none running".into(),
    };
    let plan = if app.plan { "on" } else { "" };
    [
        ("session", app.session_id.as_str()),
        ("directory", &app.cwd.display().to_string()),
        ("branch", &app.branch),
        ("model", &c.model),
        ("effort", &c.effort),
        ("mode", &c.mode),
        ("permissions", &c.permission_mode),
        ("plan mode", plan),
        ("context", &ctx),
        ("turn", &turn),
        ("wizard", &app.version),
    ]
    .iter()
    .filter(|(_, value)| !value.is_empty())
    .map(|(name, value)| {
        Line::new(vec![
            plain(" ".repeat(INDENT)),
            span(format!("{name:<13}"), style::dim()),
            plain(text::clean(value)),
        ])
        .truncate(app.cols)
    })
    .collect()
}

fn help_rows(cols: usize) -> Vec<Line> {
    const KEYS: &[(&str, &str)] = &[
        ("↵", "send · queue while busy"),
        ("shift+↵ ctrl+j", "new line"),
        ("esc", "stop the turn · close"),
        ("esc esc", "rewind to an earlier message"),
        ("↑ ↓", "earlier messages · ↑ edits the queue"),
        ("ctrl+r", "search what you sent"),
        ("/  @  !", "commands · files · shell"),
        ("ctrl+o", "the whole session, nothing cut"),
        ("ctrl+f", "search the session"),
        ("ctrl+w k u", "cut a word · to the end · to the start"),
        ("ctrl+y", "put back what was cut · copy the last reply"),
        ("ctrl+g", "write in $EDITOR"),
        ("alt+p", "switch model"),
        ("shift+tab", "plan mode"),
        ("ctrl+c", "stop the turn · clear · quit"),
    ];
    let kw = KEYS.iter().map(|(k, _)| text::width(k)).max().unwrap_or(0);
    let mut rows = Vec::new();
    let dw = KEYS.iter().map(|(_, d)| text::width(d)).max().unwrap_or(0);
    let left = INDENT + kw + 2 + dw + 3;
    let two = cols >= 2 * left;
    let col = |(k, d): &(&str, &str)| {
        Line::new(vec![
            plain(" ".repeat(INDENT)),
            span(format!("{k:<kw$}  "), Style::default()),
            span(d.to_string(), style::dim()),
        ])
    };
    if two {
        let half = KEYS.len().div_ceil(2);
        for (i, k) in KEYS.iter().enumerate().take(half) {
            let mut l = col(k).pad_to(left);
            if let Some(r) = KEYS.get(i + half) {
                for s in col(r).spans {
                    l.push(s);
                }
            }
            rows.push(l.truncate(cols));
        }
    } else {
        rows.extend(KEYS.iter().map(|k| col(k).truncate(cols)));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_running_word_names_the_tool_not_the_flags() {
        assert_eq!(first_word("cargo test --lib"), "cargo test");
        assert_eq!(first_word("RUST_LOG=1 /usr/bin/make -j4"), "make");
        assert_eq!(first_word("ls -la"), "ls");
    }

    fn payout(landing: feel::Landing) -> Payout {
        Payout {
            ended: std::time::Instant::now(),
            seed: 1,
            landing,
            past: "Scried",
            took: Duration::from_secs(14),
            edits: 2,
            added: 12,
            removed: 3,
            unsure: false,
            runs: 3,
            failed_runs: 0,
            went_green: 0,
            tokens: 4100,
            tokens_exact: true,
            cost: None,
            ok: true,
            stop: StopReason::EndTurn,
            usage_wait: false,
            at: String::new(),
        }
    }

    #[test]
    fn the_payout_says_when_it_ended() {
        let mut p = payout(feel::Landing::Clean);
        p.at = feel::clock(15, 4);
        let l = payout_row(&p, u64::MAX, false, 100).text();
        assert_eq!(l, "  ✦ Scried for 14s · 2 edits +12 −3 · 3:04 PM");
        assert_eq!(feel::clock(0, 7), "12:07 AM");
        assert_eq!(feel::clock(12, 0), "12:00 PM");
        // a narrow window drops the clock before the word
        let l = payout_row(&p, u64::MAX, false, 38).text();
        assert_eq!(l, "  ✦ Scried for 14s · 2 edits +12 −3");
    }

    #[test]
    fn the_payout_lands_on_the_facts() {
        let p = payout(feel::Landing::Jackpot);
        let l = payout_row(&p, u64::MAX, false, 100).text();
        assert_eq!(l, "  ✦ Scried for 14s · 2 edits +12 −3");
        // the facts are true in the first frame; only the glyph moves
        let first = payout_row(&p, 0, false, 100).text();
        let landed = payout_row(&p, u64::MAX, false, 100).text();
        assert_eq!(
            first.chars().skip(3).collect::<String>(),
            landed.chars().skip(3).collect::<String>()
        );
    }

    fn composer(draft: &str) -> App {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(
            crate::termcap::Caps::from_lookup(&|_| None),
            std::env::temp_dir(),
            tx,
        );
        (app.cols, app.rows) = (40, 30);
        app.editor.set_text(draft);
        // the composer drawn from row 5, all of it shown
        let rows = app.editor.layout(38).len();
        app.composer_at = Some((5, 0, rows));
        app
    }

    #[test]
    fn a_drag_in_the_composer_selects_and_copies_it() {
        let mut app = composer("hello world");
        click(&mut app, 5, 2 + 6);
        drag(&mut app, 5, 2 + 11);
        assert_eq!(picked(&app), Some((6, 11)));
        assert_eq!(release(&mut app).as_deref(), Some("world"));
        // it stays shown after the button comes up
        assert_eq!(picked(&app), Some((6, 11)));
    }

    #[test]
    fn a_drag_past_the_composer_runs_to_its_ends() {
        let mut app = composer("one\ntwo\nthree");
        click(&mut app, 6, 2 + 1);
        drag(&mut app, 20, 0);
        assert_eq!(release(&mut app).as_deref(), Some("wo\nthree"));
        click(&mut app, 6, 2 + 1);
        drag(&mut app, 0, 0);
        assert_eq!(release(&mut app).as_deref(), Some("one\nt"));
    }

    #[test]
    fn a_click_selects_nothing() {
        let mut app = composer("hello");
        click(&mut app, 5, 2 + 3);
        assert_eq!(release(&mut app), None);
        assert!(app.composer_pick.is_none());
        assert_eq!(app.editor.cursor(), 3);
    }
}
