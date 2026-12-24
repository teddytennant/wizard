//! `wizard lab`: the Python package compiled into the binary, launched with
//! every argument as typed.

use std::path::Path;
use std::process::{Command, Output};

fn lab(home: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_wizard"));
    command
        .env("HOME", home)
        .env("WIZARD_HOME", home.join(".wizard"))
        .env_remove("WIZARD_LAB_SRC")
        .env_remove("PYTHONPATH")
        .current_dir(home)
        .arg("lab")
        .args(args);
    command
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn has_python() -> bool {
    let found = Command::new("python3")
        .args(["-c", "import sys; sys.exit(sys.version_info < (3, 11))"])
        .status()
        .is_ok_and(|status| status.success());
    if !found {
        eprintln!("skipped: no python3 3.11 or newer");
    }
    found
}

fn succeeded(output: Output) -> String {
    assert!(output.status.success(), "{}", text(&output.stderr));
    text(&output.stdout)
}

/// Flags Wizard or Claude Code know by name are the package's own here.
#[test]
fn every_argument_reaches_the_package_as_typed() {
    if !has_python() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    for args in [
        &["--help"][..],
        &["-h"],
        &["help", "all"],
        &[],
        &[
            "run", "--model", "x", "--cwd", "/nowhere", "-p", "--print", "--", "-c",
        ],
        &[
            "run",
            "--provider=claude",
            "--dangerously-skip-permissions",
            "--verbose",
        ],
        &["--effort", "low", "--settings", "a b"],
    ] {
        let out = succeeded(lab(home.path(), args).output().unwrap());
        let got: Vec<String> = serde_json::from_str(&out).unwrap();
        assert_eq!(got, args);
    }
    let cache = std::fs::read_dir(home.path().join(".wizard/cache")).unwrap();
    assert!(
        cache
            .flatten()
            .any(|entry| entry.path().join("lab/__main__.py").is_file())
    );
}

#[test]
fn another_source_directory_and_a_project_with_its_own_lab() {
    if !has_python() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    // A project's own `lab` package must not be run in place of Wizard's.
    std::fs::create_dir(home.path().join("lab")).unwrap();
    std::fs::write(home.path().join("lab/__init__.py"), "").unwrap();
    std::fs::write(home.path().join("lab/__main__.py"), "print('decoy')").unwrap();
    let out = succeeded(lab(home.path(), &["x"]).output().unwrap());
    assert_eq!(out, "[\"x\"]\n");

    let source = home.path().join("src");
    std::fs::create_dir_all(source.join("lab")).unwrap();
    std::fs::write(source.join("lab/__init__.py"), "").unwrap();
    std::fs::write(
        source.join("lab/__main__.py"),
        "import os\nprint(os.environ['WIZARD_BIN'])",
    )
    .unwrap();
    let out = succeeded(
        lab(home.path(), &[])
            .env("WIZARD_LAB_SRC", &source)
            .output()
            .unwrap(),
    );
    assert_eq!(
        std::fs::canonicalize(out.trim()).unwrap(),
        std::fs::canonicalize(env!("CARGO_BIN_EXE_wizard")).unwrap()
    );

    let out = lab(home.path(), &[])
        .env("WIZARD_LAB_SRC", home.path().join("nothing"))
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(text(&out.stderr).contains("lab/__main__.py"));
}

#[cfg(unix)]
#[test]
fn a_missing_or_old_python_is_one_line_and_exit_2() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().unwrap();
    let bin = home.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let refused = || {
        let out = lab(home.path(), &[]).env("PATH", &bin).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
        let said = text(&out.stderr);
        assert_eq!(said.lines().count(), 1, "{said}");
        assert!(said.contains("Python 3.10 or newer"), "{said}");
        said
    };
    refused();
    let python = bin.join("python3");
    std::fs::write(&python, "#!/bin/sh\necho 3 9\n").unwrap();
    std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(refused().contains("python3 is 3.9"));
}
