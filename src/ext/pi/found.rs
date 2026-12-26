//! Extensions that weren't installed through `wizard plugins install`.
//!
//! Two kinds. Files in `~/.wizard/extensions/` are the user's own, written
//! there by them or by the agent, and load the way `~/.wizard/plugins` and
//! `~/.wizard/hooks.toml` do. Extensions pi would load, from
//! `~/.pi/agent/extensions/` and a project's `.pi/extensions/`, arrived some
//! other way (`pi install`, a `git clone`), so they run only after the user
//! said yes to exactly those files. The answer is kept with a hash of the
//! files, and a changed file is asked about again.

use std::collections::BTreeMap;
use std::io::{BufRead as _, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

const ANSWERS_FILE: &str = "pi-extension-answers.json";

/// One remembered answer.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Answer {
    sha256: String,
    run: bool,
}

type Answers = BTreeMap<String, Answer>;

/// The answers on record. A missing file is none; one that cannot be read
/// or parsed is an error, so [`record`] does not save over it.
fn try_load(home: &Path) -> anyhow::Result<Answers> {
    use anyhow::Context as _;
    let path = home.join(ANSWERS_FILE);
    match std::fs::read(&path) {
        Ok(raw) => {
            serde_json::from_slice(&raw).with_context(|| format!("parsing {}", path.display()))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Answers::new()),
        Err(err) => Err(err).with_context(|| format!("reading {}", path.display())),
    }
}

/// [`try_load`], with a broken file read as no answers, which only means
/// asking again.
fn load(home: &Path) -> Answers {
    try_load(home)
        .inspect_err(|err| tracing::warn!("{err:#}"))
        .unwrap_or_default()
}

fn save(home: &Path, answers: &Answers) -> anyhow::Result<()> {
    let raw = serde_json::to_vec_pretty(answers)?;
    crate::platform::secrets::write_atomic(&home.join(ANSWERS_FILE), &raw)
}

/// Entry files under an extensions directory, laid out the way pi reads one.
/// `skip` holds directories that belong to installed packages.
fn entries(root: &Path, skip: &[PathBuf]) -> Vec<PathBuf> {
    super::layout::extension_entries(root)
        .into_iter()
        .filter(|entry| !skip.iter().any(|dir| entry.starts_with(dir)))
        .collect()
}

/// Extensions in `~/.wizard/extensions/` that no package installed.
pub(super) fn local(home: &Path, installed: &[PathBuf]) -> Vec<PathBuf> {
    entries(&home.join("extensions"), installed)
}

/// Extensions pi itself would load for `project`.
fn pi_side(project: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(home) = crate::platform::paths::home_dir() {
        out.extend(entries(&home.join(".pi/agent/extensions"), &[]));
    }
    out.extend(entries(&project.join(".pi/extensions"), &[]));
    out
}

/// The files an entry is made of: its directory when it is a directory's
/// `index.ts` or manifest entry, else the file alone.
fn files(entry: &Path) -> Vec<PathBuf> {
    let dir = entry.parent().filter(|dir| {
        dir.join("package.json").is_file()
            || entry
                .file_stem()
                .is_some_and(|stem| stem == "index" && !dir.ends_with("extensions"))
    });
    let Some(dir) = dir else {
        return vec![entry.to_path_buf()];
    };
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        for item in read.filter_map(Result::ok) {
            let path = item.path();
            if item.file_name() == "node_modules" || item.file_name() == ".git" {
                continue;
            }
            match item.file_type() {
                Ok(kind) if kind.is_dir() => stack.push(path),
                Ok(kind) if kind.is_file() => out.push(path),
                _ => {}
            }
        }
    }
    out.sort();
    out
}

pub(super) fn fingerprint(entry: &Path) -> String {
    let mut hash = Sha256::new();
    for file in files(entry) {
        hash.update(file.to_string_lossy().as_bytes());
        hash.update([0]);
        hash.update(std::fs::read(&file).unwrap_or_default());
        hash.update([0]);
    }
    format!("{:x}", hash.finalize())
}

