//! Links the terminal opens on cmd-click (ctrl-click off macOS): web addresses and files on
//! screen, written again inside OSC 8 after each frame. The terminal opens them, so over SSH
//! they open on the computer in front of the user, never on this one. Only http and https
//! links with a plain host and plain, non-executable files are linked. The looks share the
//! same rules in `looks/crates/tuikit/src/link.rs`.

use std::io::{self, Write};
use std::ops::Range;
use std::path::Path;
use std::sync::Mutex;

use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;

/// `url` if it is an http or https address with a plain host. Not other schemes, user info
/// (`https://good@evil`), spaces, control characters, or hosts outside ASCII.
pub(crate) fn web(url: &str) -> Option<String> {
    let lower = url.get(..8)?.to_ascii_lowercase();
    let rest_at = if lower.starts_with("https://") {
        8
    } else if lower.starts_with("http://") {
        7
    } else {
        return None;
    };
    if url.len() > 2048 || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let rest = &url[rest_at..];
    let host = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let host_ok = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']');
    if !host.chars().all(host_ok) || !host.contains(|c: char| c.is_ascii_alphanumeric()) {
        return None;
    }
    Some(encode(url))
}

/// A `file:///` link to `path` (under the working directory unless absolute, `~/` for home,
/// `:line` or `:line:col` after it) if it is a plain file that opening cannot run.
pub(crate) fn file(path: &str) -> Option<String> {
    let path = strip_line(path);
    let p = match path.strip_prefix("~/") {
        Some(rest) => std::path::PathBuf::from(std::env::var_os("HOME")?).join(rest),
        None => Path::new(path).to_path_buf(),
    };
    let meta = std::fs::metadata(&p).ok()?;
    #[cfg(unix)]
    let runs = std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o111 != 0;
    #[cfg(not(unix))]
    let runs = false;
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    const RUNS: &[&str] = &[
        "app",
        "command",
        "tool",
        "terminal",
        "pkg",
        "mpkg",
        "scpt",
        "scptd",
        "applescript",
        "workflow",
        "action",
        "jar",
        "webloc",
        "inetloc",
        "fileloc",
        "url",
        "desktop",
        "exe",
        "bat",
        "cmd",
        "com",
        "ps1",
        "vbs",
        "msi",
        "lnk",
        "sh",
        "bash",
        "zsh",
        "fish",
    ];
    if !meta.is_file() || runs || RUNS.contains(&ext.as_str()) {
        return None;
    }
    let abs = std::fs::canonicalize(&p).ok()?;
    Some(format!("file://{}", encode(&abs.to_string_lossy())))
}

/// The links in `text`, as byte ranges and targets.
pub(crate) fn find(text: &str) -> Vec<(Range<usize>, String)> {
    let mut out = Vec::new();
    let mut at = 0;
    for word in text.split_whitespace() {
        let start = at + text[at..].find(word).unwrap_or(0);
        at = start + word.len();
        if let Some((r, url)) = classify(word) {
            out.push((start + r.start..start + r.end, url));
        }
    }
    out
}

fn classify(word: &str) -> Option<(Range<usize>, String)> {
    let lower = word.to_ascii_lowercase();
    let start = ["https://", "http://", "file://", "www."]
        .iter()
        .filter_map(|p| lower.find(p))
        .min()
        .unwrap_or_else(|| {
            word.len()
                - word
                    .trim_start_matches(['(', '[', '<', '"', '\'', '`'])
                    .len()
        });
    let end = start + trim_end(&word[start..]).len();
    let w = &word[start..end];
    let rest = &lower[start..];
    let url = if rest.starts_with("www.") {
        web(&format!("https://{w}"))?
    } else if rest.starts_with("file://") {
        file(&decode(&w[7..]))?
    } else if rest.starts_with("http") && w.contains("://") {
        web(w)?
    } else {
        let p = strip_line(w);
        let pathy = p.contains('/')
            || p.rsplit_once('.').is_some_and(|(a, e)| {
                !a.is_empty() && !e.is_empty() && e.chars().all(|c| c.is_ascii_alphanumeric())
            });
        let ok =
            |c: char| c.is_alphanumeric() || matches!(c, '.' | '/' | '_' | '-' | '~' | '+' | '@');
        if !pathy || !p.chars().all(ok) || p.chars().all(|c| c == '.' || c == '/') {
            return None;
        }
        file(w)?
    };
    Some((start..end, url))
}

