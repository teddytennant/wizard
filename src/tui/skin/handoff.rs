//! What `/ui` carries from one look to the next: the conversation, and the
//! model and mode it runs on. A full look is another process, so the house
//! TUI hands it over in [`ENV`], and a look's `wizard acp` leaves it in the
//! [`Window`]'s file for the `wizard` that started the look to pick up when it
//! quits.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::Skin;
use crate::config::{Config, Mode, ReasoningEffort};

/// Set on a look's process. Its ACP client resumes `session`, and its
/// `wizard acp` starts sessions on the rest.
pub const ENV: &str = "WIZARD_HANDOFF";

/// Set on a look's process with [`FILE_ENV`]: the look it is.
pub const LOOK_ENV: &str = "WIZARD_UI_LOOK";

/// Set on a look's process: where its `wizard acp` leaves the switch.
pub const FILE_ENV: &str = "WIZARD_UI_HANDOFF";

/// The terminal window a look was started in by `wizard`, which waits for it to quit.
/// A switch of looks belongs to the window: `[ui] skin` is one file for all of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    pub look: Skin,
    pub file: PathBuf,
}

/// What a [`Window`]'s file holds.
#[derive(Serialize, Deserialize)]
struct Switch {
    look: String,
    #[serde(flatten)]
    handoff: Handoff,
}

static STARTED_IN: OnceLock<Option<Window>> = OnceLock::new();

/// Read this process's window from the environment and take it out of there, so that
/// nothing a session runs thinks it is in it.
///
/// # Safety
///
/// Call before any other thread is started.
pub unsafe fn take_env() {
    let look = std::env::var(LOOK_ENV)
        .ok()
        .and_then(|key| Skin::from_key(&key));
    let file = std::env::var_os(FILE_ENV).map(PathBuf::from);
    let _ = STARTED_IN.set(look.zip(file).map(|(look, file)| Window { look, file }));
    // SAFETY: the caller has no other thread running.
    unsafe {
        std::env::remove_var(LOOK_ENV);
        std::env::remove_var(FILE_ENV);
    }
}

