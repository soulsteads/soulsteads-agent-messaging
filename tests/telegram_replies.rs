#[cfg(feature = "reference-conformance")]
#[path = "support/reference_source.rs"]
mod reference_source;
use axum::{Json, Router, extract::State, routing::post};
use serde_json::{Value, json};
use soulsteads_messaging::connectors::http::Platform;
#[cfg(feature = "reference-conformance")]
use soulsteads_messaging::{connectors::http::PlatformSink, runtime::Sink};
use std::{future::IntoFuture, sync::Arc};
use tokio::sync::Mutex;

#[derive(Clone)]
struct Fixture {
    requests: Arc<Mutex<Vec<Value>>>,
    reject_reply: bool,
}
async fn send(
    State(state): State<Fixture>,
    Json(body): Json<Value>,
) -> (axum::http::StatusCode, Json<Value>) {
    let reject = state.reject_reply && body.get("reply_to_message_id").is_some();
    let too_long = body["text"].as_str().unwrap().len() > 32_768;
    let blank = visible_text(&body).trim().is_empty();
    state.requests.lock().await.push(body);
    if too_long {
        (
            axum::http::StatusCode::BAD_REQUEST,
            Json(
                json!({"ok":false,"error_code":400,"description":"Bad Request: Text is too long"}),
            ),
        )
    } else if blank {
        (
            axum::http::StatusCode::BAD_REQUEST,
            Json(
                json!({"ok":false,"error_code":400,"description":"Bad Request: Text must be non-empty"}),
            ),
        )
    } else if reject {
        (
            axum::http::StatusCode::BAD_REQUEST,
            Json(
                json!({"ok":false,"error_code":400,"description":"Bad Request: message to be replied not found"}),
            ),
        )
    } else {
        (
            axum::http::StatusCode::OK,
            Json(json!({"ok":true,"result":{"message_id":100}})),
        )
    }
}

#[cfg(feature = "reference-conformance")]
#[tokio::test]
async fn telegram_real_http_reply_routing_matches_executed_source_and_retries_rejected_parent() {
    let directory = tempfile::tempdir().unwrap();
    let source = reference_source::root();
    let oracle = std::process::Command::new("bun")
        .arg("--no-env-file")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/source-telegram-replies.ts"
        ))
        .arg(source)
        .current_dir(directory.path())
        .env("BUN_RUNTIME_TRANSPILER_CACHE_PATH", "0")
        .output()
        .unwrap();
    assert!(
        oracle.status.success(),
        "{}",
        String::from_utf8_lossy(&oracle.stderr)
    );
    let stdout = String::from_utf8(oracle.stdout).unwrap();
    let cases: Vec<Value> = serde_json::from_str(stdout.lines().last().unwrap()).unwrap();
    assert_eq!(
        cases.len(),
        15,
        "actual source must execute the full reply corpus"
    );
    let mut mismatches = Vec::new();
    for case in cases {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(
            axum::serve(
                listener,
                Router::new().fallback(post(send)).with_state(Fixture {
                    requests: requests.clone(),
                    reject_reply: case["rejectReply"] == true,
                }),
            )
            .into_future(),
        );
        let platform = Platform::new("telegram", &base, "fixture", "0", "bridge");
        let event = platform.map(&case["input"]).unwrap();
        let result = if case["activity"] == true {
            let sink = PlatformSink::new(platform, event);
            sink.emit(json!({"type":"activity","activityId":"tool","message":"answer"}))
                .await
                .unwrap();
            sink.emit(json!({"type":"activity_update","activityId":"tool","message":"updated"}))
                .await
                .map(|_| String::new())
        } else {
            platform
                .send(&event, case["text"].as_str().unwrap_or("answer"))
                .await
        };
        if result.is_err() || *requests.lock().await != *case["requests"].as_array().unwrap() {
            mismatches.push(format!(
                "{}: result={result:?}; source and destination requests differ",
                case["name"]
            ));
        }
        task.abort();
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

#[tokio::test]
async fn telegram_split_preserves_valid_unicode_when_source_would_bisect_a_surrogate_pair() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(
        axum::serve(
            listener,
            Router::new().fallback(post(send)).with_state(Fixture {
                requests: requests.clone(),
                reject_reply: false,
            }),
        )
        .into_future(),
    );
    let platform = Platform::new("telegram", &base, "fixture", "0", "bridge");
    let event = platform.map(&json!({"message_id":20,"chat":{"id":7,"type":"private"},"from":{"id":8},"text":"hello"})).unwrap();
    let prefix = "a".repeat(4095);
    platform
        .send(&event, &format!("{prefix}😀tail"))
        .await
        .unwrap();
    let bodies = requests.lock().await;
    assert_eq!(bodies.len(), 2);
    assert_eq!(bodies[0]["text"], prefix);
    assert_eq!(bodies[1]["text"], "😀tail");
    task.abort();
}

