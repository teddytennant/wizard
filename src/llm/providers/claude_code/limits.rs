//! The Claude subscription's plan limits: the session and weekly windows
//! Claude Code shows in its own `/usage`.
//!
//! They come from `claude` itself. Its `stream-json` control channel answers
//! `get_usage` with the data behind that screen: `five_hour`, `seven_day` and
//! `seven_day_opus`, each `utilization` (0-100) and `resets_at`, plus a
//! `seven_day_breakdown` splitting the week across Claude Code, chats and the
//! rest. No user message is sent, so it runs no turn and costs no tokens.
//! Wizard never sees the sign-in.

#[cfg(any(not(test), unix))]
use std::process::Stdio;

use serde_json::Value;
#[cfg(any(not(test), unix))]
use serde_json::json;
#[cfg(any(not(test), unix))]
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[cfg(any(not(test), unix))]
use super::Cli;
use crate::llm::subscription_usage::{LimitWindow, ProductShare, Source, Subscription, plan_label};

#[cfg(not(test))]
const USAGE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// `/usage`'s Claude block. Always a block: this is only asked once the user
/// has added Claude Code as a provider, so "nothing to report" is an answer
/// they are owed rather than a row to hide.
///
/// Tests never run the real `claude`: the suite dispatches every slash
/// command. They call [`fetch`] with a fake one instead.
pub async fn subscription() -> Option<Subscription> {
    #[cfg(test)]
    {
        None
    }
    #[cfg(not(test))]
    {
        let cli = Cli::find();
        let checked = cli.clone();
        let ready = tokio::task::spawn_blocking(move || super::ready(checked.as_ref())).await;
        let cli = match (ready, cli) {
            (Ok(Ok(())), Some(cli)) => cli,
            (Ok(Err(err)), _) => return Some(unread(err.to_string())),
            _ => return Some(unread("the Claude Code check failed".to_string())),
        };
        let usage = tokio::time::timeout(USAGE_TIMEOUT, fetch(&cli))
            .await
            .unwrap_or_else(|_| Err("Claude Code did not answer".to_string()));
        Some(match usage {
            Ok(usage) => {
                let plan = usage["subscription_type"].as_str().map(str::to_string);
                to_subscription(Ok(usage["rate_limits"].clone()), plan)
            }
            Err(reason) => to_subscription(Err(reason), None),
        })
    }
}

#[cfg(not(test))]
fn unread(reason: String) -> Subscription {
    Subscription {
        note: Some(reason),
        ..Subscription::new("claude", "Claude")
    }
}

/// Ask `cli` for the plan's usage. Keys are left out of this one call because
/// it asks about the subscription and bills nothing.
#[cfg(any(not(test), unix))]
async fn fetch(cli: &Cli) -> Result<Value, String> {
    let mut command = tokio::process::Command::new(&cli.program);
    command
        .args(["-p", "--input-format", "stream-json"])
        .args(["--output-format", "stream-json", "--verbose"])
        .args(["--tools", "", "--strict-mcp-config"])
        .args(["--setting-sources", "", "--disable-slash-commands"])
        .arg("--no-session-persistence");
    let mut child = super::child_env(&mut command, true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|err| format!("starting {}: {err}", cli.program.display()))?;
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        return Err("claude has no stdin or stdout".to_string());
    };
    // `skip_behaviors` leaves out a scan of every local session, which takes
    // seconds and is not read here.
    for (id, request) in [
        ("init", json!({"subtype": "initialize"})),
        (
            "usage",
            json!({"subtype": "get_usage", "skip_behaviors": true}),
        ),
    ] {
        let line = json!({"type": "control_request", "request_id": id, "request": request});
        stdin
            .write_all(format!("{line}\n").as_bytes())
            .await
            .map_err(|_| "Claude Code closed its input".to_string())?;
    }
    let mut lines = BufReader::new(stdout).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(event) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let reply = &event["response"];
        if event["type"] != "control_response" || reply["request_id"] != "usage" {
            continue;
        }
        if reply["subtype"] != "success" {
            return Err("this Claude Code does not report usage; run `claude update`".to_string());
        }
        return Ok(reply["response"].clone());
    }
    Err("Claude Code exited without reporting usage".to_string())
}

