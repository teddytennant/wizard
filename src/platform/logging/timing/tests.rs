use super::*;

fn recorder() -> &'static Recorder {
    Box::leak(Box::new(Recorder::new()))
}

fn pause(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

fn kind<'a>(summary: &'a Summary, name: &str) -> &'a Total {
    summary
        .kinds
        .iter()
        .find(|row| row.kind == name)
        .unwrap_or_else(|| panic!("no {name} in {:?}", summary.kinds))
}

/// Move an open span's clock back, as if it had been running `age` and silent
/// for `quiet`.
fn age(recorder: &Recorder, span: &Span, age: Duration, quiet: Duration) {
    let (_, id, _) = span.0.expect("live span");
    let mut state = recorder.lock();
    let open = state.open.get_mut(&id).expect("open");
    let now = Instant::now();
    open.start = now.checked_sub(age).expect("uptime");
    open.touched = now.checked_sub(quiet).expect("uptime");
}

#[test]
fn the_path_adds_up_to_the_wall_and_the_innermost_span_wins() {
    let recorder = recorder();
    let turn = recorder.open(Kind::Turn, "", false);
    pause(20);
    let tool = recorder.open(Kind::Tool, "execute", false);
    pause(40);
    tool.end(true);
    pause(10);
    turn.end(true);
    let summary = recorder.summary(Some(0));

    let path: u64 = summary.kinds.iter().map(|row| row.path_us).sum();
    let total = path + summary.unaccounted_us;
    assert!(
        total.abs_diff(summary.wall_us) <= 2,
        "{total} vs {}",
        summary.wall_us
    );
    let (turn, tool) = (kind(&summary, "turn"), kind(&summary, "tool"));
    assert!(tool.path_us >= 40_000 && tool.path_us == tool.busy_us);
    assert!(turn.busy_us >= 70_000, "busy counts the whole turn");
    assert!(
        turn.path_us >= 30_000 && turn.path_us + tool.busy_us <= turn.busy_us + 1_000,
        "path keeps only the loop's own time"
    );
    assert_eq!(
        summary.slowest[0].detail, "execute",
        "containers are not slow spots"
    );
}

#[test]
fn failed_dropped_and_repeated_work_is_reported_as_waste() {
    let recorder = recorder();
    let call = |hash: u64, ok: bool| {
        let span = recorder.open(Kind::Tool, "execute", false);
        span.identity(hash);
        span.end(ok);
    };
    call(1, true);
    call(1, false);
    call(2, true);
    drop(recorder.open(Kind::FirstByte, "", false));
    recorder.lock().reasked += 1;
    let summary = recorder.summary(Some(0));

    assert_eq!(summary.repeats.len(), 1);
    assert_eq!(
        summary.repeats[0].count, 1,
        "the first call is not a repeat"
    );
    let tool = kind(&summary, "tool");
    assert_eq!((tool.count, tool.failed), (3, 1));
    assert_eq!(
        kind(&summary, "model.first_byte").failed,
        1,
        "a dropped request failed"
    );
    let report = render(&summary);
    assert!(report.contains("1 tool call(s) repeated"), "{report}");
    assert!(
        report.contains("1 model request phase(s) did not complete"),
        "{report}"
    );
    assert!(
        report.contains("1 completion(s) arrived unusable"),
        "{report}"
    );
}

#[test]
fn a_stall_is_silence_past_the_limit_not_a_long_span() {
    let recorder = recorder();
    // Streaming for ten minutes with chunks arriving is not a stall.
    let busy = recorder.open(Kind::Stream, "", false);
    age(
        recorder,
        &busy,
        Duration::from_secs(600),
        Duration::from_secs(1),
    );
    // Waiting 90 seconds for response headers is.
    let silent = recorder.open(Kind::FirstByte, "", false);
    age(
        recorder,
        &silent,
        Duration::from_secs(90),
        Duration::from_secs(90),
    );
    let summary = recorder.summary(None);
    assert_eq!(summary.stalled.len(), 1, "{:?}", summary.stalled);
    assert_eq!(summary.stalled[0].kind, "model.first_byte");
    assert_eq!(summary.open.len(), 2);

    let report = render(&summary);
    assert!(report.contains("did not finish"), "{report}");
    assert!(
        report.contains("still running, 90.0s without progress"),
        "{report}"
    );

    // Once it ends it stays on the list.
    silent.end(false);
    busy.end(true);
    let summary = recorder.summary(Some(1));
    assert_eq!(summary.stalled.len(), 1);
    assert!(
        summary.stalled[0].outcome.starts_with("failed, 90"),
        "{:?}",
        summary.stalled
    );
    assert!(summary.open.is_empty());
}

#[test]
fn a_scope_ends_as_done_and_a_span_as_dropped() {
    let recorder = recorder();
    let mut boot = recorder.open(Kind::Startup, "health", true);
    boot.advance(Kind::Startup, "probe");
    drop(boot);
    drop(recorder.open(Kind::Tool, "read_file", false));
    let summary = recorder.summary(Some(0));
    let failed = |detail: &str| {
        let row = summary
            .details
            .iter()
            .find(|row| row.detail == detail)
            .expect(detail);
        row.failed
    };
    assert_eq!(
        (failed("health"), failed("probe"), failed("read_file")),
        (0, 0, 1)
    );
}

#[test]
fn a_detail_is_a_short_name_and_never_content() {
    let text =
        clean("cat ~/.ssh/id_rsa && echo sk-ant-0123456789abcdefghijklmnopqrstuvwxyz0123456789");
    assert_eq!(text.chars().count(), DETAIL_CHARS);
    assert!(!text.contains([' ', '/', '~', '&']), "{text}");
    assert_eq!(
        clean("mcp__github__create_issue"),
        "mcp__github__create_issue"
    );
}

#[test]
fn load_finds_the_newest_summary_or_says_how_to_make_one() {
    let dir = tempfile::tempdir().expect("tempdir");
    let err = load(dir.path(), None).expect_err("nothing yet").to_string();
    assert!(err.contains("--timing"), "{err}");

    let old = dir.path().join("a.timing.json");
    let new = dir.path().join("b.timing.json");
    std::fs::write(&old, r#"{"pid":1}"#).expect("write");
    pause(20);
    std::fs::write(&new, r#"{"pid":2,"exit":0}"#).expect("write");
    assert_eq!(load(dir.path(), None).expect("newest").1.pid, 2);
    let by_log = load(dir.path(), Some(&dir.path().join("a.jsonl"))).expect("by log");
    assert_eq!((by_log.0, by_log.1.pid), (old, 1));
}
