#![cfg(unix)]

use std::process::Command;

#[test]
fn container_cutover_preflight_reports_only_missing_names() {
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/scripts/check-container-cutover.sh"
    );
    let providers = ["telegram", "slack", "discord", "matrix", "mattermost"];
    let run = |app_token: Option<&str>| {
        let mut command = Command::new("sh");
        command
            .arg("-x")
            .arg(script)
            .args(providers)
            .env_clear()
            .envs([
                ("TELEGRAM_BOT_TOKEN", "canary-telegram"),
                ("SLACK_BOT_TOKEN", "canary-slack"),
                ("DISCORD_BOT_TOKEN", "canary-discord"),
                ("MATRIX_ACCESS_TOKEN", "canary-matrix"),
                ("MATTERMOST_TOKEN", "canary-mattermost"),
            ]);
        if let Some(app_token) = app_token {
            command.env("SLACK_APP_TOKEN", app_token);
        }
        command.output().unwrap()
    };
    for missing in [None, Some("  ")] {
        let result = run(missing);
        assert_eq!(result.status.code(), Some(1));
        let stderr = String::from_utf8(result.stderr).unwrap();
        assert!(stderr.contains("slack: missing environment variable SLACK_APP_TOKEN"));
        assert!(!stderr.contains("canary-"));
        assert!(result.stdout.is_empty());
    }
    let result = run(Some("canary-app"));
    assert!(result.status.success());
    assert!(String::from_utf8_lossy(&result.stdout).contains("credentials were not authenticated"));
    assert!(!String::from_utf8_lossy(&result.stdout).contains("canary-"));
    assert!(!String::from_utf8_lossy(&result.stderr).contains("canary-"));

    let result = Command::new("sh")
        .arg(script)
        .arg("canary-untrusted")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(2));
    assert!(!String::from_utf8_lossy(&result.stderr).contains("canary-"));
}