fn trim_end(mut word: &str) -> &str {
    loop {
        let Some(last) = word.chars().last() else {
            return word;
        };
        let unbalanced = |open: char| word.matches(last).count() > word.matches(open).count();
        let cut = matches!(
            last,
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' | '>' | '`' | '*'
        ) || (last == ')' && unbalanced('('))
            || (last == ']' && unbalanced('['))
            || (last == '}' && unbalanced('{'));
        if !cut {
            return word;
        }
        word = &word[..word.len() - last.len_utf8()];
    }
}

fn strip_line(path: &str) -> &str {
    let mut p = path;
    for _ in 0..2 {
        match p.rsplit_once(':') {
            Some((head, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => p = head,
            _ => break,
        }
    }
    p
}

fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_graphic() && b != b'%' || b == b'%' && s.is_ascii() {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        match (
            b[i],
            b.get(i + 1).and_then(|&c| hex(c)),
            b.get(i + 2).and_then(|&c| hex(c)),
        ) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (c, _, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The OSC 8 that starts a link. The id is the same on every row of a wrapped link, so the
/// terminal underlines it as one.
fn open(url: &str) -> String {
    let id = url.bytes().fold(0x811c_9dc5u32, |h, b| {
        (h ^ b as u32).wrapping_mul(0x0100_0193)
    });
    format!("\x1b]8;id={id:x};{url}\x1b\\")
}

fn blank(s: &str) -> bool {
    s.chars()
        .all(|c| c == ' ' || ('\u{2500}'..='\u{259f}').contains(&c))
}

#[derive(Clone, Debug, PartialEq)]
struct Run {
    x: u16,
    y: u16,
    cells: Vec<Cell>,
    url: Option<String>,
}

/// The links of the frame on screen.
#[derive(Debug, Default)]
pub(crate) struct Links {
    area: Rect,
    shown: Vec<Run>,
    todo: Vec<Run>,
}

/// The one terminal the app draws on.
pub(super) static LINKS: Mutex<Links> = Mutex::new(Links {
    area: Rect::ZERO,
    shown: Vec::new(),
    todo: Vec::new(),
});

impl Links {
    /// The screen was cleared: every link goes out again with the next frame.
    pub(crate) fn forget(&mut self) {
        self.shown.clear();
    }

    /// Find the links in a finished frame, following one that wraps onto the next row.
    pub(crate) fn scan(&mut self, buf: &Buffer) {
        if buf.area != self.area {
            self.area = buf.area;
            self.shown.clear();
        }
        let a = buf.area;
        let rows: Vec<Vec<(u16, String)>> = (a.top()..a.bottom())
            .map(|y| {
                (a.left()..a.right())
                    .map(|x| {
                        let s = buf[(x, y)].symbol();
                        (
                            x,
                            if s.is_empty() {
                                " ".into()
                            } else {
                                s.to_string()
                            },
                        )
                    })
                    .collect()
            })
            .collect();
        let mut runs: Vec<(u16, u16, u16, String)> = Vec::new();
        for (i, row) in rows.iter().enumerate() {
            let text: String = row.iter().map(|c| c.1.as_str()).collect();
            let col_of = |byte: usize| {
                let mut n = 0;
                row.iter().position(|c| {
                    n += c.1.len();
                    n > byte
                })
            };
            for (r, url) in find(&text) {
                let (Some(c0), Some(c1)) = (col_of(r.start), col_of(r.end - 1)) else {
                    continue;
                };
                let mut parts = vec![(i, c0, c1)];
                let mut whole = text[r].to_string();
                let mut target = url;
                // a link that fills its row to the edge goes on at the start of the next
                while let Some(&(pi, _, end)) = parts.last() {
                    let Some(next) = rows.get(pi + 1) else { break };
                    let edge = rows[pi].iter().rposition(|c| !blank(&c.1)).unwrap_or(0);
                    let Some(n0) = next.iter().position(|c| !blank(&c.1)) else {
                        break;
                    };
                    let n1 = next[n0..]
                        .iter()
                        .position(|c| blank(&c.1))
                        .map_or(next.len(), |k| n0 + k);
                    if end != edge || rows[pi].len() - 1 - end >= n1 - n0 {
                        break;
                    }
                    let more: String = next[n0..n1].iter().map(|c| c.1.as_str()).collect();
                    let joined = format!("{whole}{more}");
                    let Some((jr, ju)) = classify(&joined) else {
                        break;
                    };
                    if jr.end <= whole.len() {
                        break;
                    }
                    let took = joined[whole.len()..jr.end].chars().count();
                    parts.push((pi + 1, n0, n0 + took - 1));
                    whole = joined[..jr.end].to_string();
                    target = ju;
                }
                for (pi, c0, c1) in parts {
                    let (x0, x1, y) = (rows[pi][c0].0, rows[pi][c1].0, a.top() + pi as u16);
                    if !runs.iter().any(|k| k.1 == y && k.0 <= x0 && x1 < k.0 + k.2) {
                        runs.push((x0, y, x1 - x0 + 1, target.clone()));
                    }
                }
            }
        }
        let now: Vec<Run> = runs
            .into_iter()
            .map(|(x, y, w, url)| Run {
                x,
                y,
                cells: (x..x + w).map(|x| buf[(x, y)].clone()).collect(),
                url: Some(url),
            })
            .collect();
        self.todo = now
            .iter()
            .filter(|r| !self.shown.contains(r))
            .cloned()
            .collect();
        // a link gone from cells the diff leaves alone would stay clickable: write them plain
        for gone in self.shown.iter().filter(|r| !now.contains(r)) {
            let cells = (gone.x..gone.x + gone.cells.len() as u16)
                .filter(|&x| x < a.right())
                .map(|x| buf[(x, gone.y)].clone())
                .collect();
            self.todo.insert(
                0,
                Run {
                    x: gone.x,
                    y: gone.y,
                    cells,
                    url: None,
                },
            );
        }
        self.shown = now;
    }

    /// Write the links that changed since the last frame, leaving the cursor where it was.
    pub(crate) fn write<W: Write>(&mut self, w: &mut W) -> io::Result<()> {
        if self.todo.is_empty() {
            return Ok(());
        }
        let mut out = b"\x1b7".to_vec();
        for run in std::mem::take(&mut self.todo) {
            if let Some(url) = &run.url {
                out.extend_from_slice(open(url).as_bytes());
            }
            let cells = run
                .cells
                .iter()
                .enumerate()
                .map(|(i, c)| (run.x + i as u16, run.y, c));
            CrosstermBackend::new(&mut out).draw(cells)?;
            if run.url.is_some() {
                out.extend_from_slice(b"\x1b]8;;\x1b\\");
            }
        }
        out.extend_from_slice(b"\x1b8");
        w.write_all(&out)?;
        w.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Style;

    fn written(links: &mut Links) -> String {
        let mut out = Vec::new();
        links.write(&mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn only_web_addresses_with_a_plain_host() {
        assert!(web("https://example.com/a?q=1").is_some());
        for bad in [
            "javascript:alert(1)",
            "ftp://x.org",
            "https://good.com@evil.com",
            "https://x.com/\x07",
        ] {
            assert_eq!(web(bad), None, "{bad}");
        }
    }

    #[test]
    fn files_that_exist_and_cannot_run() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("a.rs");
        std::fs::write(&f, "x").unwrap();
        std::fs::write(d.path().join("go.sh"), "x").unwrap();
        let p = format!("{}:3:1", f.display());
        let canon = std::fs::canonicalize(&f).unwrap();
        assert_eq!(file(&p), Some(format!("file://{}", canon.display())));
        assert_eq!(file(&format!("{}/go.sh", d.path().display())), None);
        assert_eq!(file(&d.path().display().to_string()), None);
    }

    #[test]
    fn a_wrapped_link_is_one_link_on_both_rows_and_written_once() {
        let url = format!("https://example.com/{}/end", "x".repeat(40));
        let mut buf = Buffer::empty(Rect::new(0, 0, 40, 3));
        buf.set_string(2, 0, &url[..38], Style::default());
        buf.set_string(2, 1, &url[38..], Style::default());
        buf.set_string(2, 2, "next", Style::default());
        let mut links = Links::default();
        links.scan(&buf);
        let out = written(&mut links);
        assert_eq!(out.matches(&open(&url)).count(), 2, "{out:?}");
        assert!(!out.contains("next"));
        links.scan(&buf);
        assert_eq!(written(&mut links), "");
    }

    #[test]
    fn a_short_line_ending_in_a_link_keeps_the_next_line_out() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 60, 2));
        buf.set_string(0, 0, "see https://example.com", Style::default());
        buf.set_string(0, 1, "Then more", Style::default());
        let mut links = Links::default();
        links.scan(&buf);
        assert!(written(&mut links).contains(&open("https://example.com")));
    }
}
