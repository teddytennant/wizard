//! The `compact` tool: summarize older history or shed selected tool results
//! mid-turn, on every surface (TUI, GUI, headless, gateway).
//!
//! The agent loop dispatches to [`Agent::compact_now`](crate::agent::Agent::compact_now)
//! or `Selection::apply` because a tool cannot borrow
//! `&mut Agent` through [`ToolContext`]. Direct registry execution (tests,
//! subagents, MCP serve) hits [`CompactTool::execute`] and gets a clear
//! error so nothing fails silently.

use std::collections::HashMap;

use async_trait::async_trait;
use serde_json::{Value, json};

use super::{Tool, ToolAccess, ToolContext, ToolError, ToolOutput};
use crate::llm::{ChatMessage, ContentBlock, Role};

/// Advertised name of the tool.
pub const COMPACT_TOOL_NAME: &str = "compact";

const PAGE: usize = 32;
const FORGOTTEN: &str = "[result forgotten]";
const FAILED: &str = "Error: [result forgotten]";

/// Nonempty arguments must explicitly request one of these actions. A typo
/// must never fall through to the much broader summary operation.
#[derive(serde::Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum Selection {
    List {
        #[serde(default)]
        offset: usize,
    },
    Forget {
        ids: Vec<String>,
    },
}

impl Selection {
    // Strict providers fill every property, even for actions that don't use it.
    pub(crate) fn parse(mut args: Value) -> Option<Self> {
        let fields = args.as_object_mut()?;
        match fields.get("action")?.as_str()? {
            "list" if fields.get("ids").is_some_and(|v| v == &json!([])) => {
                fields.remove("ids");
            }
            "forget" if fields.get("offset").and_then(Value::as_u64) == Some(0) => {
                fields.remove("offset");
            }
            _ => {}
        }
        serde_json::from_value(args).ok()
    }

    /// Only native results in live history. Never parse user-role fallback
    /// text or touch a call, its pairing metadata, or the session on disk.
    pub(crate) fn apply(self, history: &mut [ChatMessage]) -> ToolOutput {
        let mut counts = HashMap::new();
        let mut results: Vec<_> = history
            .iter_mut()
            .filter(|message| message.role == Role::Tool)
            .flat_map(|message| &mut message.content)
            .filter_map(|block| match block {
                ContentBlock::ToolResult(result) => {
                    *counts.entry(result.tool_use_id.clone()).or_insert(0usize) += 1;
                    Some(result)
                }
                _ => None,
            })
            .collect();
        // Skip ambiguous ids and our own output (paging must not shift the list).
        results.retain(|r| {
            counts[&r.tool_use_id] == 1
                && !r.tool_use_id.trim().is_empty()
                && r.tool_use_id.len() <= 256
                && r.name.len() <= 256
                && r.name != COMPACT_TOOL_NAME
                && !matches!(r.content.as_str(), FORGOTTEN | FAILED)
        });
        match self {
            Self::List { offset } => {
                let page: Vec<_> = results
                    .iter()
                    .rev()
                    .skip(offset)
                    .take(PAGE)
                    .map(|r| json!({"id": r.tool_use_id, "tool": r.name, "bytes": r.content.len()}))
                    .collect();
                let end = offset + page.len();
                ToolOutput::ok(
                    json!({"results": page, "next_offset": (end < results.len()).then_some(end)})
                        .to_string(),
                )
            }
            Self::Forget { ids } => {
                if ids.is_empty()
                    || ids.len() > PAGE
                    || ids.iter().enumerate().any(|(i, id)| {
                        ids[..i].contains(id) || !results.iter().any(|r| &r.tool_use_id == id)
                    })
                {
                    return ToolOutput::error(
                        "Nothing forgotten. Choose 1–32 distinct available ids from action=list.",
                    );
                }
                for r in results {
                    if ids.contains(&r.tool_use_id) {
                        r.content = if r
                            .is_error
                            .unwrap_or_else(|| r.content.starts_with("Error: "))
                        {
                            FAILED
                        } else {
                            FORGOTTEN
                        }
                        .into();
                    }
                }
                ToolOutput::ok(format!(
                    "Forgot {} tool result(s) from live context only. Transcript unchanged.",
                    ids.len()
                ))
            }
        }
    }
}

