//! Bounded, per-turn tool activity shared by the chat connectors.
use serde_json::{Value, json};
use std::{borrow::Cow, collections::BTreeSet, sync::OnceLock};

use super::{Presenter, is_console_tool, utf16_prefix};

// The smallest platform limit is Discord's 2,000-character payload. Four
// bounded rows fit even after Markdown escaping, including literal punctuation.
const ROWS_PER_POST: usize = 4;
const MAX_ROWS: usize = 64;
const PREVIEW_LIMIT: usize = 144;

#[derive(Clone, PartialEq)]
enum RowKey {
    Call(String),
    RepeatedTool(String),
    Vacant,
}

#[derive(Default)]
pub(super) struct ChatActivity {
    pub(super) hide_commands: bool,
    rows: Vec<(RowKey, Value)>,
}

impl ChatActivity {
    /// Update the activity notice without interpreting tool output as a preview.
    pub(super) fn update(&mut self, presenter: &mut Presenter, update: &Value) -> Vec<Value> {
        let label = update["name"]
            .as_str()
            .or_else(|| update["title"].as_str())
            .unwrap_or("");
        let Some(id) = update["toolCallId"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 1024 && !id.chars().any(char::is_control))
        else {
            return vec![];
        };
        let mut key = RowKey::Call(id.to_owned());
        let call_position = self
            .rows
            .iter()
            .position(|(candidate, _)| *candidate == key);
        let previous = call_position.map(|index| &self.rows[index].1);
        let parsed;
        let arguments = if let Some(raw) = update["rawInput"].as_str().filter(|raw| raw.len() <= 8192) {
            parsed = serde_json::from_str(raw).unwrap_or(Value::Null);
            &parsed
        } else {
            &update["rawInput"]
        };
        // Explicit native MCP metadata outranks shell-looking names on
        // every grouped connector. Preserve it across sparse completion.
        let named_mcp = super::native_tool_name(arguments).is_some()
            || presenter.entries.iter().any(|entry| {
                entry["id"] == id && entry["native_tool"].is_string()
            });
        let terminal = !named_mcp
            && (update["nativeOpenCodeShell"] == true
                || is_console_tool(&update["kind"], label)
                || previous.is_some_and(|row| row["kind"] == "terminal"));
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
            let command = ["command", "cmd", "code"]
                .iter()
                .find_map(|key| arguments[*key].as_str());
            // Withheld input must not fall back to a raw adapter title or to an
            // earlier preview if new input explicitly supplied a different value.
            let preview = if self.hide_commands {
                None
            } else if let Some(command) = command {
                literal_command_preview(command)
            } else {
                previous
                    .and_then(|row| row["command"].as_str())
                    .map(str::to_owned)
            };
            json!({"kind":"terminal","status":status,"command":preview})
        } else {
            let notices = presenter.update(update);
            let Some(notice) = notices.first() else {
                return vec![];
            };
            let presentation = &notice["toolPresentation"];
            if let Some(count) = presentation["repeatCount"].as_u64()
                && let Some(first) = notice["activityId"].as_str()
                && let Some(label) = presentation["tool"].as_str()
            {
                key = RowKey::RepeatedTool(first.to_owned());
                let status = match presentation["status"].as_str() {
                    Some("completed") => "completed",
                    Some("failed") => "failed",
                    _ => "running",
                };
                let mut row = json!({
                    "kind":"notice","emphasized":true,"repeatLabel":bounded_notice(label),
                    "repeatCount":count,"status":status,
                    "repeatHasFailure":presentation["repeatHasFailure"] == true
                });
                set_repeated_notice_text(&mut row);
                row
            } else {
                let Some(text) = notice["message"].as_str() else {
                    return vec![];
                };
                if presentation["standardNotice"] == true {
                    // `hermes` appends its legacy failure line. In a grouped
                    // notice the explicit status is shown on the same row.
                    let label = bounded_notice(text.strip_suffix("\n⚠️ failed").unwrap_or(text));
                    let status = match previous.and_then(|row| row["status"].as_str()) {
                        Some(status @ ("completed" | "failed")) => status,
                        _ => match presentation["status"].as_str() {
                            Some(status @ ("completed" | "failed")) => status,
                            Some("pending") => "pending",
                            _ => "running",
                        },
                    };
                    let mut row = json!({"kind":"notice","label":label,"status":status});
                    set_standard_notice_text(&mut row);
                    row
                } else {
                    json!({"kind":"notice","text":bounded_notice(text)})
                }
            }
        };
        let mut position = self
            .rows
            .iter()
            .position(|(candidate, _)| *candidate == key);
        let mut changed = BTreeSet::new();
        if matches!(key, RowKey::RepeatedTool(_))
            && let Some(provisional) = call_position
        {
            if position.is_some() {
                // The call joined an existing repeated-tool row. Keep other
                // slots fixed so already published page IDs do not shift.
                self.rows[provisional] = (RowKey::Vacant, Value::Null);
                changed.insert(provisional / ROWS_PER_POST);
            } else {
                // The first named update promotes the provisional row in place.
                self.rows[provisional].0 = key.clone();
                position = Some(provisional);
            }
        }
        if let Some(index) = position {
            let previous = &self.rows[index].1;
            if *previous != row {
                // A known failure can change the state while the heading
                // stays "running". Save it without a redundant edit.
                if !row["repeatCount"].is_u64() || previous["text"] != row["text"] {
                    changed.insert(index / ROWS_PER_POST);
                }
                self.rows[index].1 = row;
            }
        } else if let Some(index) = self.rows.iter().position(|(key, _)| *key == RowKey::Vacant) {
            self.rows[index] = (key, row);
            changed.insert(index / ROWS_PER_POST);
        } else if self.rows.len() < MAX_ROWS {
            let index = self.rows.len();
            self.rows.push((key, row));
            changed.insert(index / ROWS_PER_POST);
        }
        changed
            .into_iter()
            .map(|page| self.page(page, "activity"))
            .collect()
    }

    pub(super) fn finish(&mut self) -> Vec<Value> {
        let mut changed = BTreeSet::new();
        for (index, (_, row)) in self.rows.iter_mut().enumerate() {
            if matches!(row["status"].as_str(), Some("pending" | "running")) {
                if row["kind"] == "terminal" {
                    row["status"] = "unreported".into();
                } else if row["repeatCount"].is_u64() {
                    row["status"] = "unreported".into();
                    set_repeated_notice_text(row);
                } else if row["label"].is_string() {
                    row["status"] = "unreported".into();
                    set_standard_notice_text(row);
                } else {
                    continue;
                }
                changed.insert(index / ROWS_PER_POST);
            }
        }
        changed
            .into_iter()
            .map(|page| self.page(page, "activity_update"))
            .collect()
    }

    fn page(&self, page: usize, event_type: &str) -> Value {
        let rows: Vec<_> = self
            .rows
            .iter()
            .skip(page * ROWS_PER_POST)
            .take(ROWS_PER_POST)
            .filter_map(|(key, row)| (*key != RowKey::Vacant).then_some(row))
            .collect();
        // Connectors cannot post an empty body. Clear a now-empty page via
        // a neutral edit, never by leaving the provisional outcome visible.
        let empty = json!({"kind":"notice","text":"Tool activity consolidated."});
        let rows = if rows.is_empty() { vec![&empty] } else { rows };
        json!({
            "type":event_type,
            "activityId":format!("chat-tools:{page}"),
            "message":"Tool activity",
            "toolPresentation":{"kind":"chat_tool_activity","rows":rows}
        })
    }
}

