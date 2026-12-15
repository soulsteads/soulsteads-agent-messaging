//! Bounded, per-turn tool activity shared by the Mattermost and Matrix renderers.
use serde_json::{Value, json};
use std::collections::HashSet;

use super::{Presenter, is_console_tool, telegram_shell_preview, utf16_prefix};

// The smallest platform limit is Discord's 2,000-character payload. Four
// bounded rows fit even after Markdown escaping, including literal punctuation.
const ROWS_PER_POST: usize = 4;
const MAX_ROWS: usize = 64;
const PREVIEW_LIMIT: usize = 144;
const MAX_PREVIEW_TEMPLATES: usize = 32;

#[derive(Default)]
pub(super) struct ChatActivity {
    pub(super) hide_commands: bool,
    templates: HashSet<String>,
    rows: Vec<(String, Value)>,
}

impl ChatActivity {
    pub(super) fn new(show_preview: bool, configured: &Value) -> Self {
        let templates = configured
            .as_array()
            .into_iter()
            .flatten()
            .take(MAX_PREVIEW_TEMPLATES)
            .filter_map(|value| normalize_command_template(value.as_str()?))
            .collect();
        Self {
            hide_commands: !show_preview,
            templates,
            ..Self::default()
        }
    }

    fn matched_template(&self, command: &str) -> Option<String> {
        if self.templates.is_empty() {
            return None;
        }
        // Emit the validated operator text itself, never the runtime string.
        self.templates
            .get(&normalize_command_template(command)?)
            .cloned()
    }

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
                self.matched_template(command)
                    .or_else(|| safe_shell_preview(command))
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

/// Accept plain ASCII executable/argument words separated by spaces, not
/// shell syntax or paths. Use the same lexical normalization for matching.
fn normalize_command_template(text: &str) -> Option<String> {
    if text.len() > PREVIEW_LIMIT
        || !text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b' ' | b'_' | b'-'))
    {
        return None;
    }
    let mut words = text.split_ascii_whitespace();
    let program = words.next()?;
    if !program.as_bytes()[0].is_ascii_alphabetic() {
        return None;
    }
    Some(
        std::iter::once(program)
            .chain(words)
            .collect::<Vec<_>>()
            .join(" "),
    )
}

/// A shell argument may be sensitive even without a recognizable secret
/// pattern. Share only recognized command syntax, not arbitrary argument
/// values, file paths, URLs, assignments, or shell expressions.
fn safe_shell_preview(command: &str) -> Option<String> {
    let line = command.split(['\n', '\r']).next()?.trim_matches(' ');
    if line.len() > 4096 || !line.is_ascii() || line.chars().any(char::is_control) {
        return None;
    }
    let mut words = line.split_ascii_whitespace();
    let program = words.next()?;
    let second = words.next();
    let literal = match (program, second) {
        ("true" | "false" | "pwd", None) => true,
        ("printf", Some("hello" | "'hello'" | "\"hello\"")) => words.next().is_none(),
        _ => telegram_shell_preview(line).is_some(),
    };
    let preview = if literal {
        line.to_owned()
    } else {
        known_command_prefix(line)?
    };
    let bounded = utf16_prefix(&preview, PREVIEW_LIMIT);
    Some(
        if bounded.len() < preview.len() || command.contains(['\n', '\r']) {
            format!("{}…", bounded.trim_end())
        } else {
            preview
        },
    )
}

