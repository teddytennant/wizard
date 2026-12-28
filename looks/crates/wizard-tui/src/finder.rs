//! Finding files for `@`, on a thread of its own: listing a large project and matching all of
//! it takes longer than a key should. What is asked last is answered, and every answer says
//! what it is for, so one for an earlier query is never shown or picked.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};

/// How many matches are given. All of them are counted.
const GIVEN: usize = 200;
/// Where looking through a directory that is no repository stops. It is said when it does.
const WALKED: usize = 500_000;

pub enum Ask {
    /// The list was opened: the files may have changed since the last time.
    Open(String),
    Query(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    /// What was asked.
    pub query: String,
    /// Paths as they go after `@`, a directory's with a `/` at its end, and which of their
    /// characters matched.
    pub matches: Vec<(String, Vec<usize>)>,
    pub total: usize,
    /// All there is was looked through.
    pub complete: bool,
    /// There was too much to look through all of it.
    pub cut: bool,
}

/// Answer what is asked until nobody can ask any more.
pub fn spawn(cwd: PathBuf, answer: impl Fn(Found) -> bool + Send + 'static) -> Sender<Ask> {
    let (tx, rx) = channel();
    let run = move || run(&cwd, &rx, answer);
    let _ = std::thread::Builder::new()
        .name("wizard-tui-files".into())
        .spawn(run);
    tx
}

fn run(cwd: &Path, rx: &Receiver<Ask>, answer: impl Fn(Found) -> bool) {
    let (mut files, mut cut, mut listed) = (Vec::new(), false, false);
    while let Ok(mut ask) = rx.recv() {
        let mut open = false;
        let query = loop {
            let q = match ask {
                Ask::Open(q) => {
                    open = true;
                    q
                }
                Ask::Query(q) => q,
            };
            // the last one is what is wanted
            match rx.try_recv() {
                Ok(next) => ask = next,
                Err(_) => break q,
            }
        };
        if let Some(found) = browse(cwd, &query) {
            if !answer(found) {
                return;
            }
            continue;
        }
        let found = |files: &[String], cut, complete| Found {
            complete,
            cut,
            ..search(files, &query)
        };
        // what is known comes at once, and it is not the last word until it is up to date
        let fresh = listed && !open;
        if !answer(found(&files, cut, fresh)) {
            return;
        }
        if !fresh {
            (files, cut) = list(cwd, WALKED);
            listed = true;
            if !answer(found(&files, cut, true)) {
                return;
            }
        }
    }
}

/// Every file of the project and every directory they are in, nearest first, and whether there
/// were too many.
fn list(cwd: &Path, most: usize) -> (Vec<String>, bool) {
    let (files, cut) = match of_git(cwd) {
        Some(files) => (files, false),
        None => walk(cwd, most),
    };
    let mut dirs = BTreeSet::new();
    for f in &files {
        for (i, _) in f.match_indices('/') {
            if !dirs.contains(&f[..=i]) {
                dirs.insert(f[..=i].to_string());
            }
        }
    }
    let mut all: Vec<String> = dirs.into_iter().chain(files).collect();
    all.sort_by_cached_key(|p| (p.trim_end_matches('/').matches('/').count(), p.clone()));
    all.dedup();
    (all, cut)
}

/// Git's own list of a repository, which leaves out what it ignores. With `-z` the names are as
/// they are: otherwise git quotes those that are not plain ASCII.
fn of_git(cwd: &Path) -> Option<Vec<String>> {
    let out = std::process::Command::new("git")
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let names = out.stdout.split(|b| *b == 0).filter(|n| !n.is_empty());
    // a name that is not text cannot be put in a message
    let names = names.filter_map(|n| std::str::from_utf8(n).ok().map(str::to_string));
    out.status.success().then(|| names.collect())
}

fn walk(cwd: &Path, most: usize) -> (Vec<String>, bool) {
    let mut out = Vec::new();
    let mut todo = std::collections::VecDeque::from([cwd.to_path_buf()]);
    while let Some(dir) = todo.pop_front() {
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = e.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.starts_with('.') || name == "target" || name == "node_modules" {
                continue;
            }
            let path = e.path();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                todo.push_back(path);
            } else if let Some(rel) = path.strip_prefix(cwd).ok().and_then(Path::to_str) {
                if out.len() >= most {
                    return (out, true);
                }
                out.push(if cfg!(windows) {
                    rel.replace('\\', "/")
                } else {
                    rel.to_string()
                });
            }
        }
    }
    (out, false)
}