#[tokio::test]
async fn telegram_long_replies_preserve_indentation_and_extended_graphemes() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(
        axum::serve(
            listener,
            Router::new().fallback(post(send)).with_state(Fixture {
                requests: requests.clone(),
                reject_reply: false,
            }),
        )
        .into_future(),
    );
    let platform = Platform::new("telegram", &base, "fixture", "0", "bridge");
    let event = platform.map(&json!({"message_id":20,"chat":{"id":7,"type":"private"},"from":{"id":8},"text":"hello"})).unwrap();
    let cases = [
        (format!("{}\n    next", "x".repeat(4094)), "    next"),
        (format!("{}👩‍💻|End", "x".repeat(4094)), "👩‍💻|End"),
        (format!("{}e\u{301}|End", "x".repeat(4095)), "e\u{301}|End"),
    ];
    for (text, expected_suffix) in cases {
        platform.send(&event, &text).await.unwrap();
        let bodies = requests.lock().await;
        let pair = &bodies[bodies.len() - 2..];
        assert!(pair[0]["text"].as_str().unwrap().encode_utf16().count() <= 4096);
        assert_eq!(pair[1]["text"], expected_suffix);
        assert_eq!(
            format!(
                "{}{}",
                pair[0]["text"].as_str().unwrap(),
                pair[1]["text"].as_str().unwrap()
            ),
            text
        );
    }
    task.abort();
}

#[tokio::test]
async fn telegram_reply_falls_back_only_for_explicit_missing_parent_rejection() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(
        axum::serve(
            listener,
            Router::new().fallback(post(send)).with_state(Fixture {
                requests: requests.clone(),
                reject_reply: true,
            }),
        )
        .into_future(),
    );
    let platform = Platform::new("telegram", &base, "fixture", "0", "bridge");
    let event = platform
        .map(&json!({"message_id":20,"chat":{"id":-7,"type":"supergroup"},"from":{"id":8},"reply_to_message":{"message_id":411},"text":"hello"}))
        .unwrap();
    platform.send(&event, "answer").await.unwrap();
    let calls = requests.lock().await;
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0]["reply_to_message_id"], 411);
    assert!(calls[1].get("reply_to_message_id").is_none());
    task.abort();
}

#[tokio::test]
async fn telegram_split_falls_back_to_scalar_boundaries_for_over_limit_graphemes() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(
        axum::serve(
            listener,
            Router::new().fallback(post(send)).with_state(Fixture {
                requests: requests.clone(),
                reject_reply: false,
            }),
        )
        .into_future(),
    );
    let platform = Platform::new("telegram", &base, "fixture", "0", "bridge");
    let event = platform
        .map(&json!({"message_id":20,"chat":{"id":7,"type":"private"},"from":{"id":8},"text":"hello"}))
        .unwrap();
    let text = format!("a{}|end", "\u{301}".repeat(4100));
    platform.send(&event, &text).await.unwrap();
    let calls = requests.lock().await;
    assert!(calls.len() >= 2);
    let chunks: Vec<&str> = calls
        .iter()
        .map(|call| call["text"].as_str().unwrap())
        .collect();
    assert!(
        chunks
            .iter()
            .all(|chunk| chunk.encode_utf16().count() <= 4096)
    );
    assert_eq!(chunks.concat(), text);
    task.abort();
}

