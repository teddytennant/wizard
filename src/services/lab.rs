//! `wizard lab`: the Python research tools in `lab/lab/`, compiled into the
//! binary so an installed Wizard has them with nothing to download.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};

use crate::config::Config;

/// Each file of the package, by its path under `lab/lab/`. A new one needs its
/// name here; a test says so when one is missing.
macro_rules! files {
    ($($name:literal),* $(,)?) => {
        &[$(($name, include_str!(concat!("../../lab/lab/", $name)))),*]
    };
}

const FILES: &[(&str, &str)] = files![
    "__init__.py",
    "__main__.py",
    "acp.py",
    "apply.py",
    "attempts.py",
    "audit.py",
    "box.py",
    "cli.py",
    "context.py",
    "core.py",
    "daily.py",
    "default.json",
    "files.py",
    "model.py",
    "run.py",
    "search.py",
    "store.py",
    "team.py",
    "system.md",
    "verify.py",
];

/// Use the package in this directory (the one holding `lab/`) instead of the
/// compiled one, to work on it.
const SOURCE_ENV: &str = "WIZARD_LAB_SRC";

const OLDEST: (u32, u32) = (3, 10);

/// The wizard the package calls for replies: this one, unless already set.
const BIN_ENV: &str = "WIZARD_BIN";
/// The model a run uses when the command names none.
const MODEL_ENV: &str = "LAB_MODEL";

/// `python3 -m lab`, from the directory that is the first argument and not
/// from the working directory, which Python puts at the front unless it is
/// told not to.
const START: &str = "import sys; sys.path[:sys.path[0] == ''] = [sys.argv.pop(1)]; \
                     import runpy; runpy.run_module('lab', run_name='__main__', alter_sys=True)";

/// Hand this process over to the package's `lab <args>`. Returns only when that
/// cannot start, or where there is no `exec`, with its exit code.
pub fn run(args: &[OsString]) -> Result<i32> {
    match python_version() {
        Ok(version) if version >= OLDEST => {}
        Ok((major, minor)) => {
            eprintln!("error: `wizard lab` needs Python 3.10 or newer; python3 is {major}.{minor}");
            return Ok(2);
        }
        Err(why) => {
            eprintln!("error: `wizard lab` needs Python 3.10 or newer on PATH as python3 ({why})");
            return Ok(2);
        }
    }
    let source = match std::env::var_os(SOURCE_ENV).filter(|dir| !dir.is_empty()) {
        Some(dir) => {
            let dir = PathBuf::from(dir);
            anyhow::ensure!(
                dir.join("lab/__main__.py").is_file(),
                "{SOURCE_ENV}={} has no lab/__main__.py; point it at the directory that holds lab/",
                dir.display()
            );
            dir
        }
        None => unpack(&Config::wizard_dir()?.join("cache"))?,
    };

    let mut command = Command::new("python3");
    // Named here and not in `PYTHONPATH`, which every command of a run would
    // inherit: a project with a `lab` of its own would import this one. And
    // `-m` would look in the working directory first.
    command.args(["-c", START]).arg(source).args(args);
    if std::env::var_os(BIN_ENV).is_none_or(|bin| bin.is_empty()) {
        let bin = std::env::current_exe().context("finding the wizard binary")?;
        command.env(BIN_ENV, bin);
    }
    if std::env::var_os(MODEL_ENV).is_none()
        && let Some(model) = default_model()
    {
        command.env(MODEL_ENV, model);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(command.exec()).context("starting python3")
    }
    #[cfg(not(unix))]
    {
        let status = command.status().context("starting python3")?;
        Ok(status.code().unwrap_or(1))
    }
}

/// The active provider's model. `None` on a fresh install, whose built-in
/// default nobody chose, and when the config does not load: what needs a model
/// then says so itself.
fn default_model() -> Option<String> {
    Config::path().ok()?.exists().then_some(())?;
    let model = Config::load().ok()?.active().model;
    (!model.is_empty()).then_some(model)
}

fn python_version() -> Result<(u32, u32), String> {
    let output = Command::new("python3")
        .args(["-I", "-c", "import sys; print(*sys.version_info[:2])"])
        .output()
        .map_err(|err| format!("could not run it: {err}"))?;
    let text = String::from_utf8_lossy(&output.stdout);
    let mut parts = text.split_whitespace().map(str::parse);
    match (parts.next(), parts.next()) {
        (Some(Ok(major)), Some(Ok(minor))) if output.status.success() => Ok((major, minor)),
        _ => Err(format!(
            "asking it for its version failed: {}",
            output.status
        )),
    }
}

