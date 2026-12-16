//! Assertions shared by the HTTP/WebSocket replays and the native Matrix SDK fixture.
pub const SCRIPT: &str = include_str!("../fixtures/threaded_reply.json");
pub const FINAL_MARKER: &str = "Threaded fixture result";
pub const TOOL: &str = "fixture.lookup";
pub const COMMAND: &str = "cargo test --locked";
pub const LINK: &str = "https://example.invalid/guide";
pub const CODE: &str = "let answer = 42;";

pub fn assert_activity(platform: &str, activity: &str) {
    assert_eq!(activity.matches(TOOL).count(), 1, "{platform}: {activity}");
    assert!(
        activity.contains(&format!("{TOOL} (2x) — completed")),
        "{platform}: {activity}"
    );
    assert_eq!(
        activity.matches(COMMAND).count(),
        1,
        "{platform}: {activity}"
    );
    assert!(
        activity.contains("terminal · completed"),
        "{platform}: {activity}"
    );
}

pub fn assert_no_output(platform: &str, wire: &str) {
    for marker in ["fixture stdout marker", "fixture stderr marker"] {
        assert!(
            !wire.contains(marker),
            "{platform} displayed {marker}: {wire}"
        );
    }
}

pub fn assert_html_reply(html: &str) {
    assert!(
        html.contains(&format!(r#"<a href="{LINK}">Runbook</a>"#)),
        "{html}"
    );
    assert!(html.contains("<pre><code") && html.contains(CODE), "{html}");
}