async fn rendered_reply_requests(text: &str) -> Vec<Value> {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(
        axum::serve(
            listener,
            Router::new().fallback(post(send)).with_state(Fixture {
                requests: requests.clone(),
                reject_reply: false,
            }),
        )
        .into_future(),
    );
    let platform = Platform::new("telegram", &base, "fixture", "0", "bridge");
    let event = platform.map(&json!({"message_id":20,"chat":{"id":7,"type":"private"},"from":{"id":8},"text":"hello"})).unwrap();
    let delivered = platform.send(&event, text).await;
    task.abort();
    let calls = std::mem::take(&mut *requests.lock().await);
    let sizes: Vec<_> = calls
        .iter()
        .map(|call| call["text"].as_str().unwrap().len())
        .collect();
    assert!(
        delivered.is_ok(),
        "reply failed with request text sizes {sizes:?}: {delivered:?}"
    );
    assert!(!calls.is_empty());
    calls
}

fn visible_text(body: &Value) -> String {
    let text = body["text"].as_str().unwrap();
    if body["parse_mode"] != "HTML" {
        return text.to_owned();
    }
    let mut visible = String::new();
    let mut in_tag = false;
    for character in text.chars() {
        match character {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => visible.push(character),
            _ => (),
        }
    }
    visible
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

#[tokio::test]
async fn telegram_heading_does_not_run_into_following_paragraph() {
    let calls = rendered_reply_requests("# Build check\n\n**Result:** Passed.").await;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["parse_mode"], "HTML");
    assert_eq!(
        calls[0]["text"],
        "<b>Build check</b>\n\n<b>Result:</b> Passed."
    );
}

#[tokio::test]
async fn telegram_preserves_quote_markup_in_every_chunk() {
    let quote = "🌱".repeat(2050);
    let source = format!("> **Result:** {quote}\n\nOutside.");
    let calls = rendered_reply_requests(&source).await;
    assert_eq!(calls.len(), 2);
    assert!(calls.iter().all(|c| c["parse_mode"] == "HTML"));
    let first = calls[0]["text"].as_str().unwrap();
    let last = calls[1]["text"].as_str().unwrap();
    assert!(
        first.starts_with("<blockquote><b>Result:</b> "),
        "{first:.80}"
    );
    assert!(first.ends_with("</blockquote>"));
    assert!(last.starts_with("<blockquote>"));
    assert!(last.ends_with("</blockquote>\n\nOutside."));
    assert_eq!(
        calls.iter().map(visible_text).collect::<String>(),
        format!("Result: {quote}\n\nOutside.")
    );
}

#[tokio::test]
async fn telegram_rendered_code_prefers_complete_lines() {
    let code: String = (0..255)
        .map(|row| format!("    let row_{row:03} = \"format control 🌱\";\n"))
        .collect();
    let calls =
        rendered_reply_requests(&format!("# Report\n\n```rust\n{code}```\n\nFooter.")).await;
    assert!(calls.len() > 1);
    let mut actual = String::new();
    for call in &calls {
        assert_eq!(call["parse_mode"], "HTML");
        assert!(visible_text(call).encode_utf16().count() <= 4096);
        let html = call["text"].as_str().unwrap();
        let (_, rest) = html
            .split_once("<pre><code class=\"language-rust\">")
            .expect("missing Rust language on a code chunk");
        let (rows, _) = rest.split_once("</code></pre>").unwrap();
        assert!(rows.starts_with("    let row_"));
        assert!(rows.ends_with(";\n"));
        actual.push_str(rows);
    }
    assert_eq!(actual, code);
    assert!(visible_text(calls.last().unwrap()).ends_with("\n\nFooter."));
}

