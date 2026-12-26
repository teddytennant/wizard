//! Long pastes. A log pasted whole would push what was typed around it out of the composer, so
//! it stands there as one marker (`[pasted #1 · 60 lines]`) and goes out as the text. Pasting
//! the same again right after its marker puts the text in its place, to edit.
//!
//! A marker is whole or it is gone: half of one would be sent as it is, and the text lost.

use std::path::{Path, PathBuf};

use crate::text::width;

/// Pastes of at least this many lines, or this many characters, become markers. The composer
/// shows eight rows.
const LINES: usize = 6;
const CHARS: usize = 1200;

/// The first of the characters that markers are folded to (a private use plane).
const FOLDED: u32 = 0x10_0000;

#[derive(Debug, Default)]
pub struct Pastes {
    /// Kept for the whole session: an earlier draft, with its markers, can come back.
    list: Vec<(String, String)>,
}

impl Pastes {
    /// What to put in the draft for a paste: its marker when it is long.
    pub fn add(&mut self, text: &str) -> String {
        let lines = text.trim_end_matches('\n').lines().count();
        let chars = text.chars().count();
        if lines < LINES && chars < CHARS {
            return text.to_string();
        }
        if let Some((m, _)) = self.list.iter().find(|(_, t)| t == text) {
            return m.clone();
        }
        let size = match lines {
            0 | 1 => format!("{} chars", crate::feel::compact(chars as u64)),
            n => format!("{n} lines"),
        };
        let marker = format!("[pasted #{} · {size}]", self.list.len() + 1);
        self.list.push((marker.clone(), text.to_string()));
        marker
    }

    /// What to put in the draft for an image: a marker that goes out as `@path`, which wizard
    /// attaches the image for.
    pub fn add_image(&mut self, image: &Path, dir: &Path) -> std::io::Result<String> {
        let at = format!("@{}", plain_path(image, dir)?.display());
        if let Some((m, _)) = self.list.iter().find(|(_, t)| *t == at) {
            return Ok(m.clone());
        }
        let name = image.file_name().unwrap_or_default().to_string_lossy();
        let name = crate::text::clean(&name);
        let marker = format!("[image #{} · {name}]", self.list.len() + 1);
        self.list.push((marker.clone(), at));
        Ok(marker)
    }

    /// Where the markers are in `draft`, in bytes, in order.
    fn spans(&self, draft: &str) -> Vec<(usize, usize, usize)> {
        let mut v: Vec<_> = (0..self.list.len())
            .flat_map(|n| {
                let m = &self.list[n].0;
                draft
                    .match_indices(m.as_str())
                    .map(move |(i, _)| (i, i + m.len(), n))
            })
            .collect();
        v.sort();
        v
    }

    /// The draft with every marker as one character, which nothing can cut into. They are from
    /// a range with no characters of its own.
    pub fn fold(&self, draft: &str) -> String {
        let (mut out, mut at) = (String::new(), 0);
        for (start, end, n) in self.spans(draft) {
            out.push_str(&draft[at..start]);
            out.extend(char::from_u32(FOLDED + n as u32));
            at = end;
        }
        out + &draft[at..]
    }

    /// The draft that [`fold`](Self::fold) was given.
    pub fn unfold(&self, folded: &str) -> String {
        let mut out = String::new();
        for c in folded.chars() {
            let n = (c as u32).checked_sub(FOLDED);
            match n.and_then(|n| self.list.get(n as usize)) {
                Some((marker, _)) => out.push_str(marker),
                None => out.push(c),
            }
        }
        out
    }

    /// The marker of `text` that ends at `cursor`: pasting it again opens it up.
    pub fn marker_before(&self, draft: &str, cursor: usize, text: &str) -> Option<usize> {
        let found = self.spans(draft).into_iter();
        found
            .filter(|(_, end, n)| *end == cursor && self.list[*n].1 == text)
            .map(|(start, ..)| start)
            .next()
    }

