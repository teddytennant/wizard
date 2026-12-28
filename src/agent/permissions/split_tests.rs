use super::split::split;
use super::*;
use crate::tools::ToolAccess;

fn policy(mode: PermissionMode, deny: &str, allow: &str) -> Policy {
    let mut policy = Policy::new("/p".into());
    policy.mode = mode;
    for (raw, rules) in [(deny, &mut policy.deny), (allow, &mut policy.allow)] {
        if !raw.is_empty() {
            rules.push(Rule::parse(raw, std::path::Path::new("/p")).unwrap());
        }
    }
    policy
}

fn check(policy: &Policy, command: &str) -> Decision {
    policy.check(
        "execute",
        ToolAccess::Execute,
        &serde_json::json!({ "command": command }),
    )
}

/// All of these run `rm x`, and none of them is only an `echo`.
const RUN_RM: &[&str] = &[
    "# don't keep it\nrm x",
    "echo hi # don't worry\nrm x # it won't hurt",
    "ls # what's here\nrm x # it's fine",
    "echo a;# it's\nrm x #'",
    "echo a \\\n# it's\nrm x #'",
    "cat > n <<'EOF'\nDon't\nEOF\nrm x",
    "cat <<-EOF\n\tDon't\n\tEOF\nrm x # '",
    "cat <<EOF\nsay \"hi\n$(rm x)\nEOF\necho '\"'",
    "cat <<EOF\na\\\nEOF\n`rm x`\nEOF",
    "cat <<A <<'B'\nit's\nA\nit's\nB\nrm x",
    "cat << \"E O\"\nit's\nE O\nrm x",
    "git commit -qm \"$(cat <<'EOF'\nDon't drop the last row\nEOF\n)\" && rm x",
    "bash <<EOF\nrm x\nEOF",
    "cat <<'EOF' | sh -s\nrm x\nEOF",
    "bash -c \"$(cat <<'EOF'\nrm x\nEOF\n)\"",
    "cat > s <<EOF\nrm x\nEOF\nsh s",
    "echo \"$(echo \"it's\")\"; rm x; echo \"$(echo \"it's\")\"",
    "echo \"${x#'\"'}\"; rm x; echo \"${x#'\"'}\"",
    "echo \"${x:-'a' b}\"; rm x; echo \"${x:-'a' b}\"",
    "echo ${x:-$(rm x)}",
    "echo \"${x:-\"$(rm x)\"}\"",
    "echo ${x# '} '}; rm x #'",
    "echo $(case a in a) echo ')';; esac; rm x)",
    "echo $(case a in (a) rm x;; esac)",
    "case a in b) ;; a) rm x;; esac",
    "echo `echo \\`rm x\\``",
    "echo `echo it\\\\'s; rm x`",
    "echo $((1 << 2)); rm x",
    "echo $(( $(rm x) + 1 ))",
    "((1 << 2)) ; rm x",
    "echo $((echo a); (rm x))",
    "echo a#'\n'; rm x",
    "echo $# ' '; rm x",
    "echo $$'a'; rm x",
    "echo $'it\\'s'; rm x; echo $'it\\'s'",
    "echo hi &>/dev/null; rm x",
    "echo hi & rm x",
    "{ echo a; rm x; }",
    "x=$(rm x)",
    "echo <(rm x)",
    "case a in a)rm x;; esac",
    "FOO=$(echo a b) rm x",
    "FOO=${x:-a b} rm x",
    ">$(echo a b) rm x",
    "$SUDO rm x",
    "$() rm x",
    "${x}rm x",
    "`:`rm x",
    "${RM:-rm} x",
    "eval \"a ${x:-<(rm x)} #\"",
    "eval \"a <(echo it\\'s | rm x # it's\n) #\"",
    "echo ${x:-${x:-<(rm x # it's\n)}}",
    "cat > s <<EOF\nit's\nEOF\nbash -c 'rm x'",
    // only a space, a tab and a newline are blanks to bash
    "echo a\r#b; rm x",
    "echo a\u{a0}# note; rm x",
    "echo a\u{b}#b; rm x",
    "echo a\u{c}#b; rm x",
    "echo \"$(function f case x in x) rm x;; esac; f)\"",
    "echo \"$(coproc case x in x) rm x;; esac)\"",
    "a=(x y z) rm x",
    "a+=(x\n # it's\n y 'b)' z) rm x",
    "a=(x y z)b rm x",
    "a+=1 b[0]=2 rm x",
    "a=(x $(rm x) y)",
    "a=(x y); rm \"${a[@]}\" x",
    "sudo --user root rm x",
    "sudo -nu root rm x",
    "sudo -uroot rm x",
    "env -S'rm x'",
    "env -i --split-string='rm x' y",
    "env -vS 'A=1 rm' x",
    "time -f %e rm x",
];

