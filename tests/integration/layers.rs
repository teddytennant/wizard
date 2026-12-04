//! The module layering written at the top of `src/lib.rs`, held by a source
//! scan: a lower layer may not name a higher one.
//!
//! The scan reads each file's production code (comments and the trailing
//! `#[cfg(test)] mod` are skipped) for `crate::<module>` paths. `KNOWN` is
//! the debt from before the rule existed. A new upward import fails the test;
//! fixing an old one fails it too, until its line is deleted, so the list only
//! shrinks.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Lowest first. Modules on the same rung may use each other.
const LAYERS: &[&[&str]] = &[
    &["platform"],
    &["config"],
    &["llm"],
    &["tools"],
    &["agent", "ext", "services"],
    &["tui", "headless", "cli", "commands", "claude"],
];

/// (file under `src/`, higher module it names).
const KNOWN: &[(&str, &str)] = &[
    ("agent/advisor/mod.rs", "claude"),
    ("agent/dispatch.rs", "commands"),
    ("agent/gates.rs", "cli"),
    ("agent/instructions.rs", "claude"),
    ("agent/memory.rs", "commands"),
    ("agent/mod.rs", "claude"),
    ("agent/session.rs", "claude"),
    ("agent/session_registry.rs", "claude"),
    ("agent/skills/mod.rs", "claude"),
    ("agent/subagent.rs", "claude"),
    ("agent/turing.rs", "commands"),
    ("config/claude.rs", "agent"),
    ("config/claude.rs", "claude"),
    ("config/claude.rs", "ext"),
    ("config/claude_env.rs", "claude"),
    ("config/claude_policy.rs", "ext"),
    ("config/defaults.rs", "ext"),
    ("config/mod.rs", "agent"),
    ("config/mod.rs", "cli"),
    ("config/mod.rs", "ext"),
    ("config/mod.rs", "llm"),
    ("config/mod.rs", "tools"),
    ("config/providers.rs", "llm"),
    ("ext/evolve/history.rs", "cli"),
    ("ext/evolve/mod.rs", "cli"),
    ("ext/harness.rs", "cli"),
    ("ext/hooks/engine.rs", "claude"),
    ("ext/hooks/mod.rs", "claude"),
    ("ext/kernel/ctx.rs", "commands"),
    ("ext/kernel/host_api.rs", "commands"),
    ("ext/kernel/mod.rs", "commands"),
    ("ext/pi/ext.rs", "commands"),
    ("ext/pi/layout.rs", "commands"),
    ("ext/plugins/inventory.rs", "cli"),
    ("ext/registry.rs", "cli"),
    ("llm/fusion.rs", "agent"),
    ("llm/providers/anthropic.rs", "ext"),
    ("llm/providers/chatgpt/mod.rs", "ext"),
    ("llm/providers/claude_code/mod.rs", "agent"),
    ("llm/providers/claude_code/mod.rs", "claude"),
    ("llm/providers/claude_code/mod.rs", "ext"),
    ("llm/providers/cloudflare.rs", "ext"),
    ("llm/providers/cursor/mod.rs", "ext"),
    ("llm/providers/llamacpp/mod.rs", "ext"),
    ("llm/providers/ollama.rs", "ext"),
    ("llm/providers/openai/mod.rs", "ext"),
    ("llm/providers/tool_bridge.rs", "services"),
    ("llm/providers/xai.rs", "ext"),
    ("llm/registry.rs", "ext"),
    ("llm/server.rs", "ext"),
    ("platform/credentials.rs", "config"),
    ("platform/desktop_app.rs", "config"),
    ("platform/git.rs", "ext"),
    ("platform/logging.rs", "config"),
    ("platform/paths.rs", "config"),
    ("platform/trust.rs", "claude"),
    ("platform/trust.rs", "config"),
    ("platform/update.rs", "config"),
    ("platform/update.rs", "llm"),
    ("services/acp/command.rs", "commands"),
    ("services/acp/command.rs", "tui"),
    ("services/acp/mod.rs", "commands"),
    ("services/acp/mod.rs", "tui"),
    ("services/fleet/mod.rs", "cli"),
    ("services/gateway/command.rs", "commands"),
    ("services/gateway/mod.rs", "cli"),
    ("services/gateway/mod.rs", "commands"),
    ("services/mesh/cli.rs", "cli"),
    ("services/mesh/cli.rs", "tui"),
    ("services/mesh/node.rs", "tui"),
    ("services/mesh/plugin.rs", "tui"),
    ("services/mesh/tee.rs", "tui"),
    ("services/schedule.rs", "cli"),
    ("services/sync.rs", "cli"),
    ("tools/advisor.rs", "agent"),
    ("tools/artifact.rs", "claude"),
    ("tools/code.rs", "agent"),
    ("tools/code.rs", "ext"),
    ("tools/command.rs", "agent"),
    ("tools/command.rs", "commands"),
    ("tools/compat/board.rs", "agent"),
    ("tools/compat/cron.rs", "services"),
    ("tools/compat/delivery.rs", "agent"),
    ("tools/compat/mod.rs", "agent"),
    ("tools/compat/monitor.rs", "agent"),
    ("tools/compat/session.rs", "agent"),
    ("tools/compat/skill.rs", "agent"),
    ("tools/computer/command.rs", "cli"),
    ("tools/evolve.rs", "ext"),
    ("tools/interview.rs", "agent"),
    ("tools/lua.rs", "agent"),
    ("tools/lua.rs", "ext"),
    ("tools/manual.rs", "agent"),
    ("tools/memory.rs", "agent"),
    ("tools/mod.rs", "agent"),
    ("tools/mod.rs", "commands"),
    ("tools/plan.rs", "agent"),
    ("tools/registry.rs", "claude"),
    ("tools/registry.rs", "ext"),
    ("tools/shell.rs", "agent"),
    ("tools/subagent_tasks.rs", "agent"),
    ("tools/tasks.rs", "agent"),
    ("tools/todo.rs", "agent"),
    ("tools/trigger.rs", "services"),
    ("tools/turing.rs", "agent"),
    ("tools/turing.rs", "commands"),
    ("tools/web.rs", "ext"),
    ("tools/workflow.rs", "agent"),
    ("tools/workflow.rs", "ext"),
];

