use crate::{
    connectors::http::{Platform, grapheme_boundary, scalar},
    runtime::Event,
};
use anyhow::{Error, Result};
use serde_json::{Value, json};
use unicode_segmentation::UnicodeSegmentation;

pub(super) const REPLY_TARGET_MISSING: &str = "Bad Request: message to be replied not found";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TelegramApiRejectionKind {
    InvalidFormatting,
    ReplyTargetMissing,
    EditTargetMissing,
    EditNotPermitted,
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
        ("sendMessage", REPLY_TARGET_MISSING) => TelegramApiRejectionKind::ReplyTargetMissing,
        ("editMessageText", "Bad Request: message to edit not found") => {
            TelegramApiRejectionKind::EditTargetMissing
        }
        ("editMessageText", "Bad Request: message can't be edited") => {
            TelegramApiRejectionKind::EditNotPermitted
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

pub(super) fn reply_target_missing(error: &Error) -> bool {
    error
        .downcast_ref::<TelegramApiRejection>()
        .is_some_and(|rejection| rejection.kind == TelegramApiRejectionKind::ReplyTargetMissing)
}

pub(super) fn model_outcome_edit_refused(error: &Error) -> bool {
    error
        .downcast_ref::<TelegramApiRejection>()
        .is_some_and(|rejection| {
            matches!(
                rejection.kind,
                TelegramApiRejectionKind::EditTargetMissing
                    | TelegramApiRejectionKind::EditNotPermitted
            )
        })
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
    send_reply(platform, event, text, &mut None).await
}

pub(crate) async fn send_final_answer(
    platform: &Platform,
    event: &Event,
    text: &str,
) -> Result<()> {
    let mut confirmed = None;
    let result = send_reply(platform, event, text, &mut confirmed).await;
    super::observe_reply(match &result {
        Ok(_) if confirmed == Some(true) => "reply_accepted",
        Ok(_) => "reply_unconfirmed",
        Err(_) => "reply_send_failed",
    });
    result.map(|_| ())
}

pub(crate) async fn send_confirmed_reply(platform: &Platform, event: &Event, text: &str) -> Result<()> {
    let mut confirmed = None;
    send_reply(platform, event, text, &mut confirmed).await?;
    anyhow::ensure!(confirmed == Some(true), "Telegram did not confirm the handoff notice");
    Ok(())
}

async fn send_reply(
    platform: &Platform,
    event: &Event,
    text: &str,
    confirmed: &mut Option<bool>,
) -> Result<String> {
    let mut last = String::new();
    let chunks =
        crate::connectors::rich_text::render(text, crate::connectors::rich_text::Dialect::Telegram)
            .and_then(|html| split_rendered_html(&html))
            .unwrap_or_else(|| {
                split_lines(text, TELEGRAM_VISIBLE_LIMIT)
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
            match platform
                .api_with_telegram_ack("POST", "sendMessage", formatted)
                .await
            {
                Err(error)
                    if error
                        .downcast_ref::<TelegramApiRejection>()
                        .is_some_and(|r| r.kind == TelegramApiRejectionKind::InvalidFormatting) =>
                {
                    platform
                        .api_with_telegram_ack("POST", "sendMessage", body.clone())
                        .await
                }
                result => result,
            }
        } else {
            platform
                .api_with_telegram_ack("POST", "sendMessage", body.clone())
                .await
        };
        let (response, acknowledged) = match first {
            Err(error)
                if body.get("reply_to_message_id").is_some() && reply_target_missing(&error) =>
            {
                let mut retry = body;
                retry.as_object_mut().unwrap().remove("reply_to_message_id");
                platform
                    .api_with_telegram_ack("POST", "sendMessage", retry)
                    .await?
            }
            result => result?,
        };
        let id = &response["message_id"];
        // Only an explicit success with a positive integer ID confirms this chunk.
        *confirmed =
            Some(confirmed.unwrap_or(true) && acknowledged && id.as_i64().is_some_and(|id| id > 0));
        last = scalar(id);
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
                if body.get("reply_to_message_id").is_some() && reply_target_missing(&error) =>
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
    rendered_tool_literal_as(header, literal, "pre")
}

fn rendered_tool_literal_as(header: String, literal: Option<&str>, kind: &'static str) -> Rendered {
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
            kind,
            start: header.len() + 1,
            end: header.len() + 1 + value.len(),
            url: None,
            language: None,
        });
    }
    Rendered { text, entities }
}