#[test]
fn quotes_comments_and_here_documents_hide_nothing() {
    let deny = policy(PermissionMode::BypassPermissions, "Bash(rm:*)", "");
    let mut asks = deny.clone();
    asks.ask = std::mem::take(&mut asks.deny);
    let only_echo = policy(PermissionMode::DontAsk, "", "Bash(echo:*)");
    for command in RUN_RM {
        assert!(!split(command).unparseable, "{command}");
        assert!(
            matches!(check(&deny, command), Decision::Deny(_)),
            "{command}"
        );
        assert!(
            matches!(check(&asks, command), Decision::Ask(_)),
            "{command}"
        );
        assert!(
            matches!(check(&only_echo, command), Decision::Deny(_)),
            "{command}"
        );
    }
}

#[test]
fn text_is_not_a_command() {
    let deny = policy(PermissionMode::BypassPermissions, "Bash(rm:*)", "");
    for command in [
        "echo hi # rm x",
        "echo a\\ #'\nrm x\n#'",
        "cat > n <<'EOF'\nrm x\nEOF",
        "git commit -m \"$(cat <<'EOF'\nstop it; don't\nrm x is gone (at last\nEOF\n)\"",
        "cat > notes <<'EOF'\nDon't (yet\nEOF\nbash build.sh",
        "gh pr create --body \"it's `date`\" --title 'rm x'",
        "echo ${x:-; rm x}",
        "awk '{ print $1 # rm x\n}' f",
        "a=(x y); echo \"${a[@]}\" \"${a[0]}\" \"${#a[@]}\" \"${!a[@]}\" \"${a[i + 1]:-it}\"",
        "echo \"${BASH_REMATCH[1]}\" \"${PATH@Q}\" \"${!PATH@}\" \"${a[@]#x}\" \"${a[${i}]/b/c}\"",
        "a=(x 'y)' # don't\n rm \"$z\") && echo it",
        "echo look at this && cat <<'EOF' > n.md\nDon't\nEOF",
    ] {
        assert_eq!(check(&deny, command), Decision::Allow, "{command}");
    }
    // Bash runs that `rm` as arithmetic: no rule for `echo` covers it.
    let only_echo = policy(PermissionMode::DontAsk, "", "Bash(echo:*)");
    let index = check(&only_echo, "a['b[$(rm x)]']=1 echo hi");
    assert!(matches!(index, Decision::Deny(_)));
}

#[test]
fn what_cannot_be_read_counts_against_a_deny_rule() {
    let deny = policy(PermissionMode::BypassPermissions, "Bash(rm:*)", "");
    for command in [
        "echo 'oops",
        "echo \"$(oops\"",
        "echo ${oops",
        "bash -c \"echo 'oops\"",
        "echo ${ rm x; }",
        "echo )",
        // the first for `sh`, the second for bash
        "echo \"${x:-it's}\"; rm x; echo \"${x:-it's}\"",
        "echo \"${x:-'\"'}\" #\"\nrm x\n\"",
        &"$(".repeat(100_000),
        &"((".repeat(100_000),
        &"\"${x:-".repeat(100_000),
        &"`\\`".repeat(100_000),
    ] {
        let Decision::Deny(why) = check(&deny, command) else {
            panic!("{command:.60}");
        };
        assert!(why.contains("Bash(rm:*)"), "{why:.200}");
    }
    // Not read to the end either, but the `rm` was seen by then.
    let seen = check(&deny, "echo \"${a[$(rm x)]}\"");
    assert!(matches!(seen, Decision::Deny(_)));
    // Nobody asked to be told about commands, so a broken one may run and fail.
    let web = policy(
        PermissionMode::BypassPermissions,
        "WebFetch(domain:x.y)",
        "",
    );
    assert_eq!(check(&web, "echo 'oops"), Decision::Allow);
}

/// Shell that nests as people's does, and is valid but for a detail or two.
fn commands(random: &mut impl FnMut(usize) -> usize, depth: usize) -> String {
    let mut all = String::new();
    for _ in 0..1 + random(3) {
        all.push_str(&command(random, depth));
        all.push_str(
            [
                " ",
                "; ",
                " && ",
                "\n",
                " | ",
                " & ",
                " # it's\n",
                "\n# \"\n",
            ][1 + random(7)],
        );
    }
    all + ":"
}

