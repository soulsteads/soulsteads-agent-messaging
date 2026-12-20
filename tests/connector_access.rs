use serde_json::json;
use soulsteads_messaging::config::{defaults, validate_connector_access};
use std::collections::BTreeMap;

#[test]
fn enabled_remote_connectors_require_explicit_access() {
    for platform in [
        "matrix",
        "mattermost",
        "telegram",
        "slack",
        "discord",
        "whatsapp",
    ] {
        let mut config = defaults();
        config[platform]["enabled"] = json!(true);
        assert!(validate_connector_access(&config, &BTreeMap::new()).is_err());
        config[platform]["allowAllUsers"] = json!("true");
        assert!(validate_connector_access(&config, &BTreeMap::new()).is_err());
        config[platform]["allowedUsers"] = json!(["operator"]);
        assert!(validate_connector_access(&config, &BTreeMap::new()).is_ok());
        config[platform]["allowedUsers"] = json!([]);
        let environment = BTreeMap::from([(
            format!("{}_ALLOWED_USERS", platform.to_uppercase()),
            "operator".into(),
        )]);
        assert!(validate_connector_access(&config, &environment).is_ok());
        config[platform]["allowAllUsers"] = json!(true);
        assert!(validate_connector_access(&config, &BTreeMap::new()).is_ok());
    }
    assert!(validate_connector_access(&defaults(), &BTreeMap::new()).is_ok());
}

#[test]
fn embedded_bridge_enforces_the_same_access_boundary() {
    let mut config = defaults();
    config["matrix"]["enabled"] = json!(true);
    assert!(
        soulsteads_messaging::runtime::Bridge::new(
            config.clone(),
            BTreeMap::new(),
            std::path::PathBuf::from("unused")
        )
        .is_err()
    );
    config["matrix"]["allowedUsers"] = json!(["@operator:example.org"]);
    assert!(
        soulsteads_messaging::runtime::Bridge::new(
            config,
            BTreeMap::new(),
            std::path::PathBuf::from("unused")
        )
        .is_ok()
    );
}

#[test]
fn validates_conversation_policy_without_echoing_invalid_values() {
    let mut config = defaults();
    config["discord"]["enabled"] = json!(true);
    config["discord"]["allowedUsers"] = json!(["operator"]);
    for invalid in [
        json!(null),
        json!("123"),
        json!([123]),
        json!(["123", "not-an-id"]),
        json!(["0"]),
        json!(["0123"]),
        json!([" 123"]),
        json!(["+123"]),
        json!(["18446744073709551616"]),
    ] {
        config["discord"]["allowedChannels"] = invalid;
        assert_eq!(
            validate_connector_access(&config, &BTreeMap::new())
                .unwrap_err()
                .to_string(),
            "discord.allowedChannels must be an array of Discord channel ID strings"
        );
    }
    for valid in [json!([]), json!(["123", "18446744073709551615"])] {
        config["discord"]["allowedChannels"] = valid;
        assert!(validate_connector_access(&config, &BTreeMap::new()).is_ok());
    }

    config["slack"]["enabled"] = json!(true);
    config["slack"]["allowedUsers"] = json!(["operator"]);
    for invalid in [json!("false"), json!(null), json!(0)] {
        config["slack"]["allowDirectMessages"] = invalid;
        assert_eq!(
            validate_connector_access(&config, &BTreeMap::new())
                .unwrap_err()
                .to_string(),
            "slack.allowDirectMessages must be a boolean"
        );
    }
    for valid in [json!(false), json!(true)] {
        config["slack"]["allowDirectMessages"] = valid;
        assert!(validate_connector_access(&config, &BTreeMap::new()).is_ok());
    }
}