fn set_standard_notice_text(row: &mut Value) {
    let status = match row["status"].as_str() {
        Some("completed") => "completed",
        Some("failed") => "failed",
        Some("unreported") => "outcome unavailable",
        Some("pending") => "pending",
        _ => "running",
    };
    row["text"] = format!("{} — {status}", super::string(row, "label")).into();
}

fn set_repeated_notice_text(row: &mut Value) {
    let mut heading = super::string(row, "repeatLabel").to_owned();
    if let Some(count) = row["repeatCount"].as_u64().filter(|count| *count > 1) {
        heading.push_str(&format!(" ({count}x)"));
    }
    let status = match row["status"].as_str() {
        Some("completed") => "completed",
        Some("failed") => "failed",
        Some("unreported") if row["repeatHasFailure"] == true => {
            "failed; some outcomes unavailable"
        }
        Some("unreported") => "outcome unavailable",
        _ => "running",
    };
    row["text"] = super::rich_tool_header(&heading, status).into();
}

fn bounded_notice(text: &str) -> String {
    let prefix = utf16_prefix(text, 80);
    if prefix.len() < text.len() {
        format!("{prefix}…")
    } else {
        prefix.to_owned()
    }
}

/// Only these fields are permitted to cross the grouped rendering boundary.
pub(crate) enum DisplayRow<'a> {
    Terminal {
        status: &'static str,
        command: Option<&'a str>,
    },
    Notice {
        text: &'a str,
        emphasized: bool,
    },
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
                    .map(|text| DisplayRow::Notice {
                        text,
                        emphasized: row["emphasized"] == true,
                    }),
                _ => None,
            }),
    )
}

