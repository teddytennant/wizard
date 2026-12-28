//! Links the terminal opens on cmd-click (ctrl-click off macOS): web addresses and files,
//! written as OSC 8 hyperlinks. The terminal opens them, so over SSH they open on the
//! computer in front of the user, never on the one running the look.
//!
//! A ratatui cell has no room for a link, so a look finds them in the finished frame.
//! [`Links::scan`] reads the drawn rows for web addresses and for paths that exist, follows
//! one that wraps onto the next row, and picks up cells a renderer tagged with [`tag`] (a
//! Markdown label). [`Links::write`] writes those cells again inside OSC 8 once the frame is
//! on screen. Only http and https links with a host and plain, non-executable files are
//! linked; a label that names another address than its target is not.

use std::collections::HashMap;
use std::io::{self, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::text::Span;

/// `url` if it is an http or https address with a plain host, with anything a terminal
/// could choke on percent-encoded. `None` for other schemes, user info (`https://good@evil`),
/// spaces and control characters, and hosts outside ASCII, which can pass for others.
pub fn web(url: &str) -> Option<String> {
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
    if host.is_empty()
        || !host.chars().all(host_ok)
        || !host.contains(|c: char| c.is_ascii_alphanumeric())
    {
        return None;
    }
    Some(encode(url))
}

/// A `file:///` link to `path` (relative to `cwd`, `~` for the home directory, an optional
/// `:line` or `:line:col` after it) if it names a plain file that opening cannot run: not
/// executable, and not a kind macOS or a desktop runs when opened.
pub fn file(path: &str, cwd: &Path) -> Option<String> {
    let path = strip_line(path);
    let p = match path.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var_os("HOME")?).join(rest),
        None => cwd.join(path),
    };
    let meta = std::fs::metadata(&p).ok()?;
    #[cfg(unix)]
    let runs = std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o111 != 0;
    #[cfg(not(unix))]
    let runs = {
        let _ = &meta;
        false
    };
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
    let abs = abs.to_string_lossy();
    #[cfg(windows)]
    let abs = format!("/{}", abs.trim_start_matches(r"\\?\").replace('\\', "/"));
    Some(format!("file://{}", encode(&abs)))
}

/// The path in a `file://` URL: `/C:/x` is `C:/x` on Windows.
fn url_path(path: &str) -> String {
    let path = match path.strip_prefix('/') {
        Some(rest) if cfg!(windows) && rest.as_bytes().get(1) == Some(&b':') => rest,
        _ => path,
    };
    path.to_string()
}

/// A Markdown link's target if it is safe to link and `label` names no other place:
/// `[https://good.com](https://evil.com)` and `[good.com](https://evil.com)` get `None`.
pub fn markdown(label: &str, target: &str, cwd: &Path) -> Option<String> {
    let url = match target.strip_prefix("file://") {
        Some(path) => file(&url_path(&decode(path)), cwd)?,
        None => web(target).or_else(|| file(target, cwd))?,
    };
    let host = |u: &str| {
        let rest = u.split_once("://").map_or(u, |(_, r)| r);
        let h = rest.split(['/', '?', '#']).next().unwrap_or("");
        h.trim_start_matches("www.").to_ascii_lowercase()
    };
    let honest = label.split_whitespace().all(|w| match classify(w, cwd) {
        Some((_, named)) => named == url,
        None => {
            let w = trim_end(w);
            let domain = w.contains('.')
                && w.chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '/'))
                && w.split('/')
                    .next()
                    .and_then(|h| h.rsplit('.').next())
                    .is_some_and(|tld| {
                        tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphabetic())
                    });
            !domain || host(w) == host(&url)
        }
    });
    honest.then_some(url)
}

/// The links in `text`: byte ranges and their targets. Web addresses (with `www.` taken as
/// https), `file://` URLs and paths that exist; a word ends at whitespace, and sentence
/// punctuation or an unbalanced bracket after it is left out.
pub fn find(text: &str, cwd: &Path) -> Vec<(Range<usize>, String)> {
    let mut out = Vec::new();
    let mut at = 0;
    for word in text.split_whitespace() {
        let start = at + text[at..].find(word).unwrap_or(0);
        at = start + word.len();
        if let Some((r, url)) = classify(word, cwd) {
            out.push((start + r.start..start + r.end, url));
        }
    }
    out
}

