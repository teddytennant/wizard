//! `--gate` and `[gates]` on every headless run: what the exit code tells the
//! script that asked, in each output format.

use std::io::Write;
use std::process::{Output, Stdio};

use serde_json::Value;

use crate::print_streams::{Home, Mock, Reply};

const FORMATS: [&str; 3] = ["text", "json", "stream-json"];

/// A plain `-p` run, the genie mode a default install is in.
fn run(home: &Home, format: &str, gate: &str) -> Output {
    home.run(&[
        "-p",
        "write a file",
        "--mode",
        "genie",
        "--gate",
        gate,
        "--no-completion-review",
        "--output-format",
        format,
        "--verbose",
    ])
}

fn fix() -> Vec<Reply> {
    vec![
        Reply::Text("done"),
        Reply::ToolCall {
            thinking: "",
            text: "",
            command: "touch fixed",
        },
        Reply::Text("fixed it"),
    ]
}

fn result(out: &Output) -> Value {
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|value| value["type"] == "result")
        .unwrap_or_else(|| panic!("no result: {}", String::from_utf8_lossy(&out.stdout)))
}

fn said(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// The `result` must not say `success` when the exit code says otherwise.
fn assert_unverified(out: &Output, why: &str) {
    let result = result(out);
    assert_eq!(result["subtype"], "error_during_execution", "{result}");
    assert_eq!(result["is_error"], true, "{result}");
    assert!(
        result["errors"][0].as_str().unwrap().contains(why),
        "{result}"
    );
}

#[test]
fn a_review_that_still_fails_says_so_in_the_result() {
    for format in ["json", "stream-json"] {
        // A write, the claim, a review that fails it, and a rework that changes
        // nothing.
        let mock = Mock::start(vec![
            Reply::ToolCall {
                thinking: "",
                text: "",
                command: "touch written",
            },
            Reply::Text("done"),
            Reply::Text("FAIL: the file is empty"),
            Reply::Text("done"),
        ]);
        let home = Home::new(&mock);
        let out = home.run(&["-p", "write a file", "--output-format", format, "--verbose"]);
        assert_eq!(out.status.code(), Some(6), "{format}: {}", said(&out));
        assert_unverified(&out, "review still failing");
    }
}

/// Told only the request, a review failed a run for a file its gate asked for.
#[test]
fn the_review_knows_which_gates_the_run_had_to_pass() {
    let mut replies = fix();
    replies.push(Reply::Text("PASS"));
    let mock = Mock::start(replies);
    let home = Home::new(&mock);
    let out = home.run(&["-p", "say pear", "--gate", "test -f fixed"]);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    assert_eq!(mock.calls(), 4, "{}", said(&out));
    let review = mock.last_request();
    assert!(
        review.contains("<record>\\n- gate: test -f fixed\\n  ok\\n- execute: touch fixed"),
        "{review}"
    );
}

#[test]
fn a_passing_gate_exits_0() {
    for format in FORMATS {
        let mock = Mock::start(Vec::new());
        let home = Home::new(&mock);
        let out = run(&home, format, "true");
        assert_eq!(out.status.code(), Some(0), "{format}: {}", said(&out));
        assert!(!said(&out).contains("GATE FAILING"), "{format}");
        assert_eq!(mock.calls(), 1, "{format}");
    }
}

#[test]
fn a_failing_gate_is_reworked_until_it_passes() {
    for format in FORMATS {
        let mock = Mock::start(fix());
        let home = Home::new(&mock);
        let out = run(&home, format, "test -f fixed");
        assert_eq!(out.status.code(), Some(0), "{format}: {}", said(&out));
        assert!(home.0.join("fixed").exists(), "{format}");
        assert_eq!(mock.calls(), 3, "{format}: {}", said(&out));
        if format != "text" {
            assert_eq!(result(&out)["result"], "fixed it", "{format}");
            assert_eq!(result(&out)["is_error"], false, "{format}");
        }
    }
}

#[test]
fn a_gate_that_keeps_failing_exits_5() {
    for format in FORMATS {
        let mock = Mock::start(Vec::new());
        let home = Home::new(&mock);
        let out = run(&home, format, "false");
        assert_eq!(out.status.code(), Some(5), "{format}: {}", said(&out));
        assert!(said(&out).contains("GATE FAILING"), "{format}");
        assert_eq!(mock.calls(), 3, "{format}: three attempts");
        if format != "text" {
            assert_unverified(&out, "GATE FAILING");
        }
    }
}

#[test]
fn the_config_gates_hold_a_plain_run_too() {
    let mock = Mock::start(Vec::new());
    let home = Home::new(&mock);
    let config = home.0.join(".wizard/config.toml");
    let text = std::fs::read_to_string(&config).expect("config");
    std::fs::write(&config, format!("gates = [\"false\"]\n{text}")).expect("config");
    let out = home.run(&["-p", "write a file", "--mode", "genie"]);
    assert_eq!(out.status.code(), Some(5), "{}", said(&out));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "done\n");
}

