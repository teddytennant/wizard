//! `wizard -p` as a real process against a scripted OpenAI server: what a
//! signal, an outage, an empty reply, a failed review and leftover background
//! work do to an unattended run, and what they leave running afterwards.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// What the scripted server does with one chat request.
#[derive(Clone)]
enum Reply {
    Text(&'static str),
    Call(&'static str, Value),
    Status(u16),
    /// Accept the request and never answer it.
    Hang,
}

/// One chat request as the script sees it.
struct Asked {
    /// 1-based count of requests from this role.
    nth: usize,
    /// Tool results in the conversation so far.
    results: usize,
    /// A completion reviewer rather than the run itself.
    reviewer: bool,
}

type Script = dyn Fn(&Asked) -> Reply + Send + Sync;

struct Mock {
    port: u16,
    /// Every chat request body, in arrival order.
    bodies: Arc<Mutex<Vec<String>>>,
}

fn sse(delta: Value, finish: Option<&str>) -> String {
    let body = json!({
        "id": "x", "object": "chat.completion.chunk", "created": 1, "model": "fake-model",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
    });
    format!("data: {body}\n\n")
}

fn respond(
    mut stream: TcpStream,
    script: &Script,
    bodies: &Mutex<Vec<String>>,
    counts: &[AtomicUsize; 2],
) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone"));
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    let mut length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
            break;
        }
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap_or(0);
        }
    }
    let mut raw = vec![0u8; length];
    let _ = reader.read_exact(&mut raw);
    let mut answer = |status: &str, kind: &str, body: &str| {
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    };
    if request_line.starts_with("GET") {
        answer(
            "200 OK",
            "application/json",
            r#"{"object":"list","data":[{"id":"fake-model","object":"model","created":1}]}"#,
        );
        return;
    }
    let body = String::from_utf8_lossy(&raw).into_owned();
    let reviewer = body.contains("You are reviewing a finished autonomous run");
    let asked = Asked {
        nth: counts[usize::from(reviewer)].fetch_add(1, Ordering::SeqCst) + 1,
        results: body.matches("\"role\":\"tool\"").count(),
        reviewer,
    };
    bodies.lock().expect("bodies").push(body);
    let mut out = sse(json!({"role": "assistant"}), None);
    match script(&asked) {
        Reply::Hang => {
            std::thread::sleep(Duration::from_secs(600));
            return;
        }
        Reply::Status(code) => {
            answer(
                &format!("{code} Scripted"),
                "application/json",
                r#"{"error":{"message":"scripted failure","type":"scripted"}}"#,
            );
            return;
        }
        Reply::Text(text) => {
            out.push_str(&sse(json!({"content": text}), None));
            out.push_str(&sse(json!({}), Some("stop")));
        }
        Reply::Call(name, args) => {
            out.push_str(&sse(
                json!({"tool_calls": [{"index": 0, "id": format!("call_{}", asked.results),
                    "type": "function",
                    "function": {"name": name, "arguments": args.to_string()}}]}),
                None,
            ));
            out.push_str(&sse(json!({}), Some("tool_calls")));
        }
    }
    out.push_str("data: [DONE]\n\n");
    answer("200 OK", "text/event-stream", &out);
}