/// The link inside one whitespace-free word, as a range within it.
fn classify(word: &str, cwd: &Path) -> Option<(Range<usize>, String)> {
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
    let url = if lower[start..].starts_with("www.") {
        web(&format!("https://{w}"))?
    } else if lower[start..].starts_with("file://") {
        file(&url_path(&decode(&w[7..])), cwd)?
    } else if lower[start..].starts_with("http") && w.contains("://") {
        web(w)?
    } else {
        let p = strip_line(w);
        // `src\lib.rs` and `C:\x`
        let parts = |c: char| cfg!(windows) && matches!(c, '\\' | ':');
        let pathy = p.contains('/')
            || p.contains(parts)
            || p.rsplit_once('.').is_some_and(|(a, e)| {
                !a.is_empty() && !e.is_empty() && e.chars().all(|c| c.is_ascii_alphanumeric())
            });
        let ok = |c: char| {
            parts(c) || c.is_alphanumeric() || matches!(c, '.' | '/' | '_' | '-' | '~' | '+' | '@')
        };
        if !pathy || !p.chars().all(ok) || p.chars().all(|c| c == '.' || c == '/') {
            return None;
        }
        file(w, cwd)?
    };
    Some((start..end, url))
}

/// `word` without sentence punctuation or an unbalanced closing bracket at its end.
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

/// `path` without a `:line` or `:line:col` after it.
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

/// Percent-encode what a URL inside OSC 8 cannot carry as is.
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

type Interner = (Vec<String>, HashMap<String, u32>);

fn registry() -> &'static Mutex<Interner> {
    static R: OnceLock<Mutex<Interner>> = OnceLock::new();
    R.get_or_init(Mutex::default)
}

/// An underline colour that marks a span as a link to `url`, for a label whose target is not
/// its text. [`Links::scan`] reads it back and takes it off before the frame is written, so it
/// never reaches the terminal. `url` should come from [`web`], [`file`] or [`markdown`].
pub fn tag(url: &str) -> Color {
    let mut r = registry().lock().unwrap_or_else(|e| e.into_inner());
    let id = match r.1.get(url) {
        Some(id) => *id,
        None => {
            r.0.push(url.to_string());
            let id = r.0.len() as u32;
            r.1.insert(url.to_string(), id);
            id
        }
    };
    // ids start at 1 and stay under 2^24, so the colour is never black and never wraps
    Color::Rgb((id >> 16) as u8, (id >> 8) as u8, id as u8)
}

/// The target a [`tag`] stands for.
pub fn url_of(c: Color) -> Option<String> {
    let Color::Rgb(r, g, b) = c else {
        return None;
    };
    let id = (r as usize) << 16 | (g as usize) << 8 | b as usize;
    let r = registry().lock().unwrap_or_else(|e| e.into_inner());
    r.0.get(id.checked_sub(1)?).cloned()
}

