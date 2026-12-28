//! Rex Changes asks the editor for one unsent edit. A terminal paste could
//! land in a provider prompt, or in the shell after Wizard exits.
use crate::app::App;
#[cfg(unix)]
use crate::{files, run::Msg};
#[cfg(unix)]
use anyhow::{ensure, Result};
use std::path::PathBuf;
#[cfg(unix)]
use std::time::Duration;
#[cfg(unix)]
use tokio::io::{AsyncReadExt, AsyncWriteExt};
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};
#[cfg(unix)]
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

#[cfg(unix)]
fn path(pid: u32) -> Result<PathBuf> {
    let dir = files::socket_dir("wizard-tui-draft");
    files::private_dir(&dir)?;
    Ok(dir.join(format!("{pid}-draft.sock")))
}

type Location = (String, PathBuf, String, u32);
pub struct Edit(Location, oneshot::Sender<&'static str>);

#[cfg(unix)]
/// The wizard process group leader is the PID Rex sees in the terminal.
pub(crate) fn listen(tx: UnboundedSender<Msg>) -> Result<crate::pop::Listener> {
    // SAFETY: getppid has no preconditions.
    let path = path(unsafe { libc::getppid() } as u32)?;
    crate::pop::sweep(path.parent().unwrap());
    let _ = std::fs::remove_file(&path);
    let socket = UnixListener::bind(&path)?;
    let task = tokio::spawn(async move {
        while let Some(stream) = crate::pop::accept(&socket).await {
            let _ = tokio::time::timeout(Duration::from_secs(1), request(stream, &tx)).await;
        }
    });
    Ok(crate::pop::Listener { path, task })
}

#[cfg(unix)]
async fn request(mut stream: UnixStream, tx: &UnboundedSender<Msg>) -> Result<()> {
    let mut bytes = Vec::new();
    (&mut stream).take(16384).read_to_end(&mut bytes).await?;
    let location = serde_json::from_slice(&bytes)?;
    let (reply, answer) = oneshot::channel();
    ensure!(tx.send(Msg::Reference(Edit(location, reply))).is_ok());
    stream.write_all(answer.await?.as_bytes()).await?;
    Ok(())
}

impl Edit {
    pub(crate) fn apply(self, app: &mut App) {
        let Edit((block, cwd, file, line), reply) = self;
        if reply.is_closed() {
            return;
        }
        let result = if app.caps.rex_block.as_ref() != Some(&block) || cwd != app.cwd {
            "Wizard session changed"
        } else {
            insert(app, &file, line).err().unwrap_or("ok")
        };
        let _ = reply.send(result);
    }
}

fn insert(app: &mut App, file: &str, line: u32) -> Result<(), &'static str> {
    let draft = app.editor.text();
    if app.providers.showing()
        || app.pending.is_some()
        || app.menu.is_some()
        || app.rewind.is_some()
        || app.view.is_some()
        || app.help
        || app.status
        || crate::modal::commands(app)
        || app
            .pastes
            .expand(draft)
            .trim_start()
            .starts_with(['!', '/'])
    {
        return Err("Return to the Wizard draft first");
    }
    // A leading ! runs a command. Whitespace-delimited @ tokens expand files.
    if line == 0
        || file.is_empty()
        || file.trim() != file
        || file.starts_with('!')
        || file.chars().any(char::is_control)
        || file.contains(':')
        || app.pastes.expand(file) != file
        || file.split('/').any(|part| matches!(part, "" | "." | ".."))
        || file.split_whitespace().any(|part| part.starts_with('@'))
    {
        return Err("Reference unavailable");
    }
    let (left, right) = draft.split_at(app.editor.cursor());
    // Splitting review@notes or @notes.txt.bak can turn either half into
    // a file expansion. Only insert beside an @ token, never inside one.
    if !left.is_empty()
        && !left.ends_with(char::is_whitespace)
        && !right.is_empty()
        && !right.starts_with(char::is_whitespace)
        && (right.starts_with('@')
            || left
                .split_whitespace()
                .next_back()
                .is_some_and(|s| s.starts_with('@')))
    {
        return Err("Move the cursor outside the file reference");
    }
    let before = if left.is_empty() || left.ends_with(char::is_whitespace) {
        ""
    } else {
        " "
    };
    let after = if right.starts_with(char::is_whitespace) {
        ""
    } else {
        " "
    };
    app.editor.paste(&format!("{before}{file}:{line}{after}"));
    app.composer_pick = None;
    app.typed_at = std::time::Instant::now();
    Ok(())
}

#[cfg(unix)]
/// Private entry point for the Rex plugin on the same host.
pub fn send(args: &[String]) -> Result<()> {
    use std::io::{Read, Write};
    let [pid, block, file, line] = args else {
        anyhow::bail!("expected pid, block, file and line")
    };
    let mut stream = std::os::unix::net::UnixStream::connect(path(pid.parse()?)?)?;
    stream.set_read_timeout(Some(Duration::from_millis(1500)))?;
    stream.set_write_timeout(Some(Duration::from_secs(1)))?;
    stream.write_all(&serde_json::to_vec(&(
        block,
        std::env::current_dir()?,
        file,
        line.parse::<u32>()?,
    ))?)?;
    stream.shutdown(std::net::Shutdown::Write)?;
    let mut result = String::new();
    stream.take(128).read_to_string(&mut result)?;
    ensure!(result == "ok", "{result}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::termcap::Caps;

    fn app() -> App {
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        App::new(Caps::from_lookup(&|_| None), std::env::temp_dir(), tx)
    }

    #[test]
    fn insert_at_cursor_is_one_undo_step() {
        let mut app = app();
        app.editor.set_text("déjàhere");
        app.editor.set_cursor("déjà".len());
        insert(&mut app, "some code.py", 28).unwrap();
        assert_eq!(app.editor.text(), "déjà some code.py:28 here");
        assert!(app.editor.undo());
        assert_eq!(app.editor.text(), "déjàhere");
        assert_eq!(app.editor.cursor(), "déjà".len());
    }

    #[test]
    fn do_not_expose_an_at_token_on_either_side() {
        let mut app = app();
        for (left, right) in [("review", "@notes.txt"), ("see @notes.txt", ".bak")] {
            let draft = format!("{left}{right}");
            app.editor.set_text(&draft);
            app.editor.set_cursor(left.len());
            assert!(insert(&mut app, "ok", 1).is_err());
            assert_eq!(app.editor.text(), draft);
        }
    }

    #[test]
    fn no_commands_expansions_or_modal_input() {
        let mut app = app();
        for file in [
            "!echo",
            "@config",
            "some @config x",
            "x\ny",
            "../outside",
            "/run",
            "x:2",
        ] {
            assert!(insert(&mut app, file, 1).is_err());
            assert!(app.editor.is_empty());
        }
        for text in [" !echo", "/cd"] {
            app.editor.set_text(text);
            assert!(insert(&mut app, "ok", 1).is_err());
            assert_eq!(app.editor.text(), text);
        }
        let marker = app.pastes.add("!echo x\na\nb\nc\nd\ne");
        assert!(marker.starts_with("[pasted"));
        app.editor.set_text(&marker);
        assert!(insert(&mut app, "ok", 1).is_err());
        assert_eq!(app.editor.text(), marker);
        app.editor.set_text("draft");
        assert!(insert(&mut app, &marker, 1).is_err());
        app.help = true;
        assert!(insert(&mut app, "ok", 1).is_err());
        assert_eq!(app.editor.text(), "draft");
    }
}
