pub(crate) mod chat_activity;
mod workspace_team;

use crate::config::string;
use serde_json::{Value, json};
use std::io::{self, Write};

pub(crate) const WORKSPACE_TOOL_LIMIT: usize = 64;

pub(crate) fn tool_calls_visible(options: &Value) -> bool {
    options["showCalls"] != false && options["mode"] != "off"
}

const HIDDEN_COMMAND_LABEL: &str = "Command";

fn utf16_prefix(text: &str, limit: usize) -> &str {
    let mut used = 0;
    let mut end = 0;
    for (index, character) in text.char_indices() {
        let width = character.len_utf16();
        if used + width > limit {
            break;
        }
        used += width;
        end = index + character.len_utf8();
    }
    &text[..end]
}

fn is_console_tool(kind: &Value, tool: &str) -> bool {
    kind == "execute"
        || matches!(
            tool.to_ascii_lowercase().as_str(),
            "bash" | "terminal" | "shell" | "exec" | "execute" | "exec_command"
        )
}

pub struct OutputPresenter {
    options: Value,
    platform: String,
    connector_presentation: bool,
    hide_grouped_output_labels: bool,
    redact_grouped_output_labels: bool,
    seen: std::collections::HashMap<String, usize>,
    sent: std::collections::HashSet<(String, String)>,
    connector_tools: std::collections::HashMap<String, (String, bool)>,
}
impl OutputPresenter {
    pub fn new(options: Value, platform: &str) -> Self {
        Self {
            options,
            connector_presentation: connector_presentation(platform),
            hide_grouped_output_labels: false,
            redact_grouped_output_labels: false,
            platform: platform.into(),
            seen: Default::default(),
            sent: Default::default(),
            connector_tools: Default::default(),
        }
    }
    pub fn update(&mut self, update: &Value) -> Option<Value> {
        let name = update["title"]
            .as_str()
            .filter(|name| !name.is_empty())
            .or_else(|| update["name"].as_str().filter(|name| !name.is_empty()));
        // Bound retained keys in UTF-8 bytes; do not normalize an ACP identity.
        let call_id = update["toolCallId"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 1024);
        if self.platform == "workspace" && call_id.is_none_or(|id| id.chars().any(char::is_control))
        {
            return None;
        }
        let terminal = matches!(update["status"].as_str(), Some("completed" | "failed"));
        // ACP completion updates may omit their title. Retain only bounded
        // connector labels, independently of call/argument visibility. Other
        // platforms keep their existing output-selection behavior.
        if self.connector_presentation
            && update["sessionUpdate"] == "tool_call"
            && let Some(id) = call_id
        {
            self.connector_tools.remove(id);
            // Selection uses exact names, never display-truncated labels whose
            // synthetic suffix could match an otherwise unselected output.
            if !terminal
                && let Some(name) = name
                && name
                    .encode_utf16()
                    .take(PRESENTATION_UTF16_LIMIT + 1)
                    .count()
                    <= PRESENTATION_UTF16_LIMIT
                && self.connector_tools.len() < 1024
            {
                self.connector_tools.insert(
                    id.into(),
                    (
                        name.into(),
                        ((self.platform == "workspace" || self.hide_grouped_output_labels)
                            && is_console_tool(&update["kind"], name))
                            || (self.hide_grouped_output_labels
                                && update["nativeOpenCodeShell"] == true),
                    ),
                );
            }
        }
        if self.platform == "cli" || update["sessionUpdate"] != "tool_call_update" {
            return None;
        }
        let remembered = call_id.and_then(|id| self.connector_tools.get(id)).cloned();
        if terminal && let Some(id) = call_id {
            self.connector_tools.remove(id);
        }
        let tool = name
            .or(remembered.as_ref().map(|(name, _)| name.as_str()))
            .unwrap_or("unknown");
        let identity = update["toolCallId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .unwrap_or(tool);
        let status = update["status"].as_str().unwrap_or("");
        let (kind, text) = match status {
            "in_progress" => {
                let output = update["rawOutput"]["output"].as_str()?;
                let length = output.encode_utf16().count();
                let seen = self.seen.get(identity).copied().unwrap_or(0);
                if length <= seen || (self.seen.len() >= 1024 && !self.seen.contains_key(identity))
                {
                    return None;
                }
                self.seen.insert(identity.into(), length);
                let units: Vec<_> = output.encode_utf16().skip(seen).collect();
                ("tool_output", String::from_utf16_lossy(&units))
            }
            "completed" | "failed" => {
                self.seen.remove(identity);
                let text = if status == "failed" {
                    let error = update["content"]
                        .as_array()
                        .and_then(|items| {
                            items.iter().rev().find_map(|item| {
                                (item["content"]["type"] == "text")
                                    .then(|| item["content"]["text"].as_str())
                                    .flatten()
                            })
                        })
                        .or_else(|| update["rawOutput"]["error"].as_str())
                        .unwrap_or("Tool execution failed");
                    format!("[Error] {error}")
                } else if let Some(items) = update["content"].as_array() {
                    items
                        .iter()
                        .filter(|item| item["content"]["type"] == "text")
                        .filter_map(|item| item["content"]["text"].as_str())
                        .collect::<String>()
                } else {
                    update["rawOutput"]["output"]
                        .as_str()
                        .unwrap_or("")
                        .to_owned()
                };
                let prefix = utf16_prefix(&text, 2000);
                let text = if prefix.len() < text.len() {
                    format!("{prefix}\n... (truncated)")
                } else {
                    text
                };
                ("tool_result", text)
            }
            _ => return None,
        };
        if !self.options["showOutputFor"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|selector| {
                let selector = selector.trim();
                selector == "*" || (!selector.is_empty() && tool.contains(selector))
            })
        {
            return None;
        }
        let text = if self.platform == "workspace" {
            text.as_str()
        } else {
            text.trim()
        };
        if text.is_empty() {
            return None;
        }
        if self.platform == "workspace" {
            // Output selection uses the original title; only the display label
            // is sanitized, including on output-only and sparse updates.
            let label = if self.options["showArguments"] != true
                && (is_console_tool(&update["kind"], tool)
                    || remembered.as_ref().is_some_and(|(_, console)| *console))
            {
                HIDDEN_COMMAND_LABEL.into()
            } else {
                bounded_presentation_text(tool)
            };
            Some(json!({"type":kind,"activityId":identity,"tool":label,"text":text}))
        } else if self.platform != "web" {
            let key = String::from_utf16_lossy(&text.encode_utf16().take(100).collect::<Vec<_>>());
            if identity.len() <= 1024
                && (self.sent.len() >= 1024 || !self.sent.insert((identity.into(), key)))
            {
                return None;
            }
            let mut event = json!({"type":"response","text":text});
            if self.connector_presentation {
                // A sparse completion can retain a native command as its title.
                // The original title still controls selection, not the heading.
                let label = if self.hide_grouped_output_labels {
                    if update["nativeOpenCodeShell"] == true
                        || is_console_tool(&update["kind"], tool)
                        || remembered.as_ref().is_some_and(|(_, console)| *console)
                    {
                        HIDDEN_COMMAND_LABEL.to_owned()
                    } else {
                        "Tool".to_owned()
                    }
                } else if self.redact_grouped_output_labels {
                    bounded_presentation_text(&chat_activity::redact_credential_preview(tool))
                } else {
                    bounded_presentation_text(tool)
                };
                event["toolPresentation"] = json!({
                    "kind":"tool_output",
                    "tool":label
                });
            }
            Some(event)
        } else {
            Some(json!({"type":kind,"tool":tool,"text":text}))
        }
    }
}

/// Per-turn presentation. The optional Matrix split uses one terminal presenter
/// per call so an aggregate trace never moves unrelated tools into its thread.
pub struct TurnPresenter {
    calls: Presenter,
    chat: Option<chat_activity::ChatActivity>,
    teams: Option<workspace_team::WorkspaceTeams>,
    output: OutputPresenter,
    options: Value,
    policy: Option<Value>,
    terminals: std::collections::HashMap<String, (String, Presenter)>,
}
impl TurnPresenter {
    pub fn new(options: Value, platform: &str, policy: Value) -> Self {
        let enabled =
            platform == "matrix" && matches!(policy["mode"].as_str(), Some("auto" | "always"));
        let mut calls = Presenter::new(options.clone())
            .with_connector_presentation(connector_presentation(platform));
        calls.workspace = platform == "workspace";
        calls.slack = platform == "slack";
        calls.compact_tool_notices = platform == "telegram";
        calls.matrix_file_paths = (platform == "matrix").then_some(false);
        calls.matrix_file_labels = platform == "matrix";
        Self {
            calls,
            chat: None,
            teams: None,
            output: OutputPresenter::new(options.clone(), platform),
            options,
            policy: enabled.then_some(policy),
            terminals: Default::default(),
        }
    }
    pub(crate) fn with_workspace_teams(mut self, enabled: bool) -> Self {
        self.teams = enabled.then(workspace_team::WorkspaceTeams::default);
        self
    }
    pub(crate) fn with_chat_tool_groups(mut self, show_preview: Option<bool>) -> Self {
        if let Some(show_preview) = show_preview
            && self.policy.is_none()
            && self.options["mode"].as_str().unwrap_or("events") == "events"
        {
            // Explicitly selected output can still be sent without activity
            // rows. Its heading must honor the same preview policy.
            self.output.hide_grouped_output_labels = !show_preview;
            self.output.redact_grouped_output_labels = show_preview;
            if self.options["showCalls"] != false {
                // Reuse basename-only file notices in the mixed group.
                self.calls.matrix_file_paths.get_or_insert(false);
                self.calls.grouped_tool_repeats = true;
                let mut group = chat_activity::ChatActivity::default();
                group.hide_commands = !show_preview;
                self.chat = Some(group);
            }
        }
        self
    }
    /// Matrix-only display preference; must be configured before the first update.
    pub fn with_matrix_full_paths(mut self, enabled: bool) -> Self {
        if self.calls.matrix_file_paths.is_some() {
            self.calls.matrix_file_paths = Some(enabled);
        }
        self
    }
    pub fn update(&mut self, update: &Value) -> Vec<Value> {
        if let Some(teams) = &mut self.teams
            && let Some(events) = teams.update(update, tool_calls_visible(&self.options))
        {
            return events;
        }
        if let Some(chat) = &mut self.chat {
            let mut events = chat.update(&mut self.calls, update);
            events.extend(self.output.update(update));
            return events;
        }
        let Some(policy) = self.policy.clone() else {
            let mut events = self.calls.update(update);
            events.extend(self.output.update(update));
            return events;
        };
        let call = update["toolCallId"].as_str().filter(|id| !id.is_empty());
        let name = update["title"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| update["name"].as_str())
            .unwrap_or("");
        let arguments = update["rawInput"]
            .as_str()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .unwrap_or_else(|| update["rawInput"].clone());
        let terminal = matches!(
            name.to_ascii_lowercase().as_str(),
            "bash" | "terminal" | "shell" | "exec"
        ) || (update["kind"] == "execute" && arguments["command"].is_string())
            || (self.calls.matrix_file_paths.is_some()
                && (update["kind"] == "execute"
                    || matches!(
                        name.to_ascii_lowercase().as_str(),
                        "execute" | "exec_command"
                    )));
        let mut events = vec![];
        if let Some(id) = call
            && terminal
            && !self.terminals.contains_key(id)
            && self.terminals.len() < 1024
        {
            let mut presenter = Presenter::new(self.options.clone());
            presenter.matrix_file_paths = self.calls.matrix_file_paths;
            self.terminals
                .insert(id.to_owned(), (name.to_owned(), presenter));
            events.push(json!({"type":"terminal_call","toolCallId":id}));
        }
        if let Some(id) = call
            && let Some((name, presenter)) = self.terminals.get_mut(id)
        {
            let mut update = update.clone();
            if update["title"].as_str().is_none_or(str::is_empty) && !name.is_empty() {
                update["title"] = name.clone().into();
            }
            for mut event in presenter.update(&update) {
                let key = event["activityId"].as_str().unwrap_or("activity");
                event["activityId"] = format!("terminal:{id}:{key}").into();
                event["terminalToolCallId"] = id.into();
                event["terminalThread"] = policy.clone();
                events.push(event);
            }
            if let Some(mut event) = self.output.update(&update) {
                if let Some(text) = event["text"].as_str() {
                    let units: Vec<_> = text.encode_utf16().take(2001).collect();
                    if units.len() > 2000 {
                        event["text"] = format!(
                            "{}\n... (truncated)",
                            String::from_utf16_lossy(&units[..2000])
                        )
                        .into();
                    }
                }
                event["terminalToolCallId"] = id.into();
                event["terminalThread"] = policy;
                events.push(event);
            }
            if update["status"] == "failed" {
                events.push(json!({"type":"terminal_failure","terminalToolCallId":id}));
            }
        } else {
            events.extend(self.calls.update(update));
            events.extend(self.output.update(update));
        }
        events
    }

