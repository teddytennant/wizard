//! The terminal UI as a real process on a pseudo-terminal: what it draws when
//! it reopens a session, what it leaves the terminal in when a signal ends it,
//! and `-p`, which does not open it at all.

use std::io::{Read, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::print_streams::{Mock, Reply};

struct Home(PathBuf);

impl Home {
    fn new(mock: &Mock) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("wizard-tty-{}-{seq}", std::process::id()));
        std::fs::create_dir_all(dir.join(".wizard")).expect("home");
        std::fs::write(
            dir.join(".wizard").join("config.toml"),
            format!(
                "model = \"fake-model\"\nactive_provider = \"fake\"\n\n\
                 [[providers]]\nname = \"fake\"\nkind = \"openai\"\n\
                 base_url = \"http://127.0.0.1:{}/v1\"\nmodel = \"fake-model\"\n\n\
                 [update]\nnotify = false\nauto = false\n\n[ui]\nskin = \"codex\"\n",
                mock.port
            ),
        )
        .expect("config");
        Self(dir)
    }

    /// `wizard` with `args`, drawing codex in process: no `wizard-ui-*` on
    /// `PATH`, so an installed look cannot answer for it.
    fn command(&self, args: &[&str]) -> Command {
        self.command_of(Path::new(env!("CARGO_BIN_EXE_wizard")), args)
    }

    /// The same, for a copy of `wizard` somewhere else.
    fn command_of(&self, wizard: &Path, args: &[&str]) -> Command {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let dirs = std::env::split_paths(&path).filter(|dir| !dir.join("wizard-ui-codex").exists());
        let mut command = Command::new(wizard);
        command
            .args(args)
            .env_clear()
            .env("PATH", std::env::join_paths(dirs).expect("PATH"))
            .env("TERM", "xterm-256color")
            .env("HOME", &self.0)
            .env("USERPROFILE", &self.0)
            .env("WIZARD_HOME", self.0.join(".wizard"))
            .env("CLAUDE_CONFIG_DIR", self.0.join(".claude"))
            .current_dir(&self.0);
        command
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A child on its own pseudo-terminal, and everything it has written there.
struct Tty {
    child: Child,
    output: Arc<Mutex<Vec<u8>>>,
    master: OwnedFd,
}

impl Tty {
    fn spawn(mut command: Command) -> Self {
        let (mut master, mut slave) = (0, 0);
        let size = libc::winsize {
            ws_row: 30,
            ws_col: 100,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: the out-pointers are valid, and null asks for no name and
        // default terminal settings.
        let rc = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                &size,
            )
        };
        assert_eq!(rc, 0, "openpty");
        // SAFETY: openpty just returned these two descriptors to us.
        let (master, slave) =
            unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
        let tty = |fd: &OwnedFd| Stdio::from(fd.try_clone().expect("dup"));
        command
            .stdin(tty(&slave))
            .stdout(tty(&slave))
            .stderr(tty(&slave));
        // SAFETY: setsid and ioctl are async-signal-safe. The child leads a
        // new session whose controlling terminal is the pty, as in a shell.
        unsafe {
            use std::os::unix::process::CommandExt;
            command.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        // a test that just wrote a script can find it busy while another one forks
        let child = loop {
            match command.spawn() {
                Err(err) if err.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                spawned => break spawned.expect("wizard starts"),
            }
        };
        drop(slave);
        let output = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&output);
        let mut reader = std::fs::File::from(master.try_clone().expect("dup"));
        std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            while let Ok(n) = reader.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                sink.lock().unwrap().extend_from_slice(&chunk[..n]);
            }
        });
        Self {
            child,
            output,
            master,
        }
    }

    fn written(&self) -> String {
        String::from_utf8_lossy(&self.output.lock().unwrap()).into_owned()
    }

    /// Wait until the screen has shown `text`.
    fn wait_for(&self, text: &str) {
        let began = Instant::now();
        while !self.written().contains(text) {
            assert!(
                began.elapsed() < Duration::from_secs(20),
                "{text:?} never appeared in {:?}",
                self.written()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn press(&self, keys: &str) {
        let mut master = std::fs::File::from(self.master.try_clone().expect("dup"));
        master.write_all(keys.as_bytes()).expect("keys");
    }

    fn signal(&self, signo: i32) {
        // SAFETY: a plain kill(2) of our own child.
        let rc = unsafe { libc::kill(self.child.id() as i32, signo) };
        assert_eq!(rc, 0);
    }

    /// The exit code, or `None` when a signal killed it.
    fn exit_code(&mut self) -> Option<i32> {
        let began = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().expect("wait") {
                return status.code();
            }
            assert!(
                began.elapsed() < Duration::from_secs(20),
                "wizard did not exit"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Tty {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The modes `setup_terminal` turns on, as the sequences that turn them off.
const RESTORED: [&str; 3] = [
    "\x1b[?1049l", // alternate screen
    "\x1b[?1000l", // mouse reporting
    "\x1b[?2004l", // bracketed paste
];

/// Killing `wizard` while a look runs reaches the look, so it can put the
/// terminal back, and `wizard` exits like the signal once it has.
#[test]
fn a_signal_to_wizard_reaches_the_look_it_started() {
    for (signo, code, name) in [(libc::SIGTERM, 143, "TERM"), (libc::SIGHUP, 129, "HUP")] {
        let mock = Mock::start(Vec::new());
        let home = Home::new(&mock);
        let looks = home.0.join("looks");
        std::fs::create_dir_all(&looks).expect("looks dir");
        let look = looks.join("wizard-tui");
        std::fs::write(
            &look,
            "#!/bin/sh\ntrap 'echo restored; exit 0' TERM HUP\necho look up\n\
             while :; do sleep 0.05; done\n",
        )
        .expect("write the look");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&look, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let config = home.0.join(".wizard/config.toml");
        let text = std::fs::read_to_string(&config).expect("config");
        std::fs::write(
            &config,
            text.replace("skin = \"codex\"", "skin = \"wizard\""),
        )
        .expect("config");
        // wizard looks beside itself first, and a build of `looks/` into this target dir
        // leaves a real `wizard-tui` next to it; a copy of wizard beside the fake look
        // is the one that finds the fake.
        let wizard = looks.join("wizard");
        std::fs::copy(env!("CARGO_BIN_EXE_wizard"), &wizard).expect("copy wizard");
        let mut command = home.command_of(&wizard, &[]);
        let path = std::env::var_os("PATH").expect("PATH");
        let mut dirs = vec![looks];
        dirs.extend(std::env::split_paths(&path));
        command.env("PATH", std::env::join_paths(dirs).expect("PATH"));
        let mut tty = Tty::spawn(command);
        tty.wait_for("look up");
        tty.signal(signo);
        assert_eq!(tty.exit_code(), Some(code), "signal {name}");
        tty.wait_for("restored");
    }
}

/// `wizard` set to start the Wizard TUI, with `looks` as the scripts that stand in for the looks.
fn with_looks(home: &Home, looks: &[(&str, &str)]) -> Command {
    let dir = home.0.join("looks");
    std::fs::create_dir_all(&dir).expect("looks dir");
    for (name, script) in looks {
        use std::os::unix::fs::PermissionsExt;
        let look = dir.join(name);
        std::fs::write(&look, format!("#!/bin/sh\n{script}\n")).expect("write the look");
        std::fs::set_permissions(&look, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let config = home.0.join(".wizard/config.toml");
    let text = std::fs::read_to_string(&config).expect("config");
    let text = text.replace("skin = \"codex\"", "skin = \"wizard\"");
    std::fs::write(&config, text).expect("config");
    // beside a copy of wizard, where it looks before a real look built into this target dir
    let wizard = dir.join("wizard");
    std::fs::copy(env!("CARGO_BIN_EXE_wizard"), &wizard).expect("copy wizard");
    home.command_of(&wizard, &[])
}

/// `[ui] skin` is one file for every window: another one saving a look there is not this look
/// asking for it.
#[test]
fn a_look_that_quits_does_not_open_what_another_window_saved() {
    let mock = Mock::start(Vec::new());
    let home = Home::new(&mock);
    let command = with_looks(
        &home,
        &[
            (
                "wizard-tui",
                "sed -i 's/skin = \"wizard\"/skin = \"pi\"/' \"$WIZARD_HOME/config.toml\"\nexit 7",
            ),
            ("wizard-ui-pi", "exit 9"),
        ],
    );
    let mut tty = Tty::spawn(command);
    assert_eq!(tty.exit_code(), Some(7));
}

/// What a look leaves in the place its launcher gave it starts the next one, once.
#[test]
fn a_look_hands_over_to_the_one_it_asked_for() {
    let mock = Mock::start(Vec::new());
    let home = Home::new(&mock);
    let leave = r#"printf '{"look":"pi","session":null,"provider":"mock","model":"m","mode":"genie"}' > "$WIZARD_UI_HANDOFF""#;
    let command = with_looks(
        &home,
        &[
            ("wizard-tui", leave),
            (
                "wizard-ui-pi",
                "echo \"in $WIZARD_UI_LOOK with $WIZARD_HANDOFF\"\nexit 5",
            ),
        ],
    );
    let mut tty = Tty::spawn(command);
    tty.wait_for("in pi with {\"session\":null,\"provider\":\"mock\"");
    assert_eq!(tty.exit_code(), Some(5));
    let left: Vec<_> = std::fs::read_dir(home.0.join(".wizard"))
        .expect("wizard dir")
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.starts_with("ui-handoff"))
        .collect();
    assert_eq!(left, Vec::<String>::new());
}

#[test]
fn term_and_hup_give_the_terminal_back_and_exit_like_the_signal() {
    for (signo, code) in [(libc::SIGTERM, 143), (libc::SIGHUP, 129)] {
        let mock = Mock::start(Vec::new());
        let home = Home::new(&mock);
        let mut tty = Tty::spawn(home.command(&[]));
        tty.wait_for("\x1b[?1000h");
        tty.wait_for("fake-model");
        let before = tty.written().len();
        tty.signal(signo);
        assert_eq!(tty.exit_code(), Some(code), "signal {signo}");
        // The reader drains what was written before the exit.
        std::thread::sleep(Duration::from_millis(200));
        let after = tty.written()[before..].to_string();
        for sequence in RESTORED {
            assert!(
                after.contains(sequence),
                "signal {signo}: {sequence:?} not written on exit: {after:?}"
            );
        }
    }
}

#[test]
fn continue_and_bare_resume_draw_the_conversation_they_reopen() {
    // One word each: the screen moves the cursor over spaces.
    let mock = Mock::start(vec![Reply::Text("first-answer")]);
    let home = Home::new(&mock);
    let first = home
        .command(&["-p", "first-question"])
        .stdin(Stdio::null())
        .output()
        .expect("print run");
    assert_eq!(first.status.code(), Some(0), "{first:?}");
    for flag in ["-c", "--resume"] {
        let tty = Tty::spawn(home.command(&[flag]));
        tty.wait_for("fake-model");
        tty.wait_for("first-answer");
        assert!(tty.written().contains("first-question"), "{flag}");
    }
}

#[test]
fn dash_p_on_a_terminal_prints_the_answer_instead_of_opening_the_tui() {
    let mock = Mock::start(vec![Reply::Text("the-answer")]);
    let home = Home::new(&mock);
    let mut tty = Tty::spawn(home.command(&["-p", "a question"]));
    assert_eq!(tty.exit_code(), Some(0));
    std::thread::sleep(Duration::from_millis(200));
    let written = tty.written();
    assert!(written.contains("the-answer\r\n"), "{written:?}");
    assert!(
        !written.contains("\x1b[?1049h"),
        "no alternate screen: {written:?}"
    );
}

/// A home with no config, so `wizard` runs its first-run screens. The proxy
/// is a port nothing listens on: the key check can reach no one.
fn first_run(home: &Home) -> Command {
    std::fs::remove_file(home.0.join(".wizard/config.toml")).expect("no config");
    let mut command = home.command(&[]);
    command.env("HTTPS_PROXY", "http://127.0.0.1:1");
    command
}

#[test]
fn escape_on_the_first_screen_gives_the_terminal_back() {
    let mock = Mock::start(Vec::new());
    let home = Home::new(&mock);
    let mut tty = Tty::spawn(first_run(&home));
    tty.wait_for("How do you want to run Wizard?");
    tty.press("\x1b");
    assert_eq!(tty.exit_code(), Some(0));
    tty.wait_for("cancelled");
    let written = tty.written();
    let said = written.find("cancelled").expect("said");
    assert!(
        written.find("\x1b[?1049l").is_some_and(|left| left < said),
        "the alternate screen is left before the goodbye: {written:?}"
    );
}

#[test]
fn a_key_that_cannot_be_checked_is_said_on_the_screen() {
    let mock = Mock::start(Vec::new());
    let home = Home::new(&mock);
    let tty = Tty::spawn(first_run(&home));
    tty.wait_for("How do you want to run Wizard?");
    // Down to "Paste an API key", then the second provider, Anthropic.
    for keys in ["\x1b[B", "\x1b[B", "\x1b[B", "\r"] {
        tty.press(keys);
        std::thread::sleep(Duration::from_millis(50));
    }
    tty.wait_for("xAI (Grok)");
    tty.press("\x1b[B");
    std::thread::sleep(Duration::from_millis(50));
    tty.press("\r");
    tty.wait_for("credentials.toml");
    tty.press("sk-ant-fake");
    std::thread::sleep(Duration::from_millis(50));
    tty.press("\r");
    tty.wait_for("anyway");
    assert!(
        !home.0.join(".wizard/config.toml").exists(),
        "nothing is saved until it is agreed to"
    );
}

/// Enter on an empty key means "use the variable". With none set, the screen
/// says so and stays.
#[test]
fn an_empty_key_with_no_variable_set_is_not_taken() {
    let mock = Mock::start(Vec::new());
    let home = Home::new(&mock);
    let tty = Tty::spawn(first_run(&home));
    tty.wait_for("How do you want to run Wizard?");
    for keys in ["\x1b[B", "\x1b[B", "\x1b[B", "\r"] {
        tty.press(keys);
        std::thread::sleep(Duration::from_millis(50));
    }
    tty.wait_for("xAI (Grok)");
    tty.press("\r");
    tty.wait_for("credentials.toml");
    tty.press("\r");
    tty.wait_for("is not set");
    assert!(
        !home.0.join(".wizard/config.toml").exists(),
        "nothing saved"
    );
}

/// An OpenAI-compatible server that takes one key and lists no models.
fn takes_only(key: &'static str) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut head = [0; 4096];
            let n = stream.read(&mut head).unwrap_or(0);
            let ok = String::from_utf8_lossy(&head[..n]).contains(&format!("Bearer {key}"));
            let (status, body) = if ok {
                ("200 OK", r#"{"data":[]}"#)
            } else {
                ("401 Unauthorized", r#"{"error":{"message":"no"}}"#)
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    port
}

/// A refused endpoint key is asked for on the endpoint's own screen. It used
/// to leave the list up with the cursor on xAI, a paste away from sending a
/// private key there.
#[test]
fn a_refused_endpoint_key_is_asked_for_again_for_that_endpoint() {
    let mock = Mock::start(Vec::new());
    let home = Home::new(&mock);
    let url = format!("http://127.0.0.1:{}/v1", takes_only("sk-right"));
    let tty = Tty::spawn(first_run(&home));
    tty.wait_for("How do you want to run Wizard?");
    let type_line = |keys: &str| {
        tty.press(keys);
        std::thread::sleep(Duration::from_millis(100));
        tty.press("\r");
        std::thread::sleep(Duration::from_millis(100));
    };
    // "Paste an API key", then the list's last row.
    type_line("\x1b[B\x1b[B\x1b[B");
    tty.wait_for("xAI (Grok)");
    type_line("\x1b[A");
    tty.wait_for("Base");
    type_line(&url);
    tty.wait_for("Endpoint");
    type_line("sk-wrong");
    // Said on the key screen, before a model is asked for.
    // A redraw writes only the cells that changed, so "rejected" is not whole.
    tty.wait_for("(401)");
    assert!(!tty.written().contains("lists it"), "{:?}", tty.written());
    type_line("sk-right");
    tty.wait_for("lists");
    type_line("my-model");
    let path = home.0.join(".wizard/config.toml");
    let began = Instant::now();
    while !path.exists() {
        assert!(
            began.elapsed() < Duration::from_secs(20),
            "nothing saved: {:?}",
            tty.written()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(200));
    let config = std::fs::read_to_string(path).expect("config");
    assert!(config.contains(&url), "{config}");
    assert!(config.contains("my-model"), "{config}");
    assert!(config.contains("\"custom\""), "{config}");
}

/// The spinner's line is erased before the answer is written under it.
#[test]
fn print_at_a_terminal_leaves_no_spinner_above_the_answer() {
    let mock = Mock::start(vec![Reply::Text("the answer")]);
    let home = Home::new(&mock);
    let mut tty = Tty::spawn(home.command(&["--print", "hello"]));
    tty.wait_for("the answer");
    assert_eq!(tty.exit_code(), Some(0));
    let written = tty.written();
    let before = &written[..written.find("the answer").expect("answer")];
    let spinner = before.rfind('…').expect("the spinner was drawn");
    assert!(before[spinner..].contains("\x1b[2K"), "{written:?}");
}

/// Esc during a first-run sign-in printed `^[` and did nothing, and Ctrl-C
/// left a config behind, so the next start skipped setup and opened signed out.
#[test]
fn leaving_a_first_sign_in_goes_back_and_saves_nothing() {
    for leave in ["\x1b", "\x03"] {
        let mock = Mock::start(Vec::new());
        let home = Home::new(&mock);
        let config = home.0.join(".wizard/config.toml");
        std::fs::remove_file(&config).expect("a fresh install");
        let mut command = home.command(&[]);
        command.env("BROWSER", "true");
        let mut tty = Tty::spawn(command);
        let question = "How do you want to run Wizard?";
        tty.wait_for(question);
        // The second row: sign in with ChatGPT.
        tty.press("\x1b[B");
        std::thread::sleep(Duration::from_millis(100));
        tty.press("\r");
        tty.wait_for("waiting for the browser callback");
        assert!(
            !config.exists(),
            "nothing is saved before the sign-in works"
        );
        std::thread::sleep(Duration::from_millis(200));
        let seen = tty.written().len();
        tty.press(leave);
        let began = Instant::now();
        while !tty.written()[seen..].contains(question) {
            assert!(
                began.elapsed() < Duration::from_secs(20),
                "{leave:?}: {:?}",
                &tty.written()[seen..]
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        tty.press("\x1b");
        assert_eq!(tty.exit_code(), Some(0));
        assert!(!config.exists(), "{leave:?}");
    }
}

/// Ctrl-C at Claude Code's own sign-in took Wizard down with it. It goes back
/// to the choice of provider, as does a sign-in that ends with nobody signed
/// in, and nothing is saved either way.
#[test]
fn leaving_a_claude_sign_in_goes_back_and_saves_nothing() {
    use std::os::unix::fs::PermissionsExt;
    for leave in ["\x03", "\r"] {
        let mock = Mock::start(Vec::new());
        let home = Home::new(&mock);
        let config = home.0.join(".wizard/config.toml");
        std::fs::remove_file(&config).expect("a fresh install");
        let bin = home.0.join("bin");
        std::fs::create_dir(&bin).expect("bin");
        let claude = bin.join("claude");
        std::fs::write(
            &claude,
            "#!/bin/sh\ncase \"$*\" in\n\
             --version) echo '2.1.314 (Claude Code)';;\n\
             'auth status --json') echo '{\"loggedIn\":false}';;\n\
             'auth login') echo 'Paste code here'; read -r code;;\n\
             esac\n",
        )
        .expect("claude");
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let mut command = home.command(&[]);
        let path = std::env::var_os("PATH").unwrap_or_default();
        let dirs = std::iter::once(bin).chain(std::env::split_paths(&path));
        command.env("PATH", std::env::join_paths(dirs).expect("PATH"));
        let mut tty = Tty::spawn(command);
        let question = "How do you want to run Wizard?";
        tty.wait_for(question);
        // The third row: the Claude subscription.
        for key in ["\x1b[B", "\x1b[B", "\r"] {
            std::thread::sleep(Duration::from_millis(100));
            tty.press(key);
        }
        tty.wait_for("Paste code here");
        tty.press(leave);
        tty.wait_for("so nothing was saved");
        tty.press("\x1b");
        assert_eq!(tty.exit_code(), Some(0), "{leave:?}");
        assert!(!config.exists(), "{leave:?}");
    }
}
