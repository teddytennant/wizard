//! `--fallback-model` against a mock OpenAI server on which some models are
//! down: a later model answers, and when none does the run ends the way it
//! does without the flag.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

use serde_json::Value;

/// Requests per model: `up` answers `done`, `cut` drops the connection half
/// way through its reply, anything else is a 500.
type Asked = Arc<Mutex<Vec<String>>>;

fn respond(mut stream: TcpStream, asked: &Asked) {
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
    let reply = |stream: &mut TcpStream, status: &str, kind: &str, body: &str, extra: usize| {
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len() + extra
        );
    };
    if request_line.starts_with("GET") {
        let json = r#"{"object":"list","data":[{"id":"down","object":"model","created":1}]}"#;
        return reply(&mut stream, "200 OK", "application/json", json, 0);
    }
    let request: Value = serde_json::from_slice(&body).unwrap_or_default();
    let model = request["model"].as_str().unwrap_or_default().to_string();
    asked.lock().expect("asked").push(model.clone());
    let text = |content: &str| {
        let chunk = serde_json::json!({
            "id": "x", "object": "chat.completion.chunk", "created": 1, "model": "fake",
            "choices": [{"index": 0, "delta": {"content": content}, "finish_reason": null}],
        });
        format!("data: {chunk}\n\n")
    };
    match model.as_str() {
        "up" => {
            let sse = format!("{}data: [DONE]\n\n", text("done"));
            reply(&mut stream, "200 OK", "text/event-stream", &sse, 0);
        }
        "cut" => reply(
            &mut stream,
            "200 OK",
            "text/event-stream",
            &text("half a sente"),
            100,
        ),
        _ => {
            let json = r#"{"error":{"message":"the server is on fire"}}"#;
            reply(
                &mut stream,
                "500 Internal Server Error",
                "application/json",
                json,
                0,
            );
        }
    }
}

struct Fixture {
    home: PathBuf,
    asked: Asked,
}

impl Fixture {
    /// A scratch home whose provider is the mock, on `model`.
    fn new(model: &str) -> Self {
        static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let asked = Asked::default();
        let shared = Arc::clone(&asked);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let asked = Arc::clone(&shared);
                std::thread::spawn(move || respond(stream, &asked));
            }
        });
        let home =
            std::env::temp_dir().join(format!("wizard-fallback-{}-{seq}", std::process::id()));
        std::fs::create_dir_all(home.join(".wizard")).expect("home");
        std::fs::write(
            home.join(".wizard").join("config.toml"),
            format!(
                "model = \"{model}\"\nactive_provider = \"fake\"\n\
                 retry_base_secs = 0\nretry_max_secs = 0\n\n\
                 [[providers]]\nname = \"fake\"\nkind = \"openai\"\n\
                 base_url = \"http://127.0.0.1:{port}/v1\"\nmodel = \"{model}\"\n\n\
                 [update]\nnotify = false\nauto = false\n"
            ),
        )
        .expect("config");
        Self { home, asked }
    }

    fn run(&self, args: &[&str], input: &str) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_wizard"))
            .args(args)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("WIZARD_HOME", self.home.join(".wizard"))
            .env("CLAUDE_CONFIG_DIR", self.home.join(".claude"))
            .env_remove("WIZARD_MODEL")
            .env_remove("OPENAI_API_KEY")
            .current_dir(&self.home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("binary runs");
        let mut stdin = child.stdin.take().expect("stdin");
        stdin.write_all(input.as_bytes()).expect("write input");
        drop(stdin);
        child.wait_with_output().expect("binary exits")
    }

    fn times(&self, model: &str) -> usize {
        let asked = self.asked.lock().expect("asked");
        asked.iter().filter(|asked| *asked == model).count()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

fn result_of(output: &Output) -> Value {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|line| line["type"] == "result")
        .unwrap_or_else(|| panic!("no result: {output:?}"))
}

#[test]
fn a_total_outage_ends_the_same_with_a_fallback_as_without() {
    for format in ["text", "json", "stream-json"] {
        let args = ["-p", "x", "--output-format", format, "--verbose"];
        let alone = Fixture::new("down");
        let without = alone.run(&args, "");
        let tries = alone.times("down");
        assert_eq!(without.status.code(), Some(1), "{without:?}");

        let both = Fixture::new("down");
        let with = both.run(
            &[&args[..], &["--fallback-model", "also-down"]].concat(),
            "",
        );
        assert_eq!(with.status.code(), Some(1), "{format}: {with:?}");
        // The last model gets what it would get on its own, the one before it
        // only long enough to tell that it is down.
        assert_eq!(both.times("also-down"), tries, "{format}");
        assert_eq!(both.times("down"), 2, "{format}");

        let gave_up = format!("gave up after {tries} attempts");
        if format == "text" {
            let said = String::from_utf8_lossy(&with.stderr);
            assert!(said.contains(&gave_up), "{said}");
            assert!(said.contains("the server is on fire"), "{said}");
            assert!(!said.contains("[stopped"), "{said}");
        } else {
            for output in [&without, &with] {
                let result = result_of(output);
                assert_eq!(result["is_error"], true, "{result}");
                assert_eq!(result["api_error_status"], 500, "{result}");
                let said = result["result"].as_str().unwrap_or_default();
                assert!(said.contains(&gave_up), "{result}");
            }
        }
    }
}

#[test]
fn a_fallback_answers_for_a_model_that_is_down() {
    for primary in ["down", "cut"] {
        let fixture = Fixture::new(primary);
        let output = fixture.run(&["-p", "x", "--fallback-model", "up"], "");
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "done\n");
        assert_eq!(fixture.times(primary), 2);

        let fixture = Fixture::new(primary);
        let args = [
            "-p",
            "x",
            "--fallback-model",
            "up",
            "--output-format",
            "json",
        ];
        let result = result_of(&fixture.run(&args, ""));
        assert_eq!(result["is_error"], false, "{result}");
        assert_eq!(result["result"], "done", "{result}");
    }
}

#[test]
fn a_switch_says_why_once_and_not_as_an_error_first() {
    let fixture = Fixture::new("down");
    let output = fixture.run(&["-p", "x", "--fallback-model", "up"], "");
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(!said.contains("error:"), "{said}");
    assert_eq!(said.matches("the server is on fire").count(), 1, "{said}");
    assert!(
        said.contains("switching to the fallback model up"),
        "{said}"
    );
}

#[test]
fn stream_input_without_a_fallback_gets_every_retry() {
    let alone = Fixture::new("down");
    alone.run(&["-p", "x"], "");
    let fixture = Fixture::new("down");
    let args = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
    ];
    let user = r#"{"type":"user","message":{"role":"user","content":"x"}}"#;
    let output = fixture.run(&args, &format!("{user}\n"));
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(fixture.times("down"), alone.times("down"));
    assert_eq!(result_of(&output)["api_error_status"], 500);
}
