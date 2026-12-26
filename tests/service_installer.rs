use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};

fn temporary_directory(label: &str) -> tempfile::TempDir {
    tempfile::Builder::new().prefix(label).tempdir().unwrap()
}

fn messaging(command: &[&str], cwd: &Path, home: &Path, xdg_config_home: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_soulsteads-messaging"))
        .args(command)
        .current_dir(cwd)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", xdg_config_home)
        .output()
        .unwrap()
}

fn output_text(output: &Output) -> String {
    format!(
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn unit_path(home: &Path, xdg_config_home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        return home.join(
            "Library/Application Support/Soulsteads Messaging/org.soulsteads.messaging.plist",
        );
    }
    xdg_config_home
        .join("systemd")
        .join("user")
        .join("soulsteads-messaging.service")
}

#[test]
fn user_dry_run_previews_explicit_gateway_unit_without_writing() {
    let temporary = temporary_directory("service-preview-");
    let work = temporary.path().join("working directory");
    let home = temporary.path().join("home");
    let xdg_config_home = temporary.path().join("xdg-config");
    fs::create_dir_all(&work).unwrap();
    fs::write(work.join("bridge config.json"), "{}").unwrap();
    let output = messaging(
        &[
            "service",
            "install",
            "--user",
            "--dry-run",
            "--config",
            "bridge config.json",
        ],
        &work,
        &home,
        &xdg_config_home,
    );

    assert!(output.status.success(), "{}", output_text(&output));
    assert!(!xdg_config_home.exists());
    assert!(!home.exists());
    let rendered = String::from_utf8(output.stdout).unwrap();
    if cfg!(target_os = "macos") {
        let work = work.canonicalize().unwrap();
        assert!(
            rendered.contains(&format!(
                "<key>WorkingDirectory</key><string>{}</string>",
                work.display()
            )),
            "{rendered}"
        );
        assert!(
            rendered.contains("<key>ProgramArguments</key>"),
            "{rendered}"
        );
    } else {
        assert!(
            rendered.contains(&format!("WorkingDirectory={}\n", work.display())),
            "{rendered}"
        );
        assert!(rendered.contains("ExecStart=\""), "{rendered}");
    }
    assert!(rendered.contains("--serve"), "{rendered}");
    assert!(rendered.contains("--config"), "{rendered}");
    assert!(rendered.contains("bridge config.json"), "{rendered}");
    assert!(!rendered.contains("EnvironmentFile="), "{rendered}");
    assert!(!rendered.contains("enable"), "{rendered}");
}

#[test]
fn user_install_creates_private_unit_once_and_refuses_conflicts() {
    let temporary = temporary_directory("service-user-install-");
    let work = temporary.path().join("work");
    let home = temporary.path().join("home");
    let xdg_config_home = temporary.path().join("xdg-config");
    fs::create_dir_all(&work).unwrap();
    fs::write(work.join("bridge.json"), "{}").unwrap();
    let first = messaging(
        &["service", "install", "--user", "--config", "bridge.json"],
        &work,
        &home,
        &xdg_config_home,
    );

    assert!(first.status.success(), "{}", output_text(&first));
    if cfg!(target_os = "macos") {
        assert!(
            !home.join("Library/LaunchAgents").exists(),
            "install must not register an automatic login job"
        );
    }
    let unit = unit_path(&home, &xdg_config_home);
    let installed = fs::read_to_string(&unit).unwrap();
    if cfg!(target_os = "macos") {
        assert!(
            installed.contains("<key>WorkingDirectory</key>"),
            "{installed}"
        );
        let lint = Command::new("/usr/bin/plutil")
            .arg("-lint")
            .arg(&unit)
            .output()
            .unwrap();
        assert!(lint.status.success(), "{}", output_text(&lint));
    } else {
        assert!(installed.contains("WorkingDirectory="), "{installed}");
        assert!(installed.contains("ExecStart="), "{installed}");
    }
    assert!(installed.contains("--serve"), "{installed}");
    assert!(!installed.contains("EnvironmentFile="), "{installed}");
    assert_eq!(fs::metadata(&unit).unwrap().permissions().mode() & 0o077, 0);

    let second = messaging(
        &["service", "install", "--user", "--config", "bridge.json"],
        &work,
        &home,
        &xdg_config_home,
    );
    assert!(!second.status.success());
    assert_eq!(fs::read_to_string(&unit).unwrap(), installed);
}

#[test]
fn service_preview_without_config_names_the_required_flag() {
    let temporary = temporary_directory("service-config-required-");
    let work = temporary.path();
    let home = work.join("home");
    let xdg_config_home = work.join("xdg-config");
    let output = messaging(
        &["service", "install", "--user", "--dry-run"],
        work,
        &home,
        &xdg_config_home,
    );
    assert!(!output.status.success(), "{}", output_text(&output));
    assert!(output.stdout.is_empty(), "{}", output_text(&output));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("service install requires --config PATH"),
        "{stderr}"
    );
    assert!(!stderr.contains("Chat bridge failed"), "{stderr}");
    assert!(!home.exists());
    assert!(!xdg_config_home.exists());
}

