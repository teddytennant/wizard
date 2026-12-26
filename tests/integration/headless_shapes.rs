//! `wizard -p` against a mock OpenAI server: the headless output follows
//! Claude Code's message shapes, and the session flags do what they say.
//!
//! The mock answers every chat request with a tool call to `execute` when the
//! conversation has no tool result yet and the prompt says `echo hi`, and with
//! `done` otherwise. It is just enough HTTP for the provider client.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

struct Mock {
    port: u16,
}

fn chunk(delta: Value, finish: Option<&str>) -> String {
    let body = serde_json::json!({
        "id": "x", "object": "chat.completion.chunk", "created": 1, "model": "fake-model",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
    });
    format!("data: {body}\n\n")
}

fn respond(mut stream: TcpStream, refuse: Option<&'static str>) {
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
    if let Some(method) = refuse
        && request_line.starts_with(method)
    {
        let json = r#"{"error":{"message":"bad key"}}"#;
        let _ = write!(
            stream,
            "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
            json.len()
        );
        return;
    }
    if request_line.starts_with("GET") {
        let json = r#"{"object":"list","data":[{"id":"fake-model","object":"model","created":1}]}"#;
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
            json.len()
        );
        return;
    }
    let text = String::from_utf8_lossy(&body);
    let has_tool_result = text.contains("\"role\":\"tool\"");
    let review = text.contains("claude-haiku-5-5");
    let wants_tool = text.contains("echo hi") && !has_tool_result;
    let mut sse = chunk(serde_json::json!({"role": "assistant"}), None);
    if text.contains("write the note") && !review && !has_tool_result {
        sse.push_str(&chunk(
            serde_json::json!({"tool_calls": [{"index": 0, "id": "call_1", "type": "function",
                "function": {"name": "write_file",
                    "arguments": "{\"path\":\"note\",\"content\":\"hi\"}"}}]}),
            None,
        ));
        sse.push_str(&chunk(serde_json::json!({}), Some("tool_calls")));
    } else if text.contains("write the note") {
        let said = if review { "VERDICT: PASS" } else { "Written." };
        sse.push_str(&chunk(serde_json::json!({"content": said}), None));
        sse.push_str(&chunk(serde_json::json!({}), Some("stop")));
    } else if text.contains("serve in the background") {
        // Start it, end the turn over it, end again to wait, then report.
        if !has_tool_result {
            sse.push_str(&chunk(
                serde_json::json!({"tool_calls": [{"index": 0, "id": "call_1", "type": "function",
                    "function": {"name": "execute",
                        "arguments": "{\"command\":\"sleep 3\",\"run_in_background\":true}"}}]}),
                None,
            ));
            sse.push_str(&chunk(serde_json::json!({}), Some("tool_calls")));
        } else {
            let said = if text.contains("[background task #1 finished") {
                "It finished."
            } else if text.contains("Still running in the background") {
                "I will wait."
            } else {
                "Started it."
            };
            sse.push_str(&chunk(serde_json::json!({"content": said}), None));
            sse.push_str(&chunk(serde_json::json!({}), Some("stop")));
        }
    } else if text.contains("nap then mark") && !has_tool_result {
        for (index, command) in ["sleep 30", "touch marked"].into_iter().enumerate() {
            let arguments = serde_json::json!({"command": command}).to_string();
            sse.push_str(&chunk(
                serde_json::json!({"tool_calls": [{"index": index, "id": format!("call_{index}"),
                    "type": "function", "function": {"name": "execute", "arguments": arguments}}]}),
                None,
            ));
        }
        sse.push_str(&chunk(serde_json::json!({}), Some("tool_calls")));
    } else if wants_tool {
        sse.push_str(&chunk(
            serde_json::json!({"tool_calls": [{"index": 0, "id": "call_1", "type": "function",
                "function": {"name": "execute", "arguments": "{\"command\":\"echo hi\"}"}}]}),
            None,
        ));
        sse.push_str(&chunk(serde_json::json!({}), Some("tool_calls")));
    } else {
        sse.push_str(&chunk(serde_json::json!({"content": "done"}), None));
        sse.push_str(&chunk(serde_json::json!({}), Some("stop")));
    }
    sse.push_str(
        "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"fake-model\",\
         \"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":10,\"total_tokens\":110}}\n\n\
         data: [DONE]\n\n",
    );
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
        sse.len()
    );
}

impl Mock {
    fn start() -> Self {
        Self::refusing(None)
    }

    /// A server that answers 401 to requests of the `refuse` method.
    fn refusing(refuse: Option<&'static str>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                std::thread::spawn(move || respond(stream, refuse));
            }
        });
        Self { port }
    }
}

struct Home(PathBuf);