fn rendered_chat_tool_group(presentation: &Value) -> Option<Rendered> {
    use crate::tools::chat_activity::{DisplayRow, display_rows};
    let mut rendered = Rendered { text: String::new(), entities: vec![] };
    for row in display_rows(presentation)? {
        let next = match row {
            DisplayRow::Terminal { status, command } => {
                rendered_tool_literal_as(format!("💻 terminal · {status}"), command, "code")
            }
            DisplayRow::Notice { text, emphasized: true } =>
                rendered_tool_literal(text.replace('@', "＠"), None),
            DisplayRow::Notice { text, emphasized: false } => Rendered {
                text: text.replace('@', "＠"), entities: vec![],
            }
        };
        if !rendered.text.is_empty() {
            rendered.text.push('\n');
        }
        let offset = rendered.text.len();
        rendered.text.push_str(&next.text);
        rendered.entities.extend(next.entities.into_iter().map(|mut entity| {
            entity.start += offset;
            entity.end += offset;
            entity
        }));
    }
    (!rendered.text.is_empty()).then_some(rendered)
}

pub(crate) async fn sync_chat_tool_group(
    platform: &Platform,
    event: &Event,
    presentation: &Value,
    replace: Option<&str>,
) -> Result<String> {
    let rendered = rendered_chat_tool_group(presentation)
        .ok_or_else(|| anyhow::anyhow!("Invalid Telegram activity group"))?;
    if let Some(id) = replace {
        if let Err(error) = edit_tool_chunk(platform, event, id, &rendered).await
            && !error.downcast_ref::<TelegramApiRejection>().is_some_and(|rejection| {
                rejection.kind == TelegramApiRejectionKind::Unchanged
            })
        {
            return Err(error);
        }
        return Ok(id.to_owned());
    }
    let id = send_tool_chunk(platform, event, &rendered).await?;
    if !id.parse::<i64>().is_ok_and(|id| id > 0) {
        return Err(anyhow::anyhow!("Telegram did not acknowledge the activity group"));
    }
    Ok(id)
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
        .upload_multipart(&client, "sendDocument", name, None, bytes, |part| {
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

const TELEGRAM_VISIBLE_LIMIT: usize = 4096;
// The Bot API checks the UTF-8 length of `text` before it parses HTML.
const TELEGRAM_RAW_TEXT_LIMIT: usize = 32_768;

struct ReplyTag<'a> {
    name: &'a str,
    opening: &'a str,
    parent: Option<usize>,
    open_bytes: usize,
    close_bytes: usize,
}

#[derive(Clone, Copy)]
struct ReplyScalar {
    start: usize,
    end: usize,
    tag: Option<usize>,
}

struct RenderedReply<'a> {
    html: &'a str,
    text: String,
    scalars: Vec<ReplyScalar>,
    tags: Vec<ReplyTag<'a>>,
}

impl<'a> RenderedReply<'a> {
    // Parse only the escaped HTML emitted by rich_text::render. Index each decoded
    // scalar back to its full encoding and the active formatting at that point.
    fn parse(html: &'a str) -> Option<Self> {
        let mut reply = Self {
            html,
            text: String::new(),
            scalars: Vec::new(),
            tags: Vec::new(),
        };
        let mut pos = 0;
        let mut active: Option<usize> = None;
        while pos < html.len() {
            let input = &html[pos..];
            if input.starts_with('<') {
                let end = input.find('>')? + 1;
                let opening = &input[..end];
                let syntax = &opening[1..end - 1];
                if let Some(name) = syntax.strip_prefix('/') {
                    let tag = &reply.tags[active?];
                    if tag.name != name {
                        return None;
                    }
                    active = tag.parent;
                } else {
                    let name = syntax.split_ascii_whitespace().next()?;
                    if !matches!(
                        name,
                        "a" | "b" | "blockquote" | "code" | "i" | "pre" | "s" | "u"
                    ) {
                        return None;
                    }
                    let parent = active.map(|index| &reply.tags[index]);
                    let tag = ReplyTag {
                        name,
                        opening,
                        parent: active,
                        open_bytes: opening.len() + parent.map_or(0, |tag| tag.open_bytes),
                        close_bytes: name.len() + 3 + parent.map_or(0, |tag| tag.close_bytes),
                    };
                    active = Some(reply.tags.len());
                    reply.tags.push(tag);
                }
                pos += end;
                continue;
            }
            let (character, bytes) = if input.starts_with('&') {
                let entity = &input[..input.find(';')? + 1];
                let decoded = match entity {
                    "&amp;" => '&',
                    "&lt;" => '<',
                    "&gt;" => '>',
                    "&quot;" => '"',
                    _ => return None,
                };
                (decoded, entity.len())
            } else {
                let character = input.chars().next()?;
                (character, character.len_utf8())
            };
            reply.text.push(character);
            reply.scalars.push(ReplyScalar {
                start: pos,
                end: pos + bytes,
                tag: active,
            });
            pos += bytes;
        }
        (active.is_none() && !reply.text.is_empty()).then_some(reply)
    }

    fn html_bytes(&self, first: ReplyScalar, last: ReplyScalar) -> usize {
        first.tag.map_or(0, |index| self.tags[index].open_bytes) + last.end - first.start
            + last.tag.map_or(0, |index| self.tags[index].close_bytes)
    }

    fn tag_stack(&self, head: Option<usize>) -> impl Iterator<Item = &ReplyTag<'_>> {
        std::iter::successors(head, |&index| self.tags[index].parent).map(|index| &self.tags[index])
    }

    fn html_chunk(&self, first: ReplyScalar, last: ReplyScalar) -> String {
        let mut html = String::with_capacity(self.html_bytes(first, last));
        let openings: Vec<_> = self.tag_stack(first.tag).map(|tag| tag.opening).collect();
        for opening in openings.into_iter().rev() {
            html.push_str(opening);
        }
        html.push_str(&self.html[first.start..last.end]);
        for tag in self.tag_stack(last.tag) {
            html.push_str("</");
            html.push_str(tag.name);
            html.push('>');
        }
        html
    }
}

