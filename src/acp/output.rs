//! Collection of ACP output updates and inline images.

use super::{InlineImage, Output};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub(super) fn collect_output(output: &mut Output, update: &Value, root: &std::path::Path) {
    match update["sessionUpdate"].as_str().unwrap_or("") {
        "agent_message_chunk" => {
            if update["content"]["type"] == "text" {
                if let Some(text) = update["content"]["text"].as_str() {
                    output.raw_chars += text.encode_utf16().count();
                    output.chunks += 1;
                }
            } else if update["content"]["type"] == "image" {
                collect_image(output, &update["content"], root);
            }
        }
        "tool_call" | "tool_call_update" => {
            output.had_tool_activity = true;
            let identity = update["toolCallId"]
                .as_str()
                .filter(|id| !id.is_empty())
                .or_else(|| update["title"].as_str().filter(|title| !title.is_empty()))
                .or_else(|| update["name"].as_str().filter(|name| !name.is_empty()))
                .unwrap_or("unknown");
            if output.seen_tools.len() < 1024 {
                if output
                    .seen_tools
                    .insert(Sha256::digest(identity.as_bytes()).into())
                {
                    output.tool_calls += 1;
                }
            } else {
                output.output_lost = true;
            }
            if update["sessionUpdate"] != "tool_call_update" || update["status"] != "completed" {
                return;
            }
            let mut result = String::new();
            if let Some(contents) = update["content"].as_array() {
                for item in contents {
                    let content = &item["content"];
                    if content["type"] == "image" {
                        collect_image(output, content, root);
                    } else if content["type"] == "text"
                        && let Some(text) = content["text"].as_str()
                    {
                        if result.len().saturating_add(text.len()) <= 2 * 1024 * 1024 {
                            result.push_str(text);
                        } else {
                            output.output_lost = true;
                        }
                    }
                }
            } else if let Some(text) = update["rawOutput"]["output"].as_str() {
                result.push_str(text);
            }
            if let Ok(parsed) = serde_json::from_str::<Value>(&result) {
                if let Some(items) = parsed.as_array().or_else(|| parsed["content"].as_array()) {
                    for item in items {
                        if item["type"] == "image"
                            && item["data"].as_str().is_some_and(|data| !data.is_empty())
                        {
                            collect_image(output, item, root);
                        }
                    }
                } else if parsed["type"] == "image"
                    && parsed["data"].as_str().is_some_and(|data| !data.is_empty())
                {
                    collect_image(output, &parsed, root);
                }
            }
            if !result.is_empty() {
                if output
                    .tool_results
                    .len()
                    .saturating_add(result.len())
                    .saturating_add(1)
                    <= 2 * 1024 * 1024
                {
                    output.tool_results.push_str(&result);
                    output.tool_results.push('\n');
                } else {
                    output.output_lost = true;
                }
            }
        }
        _ => {}
    }
}

fn collect_image(output: &mut Output, content: &Value, root: &std::path::Path) {
    output.image_count += 1;
    if output.images.len() >= 16 {
        output.output_lost = true;
        return;
    }
    match crate::media::save_inline(root, content) {
        Ok(path) => output.images.push(InlineImage {
            path,
            alt: content["alt"]
                .as_str()
                .filter(|alt| !alt.is_empty())
                .map(str::to_owned),
        }),
        Err(_) => output.output_lost = true,
    }
}