#[test]
fn service_install_help_explains_required_options() {
    let temporary = temporary_directory("service-install-help-");
    let work = temporary.path();
    let output = messaging(
        &["service", "install", "--help"],
        work,
        &work.join("home"),
        &work.join("xdg-config"),
    );
    assert!(output.status.success(), "{}", output_text(&output));
    let help = String::from_utf8(output.stdout).unwrap();
    assert!(help.contains("--config PATH is required"), "{help}");
    assert!(help.contains("--system requires --run-as USER"), "{help}");
}

#[test]
fn system_preview_requires_an_explicit_non_root_identity_without_writing() {
    let temporary = temporary_directory("service-system-preview-");
    let work = temporary.path().join("work");
    let home = temporary.path().join("home");
    let xdg_config_home = temporary.path().join("xdg-config");
    fs::create_dir_all(&work).unwrap();
    fs::write(work.join("bridge.json"), "{}").unwrap();

    let missing_identity = messaging(
        &[
            "service",
            "install",
            "--system",
            "--dry-run",
            "--config",
            "bridge.json",
        ],
        &work,
        &home,
        &xdg_config_home,
    );
    assert!(
        !missing_identity.status.success(),
        "{}",
        output_text(&missing_identity)
    );
    assert!(
        missing_identity.stdout.is_empty(),
        "{}",
        output_text(&missing_identity)
    );
    let stderr = String::from_utf8(missing_identity.stderr).unwrap();
    assert!(
        stderr.contains("--system requires --run-as USER"),
        "{stderr}"
    );
    assert!(!stderr.contains("Chat bridge failed"), "{stderr}");
    assert!(!home.exists());
    assert!(!xdg_config_home.exists());

    let root_identity = messaging(
        &[
            "service",
            "install",
            "--system",
            "--run-as",
            "root",
            "--dry-run",
            "--config",
            "bridge.json",
        ],
        &work,
        &home,
        &xdg_config_home,
    );
    assert!(!root_identity.status.success());
    assert!(!xdg_config_home.exists());

    let preview = messaging(
        &[
            "service",
            "install",
            "--system",
            "--run-as",
            "service-user",
            "--dry-run",
            "--config",
            "bridge.json",
        ],
        &work,
        &home,
        &xdg_config_home,
    );
    assert!(preview.status.success(), "{}", output_text(&preview));
    let rendered = String::from_utf8(preview.stdout).unwrap();
    let user = if cfg!(target_os = "macos") {
        "<key>UserName</key><string>service-user</string>"
    } else {
        "User=service-user"
    };
    assert!(rendered.contains(user), "{rendered}");
    assert!(!xdg_config_home.exists());
}

#[test]
fn service_install_rejects_a_missing_config_file() {
    let temporary = temporary_directory("service-config-missing-");
    let work = temporary.path();
    let output = messaging(
        &[
            "service",
            "install",
            "--user",
            "--dry-run",
            "--config",
            "does-not-exist.json",
        ],
        work,
        &work.join("home"),
        &work.join("xdg-config"),
    );
    assert!(!output.status.success(), "{}", output_text(&output));
    assert!(output.stdout.is_empty(), "{}", output_text(&output));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("does not exist"), "{stderr}");
    assert!(stderr.contains("does-not-exist.json"), "{stderr}");
    assert!(!stderr.contains("Chat bridge failed"), "{stderr}");
}