#[tokio::test]
async fn telegram_rendered_code_preserves_blank_line_between_full_messages() {
    let code = format!("{}\n\n{}\n", "a".repeat(4095), "b".repeat(4095));
    let calls = rendered_reply_requests(&format!("```\n{code}```\n\nFooter.")).await;
    let visible: Vec<_> = calls.iter().map(visible_text).collect();
    assert!(visible.iter().all(|text| !text.trim().is_empty()));
    assert!(
        visible
            .iter()
            .all(|text| text.encode_utf16().count() <= 4096)
    );
    assert!(calls.iter().all(|call| call["parse_mode"] == "HTML"));
    let rendered_code: String = calls
        .iter()
        .filter_map(|call| {
            let (_, after_open) = call["text"].as_str().unwrap().split_once("<pre><code>")?;
            Some(after_open.split_once("</code></pre>").unwrap().0)
        })
        .collect();
    assert!(rendered_code.contains("a\n\nb"), "blank code line was lost");
    assert_eq!(rendered_code, code);
    assert_eq!(visible.concat(), format!("{code}\n\nFooter."));
}

#[tokio::test]
async fn telegram_rendered_code_language_preserves_quoted_chunks() {
    for rows in [1, 255] {
        let code: String = (0..rows)
            .map(|row| format!("    let row_{row:03} = \"format control 🌱\";\n"))
            .collect();
        let quoted: String = code.lines().map(|line| format!("> {line}\n")).collect();
        let calls = rendered_reply_requests(&format!(
            "> ```rust title=example\n{quoted}> ```\n\nOutside."
        ))
        .await;
        assert_eq!(calls.len() > 1, rows > 1);
        let mut actual = String::new();
        for call in &calls {
            assert_eq!(call["parse_mode"], "HTML");
            let html = call["text"].as_str().unwrap();
            let Some((_, rest)) =
                html.split_once("<blockquote><pre><code class=\"language-rust\">")
            else {
                assert_eq!(html, "Outside.", "missing language or quote on code chunk");
                continue;
            };
            let (body, after) = rest.split_once("</code></pre></blockquote>").unwrap();
            assert!(!body.contains("Outside.") && !after.contains("<blockquote>"));
            actual.push_str(body);
        }
        assert_eq!(actual, code);
        assert!(visible_text(calls.last().unwrap()).ends_with("Outside."));
    }
}

#[tokio::test]
async fn telegram_rendered_code_without_a_safe_language_stays_unlabeled() {
    for source in [
        "```\nvalue\n```",
        "    value\n",
        "```rust\"malformed\nvalue\n```",
    ] {
        let calls = rendered_reply_requests(source).await;
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["parse_mode"], "HTML");
        assert_eq!(calls[0]["text"], "<pre><code>value\n</code></pre>");
    }
}

#[tokio::test]
async fn telegram_rendered_reply_budgets_html_bytes_and_reopened_links() {
    let labels: Vec<_> = (0..90).map(|index| format!("entry {index}")).collect();
    let links: Vec<_> = labels
        .iter()
        .map(|label| {
            format!(
                "[{label}](https://example.org/report?q={})",
                "a".repeat(350)
            )
        })
        .collect();
    let long_label = "é".repeat(5000);
    let source = format!(
        "[{}](https://example.org/report?q={})\n\n{}\n\nEnd of report",
        long_label,
        "b".repeat(23_000),
        links.join("\n")
    );
    let calls = rendered_reply_requests(&source).await;
    assert!(calls.len() > 2);
    let reopened = format!(
        "<a href=\"https://example.org/report?q={}\">",
        "b".repeat(23_000)
    );
    assert!(
        calls[..2]
            .iter()
            .all(|call| call["text"].as_str().unwrap().starts_with(&reopened))
    );
    for call in &calls {
        assert_eq!(call["parse_mode"], "HTML");
        let html = call["text"].as_str().unwrap();
        assert!(html.len() <= 32_768);
        assert_eq!(
            html.matches("<a href=").count(),
            html.matches("</a>").count()
        );
        assert!(visible_text(call).encode_utf16().count() <= 4096);
    }
    assert_eq!(
        calls.iter().map(visible_text).collect::<String>(),
        format!("{long_label}\n\n{}\n\nEnd of report", labels.join("\n"))
    );
}

