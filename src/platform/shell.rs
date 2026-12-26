//! Running a command line through the platform shell.
//!
//! Wizard hands whole command *lines* to a shell rather than an argv vector,
//! everywhere: the `execute` tool, background tasks, hooks, MCP stdio servers,
//! scripted tools, and the TUI's external editor (`"code --wait"` has to work
//! as a setting, so it cannot be `Command::new(editor)`). On Unix that means
//! `sh -c`, which is written here once for all of those callers.
//!
//! Windows has no `sh`, so there it is PowerShell: `pwsh` when it is
//! installed, else the Windows PowerShell 5.1 every install has. [`name`] exists so
//! the *model* learns the answer too: the system prompt has to say which shell
//! is active, because a model that assumes `sh` will write `ls | grep` where
//! PowerShell needs `Get-ChildItem`.

/// A [`std::process::Command`] that runs `command_line` through the platform
/// shell. The caller still owns the rest of the configuration (working
/// directory, stdio, environment).
pub fn command(command_line: &str) -> std::process::Command {
    let mut command = std::process::Command::new(program());
    command.args(arguments(language(), command_line));
    for name in hidden_env().chain(inherited_wrong(language())) {
        command.env_remove(name);
    }
    command
}

/// A command line the user wrote, for a program that takes over the terminal
/// (the editor). [`command`], except that Windows runs it with `cmd`: a
/// quoted program path is a command there and a string in PowerShell, and
/// PowerShell's setup would change this console's code page.
pub fn terminal_command(command_line: &str) -> std::process::Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut command = std::process::Command::new("cmd");
        // `/S` takes the outer quotes off and leaves the rest alone.
        command.raw_arg(format!("/D /S /C \"{command_line}\""));
        for name in hidden_env() {
            command.env_remove(name);
        }
        command
    }
    #[cfg(not(windows))]
    command(command_line)
}

/// What a command line is written in, which decides how the shell is handed
/// one and what the permission rules may conclude from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    /// `sh` and everything that takes `-c` and reads like it.
    Posix,
    PowerShell,
    /// Nushell: takes `-c`, reads like neither.
    Nu,
    Cmd,
}

/// The language of the active shell.
pub fn language() -> Language {
    static LANGUAGE: std::sync::OnceLock<Language> = std::sync::OnceLock::new();
    *LANGUAGE.get_or_init(|| language_of(name()))
}

fn language_of(name: &str) -> Language {
    match name.to_ascii_lowercase().as_str() {
        "pwsh" | "pwsh-preview" | "powershell" => Language::PowerShell,
        "nu" => Language::Nu,
        "cmd" => Language::Cmd,
        _ => Language::Posix,
    }
}

/// The arguments that make a shell run `line`.
///
/// PowerShell needs help around it. Its output is in the console's code page
/// unless told otherwise, and `-Command` turns every failure into exit code 1,
/// so the line is followed by one that reports the program's own. The first
/// part shares a line with the command so errors count lines from 1. Script
/// files are allowed for this process because `npm` is one.
fn arguments(language: Language, line: &str) -> Vec<String> {
    const BEFORE: &str = "$ProgressPreference='SilentlyContinue';\
        try{[Console]::InputEncoding=[Console]::OutputEncoding=$OutputEncoding=\
        [Text.UTF8Encoding]::new($false)}catch{};";
    const AFTER: &str = "\nif(-not $?){if($LASTEXITCODE){exit $LASTEXITCODE};exit 1}";
    let args: &[&str] = match language {
        Language::Posix | Language::Nu => &["-c"],
        Language::Cmd => &["/D", "/C"],
        Language::PowerShell => &[
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
        ],
    };
    let line = match language {
        Language::PowerShell => format!("{BEFORE}{line}{AFTER}"),
        _ => line.to_string(),
    };
    args.iter()
        .map(|arg| arg.to_string())
        .chain([line])
        .collect()
}