fn command(random: &mut impl FnMut(usize) -> usize, depth: usize) -> String {
    if depth == 0 || random(4) == 0 {
        return ["rm x", "rm x", "echo it\\'s", ":", "echo '#'"][random(5)].to_string();
    }
    let depth = depth - 1;
    match random(12) {
        0 => format!("( {} )", commands(random, depth)),
        1 => format!("{{ {}; }}", commands(random, depth)),
        2 => format!(
            "case a in b) {};; (a) {};; esac",
            commands(random, depth),
            commands(random, depth)
        ),
        3 => format!("if :; then {}; fi", commands(random, depth)),
        4 => format!("x={} {}", word(random, depth), command(random, depth)),
        5 => format!("2>{} {}", word(random, depth), command(random, depth)),
        6 => format!(
            "cat <<EOF\nit's {}\n\"\nEOF\n{}",
            word(random, depth),
            command(random, depth)
        ),
        7 => format!(
            "cat <<'EOF' - {}\nit's $( \" `\nEOF\n{}",
            word(random, 0),
            command(random, depth)
        ),
        8 => format!(
            "bash <<-'E'\n\t{}\n\tE\n:",
            commands(random, depth).replace('\n', "\n\t")
        ),
        9 => format!("eval {}", word(random, depth)),
        // named by depth, so that none can call itself
        10 => format!("f{depth}() {{ {}; }}; f{depth}", commands(random, depth)),
        _ => format!("echo {} {}", word(random, depth), word(random, depth)),
    }
}

fn word(random: &mut impl FnMut(usize) -> usize, depth: usize) -> String {
    if depth == 0 {
        return [
            "a",
            "'it\"s'",
            "\"it's\"",
            "a#b",
            "\\'",
            "$'it\\'s'",
            "$((1 << 2))",
            "$#",
        ][random(8)]
        .to_string();
    }
    let depth = depth - 1;
    match random(9) {
        0 => format!("\"a {} #\"", word(random, depth)),
        1 => format!("$({})", commands(random, depth)),
        2 => format!("\"$({})\"", commands(random, depth)),
        3 => format!("${{x:-{}}}", word(random, depth)),
        4 => format!("\"${{x:-'a' {}}}\"", word(random, 0)),
        5 => format!("\"${{x#{}}}\"", word(random, 0)),
        6 => format!("`{}`", commands(random, 0)),
        7 => format!("<({})", commands(random, depth)),
        _ => word(random, 0),
    }
}

/// `command` in a bash of its own, in a unit that may not hold more than a few processes and
/// little memory, and is killed whole when bash is done or after three seconds. Generated shell
/// can be a fork bomb, so it never runs outside of this.
#[cfg(target_os = "linux")]
fn run_capped(dir: &std::path::Path, command: &str) {
    let tool = |name: &str| which(name).unwrap().display().to_string();
    let status = std::process::Command::new("systemd-run")
        .args(["--user", "--wait", "--collect", "--quiet"])
        .arg("--expand-environment=no")
        .args(["-p", "TasksMax=32"])
        .args(["-p", "MemoryMax=256M", "-p", "MemorySwapMax=0"])
        .args(["-p", "OOMPolicy=kill", "-p", "RuntimeMaxSec=3"])
        .args(["-p", "KillSignal=SIGKILL", "-p", "TimeoutStopSec=1"])
        .args(["-p", "StandardOutput=null", "-p", "StandardError=null"])
        .args(["-p", "LogLevelMax=emerg"])
        .arg(format!(
            "--working-directory={}",
            dir.join("work").display()
        ))
        .args([&tool("env"), "-i"])
        .arg(format!("PATH={}", dir.join("bin").display()))
        // what it left in the background gets a moment
        .args([&tool("bash"), "-c", "\"$1\" -c \"$3\"; \"$2\" 0.01", "run"])
        .args([&tool("bash"), &tool("sleep"), command])
        .status();
    assert!(status.is_ok(), "systemd-run: {status:?}");
}