impl Home {
    fn new(mock: &Mock) -> Self {
        static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("wizard-shapes-{}-{seq}", std::process::id()));
        std::fs::create_dir_all(dir.join(".wizard")).expect("home");
        std::fs::write(
            dir.join(".wizard").join("config.toml"),
            format!(
                "model = \"fake-model\"\nactive_provider = \"fake\"\nmode = \"sovereign\"\n\n\
                 [[providers]]\nname = \"fake\"\nkind = \"openai\"\n\
                 base_url = \"http://127.0.0.1:{}/v1\"\nmodel = \"fake-model\"\n\
                 usd_per_mtok_in = 1.0\nusd_per_mtok_out = 2.0\n\n\
                 [update]\nnotify = false\nauto = false\n",
                mock.port
            ),
        )
        .expect("config");
        Self(dir)
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_wizard"))
            .args(args)
            .env("HOME", &self.0)
            .env("USERPROFILE", &self.0)
            .env("WIZARD_HOME", self.0.join(".wizard"))
            .env("CLAUDE_CONFIG_DIR", self.0.join(".claude"))
            .env_remove("WIZARD_MODEL")
            .current_dir(&self.0)
            .output()
            .expect("binary runs")
    }

    fn pipe(&self, args: &[&str], input: &str) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_wizard"))
            .args(args)
            .env("HOME", &self.0)
            .env("USERPROFILE", &self.0)
            .env("WIZARD_HOME", self.0.join(".wizard"))
            .env("CLAUDE_CONFIG_DIR", self.0.join(".claude"))
            .env_remove("WIZARD_MODEL")
            .current_dir(&self.0)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("binary runs");
        let mut stdin = child.stdin.take().expect("stdin");
        stdin.write_all(input.as_bytes()).expect("write input");
        drop(stdin);
        child.wait_with_output().expect("binary exits")
    }

    fn sessions(&self) -> PathBuf {
        self.0.join(".wizard").join("sessions")
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn lines(output: &Output) -> Vec<Value> {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.starts_with('{'))
        .map(|line| serde_json::from_str(line).expect("every line is JSON"))
        .collect()
}

fn kinds(values: &[Value]) -> Vec<String> {
    values
        .iter()
        .map(|value| match value["type"].as_str().unwrap_or("?") {
            "system" => format!("system/{}", value["subtype"].as_str().unwrap_or("")),
            "stream_event" => format!("event/{}", value["event"]["type"].as_str().unwrap_or("")),
            other => other.to_string(),
        })
        .collect()
}

fn exists(dir: &Path, name: &str) -> bool {
    dir.join(name).exists()
}

#[test]
fn stream_json_has_claude_codes_message_shapes() {
    let mock = Mock::start();
    let home = Home::new(&mock);
    let out = home.run(&[
        "-p",
        "echo hi",
        "--output-format",
        "stream-json",
        "--verbose",
    ]);
    let values = lines(&out);
    let types = kinds(&values);
    assert_eq!(
        types.first().map(String::as_str),
        Some("system/init"),
        "{types:?}"
    );
    assert!(
        types
            .windows(3)
            .any(|w| w == ["assistant", "user", "assistant"]),
        "tool_use, tool_result, answer: {types:?}"
    );
    assert_eq!(
        types.last().map(String::as_str),
        Some("result"),
        "{types:?}"
    );

    let tool_use = values
        .iter()
        .find(|v| v["message"]["content"][0]["type"] == "tool_use")
        .expect("a tool_use message");
    let id = &tool_use["message"]["content"][0]["id"];
    assert_eq!(tool_use["message"]["content"][0]["name"], "Bash");
    let tool_result = values
        .iter()
        .find(|v| v["message"]["content"][0]["type"] == "tool_result")
        .expect("a tool_result message");
    assert_eq!(&tool_result["message"]["content"][0]["tool_use_id"], id);

    let result = values.last().expect("result");
    assert_eq!(result["subtype"], "success");
    assert_eq!(result["result"], "done");
    assert_eq!(result["num_turns"], 2);
    assert_eq!(result["usage"]["input_tokens"], 200);
    assert!(result["total_cost_usd"].as_f64().unwrap() > 0.0);
    assert_eq!(result["session_id"], values[0]["session_id"]);
    assert_eq!(result["reason"], "completed");
}

#[test]
fn json_is_the_result_object_with_wizards_keys() {
    let mock = Mock::start();
    let home = Home::new(&mock);
    let out = home.run(&["-p", "say hello", "--output-format", "json"]);
    let values = lines(&out);
    assert_eq!(values.len(), 1);
    let result = &values[0];
    for key in [
        "type",
        "subtype",
        "is_error",
        "duration_ms",
        "num_turns",
        "result",
        "session_id",
        "total_cost_usd",
        "usage",
        "modelUsage",
        "permission_denials",
        "terminal_reason",
        "uuid",
        "reason",
        "turns",
        "steps",
        "tool_calls",
        "errors",
        "text",
    ] {
        assert!(result.get(key).is_some(), "result lacks {key}: {result}");
    }
}

#[test]
fn partial_messages_add_the_stream_events() {
    let mock = Mock::start();
    let home = Home::new(&mock);
    let out = home.run(&[
        "-p",
        "say hello",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
    ]);
    let types = kinds(&lines(&out));
    for expected in [
        "event/message_start",
        "event/content_block_start",
        "event/content_block_delta",
        "event/content_block_stop",
        "event/message_delta",
        "event/message_stop",
    ] {
        assert!(
            types.iter().any(|t| t == expected),
            "no {expected} in {types:?}"
        );
    }
}

