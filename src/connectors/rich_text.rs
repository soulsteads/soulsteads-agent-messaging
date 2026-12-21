//! A small, safe CommonMark subset for outbound chat replies.
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use std::fmt::Write;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Dialect {
    Telegram,
    Slack,
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn safe_url(raw: &str) -> Option<String> {
    let u = url::Url::parse(raw).ok()?;
    if !matches!(u.scheme(), "http" | "https")
        || u.host_str().is_none()
        || !u.username().is_empty()
        || u.password().is_some()
    {
        return None;
    }
    Some(escape(u.as_str()).replace('"', "%22").replace('|', "%7C"))
}

#[cfg(test)]
#[test]
fn telegram_table_preserves_inline_markup_in_wrapping_rows() {
    let source = "| PR | Title | Status |\n|---|---|---|\n| [#103](https://example.com/103) | Store `SQLite` & notes | Open |";
    assert_eq!(
        render(source, Dialect::Telegram).as_deref(),
        Some(
            "<b>PR · Title · Status</b>\n• <a href=\"https://example.com/103\">#103</a> · Store <code>SQLite</code> &amp; notes · Open"
        )
    );
    let fenced = format!("```\n{source}\n```");
    let rendered = render(&fenced, Dialect::Telegram).unwrap();
    assert!(rendered.contains("|---|---|---|"));
    assert!(!rendered.contains("• "));
    assert!(
        render(source, Dialect::Slack)
            .unwrap()
            .contains("|---|---|---|")
    );
}

pub(crate) fn render(source: &str, dialect: Dialect) -> Option<String> {
    let html = dialect == Dialect::Telegram;
    let mut out = String::new();
    let mut changed = false;
    let mut code_block = false;
    let mut link = false;
    let mut list: Vec<Option<u64>> = Vec::new();
    let mut quote_depth = 0;
    let mut quote_start = 0;
    let mut options = Options::ENABLE_STRIKETHROUGH;
    if html {
        options.insert(Options::ENABLE_TABLES);
    }
    let mut table_cell = 0;
    for event in Parser::new_ext(source, options) {
        match event {
            Event::Start(Tag::Table(_)) => changed = true,
            Event::Start(Tag::TableHead) => {
                table_cell = 0;
                out.push_str("<b>");
            }
            Event::End(TagEnd::TableHead) => out.push_str("</b>\n"),
            Event::Start(Tag::TableRow) => {
                table_cell = 0;
                out.push_str("• ");
            }
            Event::Start(Tag::TableCell) => {
                if table_cell > 0 {
                    out.push_str(" · ");
                }
                table_cell += 1;
            }
            Event::End(TagEnd::TableRow | TagEnd::Table) => out.push('\n'),
            Event::Start(Tag::Strong | Tag::Heading { .. }) => {
                changed = true;
                out.push_str(if html { "<b>" } else { "*" });
            }
            Event::End(TagEnd::Strong) => out.push_str(if html { "</b>" } else { "*" }),
            Event::End(TagEnd::Heading(_)) => {
                out.push_str(if html { "</b>\n\n" } else { "*\n\n" });
            }
            // Telegram has a blockquote tag; don't rewrite Slack's rendered
            // lines with quote markers that would become literal inside fences.
            Event::Start(Tag::BlockQuote(_)) if html => {
                changed = true;
                if quote_depth == 0 {
                    if !out.is_empty() && !out.ends_with('\n') {
                        out.push('\n');
                    }
                    out.push_str("<blockquote>");
                    quote_start = out.len();
                }
                quote_depth += 1;
            }
            Event::End(TagEnd::BlockQuote(_)) if html => {
                quote_depth -= 1;
                if quote_depth == 0 {
                    let end = quote_start + out[quote_start..].trim_end_matches('\n').len();
                    out.truncate(end);
                    out.push_str("</blockquote>\n\n");
                }
            }
            Event::Start(Tag::Emphasis) => {
                changed = true;
                out.push_str(if html { "<i>" } else { "_" });
            }
            Event::End(TagEnd::Emphasis) => out.push_str(if html { "</i>" } else { "_" }),
            Event::Start(Tag::Strikethrough) => {
                changed = true;
                out.push_str(if html { "<s>" } else { "~" });
            }
            Event::End(TagEnd::Strikethrough) => out.push_str(if html { "</s>" } else { "~" }),
            Event::Code(text) => {
                changed = true;
                if html {
                    let _ = write!(out, "<code>{}</code>", escape(&text));
                } else {
                    let _ = write!(out, "`{}`", escape(&text).replace('`', "′"));
                }
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                changed = true;
                code_block = true;
                if html {
                    let language = match &kind {
                        CodeBlockKind::Fenced(info) => info.split_ascii_whitespace().next(),
                        CodeBlockKind::Indented => None,
                    };
                    // Only pass a short language token to Telegram, never the
                    // rest of the fence info string or HTML attribute syntax.
                    if let Some(language) = language.filter(|language| {
                        language.len() <= 64
                            && language.bytes().all(|b| {
                                b.is_ascii_alphanumeric()
                                    || matches!(b, b'_' | b'-' | b'+' | b'#' | b'.')
                            })
                    }) {
                        let _ = write!(out, "<pre><code class=\"language-{language}\">");
                    } else {
                        out.push_str("<pre><code>");
                    }
                } else {
                    out.push_str("```\n");
                }
            }
            Event::End(TagEnd::CodeBlock) => {
                code_block = false;
                out.push_str(if html {
                    "</code></pre>\n\n"
                } else {
                    "\n```\n\n"
                });
            }
            Event::Start(Tag::Link { dest_url, .. }) => {
                if let Some(url) = safe_url(&dest_url) {
                    changed = true;
                    link = true;
                    if html {
                        let _ = write!(out, "<a href=\"{url}\">");
                    } else {
                        let _ = write!(out, "<{url}|");
                    }
                } else {
                    changed = true;
                }
            }
            Event::End(TagEnd::Link) => {
                if link {
                    out.push_str(if html { "</a>" } else { ">" });
                    link = false;
                }
            }
            Event::Start(Tag::List(number)) => list.push(number),
            Event::End(TagEnd::List(_)) => {
                list.pop();
                out.push('\n');
            }
            Event::Start(Tag::Item) => {
                if let Some(Some(n)) = list.last_mut() {
                    let _ = write!(out, "{n}. ");
                    *n = n.saturating_add(1);
                } else {
                    out.push_str("• ");
                }
            }
            Event::End(TagEnd::Item) => {
                if !out.ends_with('\n') {
                    out.push('\n');
                }
            }
            Event::End(TagEnd::Paragraph) => out.push_str("\n\n"),
            Event::SoftBreak | Event::HardBreak => out.push('\n'),
            Event::Rule => out.push_str("\n───\n"),
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => {
                let text = escape(&text);
                if !html && code_block {
                    out.push_str(&text.replace("```", "``\u{200b}`"));
                } else if !html && link {
                    out.push_str(&text.replace('|', "｜"));
                } else {
                    out.push_str(&text);
                }
            }
            _ => {}
        }
    }
    let out = out.trim().to_owned();
    (changed && !out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slack_fenced_code_inside_a_markdown_quote_stays_literal() {
        let source =
            "> Example:\n>\n> ```rust\n>     let n = 1;\n>\n>     let m = 2;\n> ```\n\nFooter";
        assert_eq!(
            render(source, Dialect::Slack).as_deref(),
            Some("Example:\n\n```\n    let n = 1;\n\n    let m = 2;\n\n```\n\nFooter")
        );
    }

    #[test]
    fn same_reply_uses_native_markup_and_blocks_raw_html() {
        let s = "**Ready** & `status` [PR](https://example.org/pr?a=1&b=2) <b>literal</b>";
        let t = render(s, Dialect::Telegram).unwrap();
        assert!(t.contains("<b>Ready</b> &amp; <code>status</code>"));
        assert!(t.contains("href=\"https://example.org/pr?a=1&amp;b=2\""));
        assert!(t.contains("&lt;b&gt;literal&lt;/b&gt;"));
        let s = render(s, Dialect::Slack).unwrap();
        assert!(s.contains("*Ready* &amp; `status`"));
        assert!(s.contains("<https://example.org/pr?a=1&amp;b=2|PR>"));
    }

    #[test]
    fn unsafe_links_dont_become_clickable_and_plain_text_is_unchanged() {
        for d in [Dialect::Slack, Dialect::Telegram] {
            assert_eq!(
                render("[bad](javascript:alert%281%29)", d).as_deref(),
                Some("bad")
            );
            assert_eq!(render("hello 👋", d), None);
        }
    }
}