/// Keep the longest prefix made entirely of known syntax. Redact the whole
/// remainder from the first unknown word: a flag may take a value and shell
/// quoting may make later words part of that same value.
fn known_command_prefix(line: &str) -> Option<String> {
    let mut words = line.split_ascii_whitespace().peekable();
    let program = words.next()?;
    let mut visible = program.to_owned();
    let verbs: &[&str] = match program {
        "cargo" => &[
            "bench", "build", "check", "clean", "clippy", "doc", "fetch", "fmt", "install",
            "metadata", "publish", "run", "test", "update",
        ],
        "git" => &[
            "add",
            "branch",
            "checkout",
            "clone",
            "commit",
            "diff",
            "fetch",
            "grep",
            "log",
            "merge",
            "pull",
            "push",
            "rebase",
            "remote",
            "restore",
            "rev-parse",
            "show",
            "status",
            "switch",
        ],
        "npm" | "pnpm" | "yarn" => &[
            "build",
            "check",
            "ci",
            "exec",
            "install",
            "lint",
            "run",
            "test",
            "typecheck",
        ],
        "go" => &["build", "fmt", "get", "list", "mod", "run", "test", "vet"],
        "gh" => &["issue", "pr", "repo", "run", "workflow"],
        "docker" | "podman" => &[
            "build", "compose", "exec", "inspect", "logs", "ps", "pull", "run",
        ],
        "python" | "python3" | "node" | "pytest" | "make" | "cmake" | "curl" | "wget" | "ls"
        | "rg" | "grep" | "find" | "cat" | "head" | "tail" | "wc" | "sed" | "awk" => &[],
        _ => return None,
    };
    if words.peek().is_some_and(|word| verbs.contains(word)) {
        let verb = words.next()?;
        visible.push(' ');
        visible.push_str(verb);
        let modes: &[&str] = match (program, verb) {
            ("git", "remote") => &["add", "get-url", "remove", "set-url", "show"],
            ("npm" | "pnpm" | "yarn", "run") => &["build", "check", "lint", "test", "typecheck"],
            ("go", "mod") => &["download", "tidy", "verify"],
            ("gh", "issue" | "pr" | "repo" | "run" | "workflow") => {
                &["create", "list", "status", "view"]
            }
            ("docker" | "podman", "compose") => &["build", "down", "logs", "ps", "up"],
            _ => &[],
        };
        if words.peek().is_some_and(|word| modes.contains(word)) {
            visible.push(' ');
            visible.push_str(words.next()?);
        }
    }
    for word in words {
        if !matches!(
            word,
            "--help"
                | "--version"
                | "--verbose"
                | "--quiet"
                | "--locked"
                | "--offline"
                | "--frozen"
                | "--release"
                | "--workspace"
                | "--all-targets"
                | "--all-features"
                | "--no-default-features"
                | "--no-fail-fast"
                | "--no-run"
                | "--check"
                | "--lib"
                | "--bins"
                | "--tests"
                | "--examples"
                | "--doc"
                | "--short"
                | "--branch"
                | "--porcelain"
                | "--porcelain=v1"
                | "--porcelain=v2"
                | "--stat"
                | "--cached"
                | "--staged"
                | "--oneline"
                | "--name-only"
                | "--name-status"
                | "--dry-run"
                | "-h"
                | "-V"
                | "-v"
                | "-q"
                | "-s"
                | "-b"
                | "-a"
                | "-l"
                | "-la"
                | "-al"
        ) {
            visible.push_str(" [redacted]");
            break;
        }
        visible.push(' ');
        visible.push_str(word);
    }
    Some(visible)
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
    fn operator_templates_only_match_exact_safe_command_words() {
        let configured = json!([
            " rustc   --version ",
            "uname -a",
            "sh -c 'echo fixture-secret'",
            "/private/tool",
            "echo fixture-secret && uname -a",
            "VAR=fixture-secret rustc --version"
        ]);
        let group = ChatActivity::new(true, &configured);
        assert_eq!(group.templates.len(), 2);
        assert_eq!(
            group.matched_template("rustc  --version").as_deref(),
            Some("rustc --version")
        );
        assert_eq!(
            group.matched_template("uname -a").as_deref(),
            Some("uname -a")
        );
        for untrusted in [
            "rustc",
            "rustc --version --token=fixture-secret",
            "/private/rustc --version",
            "uname -a && printf fixture-secret",
            "uname -a\necho fixture-secret",
            "uname\t-a",
            "uname '-a'",
            "VAR=fixture-secret rustc --version",
            "sh -c 'echo fixture-secret'",
            "fixture-secret --version",
        ] {
            assert_eq!(group.matched_template(untrusted), None, "{untrusted}");
            assert_eq!(safe_shell_preview(untrusted), None, "{untrusted}");
        }
        assert_eq!(safe_shell_preview("rustc --version"), None);
        assert_eq!(safe_shell_preview("uname -a"), None);
        assert_eq!(
            ChatActivity::new(true, &Value::Null).matched_template("uname -a"),
            None
        );
        let excessive = json!(
            std::iter::repeat_n("rustc --version", MAX_PREVIEW_TEMPLATES)
                .chain(["uname -a"])
                .collect::<Vec<_>>()
        );
        assert_eq!(
            ChatActivity::new(true, &excessive).matched_template("uname -a"),
            None
        );
    }

    #[test]
    fn command_preview_never_echoes_untrusted_values() {
        for secret in [
            "GH_TOKEN=fixture-secret gh pr list",
            "echo fixture-secret",
            "fixture-secret --help",
            "printf `fixture-secret`",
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
        for (command, expected) in [
            ("cargo test --locked", "cargo test --locked"),
            (
                "cargo clippy --locked --all-targets",
                "cargo clippy --locked --all-targets",
            ),
            ("npm run build", "npm run build"),
            ("git diff --stat", "git diff --stat"),
            ("ls -la", "ls -la"),
            ("gh pr list --limit 20", "gh pr list --limit 20"),
            (
                "gh pr list --repo https://example.invalid/private",
                "gh pr list [redacted]",
            ),
            (
                "curl -H 'Authorization: Bearer fixture-secret' https://example.invalid",
                "curl [redacted]",
            ),
            (
                "cargo publish --token fixture-secret --dry-run",
                "cargo publish [redacted]",
            ),
            (
                "cargo test --locked --token=fixture-secret",
                "cargo test --locked [redacted]",
            ),
            (
                "git clone https://fixture-secret@example.invalid",
                "git clone [redacted]",
            ),
            (
                "git remote add origin https://fixture-secret@example.invalid",
                "git remote add [redacted]",
            ),
            (
                "git status && printf fixture-secret",
                "git status [redacted]",
            ),
            (
                "cargo test --locked -- 'first fixture-secret --quiet'",
                "cargo test --locked [redacted]",
            ),
            (
                "cargo test --locked\"fixture-secret\"",
                "cargo test [redacted]",
            ),
        ] {
            assert_eq!(
                safe_shell_preview(command).as_deref(),
                Some(expected),
                "{command}"
            );
        }
        let long = format!("git status{}", " --short".repeat(45));
        let bounded = safe_shell_preview(&long).unwrap();
        assert_eq!(bounded.chars().filter(|ch| *ch == '…').count(), 1);
        assert!(bounded.len() <= PREVIEW_LIMIT + '…'.len_utf8());
    }
}
