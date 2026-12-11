use serde_json::{Value, json};
use soulsteads_messaging::tools::OutputPresenter;

fn options() -> Value {
    json!({"showOutputFor":["bash"]})
}

fn completed(id: &str, output: &str) -> Value {
    json!({
        "sessionUpdate":"tool_call_update",
        "toolCallId":id,
        "title":"bash",
        "status":"completed",
        "rawOutput":{"output":output}
    })
}

fn live(id: &str, output: &str) -> Value {
    json!({
        "sessionUpdate":"tool_call_update",
        "toolCallId":id,
        "title":"bash",
        "status":"in_progress",
        "rawOutput":{"output":output}
    })
}

#[test]
fn selected_outputs_with_shared_prefix_are_deduplicated_only_within_a_call() {
    let prefix = "Inventory ".repeat(10);
    let first = format!("{prefix}A: 3 records require review");
    let second = format!("{prefix}B: 8 records require review");

    for platform in ["telegram", "matrix", "discord", "slack", "mattermost"] {
        let mut presenter = OutputPresenter::new(options(), platform);
        let first_event = presenter.update(&completed("inventory-1", &first));
        let second_event = presenter.update(&completed("inventory-2", &second));
        assert!(first_event.is_some(), "{platform}: first output");
        assert!(
            second_event.is_some(),
            "{platform}: distinct call output suppressed"
        );
        assert!(
            presenter
                .update(&completed("inventory-2", &second))
                .is_none(),
            "{platform}: repeated output for same call should be suppressed"
        );
    }
}

#[test]
fn live_output_deltas_keep_call_identity_and_suppress_replayed_cumulative_updates() {
    for platform in ["telegram", "matrix", "discord", "slack", "mattermost"] {
        let mut presenter = OutputPresenter::new(options(), platform);
        let one = live("inventory-1", "Inventory ".repeat(10).as_str());
        let two = live("inventory-2", "Inventory ".repeat(10).as_str());
        assert!(presenter.update(&one).is_some(), "{platform}: first delta");
        assert!(
            presenter.update(&one).is_none(),
            "{platform}: replayed delta"
        );
        assert!(
            presenter.update(&two).is_some(),
            "{platform}: other call delta"
        );
        let continuation = live("inventory-1", &("Inventory ".repeat(10) + "tail"));
        let event = presenter
            .update(&continuation)
            .expect("new cumulative suffix");
        assert_eq!(event["text"], "tail", "{platform}");
    }
}

#[test]
fn telegram_tool_preview_truncation_never_splits_a_unicode_scalar() {
    let mut presenter = OutputPresenter::new(options(), "telegram");
    let fits = format!("{}😀", "x".repeat(1998));
    assert_eq!(
        presenter.update(&completed("fits", &fits)).unwrap()["text"],
        fits
    );

    let aligned = format!("{}😀tail", "x".repeat(1998));
    let aligned_event = presenter.update(&completed("aligned", &aligned)).unwrap();
    assert_eq!(
        aligned_event["text"],
        format!("{}😀\n... (truncated)", "x".repeat(1998))
    );

    let crosses = format!("{}😀tail", "x".repeat(1999));
    let crossing_event = presenter.update(&completed("crosses", &crosses)).unwrap();
    assert_eq!(
        crossing_event["text"],
        format!("{}\n... (truncated)", "x".repeat(1999))
    );
    assert!(
        !crossing_event["text"]
            .as_str()
            .unwrap()
            .contains('\u{fffd}')
    );
}
