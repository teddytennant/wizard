//! Slash command parsing tests, split out of `tests/mod.rs` to keep it under the line ratchet.

use super::*;

#[test]
fn genie_and_sovereign_parse_as_mode_switches() {
    assert_eq!(
        SlashCommand::parse("/genie"),
        Some(Ok(SlashCommand::Mode(Some(Mode::Genie))))
    );
    assert_eq!(
        SlashCommand::parse("/sovereign"),
        Some(Ok(SlashCommand::Mode(Some(Mode::Sovereign))))
    );
}

#[test]
fn effort_parses_levels_default_and_bare() {
    assert_eq!(
        SlashCommand::parse("/effort"),
        Some(Ok(SlashCommand::Effort(None))),
        "bare /effort opens the picker"
    );
    assert_eq!(
        SlashCommand::parse("/effort low"),
        Some(Ok(SlashCommand::Effort(Some(Some(ReasoningEffort::Low)))))
    );
    assert_eq!(
        SlashCommand::parse("/effort HIGH"),
        Some(Ok(SlashCommand::Effort(Some(Some(ReasoningEffort::High))))),
        "level is case-insensitive"
    );
    assert_eq!(
        SlashCommand::parse("/effort default"),
        Some(Ok(SlashCommand::Effort(Some(None)))),
        "default clears back to the provider default"
    );
    assert!(
        matches!(SlashCommand::parse("/effort turbo"), Some(Err(_))),
        "unknown level is an error"
    );
}

#[test]
fn goal_parses_show_and_set() {
    assert_eq!(
        SlashCommand::parse("/goal"),
        Some(Ok(SlashCommand::Goal(None)))
    );
    assert_eq!(
        SlashCommand::parse("/goal ship the thing"),
        Some(Ok(SlashCommand::Goal(Some("ship the thing".into()))))
    );
    assert_eq!(
        SlashCommand::parse("/goal clear"),
        Some(Ok(SlashCommand::GoalClear))
    );
    assert_eq!(
        SlashCommand::parse("/goal CLEAR"),
        Some(Ok(SlashCommand::GoalClear))
    );
    assert_eq!(
        SlashCommand::parse("/goal resume"),
        Some(Ok(SlashCommand::GoalResume))
    );
    // Only the bare word is the verb: a goal may start with it.
    assert_eq!(
        SlashCommand::parse("/goal clear the backlog"),
        Some(Ok(SlashCommand::Goal(Some("clear the backlog".into()))))
    );
}

#[test]
fn server_subcommands_parse() {
    assert_eq!(
        SlashCommand::parse("/server"),
        Some(Ok(SlashCommand::Server(ServerAction::Status)))
    );
    assert_eq!(
        SlashCommand::parse("/server status"),
        Some(Ok(SlashCommand::Server(ServerAction::Status)))
    );
    assert_eq!(
        SlashCommand::parse("/server start"),
        Some(Ok(SlashCommand::Server(ServerAction::Start)))
    );
    assert_eq!(
        SlashCommand::parse("/server stop"),
        Some(Ok(SlashCommand::Server(ServerAction::Stop)))
    );
    let parsed = SlashCommand::parse("/server restart").expect("is a slash command");
    let message = parsed.expect_err("unknown subcommand");
    assert!(message.contains("status|start|stop"), "got: {message}");
}

#[test]
fn provider_add_accepts_xai_kinds() {
    let parsed =
        SlashCommand::parse("/provider add xai xai https://api.x.ai/v1 grok-4.3 XAI_API_KEY")
            .expect("is a slash command")
            .expect("parses");
    assert_eq!(
        parsed,
        SlashCommand::Provider(ProviderAction::Add {
            name: "xai".to_string(),
            kind: ProviderKind::XAI,
            base_url: "https://api.x.ai/v1".to_string(),
            model: "grok-4.3".to_string(),
            api_key_env: Some("XAI_API_KEY".to_string()),
        })
    );

    let parsed = SlashCommand::parse("/provider add grok xaioauth https://api.x.ai/v1 grok-4.3")
        .expect("is a slash command")
        .expect("parses");
    assert_eq!(
        parsed,
        SlashCommand::Provider(ProviderAction::Add {
            name: "grok".to_string(),
            kind: ProviderKind::XAI_OAUTH,
            base_url: "https://api.x.ai/v1".to_string(),
            model: "grok-4.3".to_string(),
            api_key_env: None,
        })
    );

    // The error for an unknown kind names the xai kinds too.
    let parsed =
        SlashCommand::parse("/provider add x bogus https://e.com m").expect("is a slash command");
    let message = parsed.expect_err("unknown kind");
    assert!(message.contains("xai|xaioauth"), "got: {message}");
}

