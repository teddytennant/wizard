//! The cases marked "oracle" were run against Claude Code 2.1.314 with a
//! mock API and the same rules, and Wizard's answer matches what it did.

use std::path::Path;

use serde_json::json;

use super::*;

fn policy(mode: PermissionMode, allow: &[&str], ask: &[&str], deny: &[&str]) -> Policy {
    let root = Path::new("/proj");
    let parse = |rules: &[&str]| {
        rules
            .iter()
            .map(|r| Rule::parse(r, root).unwrap().from_source("test"))
            .collect()
    };
    Policy {
        mode,
        allow: parse(allow),
        ask: parse(ask),
        deny: parse(deny),
        cwd: root.to_path_buf(),
        claude_defaults: false,
        extra_dirs: Vec::new(),
    }
}

fn run(policy: &Policy, command: &str) -> Decision {
    policy.check(
        "execute",
        ToolAccess::Execute,
        &json!({ "command": command }),
    )
}

fn is_deny(d: &Decision) -> bool {
    matches!(d, Decision::Deny(_))
}

fn is_ask(d: &Decision) -> bool {
    matches!(d, Decision::Ask(_))
}

#[test]
fn modes_parse_in_every_spelling() {
    for text in ["acceptEdits", "accept-edits", "accept_edits", "ACCEPTEDITS"] {
        assert_eq!(
            text.parse::<PermissionMode>(),
            Ok(PermissionMode::AcceptEdits)
        );
    }
    assert_eq!("dontAsk".parse(), Ok(PermissionMode::DontAsk));
    assert_eq!(
        "bypassPermissions".parse(),
        Ok(PermissionMode::BypassPermissions)
    );
    assert!("yolo".parse::<PermissionMode>().is_err());
    assert_eq!(PermissionMode::DontAsk.as_str(), "dontAsk");
}

#[test]
fn no_rules_and_default_mode_changes_nothing() {
    let p = Policy::new("/proj".into());
    assert!(p.is_inert());
    for runs in ["rm -rf x", "sudo rm -rf /", "git reset --hard", "touch a"] {
        assert_eq!(run(&p, runs), Decision::Allow, "{runs}");
    }
    assert_eq!(
        p.check("write_file", ToolAccess::Edit, &json!({"path": "/etc/x"})),
        Decision::Allow
    );
}

/// The rule offered for a destructive command is that command, for this
/// session, and nothing wider.
#[test]
fn the_offer_for_a_destructive_command_is_the_command_itself() {
    let cwd = Path::new("/proj");
    let offered = offer(
        "execute",
        &json!({ "command": "rm -rf build && echo removed" }),
        cwd,
    )
    .unwrap();
    assert_eq!(offered.rules, ["Bash(rm -rf build)"]);
    assert_eq!(offered.scope, Scope::Session);
    assert_eq!(
        offered.label,
        "Yes, and don't ask again for rm -rf build commands during this session"
    );
    let mut p = named_default(&[]);
    assert!(is_ask(&run(&p, "rm -rf build && echo removed")));
    p.allow_rule(&offered.rules[0], "prompt");
    assert_eq!(run(&p, "rm -rf build && echo removed"), Decision::Allow);
    assert!(is_ask(&run(&p, "rm -rf build src")));
}

#[test]
fn deny_beats_allow() {
    // oracle: p_deny_beats_allow
    let p = policy(PermissionMode::Default, &["Bash"], &[], &["Bash(touch:*)"]);
    assert!(is_deny(&run(&p, "touch a && echo hi")));
}

#[test]
fn a_rule_names_the_subagent_it_is_about() {
    for rule in ["Agent(worker)", "Task(worker)"] {
        let policy = policy(PermissionMode::Default, &[], &[], &[rule]);
        for (name, denied) in [("worker", true), ("scout", false)] {
            let args = json!({"subagent": name, "task": "dig"});
            let decision = policy.check("spawn_subagent", ToolAccess::Execute, &args);
            assert_eq!(is_deny(&decision), denied, "{rule} {name}: {decision:?}");
        }
    }
}

#[test]
fn deny_beats_ask_and_ask_beats_allow() {
    // oracle: p_deny_beats_ask, p_ask_beats_allow
    let p = policy(PermissionMode::Default, &["Bash"], &["Bash(touch:*)"], &[]);
    assert!(is_ask(&run(&p, "touch a")));
    let p = policy(
        PermissionMode::Default,
        &[],
        &["Bash(touch:*)"],
        &["Bash(touch:*)"],
    );
    assert!(is_deny(&run(&p, "touch a")));
}

#[test]
fn ask_rules_still_ask_in_bypass_mode() {
    // oracle: p_bypass_ask
    let p = policy(
        PermissionMode::BypassPermissions,
        &[],
        &["Bash(touch:*)"],
        &[],
    );
    assert!(is_ask(&run(&p, "touch a")));
}