#[tokio::test]
async fn telegram_rendered_reply_sends_oversized_link_as_bounded_plain_text() {
    let label = format!("{}<&>", "é".repeat(4200));
    let source = format!(
        "**Before** [{label}](https://example.org/report?q={}) **after**",
        "a".repeat(32_768)
    );
    let calls = rendered_reply_requests(&source).await;
    let plain: Vec<_> = calls
        .iter()
        .filter(|call| call["parse_mode"].is_null())
        .map(visible_text)
        .collect();
    assert_eq!(plain.concat(), label);
    assert!(
        calls
            .iter()
            .all(|call| visible_text(call).encode_utf16().count() <= 4096)
    );
    assert_eq!(
        calls.iter().map(visible_text).collect::<String>(),
        format!("Before {label} after")
    );
    assert_eq!(calls.last().unwrap()["text"], " <b>after</b>");
}

#[tokio::test]
async fn telegram_rendered_reply_keeps_graphemes_across_escapes_and_tags() {
    let prefix = "x".repeat(4095);
    for (source, suffix) in [
        (format!("**{prefix}&\u{301}end**"), "&\u{301}end"),
        (format!("**{prefix}e**\u{301}end"), "e\u{301}end"),
    ] {
        let calls = rendered_reply_requests(&source).await;
        assert_eq!(
            calls.iter().map(visible_text).collect::<Vec<_>>(),
            [prefix.as_str(), suffix]
        );
    }
}

#[tokio::test]
async fn telegram_rendered_reply_delivers_past_blank_link_separators() {
    let url = format!("https://example.org/report?q={}", "a".repeat(32_768));
    let full_chunk = "x".repeat(4096);
    // The first separator fits on its left; the second can only fit on its right.
    for (first, expected) in [
        (format!("[First]({url})"), "First"),
        (format!("**{full_chunk}**"), full_chunk.as_str()),
    ] {
        let source = format!("{first} [Second]({url}) **End of report**");
        let calls = rendered_reply_requests(&source).await;
        assert_eq!(
            calls.iter().map(visible_text).collect::<String>(),
            format!("{expected} Second End of report")
        );
        assert_eq!(calls.last().unwrap()["text"], " <b>End of report</b>");
        assert!(calls.iter().all(|call| {
            let visible = visible_text(call);
            !visible.trim().is_empty() && visible.encode_utf16().count() <= 4096
        }));
    }
}

#[tokio::test]
async fn telegram_rendered_reply_does_not_send_a_fenced_newline_alone() {
    for size in [4095, 4096, 4097] {
        let line = "x".repeat(size);
        let calls = rendered_reply_requests(&format!("```text\n{line}\n```")).await;
        let decoded = calls.iter().map(visible_text).collect::<String>();
        let expected = if size == 4096 {
            line
        } else {
            format!("{line}\n")
        };
        assert_eq!(decoded, expected);
        assert!(calls.iter().all(|call| {
            let visible = visible_text(call);
            call["parse_mode"] == "HTML"
                && call["text"]
                    .as_str()
                    .unwrap()
                    .starts_with("<pre><code class=\"language-text\">")
                && !visible.trim().is_empty()
                && visible.encode_utf16().count() <= 4096
        }));
    }
}
