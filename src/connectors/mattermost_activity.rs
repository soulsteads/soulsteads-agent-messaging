use serde_json::Value;

/// Mattermost activity is Markdown, not a Telegram-style blockquote. Dynamic
/// labels remain literal and commands are isolated inside a fenced block.
pub(super) fn render(presentation: &Value) -> Option<String> {
    if presentation["kind"] != "chat_tool_activity" {
        return None;
    }
    let parts = presentation["rows"]
        .as_array()?
        .iter()
        .filter_map(|row| {
            match row["kind"].as_str()? {
                "terminal" => {
                    let status = match row["status"].as_str() {
                        Some("completed") => "completed",
                        Some("failed") => "failed",
                        Some("running") => "running",
                        Some("unreported") => "outcome unavailable",
                        _ => "pending",
                    };
                    let mut text = format!("💻 **terminal** · {status}");
                    if let Some(command) = row["command"]
                        .as_str()
                        .filter(|command| !command.is_empty())
                    {
                        // Never let a line break or a fence delimiter escape code.
                        let command = command.replace(['\r', '\n'], " ").replace('`', "ˋ");
                        text.push_str(&format!("\n\n```sh\n{command}\n```"));
                    }
                    Some(text)
                }
                "notice" => Some(escape_notice(row["text"].as_str()?)),
                _ => None,
            }
        })
        .collect::<Vec<_>>();
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

fn escape_notice(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        match ch {
            '\n' | '\r' | '\t' => out.push(' '),
            '@' => out.push('＠'), // Do not notify a named user or @channel from tool data.
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            ch if ch.is_ascii_punctuation() => {
                out.push('\\');
                out.push(ch);
            }
            ch if !ch.is_control() => out.push(ch),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use pulldown_cmark::{Event, Parser, Tag};
    use serde_json::json;

    #[test]
    fn notices_are_literal_and_commands_render_as_code() {
        let body = render(&json!({"kind":"chat_tool_activity","rows":[
            {"kind":"terminal","status":"completed","command":"printf hello"},
            {"kind":"terminal","status":"failed","command":"false"},
            {"kind":"terminal","status":"running","command":null},
            {"kind":"notice","text":"📖 Reading [dev](https://example.invalid) <script> @channel"},
        ]}))
        .unwrap();
        let rendered = Parser::new(&body).collect::<Vec<_>>();
        assert_eq!(
            rendered
                .iter()
                .filter(|event| matches!(event, Event::Start(Tag::CodeBlock(_))))
                .count(),
            2
        );
        assert!(
            !rendered
                .iter()
                .any(|event| matches!(event, Event::Start(Tag::Link { .. }) | Event::Html(_)))
        );
        assert!(!body.contains("@channel"));
        assert_eq!(body.matches("💻").count(), 3);
        assert!(body.contains("terminal** · running"));
    }
}
