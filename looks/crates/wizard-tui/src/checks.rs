//! What a turn's tests, builds and linters say about the tree it leaves.
//!
//! The end of a turn may say `red → green`, so this errs one way only: a pass clears a failure
//! when it ran the same check in the same place. A pass that covers less never clears it, and
//! whenever the status could be something else's, nothing is claimed.

use std::path::{Component, Path, PathBuf};

/// One check, reduced to what decides whether two runs are the same run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    /// `cargo test`, `pytest`.
    pub family: String,
    dir: PathBuf,
    /// Arguments that only pick some of the tests or files.
    select: Vec<String>,
    /// The other arguments and the environment, but for those that only change the output.
    rest: Vec<String>,
    /// Arguments after the name pick a part of what it does with none.
    bare_is_all: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cover {
    /// The same run, or one that certainly includes it.
    Yes,
    /// It may include it.
    Maybe,
    No,
}

impl Check {
    /// What a pass of `self` says about a failure of `other`.
    fn covers(&self, other: &Check) -> Cover {
        if self.family != other.family || self.dir != other.dir {
            return Cover::No;
        }
        if self.rest == other.rest {
            if self.select == other.select {
                return Cover::Yes;
            }
            if self.select.is_empty() && self.bare_is_all {
                // cargo runs every test of the package when none is named; other tools read
                // what to run from a config file
                return match self.family.as_str() {
                    "cargo test" => Cover::Yes,
                    _ => Cover::Maybe,
                };
            }
        }
        // the whole workspace, after one package of it
        if self.family.starts_with("cargo ") && self.select.is_empty() {
            let mut rest = self.rest.clone();
            rest.retain(|w| !matches!(w.as_str(), "--workspace" | "--all"));
            let mut without = Vec::new();
            let mut args = other.rest.iter();
            while let Some(w) = args.next() {
                match w.as_str() {
                    "-p" => drop(args.next()),
                    _ => without.push(w.clone()),
                }
            }
            if rest.len() < self.rest.len() && rest == without {
                return Cover::Maybe;
            }
        }
        Cover::No
    }
}

/// The checks a command runs, and whether its status is theirs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parsed {
    pub checks: Vec<Check>,
    /// The command succeeding means that every check ran and passed.
    pub pass_known: bool,
    /// The command failing means that one of the checks did.
    pub fail_known: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    And,
    Or,
    Pipe,
    Seq,
}

/// The words of one command, and the operator after it.
type Segment = (Vec<String>, Option<Op>);

