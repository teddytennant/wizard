//! Which terminal rune is in, and the sequences it can send that terminal.
//!
//! Nothing here asks the terminal anything: a query whose answer never comes hangs the UI, so
//! what the environment says is all rune goes on. Every sequence here is one a terminal that
//! does not know it ignores, but some are only sent where they are known to be read: OSC 9 is
//! a desktop notification in iTerm2, so the progress form of it goes only to terminals that
//! draw progress.

use std::io::Write;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Term {
    Ghostty,
    /// Rex, the multiplexer built on libghostty: it reads OSC 7501 and has a split API.
    Rex,
    Kitty,
    WezTerm,
    ITerm,
    WindowsTerminal,
    #[default]
    Other,
}

#[derive(Clone, Debug, Default)]
pub struct Caps {
    pub term: Term,
    /// Inside tmux or screen: OSC sequences need passthrough and most are dropped.
    pub nested_mux: bool,
    /// Rex block and session ids, when inside Rex.
    pub rex_block: Option<String>,
    pub rex_session: Option<String>,
    /// The terminal draws any color, not only palette entries.
    pub any_color: bool,
    /// `NO_COLOR` is set.
    pub no_color: bool,
    /// `WIZARD_REDUCED_MOTION` or `NO_MOTION`: every animation holds its first frame.
    pub reduced_motion: bool,
    /// Host name for `file://` links.
    pub host: String,
}

impl Caps {
    pub fn from_env() -> Caps {
        let get = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        Caps::from_lookup(&get)
    }

    pub fn from_lookup(get: &dyn Fn(&str) -> Option<String>) -> Caps {
        let program = get("TERM_PROGRAM").unwrap_or_default().to_ascii_lowercase();
        let term = get("TERM").unwrap_or_default();
        let rex_block = get("REX_BLOCK");
        let kind = if rex_block.is_some() || program == "rex" {
            Term::Rex
        } else if program == "ghostty"
            || term.contains("ghostty")
            || get("GHOSTTY_RESOURCES_DIR").is_some()
        {
            Term::Ghostty
        } else if program == "wezterm" {
            Term::WezTerm
        } else if program == "iterm.app" {
            Term::ITerm
        } else if term.contains("kitty") || get("KITTY_WINDOW_ID").is_some() {
            Term::Kitty
        } else if get("WT_SESSION").is_some() {
            Term::WindowsTerminal
        } else {
            Term::Other
        };
        let motion_off = |k: &str| get(k).is_some_and(|v| v != "0" && v != "false");
        Caps {
            term: kind,
            nested_mux: get("TMUX").is_some() || get("STY").is_some(),
            rex_session: get("REX_SESSION"),
            rex_block,
            any_color: kind != Term::Other
                || get("COLORTERM").is_some_and(|c| c == "truecolor" || c == "24bit"),
            no_color: get("NO_COLOR").is_some(),
            reduced_motion: motion_off("WIZARD_REDUCED_MOTION") || motion_off("NO_MOTION"),
            host: hostname(),
        }
    }

    /// The terminal draws OSC 9;4 progress on the tab or title bar.
    pub fn progress(&self) -> bool {
        !self.nested_mux && matches!(self.term, Term::Ghostty | Term::Rex | Term::WindowsTerminal)
    }

    /// The terminal marks prompts from OSC 133 and can jump between them.
    pub fn semantic_prompts(&self) -> bool {
        !self.nested_mux
            && matches!(
                self.term,
                Term::Ghostty | Term::Rex | Term::Kitty | Term::WezTerm | Term::ITerm
            )
    }

    /// The terminal posts a desktop notification for OSC 777 or OSC 9.
    pub fn notifications(&self) -> bool {
        !self.nested_mux
            && matches!(
                self.term,
                Term::Ghostty | Term::Kitty | Term::WezTerm | Term::ITerm
            )
    }

    /// Rex's split API can put a pane beside this one. Not through a nested multiplexer:
    /// the block Rex names is then the one tmux runs in, not the pane rune is in.
    pub fn in_rex(&self) -> bool {
        self.rex_block.is_some() && !self.nested_mux
    }

    /// A `file://` URL for a path, absolute against `cwd`.
    pub fn file_url(&self, cwd: &std::path::Path, path: &str) -> String {
        let p = std::path::Path::new(path);
        let abs = if p.is_absolute() {
            p.to_path_buf()
        } else {
            cwd.join(p)
        };
        let s = abs.display().to_string();
        let mut enc = String::with_capacity(s.len());
        for b in s.bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                    enc.push(b as char)
                }
                _ => enc.push_str(&format!("%{b:02X}")),
            }
        }
        format!("file://{}{}", self.host, enc)
    }
}

fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .or_else(|_| std::fs::read_to_string("/etc/hostname"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// What the tab's progress indicator should show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    Off,
    /// Busy with no fraction to show.
    Busy,
    /// Percent of the todo list done.
    Percent(u8),
    /// Waiting on the user.
    Paused(u8),
    Error,
}

/// OSC 9;4 for `p`.
/// How often a progress report is sent again. Ghostty drops one after 15 seconds, in case the
/// program that sent it is gone.
pub const PROGRESS_EVERY: std::time::Duration = std::time::Duration::from_secs(5);

pub fn progress_seq(p: Progress) -> String {
    let body = match p {
        Progress::Off => "0".to_string(),
        Progress::Busy => "3".to_string(),
        Progress::Percent(n) => format!("1;{}", n.min(100)),
        Progress::Paused(n) => format!("4;{}", n.min(100)),
        Progress::Error => "2;100".to_string(),
    };
    format!("\x1b]9;4;{body}\x07")
}

/// OSC 133 marks. `A` starts a prompt (a user message), `C` starts its output, `D` ends it with
/// an exit status the terminal can show beside the mark.
pub fn mark_prompt() -> &'static str {
    "\x1b]133;A\x07"
}

pub fn mark_output() -> &'static str {
    "\x1b]133;C\x07"
}

pub fn mark_done(ok: bool) -> String {
    format!("\x1b]133;D;{}\x07", if ok { 0 } else { 1 })
}

/// A desktop notification. Both forms are short and plain: a title and one line.
pub fn notify_seq(caps: &Caps, title: &str, body: &str) -> String {
    let clean = |s: &str| -> String {
        crate::text::clean(s)
            .replace(['\n', ';'], " ")
            .chars()
            .take(160)
            .collect()
    };
    match caps.term {
        // iTerm2 reads OSC 9 as a notification and has no title field
        Term::ITerm => format!("\x1b]9;{}: {}\x07", clean(title), clean(body)),
        _ => format!("\x1b]777;notify;{};{}\x07", clean(title), clean(body)),
    }
}

/// OSC 52 copy to the system clipboard, wrapped for tmux when inside it.
pub fn copy_seq(caps: &Caps, text: &str) -> String {
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    let seq = format!("\x1b]52;c;{b64}\x07");
    if caps.nested_mux && std::env::var_os("TMUX").is_some() {
        format!("\x1bPtmux;{}\x1b\\", seq.replace('\x1b', "\x1b\x1b"))
    } else {
        seq
    }
}

/// Write bytes to the terminal now, in one piece.
pub fn emit(s: &str) {
    if s.is_empty() {
        return;
    }
    let mut out = std::io::stdout().lock();
    if tuikit::term::leaving() {
        return;
    }
    let _ = out.write_all(s.as_bytes());
    let _ = out.flush();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn caps(vars: &[(&str, &str)]) -> Caps {
        let m: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Caps::from_lookup(&|k| m.get(k).cloned())
    }

    #[test]
    fn rex_wins_over_the_terminal_it_runs_in() {
        let c = caps(&[("TERM_PROGRAM", "ghostty"), ("REX_BLOCK", "block:1")]);
        assert_eq!(c.term, Term::Rex);
        assert!(c.in_rex() && c.progress());
        // tmux inside a Rex block inherits REX_BLOCK, which names the block tmux is in
        let c = caps(&[("REX_BLOCK", "block:1"), ("TMUX", "/tmp/t,1,0")]);
        assert!(!c.in_rex());
    }

    #[test]
    fn tmux_turns_the_extras_off() {
        let c = caps(&[("TERM_PROGRAM", "ghostty"), ("TMUX", "/tmp/x,1,0")]);
        assert!(!c.progress() && !c.semantic_prompts() && !c.notifications());
    }

    #[test]
    fn iterm_never_gets_the_progress_form_of_osc_9() {
        let c = caps(&[("TERM_PROGRAM", "iTerm.app")]);
        assert!(!c.progress());
        assert!(notify_seq(&c, "t", "b").starts_with("\x1b]9;t: b"));
    }

    #[test]
    fn file_urls_escape_what_a_url_cannot_hold() {
        let mut c = caps(&[]);
        c.host = "box".into();
        let u = c.file_url(std::path::Path::new("/w"), "a b/c.rs");
        assert_eq!(u, "file://box/w/a%20b/c.rs");
    }

    #[test]
    fn progress_sequences() {
        assert_eq!(progress_seq(Progress::Busy), "\x1b]9;4;3\x07");
        assert_eq!(progress_seq(Progress::Percent(140)), "\x1b]9;4;1;100\x07");
        assert_eq!(progress_seq(Progress::Off), "\x1b]9;4;0\x07");
    }
}