/// The block from what Claude Code said. `plan` is the subscription type the
/// sign-in was made with, which is the only place Anthropic names the plan.
pub fn to_subscription(fetched: Result<Value, String>, plan: Option<String>) -> Subscription {
    let mut block = Subscription {
        plan: plan
            .as_deref()
            .map(str::trim)
            .filter(|plan| !plan.is_empty() && *plan != "unknown")
            .map(plan_label),
        ..Subscription::new("claude", "Claude")
    };
    let body = match fetched {
        Ok(body) => body,
        Err(reason) => {
            block.note = Some(format!("could not read usage: {reason}"));
            return block;
        }
    };
    // Short window first, the order every block is read in.
    for (key, label, minutes) in [
        ("five_hour", "5h", 300),
        ("seven_day", "weekly", 10080),
        ("seven_day_opus", "weekly (Opus)", 10080),
    ] {
        if let Some(window) = window(&body, key, label, minutes) {
            block.windows.push(window);
        }
    }
    if block.windows.is_empty() {
        block.note = Some("the account reported no metered limits".into());
        return block;
    }
    block.source = Some(Source::Account);
    block.products = breakdown(&body);
    block
}

/// One named window: `utilization` out of 100, with the moment it resets.
fn window(body: &Value, key: &str, label: &str, minutes: i64) -> Option<LimitWindow> {
    let raw = body.get(key)?;
    let used_percent = raw
        .get("utilization")
        .and_then(Value::as_f64)
        .filter(|percent| percent.is_finite() && *percent >= 0.0)?;
    Some(LimitWindow {
        label: label.to_string(),
        used_percent,
        window_minutes: Some(minutes),
        resets_at: timestamp(raw.get("resets_at")),
    })
}