#[test]
fn deny_rules_still_deny_in_bypass_mode() {
    // oracle: p_bypass_deny
    let p = policy(
        PermissionMode::BypassPermissions,
        &[],
        &[],
        &["Bash(touch:*)"],
    );
    assert!(is_deny(&run(&p, "touch a")));
}

#[test]
fn a_deny_on_any_subcommand_denies_the_compound() {
    // oracle: p_compound_deny
    let p = policy(PermissionMode::BypassPermissions, &[], &[], &["Bash(rm:*)"]);
    assert!(is_deny(&run(&p, "touch zz.tmp && rm /nonexistent-x")));
}

#[test]
fn dont_ask_needs_an_allow_rule_for_each_subcommand() {
    // oracle: p_dontask_plain, p_dontask_allow, p_compound_allow
    let none = policy(PermissionMode::DontAsk, &[], &[], &[]);
    assert!(is_deny(&run(&none, "touch a")));
    let p = policy(PermissionMode::DontAsk, &["Bash(touch:*)"], &[], &[]);
    assert_eq!(run(&p, "touch a && touch b"), Decision::Allow);
    assert!(is_deny(&run(&p, "touch a && rm -rf x")));
    assert!(is_deny(&run(&p, "touch a && echo $(rm x)")));
    assert!(
        is_deny(&run(&p, "touch a &&")),
        "unparseable is never allowed"
    );
}

#[test]
fn dont_ask_lets_read_only_commands_ride_along() {
    // oracle: p_dontask_plain with `echo`, p_dontask_allow with `touch && echo`
    let none = policy(PermissionMode::DontAsk, &[], &[], &[]);
    assert_eq!(run(&none, "echo hi"), Decision::Allow);
    assert_eq!(run(&none, "ls | wc -l"), Decision::Allow);
    assert!(is_deny(&run(&none, "echo hi > out")));
    let p = policy(PermissionMode::DontAsk, &["Bash(touch:*)"], &[], &[]);
    assert_eq!(
        run(&p, "touch zz.tmp && echo hi-from-bash"),
        Decision::Allow
    );
}

#[test]
fn dont_ask_lets_read_only_tools_through() {
    let p = policy(PermissionMode::DontAsk, &[], &[], &[]);
    assert_eq!(
        p.check("read_file", ToolAccess::ReadOnly, &json!({"path": "a"})),
        Decision::Allow
    );
}

#[test]
fn accept_edits_allows_edits_and_asks_for_the_rest() {
    // oracle: p_acceptEdits_write, p_acceptEdits_bash
    let p = policy(PermissionMode::AcceptEdits, &[], &[], &[]);
    assert_eq!(
        p.check(
            "write_file",
            ToolAccess::Edit,
            &json!({"path": "a", "content": ""})
        ),
        Decision::Allow
    );
    assert!(is_ask(&run(&p, "git push")));
    let p = policy(PermissionMode::AcceptEdits, &["Bash(git push:*)"], &[], &[]);
    assert_eq!(run(&p, "git push"), Decision::Allow);
}

#[test]
fn plan_mode_is_read_only() {
    let p = policy(PermissionMode::Plan, &["Bash"], &[], &[]);
    assert!(
        is_deny(&run(&p, "touch a")),
        "even an allow rule cannot write in plan"
    );
    assert_eq!(
        p.check(
            "search_files",
            ToolAccess::ReadOnly,
            &json!({"pattern": "x"})
        ),
        Decision::Allow
    );
}

#[test]
fn exact_rule_does_not_cover_a_longer_command() {
    // oracle: p_allow_exact_nomatch
    let p = policy(PermissionMode::DontAsk, &["Bash(touch)"], &[], &[]);
    assert!(is_deny(&run(&p, "touch a")));
}

#[test]
fn read_deny_covers_the_path_and_edits_to_it() {
    // oracle: p_read_deny_glob, p_read_deny_other
    let p = policy(
        PermissionMode::BypassPermissions,
        &[],
        &[],
        &["Read(./secrets/**)"],
    );
    assert!(is_deny(&p.check(
        "read_file",
        ToolAccess::ReadOnly,
        &json!({"path": "secrets/a.txt"})
    )));
    assert_eq!(
        p.check(
            "read_file",
            ToolAccess::ReadOnly,
            &json!({"path": "src/a.txt"})
        ),
        Decision::Allow
    );
    assert!(is_deny(&p.check(
        "write_file",
        ToolAccess::Edit,
        &json!({"path": "secrets/a.txt", "content": ""})
    )));
}