/// What in `files` matches: what begins with the query first, then the best of the rest.
fn search(files: &[String], query: &str) -> Found {
    if query.is_empty() {
        let shown = files.iter().take(GIVEN);
        return Found {
            matches: shown.map(|f| (f.clone(), Vec::new())).collect(),
            total: files.len(),
            ..Default::default()
        };
    }
    let lower = query.to_lowercase();
    let mut scored = Vec::new();
    let prepared = tuikit::fuzzy::Prepared::new(query);
    for (i, f) in files.iter().enumerate() {
        if !prepared.is_subsequence(f) {
            continue;
        }
        if let Some(score) = prepared.score_only(f) {
            let name = f.trim_end_matches('/').rsplit('/').next().unwrap_or(f);
            let begins = |s: &str| {
                let head = s.get(..lower.len()).map(str::to_lowercase);
                head.as_deref() == Some(lower.as_str())
            };
            let tier = match () {
                _ if f.to_lowercase() == lower => 0,
                _ if begins(f) => 1,
                _ if begins(name) => 2,
                _ => 3,
            };
            scored.push((tier, -score, i));
        }
    }
    let total = scored.len();
    scored.sort_unstable();
    scored.truncate(GIVEN);
    // which characters matched is only worked out for what is shown
    let shown = scored.into_iter().map(|(.., i)| {
        let m = tuikit::fuzzy::score(query, &files[i]);
        (files[i].clone(), m.map(|m| m.indices).unwrap_or_default())
    });
    Found {
        query: query.to_string(),
        matches: shown.collect(),
        total,
        ..Default::default()
    }
}

/// A path out of the project (`../`, `~/`, `/`) or from here (`./`): what is in that directory.
/// `None` when the query is not one.
fn browse(cwd: &Path, query: &str) -> Option<Found> {
    if matches!(query, "." | ".." | "~") {
        return Some(Found {
            query: query.to_string(),
            matches: vec![(format!("{query}/"), Vec::new())],
            total: 1,
            complete: true,
            ..Default::default()
        });
    }
    let out = ["/", "~/", "./", "../"];
    // `C:\` or `C:/`
    let drive = cfg!(windows)
        && query.starts_with(|c: char| c.is_ascii_alphabetic())
        && matches!(query.get(1..3), Some(":/" | ":\\"));
    if !drive && !out.iter().any(|p| query.starts_with(p)) {
        return None;
    }
    let parts: &[char] = if drive { &['/', '\\'] } else { &['/'] };
    let (dir, part) = query.split_at(query.rfind(parts)? + 1);
    let at = match dir.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var_os("HOME")?).join(rest),
        None => cwd.join(dir),
    };
    let mut names = Vec::new();
    for e in std::fs::read_dir(at).into_iter().flatten().flatten() {
        let name = e.file_name();
        let Some(name) = name.to_str() else { continue };
        // hidden ones when that is what is typed
        if name.starts_with('.') && !part.starts_with('.') {
            continue;
        }
        // of what a link leads to
        let is_dir = e.path().is_dir();
        names.push(format!("{dir}{name}{}", if is_dir { "/" } else { "" }));
    }
    names.sort_by_cached_key(|n| (!n.ends_with('/'), n.to_lowercase()));
    let mut found = search(&names, if part.is_empty() { "" } else { query });
    found.query = query.to_string();
    found.complete = true;
    Some(found)
}