/// `pwsh` puts its own modules on this path, where Windows PowerShell finds
/// ones it cannot load. Each rebuilds it when it is missing.
fn inherited_wrong(language: Language) -> impl Iterator<Item = &'static str> {
    (cfg!(windows) && language == Language::PowerShell)
        .then_some("PSModulePath")
        .into_iter()
}

/// What a model gets wrong about the active shell, for the system prompt.
/// `None` for a POSIX shell, which is what it assumes.
pub fn syntax_note() -> Option<&'static str> {
    match language() {
        Language::Posix => None,
        Language::PowerShell if name().eq_ignore_ascii_case("powershell") => Some(
            "Windows PowerShell 5.1, not POSIX: no `&&`/`||` (use `;` or `if ($?) {}`), heredocs, \
             `VAR=x cmd`, `head`, `tail`, `grep`, `sed` or `touch`. `ls`, `cat`, `rm` and `curl` are \
             cmdlets without Unix flags. Discard to `$null`. No `2>&1` on programs; stderr is \
             captured. Write files with `Out-File -Encoding utf8`.",
        ),
        Language::PowerShell => Some(
            "PowerShell 7, not POSIX: no heredocs, `VAR=x cmd`, `head`, `tail`, `grep`, `sed` or \
             `touch`. `ls`, `cat` and `rm` are cmdlets without Unix flags. Discard to `$null`.",
        ),
        Language::Nu => Some(
            "This is Nushell, not a POSIX shell: pipelines carry structured data, `;` separates \
             commands, `&&` does not exist, `$env.VAR` reads a variable and `o+e>|` pipes both \
             streams.",
        ),
        Language::Cmd => Some(
            "This is `cmd.exe`, not a POSIX shell: only double quotes quote, `%VAR%` reads a \
             variable and the null device is `NUL`.",
        ),
    }
}

/// Variables the command lines do not inherit from the process environment:
/// the ones this run set for itself (`ClaudeFlags::publish`), its flags and
/// the key an `apiKeyHelper` printed. Set once, before the first command.
static HIDDEN_ENV: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();

/// Signs in the harness, not anything a command runs, so like Claude Code
/// the commands never get it even when the user exported it.
const HARNESS_CREDENTIALS: [&str; 1] = ["CLAUDE_CODE_OAUTH_TOKEN"];

/// Keep `names` out of every command line's environment (see [`HIDDEN_ENV`]).
pub fn hide_env(names: Vec<String>) {
    let _ = HIDDEN_ENV.set(names);
}

pub(crate) fn hidden_env() -> impl Iterator<Item = &'static str> {
    HIDDEN_ENV
        .get()
        .into_iter()
        .flatten()
        .map(String::as_str)
        .chain(HARNESS_CREDENTIALS)
}

/// Drop the hidden variables from a child that does not go through the shell.
pub fn scrub(command: &mut tokio::process::Command) {
    for name in hidden_env() {
        command.env_remove(name);
    }
}

/// [`command`], for the async half of the codebase.
pub fn tokio_command(command_line: &str) -> tokio::process::Command {
    command(command_line).into()
}

/// [`tokio_command`], with a pipeline's failure reported as the command's own
/// failure.
///
/// A pipeline's exit status is its *last* command's, so
/// `apt-get install -y python3 | tail -20` exits 0 when apt fails. The
/// `execute` tool ran that way, the model was told the install had worked, and
/// it built on a package that was never there. `pipefail` makes the status the
/// last failing stage's instead.
///
/// Which shell provides it is [`pipefail`]'s problem. When nothing here does,
/// the line runs unwrapped: a wrong exit code beats no command.
pub fn tokio_command_pipefail(command_line: &str) -> tokio::process::Command {
    match pipefail() {
        // Same shell, same language, one option set first. The prelude is on
        // the same line so a syntax error still reports the line the model
        // wrote as line 1.
        Pipefail::Prelude => tokio_command(&format!("set -o pipefail; {command_line}")),
        Pipefail::Bash => {
            let mut command = tokio::process::Command::new("bash");
            command
                .arg("-o")
                .arg("pipefail")
                .arg("-c")
                .arg(command_line);
            for name in hidden_env() {
                command.env_remove(name);
            }
            command
        }
        Pipefail::Unsupported => tokio_command(command_line),
    }
}