    /// The draft with every marker as the text it stands for. What was pasted is not looked
    /// at, so a marker inside it stays as it is.
    pub fn expand(&self, draft: &str) -> String {
        let mut out = String::new();
        let mut at = 0;
        for (start, end, n) in self.spans(draft) {
            out.push_str(&draft[at..start]);
            let text = &self.list[n].1;
            // a file is only one when it stands between spaces
            let file = text.starts_with('@') && self.list[n].0.starts_with("[image ");
            if file && !out.is_empty() && !out.ends_with(char::is_whitespace) {
                out.push(' ');
            }
            out.push_str(text);
            if file && draft[end..].starts_with(|c: char| !c.is_whitespace()) {
                out.push(' ');
            }
            at = end;
        }
        out.push_str(&draft[at..]);
        out
    }

    /// Text that comes back to the composer, its pastes as markers again.
    pub fn collapse(&self, text: &str) -> String {
        let mut out = text.to_string();
        // the longest first, so that one inside another does not break it up
        let mut all: Vec<_> = self.list.iter().collect();
        all.sort_by_key(|(_, t)| std::cmp::Reverse(t.len()));
        for (marker, t) in all {
            out = out.replace(t.as_str(), marker);
            // what was sent lost the newline that ended it
            if let Some(start) = out.strip_suffix(t.trim_end()) {
                out = format!("{start}{marker}");
            }
        }
        out
    }

    /// `before` became `after`, with the cursor at `cursor`. When that cut into a marker, the
    /// draft with all of it gone, and where the cursor goes.
    pub fn cut_whole(&self, before: &str, after: &str, cursor: usize) -> Option<(String, usize)> {
        let gone = before.len().checked_sub(after.len()).filter(|n| *n > 0)?;
        // every way to delete leaves the cursor where the deleted text was
        let (from, to) = (cursor, cursor + gone);
        if before.get(..from)? != after.get(..from)? || before.get(to..)? != after.get(from..)? {
            return None;
        }
        let (mut start, mut end) = (from, to);
        for (a, b, _) in self.spans(before) {
            if a < to && b > from {
                start = start.min(a);
                end = end.max(b);
            }
        }
        (start < from || end > to)
            .then(|| (format!("{}{}", &before[..start], &before[end..]), start))
    }

    /// A place for a cursor at `at` that is not inside a marker: the side it was moving to.
    pub fn outside(&self, draft: &str, was: usize, at: usize) -> usize {
        match self
            .spans(draft)
            .into_iter()
            .find(|(a, b, _)| *a < at && at < *b)
        {
            Some((a, _, _)) if at < was => a,
            Some((_, b, _)) => b,
            None => at,
        }
    }
}

/// The image a paste is the path of, as a terminal gives for a dropped file.
pub fn image_path(text: &str) -> Option<PathBuf> {
    let t = text.trim().trim_matches(['\'', '"']);
    if t.contains('\n') || width(t) > 1000 {
        return None;
    }
    #[cfg(windows)]
    let t = t.strip_prefix("file:///").unwrap_or(t);
    let t = t.strip_prefix("file://").unwrap_or(t);
    // as it is, or with the spaces a shell needs escaped
    [t.to_string(), t.replace('\\', "")]
        .iter()
        .map(PathBuf::from)
        .find(|p| is_image(p) && p.is_file())
        .and_then(|p| p.canonicalize().ok())
        .map(plain)
}

