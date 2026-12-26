use crate::{
    backend::Transport,
    home_link::WorkspaceHomeLink,
    runtime::{Bridge, WorkspaceBinding},
};
use serde_json::{Value, json};
use std::{collections::HashSet, path::Path};
use uuid::Uuid;

/// Advertisements are display data, not authority to run a command. Publish
/// only bounded, non-conflicting composer tokens and labels.
pub(super) fn command_catalog(commands: &[Value]) -> Vec<Value> {
    fn label(value: &Value, limit: usize) -> String {
        value
            .as_str()
            .unwrap_or("")
            .chars()
            .take(limit)
            .filter(|c| {
                !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            })
            .collect::<String>()
            .trim()
            .to_owned()
    }
    let mut names = HashSet::new();
    commands
        .iter()
        .take(512)
        .filter_map(|command| {
            let name = command["name"].as_str()?;
            if name.len() > 128
                || !name
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric)
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
            {
                return None;
            }
            let name = format!("/{name}");
            if super::workspace_control_prompt(&name) || !names.insert(name.to_ascii_lowercase()) {
                return None;
            }
            Some(
                json!({"name":name, "description":label(&command["description"], 160),
                "hint":label(&command["input"]["hint"], 80)}),
            )
        })
        .take(96)
        .collect()
}

#[test]
fn native_command_catalog_projects_only_bounded_composer_fields() {
    let commands = [
        json!({"name":"SKILL:example", "description":"ö".repeat(170),
            "input":{"hint":"  text\u{202e}  ","arguments":"not for display"},"path":"not for display"}),
        json!({"name":"skill:example","description":"duplicate"}),
        json!({"name":"MoDeL"}),
        json!({"name":"path/file"}),
        json!({"name":"a".repeat(129)}),
        json!({"name":"not a token"}),
        json!({"name":"/status"}),
    ];
    assert_eq!(
        command_catalog(&commands),
        [json!({"name":"/SKILL:example",
        "description":"ö".repeat(160),"hint":"text"})]
    );
    let many = (0..513)
        .map(|i| json!({"name":format!("cmd-{i}")}))
        .collect::<Vec<_>>();
    assert_eq!(command_catalog(&many).len(), 96);
    let mut beyond_scan = vec![json!({"name":"status"}); 512];
    beyond_scan.push(json!({"name":"late"}));
    assert!(command_catalog(&beyond_scan).is_empty());
}

pub(super) fn view(
    bridge: &Bridge,
    id: Option<Uuid>,
    home_link: Option<&WorkspaceHomeLink>,
    approved_backend: Option<&str>,
) -> Value {
    let Ok(execution) = bridge.workspace_execution(id, home_link, approved_backend) else {
        return Value::Null;
    };
    let home = execution.configured_home.as_deref();
    let workspace = home.and_then(folder_name);
    let head = match execution.binding {
        WorkspaceBinding::None | WorkspaceBinding::Saved => home
            .filter(|_| workspace.is_some())
            .and_then(repository_head),
        WorkspaceBinding::Unverified => None,
    };
    let (repository, branch, detached) = match head {
        Some(Head::Named(branch)) => (workspace, Some(branch), false),
        Some(Head::Detached) => (workspace, None, true),
        None => (None, None, false),
    };
    let mut view = json!({
        "backend": execution.backend,
        "transport": match execution.transport {
            Transport::Acp => "ACP (stdio)",
            Transport::OpenCodeNative => "OpenCode native",
        },
        "binding": match execution.binding {
            WorkspaceBinding::None => "none",
            WorkspaceBinding::Saved => "saved",
            WorkspaceBinding::Unverified => "unverified",
        },
        "workspaceKind": if home.is_some() { "configured" } else { "conversation" },
        "workspace": workspace,
        "repository": repository,
        "branch": branch,
        "detached": detached,
    });
    if execution.backend == "soulsteads"
        && home_link.is_none()
        && crate::tools::tool_calls_visible(&bridge.config["toolMessages"])
    {
        view["teamActivityEnabled"] = true.into();
    }
    if let Some(home_link) = execution.home_link {
        view["homeLink"] = home_link.into();
        view["homeLinkActive"] = json!(execution.home_link_active);
        view["nativeExecution"] = json!(execution.native_execution);
        view["reviewedNativeModel"] = json!(execution.reviewed_native_model);
    }
    view
}