/// Whether [`tokio_command_pipefail`] actually gets `pipefail` here. The
/// `execute` tool asks so it only explains a pipeline's exit code when the
/// explanation is true.
pub fn pipefail_supported() -> bool {
    pipefail() != Pipefail::Unsupported
}

/// How `pipefail` is reachable on this host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(windows, allow(dead_code))]
enum Pipefail {
    /// The platform shell takes `set -o pipefail`.
    Prelude,
    /// It does not (dash is the common case), but `bash` is installed.
    Bash,
    /// Neither. PowerShell has no such concept either.
    Unsupported,
}

/// [`Pipefail`] for this host, probed once.
///
/// Probed rather than assumed because `set -o pipefail` is not POSIX and dash
/// treats it as a fatal error in a non-interactive shell: guessing wrong kills
/// every command instead of one. The probe costs two process spawns at most,
/// on the first command the agent runs, not at startup.
fn pipefail() -> Pipefail {
    static RESOLVED: std::sync::OnceLock<Pipefail> = std::sync::OnceLock::new();
    *RESOLVED.get_or_init(|| {
        #[cfg(unix)]
        if language() == Language::Posix {
            if probe(command("set -o pipefail")) {
                return Pipefail::Prelude;
            }
            let mut bash = std::process::Command::new("bash");
            bash.arg("-o").arg("pipefail").arg("-c").arg("exit 0");
            if probe(bash) {
                return Pipefail::Bash;
            }
        }
        Pipefail::Unsupported
    })
}

/// Run `probe` with its stdio discarded and report whether it exited 0.
#[cfg(unix)]
fn probe(mut probe: std::process::Command) -> bool {
    probe
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// The active shell's name, as a user (or a model) would say it.
///
/// Deliberately the shell Wizard *runs commands with*, not `$SHELL`: the
/// system prompt uses this to tell the model what syntax its `execute` calls
/// will be interpreted as, and the user's login shell is not that. On Unix
/// they are usually both "sh"-ish anyway; on Windows they are not related at
/// all.
pub fn name() -> &'static str {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| display_name(program()))
}

/// The program [`command`] spawns: `sh` from `PATH` unless something said
/// otherwise; see [`resolve_program`]. Unqualified rather than `/bin/sh`:
/// Termux has no `/bin`, and its `sh` lives at `$PREFIX/bin/sh` on `PATH`.
pub fn program() -> &'static str {
    static PROGRAM: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    PROGRAM.get_or_init(resolve_program)
}

/// Pin the shell to `program`: `[shell] program` in `config.toml`, which
/// [`crate::config::Config::load`] passes here. The first call wins, and only
/// if it comes before the first command runs, so one process never runs two
/// shells or tells the model about one it is not using.
pub fn set_program(program: &str) {
    let _ = CONFIGURED.set(program.to_string());
}

static CONFIGURED: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Which shell runs command lines, decided once.
///
/// `[shell] program` wins everywhere. Past that, desktop Unix keeps `sh` from
/// `PATH` and deliberately ignores `$SHELL` (see [`name`]). Android is the
/// exception on both counts: an app has no `/bin`, and the shell an app ships
/// sits in its native library directory as `libbash.so`, a name no `PATH`
/// lookup finds. The app says where it is through `$SHELL`, and
/// `/system/bin/sh`, which every Android has, covers an app that does not.
/// Windows takes `pwsh` over the 5.1 that comes with it.
fn resolve_program() -> String {
    if let Some(program) = CONFIGURED.get() {
        return program.clone();
    }
    #[cfg(target_os = "android")]
    {
        if let Some(shell) = std::env::var_os("SHELL")
            .map(std::path::PathBuf::from)
            .filter(|shell| shell.is_absolute() && shell.is_file())
        {
            return shell.to_string_lossy().into_owned();
        }
        "/system/bin/sh".to_string()
    }
    #[cfg(windows)]
    {
        let newer = super::host::on_path("pwsh.exe");
        if newer { "pwsh" } else { "powershell" }.to_string()
    }
    #[cfg(not(any(target_os = "android", windows)))]
    {
        "sh".to_string()
    }
}

