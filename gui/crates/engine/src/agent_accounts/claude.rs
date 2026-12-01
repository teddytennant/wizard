//! Claude Code's login, as `claude` itself reports it.
//!
//! Anthropic lets a user sign in to Claude Code, and lets nobody else collect,
//! store or pass along that sign-in. So the account and its limits are asked
//! of `claude` (`auth status`, and the data behind its own `/usage`), signing
//! in is `claude auth login`, and nothing here reads its credentials. Claude
//! Code keeps one login; zeron lists it and saves no copy to switch to.

use super::*;

/// The accounts page lists twice per open (paint, then refresh).
const STATUS_TTL: Duration = Duration::from_secs(10);

/// The account of the last `claude auth status`, and when it was asked.
pub(super) type CachedStatus = Option<(Option<Slot>, Instant)>;

impl AgentAccounts {
    /// `claude` as runs use it; `None` in tests that bring no fake one.
    fn claude(&self) -> Option<zeron_harness::ClaudeHarness> {
        let fake = lock(&self.inner.cli_overrides)
            .get(&HarnessId::ClaudeCode)
            .cloned();
        let claude = zeron_harness::ClaudeHarness::new();
        match fake {
            Some(path) => Some(claude.with_executable(path)),
            None => self.inner.config.claude.then_some(claude),
        }
    }

    /// The live login as a row. The slot lives in memory only and holds no
    /// credentials.
    pub(super) async fn claude_slot(&self) -> Option<Slot> {
        if let Some((slot, at)) = lock(&self.inner.claude_status).as_ref()
            && at.elapsed() < STATUS_TTL
        {
            return slot.clone();
        }
        let slot = match self.claude()?.auth_status().await {
            Ok(status) => status_slot(&status),
            Err(error) => {
                tracing::debug!(%error, "claude auth status");
                None
            }
        };
        *lock(&self.inner.claude_status) = Some((slot.clone(), Instant::now()));
        slot
    }

    pub(super) async fn claude_usage(&self) -> Result<UsageSnapshot, ProbeError> {
        let unsupported = ProbeError::NoCredentials {
            why: NoCredentials::Unsupported,
        };
        let claude = self.claude().ok_or(unsupported.clone())?;
        let usage = claude
            .usage()
            .await
            .map_err(|_| ProbeError::Network { timeout: false })?;
        usage_windows(&usage).ok_or(unsupported)
    }

    /// `claude auth login`. Claude Code opens the browser and finishes the
    /// sign-in itself, so there is no page, code or callback to hand on. For
    /// the same reason it can't be run for another device's browser.
    pub(super) async fn start_claude_login(
        &self,
        requester: Option<&str>,
    ) -> Result<AgentLoginStart, EngineError> {
        if requester.is_some() {
            return Err(EngineError::Other(
                "Claude Code signs in on its own device. Run `claude auth login` there.".into(),
            ));
        }
        self.reap_spawned_flows(HarnessId::ClaudeCode);
        let command = self
            .claude()
            .ok_or_else(|| EngineError::Other("Claude Code is not available here.".into()))?
            .cli_command(&["auth", "login"])
            .map_err(|error| EngineError::Other(error.to_string()))?;
        let login_id = new_id();
        let home = self.login_home(&login_id)?;
        self.spawn_login_child(
            login_id,
            HarnessId::ClaudeCode,
            command,
            home,
            SpawnedCompletion::ExitSuccess,
            // The page it prints is for pasting a code back by hand.
            |_| Some(String::new()),
            None,
        )
        .await
    }
}

fn status_slot(status: &serde_json::Value) -> Option<Slot> {
    if status.get("loggedIn").and_then(|v| v.as_bool()) != Some(true) {
        return None;
    }
    let method = str_field(status, "authMethod").unwrap_or_default();
    let email = str_field(status, "email");
    let account_key = email.clone().unwrap_or_else(|| method.clone());
    let plan = str_field(status, "subscriptionType").map(|plan| {
        let mut chars = plan.chars();
        let plan = chars.next().map_or_else(String::new, |first| {
            first.to_uppercase().chain(chars).collect()
        });
        match str_field(status, "planTier")
            .and_then(|tier| Some(tier.rsplit_once('_')?.1.strip_suffix('x')?.to_string()))
        {
            Some(times) if times.bytes().all(|b| b.is_ascii_digit()) => format!("{plan} {times}×"),
            _ => plan,
        }
    });
    Some(Slot {
        id: slot_id_for(HarnessId::ClaudeCode, &account_key),
        harness: HarnessId::ClaudeCode,
        account_key,
        profile: SlotProfile {
            email: email.unwrap_or_else(|| "Claude Code".to_string()),
            display_name: None,
            organization: str_field(status, "orgName"),
            plan,
            auth_kind: match method.contains("api_key") {
                true => AgentAuthKind::ApiKey,
                false => AgentAuthKind::Oauth,
            },
        },
        credentials: serde_json::Value::Null,
        saved_at: 0,
        created_at: None,
        store_key: None,
    })
}

