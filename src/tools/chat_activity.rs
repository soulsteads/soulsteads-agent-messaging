//! Bounded, per-turn tool activity shared by the Mattermost and Matrix renderers.
use serde_json::{Value, json};

use super::{Presenter, is_console_tool, telegram_shell_preview, utf16_prefix};

// The smallest platform limit is Discord's 2,000-character payload. Four
// bounded rows fit even after Markdown escaping, including literal punctuation.
const ROWS_PER_POST: usize = 4;
const MAX_ROWS: usize = 64;
const PREVIEW_LIMIT: usize = 144;

#[derive(Default)]
pub(super) struct ChatActivity {
    pub(super) hide_commands: bool,
    rows: Vec<(String, Value)>,
}

impl ChatActivity {
    /// Update the activity notice without interpreting tool output as a preview.
    pub(super) fn update(&mut self, presenter: &mut Presenter, update: &Value) -> Vec<Value> {
        let label = update["name"]
            .as_str()
            .or_else(|| update["title"].as_str())
            .unwrap_or("");
        let terminal =
            update["nativeOpenCodeShell"] == true || is_console_tool(&update["kind"], label);
        let Some(id) = update["toolCallId"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 1024 && !id.chars().any(char::is_control))
        else {
            return vec![];
        };
        let position = self.rows.iter().position(|(key, _)| key == id);
        let previous = position.map(|index| &self.rows[index].1);
        let terminal = terminal || previous.is_some_and(|row| row["kind"] == "terminal");
        if position.is_none() && self.rows.len() >= MAX_ROWS {
            return vec![];
        }
        let row = if terminal {
            let status = previous
                .and_then(|row| row["status"].as_str())
                .unwrap_or("pending");
            let status = if matches!(status, "completed" | "failed") {
                status
            } else if let Some(outcome @ ("completed" | "failed" | "unreported")) =
                update["nativeOpenCodeShellOutcome"].as_str()
            {
                outcome
            } else if status == "unreported" {
                status
            } else {
                match update["status"].as_str() {
                    // ACP adapters such as Codex and Pi can report the
                    // process exit separately from the tool item lifecycle.
                    Some("completed")
                        if update["rawOutput"]["exitCode"]
                            .as_i64()
                            .is_some_and(|exit| exit != 0) =>
                    {
                        "failed"
                    }
                    Some("completed") => "completed",
                    Some("failed") => "failed",
                    Some("running" | "in_progress") => "running",
                    _ => status,
                }
            };
            let parsed;
            let arguments =
                if let Some(raw) = update["rawInput"].as_str().filter(|raw| raw.len() <= 8192) {
                    parsed = serde_json::from_str(raw).unwrap_or(Value::Null);
                    &parsed
                } else {
                    &update["rawInput"]
                };
            let command = ["command", "cmd", "code"]
                .iter()
                .find_map(|key| arguments[*key].as_str().filter(|text| !text.is_empty()));
            // Withheld input must not fall back to a raw adapter title or to an
            // earlier preview if new input explicitly supplied a different value.
            let preview = if self.hide_commands {
                None
            } else if let Some(command) = command {
                safe_shell_preview(command)
            } else {
                previous
                    .and_then(|row| row["command"].as_str())
                    .map(str::to_owned)
            };
            json!({"kind":"terminal","status":status,"command":preview})
        } else {
            let notices = presenter.update(update);
            let Some(text) = notices.first().and_then(|event| event["message"].as_str()) else {
                return vec![];
            };
            let prefix = utf16_prefix(text, 80);
            let text = if prefix.len() < text.len() {
                format!("{prefix}…")
            } else {
                prefix.to_owned()
            };
            json!({"kind":"notice","text":text})
        };
        if previous == Some(&row) {
            return vec![];
        }
        let index = if let Some(index) = position {
            self.rows[index].1 = row;
            index
        } else {
            self.rows.push((id.to_owned(), row));
            self.rows.len() - 1
        };
        vec![self.page(index / ROWS_PER_POST, "activity")]
    }