#[derive(Default)]
struct ReplyChunk {
    scalars: std::ops::Range<usize>,
    decoded: std::ops::Range<usize>,
    units: usize,
    formatted: bool,
}

impl ReplyChunk {
    fn fits(&self, reply: &RenderedReply<'_>, start: usize, end: usize, units: usize) -> bool {
        units <= TELEGRAM_VISIBLE_LIMIT
            && (!self.formatted
                || reply.html_bytes(reply.scalars[start], reply.scalars[end - 1])
                    <= TELEGRAM_RAW_TEXT_LIMIT)
    }

    fn include_blank(&mut self, reply: &RenderedReply<'_>, blank: &Self) -> bool {
        // A discarded blank can leave a gap; an HTML slice must not span it.
        if self.scalars.end != blank.scalars.start && blank.scalars.end != self.scalars.start {
            return false;
        }
        let start = self.scalars.start.min(blank.scalars.start);
        let end = self.scalars.end.max(blank.scalars.end);
        let units = self.units + blank.units;
        if !self.fits(reply, start, end, units) {
            return false;
        }
        self.scalars = start..end;
        self.decoded =
            self.decoded.start.min(blank.decoded.start)..self.decoded.end.max(blank.decoded.end);
        self.units = units;
        true
    }
}

fn split_rendered_html(html: &str) -> Option<Vec<(String, Option<String>)>> {
    let reply = RenderedReply::parse(html)?;
    let chunks =
        pack_rendered_reply(&reply, true).or_else(|| pack_rendered_reply(&reply, false))?;
    Some(
        chunks
            .into_iter()
            .map(|chunk| {
                let rich = chunk.formatted.then(|| {
                    reply.html_chunk(
                        reply.scalars[chunk.scalars.start],
                        reply.scalars[chunk.scalars.end - 1],
                    )
                });
                (reply.text[chunk.decoded].to_owned(), rich)
            })
            .collect(),
    )
}