#[test]
fn a_tiny_budget_stops_the_run_with_claudes_subtype() {
    let mock = Mock::start();
    let home = Home::new(&mock);
    let out = home.run(&[
        "-p",
        "echo hi",
        "--output-format",
        "json",
        "--max-budget-usd",
        "0.00001",
    ]);
    assert_eq!(out.status.code(), Some(1));
    let result = &lines(&out)[0];
    assert_eq!(result["subtype"], "error_max_budget_usd");
    assert_eq!(result["terminal_reason"], "budget_exhausted");
    assert_eq!(result["is_error"], true);
}

/// Zero rates mean a subscription pays. The tokens still have a list price, and
/// `--max-budget-usd` used to count nothing and never stop such a run.
#[test]
fn a_budget_holds_when_a_subscription_pays() {
    let mock = Mock::start();
    let home = Home::new(&mock);
    let config = home.0.join(".wizard/config.toml");
    let text = std::fs::read_to_string(&config).expect("config");
    let text = text
        .replace("usd_per_mtok_in = 1.0", "usd_per_mtok_in = 0.0")
        .replace("usd_per_mtok_out = 2.0", "usd_per_mtok_out = 0.0")
        .replace("\"fake-model\"", "\"claude-sonnet-5-6\"");
    std::fs::write(&config, text).expect("config");
    let run = |budget: &str| {
        let args = ["-p", "echo hi", "--output-format", "json"];
        let out = home.run(&[&args[..], &["--max-budget-usd", budget]].concat());
        lines(&out)[0].clone()
    };
    assert_eq!(run("0.0000001")["subtype"], "error_max_budget_usd");
    assert!(run("5")["total_cost_usd"].as_f64().expect("a price") > 0.0);
}

/// `-c` used to open whichever id sorted last, and appended to the wrong
/// conversation.
#[test]
fn continue_opens_the_session_written_to_last() {
    let mock = Mock::start();
    let home = Home::new(&mock);
    for args in [
        &["-p", "say one", "--session-id", "aaa"][..],
        &["-p", "say two", "--session-id", "zzz"],
        &["-p", "say three", "--resume", "aaa"],
        &["-p", "say four", "-c"],
    ] {
        let out = home.run(args);
        assert_eq!(out.status.code(), Some(0), "{args:?}");
    }
    let read = |id: &str| {
        std::fs::read_to_string(home.sessions().join(format!("{id}.jsonl"))).expect("session")
    };
    assert!(read("aaa").contains("say four"));
    assert!(!read("zzz").contains("say four"));
}

#[test]
fn session_flags_name_fork_and_discard_sessions() {
    let mock = Mock::start();
    let home = Home::new(&mock);
    let first = home.run(&[
        "-p",
        "say hello",
        "--output-format",
        "json",
        "--session-id",
        "first-1",
        "--name",
        "my work",
    ]);
    assert_eq!(lines(&first)[0]["session_id"], "first-1");
    assert!(exists(&home.sessions(), "first-1.jsonl"));
    assert!(exists(&home.sessions(), "first-1.name"));

    let reuse = home.run(&["-p", "again", "--session-id", "first-1"]);
    assert_eq!(reuse.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&reuse.stderr).contains("already in use"));

    let unknown = home.run(&["-p", "x", "--output-format", "json", "--resume", "nope"]);
    assert_eq!(unknown.status.code(), Some(2));
    assert_eq!(lines(&unknown)[0]["is_error"], true);

    let forked = home.run(&[
        "-p",
        "more",
        "--output-format",
        "json",
        "--resume",
        "my work",
        "--fork-session",
        "--session-id",
        "second-1",
    ]);
    assert_eq!(lines(&forked)[0]["session_id"], "second-1");
    let original = std::fs::read_to_string(home.sessions().join("first-1.jsonl")).unwrap();
    let copy = std::fs::read_to_string(home.sessions().join("second-1.jsonl")).unwrap();
    assert!(
        copy.len() > original.len(),
        "the fork continued; the original did not"
    );

    let gone = home.run(&[
        "-p",
        "bye",
        "--output-format",
        "json",
        "--no-session-persistence",
        "--session-id",
        "gone-1",
    ]);
    assert_eq!(lines(&gone)[0]["session_id"], "gone-1");
    assert!(!exists(&home.sessions(), "gone-1.jsonl"));
}

#[test]
fn json_schema_is_validated_and_reported() {
    let mock = Mock::start();
    let home = Home::new(&mock);
    let out = home.run(&[
        "-p",
        "say hello",
        "--output-format",
        "json",
        "--json-schema",
        r#"{"type":"object","required":["answer"]}"#,
    ]);
    // The mock answers "done", which is not JSON; two retries get the same.
    assert_eq!(out.status.code(), Some(1));
    let result = &lines(&out)[0];
    assert_eq!(result["subtype"], "error_max_structured_output_retries");
    assert_eq!(result["is_error"], true);
}