/// Without the `\\?\` Windows puts before a path it made absolute.
pub(crate) fn plain(p: PathBuf) -> PathBuf {
    match p.to_str().and_then(|p| p.strip_prefix(r"\\?\")) {
        Some(rest) if cfg!(windows) && rest.as_bytes().get(1) == Some(&b':') => rest.into(),
        _ => p,
    }
}

fn is_image(p: &Path) -> bool {
    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
    ["png", "jpg", "jpeg", "gif", "webp"].contains(&ext.to_ascii_lowercase().as_str())
}

/// A path wizard can be given for `image`. It reads `@path` up to the first space, so an image
/// whose path has one is copied to where it has none.
fn plain_path(image: &Path, dir: &Path) -> std::io::Result<PathBuf> {
    if !image.to_string_lossy().contains(char::is_whitespace) {
        return Ok(image.to_path_buf());
    }
    let name = image.file_name().unwrap_or_default().to_string_lossy();
    let name: String = name
        .chars()
        .map(|c| if c.is_whitespace() { '-' } else { c })
        .collect();
    let to = private_file(dir, &name)?;
    // not `fs::copy`, which would give it the image's permissions too
    std::fs::write(&to, std::fs::read(image)?)?;
    Ok(to)
}

/// A new empty file in `dir` that only the user can read, `name` at its end.
fn private_file(dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;
    crate::files::private_dir(dir)?;
    for n in 0..10_000 {
        let path = dir.join(format!("{}-{n}-{name}", std::process::id()));
        let mut open = std::fs::OpenOptions::new();
        #[cfg(unix)]
        open.mode(0o600);
        match open.write(true).create_new(true).open(&path) {
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("no free name"))
}

/// Where the TUI keeps images it had to write: wizard reads one when the message is sent, and a
/// message can wait in the queue or come back later.
pub fn image_dir() -> PathBuf {
    crate::files::runtime_dir("wizard-tui-images")
}

/// The image on the clipboard of the machine the TUI runs on, written to a file in `dir`.
#[cfg(windows)]
pub async fn clipboard_image(dir: PathBuf) -> Option<PathBuf> {
    // PowerShell reads the path from its environment, where nothing in it needs quotes
    const SAVE: &str = "Add-Type -AssemblyName System.Windows.Forms, System.Drawing; \
        $i = [Windows.Forms.Clipboard]::GetImage(); if (!$i) { exit 1 }; \
        $i.Save($env:WIZARD_IMAGE, [Drawing.Imaging.ImageFormat]::Png)";
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let path = private_file(&dir, "clipboard.png").ok()?;
    let saved = tokio::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-STA", "-Command", SAVE])
        .env("WIZARD_IMAGE", &path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .kill_on_drop(true)
        .status();
    let saved = tokio::time::timeout(std::time::Duration::from_secs(10), saved).await;
    if matches!(saved, Ok(Ok(s)) if s.success()) {
        return Some(path);
    }
    let _ = std::fs::remove_file(&path);
    None
}

/// The image on the clipboard of the machine the TUI runs on, written to a file in `dir`.
#[cfg(unix)]
pub async fn clipboard_image(dir: PathBuf) -> Option<PathBuf> {
    const READ: &[&[&str]] = &[
        &["wl-paste", "--no-newline", "--type", "image/png"],
        &["xclip", "-selection", "clipboard", "-t", "image/png", "-o"],
        &["pngpaste", "-"],
    ];
    for cmd in READ {
        let out = tokio::process::Command::new(cmd[0])
            .args(&cmd[1..])
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output();
        let out = tokio::time::timeout(std::time::Duration::from_secs(3), out).await;
        if let Ok(Ok(out)) = out {
            if out.stdout.starts_with(b"\x89PNG\r\n\x1a\n") {
                let path = private_file(&dir, "clipboard.png").ok()?;
                std::fs::write(&path, &out.stdout).ok()?;
                return Some(path);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(n: usize) -> String {
        (1..=n).map(|i| format!("line {i}\n")).collect()
    }

    #[test]
    fn long_pastes_are_markers_and_go_out_as_text() {
        let mut p = Pastes::default();
        assert_eq!(p.add("two\nlines"), "two\nlines");
        let (a, b) = (log(60), "x".repeat(2000));
        assert_eq!(p.add(&a), "[pasted #1 · 60 lines]");
        assert_eq!(p.add(&b), "[pasted #2 · 2k chars]");
        assert_eq!(p.add(&a), "[pasted #1 · 60 lines]", "the same is the same");
        let draft = "fix [pasted #1 · 60 lines] and [pasted #2 · 2k chars] [pasted #9 · 1 line]";
        let sent = format!("fix {a} and {b} [pasted #9 · 1 line]");
        assert_eq!(p.expand(draft), sent);
        assert_eq!(p.collapse(&sent), draft);
        // a paste that has a marker's words in it is sent as it was
        let odd = format!("[pasted #1 · 60 lines]\n{}", log(8));
        let m = p.add(&odd);
        assert_eq!(p.expand(&m), odd);
    }

    #[cfg(unix)]
    #[test]
    fn an_image_goes_out_as_a_path_wizard_reads() {
        let dir = std::env::temp_dir().join(format!("wizard-tui-image-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("with space")).unwrap();
        let plain = dir.join("shot.png");
        let spaced = dir.join("with space").join("Screen Shot 1.PNG");
        for f in [&plain, &spaced] {
            std::fs::write(f, "png").unwrap();
        }
        let (a, b) = (plain.to_str().unwrap(), spaced.to_str().unwrap());
        // as terminals give them
        for (pasted, file) in [
            (a.to_string(), &plain),
            (format!("{a}\n"), &plain),
            (format!("file://{a}"), &plain),
            (format!("'{b}'"), &spaced),
            (b.replace(' ', "\\ "), &spaced),
        ] {
            let got = image_path(&pasted);
            assert_eq!(got, file.canonicalize().ok(), "{pasted:?}");
        }
        for not in [
            "shot.png",
            "/nowhere/shot.png",
            "see a.png",
            "/etc/passwd",
            "",
        ] {
            assert_eq!(image_path(not), None, "{not:?}");
        }
        let mut p = Pastes::default();
        let out = dir.join("out");
        let m = p.add_image(&plain, &out).unwrap();
        assert_eq!(m, "[image #1 · shot.png]");
        // between spaces, or wizard does not see it
        assert_eq!(p.expand(&format!("what is{m}?")), format!("what is @{a} ?"));
        assert_eq!(p.expand(&m), format!("@{a}"));
        assert_eq!(
            p.collapse(&format!("what is @{a} ?")),
            format!("what is {m} ?")
        );
        let sent = p.add_image(&spaced, &out).map(|m| p.expand(&m)).unwrap();
        assert!(!sent.contains(char::is_whitespace), "{sent}");
        let copy = Path::new(sent.strip_prefix('@').unwrap());
        assert_eq!(std::fs::read(copy).unwrap(), b"png");
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(copy).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "only the user can read it");
        // a directory others can get into, or a link, is not used
        let open = dir.join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        let link = dir.join("link");
        std::os::unix::fs::symlink(&out, &link).unwrap();
        for bad in [&open, &link] {
            assert!(
                Pastes::default().add_image(&spaced, bad).is_err(),
                "{bad:?}"
            );
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_marker_is_whole_or_gone() {
        let mut p = Pastes::default();
        let m = p.add(&log(60));
        let before = format!("fix {m} thanks");
        let (a, b) = (4, 4 + m.len());
        // any cut that touches it, from either side or the middle, takes all of it
        for (from, to) in [
            (b - 1, b),
            (a, a + 1),
            (a + 3, a + 9),
            (b - 6, b),
            (2, a + 2),
        ] {
            let after = format!("{}{}", &before[..from], &before[to..]);
            let (text, cursor) = p.cut_whole(&before, &after, from).expect("cut into it");
            assert_eq!(
                text,
                format!("{} thanks", &before[..from.min(a)]),
                "{from}..{to}"
            );
            assert_eq!(cursor, from.min(a));
        }
        // one that does not, or that takes exactly it, is left alone
        for (from, to) in [(0, 1), (a, b), (b, b + 1), (0, b)] {
            let after = format!("{}{}", &before[..from], &before[to..]);
            assert_eq!(p.cut_whole(&before, &after, from), None, "{from}..{to}");
        }
        // the cursor goes past it, never into it
        assert_eq!(p.outside(&before, a, a + 1), b);
        assert_eq!(p.outside(&before, b, b - 1), a);
        assert_eq!(p.outside(&before, 0, 2), 2);
        assert_eq!(p.marker_before(&before, b, &log(60)), Some(a));
        assert_eq!(p.marker_before(&before, b, "other"), None);
    }
}