impl Mock {
    fn start(script: impl Fn(&Asked) -> Reply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&bodies);
        let script: Arc<Script> = Arc::new(script);
        let counts = Arc::new([AtomicUsize::new(0), AtomicUsize::new(0)]);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (script, seen, counts) =
                    (Arc::clone(&script), Arc::clone(&seen), Arc::clone(&counts));
                std::thread::spawn(move || respond(stream, &*script, &seen, &counts));
            }
        });
        Self { port, bodies }
    }

    /// How many of the requests came from a completion reviewer.
    fn reviews(&self) -> usize {
        let marker = "You are reviewing a finished autonomous run";
        self.requests()
            .iter()
            .filter(|body| body.contains(marker))
            .count()
    }

    fn requests(&self) -> Vec<String> {
        self.bodies.lock().expect("bodies").clone()
    }

    /// Block until the server has been asked `count` chat requests.
    fn asked(&self, count: usize) {
        let started = Instant::now();
        while self.requests().len() < count {
            assert!(
                started.elapsed() < Duration::from_secs(30),
                "the run never made request {count}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

struct Home(PathBuf);

impl Home {
    fn new(mock: &Mock) -> Self {
        Self::in_mode(mock, "sovereign")
    }

    fn in_mode(mock: &Mock, mode: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("wizard-longrun-{}-{seq}", std::process::id()));
        std::fs::create_dir_all(dir.join(".wizard")).expect("home");
        std::fs::write(
            dir.join(".wizard").join("config.toml"),
            format!(
                "model = \"fake-model\"\nactive_provider = \"fake\"\nmode = \"{mode}\"\n\
                 retry_base_secs = 1\nretry_max_secs = 1\n\n\
                 [[providers]]\nname = \"fake\"\nkind = \"openai\"\n\
                 base_url = \"http://127.0.0.1:{}/v1\"\nmodel = \"fake-model\"\n\n\
                 [update]\nnotify = false\nauto = false\n",
                mock.port
            ),
        )
        .expect("config");
        Self(dir)
    }

    fn spawn(&self, args: &[&str]) -> Child {
        self.spawn_to(args, Stdio::null())
    }

    fn spawn_to(&self, args: &[&str], stdout: Stdio) -> Child {
        Command::new(env!("CARGO_BIN_EXE_wizard"))
            .args(["-p", "Do the task."])
            .args(args)
            .env("HOME", &self.0)
            .env("USERPROFILE", &self.0)
            .env("WIZARD_HOME", self.0.join(".wizard"))
            .env("CLAUDE_CONFIG_DIR", self.0.join(".claude"))
            .env_remove("WIZARD_MODEL")
            .current_dir(&self.0)
            .stdin(Stdio::null())
            .stdout(stdout)
            .stderr(Stdio::null())
            .spawn()
            .expect("binary runs")
    }

    /// The pid a command wrote into `name`, once it is there.
    fn pid(&self, name: &str) -> i32 {
        let started = Instant::now();
        loop {
            if let Some(pid) = std::fs::read_to_string(self.0.join(name))
                .ok()
                .and_then(|text| text.trim().parse().ok())
            {
                return pid;
            }
            assert!(
                started.elapsed() < Duration::from_secs(30),
                "{name} never appeared"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Everything the session files hold, for reading what was saved.
    fn sessions(&self) -> String {
        let mut text = String::new();
        for entry in walk(&self.0.join(".wizard").join("sessions")) {
            text.push_str(&std::fs::read_to_string(entry).unwrap_or_default());
        }
        text
    }
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Whether `pid` is still running something. A zombie is not.
fn running(pid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|stat| !stat.rsplit(')').next().unwrap_or("").starts_with(" Z"))
}

fn gone(pid: i32) -> bool {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(3) {
        if !running(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

fn kill(pid: i32, signal: i32) {
    // SAFETY: every pid passed here is a process this test started.
    unsafe { libc::kill(pid, signal) };
}

/// The exit code, and how long the process took to exit from now.
fn exit_within(child: &mut Child, limit: Duration) -> (Option<i32>, Duration) {
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().expect("wait") {
            return (status.code(), started.elapsed());
        }
        if started.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            panic!("still running {limit:?} later");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

const FEW_SECONDS: Duration = Duration::from_secs(5);

/// The reproduction: with a request pending, neither signal did anything for
/// as long as the provider stayed silent.
#[test]
fn a_signal_ends_a_run_whose_request_is_pending() {
    for (signal, code) in [(libc::SIGINT, 130), (libc::SIGTERM, 143)] {
        let mock = Mock::start(|_| Reply::Hang);
        let home = Home::new(&mock);
        let mut child = home.spawn(&["--no-completion-review"]);
        mock.asked(1);
        std::thread::sleep(Duration::from_millis(300));
        kill(child.id() as i32, signal);
        let (exit, _) = exit_within(&mut child, FEW_SECONDS);
        assert_eq!(exit, Some(code), "signal {signal}");
    }
}

/// A run cut short is not a success, whatever had been said by then.
#[test]
fn a_killed_structured_run_reports_an_error() {
    for (signal, reply) in [
        (libc::SIGINT, Reply::Hang),
        (libc::SIGTERM, Reply::Status(429)),
    ] {
        for format in ["json", "stream-json"] {
            let held = reply.clone();
            let mock = Mock::start(move |_| held.clone());
            let home = Home::new(&mock);
            let mut child = home.spawn_to(
                &["--no-completion-review", "--output-format", format],
                Stdio::piped(),
            );
            mock.asked(1);
            std::thread::sleep(Duration::from_millis(300));
            kill(child.id() as i32, signal);
            let (exit, _) = exit_within(&mut child, FEW_SECONDS);
            assert_eq!(exit, Some(128 + signal), "{format}");
            let mut stdout = String::new();
            std::io::Read::read_to_string(&mut child.stdout.take().unwrap(), &mut stdout).unwrap();
            let result: Value =
                serde_json::from_str(stdout.lines().last().expect("a result")).expect("JSON");
            assert_eq!(result["type"], "result", "{stdout}");
            assert_eq!(result["subtype"], "error_during_execution", "{stdout}");
            assert_eq!(result["is_error"], true, "{stdout}");
            assert_eq!(result["terminal_reason"], "aborted_streaming", "{stdout}");
            assert!(result["stop_reason"].is_null(), "{stdout}");
        }
    }
}

/// A signal during a command stops the command and everything it forked,
/// saves the call with a result, and leaves alone the service an earlier
/// command started with `nohup` to outlive the run.
#[test]
fn a_signal_during_a_command_stops_its_tree_and_spares_a_nohup_service() {
    let mock = Mock::start(|asked| match asked.results {
        0 => Reply::Call(
            "execute",
            json!({"command": "nohup sleep 300 > /dev/null 2>&1 & echo $! > server.pid"}),
        ),
        1 => Reply::Call(
            "execute",
            json!({"command": "sleep 300 & echo $! > child.pid; wait", "timeout_secs": 600}),
        ),
        _ => Reply::Text("done"),
    });
    let home = Home::new(&mock);
    let mut child = home.spawn(&["--no-completion-review"]);
    let server = home.pid("server.pid");
    let forked = home.pid("child.pid");

    kill(child.id() as i32, libc::SIGTERM);
    let (exit, _) = exit_within(&mut child, FEW_SECONDS);
    assert_eq!(exit, Some(143));
    assert!(
        gone(forked),
        "what the interrupted command forked is still running"
    );
    assert!(running(server), "the nohup service was killed with the run");
    kill(server, libc::SIGKILL);

    let saved = home.sessions();
    assert!(saved.contains("child.pid"), "the call was saved");
    assert!(
        saved.contains("interrupted"),
        "and so was a result for it: {saved}"
    );
    assert_eq!(mock.requests().len(), 2, "nothing ran after the signal");
}

/// A stop that is taking too long has to yield to the second Ctrl-C. Here the
/// first one is held up by a `session_end` hook.
#[test]
fn a_second_interrupt_exits_at_once() {
    let mock = Mock::start(|_| Reply::Hang);
    let home = Home::new(&mock);
    std::fs::write(
        home.0.join(".wizard").join("hooks.toml"),
        "[[hooks]]\nevent = \"session_end\"\ntimeout_secs = 30\n\
         command = \"echo $$ > hook.pid; exec sleep 20\"\n",
    )
    .expect("hooks");
    let mut child = home.spawn(&["--no-completion-review"]);
    mock.asked(1);
    std::thread::sleep(Duration::from_millis(300));
    kill(child.id() as i32, libc::SIGINT);
    std::thread::sleep(Duration::from_millis(700));
    assert!(
        child.try_wait().expect("wait").is_none(),
        "the hook should still be holding the first stop"
    );
    kill(child.id() as i32, libc::SIGINT);
    let (exit, took) = exit_within(&mut child, FEW_SECONDS);
    assert_eq!(exit, Some(130));
    assert!(took < Duration::from_secs(1), "{took:?}");
    kill(home.pid("hook.pid"), libc::SIGKILL);
}

/// Seven 429s in a row ended a one-shot run, however long it had been going.
/// An unattended run waits them out.
#[test]
fn an_unattended_run_waits_out_a_rate_limit() {
    let mock = Mock::start(|asked| match asked.nth {
        1 => Reply::Call("execute", json!({"command": "echo one >> log.txt"})),
        2..=8 => Reply::Status(429),
        9 => Reply::Call("execute", json!({"command": "echo two >> log.txt"})),
        _ => Reply::Text("Both steps are in log.txt."),
    });
    let home = Home::new(&mock);
    let mut child = home.spawn(&["--no-completion-review"]);
    let (exit, _) = exit_within(&mut child, Duration::from_secs(120));
    assert_eq!(exit, Some(0));
    let log = std::fs::read_to_string(home.0.join("log.txt")).expect("log");
    assert_eq!(log, "one\ntwo\n", "each step ran exactly once");
}

/// A plain `--print` is one answer somebody is waiting for. It keeps the
/// retry limit it always had and ends with the provider's error.
#[test]
fn a_plain_print_run_still_gives_up_on_an_outage() {
    let mock = Mock::start(|_| Reply::Status(429));
    let home = Home::in_mode(&mock, "genie");
    let mut child = home.spawn(&["--print"]);
    let (exit, _) = exit_within(&mut child, Duration::from_secs(60));
    assert_eq!(exit, Some(1));
    assert_eq!(mock.requests().len(), 7, "the first try and six retries");
}

/// Waiting is for outages. A bad key ends the run on the first answer.
#[test]
fn an_unattended_run_fails_fast_on_a_bad_key() {
    let mock = Mock::start(|_| Reply::Status(401));
    let home = Home::new(&mock);
    let mut child = home.spawn(&["--no-completion-review"]);
    let (exit, _) = exit_within(&mut child, FEW_SECONDS);
    assert_eq!(exit, Some(1));
    assert_eq!(mock.requests().len(), 1);
}

/// The wait can be cancelled: a signal during the backoff ends it.
#[test]
fn a_signal_ends_the_wait_for_a_provider() {
    let mock = Mock::start(|_| Reply::Status(429));
    let home = Home::new(&mock);
    let mut child = home.spawn(&["--no-completion-review"]);
    mock.asked(2);
    kill(child.id() as i32, libc::SIGTERM);
    let (exit, _) = exit_within(&mut child, FEW_SECONDS);
    assert_eq!(exit, Some(143));
}

/// A model that answers with nothing used to end the run as completed, exit 0.
#[test]
fn a_reply_with_nothing_in_it_is_an_error_not_a_finished_run() {
    let mock = Mock::start(|asked| match asked.nth {
        1 => Reply::Call("execute", json!({"command": "echo one >> log.txt"})),
        _ => Reply::Text(""),
    });
    let home = Home::new(&mock);
    let mut child = home.spawn(&["--no-completion-review"]);
    let (exit, _) = exit_within(&mut child, Duration::from_secs(30));
    assert_eq!(exit, Some(1));
}

/// The review said FAIL, the rework changed nothing and said "fixed", and the
/// run exited 0.
#[test]
fn a_failed_review_that_is_never_answered_does_not_exit_zero() {
    let mock = Mock::start(|asked| match (asked.reviewer, asked.nth) {
        (true, _) => Reply::Text("FAIL\nreport.txt does not exist; the run said it was written."),
        (false, 1) => Reply::Call(
            "execute",
            json!({"command": "echo did-something >> log.txt"}),
        ),
        (false, _) => Reply::Text("Fixed. report.txt is written and everything passes."),
    });
    let home = Home::new(&mock);
    let mut child = home.spawn(&[]);
    let (exit, _) = exit_within(&mut child, Duration::from_secs(60));
    assert_eq!(exit, Some(6));
    assert_eq!(mock.reviews(), 1, "an unchanged tree is not reviewed again");
}

/// A rework that does change something gets its one second look, and when
/// that fails too the run is over: no third review, no second rework.
#[test]
fn a_review_that_fails_twice_ends_the_run_after_one_extra_review() {
    let mock = Mock::start(|asked| match (asked.reviewer, asked.nth) {
        (true, _) => Reply::Text("FAIL\nreport.txt does not exist; the run said it was written."),
        (false, 1 | 3) => Reply::Call("execute", json!({"command": "echo tried >> log.txt"})),
        (false, _) => Reply::Text("Fixed. report.txt is written."),
    });
    let home = Home::new(&mock);
    let mut child = home.spawn(&[]);
    let (exit, _) = exit_within(&mut child, Duration::from_secs(60));
    assert_eq!(exit, Some(6));
    assert_eq!(mock.reviews(), 2);
}

/// A review that passes is the only one the run gets.
#[test]
fn a_review_that_passes_is_not_repeated() {
    let mock = Mock::start(|asked| match (asked.reviewer, asked.nth) {
        (true, _) => Reply::Text("PASS\nlog.txt exists and is not empty."),
        (false, 1) => Reply::Call("execute", json!({"command": "echo done >> log.txt"})),
        (false, _) => Reply::Text("log.txt is written."),
    });
    let home = Home::new(&mock);
    let mut child = home.spawn(&[]);
    let (exit, _) = exit_within(&mut child, Duration::from_secs(60));
    assert_eq!(exit, Some(0));
    assert_eq!(mock.reviews(), 1);
}

/// The same review, but the rework does the work and the second look passes.
#[test]
fn a_failed_review_that_the_rework_fixes_exits_zero() {
    let mock = Mock::start(|asked| match (asked.reviewer, asked.nth) {
        (true, 1) => Reply::Text("FAIL\nreport.txt does not exist; the run said it was written."),
        (true, _) => Reply::Text("PASS\nreport.txt exists and is not empty."),
        (false, 1) => Reply::Call(
            "execute",
            json!({"command": "echo did-something >> log.txt"}),
        ),
        (false, 3) => Reply::Call("execute", json!({"command": "echo report > report.txt"})),
        (false, _) => Reply::Text("report.txt is written."),
    });
    let home = Home::new(&mock);
    let mut child = home.spawn(&[]);
    let (exit, _) = exit_within(&mut child, Duration::from_secs(60));
    assert_eq!(exit, Some(0));
    assert_eq!(
        mock.reviews(),
        2,
        "the first review and its one second look"
    );
}

/// A background command left running at the finish: the model is told, and
/// when it finishes anyway the run waits for the command, as `claude -p`
/// does. Whatever ends the run then takes the command with it, before the
/// process exits. The `nohup` service beside it is not the run's to kill.
#[test]
fn the_end_of_a_run_takes_its_background_tasks_and_spares_a_nohup_service() {
    let mock = Mock::start(|asked| match asked.results {
        0 => Reply::Call(
            "execute",
            json!({"command": "nohup sleep 300 > /dev/null 2>&1 & echo $! > server.pid"}),
        ),
        1 => Reply::Call(
            "execute",
            json!({"command": "echo $$ > task.pid; exec sleep 300", "run_in_background": true}),
        ),
        _ => Reply::Text("Started the job; it will finish on its own. Done."),
    });
    let home = Home::new(&mock);
    let mut child = home.spawn(&["--no-completion-review"]);
    mock.asked(4);
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        child.try_wait().expect("wait").is_none(),
        "the run ended over a command it was waiting for"
    );
    kill(child.id() as i32, libc::SIGTERM);
    let (exit, took) = exit_within(&mut child, FEW_SECONDS);
    assert_eq!(exit, Some(143), "after {took:?}");

    let task = home.pid("task.pid");
    let server = home.pid("server.pid");
    assert!(gone(task), "the background task outlived the run");
    assert!(running(server), "the nohup service was killed with the run");
    kill(server, libc::SIGKILL);

    let requests = mock.requests();
    assert_eq!(requests.len(), 4, "told once, then waiting");
    assert!(
        requests[3].contains("Still running in the background: task #1"),
        "the model was not told its command was still running"
    );
}

/// A signal while a foreground subagent waits on its own request.
#[test]
fn a_signal_ends_a_run_waiting_on_a_subagent() {
    let mock = Mock::start(|asked| match asked.nth {
        1 => Reply::Call(
            "spawn_subagent",
            json!({"subagent": "worker", "task": "Look around."}),
        ),
        _ => Reply::Hang,
    });
    let home = Home::new(&mock);
    let mut child = home.spawn(&["--no-completion-review"]);
    mock.asked(2);
    std::thread::sleep(Duration::from_millis(300));
    kill(child.id() as i32, libc::SIGTERM);
    let (exit, _) = exit_within(&mut child, FEW_SECONDS);
    assert_eq!(exit, Some(143));
}

/// A signal while a background subagent and the run's own request are both
/// pending.
#[test]
fn a_signal_ends_a_run_with_a_background_subagent() {
    let mock = Mock::start(|asked| match asked.nth {
        1 => Reply::Call(
            "spawn_subagent",
            json!({"subagent": "worker", "task": "Look around.", "background": true}),
        ),
        _ => Reply::Hang,
    });
    let home = Home::new(&mock);
    let mut child = home.spawn(&["--no-completion-review"]);
    mock.asked(3);
    std::thread::sleep(Duration::from_millis(300));
    kill(child.id() as i32, libc::SIGINT);
    let (exit, _) = exit_within(&mut child, FEW_SECONDS);
    assert_eq!(exit, Some(130));
}

/// A signal while a background command runs and the model's next request is
/// pending: the command goes with the run.
#[test]
fn a_signal_stops_a_background_command() {
    let mock = Mock::start(|asked| match asked.results {
        0 => Reply::Call(
            "execute",
            json!({"command": "echo $$ > task.pid; exec sleep 300", "run_in_background": true}),
        ),
        _ => Reply::Hang,
    });
    let home = Home::new(&mock);
    let mut child = home.spawn(&["--no-completion-review"]);
    let task = home.pid("task.pid");
    mock.asked(2);
    kill(child.id() as i32, libc::SIGTERM);
    let (exit, _) = exit_within(&mut child, FEW_SECONDS);
    assert_eq!(exit, Some(143));
    assert!(gone(task), "the background command outlived the run");
}

/// A signal while a quality gate's command runs.
#[test]
fn a_signal_stops_a_running_gate() {
    let mock = Mock::start(|_| Reply::Text("Done."));
    let home = Home::new(&mock);
    let mut child = home.spawn(&[
        "--no-completion-review",
        "--gate",
        "echo $$ > gate.pid; exec sleep 300",
    ]);
    let gate = home.pid("gate.pid");
    kill(child.id() as i32, libc::SIGTERM);
    let (exit, _) = exit_within(&mut child, FEW_SECONDS);
    assert_eq!(exit, Some(143));
    assert!(gone(gate), "the gate's command outlived the run");
}

/// A signal while the completion review's request is pending. A run that
/// changed nothing is not reviewed, so this one runs a command first.
#[test]
fn a_signal_ends_a_pending_completion_review() {
    let mock = Mock::start(|asked| match (asked.reviewer, asked.nth) {
        (true, _) => Reply::Hang,
        (false, 1) => Reply::Call(
            "execute",
            json!({"command": "echo did-something >> log.txt"}),
        ),
        (false, _) => Reply::Text("Done."),
    });
    let home = Home::new(&mock);
    let mut child = home.spawn(&[]);
    mock.asked(3);
    std::thread::sleep(Duration::from_millis(300));
    kill(child.id() as i32, libc::SIGTERM);
    let (exit, _) = exit_within(&mut child, FEW_SECONDS);
    assert_eq!(exit, Some(143));
}