/// `spans` split at the links in their text, each link [`tag`]ged. A span already tagged is
/// left alone. Tag before wrapping, and a link broken across rows stays one link.
pub fn tag_spans(spans: Vec<Span<'static>>, cwd: &Path) -> Vec<Span<'static>> {
    let mut out = Vec::with_capacity(spans.len());
    for span in spans {
        let found = if span.style.underline_color.and_then(url_of).is_some() {
            Vec::new()
        } else {
            find(&span.content, cwd)
        };
        if found.is_empty() {
            out.push(span);
            continue;
        }
        let text = span.content.as_ref();
        let mut at = 0;
        for (r, url) in &found {
            if r.start > at {
                out.push(Span::styled(text[at..r.start].to_string(), span.style));
            }
            out.push(Span::styled(
                text[r.clone()].to_string(),
                span.style.underline_color(tag(url)),
            ));
            at = r.end;
        }
        if at < text.len() {
            out.push(Span::styled(text[at..].to_string(), span.style));
        }
    }
    out
}

/// Cells written again around an OSC 8 link, or plain to take a link off.
#[derive(Clone, Debug, PartialEq)]
struct Run {
    x: u16,
    y: u16,
    cells: Vec<Cell>,
    url: Option<String>,
}

/// The links of the frame on screen. Call [`scan`](Links::scan) last thing in the draw closure
/// and [`write`](Links::write) after the draw.
#[derive(Debug, Default)]
pub struct Links {
    cwd: PathBuf,
    area: Rect,
    shown: Vec<Run>,
    todo: Vec<Run>,
}

impl Links {
    /// Paths are looked up under `cwd`.
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Links {
            cwd: cwd.into(),
            ..Links::default()
        }
    }

    /// The screen was cleared: every link goes out again with the next frame.
    pub fn forget(&mut self) {
        self.shown.clear();
    }

    /// Find the links in a finished frame and take the [`tag`]s off its cells.
    pub fn scan(&mut self, buf: &mut Buffer) {
        if buf.area != self.area {
            self.area = buf.area;
            self.shown.clear();
        }
        let a = buf.area;
        let mut runs = Vec::new();
        // tagged cells, a run per row
        for y in a.top()..a.bottom() {
            let mut x = a.left();
            while x < a.right() {
                let Some(url) = url_of(buf[(x, y)].underline_color) else {
                    x += 1;
                    continue;
                };
                let from = x;
                while x < a.right() && url_of(buf[(x, y)].underline_color).as_ref() == Some(&url) {
                    buf[(x, y)].underline_color = Color::Reset;
                    x += 1;
                }
                runs.push((from, y, x - from, url));
            }
        }
        // addresses and paths in the text, joined across a wrap
        let rows: Vec<Vec<(u16, String)>> = (a.top()..a.bottom())
            .map(|y| {
                (a.left()..a.right())
                    .map(|x| {
                        let taken = runs
                            .iter()
                            .any(|r| r.1 == y && (r.0..r.0 + r.2).contains(&x));
                        let s = buf[(x, y)].symbol();
                        (
                            x,
                            if taken || s.is_empty() {
                                " ".into()
                            } else {
                                s.to_string()
                            },
                        )
                    })
                    .collect()
            })
            .collect();
        for (i, row) in rows.iter().enumerate() {
            let text: String = row.iter().map(|c| c.1.as_str()).collect();
            let col_of = |byte: usize| {
                let mut n = 0;
                row.iter().position(|c| {
                    n += c.1.len();
                    n > byte
                })
            };
            for (r, url) in find(&text, &self.cwd) {
                let (Some(c0), Some(c1)) = (col_of(r.start), col_of(r.end - 1)) else {
                    continue;
                };
                let mut parts = vec![(i, c0, c1)];
                let mut whole = text[r.clone()].to_string();
                let mut target = url;
                // follow the link onto the rows below while it fills its row to the edge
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
                    let gap = rows[pi].len() - 1 - end;
                    if end != edge || gap >= n1 - n0 {
                        break;
                    }
                    let more: String = next[n0..n1].iter().map(|c| c.1.as_str()).collect();
                    let joined = format!("{whole}{more}");
                    let Some((jr, ju)) = classify(&joined, &self.cwd) else {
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
                    let y = a.top() + pi as u16;
                    if runs
                        .iter()
                        .any(|k| k.1 == y && k.0 <= rows[pi][c0].0 && rows[pi][c1].0 < k.0 + k.2)
                    {
                        continue;
                    }
                    runs.push((
                        rows[pi][c0].0,
                        y,
                        rows[pi][c1].0 - rows[pi][c0].0 + 1,
                        target.clone(),
                    ));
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
            let cells: Vec<Cell> = (gone.x..gone.x + gone.cells.len() as u16)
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
    pub fn write<W: Write>(&mut self, w: &mut W) -> io::Result<()> {
        if self.todo.is_empty() {
            return Ok(());
        }
        let mut out = Vec::new();
        out.extend_from_slice(b"\x1b7");
        for run in std::mem::take(&mut self.todo) {
            if let Some(url) = &run.url {
                out.extend_from_slice(open(url).as_bytes());
            }
            let cells = run
                .cells
                .iter()
                .enumerate()
                .map(|(i, c)| (run.x + i as u16, run.y, c));
            let mut b = CrosstermBackend::new(&mut out);
            b.draw(cells)?;
            if run.url.is_some() {
                out.extend_from_slice(b"\x1b]8;;\x1b\\");
            }
        }
        out.extend_from_slice(b"\x1b8");
        w.write_all(&out)?;
        w.flush()
    }
}

/// The OSC 8 that starts a link to `url`. Its id is the same on every row of a wrapped link,
/// so the terminal underlines it as one. `\x1b]8;;\x1b\\` ends it.
pub fn open(url: &str) -> String {
    let id = url.bytes().fold(0x811c_9dc5u32, |h, b| {
        (h ^ b as u32).wrapping_mul(0x0100_0193)
    });
    format!("\x1b]8;id={id:x};{url}\x1b\\")
}

/// A cell that ends a word: space, or the box drawing a look frames text with.
fn blank(s: &str) -> bool {
    s.chars()
        .all(|c| c == ' ' || ('\u{2500}'..='\u{259f}').contains(&c))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Style;

    fn dir() -> PathBuf {
        let d = std::env::temp_dir().join(format!("tuikit-link-{}", std::process::id()));
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::write(d.join("src/lib.rs"), "x").unwrap();
        std::fs::write(d.join("notes.md"), "x").unwrap();
        std::fs::write(d.join("run.command"), "x").unwrap();
        std::fs::write(d.join("tool"), "x").unwrap();
        #[cfg(unix)]
        {
            #[cfg(unix)]
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(d.join("tool"), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        let d = std::fs::canonicalize(d).unwrap();
        #[cfg(windows)]
        let d = PathBuf::from(
            d.display()
                .to_string()
                .trim_start_matches(r"\\?\")
                .replace('\\', "/"),
        );
        d
    }

    fn urls(text: &str, cwd: &Path) -> Vec<(String, String)> {
        find(text, cwd)
            .into_iter()
            .map(|(r, u)| (text[r].to_string(), u))
            .collect()
    }

    #[test]
    fn only_web_addresses_with_a_plain_host() {
        assert_eq!(
            web("https://example.com/a?q=1").as_deref(),
            Some("https://example.com/a?q=1")
        );
        assert_eq!(web("HTTP://x.org").as_deref(), Some("HTTP://x.org"));
        for bad in [
            "javascript:alert(1)",
            "ftp://x.org/f",
            "file:///etc/passwd",
            "https://",
            "https://good.com@evil.com/",
            "https://exa\u{0430}mple.com",
            "https://x.com/a b",
            "https://x.com/\x1b]8;;\x07",
            "ssh://host",
        ] {
            assert_eq!(web(bad), None, "{bad}");
        }
        assert_eq!(
            web("https://x.com/caf\u{e9}").as_deref(),
            Some("https://x.com/caf%C3%A9")
        );
    }

    #[test]
    fn files_that_exist_and_cannot_run() {
        let d = dir();
        let lib = format!(
            "file:///{}/src/lib.rs",
            d.display().to_string().trim_start_matches('/')
        );
        assert_eq!(file("src/lib.rs", &d), Some(lib.clone()));
        assert_eq!(file("src/lib.rs:12:3", &d), Some(lib.clone()));
        assert_eq!(
            file(&format!("{}/src/lib.rs:4", d.display()), &d),
            Some(lib)
        );
        assert_eq!(file("src", &d), None);
        assert_eq!(file("missing.rs", &d), None);
        assert_eq!(file("run.command", &d), None);
        #[cfg(unix)]
        assert_eq!(file("tool", &d), None);
    }

    #[test]
    fn finds_addresses_and_paths_in_prose() {
        let d = dir();
        let lib = format!(
            "file:///{}/src/lib.rs",
            d.display().to_string().trim_start_matches('/')
        );
        assert_eq!(
            urls(
                "see https://example.com/a/b?q=1. Then (www.example.org) and src/lib.rs:1, ok",
                &d
            ),
            vec![
                (
                    "https://example.com/a/b?q=1".into(),
                    "https://example.com/a/b?q=1".into()
                ),
                ("www.example.org".into(), "https://www.example.org".into()),
                ("src/lib.rs:1".into(), lib.clone()),
            ]
        );
        assert_eq!(
            urls(
                &format!(
                    "file:///{}/src/lib.rs",
                    d.display().to_string().trim_start_matches('/')
                ),
                &d
            )
            .len(),
            1
        );
        assert!(urls("e.g. 3.5 javascript:alert(1) ftp://x.org missing/x.rs", &d).is_empty());
        assert_eq!(
            urls("[docs](https://example.com/docs)", &d),
            vec![(
                "https://example.com/docs".into(),
                "https://example.com/docs".into()
            )]
        );
    }

    #[test]
    fn a_label_that_names_another_place_is_not_linked() {
        let d = dir();
        let m = |l: &str, t: &str| markdown(l, t, &d);
        assert_eq!(
            m("the docs", "https://example.com/docs").as_deref(),
            Some("https://example.com/docs")
        );
        assert_eq!(
            m("example.com", "https://www.example.com/x").as_deref(),
            Some("https://www.example.com/x")
        );
        assert_eq!(m("https://good.com", "https://evil.com"), None);
        assert_eq!(m("good.com", "https://evil.com"), None);
        assert_eq!(m("hidden", "javascript:alert(1)"), None);
        assert_eq!(m("ftp", "ftp://x.org/f"), None);
        assert!(m("the lib", "src/lib.rs").is_some());
    }

    fn put(buf: &mut Buffer, x: u16, y: u16, s: &str) {
        buf.set_string(x, y, s, Style::default());
    }

    fn written(links: &mut Links) -> String {
        let mut out = Vec::new();
        links.write(&mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn a_link_is_written_inside_osc8_once() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 40, 3));
        put(&mut buf, 2, 1, "go to https://example.com now");
        let mut links = Links::new(dir());
        links.scan(&mut buf);
        let out = written(&mut links);
        let open = open("https://example.com");
        assert!(out.starts_with("\x1b7"), "{out:?}");
        assert!(out.contains(&open), "{out:?}");
        let after = &out[out.find(&open).unwrap() + open.len()..];
        let text: String = crate::ansi::strip(after.split("\x1b]8;;").next().unwrap());
        assert_eq!(text, "https://example.com");
        assert!(out.ends_with("\x1b8"));
        // the same frame again writes nothing
        links.scan(&mut buf);
        assert_eq!(written(&mut links), "");
    }

    #[test]
    fn a_wrapped_link_is_one_link_on_both_rows() {
        let url = format!("https://example.com/{}/end", "x".repeat(40));
        let mut buf = Buffer::empty(Rect::new(0, 0, 40, 4));
        put(&mut buf, 2, 0, &url[..38]);
        put(&mut buf, 2, 1, &url[38..]);
        put(&mut buf, 2, 2, "next");
        let mut links = Links::new(dir());
        links.scan(&mut buf);
        let out = written(&mut links);
        let open = open(&url);
        assert_eq!(out.matches(&open).count(), 2, "{out:?}");
        assert!(!out.contains("next"));
    }

    #[test]
    fn a_short_line_ending_in_a_link_does_not_swallow_the_next() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 60, 2));
        put(&mut buf, 0, 0, "see https://example.com");
        put(&mut buf, 0, 1, "Then more");
        let mut links = Links::new(dir());
        links.scan(&mut buf);
        assert!(written(&mut links).contains(";https://example.com\x1b\\"));
    }

    #[test]
    fn a_tagged_label_links_and_the_tag_never_reaches_the_terminal() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 1));
        let st = Style::default().underline_color(tag("https://example.com/docs"));
        buf.set_string(0, 0, "the docs", st);
        let mut links = Links::new(dir());
        links.scan(&mut buf);
        assert!((0..8).all(|x| buf[(x, 0)].underline_color == Color::Reset));
        let out = written(&mut links);
        assert!(out.contains(";https://example.com/docs\x1b\\"), "{out:?}");
        assert!(crate::ansi::strip(&out).contains("the docs"));
    }

    #[test]
    fn a_link_that_goes_away_is_written_plain() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 30, 1));
        put(&mut buf, 0, 0, "https://example.com");
        let mut links = Links::new(dir());
        links.scan(&mut buf);
        written(&mut links);
        let mut buf = Buffer::empty(Rect::new(0, 0, 30, 1));
        put(&mut buf, 0, 0, "https://example.org");
        links.scan(&mut buf);
        let out = written(&mut links);
        // the old run is drawn plain first, then the new one linked
        let plain = out.find("https://").unwrap();
        let linked = out.find("\x1b]8;id=").unwrap();
        assert!(plain < linked, "{out:?}");
    }
}
