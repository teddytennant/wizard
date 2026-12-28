//! Subagent runs as the rows every look draws above its composer: who is running, what it is
//! doing, for how long, and how it ended. One place for the wording, so a look only picks a
//! spot and a color: it keeps the newest [`Event::Subagents`](crate::Event) and paints
//! [`lines`] of it, one per row.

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

/// [`rows`] by the wall clock, which is what wizard stamps a run with.
pub fn lines(runs: &[Subagent], width: usize) -> Vec<String> {
    rows(runs, now(), width)
}

/// Unix seconds.
pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// Two runs for a look's tests to draw: a worker 65 seconds into a command, and a background
/// reviewer that has just failed. Their rows are [`SAMPLE_ROWS`], but for the worker's seconds.
pub fn sample() -> Vec<Subagent> {
    let now = now();
    let run = |name: &str, activity: &str, ago: u64| Subagent {
        name: name.into(),
        activity: activity.into(),
        started: now - ago,
        ..Default::default()
    };
    vec![
        run("worker", "execute: cargo test", 65),
        Subagent {
            background: true,
            ended: Some(now),
            failed: Some("401 Unauthorized".into()),
            ..run("reviewer", "thinking", 3)
        },
    ]
}

pub const SAMPLE_ROWS: [&str; 2] = [
    "worker · execute: cargo test · 1:0",
    "reviewer (background) · failed after 0:03: 401 Unauthorized",
];

/// Whether [`rows`] can change by itself as time passes, so a look has to keep redrawing.
pub fn live(runs: &[Subagent], now: u64) -> bool {
    runs.iter()
        .any(|run| run.ended.is_none_or(|at| at + SHOW_ENDED_SECS > now))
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
            match why {
                // the user's stop, which is not a failure
                "cancelled" | "stopped" => format!("{name} · stopped after {clock}"),
                _ => format!("{name} · failed after {clock}: {why}"),
            }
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
    fn a_stopped_run_did_not_fail() {
        for why in ["cancelled", "stopped"] {
            let stopped = Subagent {
                ended: Some(103),
                failed: Some(why.into()),
                ..run("worker", "thinking", 100)
            };
            assert_eq!(rows(&[stopped], 104, 80), ["worker · stopped after 0:03"]);
        }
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
    fn a_steer_is_queued_then_read() {
        assert!(steer_note("fix it\nnow", false).starts_with("Queued"));
        assert_eq!(steer_note("fix it\nnow", true), "Read: fix it");
    }
}