    pub(super) fn finish(&mut self) -> Vec<Value> {
        let mut changed = std::collections::BTreeSet::new();
        for (index, (_, row)) in self.rows.iter_mut().enumerate() {
            if row["kind"] == "terminal"
                && matches!(row["status"].as_str(), Some("pending" | "running"))
            {
                row["status"] = "unreported".into();
                changed.insert(index / ROWS_PER_POST);
            }
        }
        changed
            .into_iter()
            .map(|page| self.page(page, "activity_update"))
            .collect()
    }

    fn page(&self, page: usize, event_type: &str) -> Value {
        let rows = self
            .rows
            .iter()
            .skip(page * ROWS_PER_POST)
            .take(ROWS_PER_POST)
            .map(|(_, row)| row)
            .collect::<Vec<_>>();
        json!({
            "type":event_type,
            "activityId":format!("chat-tools:{page}"),
            "message":"Tool activity",
            "toolPresentation":{"kind":"chat_tool_activity","rows":rows}
        })
    }
}

/// Only these fields are permitted to cross the grouped rendering boundary.
pub(crate) enum DisplayRow<'a> {
    Terminal {
        status: &'static str,
        command: Option<&'a str>,
    },
    Notice(&'a str),
}

pub(crate) fn display_rows(presentation: &Value) -> Option<impl Iterator<Item = DisplayRow<'_>>> {
    if presentation["kind"] != "chat_tool_activity" {
        return None;
    }
    Some(
        presentation["rows"]
            .as_array()?
            .iter()
            .take(ROWS_PER_POST)
            .filter_map(|row| match row["kind"].as_str()? {
                "terminal" => {
                    let status = match row["status"].as_str() {
                        Some("running") => "running",
                        Some("completed") => "completed",
                        Some("failed") => "failed",
                        Some("unreported") => "outcome unavailable",
                        _ => "pending",
                    };
                    let command = row["command"].as_str().filter(|text| !text.is_empty());
                    Some(DisplayRow::Terminal { status, command })
                }
                "notice" => row["text"]
                    .as_str()
                    .filter(|text| !text.is_empty())
                    .map(DisplayRow::Notice),
                _ => None,
            }),
    )
}

