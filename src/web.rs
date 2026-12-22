//! Shared browser presentation and attachment validation for Private Workspace.

use anyhow::{Result, bail};
use axum::response::IntoResponse;
use base64::Engine;
use serde_json::{Value, json};
use std::io::Cursor;

pub(crate) async fn favicon() -> impl IntoResponse {
    (
        [("content-type", "image/svg+xml; charset=utf-8")],
        include_str!("../assets/favicon.svg"),
    )
}
pub fn validate_images(raw: &Value, limits: &Value) -> Result<Vec<Value>> {
    if raw.is_null() {
        return Ok(vec![]);
    }
    let images = raw
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("Images must be an array."))?;
    if images.is_empty() {
        return Ok(vec![]);
    }
    if limits["enabled"] != true {
        bail!("Image attachments are disabled.");
    }
    if images.len() as u64 > limits["maxFilesPerMessage"].as_u64().unwrap_or(1) {
        bail!("Too many image attachments.");
    }
    let maximum = limits["maxFileBytes"].as_u64().unwrap_or(5 * 1024 * 1024);
    let allowed = crate::config::strings(limits, "allowedMimeTypes");
    let mut output = vec![];
    for image in images {
        let mime = image["mimeType"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("Image MIME type is required."))?;
        if !allowed.iter().any(|allowed| allowed == mime) {
            bail!("Unsupported image MIME type.");
        }
        let data = image["data"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("Image data is required."))?;
        if data.len() as u64 > maximum.div_ceil(3) * 4 || data.is_empty() {
            bail!("Image exceeds byte limit.");
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data)
            .map_err(|_| anyhow::anyhow!("Invalid base64 image."))?;
        if bytes.len() as u64 > maximum {
            bail!("Image exceeds byte limit.");
        }
        let format =
            image::guess_format(&bytes).map_err(|_| anyhow::anyhow!("Invalid image signature."))?;
        if format.to_mime_type() != mime {
            bail!("Image MIME type does not match signature.");
        }
        let (width, height) = image::ImageReader::with_format(Cursor::new(bytes), format)
            .into_dimensions()
            .map_err(|_| anyhow::anyhow!("Invalid image dimensions."))?;
        if width == 0
            || height == 0
            || width as u64 > limits["maxWidth"].as_u64().unwrap_or(4096)
            || height as u64 > limits["maxHeight"].as_u64().unwrap_or(4096)
            || width as u64 * height as u64 > limits["maxPixels"].as_u64().unwrap_or(20_000_000)
        {
            bail!("Image exceeds dimension or pixel limit.");
        }
        output.push(json!({"type":"image","mimeType":mime,"data":data}));
    }
    Ok(output)
}