#[test]
fn json_schema_holds_for_stream_json_input() {
    let mock = Mock::start();
    let home = Home::new(&mock);
    let mut child = Command::new(env!("CARGO_BIN_EXE_wizard"))
        .args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--json-schema",
            r#"{"type":"object","required":["answer"]}"#,
        ])
        .env("HOME", &home.0)
        .env("USERPROFILE", &home.0)
        .env("WIZARD_HOME", home.0.join(".wizard"))
        .current_dir(&home.0)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn");
    writeln!(
        child.stdin.as_mut().expect("stdin"),
        r#"{{"type":"user","message":{{"role":"user","content":"say hello"}}}}"#
    )
    .unwrap();
    drop(child.stdin.take());
    let out = child.wait_with_output().expect("wait");
    assert_eq!(out.status.code(), Some(1));
    let result = lines(&out)
        .into_iter()
        .find(|line| line["type"] == "result")
        .expect("a result line");
    assert_eq!(result["subtype"], "error_max_structured_output_retries");
}

#[test]
fn stream_json_input_is_a_conversation() {
    let mock = Mock::start();
    let home = Home::new(&mock);
    let mut child = Command::new(env!("CARGO_BIN_EXE_wizard"))
        .args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
        ])
        .env("HOME", &home.0)
        .env("USERPROFILE", &home.0)
        .env("WIZARD_HOME", home.0.join(".wizard"))
        .current_dir(&home.0)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn");
    {
        let stdin = child.stdin.as_mut().expect("stdin");
        writeln!(
            stdin,
            r#"{{"type":"control_request","request_id":"r1","request":{{"subtype":"initialize"}}}}"#
        )
        .unwrap();
        writeln!(
            stdin,
            r#"{{"type":"user","message":{{"role":"user","content":"say hello"}}}}"#
        )
        .unwrap();
        writeln!(
            stdin,
            r#"{{"type":"user","message":{{"role":"user","content":"say it again"}}}}"#
        )
        .unwrap();
    }
    drop(child.stdin.take());
    let out = child.wait_with_output().expect("exit");
    let types = kinds(&lines(&out));
    assert_eq!(
        types.first().map(String::as_str),
        Some("control_response"),
        "{types:?}"
    );
    assert_eq!(
        types.iter().filter(|t| *t == "result").count(),
        2,
        "{types:?}"
    );
    assert_eq!(
        types.iter().filter(|t| *t == "system/init").count(),
        2,
        "{types:?}"
    );
}

#[test]
fn stream_json_input_needs_stream_json_output() {
    let mock = Mock::start();
    let home = Home::new(&mock);
    let mut child = Command::new(env!("CARGO_BIN_EXE_wizard"))
        .args([
            "--print",
            "--input-format",
            "stream-json",
            "--output-format",
            "json",
        ])
        .env("HOME", &home.0)
        .env("USERPROFILE", &home.0)
        .env("WIZARD_HOME", home.0.join(".wizard"))
        .current_dir(&home.0)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn");
    drop(child.stdin.take());
    let out = child.wait_with_output().expect("exit");
    // a bad flag, like any other
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("requires output-format=stream-json"));
}

#[test]
fn continuing_nothing_is_said() {
    let mock = Mock::start();
    let home = Home::new(&mock);
    let said = |args: &[&str]| {
        let out = home.run(args);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        String::from_utf8_lossy(&out.stderr).contains("no conversation here to continue")
    };
    assert!(said(&["-c", "-p", "hello"]));
    assert!(!said(&["-c", "-p", "hello again"]));
}

fn bash_result(values: &[Value]) -> (bool, String) {
    let result = values
        .iter()
        .find(|v| v["message"]["content"][0]["type"] == "tool_result")
        .expect("a tool_result message");
    let block = &result["message"]["content"][0];
    (
        block["is_error"].as_bool().unwrap_or(false),
        block["content"].to_string(),
    )
}

#[test]
fn a_claude_code_permissions_block_alone_does_not_stop_a_run() {
    let mock = Mock::start();
    let home = Home::new(&mock);
    std::fs::create_dir_all(home.0.join(".claude")).expect("claude dir");
    std::fs::write(
        home.0.join(".claude").join("settings.json"),
        r#"{"permissions":{"deny":["Bash"],"defaultMode":"dontAsk"}}"#,
    )
    .expect("settings");
    let out = home.run(&[
        "-p",
        "echo hi",
        "--output-format",
        "stream-json",
        "--verbose",
    ]);
    let (is_error, text) = bash_result(&lines(&out));
    assert!(!is_error, "{text}");
    assert!(text.contains("hi"), "the command ran: {text}");
}

#[test]
fn a_flag_turns_permissions_on_and_every_settings_layer_applies() {
    let mock = Mock::start();
    let home = Home::new(&mock);
    std::fs::create_dir_all(home.0.join(".claude")).expect("claude dir");
    std::fs::write(
        home.0.join(".claude").join("settings.json"),
        r#"{"permissions":{"deny":["Bash"]}}"#,
    )
    .expect("settings");
    let out = home.run(&[
        "-p",
        "echo hi",
        "--permission-mode",
        "bypassPermissions",
        "--output-format",
        "stream-json",
        "--verbose",
    ]);
    let (is_error, text) = bash_result(&lines(&out));
    assert!(
        is_error,
        "the deny rule applies once permissions are on: {text}"
    );
    assert!(text.contains("denied"), "{text}");
}