/// Recognize only a single, explicitly quoted argument to a familiar shell.
/// This is display-only lexical decoding, never shell execution/evaluation.
/// Extra args, operators, concatenated quotes or expansions are ambiguous;
/// keep the reported invocation intact in those cases.
fn simple_shell_payload(command: &str) -> Option<String> {
    let (launcher, rest) = command.trim_matches(' ').split_once(' ')?;
    let shell = launcher.rsplit('/').next()?;
    if !matches!(shell, "bash" | "sh" | "dash" | "zsh" | "ksh")
        || !matches!(launcher.strip_suffix(shell)?, "" | "/bin/" | "/usr/bin/" | "/usr/local/bin/" | "/opt/homebrew/bin/")
    {
        return None;
    }
    let (flags, payload) = rest.trim_start_matches(' ').split_once(' ')?;
    if !matches!(flags, "-c" | "-lc" | "-cl") {
        return None;
    }
    let payload = payload.trim_matches(' ');
    if let Some(inner) = payload.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        return (!inner.contains('\'')).then(|| inner.to_owned());
    }
    let inner = payload.strip_prefix('"')?.strip_suffix('"')?;
    let mut decoded = String::new();
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        match ch {
            // An unescaped expansion or intermediate closing quote is not
            // a literal argument. Do not guess its executed contents.
            '"' | '$' | '`' => return None,
            '\\' => {
                let next = chars.next()?;
                match next {
                    '"' | '\\' | '$' | '`' => decoded.push(next),
                    '\n' | '\r' => return None,
                    _ => { decoded.push('\\'); decoded.push(next); }
                }
            }
            _ => decoded.push(ch),
        }
    }
    Some(decoded)
}

/// Best-effort display-only filter for common credential-bearing arguments.
/// Cut at the start of the first recognizable value and mask the remainder:
/// shell values may contain quoted spaces, escapes or multiple words. Guessing
/// their end risks displaying part of a secret. Never evaluate command input,
/// and do not alter real execution, output selection or other tool arguments.
pub(super) fn redact_credential_preview(line: &str) -> Cow<'_, str> {
    static ASSIGNMENT_OR_FLAG: OnceLock<regex::Regex> = OnceLock::new();
    static AUTH_HEADER: OnceLock<regex::Regex> = OnceLock::new();
    static USERINFO: OnceLock<regex::Regex> = OnceLock::new();
    static BASIC_AUTH_FLAG: OnceLock<regex::Regex> = OnceLock::new();
    static JSON_FIELD: OnceLock<regex::Regex> = OnceLock::new();
    let json_field = JSON_FIELD.get_or_init(|| {
        regex::Regex::new(r#"(?i)["'](?:[a-z0-9]+[_-])*(?:api[_-]?key|access[_-]?key(?:[_-]?id)?|secret[_-]?key|api[_-]?token|access[_-]?token|auth[_-]?token|refresh[_-]?token|client[_-]?secret|password|passwd|token|secret|credential|key)["']\s*:\s*"#)
            .expect("valid JSON credential field pattern")
    });
    let assignment_or_flag = ASSIGNMENT_OR_FLAG.get_or_init(|| {
        regex::Regex::new(r#"(?ix)(?:^|[\s;'"|&()?])\s*(?:(?:[a-z0-9]+[_-])*(?:api[_-]?key|access[_-]?key(?:[_-]?id)?|secret[_-]?key|api[_-]?token|access[_-]?token|auth[_-]?token|refresh[_-]?token|client[_-]?secret|password|passwd|token|secret|credential)\s*=\s*|(?:[a-z0-9]+[_-])+key\s*=\s*|--(?:api[_-]?key|access[_-]?key(?:[_-]?id)?|secret[_-]?key|api[_-]?token|access[_-]?token|auth[_-]?token|refresh[_-]?token|client[_-]?secret|password|passwd|token|secret|credential|authorization)(?:\s*=\s*|\s+))"#).expect("valid credential marker pattern")
    });
    let auth_header = AUTH_HEADER.get_or_init(|| {
        regex::Regex::new(
            r"(?i)\b(?:(?:proxy-)?authorization|(?:x-)?(?:api-key|auth-token|access-token)|(?:set-)?cookie)\s*:\s*",
        )
        .expect("valid authorization marker pattern")
    });
    let userinfo = USERINFO.get_or_init(|| {
        regex::Regex::new(r#"(?i)[a-z][a-z0-9+.-]*://(?P<userinfo>[^\s/?#@'"]+@)"#)
            .expect("valid embedded credential pattern")
    });
    let basic_auth = BASIC_AUTH_FLAG.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)(?:^|[\s;'"|&()])(?:--user|-u)(?:=|\s+)(?P<value>['"]?[^\s:'"]+:[^\s'"]+)"#,
        )
        .expect("valid basic-auth flag pattern")
    });
    let cut = [
        assignment_or_flag.find(line).map(|found| found.end()),
        basic_auth
            .captures(line)
            .and_then(|matched| matched.name("value"))
            .map(|found| found.start()),
        auth_header.find(line).map(|found| found.end()),
        json_field.find(line).map(|found| found.end()),
        userinfo
            .captures(line)
            .and_then(|matched| matched.name("userinfo"))
            .map(|found| found.start()),
    ]
    .into_iter()
    .flatten()
    .min();
    if let Some(cut) = cut {
        Cow::Owned(format!("{}[redacted]", &line[..cut]))
    } else {
        Cow::Borrowed(line)
    }
}