/// What a shell calls itself: the file name, with the `lib…so` wrapping an
/// Android APK forces on bundled executables taken off (`libbash.so` is
/// `bash`) and Windows' `.exe`.
fn display_name(program: &str) -> String {
    let file = std::path::Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program);
    let file = file.strip_suffix(".exe").unwrap_or(file);
    file.strip_prefix("lib")
        .and_then(|rest| rest.strip_suffix(".so"))
        .filter(|rest| !rest.is_empty())
        .unwrap_or(file)
        .to_string()
}

/// A shebang line that runs a script under the platform shell.
///
/// Test-only, and public because three modules' tests write executable shell
/// scripts (the fake `cargo` the deep-evolve kill probe drives, the running
/// binary [`super::exe_swap`] replaces underneath itself). Hard-coding
/// `#!/bin/sh` is the one spelling [`program`] documents as wrong: Termux
/// has no `/bin` at all, and its `sh` lives at `$PREFIX/bin/sh`.
/// A shebang cannot ask `PATH` the way `Command::new("sh")` does, so ask the
/// shell where it lives and write the absolute answer.
#[cfg(all(test, unix))]
pub fn shebang() -> String {
    // `command -v` is POSIX and built into every candidate shell, so this
    // resolves the same `sh` that `command()` would spawn rather than a guess.
    let resolved = command(&format!("command -v {}", program()))
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|path| std::path::Path::new(path).is_absolute());
    match resolved {
        Some(path) => format!("#!{path}"),
        // Nothing on `PATH` resolved: the FHS spelling is the only remaining
        // guess, and a script that cannot start says so loudly enough.
        None => format!("#!/bin/{}", name()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The program and arguments a built command would exec, as strings.
    fn parts(command: &std::process::Command) -> (String, Vec<String>) {
        (
            command.get_program().to_string_lossy().into_owned(),
            command
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect(),
        )
    }

    #[cfg(windows)]
    #[test]
    fn powershell_reports_the_program_s_own_code_and_prints_utf8() {
        assert_eq!(language(), Language::PowerShell);
        let run = |line: &str| {
            use super::super::process::ProcessGroupExt;
            let out = command(line).own_process_group().output().expect("ran");
            let text = String::from_utf8(out.stdout).expect("utf-8");
            (out.status.code(), text.trim().to_string())
        };
        assert_eq!(run("cmd /c exit 7"), (Some(7), String::new()));
        assert_eq!(run("exit 3").0, Some(3));
        assert_eq!(run("Get-Item C:/no/such/file").0, Some(1));
        assert_eq!(run("cmd /c exit 7; echo hi"), (Some(0), "hi".into()));
        assert_eq!(run("echo hi # a comment"), (Some(0), "hi".into()));
        assert_eq!(run(r#"echo "a  'b' é✓""#), (Some(0), "a  'b' é✓".into()));
    }

    #[test]
    fn the_language_follows_the_program() {
        for (program, language) in [
            ("sh", Language::Posix),
            ("/opt/lib/libbash.so", Language::Posix),
            ("pwsh", Language::PowerShell),
            ("PowerShell.exe", Language::PowerShell),
            ("nu.exe", Language::Nu),
            ("cmd", Language::Cmd),
        ] {
            assert_eq!(language_of(&display_name(program)), language, "{program}");
        }
        assert_eq!(arguments(Language::Nu, "ls | first"), ["-c", "ls | first"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_command_line_goes_to_the_shell_as_one_argument() {
        // The whole point of the shell surface: pipes, quotes and redirection
        // survive because the line is passed as a single argument, not split.
        let line = "echo 'a b' | wc -l > /dev/null";
        let (spawned, args) = parts(&command(line));
        assert_eq!(spawned, program());
        assert_eq!(args.len(), 2, "expected <flag> <line>, got {args:?}");
        assert_eq!(args[1], line);
    }

    #[cfg(unix)]
    #[test]
    fn the_pipefail_line_still_reaches_the_shell_whole() {
        // Whichever arm resolves, the model's line is one argument and the
        // last one: a prelude may be prepended to it, nothing may split it.
        let line = "grep 'a|b' f | sort -u > out";
        let command = tokio_command_pipefail(line);
        let (_, args) = parts(command.as_std());
        assert!(
            args.last().is_some_and(|last| last.ends_with(line)),
            "{args:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_failing_stage_makes_the_pipeline_fail() {
        assert!(
            pipefail_supported(),
            "no shell here takes `set -o pipefail` and there is no bash to fall back to"
        );
        let failed = tokio_command_pipefail("exit 9 | cat")
            .status()
            .await
            .expect("the shell ran");
        assert_eq!(failed.code(), Some(9), "the stage's code, not cat's 0");
        let worked = tokio_command_pipefail("echo hi | cat")
            .stdout(std::process::Stdio::null())
            .status()
            .await
            .expect("the shell ran");
        assert!(worked.success(), "a working pipeline is untouched");
    }

    #[test]
    fn the_async_and_blocking_surfaces_agree() {
        // Two spawn paths, one shell. If these ever diverge, a hook and the
        // same command in the `execute` tool would run under different rules.
        let line = "true";
        let (blocking_program, blocking_args) = parts(&command(line));
        let async_command = tokio_command(line);
        let async_command = async_command.as_std();
        let (async_program, async_args) = parts(async_command);
        assert_eq!(blocking_program, async_program);
        assert_eq!(blocking_args, async_args);
    }

    #[cfg(unix)]
    #[test]
    fn the_shell_named_here_is_the_one_that_actually_runs() {
        // `name()` feeds the system prompt, so it has to be the shell the tool
        // calls really land in, not a guess. `$0` is the name the running
        // shell was invoked with, which is the program `invocation` chose.
        //
        // Exactly equal, not `ends_with`: every shell that can plausibly be
        // /bin/sh (dash, bash, ash, busybox, ksh, zsh) reports a $0 ending in
        // "sh", so a suffix check stays green even when `name()` says "sh" and
        // the process that ran the command line is bash. That is precisely the
        // divergence the system prompt would be lying about.
        let output = command("printf %s \"$0\"")
            .output()
            .expect("the platform shell must be runnable");
        assert!(output.status.success(), "{output:?}");
        let reported = String::from_utf8_lossy(&output.stdout).trim().to_string();
        assert_eq!(
            reported,
            program(),
            "the shell that ran the command line is not the one program() reports"
        );
        assert_eq!(display_name(&reported), name());
    }

    #[cfg(unix)]
    #[test]
    fn the_named_shell_resolves_to_an_executable_on_this_host() {
        // The other half of the same claim: a name the prompt hands the model
        // is worth nothing if nothing by that name can be spawned here. This
        // is also what `shebang()` writes into a script, so a host where it
        // does not resolve is a host where those tests would write a shebang
        // to a file that cannot start.
        let shebang = shebang();
        let path = shebang
            .strip_prefix("#!")
            .expect("a shebang starts with #!");
        let path = std::path::Path::new(path);
        assert!(path.is_absolute(), "{shebang}");
        assert!(
            crate::platform::host::is_executable(path),
            "{shebang} is not an executable file on this host"
        );
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some(name()),
            "the resolved shell is not the one name() reports"
        );
    }

    #[test]
    fn a_bundled_shell_is_named_by_what_it_is() {
        assert_eq!(display_name("sh"), "sh");
        assert_eq!(display_name("/usr/bin/zsh"), "zsh");
        assert_eq!(display_name("/data/app/x/lib/arm64/libbash.so"), "bash");
        assert_eq!(display_name("/system/bin/sh"), "sh");
        assert_eq!(display_name("/opt/lib.so"), "lib.so");
        assert_eq!(display_name("/usr/lib/libfoo"), "libfoo");
    }
}