    pub(crate) fn finish(&mut self) -> Vec<Value> {
        if let Some(teams) = &mut self.teams {
            return teams.finish();
        }
        self.chat
            .as_mut()
            .map_or_else(Vec::new, chat_activity::ChatActivity::finish)
    }
}

pub struct Presenter {
    compact_tool_notices: bool,
    grouped_tool_repeats: bool,
    tool_repeats:
        std::collections::HashMap<String, (String, std::collections::HashMap<String, String>)>,
    options: Value,
    matrix_file_paths: Option<bool>,
    matrix_file_labels: bool,
    connector_presentation: bool,
    workspace: bool,
    slack: bool,
    entries: Vec<Value>,
    pages: std::collections::HashMap<usize, String>,
    event_states: std::collections::HashMap<String, String>,
    started: std::collections::HashSet<String>,
    last_event: String,
    fallback_sequence: usize,
    last_fallback: Option<String>,
}
impl Presenter {
    pub fn new(options: Value) -> Self {
        Self {
            options,
            matrix_file_paths: None,
            matrix_file_labels: false,
            connector_presentation: false,
            compact_tool_notices: false,
            grouped_tool_repeats: false,
            tool_repeats: Default::default(),
            workspace: false,
            slack: false,
            entries: vec![],
            pages: Default::default(),
            event_states: Default::default(),
            started: Default::default(),
            last_event: String::new(),
            fallback_sequence: 0,
            last_fallback: None,
        }
    }
    fn with_connector_presentation(mut self, enabled: bool) -> Self {
        self.connector_presentation = enabled;
        self
    }
    pub fn update(&mut self, update: &Value) -> Vec<Value> {
        let mode = if self.options["showCalls"] == false {
            "off"
        } else {
            self.options["mode"].as_str().unwrap_or("events")
        };
        if mode == "off" {
            return vec![];
        }
        let id = if let Some(id) = update["toolCallId"].as_str().filter(|id| {
            !id.is_empty()
                && (!self.workspace || (id.len() <= 1024 && !id.chars().any(char::is_control)))
        }) {
            id.to_owned()
        } else if self.workspace {
            return vec![];
        } else {
            let name = update["title"]
                .as_str()
                .filter(|name| !name.is_empty())
                .or_else(|| update["name"].as_str().filter(|name| !name.is_empty()));
            let id = if update["sessionUpdate"] != "tool_call" {
                name.filter(|name| self.entries.iter().any(|entry| entry["id"] == *name))
                    .map(str::to_owned)
                    .or_else(|| self.last_fallback.clone())
            } else {
                name.map(str::to_owned)
            };
            let id = id.unwrap_or_else(|| {
                loop {
                    let id = format!("tool:{}", self.fallback_sequence);
                    self.fallback_sequence += 1;
                    if !self.entries.iter().any(|entry| entry["id"] == id) {
                        break id;
                    }
                }
            });
            self.last_fallback = Some(id.clone());
            id
        };
        let position = self.entries.iter().position(|entry| entry["id"] == id);
        let index = if let Some(index) = position {
            index
        } else {
            if self.entries.len()
                >= if self.workspace {
                    WORKSPACE_TOOL_LIMIT
                } else {
                    1024
                }
            {
                return vec![];
            }
            self.entries.push(json!({"id":id,"tool":update["title"].as_str().or(update["name"].as_str()).unwrap_or("unknown"),"description":"","status":"pending","details":{}}));
            self.entries.len() - 1
        };
        let entry = &mut self.entries[index];
        // Structured operation names outrank display titles and coarse ACP
        // kinds. Sparse status updates keep the previously resolved action.
        if let Some(action) = update["name"].as_str().and_then(tool_action).or_else(|| {
            if entry["action"].is_null() {
                update["title"]
                    .as_str()
                    .and_then(tool_action)
                    .or_else(|| update["kind"].as_str().and_then(tool_action))
            } else {
                None
            }
        }) {
            entry["action"] = action.into();
        }
        if self.workspace
            && let Some(kind) = update["kind"].as_str()
            && entry["operation"] != "execute"
        {
            entry["operation"] = bounded_presentation_text(kind).into();
        }
        if entry["tool"] == "unknown"
            && let Some(name) = update["title"].as_str().or(update["name"].as_str())
        {
            entry["tool"] = name.into();
        }
        let mut arguments = if let Some(text) = update["rawInput"].as_str() {
            serde_json::from_str(text).unwrap_or_else(|_| json!({"raw":text}))
        } else {
            update["rawInput"].clone()
        };
        if let Some(name) = native_tool_name(&arguments) {
            // Preserve the app-server's explicit identity, even when the
            // name overlaps a shell alias or a later update omits input.
            entry["native_tool"] = bounded_presentation_text(name).into();
            if self.workspace {
                entry["tool"] = bounded_presentation_text(name).into();
            }
        }
        if self.workspace
            && self.options["showArguments"] != true
            && !entry["native_tool"].is_string()
            && is_console_tool(&entry["operation"], string(entry, "tool"))
        {
            // Some adapters use the command itself as the tool title. Replace
            // it before either the text or structured notice is built.
            entry["tool"] = HIDDEN_COMMAND_LABEL.into();
            entry["operation"] = "execute".into();
        }
        if self.matrix_file_paths.is_some() {
            if string(entry, "tool").eq_ignore_ascii_case("subagent") {
                entry["matrix_subagent"] = true.into();
            }
            if update["kind"] == "execute"
                || matches!(
                    string(entry, "tool").to_ascii_lowercase().as_str(),
                    "execute" | "executing" | "exec_command"
                )
            {
                entry["tool"] = "exec".into();
            } else if self.matrix_file_labels
                && let Some(name) = update["name"].as_str().filter(|name| file_tool(name))
            {
                // The adapter's display title may be prose rather than a tool name.
                entry["tool"] = name.into();
            }
            if let Some(kind) = update["kind"]
                .as_str()
                .filter(|k| matches!(*k, "read" | "edit"))
            {
                entry["file_kind"] = kind.into();
            }
            if !file_tool(string(entry, "tool"))
                && let Some(kind) = entry["file_kind"].as_str()
            {
                entry["tool"] = kind.to_owned().into();
            }
        }
        if self.matrix_file_paths.is_some()
            && entry["tool"] == "exec"
            && let Some(args) = arguments.as_object_mut()
            && !args.get("command").is_some_and(Value::is_string)
            && let Some(code) = args.get("code").and_then(Value::as_str)
        {
            args.insert("command".into(), code.to_owned().into());
            args.remove("code");
        }
        if self.matrix_file_paths.is_some()
            && file_tool(string(entry, "tool"))
            && let Some(args) = arguments.as_object_mut()
        {
            let patch_paths = matrix_patch_paths(string(entry, "tool"), args);
            for key in FILE_ARGUMENTS {
                if let Some(path) = args.get(key).and_then(Value::as_str) {
                    if self.matrix_file_paths == Some(false) {
                        args.insert(key.into(), filename(path).into());
                    }
                } else {
                    args.remove(key);
                }
            }
            if !patch_paths.is_empty() {
                let labels = patch_paths
                    .iter()
                    .map(|path| {
                        if self.matrix_file_paths == Some(false) {
                            filename(path)
                        } else {
                            path.clone()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                args.insert("filePath".into(), labels.into());
            }
        }
        if arguments.as_object().is_some_and(|args| !args.is_empty()) {
            entry["description"] = if self.matrix_file_paths.is_some()
                && file_tool(string(entry, "tool"))
                && self.options["showArguments"] != true
            {
                let files = arguments
                    .as_object()
                    .unwrap()
                    .iter()
                    .filter(|(key, _)| FILE_ARGUMENTS.contains(&key.as_str()))
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect::<serde_json::Map<_, _>>();
                argument_description(&Value::Object(files)).into()
            } else {
                argument_description(&arguments).into()
            };
            if self.matrix_file_paths.is_some() && read_tool(string(entry, "tool")) {
                entry["read_range"] = requested_read_range(&arguments).into();
                if let Some(range) = entry["read_range"].as_str().filter(|s| !s.is_empty()) {
                    entry["description"] =
                        format!("{} ({range})", string(entry, "description")).into();
                }
            }
            entry["details"] = arguments;
        }
        entry["status"] = match update["status"].as_str() {
            Some("in_progress" | "running") => "running",
            Some("completed") => "completed",
            Some("failed") => "failed",
            _ => entry["status"].as_str().unwrap_or("pending"),
        }
        .into();
        let arguments_visible = self.options["showArguments"] == true;
        let sanitized_files = self.matrix_file_paths.is_some();
        let matrix_file_labels = self.matrix_file_labels;
        let text_details_visible = |entry: &Value| {
            entry_text_details_visible(
                entry,
                arguments_visible,
                sanitized_files,
                matrix_file_labels,
            )
        };
        let telegram_label = self
            .compact_tool_notices
            .then(|| telegram_tool_label(entry, self.options["showSkillNames"] == true))
            .flatten();
        let compact_adapter_event = self.compact_tool_notices
            && matches!(
                entry["details"]["type"].as_str(),
                Some("commandExecution" | "mcpToolCall" | "dynamicToolCall" | "fileChange")
            );
        let compact_event = compact_adapter_event || telegram_label.is_some();
        if update["nativeOpenCodeShell"] == true {
            entry["nativeOpenCodeShell"] = true.into();
        }
        let telegram_shell =
            self.compact_tool_notices && entry["nativeOpenCodeShell"] == true && !compact_event;
        if mode == "events" {
            let details = &entry["details"];
            // Only calls with an explicit backend tool identity can be
            // correlated. Shell commands keep their own keyed rows.
            let grouped_repeat_key = (self.grouped_tool_repeats
                && entry["action"] != "skill"
                && details["tool"].as_str().and_then(tool_action) != Some("skill"))
            .then(|| mcp_repeat_key(details))
            .flatten();
            let grouped_repeat = grouped_repeat_key.is_some();
            // Some adapters report a tool before supplying arguments (or
            // never supply them). A generic grouped row still tracks that
            // operation, but must not display an arbitrary adapter title.
            let grouped_generic = self.grouped_tool_repeats
                && !grouped_repeat
                && entry["action"].is_null()
                && telegram_label.is_none()
                && matches!(
                    update["sessionUpdate"].as_str(),
                    Some("tool_call" | "tool_call_update")
                );
            let grouped_standard = grouped_generic
                || (self.grouped_tool_repeats
                    && entry["action"]
                        .as_str()
                        .is_some_and(|action| action != "skill"));
            let structured = self.connector_presentation || grouped_repeat || grouped_standard;
            let terminal = matches!(entry["status"].as_str(), Some("completed" | "failed"));
            // Matrix emits one notice per call. Wait for the filename instead
            // of letting an input-start update consume that notice.
            let waiting_for_matrix_read = self.matrix_file_paths.is_some()
                && entry["action"] == "read"
                && first_text_argument(&entry["details"], &FILE_ARGUMENTS).is_none();
            if (!structured && self.started.contains(&id))
                || (!grouped_repeat
                    && !grouped_standard
                    && !terminal
                    && (waiting_for_matrix_read
                        || (!self.workspace
                            && entry["action"].is_null()
                            && entry["description"] == "")))
            {
                return vec![];
            }
            self.started.insert(id.clone());
            let text_details_visible =
                text_details_visible(entry) && !compact_event && !telegram_shell && !grouped_repeat;
            let message = if grouped_generic {
                "⚙️ Tool".into()
            } else if let Some(label) = &telegram_label {
                label.clone()
            } else if !entry["action"].is_null() {
                hermes(entry, text_details_visible)
            } else if text_details_visible && entry["description"] != "" {
                format!(
                    "{} [{}]",
                    string(entry, "description"),
                    string(entry, "tool")
                )
            } else {
                format!("[{}]", string(entry, "tool"))
            };
            if !structured && self.last_event == message {
                return vec![];
            }
            self.last_event = message.clone();
            let mut event = json!({"type":"activity","activityId":id,"message":message});
            if structured {
                let mut presentation = if grouped_generic {
                    json!({
                        "kind":"tool_call", "tool":"Tool", "status":entry["status"],
                        "arguments":null
                    })
                } else {
                    tool_activity_presentation(
                        entry,
                        arguments_visible && !compact_event && !telegram_shell && !grouped_repeat,
                        self.workspace,
                    )
                };
                if let Some(label) = telegram_label {
                    presentation["tool"] = label.into();
                }
                if grouped_standard && !grouped_repeat {
                    presentation["standardNotice"] = true.into();
                }
                if telegram_shell
                    && self.options["showOpenCodeCommandPreview"] == true
                    && let Some(command) = entry["details"]["command"]
                        .as_str()
                        .and_then(telegram_shell_preview)
                {
                    presentation["command"] = command.into();
                }
                let mut notice_id = id.clone();
                let repeat_key = if grouped_repeat {
                    presentation["tool"] =
                        bounded_presentation_text(details["tool"].as_str().unwrap()).into();
                    grouped_repeat_key
                } else if self.compact_tool_notices && telegram_label_is_command(&presentation) {
                    if details["type"] == "commandExecution" {
                        details["command"]
                            .as_str()
                            .map(|command| format!("command:{command}"))
                    } else {
                        mcp_repeat_key(details)
                    }
                } else {
                    None
                };
                if let Some(key) = repeat_key {
                    let (first, calls) = self
                        .tool_repeats
                        .entry(key)
                        .or_insert_with(|| (id.clone(), Default::default()));
                    let status = string(&presentation, "status");
                    let previous = calls.entry(id.clone()).or_default();
                    if !matches!(previous.as_str(), "completed" | "failed") {
                        *previous = status.to_owned();
                    }
                    if grouped_repeat {
                        presentation["repeatCount"] = calls.len().into();
                        presentation["repeatHasFailure"] =
                            calls.values().any(|status| status == "failed").into();
                    } else if calls.len() > 1 {
                        let label = string(&presentation, "tool");
                        presentation["tool"] = format!("{label} ({}x)", calls.len()).into();
                    }
                    presentation["status"] = if calls
                        .values()
                        .any(|s| !matches!(s.as_str(), "completed" | "failed"))
                    {
                        "running"
                    } else if calls.values().any(|s| s == "failed") {
                        "failed"
                    } else {
                        "completed"
                    }
                    .into();
                    notice_id = first.clone();
                    event["activityId"] = notice_id.clone().into();
                }
                if self.event_states.get(&notice_id) == Some(&presentation.to_string()) {
                    return vec![];
                }
                self.event_states
                    .insert(notice_id, presentation.to_string());
                event["toolPresentation"] = presentation;
            }
            return vec![event];
        }
        let maximum = self.options["maxTraceEntries"]
            .as_u64()
            .unwrap_or(20)
            .clamp(1, 1024) as usize;
        // A Slack trace page is one editable message. Bound it before assigning
        // page IDs so larger configured traces get more pages, not fewer rows.
        let maximum = if self.slack { maximum.min(20) } else { maximum };
        let page_count = if mode == "status" {
            1
        } else {
            self.entries.len().div_ceil(maximum)
        };
        let completed = self
            .entries
            .iter()
            .filter(|entry| matches!(entry["status"].as_str(), Some("completed" | "failed")))
            .count();
        let active = self
            .entries
            .iter()
            .rev()
            .find(|entry| matches!(entry["status"].as_str(), Some("pending" | "running")));
        let plural = if completed == 1 { "" } else { "s" };
        let mut output = vec![];
        for page in 0..page_count {
            let entries =
                &self.entries[page * maximum..((page + 1) * maximum).min(self.entries.len())];
            let message = if mode == "status" {
                match active {
                    Some(entry) => format!(
                        "Working...\nCurrent: {}\nCompleted: {completed} tool{plural}",
                        format_entry(entry, text_details_visible(entry))
                    ),
                    None => format!("Completed {completed} tool{plural}."),
                }
            } else if mode == "hermes" {
                let mut groups: Vec<(String, usize)> = vec![];
                for entry in entries {
                    let message = hermes(entry, text_details_visible(entry));
                    if let Some((previous, count)) = groups.last_mut()
                        && previous == &message
                        && !message.contains("```")
                    {
                        *count += 1;
                    } else {
                        groups.push((message, 1));
                    }
                }
                groups
                    .into_iter()
                    .map(|(text, count)| {
                        if count > 1 {
                            format!("{text} (×{count})")
                        } else {
                            text
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            } else {
                let phase = if entries
                    .iter()
                    .any(|entry| matches!(entry["status"].as_str(), Some("pending" | "running")))
                {
                    "working"
                } else if page == page_count - 1 && active.is_none() {
                    "completed"
                } else {
                    "continued"
                };
                let part = if page_count > 1 {
                    format!("part {}/{page_count}, ", page + 1)
                } else {
                    String::new()
                };
                format!(
                    "Tool trace ({part}{phase})\n\n{}",
                    entries
                        .iter()
                        .map(|entry| format_entry(entry, text_details_visible(entry)))
                        .collect::<Vec<_>>()
                        .join("\n")
                )
            };
            let mut event =
                json!({"type":"activity","activityId":format!("trace:{page}"),"message":message});
            let key = if self.connector_presentation {
                // Slack shows the current tool on the newest page if it is not
                // already a row there. Don't copy it onto every historical page.
                let page_active = if self.slack && mode != "status" {
                    active.filter(|entry| page + 1 == page_count && !entries.contains(entry))
                } else {
                    active
                };
                let presentation = tool_page_presentation(
                    mode,
                    entries,
                    self.options["showArguments"] == true,
                    completed,
                    page_active,
                    page,
                    page_count,
                    self.workspace,
                );
                // Native rendering consumes status and literal metadata, not
                // just the legacy message. In particular Hermes messages do
                // not change when a running tool completes.
                let mut visible = presentation.clone();
                if mode != "status" {
                    // Non-status pages use only whether work remains, not the
                    // arguments of an active tool on another page.
                    if !self.slack {
                        visible["active"] = (!presentation["active"].is_null()).into();
                    }
                    visible.as_object_mut().unwrap().remove("completed");
                }
                event["toolPresentation"] = presentation;
                visible.to_string()
            } else {
                message
            };
            if self.pages.get(&page) != Some(&key) {
                self.pages.insert(page, key);
                output.push(event);
            }
        }
        output
    }
}
const FILE_ARGUMENTS: [&str; 4] = ["filePath", "file_path", "path", "target_file"];
/// Extract only file-operation headers, never changed lines or the patch body.
/// This is Matrix presentation data; provider inputs and other platforms are unchanged.
fn matrix_patch_paths(tool: &str, args: &serde_json::Map<String, Value>) -> Vec<String> {
    if !matches!(
        tool.to_ascii_lowercase().as_str(),
        "patch" | "apply_patch" | "edit"
    ) || FILE_ARGUMENTS.iter().any(|key| {
        args.get(*key)
            .and_then(Value::as_str)
            .is_some_and(|path| !path.trim().is_empty())
    }) {
        return vec![];
    }
    let Some(patch) = ["patch", "patchText", "patch_text"]
        .iter()
        .find_map(|key| args.get(*key).and_then(Value::as_str))
        .filter(|patch| patch.len() <= 1024 * 1024)
    else {
        return vec![];
    };
    let mut lines = patch.trim().lines();
    if lines.next() != Some("*** Begin Patch")
        || patch.trim().lines().last() != Some("*** End Patch")
    {
        return vec![];
    }
    let mut paths = vec![];
    let mut move_allowed = false;
    for line in lines {
        if line == "*** End Patch" {
            break;
        }
        let is_update = line.starts_with("*** Update File: ");
        let path = ["*** Update File: ", "*** Add File: ", "*** Delete File: "]
            .iter()
            .find_map(|prefix| line.strip_prefix(prefix))
            .or_else(|| {
                (tool.eq_ignore_ascii_case("apply_patch") && move_allowed)
                    .then(|| line.strip_prefix("*** Move to: "))
                    .flatten()
            })
            .map(str::trim)
            .filter(|path| !path.is_empty());
        if let Some(path) = path
            && !paths.iter().any(|existing| existing == path)
        {
            if paths.len() == 32 {
                paths.push("…".into());
                break;
            }
            paths.push(path.to_owned());
        }
        move_allowed = is_update;
    }
    paths
}
fn read_tool(tool: &str) -> bool {
    matches!(
        tool.to_ascii_lowercase().as_str(),
        "read" | "read_file" | "readfile"
    )
}
fn requested_read_range(arguments: &Value) -> String {
    let start = match arguments.get("offset") {
        None if arguments.get("limit").is_some() => 1,
        Some(value) => match value.as_u64().filter(|n| *n > 0) {
            Some(start) => start,
            None => return String::new(),
        },
        None => return String::new(),
    };
    let count = match arguments.get("limit") {
        None => return format!("requested from line {start}"),
        Some(value) => match value.as_u64().filter(|n| *n > 0) {
            Some(count) => count,
            None => return String::new(),
        },
    };
    start
        .checked_add(count - 1)
        .map(|end| format!("requested lines {start}–{end}"))
        .unwrap_or_default()
}
fn file_tool(tool: &str) -> bool {
    matches!(
        tool.to_ascii_lowercase().as_str(),
        "read"
            | "read_file"
            | "readfile"
            | "edit"
            | "write"
            | "write_file"
            | "apply_patch"
            | "patch"
            | "multiedit"
    )
}
fn filename(path: &str) -> String {
    path.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
        .to_owned()
}
fn entry_text_details_visible(
    entry: &Value,
    configured: bool,
    sanitized_files: bool,
    matrix_file_labels: bool,
) -> bool {
    // This exception is for rendered file labels only, not structured arguments.
    // Other grouped connectors reuse path sanitation without opting in here.
    configured
        || (sanitized_files
            && file_tool(string(entry, "tool"))
            && match entry["action"].as_str() {
                None | Some("read") => true,
                Some("write" | "edit") => matrix_file_labels,
                _ => false,
            })
}
fn format_entry(entry: &Value, arguments: bool) -> String {
    let detail = if let Some(text) = action_text(entry, arguments) {
        text
    } else if arguments && entry["description"] != "" {
        format!(
            "{} [{}]",
            string(entry, "description"),
            string(entry, "tool")
        )
    } else {
        format!("[{}]", string(entry, "tool"))
    };
    format!("[{}] {detail}", string(entry, "status"))
}
pub fn argument_description(arguments: &Value) -> String {
    arguments
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, value)| {
            !key.eq_ignore_ascii_case("description") && !value.is_null() && **value != ""
        })
        .take(3)
        .map(|(key, value)| {
            let value = value
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| value.to_string());
            let compact = value.split_whitespace().collect::<Vec<_>>().join(" ");
            let units: Vec<_> = compact.encode_utf16().collect();
            let value = if units.len() <= 80 {
                compact
            } else if [
                "path",
                "filepath",
                "file_path",
                "cwd",
                "workdir",
                "directory",
                "dir",
                "folder",
                "url",
                "uri",
            ]
            .contains(&key.to_ascii_lowercase().as_str())
            {
                format!(
                    "...{}",
                    String::from_utf16_lossy(&units[units.len() - 77..])
                )
            } else {
                format!("{}...", String::from_utf16_lossy(&units[..77]))
            };
            format!("{key}={value}")
        })
        .collect::<Vec<_>>()
        .join(", ")
}
pub fn compact(text: &str, path: bool) -> String {
    let text = regex::Regex::new(r"\s+")
        .unwrap()
        .replace_all(&text.replace('`', "'"), " ")
        .trim()
        .to_owned();
    let units: Vec<_> = text.encode_utf16().collect();
    if units.len() <= 180 {
        text
    } else if path {
        format!("…{}", String::from_utf16_lossy(&units[units.len() - 179..]))
    } else {
        format!("{}…", String::from_utf16_lossy(&units[..179]))
    }
}
/// Connector metadata is literal text for native renderers, not a raw-input clone.
/// Serialization stops at the bounded presentation sink rather than allocating a
/// whole JSON string before selecting a visible prefix.
pub const PRESENTATION_UTF16_LIMIT: usize = 180;
const TRUNCATED_PRESENTATION_SUFFIX: &str = "… (truncated)";
const PRESENTATION_PREFIX_UTF16_LIMIT: usize =
    PRESENTATION_UTF16_LIMIT - TRUNCATED_PRESENTATION_SUFFIX.len();
const MAX_UTF8_BYTES_PER_UTF16_UNIT: usize = 3;
const MAX_PRESENTATION_JSON_STRING_BYTES: usize =
    2 + 2 * MAX_UTF8_BYTES_PER_UTF16_UNIT * PRESENTATION_UTF16_LIMIT;
const MAX_STATUS_JSON_BYTES: usize = "\"completed\"".len();
const TOOL_CALL_PRESENTATION_FIXED_BYTES: usize =
    br#"{"kind":"tool_call","tool":,"status":,"arguments":}"#.len();
const TOOL_PAGE_PRESENTATION_FIXED_BYTES: usize =
    br#"{"kind":"tool_page","mode":,"entries":[],"completed":1024,"active":,"page":1024,"pages":1024}"#.len();
const TOOL_CALL_MAX_WIRE_BYTES: usize = TOOL_CALL_PRESENTATION_FIXED_BYTES
    + MAX_PRESENTATION_JSON_STRING_BYTES * 2
    + MAX_STATUS_JSON_BYTES;
/// Worst-case JSON wire bytes for a 1024-entry page plus a duplicated active
/// entry. Every bounded source string is at most 180 UTF-16 units, each unit is
/// at most three UTF-8 bytes, and JSON can double each byte for quotes/backslashes.
pub const TOOL_PAGE_MAX_WIRE_BYTES: usize = TOOL_PAGE_PRESENTATION_FIXED_BYTES
    + MAX_PRESENTATION_JSON_STRING_BYTES
    + 1024 * (TOOL_CALL_MAX_WIRE_BYTES + 1)
    + TOOL_CALL_MAX_WIRE_BYTES;

struct BoundedJsonWriter {
    output: String,
    pending: Vec<u8>,
    used_utf16: usize,
    limit_utf16: usize,
    truncated: bool,
    #[cfg(test)]
    accepted_bytes: usize,
}
impl BoundedJsonWriter {
    fn new(limit_utf16: usize) -> Self {
        Self {
            output: String::new(),
            pending: Vec::new(),
            used_utf16: 0,
            limit_utf16,
            truncated: false,
            #[cfg(test)]
            accepted_bytes: 0,
        }
    }
    fn append_valid(&mut self, text: &str) -> io::Result<()> {
        for character in text.chars() {
            let width = character.len_utf16();
            if self.used_utf16 + width > self.limit_utf16 {
                self.truncated = true;
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "bounded tool presentation",
                ));
            }
            self.output.push(character);
            self.used_utf16 += width;
            #[cfg(test)]
            {
                self.accepted_bytes += character.len_utf8();
            }
        }
        Ok(())
    }
}
impl Write for BoundedJsonWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.truncated {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "bounded tool presentation",
            ));
        }
        let mut remaining = bytes;
        if !self.pending.is_empty() {
            let mut partial = std::mem::take(&mut self.pending);
            let take = (4 - partial.len()).min(remaining.len());
            partial.extend_from_slice(&remaining[..take]);
            match std::str::from_utf8(&partial) {
                Ok(text) => {
                    self.append_valid(text)?;
                    remaining = &remaining[take..];
                }
                Err(error) if error.error_len().is_none() => {
                    self.pending = partial;
                    return Ok(bytes.len());
                }
                Err(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "serializer wrote invalid UTF-8",
                    ));
                }
            }
        }
        match std::str::from_utf8(remaining) {
            Ok(text) => self.append_valid(text)?,
            Err(error) if error.error_len().is_none() => {
                let valid = error.valid_up_to();
                self.append_valid(
                    std::str::from_utf8(&remaining[..valid]).expect("valid UTF-8 prefix"),
                )?;
                self.pending.extend_from_slice(&remaining[valid..]);
            }
            Err(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "serializer wrote invalid UTF-8",
                ));
            }
        }
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn bounded_presentation_text(text: &str) -> String {
    let mut output = String::new();
    let mut used = 0;
    for character in text.chars() {
        let width = character.len_utf16();
        if used + width > PRESENTATION_UTF16_LIMIT {
            let prefix = scalar_prefix(&output, PRESENTATION_PREFIX_UTF16_LIMIT);
            return format!("{prefix}{TRUNCATED_PRESENTATION_SUFFIX}");
        }
        output.push(character);
        used += width;
    }
    output
}
fn scalar_prefix(text: &str, limit_utf16: usize) -> String {
    let mut output = String::new();
    let mut used = 0;
    for character in text.chars() {
        let width = character.len_utf16();
        if used + width > limit_utf16 {
            break;
        }
        output.push(character);
        used += width;
    }
    output
}
fn literal_arguments(arguments: &Value) -> String {
    let mut writer = BoundedJsonWriter::new(PRESENTATION_UTF16_LIMIT);
    let result = serde_json::to_writer(&mut writer, arguments);
    if result.is_ok() {
        return writer.output;
    }
    if writer.truncated {
        return format!(
            "{}{}",
            scalar_prefix(&writer.output, PRESENTATION_PREFIX_UTF16_LIMIT),
            TRUNCATED_PRESENTATION_SUFFIX
        );
    }
    "null".into()
}
/// Trusted labels for platform renderers. Operational text remains separate
/// and must be sent literally by the renderer, never parsed as Markdown.
pub fn rich_tool_header(tool: &str, status: &str) -> String {
    let label = match tool.to_ascii_lowercase().as_str() {
        "bash" | "terminal" | "shell" | "exec" => "💻 terminal".into(),
        "read" | "read_file" | "readfile" => "📖 read".into(),
        "edit" | "write" | "write_file" | "apply_patch" | "patch" | "multiedit" => "🔧 edit".into(),
        "grep" | "glob" | "search_files" => "🔎 search".into(),
        _ => format!("⚙️ {}", bounded_presentation_text(tool)),
    };
    format!("{label} — {status}")
}
fn tool_action(name: &str) -> Option<&'static str> {
    match name.to_ascii_lowercase().as_str() {
        "skill" | "skill_view" | "skill_activate" => Some("skill"),
        "read" | "read_file" | "readfile" | "skill_read" => Some("read"),
        "write" | "write_file" | "writefile" | "create_file" => Some("write"),
        "edit" | "edit_file" | "editfile" | "patch" | "apply_patch" | "multiedit" => Some("edit"),
        "delete" | "delete_file" | "remove_file" => Some("delete"),
        "move" | "move_file" | "rename_file" => Some("move"),
        "search" | "grep" | "glob" | "search_files" => Some("file_search"),
        "websearch" | "web_search" | "webfetch" | "web_fetch" => Some("web_search"),
        "fetch" => Some("fetch"),
        "think" | "plan" => Some("think"),
        "switch_mode" => Some("switch_mode"),
        _ => None,
    }
}