/// `/provider add` validates the kind against the registry.
#[test]
fn provider_add_accepts_openrouter_kind() {
    let parsed = SlashCommand::parse(
            "/provider add openrouter openrouter https://openrouter.ai/api/v1 openrouter/auto OPENROUTER_API_KEY",
        )
        .expect("is a slash command")
        .expect("parses");
    assert_eq!(
        parsed,
        SlashCommand::Provider(ProviderAction::Add {
            name: "openrouter".to_string(),
            kind: ProviderKind::OPENROUTER,
            base_url: "https://openrouter.ai/api/v1".to_string(),
            model: "openrouter/auto".to_string(),
            api_key_env: Some("OPENROUTER_API_KEY".to_string()),
        })
    );

    // The error for an unknown kind names openrouter too.
    let parsed =
        SlashCommand::parse("/provider add x bogus https://e.com m").expect("is a slash command");
    let message = parsed.expect_err("unknown kind");
    assert!(message.contains("openrouter"), "got: {message}");
}

#[test]
fn provider_add_accepts_cloudflare_kind() {
    let parsed = SlashCommand::parse(
            "/provider add cf cloudflare https://api.cloudflare.com/client/v4/accounts/acc/ai/v1 @cf/zai-org/glm-5.2 CLOUDFLARE_API_TOKEN",
        )
        .expect("is a slash command")
        .expect("parses");
    assert_eq!(
        parsed,
        SlashCommand::Provider(ProviderAction::Add {
            name: "cf".to_string(),
            kind: ProviderKind::CLOUDFLARE,
            base_url: "https://api.cloudflare.com/client/v4/accounts/acc/ai/v1".to_string(),
            model: "@cf/zai-org/glm-5.2".to_string(),
            api_key_env: Some("CLOUDFLARE_API_TOKEN".to_string()),
        })
    );
}

#[test]
fn provider_no_args_opens_the_menu_and_list_still_lists() {
    // Bare `/provider` opens the interactive picker; `/provider list` keeps
    // the scripting/text behavior.
    assert_eq!(
        SlashCommand::parse("/provider"),
        Some(Ok(SlashCommand::Provider(ProviderAction::Menu)))
    );
    assert_eq!(
        SlashCommand::parse("/provider list"),
        Some(Ok(SlashCommand::Provider(ProviderAction::List)))
    );
}

#[test]
fn login_parses_with_a_provider_argument() {
    assert_eq!(
        SlashCommand::parse("/login xai"),
        Some(Ok(SlashCommand::Login {
            provider: "xai".to_string(),
            force: false,
        }))
    );
    assert_eq!(
        SlashCommand::parse("/login xai force"),
        Some(Ok(SlashCommand::Login {
            provider: "xai".to_string(),
            force: true,
        }))
    );
}

#[test]
fn login_adds_a_provider() {
    assert_eq!(
        SlashCommand::parse("/login"),
        Some(Ok(SlashCommand::Provider(ProviderAction::Connect {
            what: String::new(),
            args: Vec::new(),
        })))
    );
    assert_eq!(
        SlashCommand::parse("/login openai sk-test gpt-x"),
        Some(Ok(SlashCommand::Provider(ProviderAction::Connect {
            what: "openai".to_string(),
            args: vec!["sk-test".to_string(), "gpt-x".to_string()],
        })))
    );
}

#[test]
fn fusion_parses_toggle_config_and_rejects_unknown() {
    assert_eq!(
        SlashCommand::parse("/fusion"),
        Some(Ok(SlashCommand::Fusion(FusionAction::Toggle)))
    );
    assert_eq!(
        SlashCommand::parse("/fusion config"),
        Some(Ok(SlashCommand::Fusion(FusionAction::Config)))
    );
    assert!(matches!(SlashCommand::parse("/fusion bogus"), Some(Err(_))));
}

#[test]
fn ultra_parses_toggle_config_and_rejects_unknown() {
    assert_eq!(
        SlashCommand::parse("/ultra"),
        Some(Ok(SlashCommand::Ultra(UltraAction::Toggle)))
    );
    assert_eq!(
        SlashCommand::parse("/ultra config"),
        Some(Ok(SlashCommand::Ultra(UltraAction::Config)))
    );
    assert!(matches!(SlashCommand::parse("/ultra bogus"), Some(Err(_))));
}

/// The `/ultra config` picker offers every lens in the catalog plus a trailing
/// judge row, pre-toggled to the configured roster, and Enter turns exactly the
/// toggled rows into the roster to save. The lens rows are compared as a set:
/// a user `~/.wizard/subagents/` entry that shadows a built-in moves it to the
/// end of the catalog, which is a legitimate reordering, not a failure.
#[test]
fn ultra_picker_saves_the_toggled_lenses_and_the_judge_row() {
    let mut app = app();
    app.open_ultra_picker();
    let picker = app.picker.as_ref().expect("the ultra picker is open");
    assert_eq!(picker.kind, PickerKind::UltraLenses);
    let (judge, lenses) = picker.items.split_last().expect("rows");
    assert_eq!(judge.value, ULTRA_JUDGE_ROW);
    assert!(judge.current, "the default roster runs one judge");
    for name in ultra::DEFAULT_LENSES {
        let row = lenses
            .iter()
            .find(|item| item.value == *name)
            .unwrap_or_else(|| panic!("{name} has a row"));
        assert!(row.current, "{name} is in the default roster");
    }

    let action = press(&mut app, KeyCode::Enter);
    let Some(AppAction::Command(SlashCommand::Ultra(UltraAction::Apply(saved)))) = action else {
        panic!("Enter saves the roster, got {action:?}");
    };
    let mut got = saved.lenses;
    got.sort();
    let mut want = UltraConfig::default().lenses;
    want.sort();
    assert_eq!(got, want);
    assert_eq!(saved.judges, 1, "the judge row was left on");
    assert!(app.picker.is_none(), "the picker closed");
}