#[test]
fn edit_deny_covers_every_editor() {
    // oracle: p_tool_alias_edit_covers_write was not denied for a bare
    // `deny: ["Edit"]` in the real binary because it removes the tool; the
    // call is refused either way.
    let p = policy(PermissionMode::BypassPermissions, &[], &[], &["Edit"]);
    for tool in ["write_file", "edit_file", "apply_patch"] {
        assert!(
            is_deny(&p.check(tool, ToolAccess::Edit, &json!({"path": "a"}))),
            "{tool}"
        );
    }
}

#[test]
fn mcp_rules_apply_to_namespaced_tools() {
    let p = policy(
        PermissionMode::Default,
        &[],
        &[],
        &["mcp__github__create_issue"],
    );
    assert!(is_deny(&p.check(
        "github__create_issue",
        ToolAccess::Execute,
        &json!({})
    )));
    assert_eq!(
        p.check("github__list_issues", ToolAccess::Execute, &json!({})),
        Decision::Allow
    );
}

#[test]
fn deny_message_names_the_command() {
    let p = policy(PermissionMode::Default, &[], &[], &["Bash"]);
    match run(&p, "ls") {
        Decision::Deny(msg) => assert_eq!(
            msg,
            "Permission to use Bash with command ls has been denied."
        ),
        other => panic!("{other:?}"),
    }
}

#[test]
fn summary_lists_rules_with_their_source() {
    let p = policy(
        PermissionMode::DontAsk,
        &["Bash(ls:*)"],
        &[],
        &["Read(.env)"],
    );
    let text = p.summary();
    assert!(text.contains("mode: dontAsk"));
    assert!(text.contains("deny:\n  Read(.env)  (test)"));
    assert!(text.contains("allow:\n  Bash(ls:*)  (test)"));
}

#[cfg(unix)]
#[test]
fn accept_edits_runs_file_commands_inside_the_project() {
    // oracle: acceptEdits ran touch, mkdir, mv, cp, rm and sed -i in the
    // project; touch /tmp/x, git commit and `cd d && touch q` asked.
    let p = policy(PermissionMode::AcceptEdits, &[], &[], &[]);
    for yes in [
        "touch a",
        "mkdir -p a/b && echo ok",
        "mkdir d && mv a d/",
        "cp a b; rm b",
        "sed -i s/a/b/ a",
        "rmdir d",
    ] {
        assert_eq!(run(&p, yes), Decision::Allow, "{yes}");
    }
    for no in [
        "touch /tmp/outside",
        "rm -rf ../elsewhere",
        "git commit -m x",
        "cd sub && touch q",
        "touch a && curl example.com",
        "touch $HOME/x",
        "touch a &&",
    ] {
        assert!(is_ask(&run(&p, no)), "{no}");
    }
}

#[cfg(unix)]
#[test]
fn accept_edits_asks_when_a_file_command_could_run_or_write_elsewhere() {
    let p = policy(PermissionMode::AcceptEdits, &[], &[], &[]);
    for yes in [
        "sed -i 's/a b/c/g' a",
        "sed -i.bak -e '/x/d' -e 's|x|y|2' a",
        "sed -n '1,3p' a",
        "rm *.o",
    ] {
        assert_eq!(run(&p, yes), Decision::Allow, "{yes}");
    }
    for no in [
        "sed -i '1e sh x.sh' a",
        "sed -i 's/.*/sh x.sh/e' a",
        "sed -i 's/a/b/w out' a",
        "sed -i 's/a/b/;e sh x.sh' a",
        "sed -i -f script.sed a",
        "sed -i 's/[/]/g;s/e;/x/p' a",
        "sed -i'../*' s/a/b/ a",
        "cp --target-directory=.. a",
        "cp -t.. a",
        "mv --suffix=x a b",
        "touch <(sh x.sh)",
    ] {
        assert!(is_ask(&run(&p, no)), "{no}");
    }
}

#[test]
fn accept_edits_asks_for_edits_outside_the_project() {
    // oracle: Write /tmp/outside-claude-write.txt asked, sub/new.txt ran
    let p = policy(PermissionMode::AcceptEdits, &[], &[], &[]);
    let write = |path: &str| {
        p.check(
            "write_file",
            ToolAccess::Edit,
            &json!({"path": path, "content": ""}),
        )
    };
    assert_eq!(write("sub/new.txt"), Decision::Allow);
    assert_eq!(write("/proj/a.txt"), Decision::Allow);
    assert!(is_ask(&write("/tmp/outside.txt")));
    assert!(is_ask(&write("../outside.txt")));
}

fn named_default(allow: &[&str]) -> Policy {
    Policy {
        claude_defaults: true,
        ..policy(PermissionMode::Default, allow, &[], &[])
    }
}