/// Split a command at its operators, minding quotes and redirections. The flag is set for
/// anything past a plain list of commands (a subshell, a substitution, a here-document, `&`).
fn split(cmd: &str) -> (Vec<Segment>, bool) {
    let mut segs: Vec<Segment> = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut word: Option<String> = None;
    let mut odd = false;
    let mut it = cmd.chars().peekable();
    while let Some(c) = it.next() {
        let op = match c {
            '\'' => {
                let w = word.get_or_insert_with(String::new);
                w.extend(it.by_ref().take_while(|c| *c != '\''));
                continue;
            }
            '"' => {
                let w = word.get_or_insert_with(String::new);
                while let Some(c) = it.next() {
                    match c {
                        '"' => break,
                        '\\' => w.extend(it.next()),
                        _ => {
                            odd |= c == '`' || (c == '$' && it.peek() == Some(&'('));
                            w.push(c);
                        }
                    }
                }
                continue;
            }
            '\\' => {
                // a newline after a backslash only continues the line
                if let Some(n) = it.next().filter(|n| *n != '\n') {
                    word.get_or_insert_with(String::new).push(n);
                }
                continue;
            }
            '#' if word.is_none() => {
                while it.peek().is_some_and(|c| *c != '\n') {
                    it.next();
                }
                continue;
            }
            '>' | '<' => {
                odd |= c == '<' && matches!(it.peek(), Some('<' | '('));
                // the number before it is a file descriptor, and what follows is a file
                if let Some(w) = word
                    .take()
                    .filter(|w| !w.chars().all(|c| c.is_ascii_digit()))
                {
                    words.push(w);
                }
                while it
                    .peek()
                    .is_some_and(|c| matches!(c, '>' | '&' | '|' | ' '))
                {
                    it.next();
                }
                while it
                    .peek()
                    .is_some_and(|c| !c.is_whitespace() && !matches!(c, ';' | '&' | '|'))
                {
                    it.next();
                }
                continue;
            }
            '&' if it.peek() == Some(&'>') => continue,
            '&' if it.next_if_eq(&'&').is_some() => Op::And,
            '&' => {
                odd = true;
                Op::Seq
            }
            '|' if it.next_if_eq(&'|').is_some() => Op::Or,
            '|' => {
                it.next_if_eq(&'&');
                Op::Pipe
            }
            ';' | '\n' => Op::Seq,
            c if c.is_whitespace() || matches!(c, '(' | ')' | '`') => {
                odd |= !c.is_whitespace();
                words.extend(word.take());
                continue;
            }
            c => {
                word.get_or_insert_with(String::new).push(c);
                continue;
            }
        };
        words.extend(word.take());
        if words.is_empty() {
            // a blank line; after `&&` or a pipe the command goes on
            continue;
        }
        segs.push((std::mem::take(&mut words), Some(op)));
    }
    words.extend(word.take());
    if !words.is_empty() {
        segs.push((words, None));
    }
    if let Some(last) = segs.last_mut() {
        last.1 = None;
    }
    const KEYWORDS: &[&str] = &[
        "if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done", "case", "{",
        "}", "!", "function", "set", "trap", "exit", "eval",
    ];
    odd |= segs.iter().any(|(w, _)| KEYWORDS.contains(&w[0].as_str()));
    (segs, odd)
}