/// A reply the loop asks past (here: over a background command still running)
/// is not the answer, and it does not run into the one that is.
#[test]
fn replies_before_the_last_one_are_not_part_of_the_answer() {
    let mock = Mock::start();
    let home = Home::new(&mock);
    let run =
        |format: &str| home.run(&["-p", "serve in the background", "--output-format", format]);

    let text = run("text");
    assert_eq!(String::from_utf8_lossy(&text.stdout), "It finished.\n");

    let json = lines(&run("json")).pop().expect("a result");
    assert_eq!(json["result"], "It finished.");
    assert_eq!(json["text"], "Started it.\n\nI will wait.\n\nIt finished.");

    let stream = lines(&run("stream-json"));
    let said: Vec<(&str, &Value)> = stream
        .iter()
        .filter(|v| v["message"]["content"][0]["type"] == "text")
        .map(|v| {
            (
                v["message"]["content"][0]["text"].as_str().unwrap_or(""),
                &v["message"]["id"],
            )
        })
        .collect();
    let words: Vec<&str> = said.iter().map(|(text, _)| *text).collect();
    assert_eq!(words, ["Started it.", "I will wait.", "It finished."]);
    assert!(
        said[0].1 != said[1].1 && said[1].1 != said[2].1,
        "each reply is a message of its own: {said:?}"
    );
    assert_eq!(stream.last().expect("result")["result"], "It finished.");
}

/// The completion review runs on another model. It is priced and listed as
/// that model, and `wizard usage` counts it too.
#[test]
fn the_review_is_billed_as_the_model_it_ran_on() {
    let mock = Mock::start();
    let home = Home::new(&mock);
    let config = home.0.join(".wizard").join("config.toml");
    let text = std::fs::read_to_string(&config)
        .expect("config")
        .replace("fake-model", "claude-sonnet-5-6")
        .replace("usd_per_mtok_in = 1.0\nusd_per_mtok_out = 2.0\n", "");
    std::fs::write(
        &config,
        format!("review_model = \"claude-haiku-5-5\"\n{text}"),
    )
    .expect("config");

    let out = home.run(&["-p", "write the note", "--output-format", "json"]);
    let result = lines(&out).pop().expect("a result");
    // Two calls of 100 in and 10 out at $2 and $10, one at $0.10 and $0.50.
    let (main, review) = (2.0 * 300e-6, 15e-6);
    let models = &result["modelUsage"];
    let near = |value: &Value, want: f64| (value.as_f64().unwrap_or(-1.0) - want).abs() < 1e-12;
    assert!(
        near(&models["claude-sonnet-5-6"]["costUSD"], main),
        "{result}"
    );
    assert!(
        near(&models["claude-haiku-5-5"]["costUSD"], review),
        "{result}"
    );
    assert!(near(&result["total_cost_usd"], main + review), "{result}");

    let log = std::fs::read_to_string(home.0.join(".wizard").join("usage.jsonl")).expect("log");
    let records: Vec<Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).expect("a record"))
        .collect();
    let models: Vec<&str> = records.iter().filter_map(|r| r["model"].as_str()).collect();
    assert_eq!(models, ["claude-sonnet-5-6", "claude-haiku-5-5"]);
    let logged: f64 = records.iter().filter_map(|r| r["cost_usd"].as_f64()).sum();
    assert!((logged - main - review).abs() < 1e-12, "{log}");
}

#[test]
fn a_stream_json_line_that_is_not_json_is_named() {
    let mock = Mock::start();
    let home = Home::new(&mock);
    let args = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
    ];
    let alone = home.pipe(&args, "not json\n");
    let said = String::from_utf8_lossy(&alone.stderr);
    assert!(
        said.contains("input line 1") && said.contains("not json"),
        "{said}"
    );
    assert_eq!(alone.status.code(), Some(1), "{said}");

    let user = r#"{"type":"user","message":{"role":"user","content":"hello"}}"#;
    let among = home.pipe(&args, &format!("\n{{broken\n{user}\n"));
    let said = String::from_utf8_lossy(&among.stderr);
    assert!(said.contains("input line 2"), "{said}");
    assert_eq!(among.status.code(), Some(0), "{said}");
    assert!(
        lines(&among).iter().any(|line| line["type"] == "result"),
        "the good line still ran"
    );
}

#[test]
fn a_refused_key_gives_the_status_in_the_result() {
    // At the start-up check, and at the model call after it passed.
    for method in ["GET", "POST"] {
        let mock = Mock::refusing(Some(method));
        let home = Home::new(&mock);
        let output = home.run(&["-p", "hello", "--output-format", "json"]);
        let result = &lines(&output)[0];
        assert_eq!(result["is_error"], true, "{method}: {result}");
        assert_eq!(result["api_error_status"], 401, "{method}: {result}");
    }
}

#[test]
fn a_state_dir_that_cannot_be_read_is_not_called_a_first_run() {
    let mock = Mock::start();
    let home = Home::new(&mock);
    let file = home.0.join("a-file");
    std::fs::write(&file, "").expect("file");
    let output = Command::new(env!("CARGO_BIN_EXE_wizard"))
        .args(["-p", "hello"])
        .env("HOME", &home.0)
        .env("USERPROFILE", &home.0)
        .env("WIZARD_HOME", &file)
        .current_dir(&home.0)
        .output()
        .expect("binary runs");
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(said.contains("is a file"), "{said}");
    assert!(!said.contains("no config yet"), "{said}");
    assert!(!output.status.success());
}

