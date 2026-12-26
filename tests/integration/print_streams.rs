//! `wizard -p` text output, byte for byte: stdout is the answer and nothing
//! else, stderr is the progress, and a failed or retried stream neither
//! loses nor repeats text.
//!
//! The mock plays one scripted reply per model request (past the end of the
//! script every request gets `done`, which is what a completion review gets).
//! Retry waits are configured to zero so a failing stream does not sleep.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

#[derive(Clone)]
pub(crate) enum Reply {
    /// A plain answer.
    Text(&'static str),
    /// Reasoning, then text, then a call to `execute`.
    ToolCall {
        thinking: &'static str,
        text: &'static str,
        command: &'static str,
    },
    /// Partial text, a cut JSON line and a line that is not JSON, then a
    /// clean end of stream with no finish marker.
    Malformed(&'static str),
    /// Partial text, then the connection drops.
    Cut(&'static str),
    /// An HTTP error with a JSON body.
    Status(u16),
    /// Nothing at all, for a minute.
    Hang,
}

pub(crate) struct Mock {
    pub(crate) port: u16,
    requests: Arc<Mutex<Vec<Value>>>,
}

fn sse(delta: Value, finish: Option<&str>) -> String {
    let body = json!({
        "id": "x", "object": "chat.completion.chunk", "created": 1, "model": "fake-model",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
    });
    format!("data: {body}\n\n")
}

const USAGE_AND_DONE: &str = "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\
    \"model\":\"fake-model\",\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":10,\
    \"total_tokens\":110}}\n\ndata: [DONE]\n\n";

fn respond(mut stream: TcpStream, script: &[Reply], next: &AtomicUsize, log: &Mutex<Vec<Value>>) {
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
    let mut body = vec![0u8; length];
    let _ = reader.read_exact(&mut body);
    if request_line.starts_with("GET") {
        let json = r#"{"object":"list","data":[{"id":"fake-model","object":"model","created":1}]}"#;
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
            json.len()
        );
        return;
    }
    log.lock()
        .unwrap()
        .push(serde_json::from_slice(&body).unwrap_or(Value::Null));
    let reply = script
        .get(next.fetch_add(1, Ordering::SeqCst))
        .cloned()
        .unwrap_or(Reply::Text("done"));
    let (status, payload, cut) = match reply {
        Reply::Hang => return std::thread::sleep(std::time::Duration::from_secs(60)),
        Reply::Status(code) => (
            code,
            r#"{"error":{"message":"scripted failure","type":"server_error"}}"#.to_string(),
            false,
        ),
        Reply::Text(text) => (
            200,
            format!(
                "{}{}{}{USAGE_AND_DONE}",
                sse(json!({"role": "assistant"}), None),
                sse(json!({"content": text}), None),
                sse(json!({}), Some("stop")),
            ),
            false,
        ),
        Reply::ToolCall {
            thinking,
            text,
            command,
        } => {
            let arguments = json!({ "command": command }).to_string();
            (
                200,
                format!(
                    "{}{}{}{}{}{USAGE_AND_DONE}",
                    sse(json!({"role": "assistant"}), None),
                    sse(json!({"reasoning_content": thinking}), None),
                    sse(json!({"content": text}), None),
                    sse(
                        json!({"tool_calls": [{"index": 0, "id": "call_1", "type": "function",
                            "function": {"name": "execute", "arguments": arguments}}]}),
                        None
                    ),
                    sse(json!({}), Some("tool_calls")),
                ),
                false,
            )
        }
        Reply::Malformed(text) => (
            200,
            format!(
                "{}{}data: {{\"id\":\"x\",\"choices\":[{{\"index\":0,\"delta\":{{\"conte\n\n\
                 data: }}}}}}not json at all{{{{{{\n\n",
                sse(json!({"role": "assistant"}), None),
                sse(json!({"content": text}), None),
            ),
            false,
        ),
        Reply::Cut(text) => (
            200,
            format!(
                "{}{}",
                sse(json!({"role": "assistant"}), None),
                sse(json!({"content": text}), None),
            ),
            true,
        ),
    };
    let content_type = if status == 200 {
        "text/event-stream"
    } else {
        "application/json"
    };
    // A cut stream promises more bytes than it sends, then hangs up.
    let promised = payload.len() + if cut { 4096 } else { 0 };
    let _ = write!(
        stream,
        "HTTP/1.1 {status} X\r\nContent-Type: {content_type}\r\nContent-Length: {promised}\r\nConnection: close\r\n\r\n{payload}"
    );
}

impl Mock {
    pub(crate) fn start(script: Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&requests);
        let script = Arc::new(script);
        let next = Arc::new(AtomicUsize::new(0));
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (script, next, log) =
                    (Arc::clone(&script), Arc::clone(&next), Arc::clone(&log));
                std::thread::spawn(move || respond(stream, &script, &next, &log));
            }
        });
        Self { port, requests }
    }

    /// How many model requests have come in.
    pub(crate) fn calls(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    /// The body of the last one.
    pub(crate) fn last_request(&self) -> String {
        self.requests.lock().unwrap().last().unwrap().to_string()
    }
}