/// Whether wizard can be given `path` after `@`: it reads up to the first space.
pub fn fits(path: &str) -> bool {
    !path.contains(char::is_whitespace)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("wizard-tui-find-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn touch(dir: &Path, files: &[&str]) {
        for f in files {
            let p = dir.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "").unwrap();
        }
    }

    fn names(f: &Found) -> Vec<&str> {
        f.matches.iter().map(|m| m.0.as_str()).collect()
    }

    /// More than there used to be room for: none of them is out of reach.
    fn many(n: usize) -> Vec<String> {
        let mut v: Vec<String> = (0..n)
            .map(|i| format!("src/part{}/module_{i}.rs", i % 300))
            .collect();
        v.push("zz/target_file.rs".into());
        v
    }

    #[test]
    fn every_file_of_a_large_project_is_found() {
        let files = many(200_000);
        let began = Instant::now();
        let found = search(&files, "target_file");
        assert_eq!(names(&found)[0], "zz/target_file.rs");
        let all = search(&files, "module");
        assert_eq!((all.total, all.matches.len()), (200_000, GIVEN));
        // it is off the thread that draws, and still has to keep up with typing
        assert!(
            began.elapsed() < Duration::from_secs(20),
            "{:?}",
            began.elapsed()
        );
    }

    #[test]
    fn a_repository_is_listed_whole_with_its_folders_and_real_names() {
        let d = dir("git");
        touch(
            &d,
            &[
                "src/parser.rs",
                "src/ui/café.rs",
                "a b.txt",
                "out/ignored.rs",
                "日本.md",
            ],
        );
        std::fs::write(d.join(".gitignore"), "out/\n").unwrap();
        let git = |args: &[&str]| {
            let run = std::process::Command::new("git")
                .args(args)
                .current_dir(&d)
                .output();
            assert!(run.unwrap().status.success(), "{args:?}");
        };
        git(&["init", "-q"]);
        git(&["add", "src/parser.rs"]);
        let (all, cut) = list(&d, 10);
        assert!(!cut);
        for want in [
            "src/",
            "src/ui/",
            "src/parser.rs",
            "src/ui/café.rs",
            "日本.md",
            "a b.txt",
        ] {
            assert!(all.iter().any(|f| f == want), "{want} in {all:?}");
        }
        assert!(
            !all.iter().any(|f| f.contains("ignored") || f.contains('"')),
            "{all:?}"
        );
        assert_eq!(names(&search(&all, "sr"))[0], "src/");
        // what begins with it is before what only has its letters
        assert_eq!(names(&search(&all, "src/p"))[0], "src/parser.rs");
        assert_eq!(names(&search(&all, "parser"))[0], "src/parser.rs");
        assert!(search(&all, "no-such-thing-at-all").matches.is_empty());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_directory_that_is_no_repository_says_when_it_is_too_much() {
        let d = dir("walk");
        let files: Vec<String> = (0..30).map(|i| format!("d{}/f{i}.txt", i % 3)).collect();
        touch(&d, &files.iter().map(String::as_str).collect::<Vec<_>>());
        let (all, cut) = walk(&d, 100);
        assert_eq!((all.len(), cut), (30, false));
        let (some, cut) = walk(&d, 10);
        assert_eq!((some.len(), cut), (10, true));
        assert_eq!(
            walk(&d, 30),
            (walk(&d, 30).0, false),
            "exactly as many is all of them"
        );
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn paths_out_of_the_project_are_browsed() {
        let d = dir("browse");
        touch(
            &d,
            &[
                "project/in.rs",
                "sibling/src/lib.rs",
                "notes.md",
                ".hidden/x",
            ],
        );
        let cwd = d.join("project");
        assert_eq!(names(&browse(&cwd, "..").unwrap()), ["../"]);
        let up = browse(&cwd, "../").unwrap();
        assert_eq!(names(&up), ["../project/", "../sibling/", "../notes.md"]);
        assert!(up.complete);
        assert_eq!(names(&browse(&cwd, "../sib").unwrap())[0], "../sibling/");
        assert_eq!(
            names(&browse(&cwd, "../sibling/src/").unwrap()),
            ["../sibling/src/lib.rs"]
        );
        assert_eq!(names(&browse(&cwd, "../.h").unwrap())[0], "../.hidden/");
        assert_eq!(names(&browse(&cwd, "./").unwrap()), ["./in.rs"]);
        let root = format!("{}/no", d.display());
        assert_eq!(
            names(&browse(&cwd, &root).unwrap())[0],
            format!("{}/notes.md", d.display())
        );
        assert!(browse(&cwd, "../nowhere/").unwrap().matches.is_empty());
        for not in ["src/", "parser", ".gitignore", ""] {
            assert_eq!(browse(&cwd, not), None, "{not:?}");
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_last_thing_asked_is_answered_and_says_whether_it_is_all() {
        let d = dir("ask");
        touch(&d, &["one.rs", "two.rs"]);
        let (tx, rx) = channel();
        let ask = spawn(d.clone(), move |f| tx.send(f).is_ok());
        let next = || rx.recv_timeout(Duration::from_secs(10)).expect("an answer");
        ask.send(Ask::Open("two".into())).unwrap();
        let first = next();
        assert!(!first.complete && first.query == "two", "{first:?}");
        let then = next();
        assert!(then.complete && names(&then) == ["two.rs"], "{then:?}");
        // known by now, and up to date until it is opened again
        ask.send(Ask::Query("one".into())).unwrap();
        let known = next();
        assert!(known.complete && names(&known) == ["one.rs"], "{known:?}");
        touch(&d, &["one_more.rs"]);
        ask.send(Ask::Open("one".into())).unwrap();
        let last = std::iter::repeat_with(next).find(|f| f.complete).unwrap();
        assert_eq!(names(&last), ["one.rs", "one_more.rs"]);
        std::fs::remove_dir_all(&d).unwrap();
    }
}

#[cfg(test)]
mod speed {
    /// Not a check, as it depends on the machine: `cargo test --release speed -- --ignored
    /// --nocapture`.
    #[test]
    #[ignore]
    fn how_long_a_search_takes() {
        for n in [20_000, 200_000] {
            let files: Vec<String> = (0..n)
                .map(|i| format!("src/part{}/some/deeper/dir/module_{i}.rs", i % 300))
                .collect();
            for q in ["m", "module_19", "target_file", "dir/mod"] {
                let began = std::time::Instant::now();
                let found = super::search(&files, q);
                println!(
                    "{n} files, {q:?}: {} found in {:?}",
                    found.total,
                    began.elapsed()
                );
            }
        }
    }
}