/// Write the package under `cache`, in a directory named for its contents, and
/// return that directory. Each file is replaced whole and only when it
/// differs, so two starts at once, or one after a half-cleared cache, both end
/// with every file in place.
fn unpack(cache: &Path) -> Result<PathBuf> {
    let mut hash = Sha256::new();
    for (name, contents) in FILES {
        for part in [name, contents] {
            hash.update(part.len().to_le_bytes());
            hash.update(part.as_bytes());
        }
    }
    let hash: String = hash.finalize()[..6]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let root = cache.join(format!("lab-{hash}"));
    for (name, contents) in FILES {
        let path = root.join("lab").join(name);
        if std::fs::read(&path).is_ok_and(|old| old == contents.as_bytes()) {
            continue;
        }
        let dir = path.parent().context("a file in no directory")?;
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        crate::platform::secrets::write_atomic(&path, contents.as_bytes())
            .with_context(|| format!("writing {}", path.display()))?;
    }
    drop_old(cache, &root);
    Ok(root)
}

/// Remove the copies other versions of Wizard left, once nothing has started
/// from one for a month: a run in progress still imports from its own.
fn drop_old(cache: &Path, current: &Path) {
    const KEEP: Duration = Duration::from_secs(30 * 24 * 60 * 60);
    // Starting touches the copy in use, so age means time since last use.
    let _ = std::fs::write(current.join("used"), "");
    for entry in std::fs::read_dir(cache).into_iter().flatten().flatten() {
        let path = entry.path();
        if path == current || !entry.file_name().to_string_lossy().starts_with("lab-") {
            continue;
        }
        let used = std::fs::metadata(path.join("used"))
            .or_else(|_| entry.metadata())
            .and_then(|meta| meta.modified());
        if used.is_ok_and(|time| time.elapsed().is_ok_and(|age| age > KEEP)) {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package_files(dir: &Path, root: &Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).expect("lab/lab") {
            let path = entry.expect("entry").path();
            if path.file_name().is_some_and(|name| name == "__pycache__") {
                continue;
            }
            if path.is_dir() {
                package_files(&path, root, found);
            } else {
                let name = path.strip_prefix(root).expect("under lab/lab");
                found.push(name.to_string_lossy().replace('\\', "/"));
            }
        }
    }

    #[test]
    fn every_file_of_the_package_is_compiled_in() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("lab/lab");
        let mut found = Vec::new();
        package_files(&root, &root, &mut found);
        for name in found {
            assert!(
                FILES.iter().any(|(listed, _)| *listed == name),
                "lab/lab/{name} is not in FILES in src/services/lab.rs"
            );
        }
    }

    #[test]
    fn unpacking_is_repeatable_and_repairs_what_is_missing() {
        let cache = tempfile::tempdir().unwrap();
        let root = unpack(cache.path()).unwrap();
        let main = root.join("lab/__main__.py");
        let written = std::fs::read_to_string(&main).unwrap();
        std::fs::remove_file(&main).unwrap();
        assert_eq!(unpack(cache.path()).unwrap(), root);
        assert_eq!(std::fs::read_to_string(&main).unwrap(), written);

        let cache = tempfile::tempdir().unwrap();
        std::thread::scope(|scope| {
            let starts: Vec<_> = (0..8)
                .map(|_| scope.spawn(|| unpack(cache.path()).unwrap()))
                .collect();
            for start in starts {
                let root = start.join().unwrap();
                for (name, contents) in FILES {
                    let path = root.join("lab").join(name);
                    assert_eq!(std::fs::read_to_string(path).unwrap(), *contents);
                }
            }
        });
    }

    #[test]
    fn copies_unused_for_a_month_are_removed() {
        let cache = tempfile::tempdir().unwrap();
        let root = unpack(cache.path()).unwrap();
        let old = Duration::from_secs(40 * 24 * 60 * 60);
        for (name, age) in [
            ("lab-old", old),
            ("lab-new", Duration::ZERO),
            ("other", old),
        ] {
            let dir = cache.path().join(name);
            std::fs::create_dir(&dir).unwrap();
            let used = std::fs::File::create(dir.join("used")).unwrap();
            used.set_modified(std::time::SystemTime::now() - age)
                .unwrap();
        }
        assert_eq!(unpack(cache.path()).unwrap(), root);
        let left = |name| cache.path().join(name).exists();
        assert_eq!(
            [left("lab-old"), left("lab-new"), left("other")],
            [false, true, true]
        );
    }
}