#[test]
fn a_named_default_mode_asks_before_writes_commands_and_the_web() {
    // oracle: --permission-mode default refused touch, curl, Write, Edit and
    // WebFetch; ls and Read ran.
    let p = named_default(&[]);
    assert!(!p.is_inert());
    assert!(is_ask(&run(&p, "touch a")));
    assert!(is_ask(&run(&p, "curl example.com")));
    assert_eq!(run(&p, "ls -la | wc -l"), Decision::Allow);
    assert!(is_ask(&p.check(
        "write_file",
        ToolAccess::Edit,
        &json!({"path": "a", "content": ""})
    )));
    assert!(is_ask(&p.check(
        "web_fetch",
        ToolAccess::Execute,
        &json!({"url": "https://example.com"})
    )));
    assert!(is_ask(&p.check(
        "github__list_issues",
        ToolAccess::Execute,
        &json!({})
    )));
    assert_eq!(
        p.check("read_file", ToolAccess::ReadOnly, &json!({"path": "a"})),
        Decision::Allow
    );
}

#[test]
fn a_named_default_mode_lets_bookkeeping_tools_through() {
    let p = named_default(&[]);
    for tool in [
        "todo",
        "interview",
        "spawn_subagent",
        "task_kill",
        "exit_plan",
    ] {
        assert_eq!(
            p.check(tool, ToolAccess::Execute, &json!({})),
            Decision::Allow,
            "{tool}"
        );
    }
}

#[test]
fn a_named_default_mode_honours_allow_rules() {
    let p = named_default(&[
        "Bash(git commit:*)",
        "Edit(src/**)",
        "WebFetch(domain:example.com)",
    ]);
    assert_eq!(run(&p, "git commit -m x"), Decision::Allow);
    assert!(is_ask(&run(&p, "git push")));
    assert_eq!(
        p.check(
            "write_file",
            ToolAccess::Edit,
            &json!({"path": "src/a.rs", "content": ""})
        ),
        Decision::Allow
    );
    assert_eq!(
        p.check(
            "web_fetch",
            ToolAccess::Execute,
            &json!({"url": "https://example.com/x"})
        ),
        Decision::Allow
    );
}

#[test]
fn the_alias_names_are_checked_like_wizards() {
    // The model calls `Bash` and `Write`, not `execute` and `write_file`.
    let p = policy(
        PermissionMode::DontAsk,
        &["Bash(ls:*)"],
        &[],
        &["Bash(rm:*)"],
    );
    let bash = |command: &str| p.check("Bash", ToolAccess::Execute, &json!({ "command": command }));
    assert_eq!(bash("ls -la"), Decision::Allow);
    assert!(is_deny(&bash("rm x")));
    assert!(is_deny(&bash("touch x")));
    let p = policy(PermissionMode::Default, &[], &[], &["Edit(secrets/**)"]);
    assert!(is_deny(&p.check(
        "Write",
        ToolAccess::Edit,
        &json!({"file_path": "secrets/a", "content": ""})
    )));
}

#[cfg(unix)]
#[test]
fn refusals_use_the_reference_words() {
    // oracle: the tool_result text of each refusal under --permission-mode default
    let p = named_default(&[]);
    assert_eq!(
        p.refusal("write_file", &json!({"path": "main.rs", "content": ""})),
        "Claude requested permissions to write to /proj/main.rs, but you haven't granted it yet."
    );
    assert_eq!(
        p.refusal("web_fetch", &json!({"url": "https://example.com"})),
        "Claude requested permissions to use WebFetch, but you haven't granted it yet."
    );
    assert_eq!(
        p.refusal("execute", &json!({"command": "curl example.com"})),
        "This command requires approval"
    );
    assert_eq!(
        p.refusal("execute", &json!({"command": "mkdir d && mv x d/"})),
        "This Bash command contains multiple operations. The following parts require approval: mkdir d, mv x d/"
    );
    assert_eq!(
        p.refusal("execute", &json!({"command": "touch x.txt"})),
        "touch in '/proj/x.txt' needs approval. The path is inside the working directories for this session ('/proj'), and Claude Code asks before a shell command creates, changes or removes files there."
    );
}

