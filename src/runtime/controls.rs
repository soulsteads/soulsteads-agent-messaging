//! Human command presentation, session selection and Matrix controls.

use super::{
    Attachment, BRIDGE_CHAT_COMMANDS, Bridge, Conversation, Event, Mirror, Sink,
    history_fingerprint, history_message, picker_index, project_name,
};
use crate::{
    backend::Client,
    config::{boolean, string, strings},
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{collections::{HashMap, HashSet}, path::Path, time::Instant};

pub(super) fn telegram_model_view(options: &[Value]) -> String {
    fn short(text: &str) -> String {
        text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(64).collect()
    }

    fn choices(option: &Value) -> &[Value] {
        option["options"].as_array().map(Vec::as_slice).unwrap_or_default()
    }

    fn current(option: &Value) -> Option<String> {
        let value = option["currentValue"].as_str()?;
        let label = choices(option)
            .iter()
            .find(|choice| choice["value"].as_str() == Some(value))
            .and_then(|choice| choice["name"].as_str())
            .unwrap_or(value);
        Some(short(label))
    }

    let find = |key: &str| {
        options.iter().find(|option| {
            option["category"].as_str() == Some(key) || option["id"].as_str() == Some(key)
        })
    };
    let Some(model) = find("model") else {
        return "This backend did not report any models.".into();
    };
    let mut lines = vec![format!("Current model: {}", current(model).unwrap_or_else(|| "Not reported".into()))];
    if let Some(mode) = find("mode").and_then(current) {
        lines.push(format!("Mode: {mode}"));
    }
    if let Some(effort) = find("thought_level").or_else(|| find("reasoning_effort")).and_then(current) {
        lines.push(format!("Reasoning effort: {effort}"));
    }
    let available: Vec<_> = choices(model)
        .iter()
        .filter_map(|choice| {
            let value = choice["value"].as_str()?;
            if value.is_empty() || value.len() > 96 || value.chars().any(|c| c.is_whitespace() || c.is_control()) {
                return None;
            }
            let name = short(choice["name"].as_str().unwrap_or(value));
            let selected = if model["currentValue"].as_str() == Some(value) { " (current)" } else { "" };
            Some(format!("• {name} — /model {value}{selected}"))
        })
        .collect();
    if !available.is_empty() {
        lines.push("\nAvailable models:".into());
        lines.extend(available.iter().take(16).cloned());
        if available.len() > 16 {
            lines.push(format!("… and {} more.", available.len() - 16));
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod telegram_model_view_tests {
    use super::*;

    #[test]
    fn shows_current_settings_and_model_commands_without_raw_json() {
        let options = json!([
            {"id":"model", "category":"model", "currentValue":"sol", "options":[
                {"value":"sol", "name":"GPT Sol"}, {"value":"astra", "name":"GPT Astra"}
            ]},
            {"id":"mode", "category":"mode", "currentValue":"workspace-write", "options":[
                {"value":"workspace-write", "name":"Workspace access"}
            ]},
            {"id":"reasoning_effort", "category":"thought_level", "currentValue":"xhigh"}
        ]);
        let text = telegram_model_view(options.as_array().unwrap());
        assert!(text.contains("Current model: GPT Sol"));
        assert!(text.contains("Mode: Workspace access"));
        assert!(text.contains("Reasoning effort: xhigh"));
        assert!(text.contains("GPT Astra — /model astra"));
        assert!(!text.contains("currentValue"));
    }

    #[test]
    fn reports_unavailable_models_for_an_empty_catalog() {
        assert_eq!(telegram_model_view(&[]), "This backend did not report any models.");
    }
}

pub(super) fn effort_config_option(options: &[Value]) -> Option<&Value> {
    options.iter().find(|option| {
        option["id"] == "thought_level"
            || option["category"] == "thought_level"
            || option["id"] == "effort"
    })
}

fn model_settings_label(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .map(|c| if c == '`' { '′' } else { c })
        .collect()
}

fn choice_label(choice: &Value, value: &str) -> String {
    let name = model_settings_label(choice["name"].as_str().unwrap_or_default());
    if name.is_empty() {
        model_settings_label(value)
    } else {
        name
    }
}

fn current_config_label(option: &Value) -> Option<String> {
    let value = option["currentValue"].as_str()?;
    let label = config_choices(&option["options"])
        .into_iter()
        .find(|choice| choice["value"] == value)
        .map_or_else(|| model_settings_label(value), |choice| choice_label(choice, value));
    (!label.is_empty()).then_some(label)
}

fn advertised_mode_label(modes: &Value) -> Option<String> {
    let current = modes["currentModeId"].as_str()?;
    let label = modes["availableModes"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|mode| mode["id"] == current)
        .map_or_else(|| model_settings_label(current), |mode| choice_label(mode, current));
    (!label.is_empty()).then_some(label)
}

fn append_model_commands(
    lines: &mut Vec<String>,
    option: &Value,
    heading: &str,
    command: &str,
    max_rows: usize,
) {
    let mut seen = HashSet::new();
    let mut count = 0;
    for choice in config_choices(&option["options"]) {
        let Some(value) = choice["value"].as_str() else {
            continue;
        };
        if value.is_empty()
            || value.len() > 96
            || matches!(value, "list" | "status")
            || value.chars().any(|c| c.is_whitespace() || c.is_control() || c == '`')
            || !seen.insert(value)
        {
            continue;
        }
        if count == 0 {
            lines.push(heading.to_owned());
        }
        count += 1;
        if count <= max_rows {
            let selected = if option["currentValue"] == value { " (current)" } else { "" };
            lines.push(format!("• `{}` — `{command} {value}`{selected}", choice_label(choice, value)));
        }
    }
    if count > max_rows {
        lines.push(format!("… and {} more choices.", count - max_rows));
    }
}

pub(super) fn model_settings_messages(options: &[Value], modes: &Value) -> Vec<String> {
    let find = |key: &str| {
        options.iter().find(|option| option["id"] == key || option["category"] == key)
    };
    let model = find("model");
    let mut rows = vec![match model {
        Some(option) => current_config_label(option).map_or_else(
            || "Current model: Not reported".to_owned(),
            |label| format!("Current model: `{label}`"),
        ),
        None => "This backend did not report any models.".to_owned(),
    }];
    if let Some(mode) = find("mode")
        .and_then(current_config_label)
        .or_else(|| advertised_mode_label(modes))
    {
        rows.push(format!("Mode: `{mode}`"));
    }
    let effort = effort_config_option(options);
    if let Some(label) = effort.and_then(current_config_label) {
        rows.push(format!("Reasoning effort: `{label}`"));
    }
    if let Some(option) = model {
        append_model_commands(&mut rows, option, "Available models:", "/model", 16);
    }
    if let Some(option) = effort {
        append_model_commands(&mut rows, option, "Available reasoning levels:", "/effort", 8);
    }

    // Leave room below all three connector limits. Each row is already
    // bounded, so the connector never receives a partial copyable command.
    const MAX_MESSAGE_BYTES: usize = 1600;
    let mut messages = Vec::new();
    let mut message = String::new();
    for row in rows {
        if message.len() + 1 + row.len() > MAX_MESSAGE_BYTES {
            messages.push(std::mem::take(&mut message));
        }
        if !message.is_empty() {
            message.push('\n');
        }
        message.push_str(&row);
    }
    messages.push(message);
    messages
}

#[cfg(test)]
mod chat_model_settings_tests {
    use super::*;

    #[test]
    fn empty_and_partial_catalogs_keep_reported_settings() {
        assert_eq!(
            model_settings_messages(&[], &Value::Null),
            ["This backend did not report any models."]
        );
        let options = [
            json!({"id":"model"}),
            json!({"category":"mode","currentValue":"linked","options":[{"value":"linked","name":"Linked Workspace"}]}),
            json!({"id":"effort","currentValue":"medium"}),
        ];
        let modes = json!({"currentModeId":"stale","availableModes":[{"id":"stale","name":"Stale fallback"}]});
        assert_eq!(
            model_settings_messages(&options, &modes),
            ["Current model: Not reported\nMode: `Linked Workspace`\nReasoning effort: `medium`"]
        );
    }

    #[test]
    fn options_list_skips_duplicate_and_noncopyable_values() {
        let options = [json!({
            "id":"model",
            "currentValue":"vendor/one",
            "options":[{"options":[
                {"value":"vendor/one","name":"An unusual `label`"},
                {"value":"vendor/one","name":"Repeated"},
                {"value":"broken id"},
                {"value":"broken\nrow"},
                {"value":"status"},
                {"value":"bad`value"}
            ]}]
        })];
        let rendered = model_settings_messages(&options, &Value::Null).join("\n");
        assert!(rendered.contains("An unusual ′label′"));
        assert_eq!(rendered.matches("`/model vendor/one`").count(), 1);
        for invalid in ["Repeated", "broken", "/model status", "bad`value"] {
            assert!(!rendered.contains(invalid), "{rendered}");
        }
    }
}

pub(super) fn matrix_control(command: &str) -> bool {
    matches!(
        command,
        "/model"
            | "/models"
            | "/effort"
            | "/mode"
            | "/agent"
            | "/commands"
            | "/backend"
            | "/config"
    )
}
pub(super) fn matrix_session_change(command: &str) -> bool {
    matches!(
        command,
        "/clear"
            | "/reset"
            | "/p"
            | "/projects"
            | "/s"
            | "/sessions"
            | "/m"
            | "/mirror"
            | "/r"
            | "/reload"
            | "/d"
            | "/detach"
    )
}
pub(super) fn matrix_query(command: &str) -> bool {
    !matrix_control(command)
        && !matrix_session_change(command)
        && !matches!(command, "/status" | "/help" | "/h" | "/cancel" | "/restart" | "/bridge-config" | "/bridge_config")
}
const MATRIX_COMMAND_MENU: &str = "Matrix commands:
- /backend [name] - Show or switch this thread’s backend; histories remain separate
- /bridge-config [backend] - Choose a backend and configuration option
- /help - Show this quick reference
- /status - Show bridge and session status
- /model [provider/model] - Show or switch the session model
- /models - List advertised models
- /effort [status|list|value] - Show or select advertised reasoning effort
- /mode [status|list|value] - Show or select advertised session mode
- /cancel - Request cancellation in this thread
- /compact - Compact the current backend conversation
- /commands - Show this menu; add all [page] to browse backend commands
- /clear - Reset this binding and request deletion of current session history
- /reset - Alias of clear; starts a fresh session
- /restart - Restart the configured service when idle (if enabled)";

pub(super) fn matrix_command_menu() -> String {
    let mut menu = MATRIX_COMMAND_MENU.to_owned();
    append_text_command_menu(&mut menu);
    menu
}
pub(super) fn config_choices(options: &Value) -> Vec<&Value> {
    fn collect<'a>(options: &'a Value, choices: &mut Vec<&'a Value>, depth: usize) {
        if depth > 32 {
            return;
        }
        if let Some(options) = options.as_array() {
            for option in options {
                if option["value"].is_string() {
                    choices.push(option);
                }
                collect(&option["options"], choices, depth + 1);
            }
        }
    }
    let mut choices = vec![];
    collect(options, &mut choices, 0);
    choices
}
pub(super) async fn matrix_session_control(client: &Client, command: &str, argument: &str) -> Result<String> {
    let arguments: Vec<_> = argument.split_whitespace().collect();
    if command == "/commands" {
        if arguments.is_empty() {
            return Ok(matrix_command_menu());
        }
        let arguments = if arguments[0] == "all" {
            &arguments[1..]
        } else {
            &arguments[..]
        };
        let page = if arguments.is_empty() {
            1.0
        } else {
            arguments[0].parse::<f64>().unwrap_or(f64::NAN)
        };
        if arguments.len() > 1 || !page.is_finite() || page < 1.0 || page.fract() != 0.0 {
            bail!("Usage: /commands [all [page-number] | page-number]");
        }
        let commands = client.commands().await;
        let pages = commands.len().div_ceil(30).max(1);
        if page > pages as f64 {
            bail!("Unknown page. /commands has {pages} page(s).");
        }
        let page = page as usize;
        let backend = commands
            .iter()
            .skip((page - 1) * 30)
            .take(30)
            .map(|command| {
                let description = string(command, "description")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                format!(
                    "- /{} - {}",
                    string(command, "name"),
                    description.chars().take(120).collect::<String>()
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let backend = if backend.is_empty() {
            "(none received yet; ACP advertisement is asynchronous)"
        } else {
            &backend
        };
        let next = if page < pages {
            format!("\nNext: /commands all {}", page + 1)
        } else {
            String::new()
        };
        return Ok(format!(
            "Backend commands (page {page}/{pages}; {} advertised for this session):\n{backend}{next}",
            commands.len()
        ));
    }
    let options = client.config_options().await;
    let key = match command {
        "/effort" => "effort",
        "/mode" | "/agent" => "mode",
        _ => "model",
    };
    let option = options.iter().find(|option| {
        option["id"] == key
            || option["category"] == key
            || (key == "effort" && option["category"] == "thought_level")
    });
    if command == "/models" {
        if !arguments.is_empty() {
            bail!("Usage: /models");
        }
        let choices = option
            .map(|option| config_choices(&option["options"]))
            .unwrap_or_default();
        if choices.is_empty() {
            bail!("This ACP session advertises no model choices");
        }
        return Ok(format!(
            "Available models:\n{}",
            choices
                .iter()
                .map(|choice| {
                    let name = string(choice, "name");
                    format!(
                        "- {}{}",
                        string(choice, "value"),
                        if name.is_empty() {
                            String::new()
                        } else {
                            format!(" ({name})")
                        }
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    let option = option.with_context(|| format!("This ACP session does not advertise {key}"))?;
    if arguments.is_empty()
        || (arguments.len() == 1
            && (arguments[0] == "status" || (key != "model" && arguments[0] == "list")))
    {
        let current = string(option, "currentValue");
        let current = if current.is_empty() {
            "unknown"
        } else {
            current
        };
        if key == "model" {
            return Ok(format!("Current model: {current}"));
        }
        let choices = config_choices(&option["options"])
            .iter()
            .map(|choice| string(choice, "value"))
            .collect::<Vec<_>>()
            .join(", ");
        return Ok(format!(
            "{key}: {current}; choices: {}",
            if choices.is_empty() {
                "none advertised"
            } else {
                &choices
            }
        ));
    }
    if arguments.len() != 1 || arguments[0] == "status" {
        bail!("Usage: /{key} [status|list|value]");
    }
    let confirmed = client
        .set_option(string(option, "id"), arguments[0])
        .await?;
    Ok(format!(
        "ACP session {key} selected: {}",
        string(&confirmed, "currentValue")
    ))
}

fn backend_command_label(backend: &str) -> &str {
    match backend {
        "pi" => "Pi",
        "opencode" => "OpenCode",
        "codex" => "Codex",
        "claude" => "Claude",
        "" => "Backend",
        name => name,
    }
}

fn uses_text_command_menu(platform: &str) -> bool {
    matches!(
        platform,
        "matrix" | "slack" | "mattermost" | "discord" | "whatsapp"
    )
}

fn text_command_name(name: &str) -> &str {
    if name == "bridge_config" {
        "bridge-config"
    } else {
        name
    }
}

pub(crate) fn append_text_command_menu(text: &mut String) {
    text.push_str("\n\nPlain-text commands (address the bot as usual):\n");
    for &(command, description) in BRIDGE_CHAT_COMMANDS {
        text.push_str(&format!(
            "- !{} - {description}\n",
            text_command_name(command)
        ));
    }
}

// Match only the published bridge catalog, never arbitrary backend commands,
// permission decisions or destructive maintenance aliases. Call after normal
// addressing and access checks: an alias is not another way to address a bot.
pub(super) fn text_command_alias(platform: &str, query: &str) -> Option<String> {
    if !uses_text_command_menu(platform) {
        return None;
    }
    let alias = query.strip_prefix('!')?;
    let (first, rest) = alias.split_at(alias.find(char::is_whitespace).unwrap_or(alias.len()));
    BRIDGE_CHAT_COMMANDS.iter().find_map(|&(name, _)| {
        (first.eq_ignore_ascii_case(text_command_name(name))
            && (name != "help" || rest.trim().is_empty()))
            .then(|| format!("/{name}{rest}"))
    })
}

#[test]
fn text_command_aliases_are_exact_and_do_not_add_sensitive_controls() {
    for platform in ["matrix", "slack", "mattermost", "discord", "whatsapp"] {
        assert_eq!(
            text_command_alias(platform, "!HELP").as_deref(),
            Some("/help")
        );
        assert_eq!(
            text_command_alias(platform, "!model provider/model").as_deref(),
            Some("/model provider/model")
        );
        for text in [
            "!helpful", "Explain !model", "`!help`", "!help arbitrary text",
            "!approve request", "!deny request", "!restart", "!reset", "!skill:test",
        ] {
            assert!(text_command_alias(platform, text).is_none(), "{platform}: {text}");
        }
    }
    for platform in ["telegram", "web", "cli"] {
        assert!(text_command_alias(platform, "!help").is_none());
    }
}

impl Bridge {
    pub(super) fn picker_enabled(&self, platform: &str) -> bool {
        let picker = &self.config["sessionPicker"];
        let connectors = strings(picker, "connectors");
        boolean(picker, "enabled")
            && (connectors.is_empty() || connectors.iter().any(|name| name == platform))
    }

    pub(super) async fn shared_help(&self, event: &Event, state: &Conversation) -> String {
        let trigger = self
            .env
            .get(&format!("{}_TRIGGER", event.platform.to_uppercase()))
            .map(String::as_str)
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| string(&self.config, "trigger"));
        let mut text = format!(
            "{} - Soulsteads Agent Messaging\n\nBridge commands:\n",
            string(&self.config, "botName")
        );
        for &(command, description) in BRIDGE_CHAT_COMMANDS {
            let name = if command == "bridge_config" && event.platform != "telegram" {
                "bridge-config"
            } else {
                command
            };
            text.push_str(&format!("- /{name} - {description}\n"));
        }
        if self.picker_enabled(&event.platform) {
            let seconds = self.config["sessionPicker"]["mirrorIntervalSeconds"]
                .as_f64()
                .filter(|value| *value != 0.0)
                .unwrap_or(60.0)
                .max(10.0);
            text.push_str(&format!("- /p - List saved projects/workdirs from the ACP backend\n- /p <n> - Select a project/workdir\n- /s - List saved sessions in the selected project\n- /s <n> - Switch to a saved session and show recent history\n- /m <n> - Mirror a saved session read-only, checking every {seconds}s\n- /m - Stop mirror mode\n- /r - Reload current session and show recent history\n- /d - Detach from the current session without deleting it\n"));
        }
        if event.platform == "mattermost" && boolean(&self.config["mattermost"], "threadIsolation")
        {
            text.push_str(
                "- /resume - Reopen this thread's saved conversation without sending a prompt\n",
            );
        }
        if event.platform == "mattermost" {
            text.push_str(
                "- /cancel - Request cancellation of the active prompt in this conversation\n",
            );
            if self.mattermost_receipts.is_some() {
                text.push_str(
                    "- /recover - Send your oldest saved, unsent text reply in this thread\n",
                );
            }
        }
        text.push_str("- /clear or /reset - Reset this binding and request deletion of current session history\n");
        if matches!(event.platform.as_str(), "web" | "telegram" | "mattermost")
            && let Some(client) = &state.client
        {
            let commands = client.commands().await;
            if !commands.is_empty() {
                let label = backend_command_label(&state.backend);
                text.push_str(&format!("\n{label} commands:\n"));
                for command in commands {
                    text.push_str(&format!(
                        "- /{} - {}\n",
                        command["name"].as_str().unwrap_or("undefined"),
                        command["description"].as_str().unwrap_or("undefined")
                    ));
                }
            }
        }
        if uses_text_command_menu(&event.platform) {
            append_text_command_menu(&mut text);
        }
        text.push_str(&format!("\nUsage: {trigger} <your question>"));
        text
    }

    pub(super) async fn picker(
        &self,
        event: &Event,
        context: &str,
        command: &str,
        argument: &str,
        state: &mut Conversation,
        sink: &dyn Sink,
    ) -> Result<()> {
        if !boolean(&self.config["sessionPicker"], "enabled")
            || (!strings(&self.config["sessionPicker"], "connectors").is_empty()
                && !strings(&self.config["sessionPicker"], "connectors").contains(&event.platform))
        {
            return sink.emit(json!({"type":"response","text":format!("Unknown command: {}. Try /help",event.text)})).await;
        }
        let backend = self.selected(&event.platform, context)?;
        if matches!(command, "/m" | "/mirror") {
            if argument.is_empty() {
                let text = if state.mirror.take().is_some() {
                    "Mirror mode stopped."
                } else {
                    "Mirror mode is not running."
                };
                return sink.emit(json!({"type":"response","text":text})).await;
            }
            let Some(session) = picker_index(argument)
                .and_then(|index| state.picker.get(index))
                .cloned()
            else {
                return sink
                    .emit(json!({"type":"response","text":"Unknown session number. Run /s again."}))
                    .await;
            };
            let Some(owned) = sink.owned() else {
                bail!("Connector does not support persistent mirror output");
            };
            let history = self.mirror_snapshot(&backend, &session).await?;
            let text = format!(
                "Mirror mode on: {}\nProject: {}\nSession: {}\n\nChecking every {}s. Any message here stops mirroring.\n\n{}",
                session["title"].as_str().unwrap_or("(untitled session)"),
                session["cwd"].as_str().unwrap_or(""),
                session["sessionId"].as_str().unwrap_or(""),
                self.mirror_interval().as_secs(),
                history_message(&history, false).replacen("Recent history:", "Current tail:", 1)
            );
            state.mirror = Some(Mirror {
                generation: uuid::Uuid::new_v4(),
                session,
                backend,
                fingerprint: history_fingerprint(&history),
                next_poll: Instant::now() + self.mirror_interval(),
                sink: owned,
            });
            return sink.emit(json!({"type":"response","text":text})).await;
        }
        if matches!(command, "/r" | "/reload") {
            let Some(entry) = self.store.get(&event.platform, context, &backend)? else {
                return sink.emit(json!({"type":"response","text":"No saved session is bound to this thread. Use /p and /s <number> first."})).await;
            };
            let session =
                json!({"sessionId":entry.session_id,"cwd":entry.cwd,"title":"current session"});
            return self
                .attach(
                    event,
                    context,
                    Attachment {
                        backend: &backend,
                        session: &session,
                        expected_identity: Some(&entry.backend_id),
                        reload: true,
                    },
                    state,
                    sink,
                )
                .await;
        }
        if matches!(command, "/p" | "/projects") && argument.is_empty() {
            let directory = self.expected_directory(&event.platform, context, &backend)?;
            let (client, _) = self.launch(&backend, &directory).await?;
            let sessions = client.list_sessions().await;
            client.shutdown().await?;
            let mut counts = HashMap::<String, usize>::new();
            for session in sessions? {
                if let Some(cwd) = session["cwd"].as_str().filter(|cwd| !cwd.is_empty())
                    && self.configured_cwd_allows(&backend, cwd)?
                {
                    *counts.entry(cwd.into()).or_default() += 1;
                }
            }
            let mut projects: Vec<_> = counts.into_iter().collect();
            projects.sort_by(|left, right| right.1.cmp(&left.1).then(left.0.cmp(&right.0)));
            projects.truncate(20);
            state.projects = projects.iter().map(|(cwd, _)| cwd.clone()).collect();
            let text = if projects.is_empty() {
                "No saved ACP sessions found.".into()
            } else {
                format!(
                    "Projects:\n{}\nUse /p <number> to choose a project.",
                    projects
                        .iter()
                        .enumerate()
                        .map(|(index, (cwd, count))| format!(
                            "{}. {}\n   {cwd}\n   {count} session{}",
                            index + 1,
                            project_name(cwd),
                            if *count == 1 { "" } else { "s" }
                        ))
                        .collect::<Vec<_>>()
                        .join("\n")
                )
            };
            return sink.emit(json!({"type":"response","text":text})).await;
        }
        if matches!(command, "/p" | "/projects") {
            let Some(cwd) = picker_index(argument)
                .and_then(|index| state.projects.get(index))
                .cloned()
            else {
                return sink
                    .emit(json!({"type":"response","text":"Unknown project number. Run /p again."}))
                    .await;
            };
            state.selected_cwd = Some(cwd);
            state.picker.clear();
        }
        let Some(cwd) = state.selected_cwd.clone() else {
            return sink.emit(json!({"type":"response","text":"No project selected. Run /p first, then /p <number>."})).await;
        };
        if matches!(command, "/s" | "/sessions") && !argument.is_empty() {
            let Some(session) = picker_index(argument)
                .and_then(|index| state.picker.get(index))
                .cloned()
            else {
                return sink
                    .emit(json!({"type":"response","text":"Unknown session number. Run /s again."}))
                    .await;
            };
            return self
                .attach(
                    event,
                    context,
                    Attachment {
                        backend: &backend,
                        session: &session,
                        expected_identity: None,
                        reload: false,
                    },
                    state,
                    sink,
                )
                .await;
        }
        let (client, _) = self.launch(&backend, Path::new(&cwd)).await?;
        let sessions = client.list_sessions().await;
        client.shutdown().await?;
        state.picker = sessions?
            .into_iter()
            .filter(|session| session["cwd"] == cwd)
            .take(20)
            .collect();
        let text = if state.picker.is_empty() {
            "No saved sessions found for this project.".into()
        } else {
            format!(
                "Sessions in {}:\n{}\nUse /s <number> to switch interactively.\nUse /m <number> to mirror read-only.",
                project_name(&cwd),
                state
                    .picker
                    .iter()
                    .enumerate()
                    .map(|(index, session)| format!(
                        "{}. {}\n   {}",
                        index + 1,
                        session["title"]
                            .as_str()
                            .filter(|title| !title.is_empty())
                            .unwrap_or("(untitled session)"),
                        session["sessionId"]
                            .as_str()
                            .unwrap_or("")
                            .chars()
                            .take(8)
                            .collect::<String>()
                    ))
                    .collect::<Vec<_>>()
                    .join("\n")
            )
        };
        let text = if matches!(command, "/p" | "/projects") {
            format!("Selected project: {}\n{cwd}\n\n{text}", project_name(&cwd))
        } else {
            text
        };
        sink.emit(json!({"type":"response","text":text})).await
    }
}
