//! The whole program in a real Windows console: what is typed, pasted and resized arrives, and
//! the console is left as it was.
#![cfg(windows)]

mod pty;

use pty::Pty;

fn start(state: &std::path::Path) -> Pty {
    std::env::set_var("WIZARD_TUI_BACKEND", "mock");
    std::env::set_var("WIZARD_TUI_STATE_DIR", state);
    std::env::set_var("WIZARD_HOME", state);
    let exe = env!("CARGO_BIN_EXE_wizard-tui");
    Pty::spawn(&format!("\"{exe}\""), state, 30, 100)
}

/// One test, as the environment is the whole process's.
#[test]
fn keys_pastes_and_sizes_arrive_and_the_console_is_given_back() {
    let dir = tempfile::tempdir().unwrap();
    let p = start(dir.path());
    p.until("it starts", |s| {
        s.contains('❯') || s.contains('›') || s.contains('>')
    });
    p.send("héllo");
    p.until("typing shows", |s| s.contains("héllo"));
    // shift+enter as Windows Terminal sends it
    p.send("\x1b[16;42;0;1;16;1_\x1b[13;28;13;1;16;1_\x1b[13;28;13;0;16;1_second");
    let two = p.until("shift+enter makes a line", |s| s.contains("second"));
    let row = |s: &str, word: &str| s.lines().position(|l| l.contains(word)).unwrap();
    assert_eq!(row(&two, "second"), row(&two, "héllo") + 1, "{two}");
    // a paste with a newline in it is not sent
    p.send("\x1b[200~ pasted\r\nthird\x1b[201~");
    let three = p.until("a paste shows", |s| s.contains("third"));
    assert_eq!(row(&three, "third"), row(&three, "pasted") + 1, "{three}");
    p.resize(20, 60);
    p.until("it is drawn at the new size", |s| {
        s.contains("third") && s.lines().count() <= 20
    });
    // ctrl+c clears the draft, and twice more leaves
    p.send("\x03");
    p.until("ctrl+c clears", |s| !s.contains("third"));
    for _ in 0..3 {
        p.send("\x03");
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
    let code = p.wait();
    assert!(code.is_some(), "still running:\n{}", p.text());
    assert!(!p.alternate(), "the alternate screen was left on");
}