#[cfg(unix)]
#[test]
fn the_offer_names_a_rule_that_covers_what_was_asked() {
    let cwd = Path::new("/proj");
    let bash = |command: &str| offer("execute", &json!({ "command": command }), cwd);
    assert_eq!(
        bash("git commit -m x").unwrap().rules,
        ["Bash(git commit:*)"]
    );
    assert_eq!(
        bash("cargo test --lib").unwrap().rules,
        ["Bash(cargo test:*)"]
    );
    assert_eq!(bash("curl -s example.com").unwrap().rules, ["Bash(curl:*)"]);
    assert_eq!(
        bash("mkdir d && git add . && ls").unwrap().rules,
        ["Bash(mkdir:*)", "Bash(git add:*)"]
    );
    assert!(bash("echo 'oops").is_none());
    for exact in [
        "rm q",
        "/bin/rm q",
        "sudo rm zz",
        "sudo ls /root",
        "bash -c ls",
        "sh build.sh",
        "eval ls",
        "python -c 'import os'",
        "node -e 1",
        "ssh host uptime",
        "timeout 5 cargo test",
        "env FOO=1 make",
        "find . -exec touch {} ;",
    ] {
        let parts = if exact.ends_with(';') {
            "find . -exec touch {} \\;"
        } else {
            exact
        };
        let offered = bash(parts).unwrap_or_else(|| panic!("no offer for {exact}"));
        assert_eq!(offered.rules, [format!("Bash({parts})")], "{exact}");
    }
    assert!(
        bash("sudo rm *").is_none(),
        "a star would read as a pattern"
    );
    assert_eq!(bash("rm q").unwrap().scope, Scope::Session);
    let kept = bash("cargo test").unwrap();
    assert_eq!(kept.scope, Scope::Project);
    assert!(
        kept.label
            .ends_with("(saved in .claude/settings.local.json)"),
        "{}",
        kept.label
    );

    let fetch = offer("web_fetch", &json!({"url": "https://example.com/a?b"}), cwd).unwrap();
    assert_eq!(fetch.rules, ["WebFetch(domain:example.com)"]);
    let edit = offer("edit_file", &json!({"path": "a"}), cwd).unwrap();
    assert!(edit.rules.is_empty());
    assert_eq!(edit.scope, Scope::Session);
    assert_eq!(
        offer("github__create_issue", &json!({}), cwd)
            .unwrap()
            .rules,
        ["mcp__github__create_issue"]
    );
}

/// Git's own options before the subcommand are no reason to offer all of git.
#[test]
fn an_offer_finds_the_subcommand_behind_git_options() {
    for (command, rule) in [
        ("git -C sub commit -m x", "Bash(git -C sub commit:*)"),
        (
            "git --no-pager -c user.name=a commit -m x",
            "Bash(git --no-pager -c user.name=a commit:*)",
        ),
        (
            "git --exec-path=/x commit -m x",
            "Bash(git --exec-path=/x commit -m x)",
        ),
        ("docker -H host run img", "Bash(docker -H host run img)"),
    ] {
        let mut p = named_default(&[]);
        let offered = offer("execute", &json!({ "command": command }), &p.cwd).unwrap();
        assert_eq!(offered.rules, [rule]);
        p.allow_rule(&offered.rules[0], "prompt");
        assert_eq!(run(&p, command), Decision::Allow, "{command}");
        assert!(is_ask(&run(&p, "git -C sub push")), "{command}");
    }
}

#[test]
fn an_offered_rule_then_allows_the_command() {
    let mut p = named_default(&[]);
    assert!(is_ask(&run(&p, "git commit -m x")));
    let offered = offer("execute", &json!({"command": "git commit -m x"}), &p.cwd).unwrap();
    for rule in &offered.rules {
        p.allow_rule(rule, "prompt");
    }
    assert_eq!(run(&p, "git commit -m y"), Decision::Allow);
    assert!(is_ask(&run(&p, "git push")));
}

#[test]
fn rejection_wording_matches_the_reference() {
    assert!(rejection(None).starts_with("The user doesn't want to proceed with this tool use."));
    assert!(rejection(None).ends_with("wait for the user to tell you how to proceed."));
    assert!(rejection(Some("use rg")).ends_with("the user said:\nuse rg"));
}

#[test]
fn a_refusal_reads_back_as_denied() {
    assert_eq!(denial(&rejection(None)).as_deref(), Some("denied"));
    assert_eq!(
        denial(&rejection(Some("use rg"))).as_deref(),
        Some("denied: use rg")
    );
    assert_eq!(
        denial("Permission to use Bash with command rm -rf / has been denied.").as_deref(),
        Some("denied")
    );
    assert_eq!(denial("error: exit code 1"), None);
}

#[test]
fn plan_mode_runs_read_only_command_lines() {
    // oracle: `ls` ran under --permission-mode plan; `touch zz` did not
    assert!(is_read_only_command("ls -la | wc -l"));
    assert!(is_read_only_command("pwd && ls"));
    assert!(!is_read_only_command("touch zz"));
    assert!(!is_read_only_command("ls > out"));
    assert!(!is_read_only_command("ls &&"));
    assert!(!is_read_only_command(""));
}

#[test]
fn the_summary_says_when_the_mode_asks() {
    assert!(
        named_default(&[])
            .summary()
            .contains("asks before file edits")
    );
    assert!(
        !policy(PermissionMode::Default, &[], &[], &[])
            .summary()
            .contains("asks before")
    );
}

fn claude_file_settings() -> crate::claude::settings::ClaudeSettings {
    let mut settings = crate::claude::settings::ClaudeSettings::default();
    let root = Path::new("/proj");
    settings.deny = vec![
        Rule::parse("Bash(rm:*)", root)
            .unwrap()
            .from_source("project settings (.claude/settings.json)"),
    ];
    settings.default_mode = Some(PermissionMode::DontAsk);
    settings
}

