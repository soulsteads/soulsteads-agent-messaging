use axum::response::Html;
use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, html};
use reqwest::Url;
use std::sync::LazyLock;

// Keep recovery instructions with the exact source that implements them.
// No release tag, Git checkout, or network connection is needed to serve Help.
const GUIDE: &str = include_str!("../../docs/PRIVATE-WORKSPACE.md");
const GITHUB_DOCS: &str =
    "https://github.com/soulsteads/soulsteads-agent-messaging/blob/main/docs/";
static HELP: LazyLock<String> = LazyLock::new(render_guide);

pub(super) async fn page() -> Html<&'static str> {
    Html(HELP.as_str())
}

fn render_guide() -> String {
    let source = GUIDE
        .replace(
            "## Browser sign-in\n",
            "## Browser sign-in {#browser-sign-in}\n",
        )
        .replace(
            "## Link a Hermes profile through Agent Home\n",
            "## Link a Hermes profile through Agent Home {#link-home-profile}\n",
        )
        .replace(
            "### Recover a saved Codex thread\n",
            "### Recover a saved Codex thread {#recover-home-thread}\n",
        );
    let github = Url::parse(GITHUB_DOCS).expect("static GitHub docs URL");
    let events =
        Parser::new_ext(&source, Options::ENABLE_HEADING_ATTRIBUTES).map(|event| match event {
            // Markdown is bundled, not user input. Still keep the help document free
            // from raw HTML and restrict external links to HTTPS.
            Event::Html(text) | Event::InlineHtml(text) => Event::Text(text),
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            }) => {
                let dest_url = if dest_url.starts_with('#') {
                    dest_url
                } else {
                    github
                        .join(&dest_url)
                        .ok()
                        .filter(|url| url.scheme() == "https")
                        .map_or_else(|| CowStr::from("#"), |url| CowStr::from(url.to_string()))
                };
                Event::Start(Tag::Link {
                    link_type,
                    dest_url,
                    title,
                    id,
                })
            }
            event => event,
        });
    let mut output = String::from(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Workspace help · Agent Messaging · Soulsteads</title><link rel="icon" type="image/svg+xml" href="/favicon.svg"><link rel="stylesheet" href="/workspace.css">
</head><body><main class="workspace-help">
<p class="suite-label">Soulsteads · Agent Messaging</p>
<p class="help-intro">This guide is bundled with the running Workspace. Links to other guides and examples open GitHub.</p>
"#,
    );
    html::push_html(&mut output, events);
    output.push_str("</main></body></html>");
    output
}
