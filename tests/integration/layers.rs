//! The module layering written at the top of `src/lib.rs`, held by a source
//! scan: a lower layer may not name a higher one.
//!
//! The scan reads each file's production code (comments and the trailing
//! `#[cfg(test)] mod` are skipped) for `crate::<module>` paths. `KNOWN` lists
//! the upward imports that stay, each with its reason. A new one fails the
//! test; fixing an old one fails it too, until its line is deleted.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Lowest first. Modules on the same rung may use each other.
const LAYERS: &[&[&str]] = &[
    &["platform"],
    &["config", "llm"],
    &[
        "tools", "agent", "ext", "claude", "cli", "commands", "services",
    ],
    &["tui", "headless"],
];

/// (file under `src/`, higher module it names), each with the reason it stays.
const KNOWN: &[(&str, &str)] = &[
    // Slash commands and `wizard doctor` touch the terminal UI they run in:
    // the voice recorder, the composer's event channel, the colour depth.
    ("commands/cloud.rs", "tui"),
    ("commands/doctor.rs", "tui"),
    ("commands/surface.rs", "tui"),
    // `Config::save` tells the hook engine the config changed. The engine is
    // process-wide state `ext` owns; no caller of `save` holds a handle on it.
    ("config/defaults.rs", "ext"),
    ("config/mod.rs", "ext"),
    // A provider kind resolves through the plugin kernel, which loads the
    // built-in providers on first lookup, so the registry has to ask for it.
    ("llm/registry.rs", "ext"),
    ("llm/server.rs", "ext"),
    // The ACP `/skin` and `/diff` commands are the TUI's own, answered over ACP.
    ("services/acp/command.rs", "tui"),
    ("services/acp/mod.rs", "tui"),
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