#[test]
fn nothing_is_checked_unless_permissions_were_asked_for() {
    let config = crate::config::Config::default();
    let policy = build(&config, &claude_file_settings(), Path::new("/proj"));
    assert!(policy.is_inert());
    assert_eq!(run(&policy, "rm -rf build"), Decision::Allow);
    assert_eq!(
        policy.check("write_file", ToolAccess::Edit, &json!({"path": "/proj/a"})),
        Decision::Allow
    );
}

#[test]
fn a_flag_a_wizard_config_or_a_wizard_settings_file_turns_them_on() {
    let root = Path::new("/proj");
    let mut config = crate::config::Config::default();
    config.run_permissions.deny = vec!["Bash(rm:*)".to_string()];
    let policy = build(
        &config,
        &crate::claude::settings::ClaudeSettings::default(),
        root,
    );
    assert!(is_deny(&run(&policy, "rm -rf build")));

    let mut config = crate::config::Config::default();
    config.permissions.mode = Some(PermissionMode::DontAsk);
    let policy = build(
        &config,
        &crate::claude::settings::ClaudeSettings::default(),
        root,
    );
    assert!(is_deny(&run(&policy, "cargo build")));

    let mut settings = claude_file_settings();
    settings.permissions_opt_in = true;
    let policy = build(&crate::config::Config::default(), &settings, root);
    assert!(is_deny(&run(&policy, "rm -rf build")));
}

fn settings_with_policy(json: serde_json::Value) -> crate::claude::settings::ClaudeSettings {
    let mut settings = crate::claude::settings::ClaudeSettings::default();
    crate::claude::policy::merge(&mut settings.policy, &json, false, true);
    settings
}

#[test]
fn an_enabled_sandbox_turns_its_paths_into_deny_rules_and_nothing_else() {
    let root = Path::new("/proj");
    let settings = settings_with_policy(json!({"sandbox": {"enabled": true,
        "filesystem": {"denyRead": ["~/.ssh", "/etc/shadow"], "denyWrite": ["secrets"]},
        "network": {"deniedDomains": ["evil.test"]}}}));
    let policy = build(&crate::config::Config::default(), &settings, root);
    for path in ["~/.ssh/id_rsa", "/etc/shadow"] {
        assert!(
            is_deny(&policy.check("read_file", ToolAccess::ReadOnly, &json!({"path": path}))),
            "{path}"
        );
    }
    assert!(is_deny(&policy.check(
        "write_file",
        ToolAccess::Edit,
        &json!({"path": "/proj/secrets/k"})
    )));
    assert!(is_deny(&policy.check(
        "web_fetch",
        ToolAccess::ReadOnly,
        &json!({"url": "https://evil.test/x"})
    )));
    assert_eq!(run(&policy, "cargo build"), Decision::Allow);
    assert_eq!(
        policy.check("write_file", ToolAccess::Edit, &json!({"path": "/proj/a"})),
        Decision::Allow
    );

    let off = settings_with_policy(json!({"sandbox": {"filesystem": {"denyRead": ["~/.ssh"]}}}));
    assert!(build(&crate::config::Config::default(), &off, root).is_inert());
}

#[test]
fn additional_directories_widen_accept_edits() {
    let root = Path::new("/proj");
    let mut config = crate::config::Config::default();
    config.run_permissions.mode = Some(PermissionMode::AcceptEdits);
    let outside = json!({"path": "/data/out.txt"});
    let before = build(
        &config,
        &crate::claude::settings::ClaudeSettings::default(),
        root,
    );
    assert!(matches!(
        before.check("write_file", ToolAccess::Edit, &outside),
        Decision::Ask(_)
    ));
    let settings =
        settings_with_policy(json!({"permissions": {"additionalDirectories": ["/data"]}}));
    let widened = build(&config, &settings, root);
    assert_eq!(
        widened.check("write_file", ToolAccess::Edit, &outside),
        Decision::Allow
    );
    assert!(matches!(
        widened.check("write_file", ToolAccess::Edit, &json!({"path": "/etc/x"})),
        Decision::Ask(_)
    ));
    config.run_add_dirs = vec!["/more".into()];
    let flagged = build(
        &config,
        &crate::claude::settings::ClaudeSettings::default(),
        root,
    );
    assert_eq!(
        flagged.check("write_file", ToolAccess::Edit, &json!({"path": "/more/a"})),
        Decision::Allow
    );
}

