//! The one line under the hat. On the first launch after an update it says what is new in
//! that release; otherwise it names the last session in this directory, if there is one.

use std::path::Path;

use agent_core::SessionInfo;

/// The changelog this build came from. A release's headline is an HTML comment under its
/// heading, `<!-- headline: ... -->`, so GitHub does not show it.
const CHANGELOG: &str = include_str!("../../../../docs/CHANGELOG.md");

/// The headline of `version`'s section in `changelog`, if it has one.
pub fn headline<'a>(changelog: &'a str, version: &str) -> Option<&'a str> {
    let head = format!("## [{version}]");
    let mut lines = changelog.lines().skip_while(|l| !l.starts_with(&head));
    lines.next()?;
    lines
        .take_while(|l| !l.starts_with("## ["))
        .find_map(|l| l.trim().strip_prefix("<!-- headline:")?.strip_suffix("-->"))
        .map(str::trim)
        .filter(|h| !h.is_empty())
}

/// `2026.12.7` as numbers, so `2026.12.10` comes after `2026.12.9`.
fn parts(v: &str) -> Option<Vec<u64>> {
    v.trim().split('.').map(|p| p.parse().ok()).collect()
}

/// What is new in `version`, once. The version is recorded in `state` when it is newer than
/// the one recorded there. The very first launch only records it: nothing changed for that
/// person. Nothing is said for a release without a headline.
pub fn once(state: &Path, version: &str) -> Option<String> {
    once_from(state, version, CHANGELOG)
}

fn once_from(state: &Path, version: &str, changelog: &str) -> Option<String> {
    let now = parts(version)?;
    let file = state.join("seen-version");
    let seen = std::fs::read_to_string(&file).ok().and_then(|s| parts(&s));
    if seen.as_ref().is_some_and(|s| *s >= now) {
        return None;
    }
    let _ = std::fs::create_dir_all(state);
    let _ = std::fs::write(&file, version.trim());
    seen?;
    // a build cut ahead of its changelog section is what Unreleased describes
    let own = format!("## [{}]", version.trim());
    let h = if changelog.lines().any(|l| l.starts_with(&own)) {
        headline(changelog, version.trim())
    } else {
        headline(changelog, "Unreleased")
    }?;
    Some(format!("new in {} · {h}", version.trim()))
}

/// The newest other session in `cwd` with a title, as `last here 2h ago · "title" · /resume`.
pub fn last_here(sessions: &[SessionInfo], cwd: &Path, current: &str, now: i64) -> Option<String> {
    let cwd = cwd.to_string_lossy();
    let s = sessions
        .iter()
        .filter(|s| s.cwd == cwd && s.id != current && !s.title.trim().is_empty())
        .max_by_key(|s| s.updated)?;
    let title: String = s.title.split_whitespace().collect::<Vec<_>>().join(" ");
    let title = if title.chars().count() > 40 {
        format!("{}…", title.chars().take(39).collect::<String>().trim_end())
    } else {
        title
    };
    let when = match s.updated {
        0 => String::new(),
        t => format!("{} · ", ago(now - t)),
    };
    Some(format!("last here {when}\"{title}\" · /resume"))
}

fn ago(secs: i64) -> String {
    match secs.max(0) {
        s if s < 60 => "just now".into(),
        s if s < 3_600 => format!("{}m ago", s / 60),
        s if s < 86_400 => format!("{}h ago", s / 3_600),
        s => format!("{}d ago", s / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "# Changelog\n\n## [Unreleased]\n\n<!-- headline: soon -->\n\n\
        ## [2026.12.20] - 2026-12-20\n\n### Fixed\n\n- z\n\n\
        ## [2026.12.7] - 2026-12-07\n\n<!-- headline: /provider is one list now -->\n\n### Added\n\n- x\n\n\
        ## [2026.12.2] - 2026-12-02\n\n### Added\n\n- y\n<!-- headline: not this one's -->\n\n\
        ## [2026.11.27] - 2026-11-27\n\n<!-- headline: it -->\n";

    fn session(id: &str, cwd: &str, title: &str, updated: i64) -> SessionInfo {
        SessionInfo {
            id: id.into(),
            title: title.into(),
            cwd: cwd.into(),
            updated,
        }
    }

    #[test]
    fn a_headline_belongs_to_its_own_section() {
        assert_eq!(
            headline(LOG, "2026.12.7"),
            Some("/provider is one list now")
        );
        assert_eq!(headline(LOG, "2026.12.2"), Some("not this one's"));
        assert_eq!(headline(LOG, "2026.11.27"), Some("it"));
        assert_eq!(headline(LOG, "2026.12.1"), None);
        // the prefix of a longer version is not that version
        assert_eq!(headline(LOG, "2026.12"), None);
    }

    #[test]
    fn the_changelog_this_build_came_from_parses() {
        // a headline, where one is written, is a line of text with no comment markers left
        for v in ["Unreleased", "2026.12.2"] {
            if let Some(h) = headline(CHANGELOG, v) {
                assert!(!h.contains("-->") && !h.contains('\n'), "{h}");
            }
        }
    }

    #[test]
    fn news_is_said_once_and_never_on_a_first_launch() {
        let dir = std::env::temp_dir().join(format!("wizard-news-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(once_from(&dir, "2026.12.2", LOG), None, "first launch ever");
        assert_eq!(
            once_from(&dir, "2026.12.7", LOG).as_deref(),
            Some("new in 2026.12.7 · /provider is one list now")
        );
        assert_eq!(once_from(&dir, "2026.12.7", LOG), None, "second launch");
        assert_eq!(once_from(&dir, "2026.12.2", LOG), None, "a downgrade");
        assert_eq!(
            std::fs::read_to_string(dir.join("seen-version")).unwrap(),
            "2026.12.7"
        );
        // a build ahead of the changelog gets Unreleased's headline
        assert_eq!(
            once_from(&dir, "2026.12.10", LOG).as_deref(),
            Some("new in 2026.12.10 · soon")
        );
        // a release with a section but no headline says nothing, and is still seen
        assert_eq!(once_from(&dir, "2026.12.20", LOG), None);
        assert_eq!(
            std::fs::read_to_string(dir.join("seen-version")).unwrap(),
            "2026.12.20"
        );
        assert_eq!(once_from(&dir, "dev", LOG), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn last_here_is_the_newest_other_session_in_this_directory() {
        let now = 1_000_000;
        let s = [
            session("a", "/p", "fix proxy usage", now - 7_200),
            session("b", "/q", "elsewhere", now - 10),
            session("c", "/p", "older", now - 90_000),
            session("cur", "/p", "this one", now),
            session("d", "/p", "  ", now - 5),
        ];
        assert_eq!(
            last_here(&s, Path::new("/p"), "cur", now).as_deref(),
            Some("last here 2h ago · \"fix proxy usage\" · /resume")
        );
        assert_eq!(last_here(&s, Path::new("/new"), "cur", now), None);
        let long = [session("a", "/p", &"word ".repeat(20), 0)];
        let line = last_here(&long, Path::new("/p"), "", now).unwrap();
        assert!(line.starts_with("last here \"word word"), "{line}");
        assert!(line.contains("…\" · /resume"), "{line}");
    }

    #[test]
    fn ago_reads_like_a_person() {
        assert_eq!(ago(5), "just now");
        assert_eq!(ago(-5), "just now");
        assert_eq!(ago(300), "5m ago");
        assert_eq!(ago(7_200), "2h ago");
        assert_eq!(ago(3 * 86_400), "3d ago");
    }
}
