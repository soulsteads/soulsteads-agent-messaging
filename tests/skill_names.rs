use serde_json::{Value, json};
use soulsteads_messaging::tools::{Presenter, TurnPresenter, hermes, matrix_notice};

#[test]
fn matrix_rich_notices_distinguish_native_skill_activation_from_reads() {
    for (name, title, kind, input, hidden, visible) in [
        (
            "skill_activate",
            "Load instructions",
            "read",
            json!({"name":"review"}),
            "📚 Loading skill",
            "📚 Loading skill review",
        ),
        (
            "skill_read",
            "Read skill resource",
            "read",
            json!({"name":"review","path":"references/notes.md"}),
            "📖 Reading notes.md",
            "📖 Reading notes.md",
        ),
        (
            "read_file",
            "skill_activate",
            "read",
            json!({"path":"docs/SKILL.md"}),
            "📖 Reading SKILL.md",
            "📖 Reading SKILL.md",
        ),
        (
            "search_files",
            "search_files for example",
            "search",
            json!({"pattern":"example"}),
            "🔎 Searching files",
            "🔎 Searching files for example",
        ),
    ] {
        for (show, expected) in [(false, hidden), (true, visible)] {
            let mut tools = TurnPresenter::new(
                json!({"mode":"hermes","showArguments":show}),
                "matrix",
                Value::Null,
            );
            let initial = tools.update(&json!({"sessionUpdate":"tool_call","toolCallId":"a","name":name,"title":title,"kind":kind,"status":"pending","rawInput":input}));
            assert_eq!(initial.len(), 1, "{name}");
            let text = initial[0]["message"].as_str().unwrap();
            assert_eq!(
                matrix_notice(text, true)["formatted_body"],
                expected,
                "{name}"
            );
            assert!(tools.update(&json!({"sessionUpdate":"tool_call_update","toolCallId":"a","status":"completed"})).is_empty(), "{name}");
        }
    }

    let mut tools = TurnPresenter::new(
        json!({"mode":"events","showArguments":false}),
        "matrix",
        Value::Null,
    );
    let plain = tools.update(&json!({"sessionUpdate":"tool_call","toolCallId":"a","name":"skill_activate","title":"Load instructions","kind":"read","status":"completed","rawInput":{"name":"review"}}));
    assert_eq!(plain[0]["message"], "📚 Loading skill");
}

#[test]
fn same_tool_actions_across_harnesses_and_surfaces() {
    for (name, title, kind, icon, label) in [
        (
            "skill_activate",
            "Load instructions",
            "read",
            "📚",
            "Loading skill",
        ),
        ("", "skill", "read", "📚", "Loading skill"),
        ("", "skill_view", "read", "📚", "Loading skill"),
        ("skill_read", "skill", "read", "📖", "Reading"),
        ("read_file", "Open file", "read", "📖", "Reading"),
        ("", "Read", "read", "📖", "Reading"),
        (
            "search_files",
            "search_files for private-needle",
            "search",
            "🔎",
            "Searching files",
        ),
        ("", "grep", "search", "🔎", "Searching files"),
        ("", "web_fetch", "search", "🌐", "Searching the web"),
    ] {
        for platform in [
            "matrix",
            "telegram",
            "slack",
            "discord",
            "mattermost",
            "whatsapp",
            "web",
            "workspace",
        ] {
            for mode in ["events", "hermes", "status", "trace"] {
                let mut tools = TurnPresenter::new(
                    json!({"mode":mode,"showArguments":false}),
                    platform,
                    Value::Null,
                );
                let initial = tools.update(&json!({"sessionUpdate":"tool_call","toolCallId":"a","name":name,"title":title,"kind":kind,"status":"running","rawInput":{"query":"private-needle","name":"private-needle"}}));
                let message = initial[0]["message"].as_str().unwrap();
                assert!(
                    message.contains(&format!("{icon} {label}")),
                    "{platform}/{mode}/{title}: {message}"
                );
                assert!(
                    !message.contains("private-needle"),
                    "{platform}/{mode}/{title}: {message}"
                );
                if matches!(platform, "telegram" | "workspace") {
                    let p = &initial[0]["toolPresentation"];
                    let call = if mode == "events" {
                        p
                    } else {
                        &p["entries"][0]
                    };
                    assert_eq!(call["icon"], icon);
                    assert_eq!(call["label"], label);
                    assert!(call["arguments"].is_null());
                    let update = tools.update(&json!({"sessionUpdate":"tool_call_update","toolCallId":"a","status":"completed"}));
                    let p = &update[0]["toolPresentation"];
                    let call = if mode == "events" {
                        p
                    } else {
                        &p["entries"][0]
                    };
                    assert_eq!(call["label"], label);
                    assert_eq!(call["status"], "completed");
                }
            }
        }
    }
}

#[test]
fn skill_names_support_opencode_id_and_legacy_name() {
    for (tool, input) in [
        ("skill", json!({"id":"forge"})),
        ("skill", json!({"name":"forge"})),
        ("skill_view", json!({"name":"forge"})),
    ] {
        let entry = json!({"tool":tool,"details":input,"status":"running"});
        assert_eq!(hermes(&entry, true), "📚 Loading skill forge");
        assert_eq!(hermes(&entry, false), "📚 Loading skill");
    }
}

#[test]
fn skill_name_arriving_after_pending_updates_existing_matrix_notice() {
    for input in [
        json!({"id":"forge"}),
        Value::String(r#"{"id":"forge"}"#.into()),
    ] {
        let mut presenter = Presenter::new(json!({"mode":"hermes","showArguments":true}));
        let initial = presenter.update(&json!({"sessionUpdate":"tool_call","toolCallId":"s1","title":"skill","status":"pending"}));
        assert_eq!(initial[0]["message"], "📚 Loading skill");
        let updates = presenter.update(&json!({"sessionUpdate":"tool_call_update","toolCallId":"s1","status":"in_progress","rawInput":input}));
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0]["message"], "📚 Loading skill forge");
        assert_eq!(updates[0]["activityId"], initial[0]["activityId"]);
        assert_eq!(
            matrix_notice(updates[0]["message"].as_str().unwrap(), true)["formatted_body"],
            "📚 Loading skill forge"
        );
        assert!(presenter.update(&json!({"sessionUpdate":"tool_call_update","toolCallId":"s1","status":"completed"})).is_empty());
    }
}

#[test]
fn skill_names_remain_bounded_escaped_and_ignore_non_string_ids() {
    let entry = json!({"tool":"skill","details":{"id":"<skill>&name"},"status":"running"});
    assert_eq!(
        matrix_notice(&hermes(&entry, true), true)["formatted_body"],
        "📚 Loading skill &lt;skill&gt;&amp;name"
    );
    for id in [
        json!(null),
        json!(42),
        json!({"name":"do-not-render"}),
        json!(" "),
    ] {
        assert_eq!(
            hermes(&json!({"tool":"skill","details":{"id":id}}), true),
            "📚 Loading skill"
        );
    }
    let message = hermes(
        &json!({"tool":"skill","details":{"id":"x".repeat(400)}}),
        true,
    );
    assert_eq!(
        message.encode_utf16().count(),
        "📚 Loading skill ".encode_utf16().count() + 180
    );
    assert_eq!(
        hermes(
            &json!({"tool":"skill","details":{"name":"legacy","id":"new"}}),
            true
        ),
        "📚 Loading skill legacy"
    );
}
