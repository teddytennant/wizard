//! `wizard lab`: the Python package compiled into the binary, launched with
//! every argument as typed.

use std::path::Path;
use std::process::{Command, Output};

fn lab(home: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_wizard"));
    command
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("WIZARD_HOME", home.join(".wizard"))
        .env_remove("WIZARD_LAB_SRC")
        .env_remove("WIZARD_BIN")
        .env_remove("LAB_WIZARD")
        .env_remove("LAB_MODEL")
        .env_remove("LAB_HOME")
        .env_remove("LAB_RUN")
        .env_remove("LAB_DEPTH")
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

/// A `WIZARD_LAB_SRC` whose package is `main`.
fn source(home: &Path, main: &str) -> std::path::PathBuf {
    let source = home.join("src");
    std::fs::create_dir_all(source.join("lab")).unwrap();
    std::fs::write(source.join("lab/__init__.py"), "").unwrap();
    std::fs::write(source.join("lab/__main__.py"), main).unwrap();
    source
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
    let echo = source(
        home.path(),
        "import json, sys\nprint(json.dumps(sys.argv[1:]))",
    );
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
        &["run", "-v", "-r", "abc", "-p", "x", "--chrome", "--ide"],
        &["--", "-v"],
    ] {
        let out = succeeded(
            lab(home.path(), args)
                .env("WIZARD_LAB_SRC", &echo)
                .output()
                .unwrap(),
        );
        let got: Vec<String> = serde_json::from_str(&out).unwrap();
        assert_eq!(got, args);
    }
    for before in [&["--cwd", "."][..], &["--cwd=."]] {
        let out = Command::new(env!("CARGO_BIN_EXE_wizard"))
            .args(before)
            .args(["lab", "-v"])
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env("WIZARD_HOME", home.path().join(".wizard"))
            .env("WIZARD_LAB_SRC", &echo)
            .output()
            .unwrap();
        assert_eq!(succeeded(out), "[\"-v\"]\n");
    }
    let out = succeeded(lab(home.path(), &["--help"]).output().unwrap());
    assert!(out.starts_with("usage: lab"), "{out}");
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
    let out = succeeded(lab(home.path(), &["--help"]).output().unwrap());
    assert!(out.starts_with("usage: lab"), "{out}");

    // Nor may Wizard's be found by the commands of a run, which inherit this.
    let own = source(
        home.path(),
        "import os\nprint(os.environ.get('PYTHONPATH', 'unset'))",
    );
    for (theirs, want) in [(None, "unset\n"), (Some("/theirs"), "/theirs\n")] {
        let mut command = lab(home.path(), &[]);
        command.env("WIZARD_LAB_SRC", &own);
        if let Some(theirs) = theirs {
            command.env("PYTHONPATH", theirs);
        }
        assert_eq!(succeeded(command.output().unwrap()), want);
    }

    let source = source(home.path(), "import os\nprint(os.environ['WIZARD_BIN'])");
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

#[test]
fn the_default_model_and_binary_are_set_only_when_nothing_else_set_them() {
    if !has_python() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let echo = source(
        home.path(),
        "import os\nprint(os.environ.get('LAB_MODEL', 'unset'), os.environ['WIZARD_BIN'])",
    );
    let seen = |envs: &[(&str, &str)]| {
        let mut command = lab(home.path(), &[]);
        command
            .env("WIZARD_LAB_SRC", &echo)
            .envs(envs.iter().copied());
        succeeded(command.output().unwrap())
    };
    // No config yet: nobody chose a model.
    assert!(seen(&[]).starts_with("unset "), "{}", seen(&[]));

    std::fs::create_dir_all(home.path().join(".wizard")).unwrap();
    std::fs::write(
        home.path().join(".wizard/config.toml"),
        "active_provider = \"b\"\n\
         [[providers]]\nname = \"a\"\nkind = \"openai\"\nbase_url = \"\"\nmodel = \"one\"\n\
         [[providers]]\nname = \"b\"\nkind = \"openai\"\nbase_url = \"\"\nmodel = \"two\"\n",
    )
    .unwrap();
    assert!(seen(&[]).starts_with("two "), "{}", seen(&[]));
    assert_eq!(
        seen(&[("LAB_MODEL", "mine"), ("WIZARD_BIN", "/other/wizard")]),
        "mine /other/wizard\n"
    );
}

/// The compiled-in package doing a run, its replies from the script-following
/// stand-in the package's own tests use.
#[test]
fn a_run_goes_end_to_end_and_its_exit_code_comes_back() {
    if !has_python() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let work = home.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let run = |args: &[&str]| {
        lab(home.path(), &["run", "--plain", "--dir", "work"])
            .args(args)
            .env(
                "WIZARD_BIN",
                concat!(env!("CARGO_MANIFEST_DIR"), "/lab/tests/fake_wizard.py"),
            )
            .env("LAB_MODEL", "fake")
            .output()
            .unwrap()
    };
    let out = run(&["$ echo plinth > made\n= all written"]);
    assert!(succeeded(out).contains("all written"));
    assert_eq!(
        std::fs::read_to_string(work.join("made")).unwrap(),
        "plinth\n"
    );
    let out = run(&["= no", "--check", "false"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let out = run(&["! the key is wrong"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
}
