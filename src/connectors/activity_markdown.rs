use serde_json::Value;

use crate::tools::chat_activity::{DisplayRow, display_rows};

/// Mattermost and Discord share Markdown code fences, not message envelopes.
pub(super) fn render(presentation: &Value) -> Option<String> {
    let parts = display_rows(presentation)?
        .map(|row| match row {
            DisplayRow::Terminal { status, command } => {
                let mut text = format!("💻 **terminal** · {status}");
                if let Some(command) = command {
                    // Never let a line break or a fence delimiter escape code.
                    let command = command.replace(['\r', '\n'], " ").replace("```", "ˋˋˋ");
                    text.push_str(&format!("\n```sh\n{command}\n```"));
                }
                text
            }
            DisplayRow::Notice { text, emphasized } => {
                let text = escape_notice(text);
                if emphasized { format!("**{text}**") } else { text }
            }
        })
        .collect::<Vec<_>>();
    (!parts.is_empty()).then(|| parts.join("\n"))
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
            {"kind":"terminal","status":"failed","command":"print-tool git@github.com:org/repo `uname` '@channel <strong> ```'"},
            {"kind":"terminal","status":"running","command":null},
            {"kind":"notice","text":"📖 Reading [dev](https://example.invalid) <script> @all"},
        ]}))
        .unwrap();
        assert!(!body.contains("\n\n"), "{body}");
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
        let mut inside_code = false;
        let mut preserved = false;
        for event in &rendered {
            match event {
                Event::Start(Tag::CodeBlock(_)) => inside_code = true,
                Event::End(pulldown_cmark::TagEnd::CodeBlock) => inside_code = false,
                Event::Text(text) if text.contains("@channel") => {
                    assert!(inside_code, "command mention must stay fenced");
                    assert!(text.contains("git@github.com:org/repo"));
                    assert!(text.contains("`uname`"));
                    assert!(!text.contains("```"));
                    preserved = true;
                }
                _ => {}
            }
        }
        assert!(preserved);
        assert!(!body.contains("@all"));
        assert_eq!(body.matches("💻").count(), 3);
        assert!(body.contains("terminal** · running"));
    }
}