/// `wizard` hands its command line to the look, and the look's `wizard acp` has
/// to run on it: the model and effort, and above all the deny rules.
#[cfg(unix)]
#[test]
fn a_looks_acp_runs_on_the_flags_of_the_wizard_that_started_it() {
    let mock = Mock::start();
    let home = Home::new(&mock);
    let flags = serde_json::json!({"hidden": [], "args": [
        "wizard", "--model", "run-model", "--effort", "low",
        "--disallowedTools", "Bash(echo:*)", "--gate", "true",
    ]});
    let mut child = Command::new(env!("CARGO_BIN_EXE_wizard"))
        .arg("acp")
        .env("HOME", &home.0)
        .env("USERPROFILE", &home.0)
        .env("WIZARD_HOME", home.0.join(".wizard"))
        .env("CLAUDE_CONFIG_DIR", home.0.join(".claude"))
        .env("WIZARD_RUN_FLAGS", flags.to_string())
        .env_remove("WIZARD_MODEL")
        .current_dir(&home.0)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("wizard acp starts");
    let mut stdin = child.stdin.take().expect("stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout")).lines();
    let mut heard = String::new();
    let mut request = |id: u64, method: &str, params: Value| -> Value {
        let frame =
            serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(stdin, "{frame}").expect("write");
        loop {
            let line = stdout.next().expect("a reply").expect("readable");
            heard.push_str(&line);
            let value: Value = serde_json::from_str(&line).expect("json");
            if value["id"] == id && value.get("method").is_none() {
                return value;
            }
        }
    };
    request(
        1,
        "initialize",
        serde_json::json!({"protocolVersion": 1, "clientCapabilities": {}}),
    );
    let session = request(
        2,
        "session/new",
        serde_json::json!({"cwd": home.0, "mcpServers": []}),
    );
    let id = session["result"]["sessionId"].clone();
    let current = |answer: &Value, option: &str| {
        answer["result"]["configOptions"]
            .as_array()
            .and_then(|all| all.iter().find(|o| o["id"] == option))
            .map(|o| o["currentValue"].clone())
            .unwrap_or_default()
    };
    assert_eq!(current(&session, "model"), "fake/run-model", "{session}");
    assert_eq!(current(&session, "thought_level"), "low", "{session}");
    request(
        3,
        "session/prompt",
        serde_json::json!({"sessionId": id, "prompt": [{"type": "text", "text": "echo hi"}]}),
    );
    // Picking a default writes that setting and none of the run's.
    request(
        4,
        "session/set_config_option",
        serde_json::json!({"sessionId": id, "configId": "thought_level", "value": "high",
            "_meta": {"wizard": {"saveDefault": true}}}),
    );
    let _ = child.kill();
    let _ = child.wait();

    let log = std::fs::read_dir(home.sessions())
        .expect("sessions")
        .flatten()
        .find(|entry| entry.path().extension().is_some_and(|e| e == "jsonl"))
        .map(|entry| std::fs::read_to_string(entry.path()).expect("session"))
        .expect("a session file");
    assert!(log.contains("has been denied"), "{log}");
    assert!(
        heard.contains("--gate only works with -p"),
        "an ignored flag is named: {heard}"
    );
    let config = std::fs::read_to_string(home.0.join(".wizard/config.toml")).expect("config");
    assert!(config.contains("reasoning_effort = \"high\""), "{config}");
    assert!(!config.contains("run-model"), "{config}");
}