fn rung(module: &str) -> Option<usize> {
    LAYERS.iter().position(|rung| rung.contains(&module))
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

fn is_test_file(rel: &str) -> bool {
    rel.contains("/tests/")
        || rel.ends_with("/tests.rs")
        || rel.ends_with("_tests.rs")
        || rel.contains("/fixtures/")
}

/// The modules a file's production code names through `crate::<module>`.
fn named_modules(source: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let lines: Vec<&str> = source.lines().collect();
    for (index, line) in lines.iter().enumerate() {
        // The unit tests sit in a `#[cfg(test)] mod` at the bottom of the file.
        if *line == "#[cfg(test)]"
            && lines
                .get(index + 1)
                .is_some_and(|next| next.starts_with("mod ") || next.starts_with("pub(crate) mod "))
        {
            break;
        }
        if line.trim_start().starts_with("//") {
            continue;
        }
        for part in line.split("crate::").skip(1) {
            let name: String = part
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            found.insert(name);
        }
    }
    found
}

#[test]
fn a_lower_layer_does_not_name_a_higher_one() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_files(&src, &mut files);

    let mut found = BTreeSet::new();
    for path in files {
        let rel = path
            .strip_prefix(&src)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let from = rel.split(['/', '.']).next().unwrap();
        let Some(from_rung) = rung(from) else {
            continue;
        };
        if is_test_file(&rel) {
            continue;
        }
        for to in named_modules(&std::fs::read_to_string(&path).unwrap()) {
            if rung(&to).is_some_and(|to_rung| to_rung > from_rung) {
                found.insert((rel.clone(), to));
            }
        }
    }

    let known: BTreeSet<(String, String)> = KNOWN
        .iter()
        .map(|(file, to)| (file.to_string(), to.to_string()))
        .collect();
    let new: Vec<_> = found.difference(&known).collect();
    let fixed: Vec<_> = known.difference(&found).collect();
    assert!(
        new.is_empty(),
        "upward imports (lower layer names a higher one; pass the value in or move the type down): {new:#?}"
    );
    assert!(
        fixed.is_empty(),
        "no longer imported upward, delete from KNOWN: {fixed:#?}"
    );
}

#[test]
fn every_top_level_module_has_a_layer() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    for entry in std::fs::read_dir(&src).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        if matches!(name.as_str(), "lib" | "main") {
            continue;
        }
        assert!(
            rung(&name).is_some(),
            "src/{name} is in no layer; add it to LAYERS"
        );
    }
}
