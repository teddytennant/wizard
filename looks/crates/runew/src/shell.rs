//! `!cmd`: a command the user runs. It has a process group of its own, so Esc, ctrl+c and
//! every way out of rune reach all of it, and its output arrives as it is printed.

use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use tokio::io::AsyncReadExt;
use tokio::sync::mpsc::UnboundedSender;

use crate::run::Msg;

/// Output kept of one command. Past this it is counted and dropped.
const KEPT: usize = 1 << 20;

/// A command that is running.
#[derive(Debug)]
pub struct Shell {
    pub id: usize,
    pub cmd: String,
    pub started: Instant,
    pub output: String,
    pub cut: usize,
    /// Its process group, `None` when it did not start.
    pub group: Option<i32>,
    /// It was told to stop.
    pub stopping: bool,
}

impl Shell {
    pub fn push(&mut self, text: &str) {
        let room = KEPT.saturating_sub(self.output.len());
        let mut end = room.min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        self.output.push_str(&text[..end]);
        self.cut += text.len() - end;
    }
}

fn signal(group: i32, sig: i32) -> bool {
    // SAFETY: kill with a negative pid signals a process group and touches no memory.
    group > 1 && unsafe { libc::kill(-group, sig) } == 0
}

/// Start `cmd`. What it prints and how it ends come as messages.
pub fn start(id: usize, cmd: &str, cwd: &Path, tx: UnboundedSender<Msg>) -> Option<i32> {
    let child = tokio::process::Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            let text = format!("could not start sh: {e}");
            let _ = tx.send(Msg::ShellOutput { id, text });
            let _ = tx.send(Msg::ShellDone { id, code: None });
            return None;
        }
    };
    let group = child.id().map(|p| p as i32);
    if let Some(g) = group {
        agent_core::procs::register(g);
    }
    let out = child
        .stdout
        .take()
        .map(|r| tokio::spawn(read(id, r, tx.clone())));
    let err = child
        .stderr
        .take()
        .map(|r| tokio::spawn(read(id, r, tx.clone())));
    tokio::spawn(async move {
        let code = child.wait().await.ok().and_then(|s| s.code());
        // a program it left in the background can hold the pipes open: not waited for
        let rest = async {
            for r in [out, err].into_iter().flatten() {
                let _ = r.await;
            }
        };
        let _ = tokio::time::timeout(Duration::from_millis(200), rest).await;
        let _ = tx.send(Msg::ShellDone { id, code });
        // that program still goes when rune does. Once the group is empty its number can be
        // another's, so it is forgotten
        if let Some(g) = group {
            while signal(g, 0) {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            agent_core::procs::unregister(g);
        }
    });
    group
}

async fn read(id: usize, mut from: impl AsyncReadExt + Unpin, tx: UnboundedSender<Msg>) {
    let mut buf = vec![0; 8192];
    // the start of a character whose end has not been read
    let mut held: Vec<u8> = Vec::new();
    while let Ok(n) = from.read(&mut buf).await {
        held.extend_from_slice(&buf[..n]);
        let whole = match std::str::from_utf8(&held) {
            Err(e) if n > 0 && e.error_len().is_none() => e.valid_up_to(),
            _ => held.len(),
        };
        let text = String::from_utf8_lossy(&held[..whole]).into_owned();
        held.drain(..whole);
        if !text.is_empty() && tx.send(Msg::ShellOutput { id, text }).is_err() || n == 0 {
            return;
        }
    }
}

/// Ask a command's whole group to end, and make it a second later.
pub fn stop(group: i32) {
    // one that was stopped with ctrl+z cannot act on the signal until it goes on
    signal(group, libc::SIGTERM);
    signal(group, libc::SIGCONT);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        signal(group, libc::SIGKILL);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc::unbounded_channel;

    async fn next(rx: &mut tokio::sync::mpsc::UnboundedReceiver<Msg>) -> Msg {
        let m = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await;
        m.expect("nothing in 5s").expect("closed")
    }

    #[tokio::test]
    async fn output_comes_as_it_is_printed_and_stop_takes_the_whole_group() {
        let (tx, mut rx) = unbounded_channel();
        // the trap makes the polite signal not enough
        let cmd = "trap '' TERM; echo one; sleep 300; true";
        let group = start(7, cmd, Path::new("/"), tx).unwrap();
        assert!(matches!(next(&mut rx).await, Msg::ShellOutput { id: 7, text } if text == "one\n"));
        assert!(agent_core::procs::registered().contains(&group));
        stop(group);
        assert!(matches!(
            next(&mut rx).await,
            Msg::ShellDone { id: 7, code: None }
        ));
        for _ in 0..50 {
            if !signal(group, 0) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("something in the group is still running");
    }

    #[tokio::test]
    async fn a_program_left_in_the_background_is_not_waited_for_but_is_remembered() {
        let (tx, mut rx) = unbounded_channel();
        let group = start(1, "sleep 300 & exit 3", Path::new("/"), tx).unwrap();
        assert!(matches!(
            next(&mut rx).await,
            Msg::ShellDone { code: Some(3), .. }
        ));
        assert!(
            agent_core::procs::registered().contains(&group),
            "it goes when rune does"
        );
        signal(group, libc::SIGKILL);
    }

    #[tokio::test]
    async fn characters_split_between_reads_are_whole() {
        let (tx, mut rx) = unbounded_channel();
        let (mut w, r) = tokio::io::duplex(64);
        let task = tokio::spawn(read(1, r, tx));
        use tokio::io::AsyncWriteExt;
        let text = "日本".as_bytes();
        w.write_all(&text[..4]).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        w.write_all(&text[4..]).await.unwrap();
        drop(w);
        task.await.unwrap();
        let mut got = String::new();
        while let Ok(Msg::ShellOutput { text, .. }) = rx.try_recv() {
            got.push_str(&text);
        }
        assert_eq!(got, "日本");
    }
}
