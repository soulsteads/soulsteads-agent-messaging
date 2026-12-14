use crate::{
    connectors::http::{Platform, grapheme_boundary, scalar},
    runtime::Event,
};
use anyhow::{Error, Result};
use serde_json::{Value, json};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TelegramApiRejectionKind {
    InvalidFormatting,
    ReplyTargetMissing,
    EditTargetMissing,
    Unchanged,
    DeleteTargetMissing,
}

#[derive(Debug)]
struct TelegramApiRejection {
    kind: TelegramApiRejectionKind,
}

impl std::fmt::Display for TelegramApiRejection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("telegram API rejected request (400)")
    }
}

impl std::error::Error for TelegramApiRejection {}

pub(crate) fn classify_api_rejection(
    method: &str,
    endpoint: &str,
    status: u16,
    body: &Value,
) -> Option<Error> {
    if method != "POST"
        || status != 400
        || body["ok"] != false
        || body["error_code"].as_i64() != Some(400)
    {
        return None;
    }
    let description = body["description"].as_str()?;
    let kind = match (endpoint, description) {
        ("sendMessage", text) if text.starts_with("Bad Request: can't parse entities") => {
            TelegramApiRejectionKind::InvalidFormatting
        }
        ("sendMessage", "Bad Request: message to be replied not found") => {
            TelegramApiRejectionKind::ReplyTargetMissing
        }
        ("editMessageText", "Bad Request: message to edit not found") => {
            TelegramApiRejectionKind::EditTargetMissing
        }
        ("editMessageText", "Bad Request: message is not modified")
        | (
            "editMessageText",
            "Bad Request: message is not modified: specified new message content and reply markup are exactly the same as a current content and reply markup of the message",
        ) => TelegramApiRejectionKind::Unchanged,
        ("deleteMessage", "Bad Request: message to delete not found") => {
            TelegramApiRejectionKind::DeleteTargetMissing
        }
        _ => return None,
    };
    Some(Error::new(TelegramApiRejection { kind }))
}

#[derive(Clone, PartialEq, Eq)]
struct Entity {
    kind: &'static str,
    start: usize,
    end: usize,
    url: Option<String>,
    language: Option<String>,
}