fn action_label(action: &str) -> Option<(&'static str, &'static str)> {
    Some(match action {
        "skill" => ("📚", "Loading skill"),
        "read" => ("📖", "Reading"),
        "write" => ("📝", "Writing"),
        "edit" => ("🔧", "Editing"),
        "delete" => ("🗑️", "Deleting"),
        "move" => ("📁", "Moving"),
        "file_search" => ("🔎", "Searching files"),
        "web_search" => ("🌐", "Searching the web"),
        "fetch" => ("🌐", "Fetching"),
        "think" => ("📝", "Planning"),
        "switch_mode" => ("⚙️", "Switching mode"),
        _ => return None,
    })
}

fn first_text_argument<'a>(details: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| {
        details[key]
            .as_str()
            .filter(|value| !value.trim().is_empty())
    })
}

fn action_text(entry: &Value, arguments: bool) -> Option<String> {
    let action = entry["action"]
        .as_str()
        .or_else(|| tool_action(string(entry, "tool")))?;
    let (icon, label) = action_label(action)?;
    let (keys, separator): (&[&str], _) = match action {
        "skill" => (&["name", "id"], " "),
        "read" | "write" | "edit" => (&FILE_ARGUMENTS, " "),
        "file_search" => (&["pattern", "query"], " for "),
        "web_search" => (&["query", "url"], " — "),
        _ => (&[], ""),
    };
    let mut text = format!("{icon} {label}");
    if arguments && let Some(value) = first_text_argument(&entry["details"], keys) {
        text.push_str(separator);
        text.push_str(&compact(value, matches!(action, "read" | "write" | "edit")));
    }
    if action == "read"
        && let Some(range) = entry["read_range"].as_str().filter(|s| !s.is_empty())
    {
        text.push_str(&format!(" ({range})"));
    }
    Some(text)
}