/// `compact`, mid-turn history management.
pub struct CompactTool;

#[async_trait]
impl Tool for CompactTool {
    fn name(&self) -> &str {
        COMPACT_TOOL_NAME
    }

    fn description(&self) -> &str {
        "With no arguments or action=summarize, summarize older history mid-turn only past 60% context. \
         At any fill, action=list shows native tool result ids, names and byte sizes \
         newest first (pass next_offset as offset for more). action=forget with ids \
         replaces only those results with placeholders in live context, not on disk. Use ids=[] except for forget, offset=0 except for pagination."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["list", "forget", "summarize"]},
                "offset": {"type": "integer", "minimum": 0},
                "ids": {"type": "array", "items": {"type": "string"}, "maxItems": PAGE}
            },
            "additionalProperties": false
        })
    }

    fn access(&self) -> ToolAccess {
        // History-only: no project files, no shell. Stays available in plan mode
        // so a long investigation can shed weight before exit_plan.
        ToolAccess::ReadOnly
    }

    async fn execute(&self, _args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        // The parent agent loop intercepts this name before execute.
        // Other surfaces (subagent loop, direct registry, MCP serve) cannot.
        Ok(ToolOutput::error(
            "compact runs only in the main agent loop; stay lean and finish \
             with a short report instead",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::ToolContext;

    #[tokio::test]
    async fn direct_execute_explains_the_intercept() {
        let tool = CompactTool;
        let ctx = ToolContext::new(std::env::temp_dir());
        let out = tool.execute(json!({}), &ctx).await.unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("main agent loop"), "{}", out.content);
    }

    #[test]
    fn strict_provider_defaults() {
        assert!(matches!(
            Selection::parse(json!({"action":"list","offset":0,"ids":[]})),
            Some(Selection::List { offset: 0 })
        ));
        assert!(matches!(
            Selection::parse(json!({"action":"forget","offset":0,"ids":["x"]})),
            Some(Selection::Forget { .. })
        ));
        assert!(Selection::parse(json!({"action":"forget","offset":1,"ids":["x"]})).is_none());
    }

    #[test]
    fn invalid_selections_never_partially_forget() {
        let mut history = vec![
            ChatMessage::tool_result("a", "execute", "Error: details"),
            ChatMessage::tool_result("b", "execute", "one"),
            ChatMessage::tool_result("b", "execute", "two"),
            ChatMessage::new(
                Role::User,
                vec![ContentBlock::tool_result("x", "execute", "user")],
            ),
        ];
        for ids in [
            vec![],
            vec!["a", "a"],
            vec!["a", "missing"],
            vec!["a", "b"],
            vec!["a", "x"],
        ] {
            let selection: Selection =
                serde_json::from_value(json!({"action":"forget", "ids":ids})).unwrap();
            assert!(selection.apply(&mut history).is_error);
        }
        assert_eq!(history[0].text(), "Error: details");
        assert_eq!(history[3].text(), "user");
        assert!(
            serde_json::from_value::<Selection>(json!({"action":"list", "ids":["a"]})).is_err()
        );
        let selection = Selection::Forget {
            ids: vec!["a".into()],
        };
        assert!(!selection.apply(&mut history).is_error);
        assert_eq!(history[0].text(), FAILED);
        let page = Selection::List { offset: 0 }.apply(&mut history);
        assert_eq!(
            serde_json::from_str::<Value>(&page.content).unwrap()["results"],
            json!([])
        );
    }

    #[test]
    fn compact_is_read_only_for_plan_mode() {
        assert_eq!(CompactTool.access(), ToolAccess::ReadOnly);
    }
}