/// The 5-hour session and weekly windows, each a 0-100 `utilization` with an
/// RFC3339 `resets_at`. `None` when the login has no plan limits.
fn usage_windows(usage: &serde_json::Value) -> Option<UsageSnapshot> {
    let limits = usage.get("rate_limits")?;
    let windows: Vec<_> = [("five_hour", "Session"), ("seven_day", "Week")]
        .into_iter()
        .filter_map(|(key, label)| {
            let window = limits.get(key)?;
            let utilization = window.get("utilization")?.as_f64()?;
            Some(AgentUsageWindow {
                label: label.to_string(),
                used_fraction: (utilization / 100.0) as f32,
                resets_at: parse_when(window.get("resets_at")),
            })
        })
        .collect();
    (!windows.is_empty()).then_some(UsageSnapshot {
        windows,
        plan_label: None,
    })
}

/// Delete the Claude logins older versions saved under `root`: every Claude
/// Code slot, and the copies of Pi's Claude login. The live logins belong to
/// Claude Code and Pi and are left alone.
pub(super) fn remove_saved_logins(root: &Path) {
    let claude = root.join(harness_slug(HarnessId::ClaudeCode));
    if let Err(error) = std::fs::remove_dir_all(&claude)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "could not delete the saved Claude logins");
    }
    let Ok(entries) = std::fs::read_dir(root.join(harness_slug(HarnessId::Pi))) else {
        return;
    };
    for path in entries.flatten().map(|entry| entry.path()) {
        let is_claude = read_json(&path)
            .is_some_and(|slot| str_field(&slot, "storeKey").as_deref() == Some("anthropic"));
        if is_claude && let Err(error) = std::fs::remove_file(&path) {
            tracing::warn!(%error, "could not delete a saved Claude login");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_account_comes_from_auth_status_and_carries_no_credentials() {
        let status = serde_json::json!({
            "loggedIn": true, "authMethod": "claude.ai", "email": "a@example.com",
            "orgName": "Org", "subscriptionType": "max", "planTier": "max_20x",
        });
        let slot = status_slot(&status).expect("signed in");
        assert_eq!(slot.profile.email, "a@example.com");
        assert_eq!(slot.profile.plan.as_deref(), Some("Max 20×"));
        assert!(slot.credentials.is_null());

        let pro = serde_json::json!({ "loggedIn": true, "subscriptionType": "pro" });
        assert_eq!(
            status_slot(&pro).unwrap().profile.plan.as_deref(),
            Some("Pro")
        );
        assert!(status_slot(&serde_json::json!({ "loggedIn": false })).is_none());
    }

    #[test]
    fn a_window_the_plan_does_not_meter_is_left_out() {
        let usage = serde_json::json!({ "rate_limits": {
            "five_hour": null,
            "seven_day": { "utilization": 77, "resets_at": "2026-12-03T15:59:59.843544+00:00" },
        }});
        let snapshot = usage_windows(&usage).expect("a window");
        assert_eq!(snapshot.windows.len(), 1);
        assert_eq!(snapshot.windows[0].label, "Week");
        assert!((snapshot.windows[0].used_fraction - 0.77).abs() < 1e-6);
        assert!(snapshot.windows[0].resets_at.is_some());
        assert!(usage_windows(&serde_json::json!({ "rate_limits": null })).is_none());
    }

    #[test]
    fn saved_claude_logins_are_deleted_and_other_logins_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let write = |path: &str, body: serde_json::Value| {
            let path = tmp.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, body.to_string()).unwrap();
            path
        };
        let claude = write(
            "claude-code/a.json",
            serde_json::json!({ "credentials": {} }),
        );
        let pi_claude = write("pi/a.json", serde_json::json!({ "storeKey": "anthropic" }));
        let pi_chatgpt = write(
            "pi/b.json",
            serde_json::json!({ "storeKey": "openai-codex" }),
        );
        let codex = write("codex/a.json", serde_json::json!({ "credentials": {} }));
        remove_saved_logins(tmp.path());
        assert!(!claude.exists() && !pi_claude.exists());
        assert!(pi_chatgpt.exists() && codex.exists());
        remove_saved_logins(tmp.path());
    }
}