fn native_tool_name(details: &Value) -> Option<&str> {
    if !matches!(details["type"].as_str(), Some("mcpToolCall" | "dynamicToolCall")) {
        return None;
    }
    details["tool"].as_str().filter(|tool| !tool.trim().is_empty())
}

fn mcp_repeat_key(details: &Value) -> Option<String> {
    let kind = details["type"].as_str()?;
    let scope = match kind {
        "mcpToolCall" => &details["server"],
        "dynamicToolCall" => &details["namespace"],
        _ => return None,
    };
    let tool = native_tool_name(details)?;
    Some(json!([kind, scope, tool]).to_string())
}

fn telegram_label_is_command(presentation: &Value) -> bool {
    !string(presentation, "tool").starts_with("📚 Skill")
}

#[cfg(test)]
#[test]
fn telegram_skill_name_requires_opt_in_and_a_short_identifier() {
    for (name, allowed) in [
        ("forge", true),
        ("build-tools_2", true),
        ("/private/forge", false),
        ("forge\nsecret", false),
        ("<forge>", false),
        ("", false),
    ] {
        let entry = json!({"tool":"skill", "action":"skill", "details":{"arguments":{"name":name,"query":"not-for-chat"}}});
        assert_eq!(
            telegram_tool_label(&entry, false).as_deref(),
            Some("📚 Loading skill")
        );
        let expected = if allowed {
            format!("📚 Loading skill {name}")
        } else {
            "📚 Loading skill".into()
        };
        assert_eq!(
            telegram_tool_label(&entry, true).as_deref(),
            Some(expected.as_str())
        );
    }
}