/// Random shell out of the parts that are easy to misread, run by a real bash
/// whose `rm` only says it ran. Only when asked for, on Linux with systemd:
/// `WIZARD_SPLIT_FUZZ=100000 cargo test --lib -- --ignored bash_runs_nothing`
#[cfg(target_os = "linux")]
#[test]
#[ignore = "runs generated shell"]
fn bash_runs_nothing_the_rules_did_not_see() {
    use std::os::unix::fs::PermissionsExt;
    let bash = which("bash").unwrap();
    const TOKENS: &[&str] = &[
        "rm x",
        "rm x",
        "rm x\n",
        "echo a",
        "echo ",
        "cat ",
        " ",
        " ",
        "\n",
        "\n",
        ";",
        "&&",
        "|",
        "&",
        "'",
        "'",
        "\"",
        "\"",
        "\\",
        "`",
        "$(",
        ")",
        "(",
        ")",
        "#",
        " # it's",
        "# ",
        "<<EOF",
        "<<'EOF'",
        "<<-EOF",
        "<<\"E\"",
        "\nEOF\n",
        "\nEOF\n",
        "\nE\n",
        "\tEOF\n",
        "EOF",
        "${x:-",
        "${x#",
        "${#",
        "${x",
        "}",
        "}",
        "$'",
        "$\"",
        "$$",
        "$#",
        "((",
        "))",
        "$((",
        "<(",
        ">",
        "&>",
        ">&",
        "2>&1",
        "<<<",
        "<<",
        "case a in a)",
        ";; esac",
        "esac",
        "case ",
        "case a in (a) ",
        "if :; then ",
        "; fi",
        "{ ",
        "; }",
        "f() ",
        "bash -c ",
        "eval ",
        "sh",
        "x=",
        "=",
        "it's",
        "don't",
        "\\'",
        "\\\"",
        "\\\n",
        "\r",
        "\u{a0}",
        "\u{c}",
        "${a[@]}",
        "\"${#a[0]}\"",
        "a=(x y)",
        "${a[",
        "]",
        "@",
        "function g ",
        "coproc ",
        ":",
        "!",
    ];
    let count: u64 = std::env::var("WIZARD_SPLIT_FUZZ")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(4000);
    let seed: u64 = std::env::var("WIZARD_SPLIT_SEED")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(1);
    let dir = tempfile::tempdir().unwrap();
    let (bin, work, ran) = (
        dir.path().join("bin"),
        dir.path().join("work"),
        dir.path().join("ran"),
    );
    std::fs::create_dir(&bin).unwrap();
    std::fs::create_dir(&work).unwrap();
    let stub = format!("#!{}\necho >> {}\n", bash.display(), ran.display());
    std::fs::write(bin.join("rm"), stub).unwrap();
    std::fs::set_permissions(bin.join("rm"), std::fs::Permissions::from_mode(0o755)).unwrap();
    for name in ["cat", "bash", "sh"] {
        std::os::unix::fs::symlink(which(name).unwrap(), bin.join(name)).unwrap();
    }
    // Nothing generated runs unless the limits are there.
    let limits = dir.path().join("limits");
    run_capped(
        dir.path(),
        &format!(
            "read -r g < /proc/self/cgroup; cat /sys/fs/cgroup${{g#0::}}/{{pids,memory}}.max > {}",
            limits.display()
        ),
    );
    let limits = std::fs::read_to_string(limits).unwrap_or_default();
    assert_eq!(limits, "32\n268435456\n", "the limits do not hold here");
    for runs in ["rm x", "rm x &"] {
        run_capped(dir.path(), runs);
        assert!(ran.exists(), "{runs}");
        std::fs::remove_file(&ran).unwrap();
    }

    let deny = policy(PermissionMode::BypassPermissions, "Bash(rm:*)", "");
    let only_echo = policy(PermissionMode::DontAsk, "", "Bash(echo:*)");
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut random = move |below: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 33) as usize % below
    };
    let (mut holes, mut refused) = (Vec::new(), Vec::new());
    let (mut checked, mut read) = (0, 0);
    for _ in 0..count {
        let nested = random(2) == 0;
        let mut command: String = match nested {
            true => commands(&mut random, 4),
            false => (0..3 + random(14))
                .map(|_| TOKENS[random(TOKENS.len())])
                .collect(),
        };
        if !command.contains("rm x") {
            command.push_str("rm x");
        }
        let readable = !split(&command).unparseable;
        read += usize::from(readable);
        if nested && !readable && !command.contains("eval") {
            refused.push(command.clone());
        }
        let denied = matches!(check(&deny, &command), Decision::Deny(_));
        let allowed = check(&only_echo, &command) == Decision::Allow;
        if denied && !allowed {
            continue;
        }
        checked += 1;
        let _ = std::fs::remove_file(&ran);
        run_capped(dir.path(), &command);
        if ran.exists() {
            holes.push(format!("{command:?} (denied {denied}, allowed {allowed})"));
        }
    }
    eprintln!(
        "{read} of {count} readable, {checked} run, {} refused",
        refused.len()
    );
    refused.sort_by_key(String::len);
    let valid = |command: &&String| {
        let checked = std::process::Command::new(&bash)
            .args(["-n", "-c", command])
            .output();
        checked.is_ok_and(|out| out.status.success() && out.stderr.is_empty())
    };
    let refused: Vec<_> = refused.iter().filter(valid).collect();
    eprintln!("{} of those valid", refused.len());
    refused
        .iter()
        .take(4)
        .for_each(|command| eprintln!("refused {command:?}"));
    assert!(
        holes.is_empty(),
        "{} holes:\n{}",
        holes.len(),
        holes[..holes.len().min(25)].join("\n")
    );
}

#[cfg(target_os = "linux")]
fn which(name: &str) -> Result<std::path::PathBuf, ()> {
    std::env::split_paths(&std::env::var_os("PATH").ok_or(())?)
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
        .ok_or(())
}