impl Window {
    /// The window this process was started in. `None` for a `wizard acp` an editor
    /// started.
    pub fn started_in() -> Option<&'static Window> {
        STARTED_IN.get().and_then(Option::as_ref)
    }

    /// A window for `look`, with a place of its own for the switch.
    pub fn new(look: Skin) -> Result<Self> {
        static OPENED: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "ui-handoff-{}-{}.json",
            std::process::id(),
            OPENED.fetch_add(1, Ordering::Relaxed)
        );
        let file = Config::wizard_dir()?.join(name);
        // left by an earlier process that had this one's pid
        let _ = std::fs::remove_file(&file);
        Ok(Self { look, file })
    }

    /// Ask the `wizard` waiting on this window for `look` next.
    pub fn leave(&self, look: Skin, handoff: &Handoff) -> Result<()> {
        let switch = Switch {
            look: look.key().to_string(),
            handoff: handoff.clone(),
        };
        std::fs::write(&self.file, serde_json::to_vec(&switch)?)
            .with_context(|| format!("writing {}", self.file.display()))
    }

    /// The switch left here, removing it so it is used once.
    pub fn take(&self) -> Option<(Skin, Handoff)> {
        let text = std::fs::read(&self.file).ok()?;
        let _ = std::fs::remove_file(&self.file);
        let switch: Switch = serde_json::from_slice(&text).ok()?;
        Some((Skin::from_key(&switch.look)?, switch.handoff))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handoff {
    /// `None` when nothing was said yet: there is nothing to resume.
    pub session: Option<String>,
    pub provider: String,
    pub model: String,
    pub mode: Mode,
    #[serde(default)]
    pub effort: Option<ReasoningEffort>,
    /// Plan mode was on: the next look starts in it too.
    #[serde(default)]
    pub plan: bool,
    /// Omakase was on, plan mode's chef's-choice flavor.
    #[serde(default)]
    pub omakase: bool,
}

impl Handoff {
    pub fn from_env() -> Option<Self> {
        serde_json::from_str(&std::env::var(ENV).ok()?).ok()
    }

    pub fn to_env(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// `config` running on this provider, model, mode and effort. A provider
    /// that is no longer configured leaves `config` as it was.
    pub fn apply(&self, config: &mut Config) {
        let Some(provider) = config
            .providers
            .iter_mut()
            .find(|provider| provider.name == self.provider)
        else {
            return;
        };
        provider.model = self.model.clone();
        config.active_provider = Some(self.provider.clone());
        config.mode = self.mode;
        config.reasoning_effort = self.effort;
    }
}

/// A setting a handoff can carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Setting {
    /// The active provider and its model.
    Provider,
    Mode,
    Effort,
}

/// What a handoff changed in a session's config. The handed-over provider,
/// model, mode and effort belong to the session, not to `config.toml`: a save
/// writes the user's own values back, except for a setting the user has set
/// here since.
#[derive(Debug, Clone)]
pub struct Overlay {
    before: Config,
    after: Config,
    kept: Vec<Setting>,
}

impl Overlay {
    /// The session runs on `after` and `config.toml` holds `before`: a save
    /// writes `before`'s provider, model, mode and effort, which a look handed
    /// over or a flag set for this run.
    pub fn between(before: Config, after: Config) -> Self {
        Self {
            before,
            after,
            kept: Vec::new(),
        }
    }

    /// The user set `setting` in this session: from now on it saves as it is.
    pub fn keep(&mut self, setting: Setting) {
        if !self.kept.contains(&setting) {
            self.kept.push(setting);
        }
    }

    fn handed(&self, setting: Setting) -> bool {
        !self.kept.contains(&setting)
    }

    /// `config` as it should be saved.
    pub fn strip(&self, config: &Config) -> Config {
        let mut saved = config.clone();
        if self.handed(Setting::Mode) && saved.mode == self.after.mode {
            saved.mode = self.before.mode;
        }
        if self.handed(Setting::Effort) && saved.reasoning_effort == self.after.reasoning_effort {
            saved.reasoning_effort = self.before.reasoning_effort;
        }
        if !self.handed(Setting::Provider) {
            return saved;
        }
        if saved.active_provider == self.after.active_provider {
            saved.active_provider = self.before.active_provider.clone();
        }
        for provider in &mut saved.providers {
            let model = |config: &Config| {
                config
                    .providers
                    .iter()
                    .find(|p| p.name == provider.name)
                    .map(|p| p.model.clone())
            };
            if let (Some(after), Some(before)) = (model(&self.after), model(&self.before))
                && provider.model == after
            {
                provider.model = before;
            }
        }
        saved
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handoff() -> Handoff {
        Handoff {
            session: Some("2026-10-14T20-45-38".into()),
            provider: "beta".into(),
            model: "beta-other".into(),
            mode: Mode::Sovereign,
            effort: Some(ReasoningEffort::High),
            plan: true,
            omakase: false,
        }
    }

    #[test]
    fn a_switch_is_taken_once_and_only_by_its_window() {
        let window = Window::new(Skin::Wizard).expect("window");
        let other = Window::new(Skin::Wizard).expect("another");
        window.leave(Skin::Pi, &handoff()).expect("leave");
        assert_eq!(other.take(), None);
        assert_eq!(window.take(), Some((Skin::Pi, handoff())));
        assert_eq!(window.take(), None);
    }

    #[test]
    fn it_round_trips_through_the_environment_value() {
        let value = handoff().to_env();
        assert_eq!(
            serde_json::from_str::<Handoff>(&value).ok(),
            Some(handoff())
        );
    }

    #[test]
    fn applying_switches_to_a_configured_provider_only() {
        let provider = |name: &str| crate::config::ProviderConfig {
            name: name.into(),
            kind: crate::config::ProviderKind::OPENAI,
            base_url: "http://127.0.0.1:9/v1".into(),
            model: format!("{name}-model"),
            api_key_env: None,
            gguf_path: None,
            usd_per_mtok_in: None,
            usd_per_mtok_out: None,
            vision: None,
            model_pinned: None,
        };
        let mut config = Config {
            providers: vec![provider("alpha"), provider("beta")],
            active_provider: Some("alpha".into()),
            ..Config::default()
        };
        handoff().apply(&mut config);
        let active = config.active();
        assert_eq!(
            (active.name.as_str(), active.model.as_str()),
            ("beta", "beta-other")
        );
        assert_eq!(config.mode, Mode::Sovereign);
        assert_eq!(config.reasoning_effort, Some(ReasoningEffort::High));

        let mut gone = Handoff {
            provider: "gamma".into(),
            ..handoff()
        };
        gone.mode = Mode::Chat;
        let mut config = Config {
            providers: vec![provider("alpha")],
            active_provider: Some("alpha".into()),
            ..Config::default()
        };
        gone.apply(&mut config);
        assert_eq!(config.active().name, "alpha");
        assert_eq!(config.mode, Mode::default());
    }
}
