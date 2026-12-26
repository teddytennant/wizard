//! `wizard -p --harness FILE`: a lab harness run natively against a fake
//! OpenAI-compatible server, then read back by `wizard lab`.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// One reply of the fake model: what it says, or the commands it runs.
#[derive(Clone)]
enum Turn {
    Says(&'static str),
    Calls(Vec<(&'static str, Value)>),
}

fn run(command: impl Into<String>) -> (&'static str, Value) {
    ("bash", json!({"command": command.into()}))
}

/// Request bodies, in order of arrival.
type Seen = Arc<Mutex<Vec<Value>>>;

/// Reply n of the script answers request n. An empty script answers 401.
fn server(script: Vec<Turn>) -> (String, Seen) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback");
    let url = format!("http://{}/v1", listener.local_addr().expect("addr"));
    let seen = Seen::default();
    let recorded = Arc::clone(&seen);
    std::thread::spawn(move || {
        for mut stream in listener.incoming().map_while(Result::ok) {
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let (mut first, mut length) = (String::new(), 0);
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if first.is_empty() {
                    first.clone_from(&line);
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0; length];
            let _ = reader.read_exact(&mut body);
            if first.contains("/models ") {
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-length: 11\r\nconnection: close\r\n\r\n{{\"data\":[]}}"
                );
                continue;
            }
            if !first.contains("/chat/completions") {
                let _ = write!(
                    stream,
                    "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                );
                continue;
            }
            let n = {
                let mut seen = recorded.lock().expect("seen");
                seen.push(serde_json::from_slice(&body).expect("a JSON body"));
                seen.len() - 1
            };
            if script.is_empty() {
                let _ = write!(
                    stream,
                    "HTTP/1.1 401 Unauthorized\r\ncontent-length: 7\r\nconnection: close\r\n\r\nbad key"
                );
                continue;
            }
            let (delta, finish) = match script.get(n).cloned().unwrap_or(Turn::Says("done")) {
                Turn::Says(words) => (json!({"content": words}), "stop"),
                Turn::Calls(calls) => {
                    let calls: Vec<Value> = calls
                        .iter()
                        .enumerate()
                        .map(|(i, (name, args))| {
                            json!({"index": i, "id": format!("c{n}_{i}"), "type": "function",
                                   "function": {"name": name, "arguments": args.to_string()}})
                        })
                        .collect();
                    (json!({"tool_calls": calls}), "tool_calls")
                }
            };
            let first = json!({"choices": [{"index": 0, "delta": delta}]});
            let last = json!({
                "choices": [{"index": 0, "delta": {}, "finish_reason": finish}],
                "usage": {"prompt_tokens": 1000, "completion_tokens": 10},
            });
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n\
                 data: {first}\n\ndata: {last}\n\ndata: [DONE]\n\n"
            );
        }
    });
    (url, seen)
}

struct Home(tempfile::TempDir);

impl Home {
    fn new(url: &str, harness: Value) -> Self {
        let home = tempfile::tempdir().expect("temp home");
        std::fs::create_dir_all(home.path().join(".wizard")).expect("dir");
        std::fs::create_dir_all(home.path().join("work")).expect("dir");
        let config = format!(
            "active_provider = \"fake\"\n[[providers]]\nname = \"fake\"\nkind = \"openai\"\n\
             base_url = \"{url}\"\nmodel = \"claude-sonnet-5\"\napi_key_env = \"FAKE_KEY\"\n"
        );
        std::fs::write(home.path().join(".wizard/config.toml"), config).expect("config");
        std::fs::write(home.path().join("h.json"), harness.to_string()).expect("harness");
        Self(home)
    }

    fn path(&self) -> &Path {
        self.0.path()
    }

    fn wizard(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_wizard"));
        command
            .env("HOME", self.path())
            .env("USERPROFILE", self.path())
            .env("WIZARD_HOME", self.path().join(".wizard"))
            .env("FAKE_KEY", "k")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("WIZARD_LAB_SRC")
            .env_remove("LAB_HOME")
            .env_remove("LAB_RUN")
            .env_remove("LAB_DEPTH")
            .current_dir(self.path().join("work"))
            .stdin(Stdio::null())
            .args(args);
        command
    }

    fn print(&self, extra: &[&str]) -> Output {
        let mut args = vec!["-p", "--harness", "../h.json"];
        args.extend(extra);
        args.push("do the task");
        self.wizard(&args).output().expect("wizard")
    }

    fn file(&self, path: &str) -> String {
        std::fs::read_to_string(self.path().join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    fn log(&self, id: &str) -> Vec<Value> {
        self.file(&format!(".wizard/lab/runs/{id}/log.jsonl"))
            .lines()
            .map(|line| serde_json::from_str(line).expect("an event"))
            .collect()
    }

    fn lab(&self, args: &[&str]) -> String {
        let out = self
            .wizard(&[&["lab"], args].concat())
            .output()
            .expect("lab");
        assert!(out.status.success(), "{}", text(&out.stderr));
        text(&out.stdout)
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn has_python() -> bool {
    Command::new("python3")
        .args(["-c", "import sys; sys.exit(sys.version_info < (3, 11))"])
        .status()
        .is_ok_and(|status| status.success())
}

fn results(log: &[Value]) -> Vec<(&str, Option<i64>)> {
    log.iter()
        .filter(|e| e["kind"] == "result")
        .map(|e| (e["text"].as_str().unwrap(), e["exit"].as_i64()))
        .collect()
}

fn alive(pid: &str) -> bool {
    // A killed process stays listed until something reaps it.
    std::fs::read_to_string(format!("/proc/{}/stat", pid.trim()))
        .is_ok_and(|stat| !stat.contains(") Z "))
}

#[test]
fn a_run_does_what_box_py_does_and_lab_reads_it() {
    let (url, seen) = server(vec![
        Turn::Calls(vec![
            run("echo out; echo err >&2; exit 3"),
            ("edit", json!({"path": "note", "old": "", "new": "one\n"})),
            ("edit", json!({"path": "note", "old": "two", "new": "2"})),
            run("seq 1000"),
            run("kill -TERM $$"),
            run("true"),
        ]),
        Turn::Calls(vec![
            // What `&` leaves runs between commands; a timeout takes the group.
            run("sleep 300 >/dev/null & echo $! > server"),
            (
                "bash",
                json!({"command": "sleep 300 & echo $! > child; wait", "timeout": 1}),
            ),
        ]),
        Turn::Calls(vec![run(
            "kill -0 $(cat server) && echo up; kill -0 $(cat child) 2>/dev/null || echo gone",
        )]),
        // `lab try` wants a long time limit before it looks at the run.
        Turn::Calls(vec![(
            "bash",
            json!({"command": "lab try -n 2 --check true 2>&1; lab forget 1", "timeout": 600}),
        )]),
        Turn::Says("first answer"),
        Turn::Says("checked, all good"),
    ]);
    let home = Home::new(
        &url,
        json!({"tools": ["bash", "edit"], "output": 600, "finish": "Sure?"}),
    );
    let out = home.print(&[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "checked, all good\n");
    assert_eq!(text(&out.stderr), "");
    assert_eq!(seen.lock().unwrap().len(), 6);

    let log = home.log("r1");
    let got = results(&log);
    assert_eq!(got[0], ("out\nerr\n[exit 3]", Some(3)));
    assert_eq!(got[1], ("Created note.", Some(0)));
    assert!(
        got[2]
            .0
            .starts_with("note was not changed: `old` appears 0 times")
    );
    let cut = got[3].0;
    assert!(cut.starts_with("1\n2\n"), "{cut}");
    assert!(
        cut.contains("\n[cut here: this is 4k bytes long, all of it in "),
        "{cut}"
    );
    assert!(cut.ends_with("999\n1000"), "{cut}");
    assert_eq!(got[4], ("[exit 143]", Some(143)));
    assert!(
        got[5].0.starts_with("[no output]\n\n[step 1, context 1k"),
        "{}",
        got[5].0
    );
    assert!(
        got[7]
            .0
            .starts_with("[killed after 1s; pass a longer timeout"),
        "{}",
        got[7].0
    );
    assert!(
        got[8].0.starts_with("up\ngone\n\n[step 3, "),
        "{}",
        got[8].0
    );
    if has_python() {
        assert!(
            got[9]
                .0
                .contains("can't be forked: run by `wizard -p --harness`"),
            "{}",
            got[9].0
        );
        // `lab forget` from inside the run reached it.
        let forgot = log
            .iter()
            .find(|e| e["kind"] == "rewrite")
            .expect("a rewrite");
        assert_eq!(forgot["why"], "forget");
    }

    // What `&` started dies with the run.
    let server = home.file("work/server");
    let start = Instant::now();
    while alive(&server) {
        assert!(start.elapsed() < Duration::from_secs(5), "left running");
        std::thread::sleep(Duration::from_millis(20));
    }

    let head: Value = serde_json::from_str(&home.file(".wizard/lab/runs/r1/head.json")).unwrap();
    assert_eq!(head["private"], false);
    assert_eq!(head["snapshots"], false);
    assert!(head["why_plain"].as_str().unwrap().contains("--harness"));
    assert_eq!(log.last().unwrap()["status"], "done");

    if has_python() {
        let replay = home.lab(&["replay", "r1"]);
        assert_eq!(replay, "6 requests, every one the same as it was sent\n");
        assert!(home.lab(&["ls"]).contains("r1  done"));
        let show = home.lab(&["show", "r1"]);
        assert!(show.contains("$ seq 1000"), "{show}");
        assert!(show.contains("checked, all good"), "{show}");
    }
}

#[test]
fn limits_and_provider_errors_have_their_exit_codes() {
    let script = || vec![Turn::Calls(vec![run("true")]); 9];
    for (harness, flags, status) in [
        (json!({}), &["--max-turns", "1"][..], "out of steps"),
        (json!({"steps": 2}), &[][..], "out of steps"),
        (
            json!({}),
            &["--max-budget-usd", "0.000001"][..],
            "out of money",
        ),
    ] {
        let (url, _) = server(script());
        let home = Home::new(&url, harness);
        let out = home.print(&[flags, &["--output-format", "json"]].concat());
        assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
        let result: Value = serde_json::from_slice(&out.stdout).expect("one JSON object");
        assert_eq!(result["lab_status"], status);
        assert_eq!(result["is_error"], true);
        let subtype = if status == "out of money" {
            "error_max_budget_usd"
        } else {
            "error_max_turns"
        };
        assert_eq!(result["subtype"], subtype);
        assert_eq!(result["session_id"], "r1");
        assert_eq!(home.log("r1").last().unwrap()["status"], status);
    }

    let (url, _) = server(Vec::new());
    let home = Home::new(&url, json!({}));
    let out = home.print(&[]);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        text(&out.stderr).contains("claude-sonnet-5"),
        "{}",
        text(&out.stderr)
    );
    let log = home.log("r1");
    assert_eq!(log.last().unwrap()["status"], "model error");
    assert!(log.last().unwrap()["why"].as_str().unwrap().contains("401"));
}

#[test]
fn stream_json_shows_each_call() {
    let (url, _) = server(vec![Turn::Calls(vec![run("echo hi")]), Turn::Says("done")]);
    let home = Home::new(&url, json!({"meter": false}));
    let out = home.print(&["--output-format", "stream-json"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let lines: Vec<Value> = text(&out.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).expect("a JSON line"))
        .collect();
    let kinds: Vec<&str> = lines.iter().filter_map(|l| l["type"].as_str()).collect();
    assert_eq!(
        kinds,
        ["system", "assistant", "user", "assistant", "result"]
    );
    assert_eq!(lines[2]["message"]["content"][0]["content"], "hi");
    assert_eq!(lines[4]["result"], "done");
}

#[test]
fn permission_rules_hold() {
    let calls = || {
        vec![
            Turn::Calls(vec![run("touch made; rm -f kept"), run("touch fine")]),
            Turn::Says("done"),
        ]
    };
    let (url, _) = server(calls());
    let home = Home::new(&url, json!({"meter": false}));
    let out = home.print(&["--disallowedTools=Bash(rm:*)"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let log = home.log("r1");
    let results = results(&log);
    assert!(
        results[0].0.starts_with("Not run: Permission to use Bash"),
        "{results:?}"
    );
    assert_eq!(results[1], ("[no output]", Some(0)));

    let (url, _) = server(calls());
    let home = Home::new(&url, json!({"meter": false}));
    let out = home.print(&["--disallowedTools=Bash(rm:*)", "--output-format", "json"]);
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    let refused = result["permission_denials"].as_array().unwrap();
    assert_eq!(refused.len(), 1, "{result}");
    assert_eq!(
        refused[0]["tool_input"]["command"],
        "touch made; rm -f kept"
    );
}

#[test]
fn a_time_limit_ends_the_command_it_falls_in() {
    let (url, _) = server(vec![Turn::Calls(vec![run("sleep 41")]), Turn::Says("done")]);
    let home = Home::new(&url, json!({}));
    let began = std::time::Instant::now();
    let out = home.print(&["--max-hours", "0.0006"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    assert!(began.elapsed().as_secs() < 20);
    assert_eq!(home.log("r1").last().unwrap()["status"], "out of time");
}

/// It is told where what a job prints from then on goes, and can read it there.
#[test]
#[cfg(target_os = "linux")]
fn what_a_background_job_prints_is_kept() {
    let (url, _) = server(vec![
        Turn::Calls(vec![run(
            "(echo ready; sleep 2; echo served; exec sleep 300) & sleep 1",
        )]),
        Turn::Calls(vec![run(
            "sleep 3; cat ../.wizard/lab/runs/r1/tmp/lab/*.txt",
        )]),
        Turn::Says("done"),
    ]);
    let home = Home::new(&url, json!({}));
    let out = home.print(&[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let log = home.log("r1");
    let results = results(&log);
    assert!(
        results[0]
            .0
            .starts_with("ready\n[still running in the background; what it prints goes to "),
        "{results:?}"
    );
    assert!(results[1].0.starts_with("ready\nserved"), "{results:?}");
}

/// `rm -rf /tmp/*` is what a tidy model does last.
#[test]
#[cfg(target_os = "linux")]
fn a_run_that_deletes_its_output_goes_on() {
    let scratch = "../.wizard/lab/runs/r1/tmp/lab";
    let long = "x".repeat(200_000);
    let (url, _) = server(vec![
        Turn::Calls(vec![run(format!("rm -rf {scratch}; seq 30000"))]),
        Turn::Calls(vec![run(format!("wc -l < {scratch}/1.1.txt"))]),
        Turn::Calls(vec![run(format!("rm -rf {scratch}; touch {scratch}"))]),
        Turn::Calls(vec![run(format!("rm {scratch}; echo mended"))]),
        Turn::Calls(vec![run(format!(
            "cat > big <<'E'\n{long}\nE\necho $0 $#; exit 3"
        ))]),
        Turn::Calls(vec![run("rm -r ../work; echo bye")]),
        Turn::Calls(vec![run("mkdir work; echo again")]),
        Turn::Says("done"),
    ]);
    let home = Home::new(&url, json!({}));
    let out = home.print(&[]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let log = home.log("r1");
    let results = results(&log);
    assert!(results[0].0.contains("lab/1.1.txt]"), "{:?}", results[0]);
    let starts = |at: usize, with: &str| {
        assert!(results[at].0.starts_with(with), "{at}: {:?}", results[at]);
    };
    starts(1, "30000");
    starts(3, "mended");
    starts(4, "bash 0\n[exit 3]");
    starts(5, "bye");
    assert!(
        results[6].0.contains(" is gone, so this ran in "),
        "{results:?}"
    );
    assert!(results[6].0.contains("again"), "{results:?}");
}

/// Git tells a hook which repository it is of, and a run started from one may be of another.
#[test]
fn commands_are_not_told_of_the_repository_of_a_git_hook() {
    let (url, _) = server(vec![
        Turn::Calls(vec![run("env | grep -c ^GIT_DIR=")]),
        Turn::Says("done"),
    ]);
    let home = Home::new(&url, json!({}));
    let out = home
        .wizard(&["-p", "--harness", "../h.json", "go"])
        .env("GIT_DIR", "/nowhere/.git")
        .output()
        .expect("wizard runs");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let log = home.log("r1");
    assert!(results(&log)[0].0.starts_with('0'), "{log:?}");
}

#[test]
fn a_bad_harness_or_flag_is_refused_before_a_run_is_made() {
    let (url, seen) = server(vec![Turn::Says("never")]);
    for (harness, flags, said) in [
        (
            json!({"colour": 1}),
            &[][..],
            "unknown harness key 'colour'",
        ),
        (json!([]), &[][..], "should be a JSON object"),
        (
            json!({}),
            &["--system-prompt", "x"][..],
            "does not support --system-prompt",
        ),
        (
            json!({"output": 10}),
            &[][..],
            "'output' should be at least 100",
        ),
    ] {
        let home = Home::new(&url, harness);
        let out = home.print(flags);
        assert_eq!(out.status.code(), Some(2));
        assert!(text(&out.stderr).contains(said), "{}", text(&out.stderr));
        assert!(!home.path().join(".wizard/lab/runs").exists());
    }
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn lab_stop_and_an_interrupt_end_a_command_under_way() {
    for signal in [false, true] {
        let (url, _) = server(vec![Turn::Calls(vec![run("echo $$ > pid; sleep 300")])]);
        let home = Home::new(&url, json!({}));
        let child = home
            .wizard(&["-p", "--harness", "../h.json", "do the task"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn");
        let start = Instant::now();
        let pid = loop {
            let pid = std::fs::read_to_string(home.path().join("work/pid")).unwrap_or_default();
            if pid.ends_with('\n') {
                break pid;
            }
            assert!(start.elapsed() < Duration::from_secs(30), "never started");
            std::thread::sleep(Duration::from_millis(20));
        };
        if signal {
            let status = Command::new("kill")
                .args(["-INT", &child.id().to_string()])
                .status()
                .unwrap();
            assert!(status.success());
        } else {
            std::fs::write(home.path().join(".wizard/lab/runs/r1/stop"), "").unwrap();
        }
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
        assert!(!alive(&pid));
        assert_eq!(home.log("r1").last().unwrap()["status"], "stopped");
    }
}

#[test]
fn what_is_said_during_a_command_is_answered_after_it() {
    let (url, seen) = server(vec![
        Turn::Calls(vec![run("until [ -e go ]; do sleep 0.02; done")]),
        Turn::Says("done, and heard"),
    ]);
    let home = Home::new(&url, json!({}));
    let child = home
        .wizard(&["-p", "--harness", "../h.json", "do the task"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    let folder = home.path().join(".wizard/lab/runs/r1");
    let start = Instant::now();
    while !std::fs::read_to_string(folder.join("log.jsonl"))
        .unwrap_or_default()
        .contains("\"reply\"")
    {
        assert!(start.elapsed() < Duration::from_secs(30), "never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    let inbox = folder.join("inbox");
    std::fs::create_dir_all(&inbox).unwrap();
    let said = json!({"kind": "user", "text": "and look at b too"});
    std::fs::write(inbox.join("1.json.new"), said.to_string()).unwrap();
    std::fs::rename(inbox.join("1.json.new"), inbox.join("1.json")).unwrap();
    std::fs::write(home.path().join("work/go"), "").unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let kinds: Vec<_> = home
        .log("r1")
        .iter()
        .filter(|e| e["kind"] == "user" || e["kind"] == "result")
        .map(|e| e["kind"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(kinds, ["user", "result", "user"]);
    assert_eq!(std::fs::read_dir(&inbox).unwrap().count(), 0);
    assert!(
        seen.lock().unwrap()[1]
            .to_string()
            .contains("look at b too")
    );
}

/// A second copy of the file doesn't fit on the disk, and the file must not be
/// cut short to make room for one.
#[test]
fn an_edit_on_a_full_disk_leaves_the_file_as_it_was() {
    let mounted = Command::new("unshare").args(["-Urm", "true"]).status();
    if !mounted.is_ok_and(|status| status.success()) {
        eprintln!("skipped: no user namespaces here");
        return;
    }
    let old = "\n7\n";
    let new = format!("\n7{}\n", "x".repeat(9000));
    for (tool, args, extra) in [
        (
            "edit",
            json!({"path": "f", "old": old, "new": new}),
            &["--harness", "../h.json"][..],
        ),
        (
            "edit_file",
            json!({"path": "f", "old_string": old, "new_string": new}),
            &[],
        ),
    ] {
        let (url, seen) = server(vec![Turn::Calls(vec![(tool, args)]), Turn::Says("done")]);
        let home = Home::new(&url, json!({"tools": ["bash", "edit"]}));
        let script = "mount -t tmpfs -o size=1m none . && cd \"$PWD\" && seq 99999 > f && cp f ../before \
                      && { head -c 2000000 /dev/zero > fill 2> /dev/null; \"$@\"; cp f ../after; }";
        let mut wizard = home.wizard(&[]);
        let mut command = Command::new("unshare");
        command.args([
            "-Urm",
            "bash",
            "-c",
            script,
            "bash",
            env!("CARGO_BIN_EXE_wizard"),
            "-p",
        ]);
        command.args(extra).arg("do the task");
        for (key, value) in wizard.stdin(Stdio::null()).get_envs() {
            match value {
                Some(value) => command.env(key, value),
                None => command.env_remove(key),
            };
        }
        let out = command
            .current_dir(home.path().join("work"))
            .stdin(Stdio::null())
            .output()
            .expect("wizard");
        assert_eq!(
            home.file("after"),
            home.file("before"),
            "{tool}: {}",
            text(&out.stderr)
        );
        let told = json!(*seen.lock().expect("seen")).to_string();
        assert!(
            told.contains("No space left"),
            "{tool}: {told}\n{}",
            text(&out.stderr)
        );
    }
}