fn telegram_tool_label(entry: &Value, show_skill_names: bool) -> Option<String> {
    let details = &entry["details"];
    let skill_notice = |name: Option<&str>| {
        let (icon, label) = action_label("skill")?;
        let name = name.filter(|name| {
            let bytes = name.as_bytes();
            show_skill_names
                && (1..=64).contains(&bytes.len())
                && bytes[0].is_ascii_alphanumeric()
                && bytes
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        });
        Some(match name {
            Some(name) => format!("{icon} {label} {name}"),
            None => format!("{icon} {label}"),
        })
    };
    if details["type"] == "commandExecution" {
        let actions = details["commandActions"].as_array()?;
        if let [action] = actions.as_slice()
            && action["type"] == "read"
            && let Some(path) = action["path"].as_str()
        {
            let mut parts = std::path::Path::new(path).components().rev();
            if let (Some(file), Some(name), Some(skills), Some(root)) =
                (parts.next(), parts.next(), parts.next(), parts.next())
                && file.as_os_str() == "SKILL.md"
                && skills.as_os_str() == "skills"
                && matches!(
                    root.as_os_str().to_str(),
                    Some(".agents" | ".codex" | ".hermes" | ".claude")
                )
                && let std::path::Component::Normal(name) = name
            {
                return skill_notice(name.to_str());
            }
        }
    }
    if details["type"] == "fileChange" {
        let changes = details["changes"].as_array()?;
        let names: Vec<_> = changes
            .iter()
            .filter_map(|change| {
                let path = std::path::Path::new(change["path"].as_str()?);
                let name = path.file_name()?.to_str()?;
                Some(bounded_presentation_text(name))
            })
            .take(3)
            .collect();
        if names.is_empty() {
            return Some("📝 File change".into());
        }
        let more = changes.len().saturating_sub(names.len());
        let suffix = if more > 0 {
            format!(" (+{more} more)")
        } else {
            String::new()
        };
        return Some(format!("📝 File change: {}{suffix}", names.join(", ")));
    }
    let tool = details["tool"]
        .as_str()
        .or_else(|| entry["tool"].as_str())?;
    if entry["action"].as_str().or_else(|| tool_action(tool)) == Some("skill") {
        return skill_notice(
            details["arguments"]["name"]
                .as_str()
                .or_else(|| details["name"].as_str()),
        );
    }
    None
}

