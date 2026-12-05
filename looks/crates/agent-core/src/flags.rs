//! The command line every look takes: Wizard's own flags, under one name and one version.
//!
//! A look names the flags it can honour ([`Look::takes`]) and the few it adds ([`Look::extras`]);
//! this parses them, answers `--help` and `--version`, and refuses the rest by name. What a flag
//! means to the screen stays with the look.

use std::path::{Path, PathBuf};

/// A flag only some looks have, like `--theme`.
pub struct Extra {
    /// With the dashes: `--theme`.
    pub flag: &'static str,
    /// The value's name in the help, `None` for a switch.
    pub value: Option<&'static str>,
    /// What it does. A flag with no help is left out of `--help`.
    pub help: &'static str,
}

/// What one look takes.
pub struct Look {
    /// The binary: `wizard-ui-pi`.
    pub name: &'static str,
    /// The shared flags it honours, by their main spelling (`--print`, `--model`, ...).
    pub takes: &'static [&'static str],
    pub extras: &'static [Extra],
    /// Spellings the look it copies had, read as another spelling: `("-s", "--session")`.
    pub aliases: &'static [(&'static str, &'static str)],
    /// Flags that ask for what Wizard already does: accepted, and nothing happens.
    pub ignored: &'static [&'static str],
    /// The same, with a value after them.
    pub ignored_value: &'static [&'static str],
    /// Flags the look it copies has and Wizard cannot back: refused by name.
    pub refused: &'static [&'static str],
    /// Environment variables, as lines for the help.
    pub env: &'static str,
}

/// `(flag, synopsis, help)` of the flags every look may take.
const COMMON: &[(&str, &str, &str)] = &[
    (
        "--print",
        "-p, --print [PROMPT]",
        "Print the answer and exit",
    ),
    (
        "--prompt",
        "    --prompt <PROMPT>",
        "First message, sent when the session opens",
    ),
    (
        "--continue",
        "-c, --continue",
        "Continue the most recent session for this directory",
    ),
    (
        "--resume",
        "-r, --resume [<ID>]",
        "Resume a session by id or name",
    ),
    (
        "--model",
        "-m, --model <MODEL>",
        "Model id or name, as `/model` lists them",
    ),
    ("--effort", "    --effort <LEVEL>", "Reasoning effort"),
    ("--cwd", "    --cwd <DIR>", "Working directory"),
    (
        "--permission-mode",
        "    --permission-mode <MODE>",
        "`plan` starts in plan mode",
    ),
    ("--plan", "    --plan", "Start in plan mode"),
    ("--name", "-n, --name <NAME>", "Name for the session"),
];

/// Every spelling of a shared flag, and the main spelling it means.
const SPELLINGS: &[(&str, &str)] = &[
    ("-p", "--print"),
    ("--single", "--print"),
    ("-c", "--continue"),
    ("-r", "--resume"),
    ("--session", "--resume"),
    ("-m", "--model"),
    ("--reasoning-effort", "--effort"),
    ("--thinking", "--effort"),
    ("-C", "--cwd"),
    ("--cd", "--cwd"),
    ("-n", "--name"),
];

/// Read by `wizard acp`, which then asks as `--permission-mode` says.
const PERMISSION_MODE_ENV: &str = "WIZARD_RUN_PERMISSION_MODE";

const PERMISSION_MODES: &[&str] = &[
    "default",
    "acceptEdits",
    "plan",
    "dontAsk",
    "bypassPermissions",
    "auto",
];

/// What was typed.
#[derive(Debug, Default)]
pub struct Flags {
    /// Words that were not flags, in order.
    pub words: Vec<String>,
    /// `--prompt TEXT`, or the text after `-p`.
    pub prompt: Option<String>,
    /// `-p`: print the answer and exit.
    pub print: bool,
    pub cwd: Option<PathBuf>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub name: Option<String>,
    pub plan: bool,
    pub permission_mode: Option<String>,
    pub continue_latest: bool,
    /// `--resume ID`.
    pub resume: Option<String>,
    /// `--resume` with no id: the look picks, or goes to the latest.
    pub resume_bare: bool,
    extras: Vec<(&'static str, Option<String>)>,
}

#[derive(Debug)]
pub enum Parsed<T = Box<Flags>> {
    Run(T),
    /// `--help` or `--version`: print this and exit 0.
    Exit(String),
}

impl Parsed {
    /// Turn the flags of a run into a look's own options, and pass an exit through. Every look's
    /// `parse_args` is `flags::parse(&LOOK, args)?.build(|f| ...)`.
    pub fn build<T>(
        self,
        build: impl FnOnce(Box<Flags>) -> Result<T, String>,
    ) -> Result<Parsed<T>, String> {
        match self {
            Parsed::Run(f) => build(f).map(Parsed::Run),
            Parsed::Exit(text) => Ok(Parsed::Exit(text)),
        }
    }
}

impl Flags {
    /// An extra flag was given: its value, if it has one.
    pub fn extra(&self, flag: &str) -> Option<&str> {
        self.extras
            .iter()
            .rev()
            .find(|(f, _)| *f == flag)
            .and_then(|(_, v)| v.as_deref())
    }