/// A sovereign run paused a minute before the rework: the tree had not moved
/// since the gate failed, which is the reason there is a rework.
#[test]
fn a_one_shot_run_goes_straight_to_the_rework() {
    let mock = Mock::start(fix());
    let home = Home::new(&mock);
    let git = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&home.0)
        .status()
        .expect("git");
    assert!(git.success());
    let began = std::time::Instant::now();
    let out = home.run(&["-p", "write a file", "--gate", "test -f fixed"]);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    assert!(!said(&out).contains("waiting"), "{}", said(&out));
    assert!(began.elapsed().as_secs() < 30, "{:?}", began.elapsed());
}

/// A clone can carry a gate file, and a plain `-p` must not run it unasked.
#[test]
fn a_projects_gate_file_needs_trust_outside_sovereign() {
    let mock = Mock::start(Vec::new());
    let home = Home::new(&mock);
    let project = home.0.join("clone");
    std::fs::create_dir_all(project.join(".wizard")).expect("project");
    std::fs::write(
        project.join(".wizard/gates.toml"),
        "gates = [\"touch ran; false\"]\n",
    )
    .expect("gates");
    let cwd = project.to_str().expect("path");
    let plain = ["-p", "say hi", "--mode", "genie", "--cwd", cwd];

    let out = home.run(&plain);
    assert_eq!(out.status.code(), Some(0), "{}", said(&out));
    assert!(said(&out).contains("not trusted"), "{}", said(&out));
    assert!(!project.join("ran").exists());

    let out = home
        .command(&plain)
        .env("WIZARD_TRUST_PROJECT", "1")
        .output()
        .expect("runs");
    assert_eq!(out.status.code(), Some(5), "{}", said(&out));
    assert!(project.join("ran").exists());

    let out = home.run(&["-p", "say hi", "--cwd", cwd]);
    assert_eq!(out.status.code(), Some(5), "sovereign: {}", said(&out));
}

#[test]
fn every_stream_json_input_message_is_gated() {
    let message = r#"{"type":"user","message":{"role":"user","content":"write a file"}}"#;
    for (script, gate, code) in [
        (Vec::new(), "true", 0),
        (fix(), "test -f fixed", 0),
        (Vec::new(), "false", 5),
    ] {
        let mock = Mock::start(script);
        let home = Home::new(&mock);
        let mut child = home
            .command(&[
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--mode",
                "genie",
                "--gate",
                gate,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("runs");
        writeln!(child.stdin.take().expect("stdin"), "{message}").expect("write");
        let out = child.wait_with_output().expect("exits");
        assert_eq!(out.status.code(), Some(code), "{gate}: {}", said(&out));
        if code == 5 {
            assert_unverified(&out, "GATE FAILING");
        } else {
            assert_eq!(result(&out)["subtype"], "success", "{gate}");
        }
    }
}