#[test]
fn settings_that_cannot_be_read_are_named_and_stop_a_run_that_lost_rules() {
    let mock = Mock::start();
    let home = Home::new(&mock);
    let settings = home.0.join(".wizard/settings.json");
    let said = |output: &Output| String::from_utf8_lossy(&output.stderr).into_owned();

    std::fs::write(&settings, r#"{"permissions":{"deny":["Bash(echo:*)"],}}"#).expect("write");
    let output = home.run(&["-p", "echo hi"]);
    assert!(
        !output.status.success() && output.stdout.is_empty(),
        "{}",
        said(&output)
    );
    assert!(
        said(&output).contains("settings.json:1:41: trailing comma"),
        "{}",
        said(&output)
    );
    let doctor = home.run(&["doctor"]);
    let report = String::from_utf8_lossy(&doctor.stdout);
    assert!(
        report.contains("settings.json:1:41: trailing comma"),
        "{report}"
    );

    // A rule that cannot be understood is as lost as the file.
    std::fs::write(&settings, r#"{"permissions":{"deny":"Bash(echo:*)"}}"#).expect("write");
    let output = home.run(&["-p", "echo hi"]);
    assert!(
        said(&output).contains("permissions.deny is not a list"),
        "{}",
        said(&output)
    );
    assert!(!output.status.success());
    std::fs::remove_file(&settings).expect("remove");

    // A repository's broken file is said, and the run goes on.
    std::fs::create_dir(home.0.join(".claude")).expect("mkdir");
    std::fs::write(home.0.join(".claude/settings.local.json"), "{,").expect("write");
    let output = Command::new(env!("CARGO_BIN_EXE_wizard"))
        .args(["-p", "hello"])
        .env("HOME", &home.0)
        .env("USERPROFILE", &home.0)
        .env("WIZARD_HOME", home.0.join(".wizard"))
        .env("CLAUDE_CONFIG_DIR", home.0.join("claude-home"))
        .env_remove("WIZARD_MODEL")
        .current_dir(&home.0)
        .output()
        .expect("binary runs");
    assert!(output.status.success(), "{}", said(&output));
    assert!(
        said(&output).contains("settings.local.json:1:2"),
        "{}",
        said(&output)
    );

    for (value, names) in [
        ("/no/such.json", "--settings /no/such.json: "),
        (
            "{\"a\":1,}",
            "--settings (the JSON given):1:8: trailing comma",
        ),
    ] {
        let output = home.run(&["-p", "hello", "--settings", value]);
        assert_eq!(output.status.code(), Some(2), "{}", said(&output));
        assert!(said(&output).contains(names), "{}", said(&output));
    }
    let output = home.run(&["-p", "hello", "--disallowedTools", "Bash(rm:*"]);
    assert_eq!(output.status.code(), Some(2), "{}", said(&output));
    assert!(
        said(&output).contains("no closing parenthesis"),
        "{}",
        said(&output)
    );
}

/// What a look sends for "send this now": the message, then the background request.
#[test]
fn a_looks_send_now_holds_back_the_steps_other_commands() {
    let mock = Mock::start();
    let home = Home::new(&mock);
    let mut child = Command::new(env!("CARGO_BIN_EXE_wizard"))
        .arg("acp")
        .env("HOME", &home.0)
        .env("USERPROFILE", &home.0)
        .env("WIZARD_HOME", home.0.join(".wizard"))
        .env("CLAUDE_CONFIG_DIR", home.0.join(".claude"))
        .env_remove("WIZARD_MODEL")
        .current_dir(&home.0)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("wizard acp starts");
    let mut stdin = child.stdin.take().expect("stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout")).lines();
    let mut send = |frame: Value| writeln!(stdin, "{frame}").expect("write");
    let mut until = |wanted: &dyn Fn(&Value) -> bool| loop {
        let line = stdout.next().expect("a reply").expect("readable");
        let value: Value = serde_json::from_str(&line).expect("json");
        if wanted(&value) {
            return value;
        }
    };
    send(
        serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": 1, "clientCapabilities": {}}}),
    );
    until(&|v| v["id"] == 1);
    send(
        serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "session/new",
        "params": {"cwd": home.0, "mcpServers": []}}),
    );
    let id = until(&|v| v["id"] == 2)["result"]["sessionId"].clone();
    send(
        serde_json::json!({"jsonrpc": "2.0", "id": 3, "method": "session/prompt",
        "params": {"sessionId": id, "prompt": [{"type": "text", "text": "nap then mark"}]}}),
    );
    until(&|v| v["params"]["update"]["sessionUpdate"] == "tool_call");
    // the call is announced just before its command starts waiting
    std::thread::sleep(std::time::Duration::from_secs(1));
    send(
        serde_json::json!({"jsonrpc": "2.0", "method": "_wizard/steer",
        "params": {"sessionId": id, "text": "look at this"}}),
    );
    send(
        serde_json::json!({"jsonrpc": "2.0", "method": "_wizard/background",
        "params": {"sessionId": id}}),
    );
    until(&|v| v["id"] == 3 && v.get("method").is_none());
    let _ = child.kill();
    let _ = child.wait();

    assert!(!exists(&home.0, "marked"), "the second command ran");
    let log = std::fs::read_dir(home.sessions())
        .expect("sessions")
        .flatten()
        .find(|entry| entry.path().extension().is_some_and(|e| e == "jsonl"))
        .map(|entry| std::fs::read_to_string(entry.path()).expect("session"))
        .expect("a session file");
    assert!(log.contains("asked for it to be read"), "{log}");
}

#[test]
fn flags_that_would_be_dropped_are_named() {
    let mock = Mock::start();
    let home = Home::new(&mock);
    std::fs::write(home.0.join("bad.json"), "{").expect("file");
    for (flag, value) in [
        ("--effort", "bogus"),
        ("--system-prompt-file", "gone.md"),
        ("--append-system-prompt-file", "gone.md"),
        ("--mcp-config", "gone.json"),
        ("--mcp-config", "bad.json"),
        ("--add-dir", "gone"),
    ] {
        let out = home.run(&["-p", "say hi", flag, value]);
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{flag} {value}: {said}");
        assert!(said.contains(flag) && said.contains(value), "{said}");
    }
    let out = home.run(&[
        "-p",
        "say hi",
        "--tools",
        "Read,Nonsense",
        "--effort",
        "max",
    ]);
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}");
    assert!(said.contains("Nonsense is not a built-in tool"), "{said}");

    // What a run offers is known by name.
    let out = home.run(&["-p", "say hi", "--output-format", "stream-json"]);
    let init = &lines(&out)[0];
    let tools: Vec<&str> = init["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(tools.len() > 10, "{init}");
    let out = home.run(&["-p", "say hi", "--tools", &tools.join(",")]);
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(!said.contains("not a built-in tool"), "{said}");
    assert!(!said.contains("Read is not"), "{said}");
}