/// Grouped command previews intentionally show input, not tool results.
/// Keep only the first display line and reject terminal/bidi control text.
pub(super) fn literal_command_preview(command: &str) -> Option<String> {
    let payload = simple_shell_payload(command);
    let command = payload.as_deref().unwrap_or(command);
    let split = ['\n', '\r', '\u{0085}', '\u{2028}', '\u{2029}'];
    let line = command.split(split).next()?.trim_matches(' ');
    if line.is_empty()
        || line.chars().any(|ch| {
            ch.is_control()
                || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{206f}')
        })
    {
        return None;
    }
    let sanitized = redact_credential_preview(line);
    let line = sanitized.as_ref();
    let bounded = utf16_prefix(line, PREVIEW_LIMIT);
    Some(if bounded.len() < line.len() || command.contains(split) {
        format!("{}…", bounded.trim_end())
    } else {
        bounded.to_owned()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_tool_rows_keep_status_and_settle_interrupted_calls() {
        let mut presenter = Presenter::new(json!({"mode":"events"}));
        presenter.grouped_tool_repeats = true;
        let mut group = ChatActivity::default();
        let running = group.update(
            &mut presenter,
            &json!({
                "sessionUpdate":"tool_call", "toolCallId":"read-1", "kind":"read",
                "title":"Reading file.txt", "status":"in_progress"
            }),
        );
        assert_eq!(
            running[0]["toolPresentation"]["rows"][0]["status"],
            "running"
        );
        let failed = group.update(
            &mut presenter,
            &json!({
                "sessionUpdate":"tool_call_update", "toolCallId":"read-1",
                "title":"Read file.txt", "status":"failed"
            }),
        );
        assert_eq!(failed[0]["toolPresentation"]["rows"][0]["status"], "failed");
        assert_eq!(
            failed[0]["toolPresentation"]["rows"][0]["text"],
            "📖 Reading — failed"
        );

        group.update(
            &mut presenter,
            &json!({
                "sessionUpdate":"tool_call", "toolCallId":"search-1", "kind":"search",
                "title":"Searching", "status":"in_progress"
            }),
        );
        let settled = group.finish();
        assert_eq!(settled.len(), 1);
        assert_eq!(
            settled[0]["toolPresentation"]["rows"][1]["status"],
            "unreported"
        );
        assert_eq!(
            settled[0]["toolPresentation"]["rows"][1]["text"],
            "🔎 Searching files — outcome unavailable"
        );
    }

    #[test]
    fn additional_acp_operations_use_labels_without_disclosing_raw_input() {
        for (kind, label) in [
            ("delete", "Deleting"),
            ("move", "Moving"),
            ("fetch", "Fetching"),
            ("think", "Planning"),
            ("switch_mode", "Switching mode"),
        ] {
            let mut presenter = Presenter::new(json!({"mode":"events","showArguments":true}));
            presenter.grouped_tool_repeats = true;
            let mut group = ChatActivity::default();
            let pages = group.update(
                &mut presenter,
                &json!({
                    "sessionUpdate":"tool_call","toolCallId":"fixture","kind":kind,
                    "title":"sensitive-title","status":"pending",
                    "rawInput":{"content":"sensitive-content"}
                }),
            );
            let rows = &pages[0]["toolPresentation"]["rows"];
            assert!(
                rows.to_string().contains(&format!("{label} — pending")),
                "{rows}"
            );
            assert!(!rows.to_string().contains("sensitive-"));
        }
    }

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

    fn sparse_call(id: &str) -> Value {
        json!({"sessionUpdate":"tool_call","toolCallId":id,"status":"in_progress"})
    }

    fn named_call(id: &str, kind: &str, status: &str) -> Value {
        json!({"sessionUpdate":"tool_call_update","toolCallId":id,"status":status,
            "rawInput":{"type":kind,"server":"fixture","namespace":"fixture","tool":"lookup"}})
    }

    #[test]
    fn named_completion_replaces_the_provisional_row_before_turn_settlement() {
        for kind in ["mcpToolCall", "dynamicToolCall"] {
            let mut presenter = super::super::TurnPresenter::new(
                json!({"mode":"events"}),
                "mattermost",
                Value::Null,
            )
            .with_chat_tool_groups(Some(true));
            let started = presenter.update(&sparse_call("call"));
            assert_eq!(
                started[0]["toolPresentation"]["rows"][0]["text"],
                "⚙️ Tool — running"
            );

            let completed = presenter.update(&named_call("call", kind, "completed"));
            assert_eq!(completed[0]["activityId"], started[0]["activityId"]);
            let rows = completed[0]["toolPresentation"]["rows"].as_array().unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["text"], "⚙️ lookup — completed");
            assert!(
                presenter.finish().is_empty(),
                "completed call must not settle twice"
            );
        }
    }

    #[test]
    fn sparse_completion_keeps_the_promoted_repeat_identity() {
        let mut presenter = Presenter::new(json!({"mode":"events"}));
        presenter.grouped_tool_repeats = true;
        let mut group = ChatActivity::default();
        let started = group.update(&mut presenter, &sparse_call("call"));
        let named = group.update(
            &mut presenter,
            &named_call("call", "mcpToolCall", "in_progress"),
        );
        assert_eq!(named[0]["activityId"], started[0]["activityId"]);
        assert_eq!(
            named[0]["toolPresentation"]["rows"][0]["text"],
            "⚙️ lookup — running"
        );

        let completed = group.update(
            &mut presenter,
            &json!({"sessionUpdate":"tool_call_update","toolCallId":"call","status":"completed"}),
        );
        assert_eq!(completed[0]["activityId"], started[0]["activityId"]);
        let rows = completed[0]["toolPresentation"]["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["text"], "⚙️ lookup — completed");
        assert!(group.finish().is_empty());
    }

    #[test]
    fn promotion_into_an_existing_repeated_row_edits_both_published_pages() {
        let mut presenter = Presenter::new(json!({"mode":"events"}));
        presenter.grouped_tool_repeats = true;
        let mut group = ChatActivity::default();
        group.update(
            &mut presenter,
            &named_call("first", "mcpToolCall", "completed"),
        );
        for index in 1..ROWS_PER_POST {
            group.update(
                &mut presenter,
                &json!({
                    "sessionUpdate":"tool_call","toolCallId":format!("shell-{index}"),
                    "kind":"execute","status":"completed"
                }),
            );
        }
        let sparse = group.update(&mut presenter, &sparse_call("second"));
        assert_eq!(sparse[0]["activityId"], "chat-tools:1");
        let promoted = group.update(
            &mut presenter,
            &named_call("second", "mcpToolCall", "failed"),
        );
        assert_eq!(promoted.len(), 2);
        assert_eq!(promoted[0]["activityId"], "chat-tools:0");
        assert_eq!(
            promoted[0]["toolPresentation"]["rows"][0]["text"],
            "⚙️ lookup (2x) — failed"
        );
        assert_eq!(
            promoted[0]["toolPresentation"]["rows"]
                .as_array()
                .unwrap()
                .len(),
            ROWS_PER_POST
        );
        assert_eq!(promoted[1]["activityId"], "chat-tools:1");
        assert_eq!(
            promoted[1]["toolPresentation"]["rows"][0]["text"],
            "Tool activity consolidated."
        );
        assert!(group.finish().is_empty());

        let reused = group.update(&mut presenter, &sparse_call("third"));
        assert_eq!(reused[0]["activityId"], "chat-tools:1");
        assert_eq!(
            reused[0]["toolPresentation"]["rows"][0]["text"],
            "⚙️ Tool — running"
        );
    }

    #[test]
    fn repeated_tool_can_update_an_existing_row_at_capacity() {
        let mut presenter = Presenter::new(json!({})).with_connector_presentation(true);
        presenter.grouped_tool_repeats = true;
        let mut group = ChatActivity::default();
        let call = |id, status| {
            json!({"sessionUpdate":"tool_call","toolCallId":id,
            "title":"github.get_pr_info","kind":"other","status":status,
            "rawInput":{"type":"mcpToolCall","server":"fixture","tool":"github.get_pr_info"}})
        };
        group.update(&mut presenter, &call("a", "in_progress"));
        for i in 1..MAX_ROWS {
            group.update(
                &mut presenter,
                &json!({"sessionUpdate":"tool_call",
                "toolCallId":format!("shell-{i}"), "kind":"execute","status":"completed"}),
            );
        }
        assert_eq!(group.rows.len(), MAX_ROWS);
        let repeated = group.update(&mut presenter, &call("b", "in_progress"));
        assert!(
            repeated[0]["toolPresentation"]["rows"][0]["text"]
                .as_str()
                .unwrap()
                .contains("(2x) — running")
        );
        assert!(
            group
                .update(&mut presenter, &call("a", "completed"))
                .is_empty()
        );
        let settled = group.update(&mut presenter, &call("b", "completed"));
        assert!(
            settled[0]["toolPresentation"]["rows"][0]["text"]
                .as_str()
                .unwrap()
                .contains("(2x) — completed")
        );
        assert_eq!(group.rows.len(), MAX_ROWS);
    }

    #[test]
    fn repeat_identity_includes_mcp_server_dynamic_namespace_and_tool_kind() {
        let mut presenter = Presenter::new(json!({}));
        presenter.grouped_tool_repeats = true;
        let mut group = ChatActivity::default();
        for (id, scope, kind, field) in [
            ("a", "alpha", "mcpToolCall", "server"),
            ("b", "beta", "mcpToolCall", "server"),
            ("c", "alpha", "dynamicToolCall", "namespace"),
            ("d", "alpha", "mcpToolCall", "server"),
            ("e", "alpha", "dynamicToolCall", "namespace"),
            ("f", "beta", "dynamicToolCall", "namespace"),
            ("g", "beta", "dynamicToolCall", "namespace"),
            ("h", "beta", "dynamicToolCall", "namespace"),
        ] {
            group.update(&mut presenter, &json!({
                "sessionUpdate":"tool_call","toolCallId":id,"title":"read-record",
                "status":"in_progress","rawInput":{"type":kind,(field):scope,"tool":"read-record"}
            }));
        }
        assert_eq!(group.rows.len(), 4);
        for (index, suffix) in [
            " (2x) — running",
            " — running",
            " (2x) — running",
            " (3x) — running",
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(
                group.rows[index].1["text"],
                format!("⚙️ read-record{suffix}")
            );
        }
        for (id, status) in [
            ("a", "failed"),
            ("d", "completed"),
            ("c", "completed"),
            ("e", "completed"),
            ("f", "completed"),
            ("g", "failed"),
            ("h", "completed"),
        ] {
            group.update(
                &mut presenter,
                &json!({"sessionUpdate":"tool_call_update","toolCallId":id,"status":status}),
            );
        }
        assert_eq!(group.rows[0].1["text"], "⚙️ read-record (2x) — failed");
        assert_eq!(group.rows[1].1["text"], "⚙️ read-record — running");
        assert_eq!(group.rows[2].1["text"], "⚙️ read-record (2x) — completed");
        assert_eq!(group.rows[3].1["text"], "⚙️ read-record (3x) — failed");
    }

    #[test]
    fn repeated_tools_settle_missing_outcomes_without_losing_known_failures() {
        for (known, expected) in [
            ("completed", "outcome unavailable"),
            ("failed", "failed; some outcomes unavailable"),
        ] {
            let mut presenter = Presenter::new(json!({}));
            presenter.grouped_tool_repeats = true;
            let mut group = ChatActivity::default();
            for id in ["a", "b"] {
                group.update(&mut presenter, &json!({
                    "sessionUpdate":"tool_call","toolCallId":id,"title":"fetch","status":"in_progress",
                    "rawInput":{"type":"mcpToolCall","server":"fixture","tool":"fetch"}
                }));
            }
            assert!(
                group
                    .update(
                        &mut presenter,
                        &json!({"sessionUpdate":"tool_call_update","toolCallId":"a","status":known})
                    )
                    .is_empty()
            );
            let edits = group.finish();
            assert_eq!(edits.len(), 1);
            assert_eq!(edits[0]["activityId"], "chat-tools:0");
            assert_eq!(edits[0]["type"], "activity_update");
            let row = &edits[0]["toolPresentation"]["rows"][0];
            assert_eq!(row["status"], "unreported");
            assert_eq!(row["text"], format!("⚙️ fetch (2x) — {expected}"));
            assert!(
                group.finish().is_empty(),
                "do not emit duplicate settlement"
            );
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
    fn shell_previews_unwrap_only_single_literal_payload_and_never_evaluate() {
        for (reported, expected) in [
            (r#"/usr/bin/bash -lc "git status --short""#, "git status --short"),
            (r#"/bin/sh -c 'printf  hello'"#, "printf  hello"),
            (r#"/opt/homebrew/bin/zsh -cl "printf 'two  spaces'""#, "printf 'two  spaces'"),
            (r#"bash -lc "printf \"%s\" \"hello\"""#, r#"printf "%s" "hello""#),
            (r#"bash -lc "printf '%s' \$HOME""#, "printf '%s' $HOME"),
            ("/bin/bash -lc 'line one\nfixture-hidden-tail'", "line one…"),
            ("git status", "git status"),
        ] {
            assert_eq!(literal_command_preview(reported).as_deref(), Some(expected), "{reported}");
        }
        for reported in [
            r#"bash -lc "echo $SECRET""#,
            r#"bash -lc "echo `date`""#,
            r#"bash -lc "printf hello" extra"#,
            r#"bash -lc "one" && echo "two""#,
            r#"/tmp/bash -lc "echo hello""#,
            r#"bash -lc 'unterminated"#,
            r#"bash -lc 'printf 'hello''"#,
        ] {
            assert_eq!(literal_command_preview(reported).as_deref(), Some(reported), "{reported}");
        }
        for reported in [
            "/bin/bash -lc 'printf \u{001b}fixture'",
            "/bin/bash -lc 'printf \u{202e}fixture'",
        ] {
            assert_eq!(literal_command_preview(reported), None);
        }
    }

    #[test]
    fn literal_preview_accepts_general_commands_and_rejects_control_text() {
        for (input, expected) in [
            ("cargo test --locked", "cargo test --locked"),
            ("rustc  --version", "rustc  --version"),
            ("uname -a", "uname -a"),
            (
                "custom-tool '日本語' --flag=value",
                "custom-tool '日本語' --flag=value",
            ),
            ("/bin/bash -lc 'uname -a'", "uname -a"),
            ("git status\nprivate-fixture-tail", "git status…"),
            ("uname -a\r\nprivate-fixture-tail", "uname -a…"),
            ("uname -a\u{2028}private-fixture-tail", "uname -a…"),
        ] {
            assert_eq!(literal_command_preview(input).as_deref(), Some(expected));
        }
        for invalid in [
            "",
            "   ",
            "\nprivate-fixture-tail",
            "printf \u{001b}fixture-control",
            "printf \u{202e}fixture-bidi",
            "run \u{2067}fixture-bidi",
        ] {
            assert_eq!(literal_command_preview(invalid), None);
        }
        let command = format!("echo {}", "😀".repeat(100));
        let rendered = literal_command_preview(&command).unwrap();
        assert!(rendered.ends_with('…'));
        assert!(rendered.encode_utf16().count() <= PREVIEW_LIMIT + 1);
    }

    #[test]
    fn common_credentials_are_redacted_before_display_bounding() {
        let mut url = url::Url::parse("https://example.invalid/path").unwrap();
        url.set_username("fixture-name").unwrap();
        url.set_password(Some("fixture-value")).unwrap();
        let url_command = format!("custom-tool {url}");
        for (input, expected) in [
            (
                r#"TOKEN='fixture value with spaces' custom-tool"#,
                "TOKEN=[redacted]",
            ),
            (
                r#"custom-tool --api-key='fixture value' --flag=yes"#,
                "custom-tool --api-key=[redacted]",
            ),
            (
                r#"custom-tool --PASSWORD "fixture value" --flag=yes"#,
                "custom-tool --PASSWORD [redacted]",
            ),
            (
                r#"custom-tool -H 'Authorization: Bearer fixture-value'"#,
                "custom-tool -H 'Authorization: [redacted]",
            ),
            (
                r#"custom-tool -H 'X-API-Key: fixture-value'"#,
                "custom-tool -H 'X-API-Key: [redacted]",
            ),
            (
                r#"custom-tool --user 'fixture-name:fixture-value'"#,
                "custom-tool --user [redacted]",
            ),
            (
                r#"AWS_SECRET_ACCESS_KEY=fixture-value custom-tool"#,
                "AWS_SECRET_ACCESS_KEY=[redacted]",
            ),
            (
                url_command.as_str(),
                "custom-tool https://[redacted]",
            ),
            (
                r#"/bin/bash -lc 'OPENAI_API_KEY=fixture-value custom-tool'"#,
                "OPENAI_API_KEY=[redacted]",
            ),
            (
                r#"MY_SERVICE_KEY=fixture-value custom-tool"#,
                "MY_SERVICE_KEY=[redacted]",
            ),
            (
                r#"custom-tool -d '{"password":"fixture-value"}' https://example.invalid"#,
                r#"custom-tool -d '{"password":[redacted]"#,
            ),
            (
                r#"custom-tool -H 'Cookie: session=fixture-value'"#,
                "custom-tool -H 'Cookie: [redacted]",
            ),
            (
                r#"custom-tool 'https://example.invalid/path?access_token=fixture-value'"#,
                "custom-tool 'https://example.invalid/path?access_token=[redacted]",
            ),
        ] {
            assert_eq!(literal_command_preview(input).as_deref(), Some(expected));
        }
        for harmless in [
            "custom-tool --token-count=5 --password-policy=strict",
            "MONKEY=blue custom-tool",
            "custom-tool https://example.invalid/path@user",
            "printf '%s' 'tokenizer'",
            r#"custom-tool -d '{"tokenizer":"fixture"}'"#,
            "custom-tool --keyboard=us KEYBOARD=us",
        ] {
            assert_eq!(literal_command_preview(harmless).as_deref(), Some(harmless));
        }
        let long = format!(
            "custom-tool --api-key={} --flag",
            "fixture-value".repeat(PREVIEW_LIMIT)
        );
        let preview = literal_command_preview(&long).unwrap();
        assert_eq!(preview, "custom-tool --api-key=[redacted]");
        assert!(!preview.contains("fixture-value"));
    }

    #[test]
    fn hidden_command_preview_uses_generic_selected_output_heading() {
        const TITLE: &str = "example-tool --fixture-command";
        for platform in ["slack", "telegram"] {
            for (preview, kind, label) in [
                (Some(false), "execute", "Command"),
                (Some(false), "other", "Tool"),
                (Some(true), "execute", TITLE),
                (None, "execute", TITLE),
            ] {
                let mut presenter = super::super::TurnPresenter::new(
                    json!({"mode":"events","showOutputFor":[TITLE]}),
                    platform,
                    Value::Null,
                )
                .with_chat_tool_groups(preview);
                presenter.update(&json!({
                    "sessionUpdate":"tool_call","toolCallId":"fixture","kind":kind,
                    "title":TITLE,"status":"in_progress","rawInput":{"command":TITLE}
                }));
                // Native completion omits both the title and kind.
                let events = presenter.update(&json!({
                    "sessionUpdate":"tool_call_update","toolCallId":"fixture","status":"completed",
                    "rawOutput":{"output":"selected harmless output"}
                }));
                let output = events
                    .iter()
                    .find(|event| event["type"] == "response")
                    .unwrap();
                assert_eq!(output["toolPresentation"]["tool"], label);
                assert_eq!(output["text"], "selected harmless output");
                if preview == Some(false) {
                    assert!(!output.to_string().contains(TITLE));
                }
            }
        }
    }

    #[test]
    fn redacted_command_output_heading_does_not_change_output_selection() {
        const TITLE: &str = "example-tool --password=fixture-output-title";
        for platform in ["slack", "telegram"] {
            let mut presenter = super::super::TurnPresenter::new(
                json!({"mode":"events","showCalls":false,"showOutputFor":[TITLE]}),
                platform,
                Value::Null,
            ).with_chat_tool_groups(Some(true));
            presenter.update(&json!({
                "sessionUpdate":"tool_call","toolCallId":"fixture","kind":"execute",
                "title":TITLE,"status":"in_progress","rawInput":{"command":TITLE}
            }));
            let events = presenter.update(&json!({
                "sessionUpdate":"tool_call_update","toolCallId":"fixture","status":"completed",
                "rawOutput":{"output":"selected harmless output"}
            }));
            let output = events.iter().find(|event| event["type"] == "response").unwrap();
            assert_eq!(output["toolPresentation"]["tool"], "example-tool --password=[redacted]");
            assert_eq!(output["text"], "selected harmless output");
            assert!(!output.to_string().contains("fixture-output-title"));
        }
    }

    #[test]
    fn missing_or_invalid_command_does_not_show_adapter_title_or_output() {
        let mut group = ChatActivity::default();
        let mut legacy = Presenter::new(json!({"mode":"events"}));
        let event = group.update(
            &mut legacy,
            &json!({
                "toolCallId":"opaque", "kind":"execute", "title":"fixture-title",
                "status":"in_progress", "rawOutput":{"output":"fixture-output-marker"}
            }),
        );
        assert!(event[0]["toolPresentation"]["rows"][0]["command"].is_null());
        assert!(!event[0].to_string().contains("fixture-"));
        let preview = group.update(
            &mut legacy,
            &json!({
                "toolCallId":"opaque", "kind":"execute", "rawInput":{"command":"rustc --version"}
            }),
        );
        assert_eq!(
            preview[0]["toolPresentation"]["rows"][0]["command"],
            "rustc --version"
        );
        let explicit_empty = group.update(
            &mut legacy,
            &json!({
                "toolCallId":"opaque", "kind":"execute", "rawInput":{"command":""}
            }),
        );
        assert!(explicit_empty[0]["toolPresentation"]["rows"][0]["command"].is_null());
    }
}