// Compact notices are chat-visible. Do not echo arbitrary shell arguments, which
// can contain secrets even when they are not in a recognizable token format.
fn telegram_shell_preview(command: &str) -> Option<&str> {
    let command = command.trim_matches(' ');
    if command.len() > 160 || command.chars().any(char::is_control) {
        return None;
    }
    let mut words = command.split_ascii_whitespace();
    match (words.next(), words.next()) {
        (Some("git"), Some("status"))
            if words.all(|word| {
                matches!(word, "--short" | "-s" | "--branch" | "-b" | "--porcelain")
            }) =>
        {
            Some(command)
        }
        (Some("gh"), Some("pr")) if words.next() == Some("list") => {
            while let Some(flag) = words.next() {
                let valid = match flag {
                    "--state" | "-s" => {
                        matches!(words.next(), Some("open" | "closed" | "merged" | "all"))
                    }
                    "--limit" | "-L" => words
                        .next()
                        .and_then(|word| word.parse::<u16>().ok())
                        .is_some_and(|limit| (1..=1000).contains(&limit)),
                    "--json" => words.next().is_some_and(|fields| {
                        fields.split(',').all(|field| {
                            matches!(
                                field,
                                "number"
                                    | "title"
                                    | "url"
                                    | "isDraft"
                                    | "state"
                                    | "baseRefName"
                                    | "headRefName"
                                    | "updatedAt"
                            )
                        })
                    }),
                    _ => false,
                };
                if !valid {
                    return None;
                }
            }
            Some(command)
        }
        _ => None,
    }
}