impl Entity {
    fn json(&self, text: &str) -> Value {
        let offset = text[..self.start].encode_utf16().count();
        let length = text[self.start..self.end].encode_utf16().count();
        let mut value = json!({"type":self.kind,"offset":offset,"length":length});
        if let Some(url) = &self.url {
            value["url"] = url.clone().into();
        }
        if let Some(language) = &self.language
            && !language.is_empty()
        {
            value["language"] = language.clone().into();
        }
        value
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Rendered {
    text: String,
    entities: Vec<Entity>,
}

pub(crate) struct ToolActivity {
    chunks: Vec<ToolChunk>,
}

impl ToolActivity {
    pub(crate) fn empty() -> Self {
        Self { chunks: Vec::new() }
    }
}

struct ToolChunk {
    id: String,
    rendered: Rendered,
}

pub(crate) async fn send(platform: &Platform, event: &Event, text: &str) -> Result<String> {
    let mut last = String::new();
    let chunks =
        crate::connectors::rich_text::render(text, crate::connectors::rich_text::Dialect::Telegram)
            .and_then(|html| split_rendered_html(&html, 4096))
            .unwrap_or_else(|| {
                split_lines(text, 4096)
                    .into_iter()
                    .map(|text| (text, None))
                    .collect()
            });
    for (index, (text, rich)) in chunks.into_iter().enumerate() {
        let mut body = json!({"chat_id":event.room,"text":text});
        body["link_preview_options"] = json!({"is_disabled":true});
        if let Ok(thread) = event.thread.parse::<i64>() {
            body["message_thread_id"] = thread.into();
        } else if index == 0
            && !event.direct
            && let Some(parent) = event
                .reply_to
                .as_ref()
                .and_then(|id| id.parse::<i64>().ok())
        {
            body["reply_to_message_id"] = parent.into();
        }
        let first = if let Some(html) = rich.as_ref() {
            let mut formatted = body.clone();
            formatted["text"] = json!(html);
            formatted["parse_mode"] = json!("HTML");
            match platform.api("POST", "sendMessage", formatted).await {
                Err(error)
                    if error
                        .downcast_ref::<TelegramApiRejection>()
                        .is_some_and(|r| r.kind == TelegramApiRejectionKind::InvalidFormatting) =>
                {
                    platform.api("POST", "sendMessage", body.clone()).await
                }
                result => result,
            }
        } else {
            platform.api("POST", "sendMessage", body.clone()).await
        };
        let response = match first {
            Err(error)
                if body.get("reply_to_message_id").is_some()
                    && error
                        .downcast_ref::<TelegramApiRejection>()
                        .is_some_and(|rejection| {
                            rejection.kind == TelegramApiRejectionKind::ReplyTargetMissing
                        }) =>
            {
                let mut retry = body;
                retry.as_object_mut().unwrap().remove("reply_to_message_id");
                platform.api("POST", "sendMessage", retry).await?
            }
            result => result?,
        };
        last = scalar(&response["message_id"]);
    }
    Ok(last)
}

async fn send_rendered(
    platform: &Platform,
    event: &Event,
    rendered: Rendered,
    reply_to_parent: bool,
) -> Result<String> {
    let mut last = String::new();
    for (index, chunk) in split_rendered(&rendered, 4096).into_iter().enumerate() {
        let mut body = json!({"chat_id":event.room,"text":chunk.text});
        if !chunk.entities.is_empty() {
            body["entities"] = chunk
                .entities
                .iter()
                .map(|entity| entity.json(&chunk.text))
                .collect();
        }
        if let Ok(thread) = event.thread.parse::<i64>() {
            body["message_thread_id"] = thread.into();
        } else if reply_to_parent
            && index == 0
            && !event.direct
            && let Some(parent) = event
                .reply_to
                .as_ref()
                .and_then(|id| id.parse::<i64>().ok())
        {
            body["reply_to_message_id"] = parent.into();
        }
        let response = match platform.api("POST", "sendMessage", body.clone()).await {
            Err(error)
                if body.get("reply_to_message_id").is_some()
                    && error
                        .downcast_ref::<TelegramApiRejection>()
                        .is_some_and(|rejection| {
                            rejection.kind == TelegramApiRejectionKind::ReplyTargetMissing
                        }) =>
            {
                let mut retry = body;
                retry.as_object_mut().unwrap().remove("reply_to_message_id");
                platform.api("POST", "sendMessage", retry).await?
            }
            result => result?,
        };
        last = scalar(&response["message_id"]);
    }
    Ok(last)
}

pub(crate) async fn send_tool_output(
    platform: &Platform,
    event: &Event,
    presentation: &Value,
    output: &str,
) -> Result<String> {
    send_rendered(
        platform,
        event,
        rendered_tool_output(presentation, output).expect("validated tool presentation"),
        true,
    )
    .await
}

pub(crate) async fn edit(platform: &Platform, event: &Event, id: &str, text: &str) -> Result<()> {
    platform
        .api(
            "POST",
            "editMessageText",
            json!({"chat_id":event.room,"message_id":id.parse::<i64>()?,"text":text}),
        )
        .await?;
    Ok(())
}

pub(crate) async fn send_activity(
    platform: &Platform,
    event: &Event,
    text: &str,
) -> Result<String> {
    let mut body = json!({"chat_id":event.room,"text":text});
    if let Ok(thread) = event.thread.parse::<i64>() {
        body["message_thread_id"] = thread.into();
    }
    let result = platform.api("POST", "sendMessage", body).await?;
    Ok(scalar(&result["message_id"]))
}

fn tool_activity_header(tool: &Value) -> String {
    let status = tool["status"].as_str().unwrap_or("running");
    match (tool["icon"].as_str(), tool["label"].as_str()) {
        (Some(icon), Some(label)) => format!("{icon} {label} — {status}"),
        _ => crate::tools::rich_tool_header(tool["tool"].as_str().unwrap_or("unknown"), status),
    }
}

fn rendered_tool_activity(presentation: &Value) -> Option<Rendered> {
    match presentation["kind"].as_str()? {
        "tool_call" => Some(rendered_tool_literal(
            tool_activity_header(presentation),
            presentation["arguments"]
                .as_str()
                .or_else(|| presentation["command"].as_str()),
        )),
        "tool_page" => Some(rendered_tool_page(presentation)),
        _ => None,
    }
}

fn append_tool_line(rendered: &mut Rendered, tool: &Value, include_literal: bool) {
    if !rendered.text.is_empty() {
        rendered.text.push('\n');
    }
    let header = tool_activity_header(tool);
    let start = rendered.text.len();
    rendered.text.push_str(&header);
    rendered.entities.push(Entity {
        kind: "bold",
        start,
        end: rendered.text.len(),
        url: None,
        language: None,
    });
    if include_literal && let Some(literal) = tool["arguments"].as_str() {
        rendered.text.push('\n');
        let start = rendered.text.len();
        rendered.text.push_str(literal);
        rendered.entities.push(Entity {
            kind: "pre",
            start,
            end: rendered.text.len(),
            url: None,
            language: None,
        });
    }
}

fn rendered_tool_page(presentation: &Value) -> Rendered {
    let mode = presentation["mode"].as_str().unwrap_or("trace");
    let mut rendered = Rendered {
        text: String::new(),
        entities: Vec::new(),
    };
    if mode == "status" {
        if let Some(active) = presentation
            .get("active")
            .filter(|active| !active.is_null())
        {
            rendered.text.push_str("Working…\nCurrent:");
            let end = "Working…".len();
            rendered.entities.push(Entity {
                kind: "bold",
                start: 0,
                end,
                url: None,
                language: None,
            });
            rendered.text.push(' ');
            append_tool_line(&mut rendered, active, true);
            rendered.text.push_str(&format!(
                "\nCompleted: {} tools",
                presentation["completed"].as_u64().unwrap_or(0)
            ));
        } else {
            rendered.text = format!(
                "Completed: {} tools",
                presentation["completed"].as_u64().unwrap_or(0)
            );
            rendered.entities.push(Entity {
                kind: "bold",
                start: 0,
                end: rendered.text.len(),
                url: None,
                language: None,
            });
        }
    } else {
        let label = if mode == "hermes" {
            "Tool activity"
        } else {
            "Tool trace"
        };
        let page = presentation["page"].as_u64().unwrap_or(1);
        let pages = presentation["pages"].as_u64().unwrap_or(1);
        let working = presentation["entries"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|entry| matches!(entry["status"].as_str(), Some("pending" | "running")));
        let phase = if working {
            "working"
        } else if page == pages && presentation["active"].is_null() {
            "completed"
        } else {
            "continued"
        };
        let title = if pages > 1 {
            format!("{label} (part {page}/{pages}, {phase})")
        } else {
            format!("{label} ({phase})")
        };
        rendered.text.push_str(&title);
        rendered.entities.push(Entity {
            kind: "bold",
            start: 0,
            end: title.len(),
            url: None,
            language: None,
        });
        for entry in presentation["entries"].as_array().into_iter().flatten() {
            append_tool_line(&mut rendered, entry, true);
        }
    }
    rendered
}

fn rendered_tool_output(presentation: &Value, output: &str) -> Option<Rendered> {
    (presentation["kind"] == "tool_output").then(|| {
        rendered_tool_literal(
            crate::tools::rich_tool_header(
                presentation["tool"].as_str().unwrap_or("unknown"),
                "output",
            ),
            Some(output),
        )
    })
}

fn rendered_tool_literal(header: String, literal: Option<&str>) -> Rendered {
    let literal = literal.filter(|value| !value.is_empty());
    let text = literal
        .map(|value| format!("{header}\n{value}"))
        .unwrap_or_else(|| header.clone());
    let mut entities = vec![Entity {
        kind: "bold",
        start: 0,
        end: header.len(),
        url: None,
        language: None,
    }];
    if let Some(value) = literal {
        entities.push(Entity {
            kind: "pre",
            start: header.len() + 1,
            end: header.len() + 1 + value.len(),
            url: None,
            language: None,
        });
    }
    Rendered { text, entities }
}

pub(crate) async fn sync_tool_activity(
    platform: &Platform,
    event: &Event,
    activity: &mut ToolActivity,
    presentation: &Value,
) -> Result<()> {
    let wanted = split_rendered(
        &rendered_tool_activity(presentation).expect("validated tool presentation"),
        4096,
    );
    let shared = activity.chunks.len().min(wanted.len());
    for (existing, rendered) in activity.chunks[..shared].iter_mut().zip(&wanted[..shared]) {
        if existing.rendered != *rendered {
            match edit_tool_chunk(platform, event, &existing.id, rendered).await {
                Ok(()) => {}
                Err(error)
                    if error
                        .downcast_ref::<TelegramApiRejection>()
                        .is_some_and(|rejection| {
                            rejection.kind == TelegramApiRejectionKind::Unchanged
                        }) => {}
                Err(error)
                    if error
                        .downcast_ref::<TelegramApiRejection>()
                        .is_some_and(|rejection| {
                            rejection.kind == TelegramApiRejectionKind::EditTargetMissing
                        }) =>
                {
                    existing.id = send_tool_chunk(platform, event, rendered).await?;
                }
                Err(error) => return Err(error),
            }
            existing.rendered = rendered.clone();
        }
    }
    for rendered in &wanted[shared..] {
        let id = send_tool_chunk(platform, event, rendered).await?;
        activity.chunks.push(ToolChunk {
            id,
            rendered: rendered.clone(),
        });
    }
    while activity.chunks.len() > wanted.len() {
        let obsolete = activity.chunks.last().unwrap();
        let result = platform
            .api(
                "POST",
                "deleteMessage",
                json!({"chat_id":event.room,"message_id":obsolete.id.parse::<i64>()?}),
            )
            .await;
        if let Err(error) = result
            && !error
                .downcast_ref::<TelegramApiRejection>()
                .is_some_and(|rejection| {
                    rejection.kind == TelegramApiRejectionKind::DeleteTargetMissing
                })
        {
            return Err(error);
        }
        activity.chunks.pop();
    }
    Ok(())
}

async fn send_tool_chunk(platform: &Platform, event: &Event, chunk: &Rendered) -> Result<String> {
    let mut body = json!({"chat_id":event.room,"text":chunk.text});
    if !chunk.entities.is_empty() {
        body["entities"] = chunk
            .entities
            .iter()
            .map(|entity| entity.json(&chunk.text))
            .collect();
    }
    if let Ok(thread) = event.thread.parse::<i64>() {
        body["message_thread_id"] = thread.into();
    }
    let response = platform.api("POST", "sendMessage", body).await?;
    Ok(scalar(&response["message_id"]))
}

async fn edit_tool_chunk(
    platform: &Platform,
    event: &Event,
    id: &str,
    chunk: &Rendered,
) -> Result<()> {
    let mut body = json!({"chat_id":event.room,"message_id":id.parse::<i64>()?,"text":chunk.text});
    if !chunk.entities.is_empty() {
        body["entities"] = chunk
            .entities
            .iter()
            .map(|entity| entity.json(&chunk.text))
            .collect();
    }
    platform.api("POST", "editMessageText", body).await?;
    Ok(())
}

pub(crate) async fn upload(
    platform: &Platform,
    event: &Event,
    name: &str,
    bytes: Vec<u8>,
) -> Result<()> {
    let client = platform.client()?;
    platform
        .upload_multipart(&client, "sendDocument", name, bytes, |part| {
            let form = reqwest::multipart::Form::new()
                .text("chat_id", event.room.clone())
                .part("document", part);
            if !event.thread.is_empty() {
                form.text("message_thread_id", event.thread.clone())
            } else {
                form
            }
        })
        .await?;
    Ok(())
}

// Consume only the escaped HTML emitted by rich_text::render, never user-supplied HTML.
// Close/reopen formatting at each message boundary and keep a decoded plain-text fallback.
fn split_rendered_html(mut input: &str, limit: usize) -> Option<Vec<(String, Option<String>)>> {
    let mut tags: Vec<(&str, &str)> = Vec::new();
    let mut chunks = Vec::new();
    let mut html = String::new();
    let mut plain = String::new();
    let mut used = 0;
    let limit = limit.max(2);
    let mut append = |html: &mut String,
                      plain: &mut String,
                      tags: &[(&str, &str)],
                      encoded: &str,
                      decoded: &str| {
        let width = decoded.encode_utf16().count();
        if used + width > limit {
            for (name, _) in tags.iter().rev() {
                html.push_str("</");
                html.push_str(name);
                html.push('>');
            }
            chunks.push((std::mem::take(plain), Some(std::mem::take(html))));
            for (_, start) in tags {
                html.push_str(start);
            }
            used = 0;
        }
        html.push_str(encoded);
        plain.push_str(decoded);
        used += width;
    };
    while !input.is_empty() {
        if input.starts_with('<') {
            let end = input.find('>')? + 1;
            let tag = &input[..end];
            let syntax = &tag[1..end - 1];
            if let Some(name) = syntax.strip_prefix('/') {
                if tags.pop()?.0 != name {
                    return None;
                }
            } else {
                let name = syntax.split_ascii_whitespace().next()?;
                if !matches!(name, "a" | "b" | "code" | "i" | "pre" | "s" | "u") {
                    return None;
                }
                tags.push((name, tag));
            }
            html.push_str(tag);
            input = &input[end..];
            continue;
        }
        // Entities are single visible characters; never split the encoding itself.
        if input.starts_with('&') {
            let entity = &input[..input.find(';')? + 1];
            let decoded = match entity {
                "&amp;" => "&",
                "&lt;" => "<",
                "&gt;" => ">",
                "&quot;" => "\"",
                _ => return None,
            };
            append(&mut html, &mut plain, &tags, entity, decoded);
            input = &input[entity.len()..];
        } else {
            let run = &input[..input.find(['<', '&']).unwrap_or(input.len())];
            for cluster in run.graphemes(true) {
                if cluster.encode_utf16().count() > limit {
                    // A pathological grapheme can be larger than a whole message.
                    for scalar in cluster.chars() {
                        let mut buf = [0; 4];
                        let scalar = scalar.encode_utf8(&mut buf);
                        append(&mut html, &mut plain, &tags, scalar, scalar);
                    }
                } else {
                    append(&mut html, &mut plain, &tags, cluster, cluster);
                }
            }
            input = &input[run.len()..];
        }
    }
    if !tags.is_empty() || plain.is_empty() {
        return None;
    }
    chunks.push((plain, Some(html)));
    Some(chunks)
}

fn split_lines(text: &str, limit: usize) -> Vec<String> {
    let mut output = Vec::new();
    let mut remaining = text;
    while remaining.encode_utf16().count() > limit {
        let boundary = grapheme_boundary(remaining, limit);
        let split_at = remaining
            .char_indices()
            .take_while(|(offset, _)| *offset < boundary)
            .filter(|(_, character)| *character == '\n')
            .map(|(offset, _)| offset)
            .last()
            .filter(|offset| *offset > 0)
            .map_or(boundary, |offset| offset + 1);
        output.push(remaining[..split_at].to_owned());
        remaining = &remaining[split_at..];
    }
    if !remaining.is_empty() {
        output.push(remaining.to_owned());
    }
    output
}

fn split_rendered(rendered: &Rendered, limit: usize) -> Vec<Rendered> {
    if rendered.text.is_empty() {
        return Vec::new();
    }
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < rendered.text.len() {
        let remaining = &rendered.text[start..];
        let boundary = grapheme_boundary(remaining, limit);
        let mut end = start + boundary;
        if end < rendered.text.len()
            && let Some(newline) = rendered.text[start..end].rfind('\n')
            && newline > 0
        {
            end = start + newline + 1;
        }
        if end == start {
            end = start + boundary;
        }
        let text = rendered.text[start..end].to_owned();
        let entities = rendered
            .entities
            .iter()
            .filter_map(|entity| {
                let entity_start = entity.start.max(start);
                let entity_end = entity.end.min(end);
                (entity_start < entity_end).then(|| Entity {
                    kind: entity.kind,
                    start: entity_start - start,
                    end: entity_end - start,
                    url: entity.url.clone(),
                    language: entity.language.clone(),
                })
            })
            .collect();
        chunks.push(Rendered { text, entities });
        start = end;
    }
    chunks
}