    /// An extra flag was given at all.
    pub fn has(&self, flag: &str) -> bool {
        self.extras.iter().any(|(f, _)| *f == flag)
    }

    /// Every value an extra flag was given, in order (`--config` can repeat).
    pub fn extra_all<'a>(&'a self, flag: &'a str) -> impl Iterator<Item = &'a str> {
        self.extras
            .iter()
            .filter(move |(f, _)| *f == flag)
            .filter_map(|(_, v)| v.as_deref())
    }

    /// The first message as one string: `--prompt` or the `-p` text, then the loose words.
    pub fn task(&self) -> Option<String> {
        let text = self
            .prompt
            .iter()
            .map(String::as_str)
            .chain(self.words.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ");
        (!text.is_empty()).then_some(text)
    }

    /// The working directory: `--cwd` made absolute, or where this process is. Must exist.
    pub fn cwd(&self) -> Result<PathBuf, String> {
        absolute_dir(self.cwd.as_deref())
    }
}

/// `dir` made absolute, or the current directory when there is none. It has to exist.
pub fn absolute_dir(dir: Option<&Path>) -> Result<PathBuf, String> {
    let dir = match dir {
        Some(d) => std::path::absolute(d).map_err(|e| format!("bad directory: {e}"))?,
        None => std::env::current_dir().map_err(|e| e.to_string())?,
    };
    if dir.is_dir() {
        Ok(dir)
    } else {
        Err(format!("not a directory: {}", dir.display()))
    }
}

/// Where a look keeps its prompt history: `$<var>`, else `$XDG_STATE_HOME/<dir>`, else
/// `~/.local/state/<dir>`. The mock backend keeps nothing unless the variable says where.
pub fn state_dir(var: &str, dir: &str, mock: bool) -> Option<PathBuf> {
    let env = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    match env(var) {
        Some(d) => Some(PathBuf::from(d)),
        None if mock => None,
        None => env("XDG_STATE_HOME")
            .map(|s| PathBuf::from(s).join(dir))
            .or_else(|| env("HOME").map(|h| PathBuf::from(h).join(".local/state").join(dir))),
    }
}

/// `wizard-ui-pi 2026.12.3`: the look's name and Wizard's version, which is what the release
/// builds every look as.
pub fn version(look: &Look) -> String {
    format!("{} {}", look.name, env!("CARGO_PKG_VERSION"))
}

const HELP_COLUMNS: usize = 100;

/// `text` broken at spaces into lines of at most `width` characters.
fn wrap(text: &str, width: usize) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut rest = text;
    while rest.chars().count() > width {
        let cut = rest
            .char_indices()
            .take(width + 1)
            .filter(|(_, c)| *c == ' ')
            .map(|(i, _)| i)
            .last()
            .unwrap_or(width.min(rest.len()));
        lines.push(rest[..cut].trim_end());
        rest = rest[cut..].trim_start();
    }
    lines.push(rest);
    lines
}

pub fn help(look: &Look) -> String {
    let mut rows: Vec<(String, &str)> = COMMON
        .iter()
        .filter(|(flag, _, _)| look.takes.contains(flag))
        .map(|(_, synopsis, help)| ((*synopsis).to_string(), *help))
        .collect();
    for extra in look.extras.iter().filter(|e| !e.help.is_empty()) {
        let synopsis = match extra.value {
            Some(value) => format!("    {} <{value}>", extra.flag),
            None => format!("    {}", extra.flag),
        };
        rows.push((synopsis, extra.help));
    }
    rows.push(("-h, --help".into(), "Print help"));
    rows.push(("-V, --version".into(), "Print version"));
    let width = rows.iter().map(|(s, _)| s.len()).max().unwrap_or(0);
    let mut out = format!(
        "Wizard ({})\n\nUsage: {} [OPTIONS] [PROMPT]...\n\nOptions:\n",
        look.name, look.name
    );
    let room = HELP_COLUMNS.saturating_sub(width + 4).max(30);
    for (synopsis, help) in rows {
        let mut synopsis = synopsis;
        for line in wrap(help, room) {
            out.push_str(&format!("  {synopsis:<width$}  {line}\n"));
            synopsis.clear();
        }
    }
    if !look.refused.is_empty() {
        out.push_str(&format!(
            "\nNot supported, because Wizard cannot back them: {}.\n",
            look.refused.join(", ")
        ));
    }
    if !look.env.is_empty() {
        out.push_str(&format!("\nEnvironment:\n{}", look.env));
    }
    out
}

/// Read `args` (without the program name) the way Wizard's own command line reads them.
pub fn parse(look: &Look, args: impl IntoIterator<Item = String>) -> Result<Parsed, String> {
    let mut f = Flags::default();
    let mut it = args.into_iter().peekable();
    let mut rest = false;
    while let Some(a) = it.next() {
        if rest || !a.starts_with('-') || a == "-" {
            f.words.push(a);
            continue;
        }
        let (spelled, inline) = match a.split_once('=') {
            Some((flag, v)) if flag.starts_with("--") => (flag.to_string(), Some(v.to_string())),
            _ => (a.clone(), None),
        };
        match spelled.as_str() {
            "-h" | "--help" => return Ok(Parsed::Exit(help(look))),
            "-V" | "-v" | "--version" => return Ok(Parsed::Exit(version(look))),
            "--" => {
                rest = true;
                continue;
            }
            _ => {}
        }
        let aliased = look
            .aliases
            .iter()
            .find(|(from, _)| *from == spelled)
            .map_or(spelled.as_str(), |&(_, to)| to);
        let mut flag = SPELLINGS
            .iter()
            .find(|(from, _)| *from == aliased)
            .map_or(aliased, |&(_, to)| to);
        // Codex's `-c key=value` is `--config`; to Wizard `-c` is `--continue`.
        if spelled == "-c"
            && look.extras.iter().any(|e| e.flag == "--config")
            && it
                .peek()
                .is_some_and(|n| !n.starts_with('-') && n.contains('='))
        {
            flag = "--config";
        }
        let mut value = |name: &str| -> Result<String, String> {
            match inline.clone() {
                Some(v) => Ok(v),
                None => it.next().ok_or_else(|| format!("{name} needs a value")),
            }
        };
        if look.refused.contains(&flag) || look.refused.contains(&spelled.as_str()) {
            return Err(format!(
                "{spelled} is not supported by wizard, so {} has no way to honour it",
                look.name
            ));
        }
        if look.ignored.contains(&flag) {
            continue;
        }
        if look.ignored_value.contains(&flag) {
            value(flag)?;
            continue;
        }
        if let Some(extra) = look.extras.iter().find(|e| e.flag == flag) {
            let v = match extra.value {
                Some(_) => Some(value(flag)?),
                None => None,
            };
            f.extras.push((extra.flag, v));
            continue;
        }
        if COMMON.iter().any(|(c, _, _)| *c == flag) && !look.takes.contains(&flag) {
            return Err(format!(
                "{spelled} is not something {} does; try `wizard --help`",
                look.name
            ));
        }
        match flag {
            "--print" => {
                f.print = true;
                match inline {
                    Some(v) => f.prompt = Some(v),
                    None if it.peek().is_some_and(|n| !n.starts_with('-')) => f.prompt = it.next(),
                    None => {}
                }
            }
            "--prompt" => f.prompt = Some(value("--prompt")?),
            "--continue" => f.continue_latest = true,
            "--resume" if aliased == "--session" => f.resume = Some(value("--session")?),
            "--resume" => match inline {
                Some(v) => f.resume = Some(v),
                None => match it.peek() {
                    Some(n) if !n.starts_with('-') && n.len() >= 8 && !n.contains(' ') => {
                        f.resume = it.next();
                    }
                    _ => f.resume_bare = true,
                },
            },
            "--model" => f.model = Some(value("--model")?),
            "--effort" => f.effort = Some(value("--effort")?),
            "--cwd" => f.cwd = Some(PathBuf::from(value("--cwd")?)),
            "--name" => f.name = Some(value("--name")?),
            "--plan" => f.plan = true,
            "--permission-mode" => {
                let mode = value("--permission-mode")?;
                if !PERMISSION_MODES.contains(&mode.as_str()) {
                    return Err(format!("unknown permission mode {mode}"));
                }
                f.plan |= mode == "plan";
                // The `wizard acp` this look starts is a child, so the mode reaches it as
                // `wizard` itself passes it to a look.
                std::env::set_var(PERMISSION_MODE_ENV, &mode);
                f.permission_mode = Some(mode);
            }
            _ => {
                return Err(format!(
                    "unknown option {spelled}; try `{} --help`",
                    look.name
                ));
            }
        }
    }
    Ok(Parsed::Run(Box::new(f)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: &[&str] = &[
        "--print",
        "--prompt",
        "--continue",
        "--resume",
        "--model",
        "--effort",
        "--cwd",
        "--permission-mode",
        "--plan",
        "--name",
    ];
    const LOOK: Look = Look {
        name: "wizard-ui-demo",
        takes: ALL,
        extras: &[
            Extra {
                flag: "--theme",
                value: Some("NAME"),
                help: "Colours",
            },
            Extra {
                flag: "--config",
                value: Some("KEY=VALUE"),
                help: "Override",
            },
            Extra {
                flag: "--inline",
                value: None,
                help: "No alternate screen",
            },
        ],
        aliases: &[("-s", "--session"), ("--use-theme", "--theme")],
        ignored: &["--verbose"],
        ignored_value: &["--sandbox"],
        refused: &["--worktree"],
        env: "  DEMO_BACKEND=mock  scripted\n",
    };
    const NARROW: Look = Look {
        takes: &["--model"],
        extras: &[],
        ..LOOK
    };

    fn run(look: &Look, args: &[&str]) -> Result<Box<Flags>, String> {
        match parse(look, args.iter().map(|s| s.to_string()))? {
            Parsed::Run(f) => Ok(f),
            Parsed::Exit(text) => Err(format!("exit: {text}")),
        }
    }

    #[test]
    fn the_flags_wizard_takes() {
        let f = run(
            &LOOK,
            &[
                "-c", "-m", "a/b", "--effort", "high", "--cwd", "/tmp", "--plan", "fix", "it",
            ],
        )
        .unwrap();
        assert!(f.continue_latest && f.plan && !f.print);
        assert_eq!(f.model.as_deref(), Some("a/b"));
        assert_eq!(f.effort.as_deref(), Some("high"));
        assert_eq!(f.cwd, Some(PathBuf::from("/tmp")));
        assert_eq!(f.task().as_deref(), Some("fix it"));
        assert_eq!(f.words, ["fix", "it"]);
    }

    #[test]
    fn older_spellings_still_mean_the_same_thing() {
        let f = run(
            &LOOK,
            &["--reasoning-effort=low", "--thinking", "high", "-C", "/tmp"],
        )
        .unwrap();
        assert_eq!(f.effort.as_deref(), Some("high"));
        assert_eq!(f.cwd, Some(PathBuf::from("/tmp")));
        assert_eq!(
            run(&LOOK, &["-s", "abc"]).unwrap().resume.as_deref(),
            Some("abc")
        );
        assert_eq!(
            run(&LOOK, &["--session", "abc"]).unwrap().resume.as_deref(),
            Some("abc")
        );
        assert_eq!(
            run(&LOOK, &["--use-theme", "dark"])
                .unwrap()
                .extra("--theme"),
            Some("dark")
        );
    }

    #[test]
    fn resume_takes_an_id_or_stands_alone() {
        let f = run(&LOOK, &["--resume", "0123456789abcdef", "go"]).unwrap();
        assert_eq!(
            (f.resume.as_deref(), f.resume_bare, f.words.len()),
            (Some("0123456789abcdef"), false, 1)
        );
        // a short word after a bare --resume is the prompt, not an id
        let f = run(&LOOK, &["-r", "go"]).unwrap();
        assert!(f.resume_bare && f.resume.is_none());
        assert_eq!(f.words, ["go"]);
        let f = run(&LOOK, &["-r", "--plan"]).unwrap();
        assert!(f.resume_bare && f.plan);
        assert_eq!(
            run(&LOOK, &["--resume=abc"]).unwrap().resume.as_deref(),
            Some("abc")
        );
    }

    #[test]
    fn print_takes_the_text_after_it_or_the_words() {
        let f = run(&LOOK, &["-p", "say hi"]).unwrap();
        assert!(f.print);
        assert_eq!(f.task().as_deref(), Some("say hi"));
        let f = run(&LOOK, &["--print", "-m", "x", "say", "hi"]).unwrap();
        assert!(f.print && f.prompt.is_none());
        assert_eq!(f.task().as_deref(), Some("say hi"));
        // a message that starts with a dash goes after `--`
        let f = run(&LOOK, &["-p", "--", "- bullet"]).unwrap();
        assert!(f.print);
        assert_eq!(f.words, ["- bullet"]);
        assert_eq!(
            run(&LOOK, &["--prompt", "- item"])
                .unwrap()
                .prompt
                .as_deref(),
            Some("- item")
        );
    }

    #[test]
    fn permission_mode_plan_is_plan_mode() {
        assert!(run(&LOOK, &["--permission-mode", "plan"]).unwrap().plan);
        assert!(
            !run(&LOOK, &["--permission-mode", "acceptEdits"])
                .unwrap()
                .plan
        );
        assert!(run(&LOOK, &["--permission-mode", "yolo"]).is_err());
    }

    #[test]
    fn extras_ignored_and_refused_flags() {
        let f = run(
            &LOOK,
            &[
                "--theme",
                "nord",
                "--inline",
                "--sandbox",
                "x",
                "--verbose",
                "-c",
                "a=b",
                "--config=c=d",
            ],
        )
        .unwrap();
        assert_eq!(f.extra("--theme"), Some("nord"));
        assert!(f.has("--inline") && !f.has("--missing"));
        assert!(
            !f.continue_latest,
            "`-c k=v` is `--config` where there is one"
        );
        assert_eq!(f.extra_all("--config").collect::<Vec<_>>(), ["a=b", "c=d"]);
        let err = run(&LOOK, &["--worktree"]).unwrap_err();
        assert!(
            err.contains("not supported") && err.contains("--worktree"),
            "{err}"
        );
        assert!(
            run(&NARROW, &["-c"]).is_err(),
            "a look that cannot continue says so"
        );
        assert!(run(&NARROW, &["--theme", "x"]).is_err());
    }

    #[test]
    fn mistakes_are_errors() {
        assert!(run(&LOOK, &["--bogus"]).is_err());
        assert!(run(&LOOK, &["--model"]).is_err());
        assert!(run(&LOOK, &["--sandbox"]).is_err());
        let err = run(&NARROW, &["--print"]).unwrap_err();
        assert!(err.contains("wizard-ui-demo"), "{err}");
    }

    #[test]
    fn one_name_and_the_version_wizard_ships_under() {
        let Ok(Parsed::Exit(text)) = parse(&LOOK, ["-V".to_string()]) else {
            panic!()
        };
        assert_eq!(
            text,
            format!("wizard-ui-demo {}", env!("CARGO_PKG_VERSION"))
        );
        let Ok(Parsed::Exit(text)) = parse(&LOOK, ["--version".to_string()]) else {
            panic!()
        };
        assert!(text.starts_with("wizard-ui-demo "));
        let Ok(Parsed::Exit(text)) = parse(&NARROW, ["--help".to_string()]) else {
            panic!()
        };
        assert!(text.starts_with("Wizard (wizard-ui-demo)"));
        assert!(
            text.contains("--model <MODEL>") && !text.contains("--print"),
            "{text}"
        );
        assert!(
            text.contains("--worktree"),
            "the help names what it refuses"
        );
        assert!(text.lines().all(|l| l.len() <= 100), "{text}");
    }

    #[test]
    fn long_help_wraps_under_the_flag() {
        const LONG: Extra = Extra {
            flag: "--long",
            value: None,
            help: "one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen",
        };
        let look = Look {
            extras: &[LONG],
            ..NARROW
        };
        let text = help(&look);
        assert!(text.lines().all(|l| l.len() <= 100), "{text}");
        let at = text.lines().position(|l| l.contains("--long")).unwrap();
        let next = text.lines().nth(at + 1).unwrap();
        assert!(
            next.starts_with("      ") && next.trim_start().starts_with("fourteen"),
            "{text}"
        );
        assert_eq!(wrap("short", 40), ["short"]);
    }

    #[test]
    fn the_directory_has_to_exist() {
        let f = run(&LOOK, &["--cwd", "/definitely/not/here"]).unwrap();
        assert!(f.cwd().is_err());
        assert!(run(&LOOK, &[]).unwrap().cwd().unwrap().is_dir());
    }
}