fn tool_activity_presentation(entry: &Value, arguments_visible: bool, workspace: bool) -> Value {
    let tool = bounded_presentation_text(entry["tool"].as_str().unwrap_or("unknown"));
    let details = &entry["details"];
    let mut presentation = json!({
        "kind":"tool_call",
        "tool":tool,
        "status":bounded_presentation_text(entry["status"].as_str().unwrap_or("pending")),
        "arguments":arguments_visible.then(|| literal_arguments(details))
    });
    // Workspace renders the action label ahead of the tool title. Don't let
    // a familiar alias mask a named native tool, except for established
    // skill notices whose label intentionally avoids disclosure.
    if let Some(action) = entry["action"].as_str()
        && (!workspace || !entry["native_tool"].is_string() || action == "skill")
        && let Some((icon, label)) = action_label(action)
    {
        presentation["icon"] = icon.into();
        presentation["label"] = label.into();
    }
    if workspace {
        let terminal = !entry["native_tool"].is_string()
            && is_console_tool(&entry["operation"], &tool);
        let skill = entry["action"] == "skill";
        let preview = |keys: &[&str]| {
            keys.iter()
                .filter_map(|key| details[*key].as_str())
                .find(|text| !text.is_empty())
                .map(bounded_presentation_text)
        };
        presentation["id"] = entry["id"].clone();
        presentation["operation"] = if terminal {
            "execute"
        } else if skill {
            "skill"
        } else {
            "tool"
        }
        .into();
        if terminal {
            // Keep the reason for an absent preview explicit through live and
            // retained Workspace activity. This metadata is not an opt-in
            // and never changes which arguments or output may be shown.
            if arguments_visible {
                let command = preview(&["command", "cmd", "code"]);
                presentation["commandPreview"] = if command.is_some() {
                    "available"
                } else {
                    "unreported"
                }
                .into();
                // Keep the bounded reported command for the explicit copy/disclosure
                // control while providing a compact, shell-unwrapped inline preview.
                presentation["commandDisplay"] = json!(["command", "cmd", "code"]
                    .iter().filter_map(|key| details[*key].as_str())
                    .find(|text| !text.is_empty())
                    .and_then(chat_activity::literal_command_preview));
                presentation["command"] = json!(command);
            } else {
                presentation["commandPreview"] = "hidden".into();
            }
        }
        if arguments_visible {
            if skill && !terminal {
                presentation["skill"] = json!(preview(&["name", "id"]));
            }
            if details.as_object().is_some_and(|args| args.is_empty()) {
                presentation["arguments"] = Value::Null;
            }
        }
    }
    presentation
}
fn tool_page_presentation(
    mode: &str,
    entries: &[Value],
    arguments_visible: bool,
    completed: usize,
    active: Option<&Value>,
    page: usize,
    pages: usize,
    workspace: bool,
) -> Value {
    json!({
        "kind":"tool_page",
        "mode":bounded_presentation_text(mode),
        "entries":entries.iter().map(|entry| tool_activity_presentation(entry, arguments_visible, workspace)).collect::<Vec<_>>(),
        "completed":completed,
        "active":active.map(|entry| tool_activity_presentation(entry, arguments_visible, workspace)),
        "page":page + 1,
        "pages":pages,
    })
}
fn connector_presentation(platform: &str) -> bool {
    matches!(platform, "telegram" | "workspace" | "slack")
}
pub fn hermes(entry: &Value, arguments: bool) -> String {
    let first = |keys: &[&str]| {
        keys.iter().find_map(|key| {
            if arguments {
                entry["details"][key]
                    .as_str()
                    .filter(|value| !value.trim().is_empty())
            } else {
                None
            }
        })
    };
    let file = first(&FILE_ARGUMENTS);
    let tool = string(entry, "tool").to_lowercase();
    let mut result = action_text(entry, arguments).unwrap_or_else(|| match tool.as_str() {
        "bash" | "terminal" | "shell" | "exec" => format!(
            "💻 terminal{}",
            first(&["command", "cmd"])
                .map(|command| format!("\n```\n{}\n```", compact(command, false)))
                .unwrap_or_default()
        ),
        "edit" | "write" | "write_file" | "apply_patch" | "patch" | "multiedit" => format!(
            "🔧 Editing{}",
            file.map(|file| format!(" {}", compact(file, true)))
                .unwrap_or_default()
        ),
        "subagent" if entry["matrix_subagent"] == true => {
            let role = first(&["subagent_type", "agent"]).unwrap_or_default();
            let task = first(&["description"]).unwrap_or_default();
            let summary = match (role.is_empty(), task.is_empty()) {
                (false, false) => format!("{role} — {task}"),
                (false, true) => role.to_owned(),
                (true, false) => task.to_owned(),
                (true, true) => String::new(),
            };
            format!(
                "🤖 Subagent{}",
                if summary.is_empty() {
                    String::new()
                } else {
                    format!(" {}", compact(&summary, false))
                }
            )
        }
        "todowrite" | "todo" => "📝 Updating task list".into(),
        _ => format!("⚙️ {}", compact(string(entry, "tool"), false)),
    });
    if entry["status"] == "failed" {
        result.push_str("\n⚠️ failed");
    }
    result
}
pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
pub fn matrix_notice(text: &str, rich: bool) -> Value {
    if !rich {
        return json!({"msgtype":"m.notice","body":format!("> {text}")});
    }
    let fences = regex::Regex::new(r"```\n[\s\S]*?\n```").unwrap();
    let mut html = String::new();
    let mut previous = 0;
    for fence in fences.find_iter(text) {
        html.push_str(&escape(&text[previous..fence.start()]).replace('\n', "<br>"));
        html.push_str(&format!(
            "<pre><code>{}</code></pre>",
            escape(&text[fence.start() + 4..fence.end() - 4])
        ));
        previous = fence.end();
    }
    html.push_str(&escape(&text[previous..]).replace('\n', "<br>"));
    html = regex::Regex::new(r"(?:<br>)+<pre>")
        .unwrap()
        .replace_all(&html, "<pre>")
        .into_owned();
    html = regex::Regex::new(r"</pre>(?:<br>)+")
        .unwrap()
        .replace_all(&html, "</pre>")
        .into_owned();
    json!({"msgtype":"m.notice","body":text,"format":"org.matrix.custom.html","formatted_body":html})
}
pub fn call(activity: &Value, options: &Value, editable: bool) -> Option<String> {
    let mode = if options["showCalls"] == false {
        "off"
    } else {
        options["mode"].as_str().unwrap_or("events")
    };
    if activity["type"] != "tool_start" || mode == "off" || (editable && mode != "events") {
        return None;
    }
    let tool = activity["tool"].as_str().unwrap_or("unknown");
    let description = string(activity, "description").trim();
    Some(
        if options["showArguments"] == true && !description.is_empty() {
            format!("{description} [{tool}]")
        } else {
            format!("[{tool}]")
        },
    )
}
pub fn markdown(text: &str) -> String {
    use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, TagEnd};
    let parser = Parser::new_ext(text, Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES).map(
        |event| match event {
            Event::Html(html) | Event::InlineHtml(html) => Event::Text(html),
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            }) => {
                let lower = dest_url.to_ascii_lowercase();
                let safe = if lower.starts_with("javascript:")
                    || lower.starts_with("data:")
                    || lower.starts_with("vbscript:")
                {
                    CowStr::from("#")
                } else {
                    dest_url
                };
                Event::Start(Tag::Link {
                    link_type,
                    dest_url: safe,
                    title,
                    id,
                })
            }
            Event::Start(Tag::Image { .. }) => Event::Text(CowStr::from("[image]")),
            Event::End(TagEnd::Image) => Event::Text(CowStr::from("")),
            _ => event,
        },
    );
    let mut html = String::new();
    pulldown_cmark::html::push_html(&mut html, parser);
    html
}

#[cfg(test)]
mod terminal_presentation_tests {
    use super::*;

    #[test]
    fn telegram_groups_distinct_mcp_calls_under_the_first_notice() {
        let options =
            json!({"mode":"events","showCalls":true,"showArguments":true,"showOutputFor":[]});
        let mut telegram = TurnPresenter::new(options, "telegram", Value::Null);
        let call = |id, status| json!({"sessionUpdate":"tool_call","toolCallId":id,"title":"github.get_pr_info","kind":"other","status":status,"rawInput":{"type":"mcpToolCall","server":"codex_apps","tool":"github.get_pr_info"}});
        for (id, status, label, aggregate) in [
            ("a", "in_progress", "github.get_pr_info", "running"),
            ("b", "in_progress", "github.get_pr_info (2x)", "running"),
            ("c", "in_progress", "github.get_pr_info (3x)", "running"),
            ("a", "completed", "", ""),
            ("b", "completed", "", ""),
            ("c", "completed", "github.get_pr_info (3x)", "completed"),
        ] {
            let out = telegram.calls.update(&call(id, status));
            if label.is_empty() {
                assert!(out.is_empty(), "{out:?}");
                continue;
            }
            assert_eq!(out[0]["activityId"], "a");
            assert_eq!(out[0]["toolPresentation"]["tool"], label);
            assert_eq!(out[0]["toolPresentation"]["status"], aggregate);
        }
    }

    #[test]
    fn telegram_labels_a_structured_skill_read_but_not_arbitrary_shell_text() {
        let evidence = json!({"details":{"type":"commandExecution","commandActions":[{"type":"read","path":"/home/user/.codex/skills/forge/SKILL.md"}]}});
        assert_eq!(
            telegram_tool_label(&evidence, false).as_deref(),
            Some("📚 Loading skill")
        );
        assert_eq!(
            telegram_tool_label(&evidence, true).as_deref(),
            Some("📚 Loading skill forge")
        );
        let shell_text = json!({"details":{"type":"commandExecution","command":"echo /home/user/.codex/skills/forge/SKILL.md"}});
        assert!(telegram_tool_label(&shell_text, true).is_none());
    }