fn is_env(w: &str) -> bool {
    w.split_once('=').is_some_and(|(k, _)| {
        !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// Environment and flags that change what a check prints, not what it runs.
fn only_output(w: &str) -> bool {
    matches!(
        w.split('=').next().unwrap_or(w),
        "RUST_LOG" | "RUST_BACKTRACE" | "CARGO_TERM_COLOR" | "NO_COLOR" | "FORCE_COLOR"
    ) || matches!(
        w,
        "--" | "-q" | "-v" | "-vv" | "--quiet" | "--verbose" | "--nocapture" | "--no-fail-fast"
    ) || w.starts_with("--color=")
        || w.starts_with("--tb=")
}

/// The check one simple command runs, if it is one.
fn check(words: &[String], dir: &Path) -> Option<Check> {
    let mut rest: Vec<String> = Vec::new();
    let mut at = 0;
    while let Some(w) = words.get(at) {
        if is_env(w) {
            rest.extend(Some(w.clone()).filter(|w| !only_output(w)));
        } else if !matches!(
            w.as_str(),
            "time"
                | "env"
                | "sudo"
                | "nice"
                | "command"
                | "exec"
                | "if"
                | "then"
                | "else"
                | "while"
                | "until"
                | "do"
                | "!"
                | "{"
        ) {
            break;
        }
        at += 1;
    }
    let words = &words[at..];
    let word = |i: usize| words.get(i).map_or("", String::as_str);
    let tool = word(0).rsplit('/').next().unwrap_or("");
    // the family, and how many words name it
    let (family, named) = match tool {
        "cargo" => {
            let blaze = usize::from(word(1) == "blaze");
            let sub = match word(1 + blaze) {
                "t" => "test",
                "c" => "check",
                "b" => "build",
                s @ ("test" | "check" | "clippy" | "build" | "nextest" | "fmt") => s,
                _ => return None,
            };
            (format!("cargo {sub}"), 2 + blaze)
        }
        "npm" | "pnpm" | "yarn" | "bun" => {
            let run = usize::from(word(1) == "run");
            let s = word(1 + run);
            if !["test", "lint", "build", "typecheck", "check", "tsc"].contains(&s) {
                return None;
            }
            (format!("{tool} {s}"), 2 + run)
        }
        "pytest" | "tox" | "nox" | "tsc" | "eslint" | "ruff" | "mypy" | "pyright" | "jest"
        | "vitest" | "rspec" | "ctest" | "phpunit" | "shellcheck" => (tool.to_string(), 1),
        "npx" | "bunx" if matches!(word(1), "tsc" | "eslint" | "jest" | "vitest") => {
            (word(1).to_string(), 2)
        }
        "python" | "python3" | "uv" | "poetry" => {
            let i = words
                .iter()
                .position(|w| matches!(w.as_str(), "pytest" | "unittest"))?;
            // the interpreter or runner stays part of what was run
            rest.extend(words[1..i].iter().filter(|w| *w != "-m").cloned());
            (words[i].clone(), i + 1)
        }
        "go" if matches!(word(1), "test" | "vet" | "build") => (format!("go {}", word(1)), 2),
        "zig" if matches!(word(1), "build" | "test") => (format!("zig {}", word(1)), 2),
        "make" | "just" | "ninja" => (tool.to_string(), 1),
        "deno" | "mix" | "swift" | "dotnet" | "gradle" | "gradlew" | "mvn" if word(1) == "test" => {
            (format!("{tool} test"), 2)
        }
        _ => return None,
    };
    // `cargo fmt` and `ruff format` without a check rewrite files: they check nothing
    let has = |f: &str| words.iter().any(|w| w == f);
    if (family == "cargo fmt" && !has("--check"))
        || (family == "ruff" && word(1) == "format" && !has("--check"))
    {
        return None;
    }
    // asking a tool about itself, or what it would run, runs no check
    const ASKS: &[&str] = &[
        "--help",
        "-h",
        "--version",
        "-V",
        "--list",
        "--no-run",
        "--collect-only",
        "--co",
        "-n",
        "--dry-run",
        "--listTests",
        "--showConfig",
    ];
    if ASKS.iter().any(|f| has(f)) && !(family == "pytest" && has("-n")) {
        return None;
    }
    let picks: &[&str] = match family.as_str() {
        "cargo test" | "cargo nextest" => &["--test", "--bin", "--example", "--bench"],
        "pytest" | "unittest" => &["-k"],
        "jest" | "vitest" => &["-t"],
        _ => &[],
    };
    let cargo = family.starts_with("cargo ");
    let mut select = Vec::new();
    let mut args = words[named..].iter();
    while let Some(w) = args.next() {
        if only_output(w) {
            continue;
        }
        if picks.contains(&w.as_str()) {
            select.push(w.clone());
            select.extend(args.next().cloned());
        } else if cargo && matches!(w.as_str(), "--lib" | "--bins" | "--doc") {
            select.push(w.clone());
        } else if cargo && matches!(w.as_str(), "-p" | "--package") {
            // not a selection: without it cargo may run fewer without, not more
            rest.push("-p".into());
            rest.extend(args.next().cloned());
        } else if cargo
            && matches!(
                w.as_str(),
                "--features" | "-F" | "--target" | "--profile" | "--manifest-path" | "-j"
            )
        {
            rest.push(w.clone());
            rest.extend(args.next().cloned());
        } else if w.starts_with('-') {
            rest.push(w.clone());
        } else {
            select.push(w.clone());
        }
    }
    // `make` runs its first target, `go test` one package: naming nothing is not everything
    let bare_is_all = !matches!(
        tool,
        "make" | "just" | "ninja" | "go" | "zig" | "npm" | "yarn"
    ) && !matches!(tool, "pnpm" | "bun" | "shellcheck");
    Some(Check {
        family,
        dir: dir.to_path_buf(),
        select,
        rest,
        bare_is_all,
    })
}

/// `to` from `dir`, with `.` and `..` worked out.
fn join(dir: &Path, to: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for c in dir.join(to).components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

/// Wizard runs pipelines under `pipefail` where `sh` or `bash` has it; without either, the
/// status of a pipeline is its last command's.
fn pipefail() -> bool {
    static FOUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FOUND.get_or_init(|| {
        std::env::var_os("PATH")
            .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("bash").is_file()))
    })
}

/// The checks in `cmd`, run from `cwd`. `None` when there are none.
pub fn parse(cmd: &str, cwd: &Path) -> Option<Parsed> {
    let (segs, odd) = split(cmd);
    let mut dir = cwd.to_path_buf();
    let mut checks = Vec::new();
    let (mut pass_known, mut fail_known) = (!odd, !odd);
    for (i, (words, op)) in segs.iter().enumerate() {
        let before = i.checked_sub(1).and_then(|i| segs[i].1);
        let tool = words[0].as_str();
        if let Some(c) = check(words, &dir) {
            checks.push(c);
        } else if tool == "cd" {
            match words.get(1) {
                Some(to) if words.len() == 2 && !to.contains(['$', '~', '*']) && to != "-" => {
                    dir = join(&dir, to)
                }
                _ => (pass_known, fail_known) = (false, false),
            }
        } else if before == Some(Op::Pipe) && !checks.is_empty() {
            // after a check in a pipeline: what reads all of it and does not fail itself.
            // `head` stops early, and wizard calls the check that this kills a success
            let reads_all = matches!(tool, "tail" | "cat" | "tee" | "sort" | "wc");
            let grep = matches!(tool, "grep" | "rg")
                && !words[1..].iter().any(|w| {
                    matches!(w.as_str(), "--quiet" | "--silent")
                        || w.starts_with("--max-count")
                        || (w.starts_with('-') && !w.starts_with("--") && w.contains(['q', 'm']))
                });
            pass_known &= reads_all || grep;
            fail_known &= reads_all;
        } else if !matches!(tool, "echo" | "export" | "pwd" | "true" | "source" | ".")
            && !words.iter().all(|w| is_env(w))
        {
            // this could be what failed
            fail_known = false;
        }
        match op {
            Some(Op::Or) => (pass_known, fail_known) = (false, false),
            // the status after `;` is the next command's
            Some(Op::Seq) if !checks.is_empty() => (pass_known, fail_known) = (false, false),
            Some(Op::Pipe) if !pipefail() => (pass_known, fail_known) = (false, false),
            _ => {}
        }
    }
    (!checks.is_empty()).then_some(Parsed {
        checks,
        pass_known,
        fail_known,
    })
}

/// How a check's command ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    Passed,
    Failed,
    /// It returned without an outcome: it went to the background, or ran across an edit.
    Unknown,
}

#[derive(Debug)]
struct Failure {
    /// The checks of the failed command that have not passed since.
    left: Vec<Check>,
    all: Vec<Check>,
    /// It may have been fixed, or may not have been a failure at all.
    open: bool,
}

/// The checks of one turn.
#[derive(Debug, Default)]
pub struct Ledger {
    failures: Vec<Failure>,
    /// Passes since the last edit.
    passed: usize,
    /// Failures that turned into passes, with no edit since.
    green: Vec<Vec<Check>>,
}

impl Ledger {
    /// A file changed: a pass from before says nothing about the tree now. A failure stands
    /// until it passes.
    pub fn edited(&mut self) {
        self.passed = 0;
        self.green.clear();
    }

    pub fn record(&mut self, run: &Parsed, ended: Ended) {
        let covers = |by: &Check, c: &Check| by.covers(c);
        match ended {
            Ended::Passed if run.pass_known => {
                self.passed += 1;
                for f in &mut self.failures {
                    f.left
                        .retain(|c| !run.checks.iter().any(|by| covers(by, c) == Cover::Yes));
                    f.open |= f
                        .left
                        .iter()
                        .any(|c| run.checks.iter().any(|by| covers(by, c) == Cover::Maybe));
                }
                let (fixed, left) = std::mem::take(&mut self.failures)
                    .into_iter()
                    .partition(|f| f.left.is_empty());
                self.failures = left;
                let fixed: Vec<Failure> = fixed;
                // one that may never have failed did not turn green
                self.green
                    .extend(fixed.into_iter().filter(|f| !f.open).map(|f| f.all));
            }
            Ended::Passed | Ended::Unknown => {
                for f in &mut self.failures {
                    f.open |= f
                        .left
                        .iter()
                        .any(|c| run.checks.iter().any(|by| covers(by, c) != Cover::No));
                }
                // it may have failed, and nothing would say so
                if !self.failures.iter().any(|f| f.all == run.checks) {
                    self.fail(run, true);
                }
            }
            Ended::Failed => {
                self.failures.retain(|f| f.all != run.checks);
                self.fail(run, !run.fail_known);
            }
        }
    }

    fn fail(&mut self, run: &Parsed, open: bool) {
        // what was green of these tools may not be any more
        self.green.retain(|g| {
            !g.iter()
                .any(|c| run.checks.iter().any(|r| r.family == c.family))
        });
        self.failures.push(Failure {
            left: run.checks.clone(),
            all: run.checks.clone(),
            open,
        });
    }

    /// Commands that failed and have not passed since.
    pub fn red(&self) -> usize {
        self.failures.iter().filter(|f| !f.open).count()
    }

    /// Commands that failed, then passed.
    pub fn green(&self) -> usize {
        self.green.len()
    }

    /// A check passed on the tree as it is, and nothing says or hints otherwise.
    pub fn passing(&self) -> bool {
        self.passed > 0 && self.failures.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Ended::*;

    fn p(cmd: &str) -> Parsed {
        parse(cmd, Path::new("/w")).unwrap_or_else(|| panic!("no check in {cmd}"))
    }

    /// Red, green and passing after `runs`; `"edit"` is an edit.
    fn after(runs: &[(&str, Ended)]) -> (usize, usize, bool) {
        let mut l = Ledger::default();
        for (cmd, ended) in runs {
            match *cmd {
                "edit" => l.edited(),
                cmd => l.record(&p(cmd), *ended),
            }
        }
        (l.red(), l.green(), l.passing())
    }

    #[test]
    fn finds_checks_and_nothing_else() {
        for (cmd, family) in [
            ("cargo test --lib 2>&1 | tail -20", "cargo test"),
            ("cargo blaze t", "cargo test"),
            ("cd x && RUST_LOG=1 pytest -q tests/", "pytest"),
            ("python3 -m pytest -k add", "pytest"),
            ("python3 -m unittest", "unittest"),
            ("npm run lint", "npm lint"),
            ("./gradlew test", "gradlew test"),
        ] {
            assert_eq!(p(cmd).checks[0].family, family, "{cmd}");
        }
        for cmd in [
            "grep -n div calc.py",
            "ls -la && head calc.py",
            "python3 -c 'import t; t.test_add()'",
            "echo 'cargo test && pytest'",
            "git commit -m \"run; cargo test\"",
            "cargo fmt",
            "cargo test --no-run",
            "pytest --collect-only",
            "# cargo test",
        ] {
            assert_eq!(parse(cmd, Path::new("/w")), None, "{cmd}");
        }
    }

    #[test]
    fn a_status_counts_only_when_it_is_the_checks() {
        for (cmd, pass, fail) in [
            ("cargo test", true, true),
            ("cargo test &> log", true, true),
            ("cd x && cargo fmt --check && cargo test", true, true),
            ("cargo test && git commit -qm x", true, false),
            ("cargo test || true", false, false),
            ("cargo test; echo done", false, false),
            ("cargo test\necho done", false, false),
            ("cargo test &", false, false),
            ("cargo test | head -20", false, false),
            ("cargo test | grep -q ok", false, false),
            ("(cargo test)", false, false),
            ("if cargo test; then echo; fi", false, false),
            ("echo $(cargo test) && cargo test", false, false),
            ("cd $DIR && cargo test", false, false),
        ] {
            let got = p(cmd);
            assert_eq!((got.pass_known, got.fail_known), (pass, fail), "{cmd}");
        }
        if pipefail() {
            let got = p("cargo test 2>&1 | tail -20");
            assert!(got.pass_known && got.fail_known);
            let got = p("cargo test 2>&1 | grep FAILED");
            assert!(
                got.pass_known && !got.fail_known,
                "grep may have found nothing"
            );
        }
    }

    #[test]
    fn a_narrower_pass_never_clears_a_failure() {
        for (failed, passed) in [
            (
                "python3 -m unittest",
                "python3 -m unittest test_main.T.test_type",
            ),
            ("cargo test", "cargo test one_case"),
            ("cargo test", "cargo test --lib"),
            ("cargo test", "cargo test -- one_case"),
            ("cargo test --workspace", "cargo test"),
            ("cargo test --workspace", "cargo test -p a"),
            ("cargo test -p a", "cargo test -p b"),
            ("cargo test --all-features", "cargo test"),
            ("cargo test --release", "cargo test"),
            ("pytest", "pytest -k one"),
            ("pytest", "pytest tests/test_a.py"),
            ("pytest tests/a.py", "pytest tests/b.py"),
            ("ruff check src tests", "ruff check src"),
            ("eslint src", "eslint --fix src"),
            ("go test ./...", "go test"),
            ("go test ./...", "go test ./a"),
            ("make test", "make"),
            ("make test lint", "make test"),
            ("npm test", "npm test -- one"),
            ("cd a && cargo test", "cd b && cargo test"),
            ("cargo test", "cd a && cargo test"),
            ("FULL=1 make test", "make test"),
            ("cargo test && cargo clippy", "cargo clippy"),
            ("pytest", "python3 -m unittest"),
        ] {
            let (red, green, passing) =
                after(&[(failed, Failed), ("edit", Passed), (passed, Passed)]);
            assert!(
                red == 1 && green == 0 && !passing,
                "{failed} / {passed}: {red} {green} {passing}"
            );
        }
    }

    #[test]
    fn the_same_check_passing_is_green() {
        for (failed, passed) in [
            ("cargo test", "cargo test 2>&1"),
            ("cargo test", "RUST_BACKTRACE=1 cargo test -- --nocapture"),
            ("cargo test one_case", "cargo test"),
            ("cargo test --lib", "cargo test"),
            ("cargo test", "cd /w && cargo test"),
            ("cd a && pytest -q", "cd ./a && pytest"),
            ("cargo test", "cargo test && cargo clippy"),
        ] {
            let got = after(&[(failed, Failed), ("edit", Passed), (passed, Passed)]);
            assert_eq!(got, (0, 1, true), "{failed} / {passed}");
        }
        // every check of a failed command has to pass
        let two = [
            ("cargo test && cargo clippy", Failed),
            ("cargo test", Passed),
        ];
        assert_eq!(after(&two), (1, 0, false));
        let both = [two[0], two[1], ("cargo clippy", Passed)];
        assert_eq!(after(&both), (0, 1, true));
    }

    #[test]
    fn unsure_claims_nothing() {
        for runs in [
            // it may cover the failure
            &[("pytest tests/a.py", Failed), ("pytest", Passed)][..],
            &[
                ("cargo test -p a", Failed),
                ("cargo test --workspace", Passed),
            ],
            // the status is not the check's
            &[("cargo test", Failed), ("cargo test; echo done", Passed)],
            &[("cargo test", Failed), ("cargo test | head -5", Passed)],
            &[("cargo test || true", Passed)],
            &[("cargo test && ./deploy", Failed)],
            // it has not ended
            &[("cargo test", Unknown)],
            &[("cargo test", Failed), ("cargo test", Unknown)],
            &[("pytest", Passed), ("cargo test", Unknown)],
            // a pass from before the edit
            &[("cargo test", Passed), ("edit", Passed)],
            &[
                ("cargo test", Failed),
                ("cargo test", Passed),
                ("edit", Passed),
            ],
        ] {
            assert_eq!(after(runs), (0, 0, false), "{runs:?}");
        }
    }

    #[test]
    fn green_is_taken_back_when_it_fails_again() {
        let runs = [
            ("cargo test", Failed),
            ("cargo test", Passed),
            ("cargo test", Failed),
        ];
        assert_eq!(after(&runs), (1, 0, false));
        let narrow = [runs[0], runs[1], ("cargo test one", Failed)];
        assert_eq!(after(&narrow), (1, 0, false));
        // the same failure twice is one
        assert_eq!(
            after(&[("pytest", Failed), ("pytest", Failed)]),
            (1, 0, false)
        );
    }
}