/// How the week splits across Claude Code, chats and the rest. Anthropic
/// names the rows; they are shown as they come, in its order.
fn breakdown(body: &Value) -> Vec<ProductShare> {
    let Some(rows) = body
        .get("seven_day_breakdown")
        .and_then(|breakdown| breakdown.get("rows"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|row| {
            let label = row
                .get("display_name")
                .or_else(|| row.get("key"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|label| !label.is_empty())?;
            let used_percent = row
                .get("percent")
                .and_then(Value::as_f64)
                .filter(|percent| percent.is_finite() && *percent >= 0.0)?;
            Some(ProductShare {
                label: label.to_string(),
                used_percent,
            })
        })
        .collect()
}

fn timestamp(value: Option<&Value>) -> Option<chrono::DateTime<chrono::Utc>> {
    let raw = value?.as_str()?;
    chrono::DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|at| at.with_timezone(&chrono::Utc))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Max account's body, as `get_usage` carries it in `rate_limits`. The fields
    /// this module does not read are left in so a future one can be added
    /// against the real shape.
    fn body() -> Value {
        serde_json::json!({
            "five_hour": {
                "utilization": 37.0,
                "resets_at": "2026-11-03T19:00:00.113702+00:00",
                "limit_dollars": null
            },
            "seven_day": {
                "utilization": 100.0,
                "resets_at": "2026-11-05T16:00:00.113702+00:00",
                "limit_dollars": null,
                "locked_reason": null
            },
            "seven_day_opus": null,
            "extra_usage": {"is_enabled": false},
            "seven_day_breakdown": {
                "as_of": "2026-11-03T16:30:17.584004+00:00",
                "rows": [
                    {"key": "claude_code", "display_name": "Claude Code", "percent": 94},
                    {"key": "chat", "display_name": "Chats", "percent": 6},
                    {"key": "cowork", "display_name": "Cowork", "percent": 0},
                    {"key": "other", "display_name": "Other", "percent": 0}
                ]
            }
        })
    }

    #[test]
    fn both_windows_and_the_week_split_make_a_block() {
        let block = to_subscription(Ok(body()), Some("max".into()));
        assert_eq!(block.plan.as_deref(), Some("Max"));
        assert_eq!(block.source, Some(Source::Account));
        assert_eq!(
            crate::llm::subscription_usage::render(&[block], Some("claude")),
            "Claude (Max, active)\n  \
             5h: 37% used, resets 2026-11-03 19:00 UTC\n  \
             weekly: 100% used, resets 2026-11-05 16:00 UTC\n  \
             Claude Code 94%, Chats 6%, Cowork 0%, Other 0%"
        );
    }

    #[test]
    fn the_opus_week_is_its_own_window_when_the_plan_meters_one() {
        let mut body = body();
        body["seven_day_opus"] = serde_json::json!({
            "utilization": 12.5,
            "resets_at": "2026-11-05T16:00:00+00:00"
        });
        let block = to_subscription(Ok(body), Some("max".into()));
        let labels: Vec<&str> = block.windows.iter().map(|w| w.label.as_str()).collect();
        assert_eq!(labels, ["5h", "weekly", "weekly (Opus)"]);
        assert_eq!(block.windows[2].used_percent, 12.5);
    }

    #[test]
    fn a_window_the_plan_does_not_meter_is_left_out_not_shown_as_zero() {
        let mut body = body();
        body["five_hour"] = Value::Null;
        let block = to_subscription(Ok(body), None);
        let labels: Vec<&str> = block.windows.iter().map(|w| w.label.as_str()).collect();
        assert_eq!(labels, ["weekly"]);
        assert_eq!(block.plan, None);
    }

    #[test]
    fn a_body_with_no_windows_says_so_rather_than_showing_nothing() {
        let block = to_subscription(
            Ok(serde_json::json!({"extra_usage": {}})),
            Some("pro".into()),
        );
        assert!(block.windows.is_empty());
        assert_eq!(
            crate::llm::subscription_usage::render(&[block], None),
            "Claude (Pro)\n  the account reported no metered limits"
        );
    }

    #[test]
    fn a_failed_read_keeps_the_plan_and_names_the_failure() {
        let block = to_subscription(Err("Claude Code did not answer".into()), Some("max".into()));
        assert_eq!(block.plan.as_deref(), Some("Max"));
        assert_eq!(
            block.note.as_deref(),
            Some("could not read usage: Claude Code did not answer")
        );
        assert!(block.windows.is_empty());
        assert_eq!(block.source, None);
    }

    #[test]
    fn a_garbled_percent_is_skipped_rather_than_read_as_zero() {
        let mut body = body();
        body["five_hour"]["utilization"] = serde_json::json!("lots");
        let block = to_subscription(Ok(body), None);
        let labels: Vec<&str> = block.windows.iter().map(|w| w.label.as_str()).collect();
        assert_eq!(labels, ["weekly"]);
    }

    #[test]
    fn a_window_without_a_reset_still_reports_its_percent() {
        let body = serde_json::json!({"seven_day": {"utilization": 4.0}});
        let block = to_subscription(Ok(body), None);
        assert_eq!(block.windows[0].resets_at, None);
        assert_eq!(
            crate::llm::subscription_usage::render(&[block], None),
            "Claude\n  weekly: 4% used"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn usage_comes_from_claude_without_a_turn() {
        use super::super::fake::FakeClaude;

        let fake = FakeClaude::signed_in();
        let reply = json!({"type": "control_response", "response": {
            "subtype": "success",
            "request_id": "usage",
            "response": {"subscription_type": "max", "rate_limits": body()},
        }});
        fake.write(
            "usage",
            &format!(
                "{}\n{reply}\n",
                r#"{"type":"control_response","response":{"subtype":"success","request_id":"init"}}"#
            ),
        );
        let cli = Cli::find_in(Some(&fake.path()), None).expect("the fake");
        let usage = fetch(&cli).await.expect("usage");
        assert_eq!(usage["subscription_type"], "max");
        let block = to_subscription(Ok(usage["rate_limits"].clone()), None);
        assert_eq!(block.windows.len(), 2);
        let sent = fake.read("stdin");
        assert!(sent.contains("get_usage"), "{sent}");
        assert!(!sent.contains(r#""type":"user""#), "{sent}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_claude_too_old_to_report_usage_says_to_update() {
        use super::super::fake::FakeClaude;

        let fake = FakeClaude::signed_in();
        fake.write(
            "usage",
            r#"{"type":"control_response","response":{"subtype":"error","request_id":"usage"}}"#,
        );
        let cli = Cli::find_in(Some(&fake.path()), None).expect("the fake");
        let err = fetch(&cli).await.expect_err("no usage");
        assert!(err.contains("claude update"), "{err}");
    }
}
