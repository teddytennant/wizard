//! `wizard sample`: JSON lines in and out, many requests in one process,
//! against a fake OpenAI-compatible server and the fake `claude`.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
#[cfg(unix)]
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const PATIENCE: Duration = Duration::from_secs(30);

/// Request bodies the fake server was sent, in order of arrival.
type Seen = Arc<Mutex<Vec<Value>>>;

/// What the server does is picked by the first user message:
/// `tool` calls a tool until it has a result, `slow` sends a delta and never
/// finishes, `lag` takes a second, `flaky` fails once, `empty` says nothing,
/// `auth` and `overflow` refuse, `first` waits for `second`. Anything else is
/// answered with its own words.
fn server() -> (String, Seen) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback");
    let url = format!("http://{}/v1", listener.local_addr().expect("addr"));
    let seen = Seen::default();
    let recorded = Arc::clone(&seen);
    std::thread::spawn(move || {
        for stream in listener.incoming().map_while(Result::ok) {
            let seen = Arc::clone(&recorded);
            std::thread::spawn(move || serve(stream, &seen));
        }
    });
    (url, seen)
}

fn asked(body: &Value) -> String {
    body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|message| message["role"] == "user")
        .map(|message| message["content"].to_string())
        .unwrap_or_default()
}

fn serve(mut stream: TcpStream, seen: &Seen) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone"));
    let mut length = 0;
    let mut first = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        if first.is_empty() {
            first.clone_from(&line);
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().unwrap_or(0);
        }
        if line == "\r\n" {
            break;
        }
    }
    let mut body = vec![0; length];
    if reader.read_exact(&mut body).is_err() {
        return;
    }
    let status = |stream: &mut TcpStream, status: &str, body: &str| {
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
             retry-after: 1\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
    };
    if !first.contains("/chat/completions") {
        return status(&mut stream, "404 Not Found", "{}");
    }
    let body: Value = serde_json::from_slice(&body).expect("a JSON body");
    let question = asked(&body);
    let answered = body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|message| message["role"] == "tool");
    let attempt = {
        let mut seen = seen.lock().expect("seen");
        seen.push(body);
        seen.iter().filter(|body| asked(body) == question).count()
    };
    if question.contains("auth") {
        return status(&mut stream, "401 Unauthorized", r#"{"error":"bad key"}"#);
    }
    if question.contains("overflow") {
        let error = r#"{"error":{"code":"context_length_exceeded","message":"maximum context length is 9 tokens"}}"#;
        return status(&mut stream, "400 Bad Request", error);
    }
    if question.contains("flaky") && attempt == 1 {
        return status(&mut stream, "503 Service Unavailable", "busy");
    }
    if question.contains("first") {
        let start = Instant::now();
        while !seen
            .lock()
            .expect("seen")
            .iter()
            .any(|b| asked(b).contains("second"))
        {
            assert!(start.elapsed() < PATIENCE, "the second request never came");
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    if question.contains("lag") {
        std::thread::sleep(Duration::from_secs(1));
    }
    let _ = stream.write_all(
        b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n",
    );
    let mut event = |value: Value| {
        let _ = write!(stream, "data: {value}\n\n");
        let _ = stream.flush();
    };
    let delta = |delta: Value| json!({"choices": [{"index": 0, "delta": delta}]});
    let finish = |reason: &str| {
        json!({
            "choices": [{"index": 0, "delta": {}, "finish_reason": reason}],
            "usage": {"prompt_tokens": 100, "completion_tokens": 7,
                      "prompt_tokens_details": {"cached_tokens": 40}},
        })
    };
    if question.contains("slow") {
        event(delta(json!({"content": "thinking"})));
        std::thread::sleep(PATIENCE * 2);
    } else if question.contains("empty") {
        event(finish("stop"));
    } else if question.contains("tool") && !answered {
        event(delta(json!({"content": "Reading."})));
        event(delta(
            json!({"tool_calls": [{"index": 0, "id": "call_1", "type": "function",
            "function": {"name": "read_file", "arguments": "{\"path\":\"a\"}"}}]}),
        ));
        event(finish("tool_calls"));
    } else {
        event(delta(json!({"reasoning_content": "hm"})));
        event(delta(json!({"content": format!("re {question}")})));
        event(finish("stop"));
    }
    let _ = stream.write_all(b"data: [DONE]\n\n");
}

struct Sample {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<Value>,
    _home: tempfile::TempDir,
}

impl Drop for Sample {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn home(url: &str) -> tempfile::TempDir {
    let home = tempfile::tempdir().expect("temp home");
    std::fs::create_dir_all(home.path().join(".wizard")).expect("dir");
    let config = format!(
        "active_provider = \"fake\"\nretry_base_secs = 1\n[[providers]]\nname = \"fake\"\n\
         kind = \"openai\"\nbase_url = \"{url}\"\nmodel = \"claude-sonnet-5\"\napi_key_env = \"FAKE_KEY\"\n"
    );
    std::fs::write(home.path().join(".wizard/config.toml"), config).expect("config");
    home
}

fn command(home: &std::path::Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_wizard"));
    command
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("WIZARD_HOME", home.join(".wizard"))
        .env("FAKE_KEY", "k")
        .env_remove("CLAUDE_CONFIG_DIR")
        .current_dir(home)
        .arg("sample");
    command
}

impl Sample {
    fn start(home: tempfile::TempDir, mut command: Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn wizard sample");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        let (send, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                let value = serde_json::from_str(&line)
                    .unwrap_or_else(|_| panic!("stdout carried a line that is not JSON: {line}"));
                if send.send(value).is_err() {
                    return;
                }
            }
        });
        Self {
            stdin: child.stdin.take(),
            child,
            lines,
            _home: home,
        }
    }

    fn new(url: &str) -> Self {
        let home = home(url);
        let command = command(home.path());
        Self::start(home, command)
    }

    fn send(&mut self, line: impl std::fmt::Display) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        writeln!(stdin, "{line}").expect("write");
    }

    fn ask(&mut self, id: &str, text: &str) {
        self.send(json!({"id": id, "messages": [user(text)]}));
    }

    fn next(&mut self) -> Value {
        self.lines.recv_timeout(PATIENCE).expect("a line")
    }

    fn exit(&mut self) -> i32 {
        let start = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().expect("wait") {
                return status.code().unwrap_or(-1);
            }
            assert!(start.elapsed() < PATIENCE, "wizard sample did not exit");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn user(text: &str) -> Value {
    json!({"role": "user", "content": [{"type": "text", "text": text}]})
}

#[test]
fn two_requests_in_flight_are_answered_as_they_finish() {
    let (url, _) = server();
    let mut sample = Sample::new(&url);
    sample.ask("a", "first");
    sample.ask("b", "second");
    let early = sample.next();
    assert_eq!(early["id"], "b", "{early}");
    let late = sample.next();
    assert_eq!(late["id"], "a", "{late}");
    let done = &late["done"];
    assert_eq!(done["stop"], "end_turn");
    assert_eq!(done["model"], "claude-sonnet-5");
    assert_eq!(done["message"]["role"], "assistant");
    assert_eq!(
        done["usage"],
        json!({"prompt": 100, "cache_read": 40, "cache_write": 0, "cache_write_1h": 0, "output": 7, "reasoning": 0})
    );
    assert!(done["cost_usd"].as_f64().expect("a price") > 0.0, "{done}");
    assert!(done["secs"].is_number());
}

#[test]
fn a_request_without_messages_is_refused_and_not_sent() {
    let (url, seen) = server();
    let mut sample = Sample::new(&url);
    sample.send(json!({"id": 1, "messages": []}));
    let line = sample.next();
    assert!(line.to_string().contains("`messages` is empty"), "{line}");
    assert!(seen.lock().expect("seen").is_empty());
}

#[test]
fn a_tool_call_and_its_result_make_the_next_request() {
    let (url, seen) = server();
    let mut sample = Sample::new(&url);
    let tools = json!([{"name": "read_file", "description": "Read a file.",
        "parameters": {"type": "object", "properties": {"path": {"type": "string"}}}}]);
    let mut messages = vec![user("tool")];
    sample.send(
        json!({"id": 1, "messages": messages, "tools": tools, "stream": true,
        "effort": "low"}),
    );
    let mut text = String::new();
    let done = loop {
        let line = sample.next();
        assert_eq!(line["id"], 1);
        match line["text"].as_str() {
            Some(delta) => text.push_str(delta),
            None => break line["done"].clone(),
        }
    };
    assert_eq!(text, "Reading.");
    assert_eq!(done["stop"], "tool_use", "{done}");
    assert_eq!(
        done["message"]["content"],
        json!([
            {"type": "text", "text": "Reading."},
            {"type": "tool_use", "id": "call_1",
             "function": {"name": "read_file", "arguments": {"path": "a"}}},
        ])
    );

    messages.push(done["message"].clone());
    messages.push(json!({"role": "tool", "content": [
        {"type": "tool_result", "tool_use_id": "call_1", "name": "read_file", "content": "plinth"}
    ]}));
    sample.send(json!({"id": 2, "messages": messages, "tools": tools}));
    let line = sample.next();
    assert_eq!(line["done"]["stop"], "end_turn", "{line}");

    let seen = seen.lock().expect("seen");
    let wire = seen[1]["messages"].as_array().expect("messages");
    assert_eq!(wire[1]["tool_calls"][0]["id"], "call_1", "{wire:?}");
    assert_eq!(wire[2]["role"], "tool");
    assert_eq!(wire[2]["content"], "plinth");
}

#[test]
fn a_cancelled_request_says_so_and_frees_its_id() {
    let (url, _) = server();
    let mut sample = Sample::new(&url);
    sample.send(json!({"id": "a", "messages": [user("slow")], "stream": true}));
    assert_eq!(sample.next()["text"], "thinking");
    sample.ask("a", "again");
    let busy = sample.next();
    assert_eq!(busy["error"]["kind"], "request", "{busy}");
    sample.send(json!({"cancel": "a"}));
    assert_eq!(
        sample.next(),
        json!({"id": "a", "error": {"kind": "cancelled", "message": "cancelled"}})
    );
    sample.ask("a", "again");
    assert_eq!(sample.next()["done"]["stop"], "end_turn");
}

#[test]
fn a_transient_failure_is_waited_out_and_reported() {
    let (url, seen) = server();
    let mut sample = Sample::new(&url);
    sample.ask("a", "flaky");
    let retry = sample.next();
    assert!(
        retry["retry"]["in_secs"].as_f64().expect("a wait") > 0.0,
        "{retry}"
    );
    assert!(
        retry["retry"]["error"]
            .as_str()
            .expect("why")
            .contains("503"),
        "{retry}"
    );
    assert_eq!(sample.next()["done"]["stop"], "end_turn");
    assert_eq!(seen.lock().expect("seen").len(), 2);
}

#[test]
fn refusals_name_what_the_caller_can_do() {
    let (url, seen) = server();
    let mut sample = Sample::new(&url);
    for (question, kind) in [
        ("auth", "auth"),
        ("overflow", "context"),
        ("empty", "unavailable"),
    ] {
        sample.ask(question, question);
        let line = sample.next();
        assert_eq!(line["id"], question);
        assert_eq!(line["error"]["kind"], kind, "{line}");
    }
    let sent = |question: &str| {
        let seen = seen.lock().expect("seen");
        seen.iter().filter(|b| asked(b).contains(question)).count()
    };
    assert_eq!((sent("auth"), sent("overflow"), sent("empty")), (1, 1, 4));
    sample.send(json!({
        "id": "p",
        "provider": "nope",
        "messages": [{"role": "user", "content": "hi"}],
    }));
    let line = sample.next();
    assert!(
        line["error"]["message"]
            .as_str()
            .expect("why")
            .contains("have: fake"),
        "{line}"
    );
}

#[test]
fn a_bad_line_is_answered_and_the_run_goes_on() {
    let (url, _) = server();
    let mut sample = Sample::new(&url);
    sample.send("{not json");
    let line = sample.next();
    assert_eq!(line["id"], Value::Null);
    assert_eq!(line["error"]["kind"], "request");
    sample.send(json!({"id": "x", "messages": "nope"}));
    let line = sample.next();
    assert_eq!(
        (&line["id"], &line["error"]["kind"]),
        (&json!("x"), &json!("request"))
    );
    sample.send(json!({"id": "y", "messages": [], "efort": "low"}));
    assert!(
        sample.next()["error"]["message"]
            .to_string()
            .contains("efort")
    );
    sample.ask("z", "hello");
    assert_eq!(sample.next()["done"]["stop"], "end_turn");
}

#[test]
fn the_end_of_stdin_lets_running_requests_finish() {
    let (url, _) = server();
    let mut sample = Sample::new(&url);
    sample.ask("a", "lag");
    drop(sample.stdin.take());
    assert_eq!(sample.next()["done"]["stop"], "end_turn");
    assert_eq!(sample.exit(), 0);
}

#[test]
fn a_closed_stdout_ends_the_run_quietly() {
    let (url, _) = server();
    let home = home(&url);
    let mut child = command(home.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    drop(child.stdout.take());
    let mut stdin = child.stdin.take().expect("stdin");
    writeln!(stdin, "{{not json").expect("write");
    let start = Instant::now();
    while child.try_wait().expect("wait").is_none() {
        assert!(start.elapsed() < PATIENCE, "did not exit");
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = child.wait_with_output().expect("output");
    assert!(out.status.success(), "{:?}", out.status);
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(target_os = "linux")]
mod parent {
    use super::*;

    /// Running, as opposed to gone or a zombie waiting to be reaped.
    fn running(pid: u32) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| Some(stat.rsplit_once(") ")?.1.starts_with('Z')))
            .is_some_and(|zombie| !zombie)
    }

    fn gone(pid: u32) {
        let start = Instant::now();
        while running(pid) {
            assert!(
                start.elapsed() < PATIENCE,
                "process {pid} outlived its parent"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn wait_for_pids(path: &PathBuf, count: usize) -> Vec<u32> {
        let start = Instant::now();
        loop {
            let pids: Vec<u32> = std::fs::read_to_string(path)
                .unwrap_or_default()
                .lines()
                .filter_map(|line| line.trim().parse().ok())
                .collect();
            if pids.len() >= count {
                return pids;
            }
            assert!(
                start.elapsed() < PATIENCE,
                "{} stayed short",
                path.display()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The parent is a shell that is killed while a request runs. Its stdin
    /// stays open here, so only the death itself can end the run.
    #[test]
    fn a_killed_parent_takes_the_run_with_it() {
        let (url, _) = server();
        let home = home(&url);
        let pid_file = home.path().join("pid");
        let inner = command(home.path());
        let mut shell = Command::new("sh");
        shell
            // A shell gives a background job /dev/null, dash even before `<&0`.
            .args([
                "-c",
                r#"exec 3<&0; "$0" sample <&3 & echo $! >"$PID_FILE"; wait"#,
            ])
            .arg(inner.get_program())
            .env("PID_FILE", &pid_file)
            .current_dir(home.path());
        for (name, value) in inner.get_envs() {
            match value {
                Some(value) => shell.env(name, value),
                None => shell.env_remove(name),
            };
        }
        let mut sample = Sample::start(home, shell);
        sample.send(json!({"id": "a", "messages": [user("slow")], "stream": true}));
        assert_eq!(sample.next()["text"], "thinking");
        let pid = wait_for_pids(&pid_file, 1)[0];
        sample.child.kill().expect("kill the parent");
        gone(pid);
    }

    /// Six conversations side by side keep their six children between steps,
    /// and `kill -9` leaves none of them behind.
    #[test]
    fn each_claude_conversation_keeps_its_child_and_none_outlives_a_kill() {
        const CALL_EVENTS: &str = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"mcp__wizard__read_file","input":{"path":"a"}}]}}
{"type":"stream_event","event":{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"input_tokens":2,"output_tokens":3}}}
"#;
        const CALL: &str = r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"read_file","arguments":{"path":"a"},"_meta":{"claudecode/toolUseId":"toolu_1"}}}"#;
        const EVENTS: &str = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Plinth."}}}
{"type":"stream_event","event":{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":3,"output_tokens":4}}}
{"type":"result","is_error":false,"stop_reason":"end_turn","usage":{"input_tokens":3,"output_tokens":4}}
"#;
        if Command::new("curl").arg("--version").output().is_err() {
            eprintln!("skipped: the fake claude needs curl to reach the bridge");
            return;
        }
        let home = home("http://127.0.0.1:9");
        let fake = home.path().join("fake");
        std::fs::create_dir_all(&fake).expect("dir");
        std::os::unix::fs::symlink(
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/fake-claude"),
            fake.join("claude"),
        )
        .expect("link");
        for (name, contents) in [
            ("signed-in", ""),
            ("linger", ""),
            ("events", EVENTS),
            ("call-events", CALL_EVENTS),
            ("call", CALL),
        ] {
            std::fs::write(fake.join(name), contents).expect("fixture");
        }
        let mut command = command(home.path());
        command.env(
            "PATH",
            format!(
                "{}:{}",
                fake.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        );
        let mut sample = Sample::start(home, command);
        let tools = json!([{"name": "read_file", "parameters": {"type": "object"}}]);
        let ask = |sample: &mut Sample, id: usize, messages: &[Value]| {
            sample.send(
                json!({"id": id, "provider": "claude-code", "model": "sonnet",
                "messages": messages, "tools": tools}),
            );
        };
        let mut conversations: Vec<Vec<Value>> = (0..6)
            .map(|n| vec![user(&format!("question {n}"))])
            .collect();
        for (n, messages) in conversations.iter().enumerate() {
            ask(&mut sample, n, messages);
        }
        for _ in 0..6 {
            let line = sample.next();
            assert_eq!(line["done"]["stop"], "tool_use", "{line}");
            let n = usize::try_from(line["id"].as_u64().expect("id")).expect("small");
            conversations[n].push(line["done"]["message"].clone());
            conversations[n].push(json!({"role": "tool", "content": [{"type": "tool_result",
                "tool_use_id": "toolu_1", "name": "read_file", "content": "plinth"}]}));
        }
        for (n, messages) in conversations.iter().enumerate() {
            ask(&mut sample, n, messages);
        }
        for _ in 0..6 {
            let line = sample.next();
            assert_eq!(line["done"]["stop"], "end_turn", "{line}");
        }
        let pids = wait_for_pids(&fake.join("pids"), 6);
        assert_eq!(pids.len(), 6, "a step started a second child");
        sample.child.kill().expect("kill -9");
        for pid in pids {
            gone(pid);
        }
    }
}