/// Fail closed: shell text can carry a secret without a recognizable pattern.
/// Only exact no-argument commands and constrained, known-safe argument forms
/// are shown. The remainder of a multiline command is never displayed.
fn safe_shell_preview(command: &str) -> Option<String> {
    let line = command.split(['\n', '\r']).next()?.trim_matches(' ');
    if line.len() > 4096 || !line.is_ascii() || line.chars().any(char::is_control) {
        return None;
    }
    let mut words = line.split_ascii_whitespace();
    let safe = match (words.next(), words.next()) {
        (Some("true" | "false" | "pwd"), None) => true,
        (Some("printf"), Some("hello" | "'hello'" | "\"hello\"")) => words.next().is_none(),
        (Some("git"), Some("status")) => {
            words.all(|flag| matches!(flag, "--short" | "-s" | "--branch" | "-b" | "--porcelain"))
        }
        _ => telegram_shell_preview(line).is_some(),
    };
    if !safe {
        return None;
    }
    let preview = utf16_prefix(line, PREVIEW_LIMIT);
    Some(
        if preview.len() < line.len() || command.contains(['\n', '\r']) {
            format!("{}…", preview.trim_end())
        } else {
            preview.to_owned()
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_label_calls_keep_identity_and_no_outcome_is_invented() {
        let mut group = ChatActivity::default();
        let mut legacy = Presenter::new(json!({"mode":"events"}));
        for (id, command) in [("a", "false"), ("b", "false"), ("c", "false")] {
            group.update(
                &mut legacy,
                &json!({
                    "sessionUpdate":"tool_call","toolCallId":id,"title":"bash","kind":"execute",
                    "status":"in_progress","rawInput":{"command":command}
                }),
            );
        }
        let a = json!({"sessionUpdate":"tool_call_update","toolCallId":"a","status":"completed",
            "nativeOpenCodeShellOutcome":"failed"});
        let b = json!({"sessionUpdate":"tool_call_update","toolCallId":"b","status":"completed",
            "nativeOpenCodeShellOutcome":"unreported"});
        group.update(&mut legacy, &a);
        let events = group.update(&mut legacy, &b);
        let event = &events[0];
        assert_eq!(event["activityId"], "chat-tools:0");
        let rows = event["toolPresentation"]["rows"].as_array().unwrap();
        assert_eq!(
            rows.iter()
                .map(|row| row["status"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["failed", "unreported", "running"]
        );
        assert!(rows.iter().all(|row| row["command"] == "false"));
        assert!(!event.to_string().contains("rawInput"));
        assert!(group.update(&mut legacy, &a).is_empty());
        let settled = group.finish();
        assert_eq!(settled.len(), 1);
        assert_eq!(settled[0]["activityId"], event["activityId"]);
        assert_eq!(settled[0]["type"], "activity_update");
        assert_eq!(
            settled[0]["toolPresentation"]["rows"][0]["status"],
            "failed"
        );
        assert_eq!(
            settled[0]["toolPresentation"]["rows"][2]["status"],
            "unreported"
        );
        assert!(group.finish().is_empty());
    }

    #[test]
    fn grouped_shell_preserves_the_output_selector() {
        for (selector, visible) in [("bash", true), ("read", false)] {
            let mut presenter = super::super::TurnPresenter::new(
                json!({"mode":"events","showOutputFor":[selector]}),
                "mattermost",
                Value::Null,
            )
            .with_chat_tool_groups(Some(true));
            presenter.update(&json!({
                "sessionUpdate":"tool_call","toolCallId":"fixture","title":"bash","kind":"execute",
                "status":"in_progress","rawInput":{"command":"printf hello"}
            }));
            let events = presenter.update(&json!({
                "sessionUpdate":"tool_call_update","toolCallId":"fixture","title":"bash","status":"completed",
                "rawOutput":{"output":"selected stdout fixture"}
            }));
            assert!(
                events
                    .iter()
                    .any(|event| event["toolPresentation"]["rows"][0]["status"] == "completed")
            );
            assert_eq!(
                events.iter().any(|event| event["type"] == "response"
                    && event["text"] == "selected stdout fixture"),
                visible
            );
            assert!(!events.iter().any(|event| event["toolPresentation"]["kind"]
                == "chat_tool_activity"
                && event.to_string().contains("selected stdout fixture")));
        }
    }

    #[test]
    fn hidden_previews_stay_hidden_across_page_updates() {
        let mut legacy = Presenter::new(json!({}));
        let mut group = ChatActivity {
            hide_commands: true,
            ..Default::default()
        };
        for i in 0..5 {
            let events = group.update(
                &mut legacy,
                &json!({
                    "sessionUpdate":"tool_call","toolCallId":format!("id-{i}"),"kind":"execute",
                    "status":"in_progress","rawInput":{"command":"printf hello"}
                }),
            );
            assert_eq!(
                events[0]["activityId"],
                if i < 4 {
                    "chat-tools:0"
                } else {
                    "chat-tools:1"
                }
            );
            assert!(!events[0].to_string().contains("printf hello"));
        }
        let edits = group.finish();
        assert_eq!(edits.len(), 2);
        assert!(edits.iter().all(|event| {
            event["toolPresentation"]["rows"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["status"] == "unreported" && row["command"].is_null())
        }));
    }

    #[test]
    fn allowlisted_commands_never_echo_credentials_or_other_operational_arguments() {
        for secret in [
            "curl -H 'Authorization: Bearer fixture-secret' https://example.invalid",
            "GH_TOKEN=fixture-secret gh pr list",
            "gh pr list --repo https://example.invalid/private",
            "echo fixture-secret",
            "printf `fixture-secret`",
            "git status && printf fixture-secret",
            "git status\u{001b}",
        ] {
            assert_eq!(safe_shell_preview(secret), None, "{secret}");
        }
        assert_eq!(
            safe_shell_preview("printf hello").as_deref(),
            Some("printf hello")
        );
        assert_eq!(safe_shell_preview("false").as_deref(), Some("false"));
        assert_eq!(
            safe_shell_preview("git status\necho fixture-secret").as_deref(),
            Some("git status…")
        );
        let long = format!("git status{}", " --short".repeat(45));
        let bounded = safe_shell_preview(&long).unwrap();
        assert_eq!(bounded.chars().filter(|ch| *ch == '…').count(), 1);
        assert!(bounded.len() <= PREVIEW_LIMIT + '…'.len_utf8());
    }
}
