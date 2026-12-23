//! Read bounded Mattermost attachments after normal Bridge ingress admission.
use super::http::Platform;
use crate::runtime::{ChatFileInput, Event};
use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::header::CONTENT_TYPE;
use serde_json::{Value, json};
use std::{io::Cursor, time::Duration};

const MAX_FILES: usize = 4;
const MAX_TOTAL: usize = 1024 * 1024;
const MAX_TEXT: usize = 64 * 1024;

pub(super) fn file_ids(post: &Value) -> Option<Vec<Value>> {
    post["file_ids"]
        .as_array()
        .filter(|ids| !ids.is_empty())
        .map(|ids| ids.iter().take(MAX_FILES + 1).cloned().collect())
}

pub(super) fn posted_files(message: &Value) -> Option<Vec<Value>> {
    if message["event"] != "posted" {
        return None;
    }
    let post = &message["data"]["post"];
    match post.as_str() {
        Some(encoded) => file_ids(&serde_json::from_str(encoded).ok()?),
        None => file_ids(post),
    }
}

fn file_id(id: &str) -> bool {
    id.len() == 26
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

#[derive(Clone, Copy)]
enum MediaKind {
    Text,
    Image(image::ImageFormat),
}

fn file_kind(name: &str, mime: &str) -> Result<MediaKind> {
    if name.is_empty()
        || name.len() > 256
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\'))
    {
        bail!("Mattermost supplied an invalid file name");
    }
    let (_, suffix) = name
        .rsplit_once('.')
        .context("Unsupported attachment type")?;
    let mime = media_type(mime);
    match (suffix.to_ascii_lowercase().as_str(), mime) {
        ("txt" | "md", "text/plain" | "text/markdown" | "application/octet-stream") => {
            Ok(MediaKind::Text)
        }
        ("png", "image/png") => Ok(MediaKind::Image(image::ImageFormat::Png)),
        ("jpg" | "jpeg", "image/jpeg") => Ok(MediaKind::Image(image::ImageFormat::Jpeg)),
        ("webp", "image/webp") => Ok(MediaKind::Image(image::ImageFormat::WebP)),
        _ => bail!("Mattermost supports incoming PNG, JPEG, WebP, TXT and Markdown files"),
    }
}

fn media_type(mime: &str) -> &str {
    mime.split(';').next().unwrap_or_default().trim()
}

pub(super) async fn load(
    platform: &Platform,
    event: &Event,
    ids: Vec<Value>,
) -> Result<ChatFileInput> {
    if ids.len() > MAX_FILES {
        bail!("Mattermost accepts up to four attachments per message");
    }
    let post = event
        .id
        .strip_prefix(&event.room)
        .and_then(|s| s.strip_prefix(':'))
        .filter(|id| !id.is_empty())
        .context("Missing Mattermost post identity")?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(12))
        .build()?;
    let mut result = ChatFileInput {
        text: String::new(),
        images: Vec::new(),
    };
    let mut total = 0;
    for id in &ids {
        let id = id
            .as_str()
            .filter(|id| file_id(id))
            .context("Invalid Mattermost attachment ID")?;
        let info = platform
            .authorize(client.get(platform.url(&format!("files/{id}/info"))?))
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("Mattermost attachment metadata request failed"))?;
        if !info.status().is_success() {
            bail!("Mattermost attachment metadata was unavailable");
        }
        let info = super::http::read_json(info).await?;
        if info["id"] != id || info["post_id"] != post || info["channel_id"] != event.room {
            bail!("Mattermost attachment does not belong to the admitted post");
        }
        let name = info["name"]
            .as_str()
            .context("Mattermost attachment name is missing")?;
        let mime = info["mime_type"].as_str().unwrap_or("");
        let kind = file_kind(name, mime)?;
        let limit = match kind {
            MediaKind::Text => MAX_TEXT,
            MediaKind::Image(_) => MAX_TOTAL,
        }
        .min(MAX_TOTAL.saturating_sub(total));
        let size = info["size"]
            .as_u64()
            .context("Mattermost attachment size is missing")?;
        if size > limit as u64 {
            bail!("Mattermost attachment is over the allowed byte limit");
        }
        let mut response = platform
            .authorize(client.get(platform.url(&format!("files/{id}"))?))
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("Mattermost attachment download failed or timed out"))?;
        if !response.status().is_success()
            || response.content_length().is_some_and(|n| n > limit as u64)
        {
            bail!("Mattermost attachment download was refused or too large");
        }
        if let Some(actual) = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            && media_type(actual) != media_type(mime)
            && media_type(actual) != "application/octet-stream"
        {
            bail!("Mattermost attachment download type differs from its metadata");
        }
        let mut bytes = Vec::with_capacity(size as usize);
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| anyhow::anyhow!("Mattermost attachment read failed or timed out"))?
        {
            if chunk.len() > limit - bytes.len() {
                bail!("Mattermost attachment is over the allowed byte limit");
            }
            bytes.extend_from_slice(&chunk);
        }
        if bytes.len() as u64 != size {
            bail!("Mattermost attachment size differs from its metadata");
        }
        total += bytes.len();
        match kind {
            MediaKind::Text => {
                let text = String::from_utf8(bytes)
                    .map_err(|_| anyhow::anyhow!("Mattermost text attachments must be UTF-8"))?;
                if text
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
                {
                    bail!("Mattermost text attachment contains binary data");
                }
                result.text.push_str(&format!("\n\n--- Mattermost text attachment: {name} ---\n{text}\n--- End Mattermost text attachment ---"));
            }
            MediaKind::Image(format) => {
                let detected = image::guess_format(&bytes).map_err(|_| {
                    anyhow::anyhow!("Mattermost attachment is not a supported image")
                })?;
                if detected != format {
                    bail!("Mattermost image bytes do not match their file type");
                }
                let (width, height) = image::ImageReader::with_format(Cursor::new(&bytes), format)
                    .into_dimensions()
                    .map_err(|_| {
                        anyhow::anyhow!("Mattermost image dimensions could not be read")
                    })?;
                if width == 0 || height == 0 || u64::from(width) * u64::from(height) > 20_000_000 {
                    bail!("Mattermost image dimensions exceed the supported limit");
                }
                result.images.push(json!({"type":"image","data":STANDARD.encode(bytes),"mimeType":media_type(mime)}));
            }
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router, extract::Request, http::StatusCode, response::IntoResponse, routing::any,
    };
    use std::future::IntoFuture;

    const FILE: &str = "abcdefghijklmnopqrstuvwxyz";

    #[tokio::test]
    async fn fetches_the_exact_authenticated_text_attachment_for_its_post_only() {
        let app = Router::new().fallback(any(|request: Request| async move {
            assert_eq!(request.headers()["authorization"], "Bearer fixture");
            match request.uri().path() {
                path if path == format!("/api/v4/files/{FILE}/info") => Json(json!({
                    "id": FILE, "post_id": "post", "channel_id": "room",
                    "name": "notes.txt", "mime_type": "text/plain; charset=utf-8",
                    "size": 9,
                }))
                .into_response(),
                path if path == format!("/api/v4/files/{FILE}") => {
                    ([(CONTENT_TYPE, "text/plain")], "test \r\n\r\n").into_response()
                }
                _ => StatusCode::NOT_FOUND.into_response(),
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(axum::serve(listener, app).into_future());
        let platform = Platform::new("mattermost", &url, "fixture", "agent", "agent");
        let mut event = platform
            .map(&json!({
                "event": "posted",
                "data": {"channel_type": "O", "post": {
                    "id": "post", "channel_id": "room", "user_id": "sender",
                    "message": "!agent read", "file_ids": [FILE],
                }}
            }))
            .unwrap();
        let result = load(&platform, &event, vec![json!(FILE)]).await.unwrap();
        assert_eq!(
            result.text,
            "\n\n--- Mattermost text attachment: notes.txt ---\ntest \r\n\r\n\n--- End Mattermost text attachment ---"
        );
        assert!(result.images.is_empty());
        event.id = "room:different-post".to_owned();
        let error = load(&platform, &event, vec![json!(FILE)])
            .await
            .err()
            .unwrap();
        assert_eq!(
            error.to_string(),
            "Mattermost attachment does not belong to the admitted post"
        );
        server.abort();
    }

    #[test]
    fn accepts_only_bounded_ids_and_expected_file_types() {
        assert!(file_id(FILE));
        assert!(!file_id("../file"));
        assert!(file_kind("notes.MD", "text/markdown; charset=utf-8").is_ok());
        assert!(file_kind("../notes.md", "text/plain").is_err());
        assert!(file_kind("photo.png", "text/html").is_err());
        assert!(file_kind("data.zip", "application/octet-stream").is_err());
        assert_eq!(
            file_ids(&json!({"file_ids": vec![FILE; 100]}))
                .unwrap()
                .len(),
            MAX_FILES + 1
        );
        assert!(
            posted_files(&json!({"event":"edited","data":{"post":{"file_ids":[FILE]}}})).is_none()
        );
        assert!(
            posted_files(
                &json!({"event":"posted","data":{"post":json!({"file_ids":[FILE]}).to_string()}})
            )
            .is_some()
        );
    }
}
