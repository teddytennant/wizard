//! Subagent runs as the rows every look draws: who is running, what it is doing, for how
//! long, and how it ended. One place for the wording, so the looks only pick a spot and a color.

use crate::Subagent;

/// How long a finished run keeps its row.
const SHOW_ENDED_SECS: u64 = 6;
/// Rows a look gives up at most. More runs than that share the last one.
const MAX_ROWS: usize = 3;

/// The rows to show at `now` (Unix seconds), each at most `width` characters. Empty when
/// nothing runs and nothing has just finished.
pub fn rows(runs: &[Subagent], now: u64, width: usize) -> Vec<String> {
    let shown: Vec<&Subagent> = runs
        .iter()
        .filter(|run| run.ended.is_none_or(|at| at + SHOW_ENDED_SECS > now))
        .collect();
    let mut rows: Vec<String> = shown.iter().map(|run| row(run, now)).collect();
    if rows.len() > MAX_ROWS {
        let more = rows.len() - (MAX_ROWS - 1);
        rows.truncate(MAX_ROWS - 1);
        rows.push(format!("and {more} more subagents"));
    }
    rows.into_iter().map(|row| clip(&row, width)).collect()
}

/// Whether [`rows`] can change by itself as time passes, so a look has to keep redrawing.
pub fn live(runs: &[Subagent], now: u64) -> bool {
    runs.iter()
        .any(|run| run.ended.is_none_or(|at| at + SHOW_ENDED_SECS > now))
}

/// What happened between two lists, one line per run that started or ended, for a look
/// with no place for live rows: it says these in its transcript.
pub fn changes(before: &[Subagent], after: &[Subagent]) -> Vec<String> {
    let mut lines = Vec::new();
    for run in after {
        let was = before.iter().find(|old| old.id == run.id);
        match (was, run.ended) {
            (None, None) => lines.push(format!("{} started", name(run))),
            (Some(old), Some(at)) if old.ended.is_none() => lines.push(row(run, at)),
            (None, Some(at)) => lines.push(row(run, at)),
            _ => {}
        }
    }
    lines
}

fn name(run: &Subagent) -> String {
    match run.background {
        true => format!("{} (background)", run.name),
        false => run.name.clone(),
    }
}

fn row(run: &Subagent, now: u64) -> String {
    let secs = run.ended.unwrap_or(now).saturating_sub(run.started);
    let clock = format!("{}:{:02}", secs / 60, secs % 60);
    let name = name(run);
    match (&run.ended, &run.failed) {
        (None, _) => format!("{name} · {} · {clock}", run.activity),
        (Some(_), None) => format!("{name} · done in {clock}"),
        (Some(_), Some(why)) => {
            let why = why.lines().next().unwrap_or_default();
            format!("{name} · failed after {clock}: {why}")
        }
    }
}

fn clip(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(width.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// What a look says about a message sent while a turn runs: first that it waits, then that
/// the agent has read it.
pub fn steer_note(text: &str, read: bool) -> String {
    match read {
        false => "Queued. The agent reads it at its next step.".to_string(),
        true => format!("Read: {}", text.lines().next().unwrap_or_default()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(name: &str, activity: &str, started: u64) -> Subagent {
        Subagent {
            name: name.into(),
            activity: activity.into(),
            started,
            ..Default::default()
        }
    }

    #[test]
    fn a_running_row_names_the_run_its_work_and_its_time() {
        let runs = [
            run("worker", "execute: cargo test", 100),
            Subagent {
                background: true,
                ..run("reviewer", "thinking", 30)
            },
        ];
        assert_eq!(
            rows(&runs, 107, 80),
            [
                "worker · execute: cargo test · 0:07",
                "reviewer (background) · thinking · 1:17"
            ]
        );
        assert!(live(&runs, 107));
    }

    #[test]
    fn a_finished_row_says_how_it_ended_then_goes() {
        let done = [Subagent {
            ended: Some(110),
            ..run("worker", "thinking", 100)
        }];
        let failed = Subagent {
            ended: Some(103),
            failed: Some("401 Unauthorized\nbody".into()),
            ..run("worker", "thinking", 100)
        };
        assert_eq!(rows(&done, 111, 80), ["worker · done in 0:10"]);
        assert_eq!(
            rows(&[failed], 104, 80),
            ["worker · failed after 0:03: 401 Unauthorized"]
        );
        assert!(rows(&done, 110 + SHOW_ENDED_SECS, 80).is_empty());
        assert!(!live(&done, 110 + SHOW_ENDED_SECS));
    }

    #[test]
    fn many_runs_share_the_last_row_and_long_rows_are_cut() {
        let runs: Vec<Subagent> = (0..5).map(|i| run("worker", "thinking", i)).collect();
        let got = rows(&runs, 10, 80);
        assert_eq!(got.len(), MAX_ROWS);
        assert_eq!(got[2], "and 3 more subagents");
        assert_eq!(rows(&runs[..1], 10, 12), ["worker · th…"]);
    }

    #[test]
    fn changes_say_each_start_and_each_end_once() {
        let a = Subagent {
            id: 1,
            ..run("worker", "thinking", 100)
        };
        let b = Subagent {
            id: 2,
            background: true,
            ..run("reviewer", "thinking", 100)
        };
        let both = [a.clone(), b.clone()];
        assert_eq!(
            changes(&[], &both),
            ["worker started", "reviewer (background) started"]
        );
        assert!(
            changes(&both, &both).is_empty(),
            "a repeated list says nothing"
        );
        let ended = [
            a,
            Subagent {
                ended: Some(105),
                failed: Some("killed".into()),
                ..b
            },
        ];
        assert_eq!(
            changes(&both, &ended),
            ["reviewer (background) · failed after 0:05: killed"]
        );
        assert!(changes(&ended, &ended).is_empty());
    }

    #[test]
    fn a_steer_is_queued_then_read() {
        assert!(steer_note("fix it\nnow", false).starts_with("Queued"));
        assert_eq!(steer_note("fix it\nnow", true), "Read: fix it");
    }
}
