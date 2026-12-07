//! Digging the one JSON object or unified diff a planning turn asked for out
//! of whatever the model actually replied: prose, fences, `<think>` blocks.

use anyhow::{Context, Result};
use serde_json::Value;

/// Find the first JSON object in a model reply, tolerating prose,
/// `<think>` blocks, and code fences around it.
pub(super) fn extract_json_object(text: &str) -> Result<Value> {
    let text = strip_thinking(text);
    for block in fenced_blocks(&text) {
        if let Some(value) = first_json_object(&block) {
            return Ok(value);
        }
    }
    first_json_object(&text).context("no JSON object found in the model's reply")
}

/// Scan for `{` and try to parse one JSON object starting there (trailing
/// text after the object is fine).
fn first_json_object(text: &str) -> Option<Value> {
    let mut start = 0;
    let mut attempts = 0;
    while let Some(offset) = text[start..].find('{') {
        let index = start + offset;
        let mut iter = serde_json::Deserializer::from_str(&text[index..]).into_iter::<Value>();
        if let Some(Ok(value)) = iter.next()
            && value.is_object()
        {
            return Some(value);
        }
        start = index + 1;
        attempts += 1;
        if attempts >= 50 {
            break;
        }
    }
    None
}

/// Contents of ``` fenced blocks, with a short language tag line stripped.
fn fenced_blocks(text: &str) -> Vec<String> {
    text.split("```")
        .enumerate()
        .filter(|(i, _)| i % 2 == 1)
        .map(|(_, block)| match block.split_once('\n') {
            Some((first, rest)) if first.trim().len() <= 20 && !first.contains('{') => {
                rest.to_string()
            }
            _ => block.to_string(),
        })
        .collect()
}

/// Remove `<think>`/`<thinking>` blocks some models emit inline.
fn strip_thinking(text: &str) -> String {
    let mut out = text.to_string();
    for tag in ["think", "thinking"] {
        let open = format!("<{tag}>");
        let close = format!("</{tag}>");
        while let Some(start) = out.find(&open) {
            match out[start..].find(&close) {
                Some(end) => out.replace_range(start..start + end + close.len(), ""),
                None => {
                    out.truncate(start);
                    break;
                }
            }
        }
    }
    out
}

/// Extract a unified diff from a model reply: a ```diff fenced block, or a
/// bare diff starting at the first `diff --git` / `--- ` line.
pub(super) fn extract_diff(text: &str) -> Option<String> {
    let text = strip_thinking(text);
    for block in fenced_blocks(&text) {
        let block = block.trim();
        if looks_like_diff(block) {
            return Some(format!("{block}\n"));
        }
    }

    let mut index = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_end();
        if trimmed.starts_with("diff --git") || trimmed.starts_with("--- ") {
            let candidate = text[index..].trim_end().trim_end_matches("```").trim_end();
            if looks_like_diff(candidate) {
                return Some(format!("{candidate}\n"));
            }
        }
        index += line.len();
    }
    None
}

fn looks_like_diff(text: &str) -> bool {
    let mut has_header = false;
    let mut has_hunk = false;
    for line in text.lines() {
        if line.starts_with("--- ") || line.starts_with("diff --git") {
            has_header = true;
        }
        if line.starts_with("@@") {
            has_hunk = true;
        }
    }
    has_header && has_hunk
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_thinking_blocks() {
        let text = "<think>secret plan</think>{\"a\":1}";
        assert_eq!(strip_thinking(text), "{\"a\":1}");
        let unterminated = "<think>never closed";
        assert_eq!(strip_thinking(unterminated), "");
    }

    #[test]
    fn extracts_json_from_fenced_reply_with_prose() {
        let reply = "Here you go:\n```json\n{\"channel\":\"skill\",\"name\":\"x\",\"body\":\"b\"}\n```\nDone.";
        let value = extract_json_object(reply).unwrap();
        assert_eq!(value["channel"], "skill");
    }

    #[test]
    fn extracts_bare_json_with_trailing_text() {
        let reply = "{\"channel\":\"subagent\",\"name\":\"r\",\"description\":\"d\",\"system_prompt\":\"p\"} hope that helps";
        let value = extract_json_object(reply).unwrap();
        assert_eq!(value["channel"], "subagent");
    }

    #[test]
    fn extracts_diff_from_fenced_block() {
        let reply = "Sure:\n```diff\n--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1,2 +1,2 @@\n-old\n+new\n```\n";
        let diff = extract_diff(reply).unwrap();
        assert!(diff.starts_with("--- a/src/main.rs"));
        assert!(diff.ends_with('\n'));
        assert!(diff.contains("@@ -1,2 +1,2 @@"));
    }

    #[test]
    fn extracts_bare_diff() {
        let reply = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n";
        let diff = extract_diff(reply).unwrap();
        assert!(diff.starts_with("diff --git"));
    }

    #[test]
    fn rejects_non_diff_text() {
        assert!(extract_diff("no patch here, sorry").is_none());
    }
}