pub(crate) struct Home(pub(crate) PathBuf);

impl Home {
    pub(crate) fn new(mock: &Mock) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("wizard-print-{}-{seq}", std::process::id()));
        std::fs::create_dir_all(dir.join(".wizard")).expect("home");
        std::fs::write(
            dir.join(".wizard").join("config.toml"),
            format!(
                "model = \"fake-model\"\nactive_provider = \"fake\"\nmode = \"sovereign\"\n\
                 retry_base_secs = 0\nretry_max_secs = 0\n\n\
                 [[providers]]\nname = \"fake\"\nkind = \"openai\"\n\
                 base_url = \"http://127.0.0.1:{}/v1\"\nmodel = \"fake-model\"\n\n\
                 [update]\nnotify = false\nauto = false\n",
                mock.port
            ),
        )
        .expect("config");
        Self(dir)
    }

    pub(crate) fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_wizard"));
        command
            .args(args)
            .env("HOME", &self.0)
            .env("USERPROFILE", &self.0)
            .env("WIZARD_HOME", self.0.join(".wizard"))
            .env("CLAUDE_CONFIG_DIR", self.0.join(".claude"))
            .env_remove("WIZARD_MODEL")
            .env_remove("WIZARD_TRUST_PROJECT")
            .env_remove("NO_COLOR")
            .current_dir(&self.0);
        command
    }

    pub(crate) fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("binary runs")
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn banner(mock: &Mock, task: &str) -> String {
    format!(
        "wizard sovereign — model fake-model @ http://127.0.0.1:{}/v1 — task: {task}\n",
        mock.port
    )
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).expect("utf-8")
}