    #[test]
    fn telegram_labels_structured_file_changes_and_explicit_skill_calls() {
        let options = json!({"mode":"events","showArguments":true,"showOutputFor":[]});
        let mut telegram = TurnPresenter::new(options, "telegram", Value::Null);
        for (id, title, kind, raw, label) in [
            (
                "a",
                "fileChange",
                "edit",
                json!({"type":"fileChange","changes":[{"path":"/private/project/notes.md","diff":"private-diff"}]}),
                "📝 File change: notes.md",
            ),
            (
                "b",
                "skill_view",
                "other",
                json!({"type":"mcpToolCall","tool":"skill_view","arguments":{"name":"forge","extra":"private-diff"}}),
                "📚 Loading skill",
            ),
            (
                "c",
                "github.fetch_workflow_run_jobs",
                "other",
                json!({"type":"mcpToolCall","tool":"github.fetch_workflow_run_jobs","arguments":{"marker":"private-diff"}}),
                "github.fetch_workflow_run_jobs",
            ),
        ] {
            let update = json!({"sessionUpdate":"tool_call","toolCallId":id,"title":title,"kind":kind,"status":"in_progress","rawInput":raw});
            let output = telegram.calls.update(&update);
            assert!(
                output
                    .iter()
                    .any(|event| event["toolPresentation"]["tool"] == label),
                "{output:?}"
            );
            let serialized = serde_json::to_string(&output).unwrap();
            assert!(
                !serialized.contains("private-diff") && !serialized.contains("/private/project")
            );
            assert!(!serialized.contains("forge"), "{serialized}");
        }
    }

    #[test]
    fn telegram_native_opencode_terminal_shows_only_a_safe_command() {
        for (show, command, expected) in [
            (true, "gh pr list --state open --json number,title", true),
            (false, "gh pr list", false),
            (true, "gh pr list; echo private-preview-fixture", false),
        ] {
            let options = json!({"mode":"events","showCalls":true,"showArguments":false,"showOpenCodeCommandPreview":show,"showOutputFor":[]});
            let mut telegram = TurnPresenter::new(options, "telegram", Value::Null);
            let update = json!({"sessionUpdate":"tool_call","toolCallId":"one","title":"terminal","kind":"execute","nativeOpenCodeShell":true,"status":"in_progress","rawInput":{"command":command,"description":"private-preview-fixture"}});
            let _ = telegram.calls.update(&update);
            let finished = telegram.calls.update(&json!({"sessionUpdate":"tool_call_update","toolCallId":"one","status":"completed"}));
            let presentation = finished
                .iter()
                .find_map(|event| event.get("toolPresentation"))
                .expect("completion notice");
            assert_eq!(
                presentation["command"].as_str(),
                expected.then_some(command)
            );
            assert!(presentation["arguments"].is_null());
            assert!(
                !finished
                    .iter()
                    .any(|event| event.to_string().contains("private-preview-fixture"))
            );
        }
    }

    #[test]
    fn telegram_notice_keeps_command_but_not_adapter_arguments() {
        let options =
            json!({"mode":"events","showCalls":true,"showArguments":true,"showOutputFor":[]});
        let mut telegram = TurnPresenter::new(options, "telegram", Value::Null);
        let update = json!({"sessionUpdate":"tool_call","toolCallId":"one","title":"git status --short","kind":"execute","status":"in_progress","rawInput":{"type":"commandExecution","command":"git status --short","marker":"private-adapter-payload"}});
        let output = telegram.calls.update(&update);
        assert!(
            output
                .iter()
                .any(|event| event["toolPresentation"]["tool"] == "git status --short"),
            "{output:?}"
        );
        assert!(
            !serde_json::to_string(&output)
                .unwrap()
                .contains("private-adapter-payload")
        );
    }

    #[test]
    fn terminal_string_arguments_and_streamed_output_are_routed_and_bounded() {
        let mut presenter = TurnPresenter::new(
            json!({"mode":"events","showCalls":true,"showOutputFor":["*"]}),
            "matrix",
            json!({"mode":"auto","threshold":3}),
        );
        let call=presenter.update(&json!({"sessionUpdate":"tool_call","toolCallId":"opaque","title":"Run command","kind":"execute","rawInput":"{\"command\":\"printf synthetic\"}"}));
        assert!(
            call.iter().any(|e| e["type"] == "terminal_call"),
            "ACP string arguments must identify an executable command: {call:?}"
        );
        let output=presenter.update(&json!({"sessionUpdate":"tool_call_update","toolCallId":"opaque","status":"in_progress","rawOutput":{"output":"x".repeat(5000)}}));
        let event = output.iter().find(|e| e["type"] == "response").unwrap();
        assert_eq!(event["terminalToolCallId"], "opaque");
        assert!(event["text"].as_str().unwrap().encode_utf16().count() <= 2020);
    }

    #[test]
    fn bounded_json_writer_stops_serializer_and_handles_split_utf8() {
        let huge = json!({"escaped": "\\\"\\\\\n".repeat(100_000)});
        let mut writer = BoundedJsonWriter::new(PRESENTATION_UTF16_LIMIT);
        assert!(serde_json::to_writer(&mut writer, &huge).is_err());
        assert!(writer.truncated);
        assert!(writer.accepted_bytes < 1_000, "{}", writer.accepted_bytes);

        let mut split = BoundedJsonWriter::new(2);
        split.write_all(&[0xf0, 0x9f]).unwrap();
        split.write_all(&[0x98, 0x80]).unwrap();
        assert_eq!(split.output, "😀");
        assert_eq!(split.used_utf16, 2);
        assert!(split.write_all(b"x").is_err());
    }
}

#[cfg(test)]
mod grouped_generic_tool_tests {
    use super::TurnPresenter;
    use serde_json::{Value, json};

    #[test]
    fn grouped_shell_wrapper_is_display_only_for_all_connectors() {
        for platform in ["matrix", "mattermost", "telegram", "discord", "slack", "whatsapp"] {
            for show_preview in [false, true] {
                let mut presenter = TurnPresenter::new(
                    json!({"mode":"events","showCalls":true,"showArguments":false}),
                    platform,
                    Value::Null,
                ).with_chat_tool_groups(Some(show_preview));
                let events = presenter.update(&json!({
                    "sessionUpdate":"tool_call","toolCallId":"wrapped","title":"bash",
                    "kind":"execute","status":"in_progress",
                    "rawInput":{"command":r#"/usr/bin/bash -lc "printf  hello""#}
                }));
                let rows = &events[0]["toolPresentation"]["rows"];
                assert_eq!(rows[0]["command"].as_str(), show_preview.then_some("printf  hello"), "{platform}");
                assert!(!events[0].to_string().contains("/usr/bin/bash"), "{platform}");
                let complete = presenter.update(&json!({
                    "sessionUpdate":"tool_call_update","toolCallId":"wrapped","status":"completed"
                }));
                assert_eq!(complete[0]["toolPresentation"]["rows"][0]["command"].as_str(),
                    show_preview.then_some("printf  hello"), "{platform}");
            }
        }
    }

    #[test]
    fn sparse_generic_tool_lifecycle_is_visible_without_raw_data() {
        for platform in ["matrix", "mattermost", "telegram", "discord", "slack", "whatsapp"] {
            for show_arguments in [false, true] {
                let mut presenter = TurnPresenter::new(
                    json!({"showArguments":show_arguments}),
                    platform,
                    Value::Null,
                )
                .with_chat_tool_groups(Some(false));
                let start = json!({
                    "sessionUpdate":"tool_call", "toolCallId":"initial", "kind":"other",
                    "title":"Run /private/secret-token-xyz", "status":"in_progress"
                });
                let events = presenter.update(&start);
                assert_eq!(events.len(), 1, "{platform}");
                assert_eq!(
                    events[0]["toolPresentation"]["rows"][0]["text"],
                    "⚙️ Tool — running",
                    "{platform}"
                );
                assert!(!events[0].to_string().contains("secret-token"));
                assert!(presenter.update(&start).is_empty());
                let settled = presenter.update(&json!({
                    "sessionUpdate":"tool_call_update", "toolCallId":"initial",
                    "status":"completed", "rawInput":{"path":"/private/secret-path"},
                    "rawOutput":{"output":"secret-output"}
                }));
                assert_eq!(settled.len(), 1);
                assert_eq!(settled[0]["activityId"], events[0]["activityId"]);
                assert_eq!(
                    settled[0]["toolPresentation"]["rows"][0]["text"],
                    "⚙️ Tool — completed",
                );
                assert!(!settled[0].to_string().contains("secret-"));
                let mut missing_outcome = start.clone();
                missing_outcome["toolCallId"] = "interrupted".into();
                assert_eq!(presenter.update(&missing_outcome).len(), 1);
                let edits = presenter.finish();
                assert_eq!(
                    edits[0]["toolPresentation"]["rows"][1]["text"],
                    "⚙️ Tool — outcome unavailable"
                );
            }
        }
        for options in [json!({"mode":"off"}), json!({"showCalls":false})] {
            let mut hidden = TurnPresenter::new(options, "matrix", Value::Null)
                .with_chat_tool_groups(Some(true));
            assert!(hidden.update(&json!({
                "sessionUpdate":"tool_call", "toolCallId":"hidden", "kind":"other",
                "title":"sensitive", "status":"pending"
            })).is_empty());
        }
    }
}