fn pack_rendered_reply(
    reply: &RenderedReply<'_>,
    prefer_code_lines: bool,
) -> Option<Vec<ReplyChunk>> {
    let mut chunks = Vec::new();
    let mut chunk = ReplyChunk::default();
    let mut append = |text: &str, width: usize| {
        let end = chunk.scalars.end;
        let next_end = end + text.chars().count();
        let fits_html = reply.html_bytes(reply.scalars[end], reply.scalars[next_end - 1])
            <= TELEGRAM_RAW_TEXT_LIMIT;
        if chunk.units != 0
            && (chunk.formatted != fits_html
                || !chunk.fits(reply, chunk.scalars.start, next_end, chunk.units + width))
        {
            let decoded_end = chunk.decoded.end;
            chunks.push(std::mem::take(&mut chunk));
            chunk.scalars = end..end;
            chunk.decoded = decoded_end..decoded_end;
        }
        // A span with more markup than can fit even by itself travels as plain
        // decoded text. Continue with HTML after leaving the over-budget span.
        chunk.formatted = fits_html;
        chunk.scalars.end = next_end;
        chunk.decoded.end += text.len();
        chunk.units += width;
    };
    let mut scalar_start = 0;
    for line in reply.text.split_inclusive('\n') {
        let scalar_end = scalar_start + line.chars().count();
        let first = reply.scalars[scalar_start];
        let last = reply.scalars[scalar_end - 1];
        let width = line.encode_utf16().count();
        // Pack whole rendered code lines when they fit an empty message.
        // Keep the original grapheme/HTML budgeting for oversized lines and prose.
        if prefer_code_lines
            && first.tag == last.tag
            && width <= TELEGRAM_VISIBLE_LIMIT
            && reply.tag_stack(first.tag).any(|tag| tag.name == "pre")
            && reply.html_bytes(first, last) <= TELEGRAM_RAW_TEXT_LIMIT
        {
            append(line, width);
        } else {
            for cluster in line.graphemes(true) {
                let width = cluster.encode_utf16().count();
                if width > TELEGRAM_VISIBLE_LIMIT {
                    // Only split inside a grapheme when it cannot fit even as plain text.
                    for character in cluster.chars() {
                        let mut bytes = [0; 4];
                        append(character.encode_utf8(&mut bytes), character.len_utf16());
                    }
                } else {
                    append(cluster, width);
                }
            }
        }
        scalar_start = scalar_end;
    }
    chunks.push(chunk);

    // Telegram rejects whitespace-only messages. Preserve separators on either
    // side when they fit, without changing a nonblank chunk's formatting mode.
    let mut nonblank: Vec<ReplyChunk> = Vec::new();
    let mut chunks = chunks.into_iter().peekable();
    while let Some(chunk) = chunks.next() {
        if !reply.text[chunk.decoded.clone()].trim().is_empty() {
            nonblank.push(chunk);
            continue;
        }
        if nonblank
            .last_mut()
            .is_some_and(|last| last.include_blank(reply, &chunk))
            || chunks.peek_mut().is_some_and(|next| {
                !reply.text[next.decoded.clone()].trim().is_empty()
                    && next.include_blank(reply, &chunk)
            })
        {
            continue;
        }
        // Whole-line packing can strand code whitespace between full messages.
        // Retry the original grapheme packing before dropping that whitespace.
        if prefer_code_lines
            && reply.scalars[chunk.scalars]
                .iter()
                .any(|scalar| reply.tag_stack(scalar.tag).any(|tag| tag.name == "pre"))
        {
            return None;
        }
    }
    Some(nonblank)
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