/// Fast mode is billed at twice the model's rates, and the reply says which tier
/// served it.
#[test]
fn a_reply_served_in_fast_mode_is_priced_as_fast() {
    for (speed, usd) in [("fast", 12.0), ("standard", 6.0)] {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut request = [0u8; 65536];
                let _ = stream.read(&mut request);
                let events = [
                    serde_json::json!({"type": "message_start", "message": {
                        "model": "claude-opus-5-5",
                        "usage": {"input_tokens": 1_000_000, "speed": speed}}}),
                    serde_json::json!({"type": "content_block_start", "index": 0,
                        "content_block": {"type": "text", "text": ""}}),
                    serde_json::json!({"type": "content_block_delta", "index": 0,
                        "delta": {"type": "text_delta", "text": "done"}}),
                    serde_json::json!({"type": "message_delta",
                        "delta": {"stop_reason": "end_turn"},
                        "usage": {"output_tokens": 100_000}}),
                    serde_json::json!({"type": "message_stop"}),
                ];
                let sse: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                    sse.len()
                );
            }
        });
        let home = Home::new(&Mock { port });
        std::fs::write(
            home.0.join(".wizard/config.toml"),
            format!(
                "model = \"claude-opus-5-5\"\nactive_provider = \"fake\"\n\n\
                 [[providers]]\nname = \"fake\"\nkind = \"anthropic\"\n\
                 base_url = \"http://127.0.0.1:{port}\"\nmodel = \"claude-opus-5-5\"\n\
                 api_key_env = \"FAKE_KEY\"\n\n[update]\nnotify = false\nauto = false\n"
            ),
        )
        .expect("config");
        let out = Command::new(env!("CARGO_BIN_EXE_wizard"))
            .args(["-p", "say done", "--output-format", "json"])
            .env("HOME", &home.0)
            .env("USERPROFILE", &home.0)
            .env("WIZARD_HOME", home.0.join(".wizard"))
            .env("CLAUDE_CONFIG_DIR", home.0.join(".claude"))
            .env("FAKE_KEY", "k")
            .env_remove("WIZARD_MODEL")
            .current_dir(&home.0)
            .output()
            .expect("binary runs");
        let result = lines(&out).pop().expect("a result");
        assert_eq!(result["total_cost_usd"], usd, "{speed}: {result}");
        assert_eq!(result["usage"]["speed"], speed, "{result}");
        let log = std::fs::read_to_string(home.0.join(".wizard/usage.jsonl")).expect("usage log");
        let logged: Value = serde_json::from_str(log.trim()).expect("one line");
        assert_eq!(logged["cost_usd"], usd, "{speed}: {log}");
    }
}

#[test]
fn a_task_in_plain_words_runs_without_a_terminal() {
    let mock = Mock::start();
    let home = Home::new(&mock);
    let config = home.0.join(".wizard/config.toml");
    let text = std::fs::read_to_string(&config).expect("config");
    std::fs::write(&config, text.replace("mode = \"sovereign\"\n", "")).expect("config");
    let out = home.run(&["say", "something"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "done");
}

#[test]
fn doctor_shows_a_bad_config_once() {
    let mock = Mock::start();
    let home = Home::new(&mock);
    std::fs::write(home.0.join(".wizard/config.toml"), "mode = \n").expect("config");
    let said = String::from_utf8_lossy(&home.run(&["doctor"]).stdout).into_owned();
    assert_eq!(said.matches("TOML parse error").count(), 1, "{said}");
}

#[test]
fn reasoning_tokens_are_in_the_result() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut request = [0u8; 65536];
            let _ = stream.read(&mut request);
            let done = chunk(serde_json::json!({"content": "done"}), Some("stop"));
            let usage = serde_json::json!({"id": "x", "object": "chat.completion.chunk",
                "created": 1, "model": "fake-model", "choices": [],
                "usage": {"prompt_tokens": 100, "completion_tokens": 30, "total_tokens": 130,
                    "completion_tokens_details": {"reasoning_tokens": 24}}});
            let sse = format!("{done}data: {usage}\n\ndata: [DONE]\n\n");
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                sse.len()
            );
        }
    });
    let home = Home::new(&Mock { port });
    let out = home.run(&["-p", "say done", "--output-format", "json"]);
    let result = lines(&out).pop().expect("a result");
    let used = &result["modelUsage"]["fake-model"];
    assert_eq!(used["thinkingTokens"], 24, "{result}");
    assert_eq!(
        result["usage"]["output_tokens_details"]["thinking_tokens"],
        24
    );
}

/// The notice printed the response body as JSON, and for a dead server the URL and the error
/// once per layer.
#[test]
fn a_model_that_does_not_start_is_said_in_words_before_the_fallback() {
    let refused = Mock::refusing(Some("GET"));
    // nothing listens on port 1
    for mock in [refused, Mock { port: 1 }] {
        let home = Home::new(&mock);
        let out = home.run(&["-p", "say hi", "--fallback-model", "other"]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        let notice = stderr
            .lines()
            .find(|line| line.contains("did not start"))
            .unwrap_or_else(|| panic!("{stderr}"));
        assert!(notice.ends_with("; trying other"), "{notice}");
        assert!(!notice.contains('{'), "{notice}");
        let url = format!("127.0.0.1:{}/", mock.port);
        assert_eq!(notice.matches(&url).count(), 1, "{notice}");
    }
}