fn folder_name(path: &Path) -> Option<&str> {
    path.file_name()?.to_str().filter(|name| {
        name.len() <= 255
            && !name.trim().is_empty()
            && name.chars().all(|c| {
                !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            })
    })
}

enum Head {
    Named(String),
    Detached,
}

fn repository_head(root: &Path) -> Option<Head> {
    let data = crate::media::read_worktree_head(root).ok()?;
    let head = std::str::from_utf8(&data).ok()?;
    let head = head.strip_suffix('\n').unwrap_or(head);
    if matches!(head.len(), 40 | 64) && head.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(Head::Detached);
    }
    let branch = head.strip_prefix("ref: refs/heads/")?;
    // Expose ordinary readable ref names. Treat unsupported forms as unavailable.
    (branch.len() <= 255
        && branch
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
        && !branch.contains("..")
        && !branch.ends_with('.')
        && branch
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock")))
    .then(|| Head::Named(branch.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn repository_snapshot_is_confined_to_owned_worktree_metadata() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("workspace");
        let metadata = root.join(".git");
        let outside = fixture.path().join("outside");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("HEAD"), "ref: refs/heads/private-marker\n").unwrap();
        fs::write(root.join("HEAD"), "ref: refs/heads/bare-repo\n").unwrap();
        assert!(repository_head(&root).is_none());

        fs::write(&metadata, format!("gitdir: {}\n", outside.display())).unwrap();
        assert!(repository_head(&root).is_none());
        fs::remove_file(&metadata).unwrap();
        symlink(&outside, &metadata).unwrap();
        assert!(repository_head(&root).is_none());
        fs::remove_file(&metadata).unwrap();

        fs::create_dir(&metadata).unwrap();
        fs::create_dir(metadata.join("refs")).unwrap();
        fs::create_dir(metadata.join("objects")).unwrap();
        let head = metadata.join("HEAD");
        symlink(outside.join("HEAD"), &head).unwrap();
        assert!(repository_head(&root).is_none());
        fs::remove_file(&head).unwrap();
        fs::hard_link(outside.join("HEAD"), &head).unwrap();
        assert!(repository_head(&root).is_none());
        fs::remove_file(&head).unwrap();

        fs::write(&head, "ref: refs/heads/review/revision-2\n").unwrap();
        assert!(
            matches!(repository_head(&root), Some(Head::Named(branch)) if branch == "review/revision-2")
        );
        fs::write(&head, "0".repeat(40) + "\n").unwrap();
        assert!(matches!(repository_head(&root), Some(Head::Detached)));
        fs::write(&head, "ref: refs/heads/../unrepresentable\n").unwrap();
        assert!(repository_head(&root).is_none());
        fs::write(&head, format!("ref: refs/heads/{}", "x".repeat(1024))).unwrap();
        assert!(repository_head(&root).is_none());
    }

    #[test]
    fn repository_snapshot_requires_both_local_metadata_directories() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("workspace");
        let metadata = root.join(".git");
        fs::create_dir_all(&metadata).unwrap();
        fs::write(metadata.join("HEAD"), "ref: refs/heads/new-branch\n").unwrap();
        assert!(repository_head(&root).is_none());

        let objects = metadata.join("objects");
        let refs = metadata.join("refs");
        fs::create_dir(&refs).unwrap();
        assert!(repository_head(&root).is_none());
        fs::create_dir(&objects).unwrap();
        fs::remove_dir(&refs).unwrap();
        assert!(repository_head(&root).is_none());

        symlink(fixture.path(), &refs).unwrap();
        assert!(repository_head(&root).is_none());
        fs::remove_file(&refs).unwrap();
        fs::write(&refs, "not a directory").unwrap();
        assert!(repository_head(&root).is_none());
        fs::remove_file(&refs).unwrap();
        let fifo = std::ffi::CString::new(refs.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(repository_head(&root).is_none());
        fs::remove_file(&refs).unwrap();

        fs::create_dir(&refs).unwrap();
        assert!(
            matches!(repository_head(&root), Some(Head::Named(branch)) if branch == "new-branch")
        );
    }
}