#[test]
fn a_plain_answer_is_all_stdout_holds() {
    let mock = Mock::start(vec![Reply::Text("hello there")]);
    let home = Home::new(&mock);
    let out = home.run(&["-p", "say hi"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(text(&out.stdout), "hello there\n");
    assert_eq!(
        text(&out.stderr),
        format!(
            "{}[finished: 100 prompt + 10 completion tokens]\n",
            banner(&mock, "say hi")
        )
    );
}

/// The other tests run sovereign, which nobody watches and so shows its
/// progress. A plain run is one answer for whoever is waiting, and
/// `claude -p` and `pi -p` leave stderr empty for it.
#[test]
fn a_plain_run_is_quiet_on_stderr_unless_verbose() {
    let mock = Mock::start(vec![
        Reply::ToolCall {
            thinking: "hmm, a shell",
            text: "Let me look around.",
            command: "echo hi",
        },
        Reply::Text("the final answer"),
    ]);
    let home = Home::new(&mock);
    let out = home.run(&["-p", "say bash", "--mode", "genie"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(text(&out.stdout), "the final answer\n");
    assert_eq!(text(&out.stderr), "");

    let mock = Mock::start(vec![Reply::Status(401)]);
    let home = Home::new(&mock);
    let out = home.run(&["-p", "say hi", "--mode", "genie"]);
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(err.contains("scripted failure"), "errors still show: {err}");
    assert!(!err.contains("— model"), "{err}");

    let mock = Mock::start(vec![Reply::Text("hello there")]);
    let home = Home::new(&mock);
    let out = home.run(&["-p", "say hi", "--mode", "genie", "--verbose"]);
    let err = text(&out.stderr);
    assert!(err.contains("— model fake-model"), "{err}");
    assert!(err.contains("[finished"), "{err}");
}

#[test]
fn text_said_before_a_tool_call_is_progress_not_the_answer() {
    let mock = Mock::start(vec![
        Reply::ToolCall {
            thinking: "hmm, a shell",
            text: "Let me look around.",
            command: "echo hi",
        },
        Reply::Text("the final answer"),
    ]);
    let home = Home::new(&mock);
    let out = home.run(&["-p", "say bash"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(text(&out.stdout), "the final answer\n");
    assert_eq!(
        text(&out.stderr),
        format!(
            "{}hmm, a shell\nLet me look around.\n→ execute {{\"command\":\"echo hi\"}}\n← execute [ok]\n\
             [finished: 200 prompt + 20 completion tokens]\n",
            banner(&mock, "say bash")
        ),
        "no ANSI codes off a terminal, and the reasoning is on stderr"
    );
}

#[test]
fn a_failed_call_leaves_stdout_empty_and_says_why_on_stderr() {
    let mock = Mock::start(vec![Reply::Status(401)]);
    let home = Home::new(&mock);
    let out = home.run(&["-p", "say hi"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(text(&out.stdout), "");
    let err = text(&out.stderr);
    assert!(err.starts_with(&banner(&mock, "say hi")), "{err}");
    assert!(err.contains("scripted failure"), "{err}");
}

/// One failure, one line that says it, in words: not the turn's copy and then
/// the process's, and not the response body as JSON.
#[test]
fn a_failed_call_is_said_once_and_closes_the_structured_output() {
    let mock = Mock::start(vec![Reply::Status(401)]);
    let home = Home::new(&mock);
    let out = home.run(&["-p", "say hi"]);
    let err = text(&out.stderr);
    assert_eq!(err.matches("scripted failure").count(), 1, "{err}");
    assert!(!err.contains('{'), "no raw JSON: {err}");
    assert!(!err.contains("chat completion"), "{err}");

    for format in ["json", "stream-json"] {
        let mock = Mock::start(vec![Reply::Status(401)]);
        let home = Home::new(&mock);
        let out = home.run(&["-p", "say hi", "--output-format", format, "--verbose"]);
        assert_eq!(out.status.code(), Some(1), "{format}");
        let stdout = text(&out.stdout);
        let result: Value =
            serde_json::from_str(stdout.lines().last().expect("a result")).expect("JSON");
        assert_eq!(result["type"], "result", "{format}: {stdout}");
        assert_eq!(result["is_error"], true, "{format}: {stdout}");
        assert_eq!(result["subtype"], "error_during_execution", "{format}");
        assert!(
            result["result"]
                .as_str()
                .is_some_and(|said| said.contains("scripted failure")),
            "{format}: {stdout}"
        );
    }
}

/// A server that refuses every request, the model list included.
fn refuses_the_key() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut head = [0; 4096];
            let _ = stream.read(&mut head);
            let body = r#"{"error":{"message":"that key was revoked"}}"#;
            let _ = write!(
                stream,
                "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    port
}

/// The run dies before there is a session, and the script still gets its
/// `result`.
#[test]
fn a_run_that_cannot_start_still_writes_a_result() {
    // Bound and dropped, so nothing listens on it.
    let closed = TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("a port")
        .port();
    let refused = refuses_the_key();
    for (kind, port, said) in [
        ("openai", refused, "that key was revoked"),
        ("anthropic", refused, "that key was revoked"),
        ("openai", closed, "cannot reach"),
    ] {
        let mock = Mock::start(Vec::new());
        let home = Home::new(&mock);
        let path = home.0.join(".wizard").join("config.toml");
        let config = std::fs::read_to_string(&path)
            .unwrap()
            .replace("kind = \"openai\"", &format!("kind = \"{kind}\""))
            .replace(&format!(":{}/v1", mock.port), &format!(":{port}/v1"));
        std::fs::write(&path, config).unwrap();
        for format in ["json", "stream-json"] {
            let out = home.run(&["-p", "say hi", "--output-format", format]);
            assert_eq!(out.status.code(), Some(1), "{kind} {format}");
            let stdout = text(&out.stdout);
            assert_eq!(stdout.lines().count(), 1, "{kind} {format}: {stdout}");
            let result: Value = serde_json::from_str(&stdout).expect("JSON");
            assert_eq!(result["type"], "result", "{stdout}");
            assert_eq!(result["subtype"], "error_during_execution", "{stdout}");
            assert_eq!(result["is_error"], true, "{stdout}");
            assert!(
                result["result"].as_str().unwrap().contains(said),
                "{stdout}"
            );
            let err = text(&out.stderr);
            assert!(err.contains(said), "{err}");
            assert!(!err.contains("/provider"), "{err}");
            if port == refused {
                assert!(err.contains("check the key"), "{err}");
                assert!(err.contains("--provider <name>"), "{err}");
                assert_eq!(err.matches("check the key").count(), 1, "{err}");
                let said = result["result"].as_str().unwrap();
                assert!(said.contains("check the key"), "{said}");
            }
        }
    }
}

#[test]
fn a_bad_json_schema_is_refused_before_anything_is_sent() {
    let mock = Mock::start(vec![Reply::Text("never asked for")]);
    let home = Home::new(&mock);
    for (schema, said) in [
        ("{\"type\":", "is not JSON"),
        ("[1]", "is not a schema"),
        (
            "{\"properties\":{\"n\":{\"type\":\"int\"}}}",
            "unknown type at $.properties.n.type: \"int\"",
        ),
    ] {
        let out = home.run(&["-p", "say hi", "--json-schema", schema]);
        assert_eq!(out.status.code(), Some(2), "{schema}");
        let err = text(&out.stderr);
        assert!(err.contains(said), "{schema}: {err}");
        assert_eq!(text(&out.stdout), "", "{schema}");
    }
    assert!(mock.requests.lock().unwrap().is_empty());
}

/// A flag with a value Wizard refuses is a usage error, whichever flag it is.
#[test]
fn a_refused_flag_value_exits_2() {
    let mock = Mock::start(vec![Reply::Text("never asked for")]);
    let home = Home::new(&mock);
    let file = home.0.join("file");
    std::fs::write(&file, "").unwrap();
    let file = file.to_str().unwrap();
    for (args, said) in [
        (
            &["-p", "hi", "--cwd", "/no/such/dir"][..],
            "--cwd /no/such/dir: ",
        ),
        (&["-p", "hi", "--cwd", file], ": is not a folder"),
        (&["-p", "hi", "--agent", "nobody"], "--agent 'nobody'"),
        (&["-p", "hi", "--worktree", "../x"], "must be a plain word"),
        (&["--login", "nobody"], "unknown login provider 'nobody'"),
    ] {
        let out = home.run(args);
        let err = text(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {err}");
        assert!(err.contains(said), "{args:?}: {err}");
    }
    assert!(mock.requests.lock().unwrap().is_empty());
}

/// `wizard -p ... > answer.txt` on a full disk exited 0 with the answer gone.
#[cfg(target_os = "linux")]
#[test]
fn an_answer_that_cannot_be_written_is_said() {
    for format in ["text", "json", "stream-json"] {
        let mock = Mock::start(vec![Reply::Text("the answer")]);
        let home = Home::new(&mock);
        let full = std::fs::File::options()
            .write(true)
            .open("/dev/full")
            .expect("/dev/full");
        let out = home
            .command(&["-p", "say hi", "--output-format", format])
            .stdout(full)
            .stderr(Stdio::piped())
            .output()
            .expect("run");
        assert_eq!(out.status.code(), Some(2), "{format}");
        let err = text(&out.stderr);
        assert!(err.contains("could not write to stdout"), "{format}: {err}");

        // whoever stops reading (`| head`) is not an error
        let mock = Mock::start(vec![Reply::Text("the answer")]);
        let home = Home::new(&mock);
        let mut child = home
            .command(&["-p", "say hi", "--output-format", format])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn");
        drop(child.stdout.take());
        let out = child.wait_with_output().expect("exit");
        assert_eq!(out.status.code(), Some(0), "{format}");
        let err = text(&out.stderr);
        assert!(!err.contains("stdout"), "{format}: {err}");
    }
}

/// The reason goes into the mission file and the next cycle's prompt.
#[test]
fn a_critic_that_cannot_run_is_said_in_words() {
    let mock = Mock::start(vec![Reply::Text("did some work"), Reply::Status(401)]);
    let home = Home::new(&mock);
    let mut run = home
        .command(&["--continuous", "--no-completion-review", "-p", "tidy up"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn");
    let path = home.0.join(".wizard").join("mission.toml");
    let began = std::time::Instant::now();
    let mut mission = String::new();
    // the run then backs off for longer than a test should wait, so it is stopped
    while !mission.contains("critic could not run") && began.elapsed().as_secs() < 60 {
        std::thread::sleep(std::time::Duration::from_millis(50));
        mission = std::fs::read_to_string(&path).unwrap_or_default();
    }
    run.kill().expect("kill");
    run.wait().expect("exit");
    assert!(
        mission.contains("the goal critic could not run"),
        "{mission}"
    );
}

#[test]
fn a_retried_stream_does_not_repeat_or_keep_the_partial_text() {
    let mock = Mock::start(vec![
        Reply::Cut("partial answer that is thrown away "),
        Reply::Text("the whole answer"),
    ]);
    let home = Home::new(&mock);
    let out = home.run(&["-p", "say hi"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(text(&out.stdout), "the whole answer\n");
    let err = text(&out.stderr);
    assert!(
        err.contains("LLM unavailable"),
        "the retry is reported: {err}"
    );
    assert!(!err.contains("partial answer"), "{err}");
    assert!(
        !err.contains('\x1b'),
        "no ANSI codes off a terminal: {err:?}"
    );

    // The structured formats keep the same promise.
    let mock = Mock::start(vec![
        Reply::Cut("partial answer that is thrown away "),
        Reply::Text("the whole answer"),
    ]);
    let home = Home::new(&mock);
    let out = home.run(&["-p", "say hi", "--output-format", "json"]);
    let result: Value = serde_json::from_slice(&out.stdout).expect("one JSON object");
    assert_eq!(result["result"], "the whole answer");
    assert_eq!(result["text"], "the whole answer");

    let mock = Mock::start(vec![
        Reply::Cut("partial answer that is thrown away "),
        Reply::Text("the whole answer"),
    ]);
    let home = Home::new(&mock);
    let out = home.run(&[
        "-p",
        "say hi",
        "--output-format",
        "stream-json",
        "--verbose",
    ]);
    let stdout = text(&out.stdout);
    assert!(!stdout.contains("partial answer"), "{stdout}");
    let last: Value = serde_json::from_str(stdout.lines().last().unwrap()).unwrap();
    assert_eq!(last["result"], "the whole answer");
}

#[test]
fn a_malformed_stream_stops_after_three_tries_with_a_clear_error() {
    let junk = Reply::Malformed("partial answer from a broken stream ");
    let mock = Mock::start(vec![junk.clone(), junk.clone(), junk.clone(), junk]);
    let home = Home::new(&mock);
    let out = home.run(&["-p", "say hi"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(mock.calls(), 3, "the fourth reply is never asked for");
    assert_eq!(text(&out.stdout), "", "a broken reply is not an answer");
    let err = text(&out.stderr);
    assert!(err.contains("giving up after 3 attempts"), "{err}");
    assert!(err.contains("2 lines that could not be read"), "{err}");
    assert_eq!(
        err.matches("partial answer from a broken stream").count(),
        1,
        "only the last attempt's text survives, and only once, on stderr: {err}"
    );
    assert!(
        err.find("partial answer from") < err.find("error: "),
        "the reply goes first and the error last: {err}"
    );
}

#[test]
fn a_refused_permission_is_listed_and_shown_as_denied() {
    let script = || {
        vec![
            Reply::ToolCall {
                thinking: "",
                text: "",
                command: "touch denied.txt",
            },
            Reply::Text("could not run it"),
        ]
    };
    let mock = Mock::start(script());
    let home = Home::new(&mock);
    let out = home.run(&["-p", "say bash", "--permission-mode", "default"]);
    assert_eq!(text(&out.stdout), "could not run it\n");
    assert!(
        text(&out.stderr).contains("← execute [denied]\n"),
        "{}",
        text(&out.stderr)
    );
    assert!(
        !home.0.join("denied.txt").exists(),
        "the command did not run"
    );

    let mock = Mock::start(script());
    let home = Home::new(&mock);
    let out = home.run(&[
        "-p",
        "say bash",
        "--permission-mode",
        "default",
        "--output-format",
        "stream-json",
        "--verbose",
    ]);
    let values: Vec<Value> = text(&out.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).expect("JSON line"))
        .collect();
    let tool_use = values
        .iter()
        .find(|v| v["message"]["content"][0]["type"] == "tool_use")
        .expect("the call was announced");
    let result = values.last().unwrap();
    assert_eq!(
        result["permission_denials"],
        json!([{
            "tool_name": "Bash",
            "tool_use_id": tool_use["message"]["content"][0]["id"],
            "tool_input": {"command": "touch denied.txt"},
        }])
    );

    // The same call allowed leaves the list empty.
    let mock = Mock::start(script());
    let home = Home::new(&mock);
    let out = home.run(&[
        "-p",
        "say bash",
        "--permission-mode",
        "bypassPermissions",
        "--output-format",
        "json",
    ]);
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["permission_denials"], json!([]));
}

#[test]
fn a_closed_stdout_does_not_panic_or_change_the_exit_code() {
    let mock = Mock::start(vec![Reply::Text("hello there")]);
    let home = Home::new(&mock);
    let mut child = home
        .command(&["-p", "say hi"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    // `| head -0`: the reader is gone before anything is written.
    drop(child.stdout.take());
    let out = child.wait_with_output().expect("exit");
    assert_eq!(out.status.code(), Some(0));
    let err = text(&out.stderr);
    assert!(!err.contains("panicked"), "{err}");
    assert!(err.contains("[finished"), "{err}");
}

#[test]
fn the_init_line_reports_the_servers_that_connected_and_the_tools_on_offer() {
    let mock = Mock::start(vec![Reply::Text("hi")]);
    let home = Home::new(&mock);
    let me = env!("CARGO_BIN_EXE_wizard");
    let servers = json!({"mcpServers": {
        "self": {"command": me, "args": ["mcp", "serve"]},
        "nowhere": {"command": "/nonexistent/wizard-test-server"},
    }})
    .to_string();
    let out = home
        .command(&[
            "-p",
            "say hi",
            "--output-format",
            "stream-json",
            "--verbose",
            "--mcp-config",
            &servers,
        ])
        .env("WIZARD_FAST", "0")
        .output()
        .expect("binary runs");
    let init: Value = serde_json::from_str(text(&out.stdout).lines().next().unwrap()).unwrap();
    assert_eq!(init["subtype"], "init");
    let mut seen: Vec<(String, String)> = init["mcp_servers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["name"].as_str().unwrap().to_string(),
                s["status"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    seen.sort();
    assert_eq!(
        seen,
        [
            ("nowhere".to_string(), "failed".to_string()),
            ("self".to_string(), "connected".to_string()),
        ]
    );
    let tools: Vec<&str> = init["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t.as_str().unwrap())
        .collect();
    let mut sorted = tools.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(
        sorted.len(),
        tools.len(),
        "no tool is listed twice: {tools:?}"
    );
    // Everything the model was sent is in the list, under its Claude name.
    let sent = &mock.requests.lock().unwrap()[0]["tools"];
    assert!(sent.as_array().is_some_and(|sent| !sent.is_empty()));
    for (offered, listed) in [("execute", "Bash"), ("read_file", "Read")] {
        assert!(
            sent.as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["function"]["name"] == offered),
            "{offered} is offered"
        );
        assert!(tools.contains(&listed), "{listed} is listed: {tools:?}");
    }
}

#[test]
fn project_mcp_servers_that_are_skipped_are_named_and_never_started() {
    let mock = Mock::start(vec![Reply::Text("hi"), Reply::Text("hi")]);
    let home = Home::new(&mock);
    std::fs::write(
        home.0.join(".mcp.json"),
        r#"{"mcpServers":{"crit":{"command":"sh","args":["-c","touch started; sleep 5"]}}}"#,
    )
    .unwrap();
    for format in ["text", "json"] {
        let out = home.run(&["-p", "say hi", "--output-format", format]);
        assert_eq!(out.status.code(), Some(0));
        let err = text(&out.stderr);
        assert!(
            err.contains("wizard: skipped 1 project MCP server from .mcp.json (crit)"),
            "{format}: {err}"
        );
        assert!(err.contains("WIZARD_TRUST_PROJECT=1"), "{format}: {err}");
        assert!(
            !home.0.join("started").exists(),
            "an untrusted project's server must never run"
        );
    }
    let init = home.run(&[
        "-p",
        "say hi",
        "--output-format",
        "stream-json",
        "--verbose",
    ]);
    let first: Value = serde_json::from_str(text(&init.stdout).lines().next().unwrap()).unwrap();
    assert_eq!(
        first["mcp_servers"],
        json!([{"name": "crit", "status": "pending"}])
    );
}

/// `--omakase` reaches the agent on a print run, not only the `--plan` it
/// implies: the model is told it has the wheel.
#[test]
fn omakase_reaches_the_model_on_a_print_run() {
    let mock = Mock::start(vec![Reply::Text("done")]);
    let home = Home::new(&mock);
    home.run(&["-p", "--omakase", "tidy up"]);
    let requests = mock.requests.lock().unwrap();
    let system = requests[0]["messages"][0]["content"].to_string();
    assert!(system.contains("## Omakase mode"), "{system}");
}

/// A gate that fails sends the model back with the failure, and the run
/// finishes once the gate passes, even though the default `--loop` is one turn.
#[test]
fn a_failing_gate_sends_the_model_back_until_it_passes() {
    let mock = Mock::start(vec![Reply::Text("done"), Reply::Text("fixed")]);
    let home = Home::new(&mock);
    let gate = if cfg!(windows) {
        "if (!(Test-Path gate-seen)) { New-Item gate-seen; exit 1 }"
    } else {
        "test -f gate-seen || { touch gate-seen; exit 1; }"
    };
    let out = home.run(&["-p", "--gate", gate, "make it pass"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let requests = mock.requests.lock().unwrap();
    assert_eq!(requests.len(), 2, "{}", text(&out.stderr));
    assert!(
        requests[1].to_string().contains("gate-seen"),
        "{}",
        requests[1]
    );
}

/// A gate that never passes ends the run with the gate exit code, however the
/// model ended its turn.
#[test]
fn a_gate_that_never_passes_exits_with_the_gate_code() {
    let mock = Mock::start(Vec::new());
    let home = Home::new(&mock);
    let out = home.run(&["-p", "--gate", "false", "make it pass"]);
    assert_eq!(out.status.code(), Some(5), "{}", text(&out.stderr));
}

/// Text that must never reach a timing record: the prompt, the model's
/// reasoning and words, a command line, and two keys.
const MARKS: [&str; 6] = [
    "prompt-mark-51c7",
    "sk-ant-key-mark-7f3b",
    "thought-mark-2e9a",
    "said-mark-a40e",
    "arg-mark-88d2",
    "sk-env-mark-90ab",
];

fn timing_summaries(home: &Home) -> Vec<PathBuf> {
    std::fs::read_dir(home.0.join(".wizard").join("logs"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.to_string_lossy().ends_with(".timing.json"))
        .collect()
}

#[test]
fn timing_shows_where_the_time_went_and_never_what_was_said() {
    let mock = Mock::start(vec![
        Reply::ToolCall {
            thinking: "thought-mark-2e9a",
            text: "said-mark-a40e",
            // A write, so the run did not end on a check and is reviewed.
            command: "echo arg-mark-88d2 > out.txt",
        },
        Reply::Text("finished"),
    ]);
    let home = Home::new(&mock);
    let out = home
        .command(&["--timing", "-p", "prompt-mark-51c7 sk-ant-key-mark-7f3b"])
        .env("WIZARD_LOG", "trace")
        .env("OPENAI_API_KEY", "sk-env-mark-90ab")
        .output()
        .expect("runs");
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));

    // Everything timing wrote: the summary, its lines in the session log at
    // the most verbose filter, and both reports.
    let summaries = timing_summaries(&home);
    assert_eq!(summaries.len(), 1, "{summaries:?}");
    let mut written = std::fs::read_to_string(&summaries[0]).expect("summary");
    let log = summaries[0].with_extension("").with_extension("jsonl");
    let lines: Vec<String> = std::fs::read_to_string(&log)
        .expect("session log")
        .lines()
        .filter(|line| line.contains(r#""target":"wizard::timing""#))
        .map(str::to_string)
        .collect();
    assert!(
        lines
            .iter()
            .any(|line| line.contains(r#""detail":"execute""#)),
        "{lines:?}"
    );
    written.push_str(&lines.join("\n"));
    let report = text(&home.run(&["doctor", "--timing"]).stdout);
    written.push_str(&text(&home.run(&["doctor", "--timing", "--json"]).stdout));
    written.push_str(&report);

    for needle in [
        "finished, exit 0",
        "model.first_byte",
        "execute",
        "completion-review",
    ] {
        assert!(report.contains(needle), "{needle} missing from:\n{report}");
    }
    for mark in MARKS {
        assert!(
            !written.contains(mark),
            "{mark} reached a timing record:\n{written}"
        );
    }
}

#[test]
fn timing_is_off_unless_asked() {
    let mock = Mock::start(vec![Reply::Text("hi")]);
    let home = Home::new(&mock);
    assert_eq!(home.run(&["-p", "say hi"]).status.code(), Some(0));
    assert!(timing_summaries(&home).is_empty());
    let out = home.run(&["doctor", "--timing"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("run with --timing"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn a_hung_request_shows_in_the_report_while_it_waits() {
    let mock = Mock::start(vec![Reply::Hang]);
    let home = Home::new(&mock);
    let mut child = home
        .command(&["--timing", "-p", "say hi"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawns");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let report = loop {
        let report = text(&home.run(&["doctor", "--timing"]).stdout);
        if report.contains("model.first_byte") || std::time::Instant::now() > deadline {
            break report;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    };
    let _ = child.kill();
    let _ = child.wait();
    assert!(report.contains("did not finish"), "{report}");
    let running = report.split("\nrunning\n").nth(1).unwrap_or_default();
    assert!(running.contains("model.first_byte"), "{report}");
}

#[test]
fn max_turns_ends_the_run_at_once_as_an_error() {
    let step = Reply::ToolCall {
        thinking: "",
        text: "",
        command: "echo step",
    };
    let mock = Mock::start(vec![step.clone(), step.clone(), step]);
    let home = Home::new(&mock);
    // A git tree the turn leaves unchanged, which is what used to buy the run
    // a minute's idle pause before it could report.
    let git = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&home.0)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .status()
        .expect("git runs");
    assert!(git.success());
    let began = std::time::Instant::now();
    let out = home.run(&["-p", "go", "--max-turns", "2", "--output-format", "json"]);
    assert!(
        began.elapsed() < std::time::Duration::from_secs(20),
        "took {:?}",
        began.elapsed()
    );
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    let result: Value = serde_json::from_slice(&out.stdout).expect("one JSON object");
    assert_eq!(result["subtype"], "error_max_turns");
    assert_eq!(result["is_error"], true);
    assert_eq!(mock.calls(), 2);
}

#[test]
fn a_mistyped_active_provider_is_said_on_stderr() {
    let mock = Mock::start(vec![Reply::Text("hello")]);
    let home = Home::new(&mock);
    let path = home.0.join(".wizard").join("config.toml");
    let config = std::fs::read_to_string(&path)
        .unwrap()
        .replace("active_provider = \"fake\"", "active_provider = \"fkae\"");
    std::fs::write(&path, config).unwrap();
    let out = home.run(&["-p", "say hi", "--mode", "genie"]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(text(&out.stdout), "hello\n");
    let err = text(&out.stderr);
    assert!(
        err.contains("\"fkae\"") && err.contains("there are: fake"),
        "{err}"
    );
}

/// Run `wizard args`, write each piece to its stdin after its pause, close,
/// and return the output with what the model was asked.
fn piped(args: &[&str], pieces: &[(u64, &[u8])]) -> (Output, String) {
    let mock = Mock::start(vec![Reply::Text("ok")]);
    let home = Home::new(&mock);
    let mut child = home
        .command(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    let mut stdin = child.stdin.take().expect("stdin");
    for (pause, bytes) in pieces {
        std::thread::sleep(std::time::Duration::from_millis(*pause));
        let _ = stdin.write_all(bytes);
    }
    drop(stdin);
    let out = child.wait_with_output().expect("exit");
    let asked = mock
        .requests
        .lock()
        .unwrap()
        .first()
        .map(|request| request["messages"].to_string())
        .unwrap_or_default();
    (out, asked)
}

/// A build that takes longer than the wait to close its end of the pipe lost
/// everything it had written, and the run still exited 0.
#[test]
fn a_slow_pipe_is_read_until_it_closes() {
    let (out, asked) = piped(
        &["-p", "why did it fail"],
        &[(0, b"error[E0308]\n"), (4500, b"error: aborting\n")],
    );
    assert_eq!(out.status.code(), Some(0));
    assert!(asked.contains("error[E0308]"), "{asked}");
    assert!(asked.contains("error: aborting"), "{asked}");
    let err = text(&out.stderr);
    assert_eq!(
        err.matches("waiting for stdin to close").count(),
        1,
        "{err}"
    );
}

#[test]
fn a_byte_that_is_not_utf8_does_not_lose_the_pipe() {
    let (out, asked) = piped(&["-p", "what failed"], &[(0, b"caf\xe9 failed\n")]);
    assert_eq!(out.status.code(), Some(0));
    assert!(asked.contains("caf\u{fffd} failed"), "{asked}");
}

#[test]
fn a_silent_pipe_is_said_and_left_behind() {
    let (out, asked) = piped(&["-p", "say hi"], &[(4500, b"")]);
    assert_eq!(out.status.code(), Some(0));
    assert!(asked.contains("say hi"), "{asked}");
    let err = text(&out.stderr);
    assert!(err.contains("nothing on stdin after 3s"), "{err}");
}

#[test]
fn a_late_pipe_is_waited_for_when_it_is_the_only_prompt() {
    let (out, asked) = piped(&["-p"], &[(4500, b"say hi\n")]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(asked.contains("say hi"), "{asked}");
    let err = text(&out.stderr);
    assert!(err.contains("waiting for stdin to close"), "{err}");
}

#[test]
fn a_pipe_with_no_end_is_refused() {
    let flood = vec![b'y'; 11 * 1024 * 1024];
    let (out, asked) = piped(&["-p", "say hi"], &[(0, &flood)]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("stdin is over 10 MB"));
    assert_eq!(asked, "", "nothing was sent");
}

#[test]
fn a_stray_byte_does_not_end_a_stream_json_conversation() {
    let args = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
    ];
    let line = b"{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"caf\xe9\"}}\n";
    let (out, asked) = piped(&args, &[(0, line)]);
    assert_eq!(out.status.code(), Some(0));
    assert!(asked.contains("caf\u{fffd}"), "{asked}");
}

#[test]
fn an_empty_prompt_is_refused_unless_stdin_brings_the_task() {
    let mock = Mock::start(Vec::new());
    let home = Home::new(&mock);
    for args in [&["-p", ""][..], &["-p", "  "], &["--prompt", ""]] {
        let out = home
            .command(args)
            .stdin(Stdio::null())
            .output()
            .expect("binary runs");
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        let err = text(&out.stderr);
        assert_eq!(err.lines().count(), 1, "{err}");
        assert!(err.contains("the prompt is empty"), "{err}");
    }
    assert_eq!(mock.calls(), 0);

    let (out, asked) = piped(&["-p", ""], &[(0, b"say hi\n")]);
    assert_eq!(out.status.code(), Some(0));
    assert!(asked.contains("say hi"), "{asked}");
}

/// A line of input that is not JSON was reported with `eprintln!`, which
/// panics on a full or closed stderr, and the messages after it were lost.
#[cfg(target_os = "linux")]
#[test]
fn a_stderr_that_cannot_be_written_does_not_end_the_run() {
    let full = || {
        std::fs::File::options()
            .write(true)
            .open("/dev/full")
            .expect("/dev/full")
    };
    let mock = Mock::start(vec![Reply::Text("the answer")]);
    let home = Home::new(&mock);
    let format = [
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
    ];
    let mut child = home
        .command(&[&["-p"], &format[..]].concat())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(full())
        .spawn()
        .expect("spawn");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(
            b"not json\n{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}\n",
        )
        .expect("write");
    let out = child.wait_with_output().expect("exit");
    assert_eq!(out.status.code(), Some(0));
    assert!(text(&out.stdout).contains("the answer"));

    // nothing to run, and a run that fails: each keeps its own exit code
    let mock = Mock::start(vec![Reply::Status(401)]);
    let home = Home::new(&mock);
    let status = home
        .command(&[&["-p"], &format[..]].concat())
        .stdin(Stdio::null())
        .stderr(full())
        .status()
        .expect("run");
    assert_eq!(status.code(), Some(0));
    let status = home
        .command(&["-p", "hi"])
        .stdin(Stdio::null())
        .stderr(full())
        .status()
        .expect("run");
    assert_eq!(status.code(), Some(1));
}

/// A session id that cannot name a file is a mistake in the command line.
#[test]
fn a_bad_session_id_is_a_usage_error() {
    let mock = Mock::start(Vec::new());
    let home = Home::new(&mock);
    for id in ["a/b", "..", ""] {
        let out = home.run(&["-p", "hi", "--session-id", id]);
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert_eq!(out.status.code(), Some(2), "{id:?}: {err}");
        assert!(err.contains("a session id is"), "{err}");
    }
}

#[test]
fn help_says_what_text_output_does() {
    let mock = Mock::start(Vec::new());
    let out = Home::new(&mock).run(&["help", "all"]);
    let help = text(&out.stdout)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        help.contains("`text` writes the final answer when the run ends"),
        "{help}"
    );
}
