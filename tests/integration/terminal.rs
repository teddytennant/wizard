//! The terminal UI as a real process on a pseudo-terminal: what it draws when
//! it reopens a session.

use std::io::Read;
use std::os::fd::{FromRawFd, OwnedFd};
use std::path::PathBuf;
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
                 [update]\nnotify = false\nauto = false\n",
                mock.port
            ),
        )
        .expect("config");
        Self(dir)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_wizard"));
        command
            .args(args)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("TERM", "xterm-256color")
            .env("HOME", &self.0)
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
    _master: OwnedFd,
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
        let child = command.spawn().expect("wizard starts");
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
            _master: master,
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
}

impl Drop for Tty {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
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