/// pi's extensions for `project` the user said yes to, as they are now.
pub(super) fn approved(home: &Path, project: &Path) -> Vec<PathBuf> {
    let answers = load(home);
    pi_side(project)
        .into_iter()
        .filter(|entry| {
            answers
                .get(&entry.to_string_lossy().into_owned())
                .is_some_and(|a| a.run && a.sha256 == fingerprint(entry))
        })
        .collect()
}

/// pi's extensions for `project` with no answer on record for their current
/// contents.
fn undecided(home: &Path, project: &Path) -> Vec<PathBuf> {
    let answers = load(home);
    pi_side(project)
        .into_iter()
        .filter(|entry| {
            answers
                .get(&entry.to_string_lossy().into_owned())
                .is_none_or(|a| a.sha256 != fingerprint(entry))
        })
        .collect()
}

/// Ask on the terminal, before the TUI starts, whether to run pi's
/// extensions that are new or changed since the last answer. Without a
/// terminal nothing is asked and they don't run.
pub fn preflight(project: &Path) {
    let Ok(home) = super::wizard_home() else {
        return;
    };
    let found = undecided(&home, project);
    if found.is_empty() || !std::io::stdin().is_terminal() {
        return;
    }
    println!("\nWizard found pi extensions that would run as you, with your permissions:");
    for entry in &found {
        for file in files(entry) {
            println!("  {}", file.display());
        }
    }
    print!("Read them first. Run them in Wizard? [y/N] ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    let _ = std::io::stdin().lock().read_line(&mut line);
    let run = matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes");
    record(&home, &found, run);
}

fn record(home: &Path, entries: &[PathBuf], run: bool) {
    let mut answers = match try_load(home) {
        Ok(answers) => answers,
        Err(err) => {
            tracing::warn!("not saving pi extension answers: {err:#}");
            return;
        }
    };
    for entry in entries {
        answers.insert(
            entry.to_string_lossy().into_owned(),
            Answer {
                sha256: fingerprint(entry),
                run,
            },
        );
    }
    if let Err(err) = save(home, &answers) {
        tracing::warn!("couldn't save pi extension answers: {err:#}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_holds_until_the_file_changes() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let dir = project.path().join(".pi/extensions");
        std::fs::create_dir_all(dir.join("multi")).unwrap();
        std::fs::write(dir.join("one.ts"), "export default () => {}\n").unwrap();
        std::fs::write(dir.join("multi/index.ts"), "import './lib.ts';\n").unwrap();
        std::fs::write(dir.join("multi/lib.ts"), "\n").unwrap();
        let one = dir.join("one.ts");
        let multi = dir.join("multi").join("index.ts");

        let undecided_here = || {
            let mut found = undecided(home.path(), project.path());
            found.retain(|e| e.starts_with(project.path()));
            found
        };
        assert_eq!(undecided_here(), [multi.clone(), one.clone()]);
        record(home.path(), &undecided_here(), true);
        assert!(undecided_here().is_empty());
        assert!(approved(home.path(), project.path()).contains(&one));

        // A helper file is part of its extension.
        std::fs::write(dir.join("multi/lib.ts"), "changed\n").unwrap();
        assert_eq!(undecided_here(), std::slice::from_ref(&multi));
        assert!(!approved(home.path(), project.path()).contains(&multi));

        record(home.path(), std::slice::from_ref(&multi), false);
        assert!(undecided_here().is_empty());
        assert!(!approved(home.path(), project.path()).contains(&multi));
    }

    #[test]
    fn a_broken_answers_file_is_not_saved_over() {
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join(ANSWERS_FILE);
        let broken = "{\"/p/one.ts\": {\"sha256\": \"ab\", \"run\": true},";
        std::fs::write(&file, broken).unwrap();
        record(home.path(), &[PathBuf::from("/p/two.ts")], true);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), broken);
    }
}
