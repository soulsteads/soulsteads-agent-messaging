//! Split long replies without cutting a fenced block or an in-budget link in two.
use pulldown_cmark::{CodeBlockKind, Event, LinkType, Parser, Tag, TagEnd};
use unicode_segmentation::UnicodeSegmentation;

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

pub(super) fn split_markdown(text: &str, limit: usize) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    if units(text) <= limit {
        return vec![text.to_owned()];
    }
    let mut pieces = Vec::new();
    let mut chunk = String::new();
    let mut chunk_units = 0;
    let mut push = |part: &str| {
        let width = units(part);
        if chunk_units + width > limit && !chunk.is_empty() {
            pieces.push(std::mem::take(&mut chunk));
            chunk_units = 0;
        }
        chunk.push_str(part);
        chunk_units += width;
    };
    let mut cursor = 0;
    let mut code = None;
    for (event, range) in Parser::new(text).into_offset_iter() {
        match event {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info))) => {
                code = Some((range, info, String::new()));
            }
            Event::Text(value) if code.is_some() => {
                code.as_mut().unwrap().2.push_str(&value);
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some((range, info, body)) = code.take() {
                    push_text(&text[cursor..range.start], limit, &mut push);
                    push_code(&info, &body, limit, &mut push);
                    cursor = range.end;
                }
            }
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                ..
            }) if range.start >= cursor => {
                let link = &text[range.clone()];
                let resolved = inline_reference(link, link_type, &dest_url);
                let link = resolved.as_deref().unwrap_or(link);
                if units(link) <= limit {
                    push_text(&text[cursor..range.start], limit, &mut push);
                    push(link);
                    cursor = range.end;
                    // OffsetIter omits the empty suffix of a collapsed link.
                    if resolved.is_some()
                        && link_type == LinkType::Collapsed
                        && text[cursor..].starts_with("[]")
                    {
                        cursor += 2;
                    }
                }
            }
            _ => (),
        }
    }
    push_text(&text[cursor..], limit, &mut push);
    if !chunk.is_empty() {
        pieces.push(chunk);
    }
    pieces
}

// A reference resolved by the whole-document parser may not resolve when the
// destination definition is sent in another message. Keep the original label
// markup, but give the link its resolved destination before measuring it.
fn inline_reference(source: &str, kind: LinkType, destination: &str) -> Option<String> {
    let label = match kind {
        LinkType::Shortcut | LinkType::Collapsed => source,
        LinkType::Reference => {
            let end = source.rmatch_indices('[').find_map(|(i, _)| {
                let escapes = source.as_bytes()[..i]
                    .iter()
                    .rev()
                    .take_while(|&&b| b == b'\\')
                    .count();
                (escapes % 2 == 0).then_some(i)
            })?;
            &source[..end]
        }
        _ => return None,
    };
    if !label.starts_with('[') || !label.ends_with(']') {
        return None;
    }
    // The parser already decoded character references and escapes. Serialize
    // those characters for a fresh Markdown parse, without decoding twice.
    let destination = destination
        .replace('\\', "\\\\")
        .replace('&', "&amp;")
        .replace('<', "\\<")
        .replace('>', "\\>");
    Some(format!("{label}(<{destination}>)"))
}

fn push_text(text: &str, limit: usize, push: &mut impl FnMut(&str)) {
    for line in text.split_inclusive('\n') {
        if units(line) <= limit {
            push(line);
            continue;
        }
        for cluster in line.graphemes(true) {
            if units(cluster) <= limit {
                push(cluster);
            } else {
                for c in cluster.chars() {
                    push(c.encode_utf8(&mut [0; 4]));
                }
            }
        }
    }
}

fn push_code(info: &str, body: &str, limit: usize, push: &mut impl FnMut(&str)) {
    // Choose a fence longer than any backtick run in the literal source.
    let ticks = (3..)
        .zip(body.split(|c| c != '`'))
        .map(|(_, run)| run.len() + 1)
        .max()
        .unwrap_or(3)
        .max(3);
    let fence = "`".repeat(ticks);
    let language = info.split_ascii_whitespace().next().unwrap_or("");
    let language = if language.contains('`') || units(language) + ticks * 2 + 3 >= limit {
        ""
    } else {
        language
    };
    let prefix = format!("\n{fence}{language}\n");
    let suffix = format!("{fence}\n");
    let budget = limit.saturating_sub(units(&prefix) + units(&suffix) + 1);
    if budget < 2 {
        push_text(body, limit, push);
        return;
    }
    let emit = |code: &str, push: &mut dyn FnMut(&str)| {
        let newline = if code.is_empty() || code.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        let fragment = format!("{prefix}{code}{newline}{suffix}");
        push(&fragment);
    };
    let mut pending = String::new();
    for mut line in body.split_inclusive('\n') {
        if units(&pending) + units(line) > budget && !pending.is_empty() {
            emit(&pending, push);
            pending.clear();
        }
        while units(line) > budget {
            let end = super::http::grapheme_boundary(line, budget);
            let (part, rest) = line.split_at(end);
            emit(part, push);
            line = rest;
        }
        pending.push_str(line);
    }
    if !pending.is_empty() || body.is_empty() {
        emit(&pending, push);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_fence_is_reopened_and_closed_in_each_chunk() {
        let code = (0..30).map(|n| format!("line_{n}\n")).collect::<String>();
        let parts = split_markdown(&format!("```rust\n{code}```\n\nFooter"), 32);
        assert!(parts.len() > 1);
        assert!(parts.iter().all(|p| units(p) <= 32));
        let mut actual = String::new();
        for p in &parts {
            if let Some((_, code)) = p.split_once("```rust\n") {
                let (code, _) = code.split_once("```").unwrap();
                assert!(code.starts_with("line_"));
                actual.push_str(code);
            }
        }
        assert_eq!(actual, code);
        assert!(parts.last().unwrap().ends_with("Footer"));
    }

    #[test]
    fn markdown_link_is_not_cut_at_a_chunk_boundary() {
        let source = format!("{} [Runbook](https://example.org) tail", "x".repeat(25));
        let parts = split_markdown(&source, 40);
        assert!(
            parts
                .iter()
                .any(|p| p.contains("[Runbook](https://example.org)"))
        );
        assert!(parts.iter().all(|p| units(p) <= 40));
        assert_eq!(parts.concat(), source);
    }

    #[test]
    fn joined_emoji_stays_together() {
        let source = format!("{}👩🏽‍💻\n\nFooter", "a".repeat(1898));
        let parts = split_markdown(&source, 1900);
        assert_eq!(parts.len(), 2);
        assert!(parts[1].starts_with("👩🏽‍💻"));
        assert_eq!(parts.concat(), source);
    }
}