/// Untoggling the judge row is how the compare phase is turned off, it must
/// reach `[ultra]` as `judges = 0`, not be silently floored back to one.
#[test]
fn ultra_picker_untoggling_the_judge_row_drops_the_compare_phase() {
    let mut app = app();
    app.open_ultra_picker();
    let picker = app.picker.as_mut().expect("the ultra picker is open");
    picker.selected = picker.items.len() - 1;
    press(&mut app, KeyCode::Char(' '));

    let action = press(&mut app, KeyCode::Enter);
    let Some(AppAction::Command(SlashCommand::Ultra(UltraAction::Apply(saved)))) = action else {
        panic!("Enter saves the roster, got {action:?}");
    };
    assert_eq!(saved.judges, 0);
    assert!(!saved.lenses.is_empty(), "the lens roster is untouched");
}

/// An empty roster has nothing to fan out over, so Enter refuses it rather
/// than persisting an `[ultra]` that `UltraEngine::build` would then reject
/// at the next toggle.
#[test]
fn ultra_picker_refuses_an_empty_roster() {
    let mut app = app();
    app.open_ultra_picker();
    let picker = app.picker.as_mut().expect("the ultra picker is open");
    for item in &mut picker.items {
        item.current = false;
    }

    assert!(press(&mut app, KeyCode::Enter).is_none(), "nothing to save");
    assert!(matches!(
        app.transcript.last(),
        Some(TranscriptItem::Notice(text)) if text.contains("at least one lens")
    ));
}

#[test]
fn rewind_parses_with_and_without_a_turn() {
    assert_eq!(
        SlashCommand::parse("/rewind"),
        Some(Ok(SlashCommand::Rewind(None)))
    );
    assert_eq!(
        SlashCommand::parse("/rewind 7"),
        Some(Ok(SlashCommand::Rewind(Some((7, RewindWhat::Both)))))
    );
    let parsed = SlashCommand::parse("/rewind soon").expect("is a slash command");
    let message = parsed.expect_err("non-numeric turn");
    assert!(message.contains("usage: /rewind [turn"), "got: {message}");
}

#[test]
fn resume_parses_with_and_without_an_id() {
    assert_eq!(
        SlashCommand::parse("/resume"),
        Some(Ok(SlashCommand::Resume(None)))
    );
    assert_eq!(
        SlashCommand::parse("/resume 2026-06-09T09-30-00"),
        Some(Ok(SlashCommand::Resume(Some(
            "2026-06-09T09-30-00".to_string()
        ))))
    );
}

#[test]
fn resume_picker_selection_becomes_a_resume_command() {
    let mut app = app();
    app.picker = Some(Picker {
        kind: PickerKind::Resume,
        title: " resume session ".to_string(),
        items: vec![PickerItem {
            value: "2026-06-09T09-30-00".to_string(),
            detail: "add resume · 4 msgs".to_string(),
            current: false,
        }],
        selected: 0,
        filter: String::new(),
    });
    let action = press(&mut app, KeyCode::Enter);
    assert!(matches!(
        action,
        Some(AppAction::Command(SlashCommand::Resume(Some(id)))) if id == "2026-06-09T09-30-00"
    ));
    assert!(app.picker.is_none(), "the picker closed");
}

#[test]
fn a_claude_row_in_the_resume_picker_becomes_a_resume_claude_command() {
    let mut app = app();
    app.picker = Some(Picker {
        kind: PickerKind::Resume,
        title: " resume session ".to_string(),
        items: vec![PickerItem {
            value: "claude:abc-123".to_string(),
            detail: "claude · fix the build · 2h".to_string(),
            current: false,
        }],
        selected: 0,
        filter: String::new(),
    });
    let action = press(&mut app, KeyCode::Enter);
    assert!(matches!(
        action,
        Some(AppAction::Command(SlashCommand::ResumeClaude(Some(id)))) if id == "abc-123"
    ));
}

#[test]
fn resume_claude_parses_with_and_without_an_id() {
    assert_eq!(
        SlashCommand::parse("/resume-claude"),
        Some(Ok(SlashCommand::ResumeClaude(None)))
    );
    assert_eq!(
        SlashCommand::parse("/resume-claude 008a53cb"),
        Some(Ok(SlashCommand::ResumeClaude(Some("008a53cb".to_string()))))
    );
}