#[test]
fn disable_bypass_downgrades_a_named_bypass_to_default() {
    let root = Path::new("/proj");
    let mut config = crate::config::Config::default();
    config.run_permissions.mode = Some(PermissionMode::BypassPermissions);
    let settings =
        settings_with_policy(json!({"permissions": {"disableBypassPermissionsMode": "disable"}}));
    let policy = build(&config, &settings, root);
    assert_eq!(policy.mode, PermissionMode::Default);
    assert!(matches!(
        policy.check("write_file", ToolAccess::Edit, &json!({"path": "/proj/a"})),
        Decision::Ask(_)
    ));
    let free = build(
        &config,
        &crate::claude::settings::ClaudeSettings::default(),
        root,
    );
    assert_eq!(free.mode, PermissionMode::BypassPermissions);
}

#[test]
fn managed_only_rules_ignore_allowed_tools() {
    let root = Path::new("/proj");
    let mut config = crate::config::Config::default();
    config.run_permissions.mode = Some(PermissionMode::DontAsk);
    config.run_permissions.allow = vec!["Bash(cargo build:*)".to_string()];
    let allowed = build(
        &config,
        &crate::claude::settings::ClaudeSettings::default(),
        root,
    );
    assert_eq!(run(&allowed, "cargo build"), Decision::Allow);
    let mut managed = crate::claude::settings::ClaudeSettings::default();
    managed.policy.managed_permissions_only = true;
    let narrowed = build(&config, &managed, root);
    assert!(is_deny(&run(&narrowed, "cargo build")));
}

fn edit(policy: &Policy, path: &str) -> Decision {
    policy.check("write_file", ToolAccess::Edit, &json!({ "path": path }))
}

#[test]
fn auto_judges_what_default_would_ask_about_and_nothing_else() {
    let auto = policy(PermissionMode::Auto, &["Bash(cargo test:*)"], &[], &[]);
    assert!(!auto.is_inert(), "auto is a mode someone asked for");
    assert!(matches!(run(&auto, "make clean"), Decision::Judge(_)));
    assert!(matches!(edit(&auto, "src/a.rs"), Decision::Judge(_)));
    let read = auto.check(
        "read_file",
        ToolAccess::ReadOnly,
        &json!({ "path": "src/a.rs" }),
    );
    assert_eq!(
        read,
        Decision::Allow,
        "a read-only tool never reaches the judge"
    );
    assert_eq!(run(&auto, "ls -la"), Decision::Allow);
    assert_eq!(run(&auto, "git status && ls"), Decision::Allow);
    assert_eq!(
        run(&auto, "cargo test --all"),
        Decision::Allow,
        "an allow rule covers it"
    );
    assert_eq!(
        auto.check("todo", ToolAccess::Execute, &json!({})),
        Decision::Allow,
        "the to-do list never asks in Claude Code either"
    );
}

#[test]
fn auto_keeps_deny_and_ask_rules_ahead_of_the_judge() {
    let auto = policy(
        PermissionMode::Auto,
        &[],
        &["Bash(git push:*)"],
        &["Bash(curl:*)"],
    );
    assert!(is_deny(&run(&auto, "curl example.com")));
    assert!(matches!(
        run(&auto, "git push origin main"),
        Decision::Ask(_)
    ));
    assert!(matches!(run(&auto, "touch x"), Decision::Judge(_)));
}

#[test]
fn naming_auto_turns_on_the_policy_and_claude_s_refusal_text() {
    let root = Path::new("/proj");
    let mut config = crate::config::Config::default();
    config.run_permissions.mode = Some(PermissionMode::Auto);
    let built = build(
        &config,
        &crate::claude::settings::ClaudeSettings::default(),
        root,
    );
    assert_eq!(built.mode, PermissionMode::Auto);
    assert!(built.claude_defaults);
    assert!(!built.is_inert());
    assert!(built.summary().contains("model call judges"));
    let unnamed = build(
        &crate::config::Config::default(),
        &crate::claude::settings::ClaudeSettings::default(),
        root,
    );
    assert!(unnamed.is_inert(), "without the opt-in nothing is checked");
}

#[test]
fn the_named_mode_says_what_an_unmatched_call_gets() {
    let mut rules = Policy::new(PathBuf::from("/p"));
    assert_eq!(rules.reported_mode(), PermissionMode::BypassPermissions);
    rules.allow_rule("Bash(ls)", "test");
    assert_eq!(rules.reported_mode(), PermissionMode::BypassPermissions);
    rules.claude_defaults = true;
    assert_eq!(rules.reported_mode(), PermissionMode::Default);
    assert!(rules.asks_first());
}

#[cfg(unix)]
#[test]
fn a_deny_rule_sees_what_find_a_function_and_a_fed_shell_run() {
    let p = policy(PermissionMode::BypassPermissions, &[], &[], &["Bash(rm:*)"]);
    let denied = |command: &str| matches!(run(&p, command), Decision::Deny(_));
    for command in [
        "find . -name x -exec rm {} +",
        "find . -exec rm -f {} \\;",
        "find . -execdir rm {} +",
        "find . -ok rm {} \\;",
        "find . -okdir /bin/rm {} \\;",
        "find . -exec echo {} \\; -exec rm {} \\;",
        "find . -exec sh -c 'rm \"$1\"' _ {} \\;",
        "f(){ rm x; }; f",
        "f () { rm x; }; f",
        "f(){rm x;}; f",
        "function f { rm x; }; f",
        "bash <<< 'rm x'",
        "sh<<<\"rm x\"",
        "bash -s <<< 'echo a; rm x'",
        "bash <<EOF\nrm x\nEOF",
        "bash <<-'EOF'\n\trm x\nEOF",
        "bash<<EOF\nrm x\nEOF",
    ] {
        assert!(denied(command), "{command}");
    }
    for command in [
        "echo \"find -exec rm\"",
        "find . -name rm",
        "find . -exec echo rm {} +",
        "grep -e '-exec' rm",
        "cat <<< 'rm x'",
        "echo 'f(){ rm x; }'",
    ] {
        assert!(!denied(command), "{command}");
    }
    let asks = policy(PermissionMode::BypassPermissions, &[], &["Bash(rm:*)"], &[]);
    for command in ["find . -exec rm {} +", "f(){ rm x; }; f", "bash <<< 'rm x'"] {
        assert!(matches!(run(&asks, command), Decision::Ask(_)), "{command}");
    }
}

#[cfg(unix)]
#[test]
fn a_redirection_is_held_to_the_rules_for_writing() {
    let dir = tempfile::tempdir().unwrap();
    let mut policy = Policy::new(dir.path().join("project"));
    std::fs::create_dir(&policy.cwd).unwrap();
    policy.mode = PermissionMode::AcceptEdits;
    policy.allow_rule("Bash(echo:*)", "test");
    let run = |policy: &Policy, command: &str| {
        policy.check(
            "execute",
            ToolAccess::Execute,
            &serde_json::json!({ "command": command }),
        )
    };
    for runs in [
        "echo hi",
        "echo hi > out.txt",
        "echo hi >> 'a b.txt' 2>&1",
        "echo hi >| out.txt",
        "echo hi &> out.txt",
        "echo hi > /dev/null 2>/dev/stderr",
        "echo '> ../x' \\> ../x",
        "echo hi < ../in.txt",
    ] {
        assert_eq!(run(&policy, runs), Decision::Allow, "{runs}");
    }
    for asks in [
        "echo hi > ../out.txt",
        "echo hi >> .git/hooks/post-commit",
        "echo hi >| ../x",
        "echo hi &>> ../x",
        "echo hi >& ../x",
        "echo hi 2> ../x",
        "echo hi <> ../x",
        "echo hi > $OUT",
        "echo \"$(echo '\"')\" > ../x",
        "echo $(echo a > ../x)",
        "cd .. && echo hi > x",
        "> x",
    ] {
        assert!(matches!(run(&policy, asks), Decision::Ask(_)), "{asks}");
    }
    policy
        .deny
        .push(Rule::parse("Edit(secret)", &policy.cwd).unwrap());
    assert!(matches!(run(&policy, "echo a > secret"), Decision::Deny(_)));

    // A hook's `allow` may answer what the mode asks, not what an ask rule does.
    let mut held = policy.clone();
    held.mode = PermissionMode::Default;
    held.ask
        .push(Rule::parse("Edit(held)", &policy.cwd).unwrap());
    let names = |file: &str| {
        let command = format!("echo a > {file}");
        held.ask_rule_matches("execute", &serde_json::json!({ "command": command }))
    };
    assert!(names("held"));
    assert!(!names("other"));

    for rule in ["Bash", "Bash(echo hi > ../*)"] {
        let mut wide = policy.clone();
        wide.allow_rule(rule, "test");
        assert_eq!(
            run(&wide, "echo hi > ../out.txt"),
            Decision::Allow,
            "{rule}"
        );
    }
}

#[test]
fn a_deny_sees_through_flock_chrt_and_trap() {
    let policy_rule = Rule::parse("Bash(rm:*)", std::path::Path::new("/p")).unwrap();
    for command in [
        "flock f rm x",
        "flock -w 5 f rm x",
        "flock f -c 'rm x'",
        "chrt -o 0 rm x",
        "trap \"rm x\" EXIT",
        "trap -- 'cd /; rm x' INT",
    ] {
        assert!(policy_rule.matches_command(command, true), "{command}");
    }
}

#[test]
fn test_with_a_variable_to_look_up_is_not_read_only() {
    for reads in ["test -f x", "test 'a b' = c && echo yes"] {
        for part in shell::split(reads).commands {
            assert!(shell::is_read_only(&part), "{part}");
        }
    }
    for runs in [
        "test -v 'a[$(rm x)]'",
        "test -R x",
        "test $FLAG 'a[$(rm x)]'",
    ] {
        assert!(!shell::is_read_only(runs), "{runs}");
    }
}
